//! Keeps screen video live on links slower than the encoder.
//!
//! The video stream is reliable and ordered, and QUIC accepts writes long before the bytes
//! reach the viewer. Without a bound, frames the link can't carry pile up in the send
//! buffer and the picture falls seconds behind (measured: p50 2.9 s on 8 Mbit/s with 2 %
//! loss). The viewer acknowledges each frame it has fully received; the host keeps track of
//! frames sent but not yet acknowledged and **does not capture or encode a new frame** while
//! the oldest one has been waiting longer than the path's round trip plus a small queueing
//! budget. Skipped frames were never encoded, so the decoder's reference chain stays intact
//! and no keyframe is needed: the next frame simply covers everything that changed.
//!
//! Peers that never acknowledge (older versions) are not paced, as before.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Queueing delay allowed on top of the smallest round trip seen, at least. On jittery links
/// the gate allows 4× the round-trip variance instead (up to [`MAX_BUDGET`]), so jitter alone
/// doesn't hold frames back.
pub const QUEUE_BUDGET: Duration = Duration::from_millis(60);
pub const MAX_BUDGET: Duration = Duration::from_millis(200);
/// Round-trip samples this recent decide whether a queue is standing (see [`RateController`]).
const RECENT: Duration = Duration::from_millis(500);
/// Never more than this many frames in flight, whatever the round trip.
pub const MAX_IN_FLIGHT: usize = 12;
/// The minimum RTT is re-learnt from recent samples, so a route change is picked up.
const MIN_RTT_WINDOW: Duration = Duration::from_secs(10);
/// Unacknowledged frames older than this are forgotten (the viewer may have dropped them),
/// so a lost acknowledgement can't stall the picture for long.
const GIVE_UP_AFTER: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy)]
struct Sent {
    ts: u64,
    bytes: usize,
    at: Instant,
}

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct PacerStats {
    pub acked: u64,
    /// Bytes of all acknowledged frames so far.
    pub acked_bytes: u64,
    /// How many times `may_send` said "wait" (checks, not frames).
    pub waits: u64,
    /// Total time the gate has held frames back.
    pub held: Duration,
    pub in_flight: usize,
    pub bytes_in_flight: usize,
    pub min_rtt: Option<Duration>,
    pub last_rtt: Option<Duration>,
    /// Smallest round trip among the samples of the last 500 ms. Jitter still yields low
    /// samples; a standing queue lifts them all.
    pub recent_min_rtt: Option<Duration>,
    /// Smoothed round-trip variance (as TCP's RTTVAR).
    pub rtt_var: Duration,
}

#[derive(Debug, Default)]
pub struct FramePacer {
    in_flight: VecDeque<Sent>,
    acks_seen: bool,
    /// When `may_send` last said "wait", while it still does.
    last_denied: Option<Instant>,
    /// (sample, when) – the smallest within `MIN_RTT_WINDOW`.
    min_rtt: Option<(Duration, Instant)>,
    srtt: Option<Duration>,
    recent: VecDeque<(Instant, Duration)>,
    stats: PacerStats,
}

impl FramePacer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a frame handed to the network. `ts` is its capture timestamp, which the
    /// viewer echoes back; it must increase from frame to frame.
    pub fn on_sent(&mut self, ts: u64, bytes: usize, now: Instant) {
        // Pruned here too, not only in `may_send`: a peer that never acknowledges is never
        // gated, and its record must not grow for the whole session.
        while self.in_flight.front().is_some_and(|f| now.saturating_duration_since(f.at) > GIVE_UP_AFTER) {
            self.in_flight.pop_front();
        }
        self.in_flight.push_back(Sent { ts, bytes, at: now });
    }

    /// The viewer has fully received every frame up to and including `ts`.
    pub fn on_ack(&mut self, ts: u64, now: Instant) {
        self.acks_seen = true;
        let mut newest: Option<Sent> = None;
        while self.in_flight.front().is_some_and(|f| f.ts <= ts) {
            newest = self.in_flight.pop_front();
            self.stats.acked += 1;
            self.stats.acked_bytes += newest.map_or(0, |f| f.bytes as u64);
        }
        if let Some(f) = newest {
            let rtt = now.saturating_duration_since(f.at);
            self.stats.last_rtt = Some(rtt);
            let stale = self.min_rtt.is_none_or(|(_, at)| now.saturating_duration_since(at) > MIN_RTT_WINDOW);
            if stale || self.min_rtt.is_some_and(|(m, _)| rtt <= m) {
                self.min_rtt = Some((rtt, now));
            }
            // RFC 6298 smoothing.
            match self.srtt {
                None => {
                    self.srtt = Some(rtt);
                    self.stats.rtt_var = rtt / 2;
                }
                Some(srtt) => {
                    let dev = srtt.abs_diff(rtt);
                    self.stats.rtt_var = (self.stats.rtt_var * 3 + dev) / 4;
                    self.srtt = Some((srtt * 7 + rtt) / 8);
                }
            }
            self.recent.push_back((now, rtt));
            while self.recent.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) > RECENT) {
                self.recent.pop_front();
            }
            self.stats.recent_min_rtt = self.recent.iter().map(|(_, r)| *r).min();
        }
    }

    /// Queueing allowed on top of the minimum round trip before frames are held.
    pub fn budget(&self) -> Duration {
        (self.stats.rtt_var * 4).clamp(QUEUE_BUDGET, MAX_BUDGET)
    }

    /// Whether the next frame should be captured and encoded now. Counts a skip when not.
    pub fn may_send(&mut self, now: Instant) -> bool {
        if !self.acks_seen {
            return true;
        }
        while self.in_flight.front().is_some_and(|f| now.saturating_duration_since(f.at) > GIVE_UP_AFTER) {
            self.in_flight.pop_front();
        }
        let Some(oldest) = self.in_flight.front() else {
            self.note_gate(true, now);
            return true;
        };
        let waited = now.saturating_duration_since(oldest.at);
        let min_rtt = self.min_rtt.map_or(Duration::ZERO, |(m, _)| m);
        let ok = self.in_flight.len() < MAX_IN_FLIGHT && waited <= min_rtt + self.budget();
        self.note_gate(ok, now);
        ok
    }

    fn note_gate(&mut self, ok: bool, now: Instant) {
        if let Some(prev) = self.last_denied {
            self.stats.held += now.saturating_duration_since(prev);
        }
        if ok {
            self.last_denied = None;
        } else {
            self.stats.waits += 1;
            self.last_denied = Some(now);
        }
    }

    pub fn stats(&self) -> PacerStats {
        PacerStats {
            in_flight: self.in_flight.len(),
            bytes_in_flight: self.in_flight.iter().map(|f| f.bytes).sum(),
            min_rtt: self.min_rtt.map(|(m, _)| m),
            ..self.stats
        }
    }
}

/// Picks the encoder bitrate from what the link actually delivers.
///
/// Decides every [`RateController::INTERVAL`]:
/// - **congested**: a queue is standing in two windows running (even the smallest round trip
///   of the last 500 ms is [`RateController::STANDING`] above the path's minimum; one window
///   alone can be a burst of jitter), or acknowledgements have
///   practically stopped (the gate held frames for over half the interval). Drop to 90 % of
///   the measured delivery rate, by at least 10 % and at most 30 %.
/// - **calm** (no standing queue, gate held under a quarter of the time) for
///   [`RateController::PROBE_AFTER`]: step up, 10 % at first and 1.5× bigger after each step
///   that caused no congestion (at most 50 %), so a dip recovers in seconds.
///
/// Jitter alone never counts as congestion: it delays some samples, but the window minimum
/// stays near the path's base round trip.
///
/// Never above `max`, the rate the encoder was created with: raising past that costs a keyframe
/// on Media Foundation encoders, so the encoder starts at the top and only adapts below it.
#[derive(Debug)]
pub struct RateController {
    max: u32,
    min: u32,
    target: u32,
    last: Option<(Instant, PacerStats)>,
    calm_since: Option<Instant>,
    /// Consecutive intervals with a standing queue.
    standing_runs: u32,
    /// Next increase, in per cent.
    probe_step: u64,
}

impl RateController {
    pub const INTERVAL: Duration = Duration::from_millis(500);
    pub const PROBE_AFTER: Duration = Duration::from_millis(1500);
    /// A queue this deep, held for a whole window, means the encoder outruns the link.
    pub const STANDING: Duration = Duration::from_millis(30);
    const STALLED: f64 = 0.5;
    const CALM_HELD: f64 = 0.25;
    const FIRST_STEP: u64 = 10;
    const MAX_STEP: u64 = 50;

    pub fn new(max: u32, min: u32) -> Self {
        RateController {
            max,
            min: min.min(max),
            target: max,
            last: None,
            calm_since: None,
            standing_runs: 0,
            probe_step: Self::FIRST_STEP,
        }
    }

    pub fn target(&self) -> u32 {
        self.target
    }

    /// Returns the new bitrate when it should change.
    pub fn update(&mut self, now: Instant, stats: PacerStats) -> Option<u32> {
        let Some((then, before)) = self.last else {
            self.last = Some((now, stats));
            return None;
        };
        let elapsed = now.saturating_duration_since(then);
        if elapsed < Self::INTERVAL {
            return None;
        }
        self.last = Some((now, stats));
        let secs = elapsed.as_secs_f64();
        let delivered_bps = (stats.acked_bytes.saturating_sub(before.acked_bytes) as f64 * 8.0 / secs) as u64;
        let held = stats.held.saturating_sub(before.held).as_secs_f64() / secs;
        let standing = match (stats.recent_min_rtt, stats.min_rtt) {
            (Some(recent), Some(min)) => recent > min + Self::STANDING,
            _ => false,
        };
        self.standing_runs = if standing { self.standing_runs + 1 } else { 0 };
        let old = self.target;
        if self.standing_runs >= 2 || held > Self::STALLED {
            self.calm_since = None;
            self.probe_step = Self::FIRST_STEP;
            let old64 = u64::from(old);
            let next = (delivered_bps * 9 / 10).clamp(old64 * 7 / 10, old64 * 9 / 10);
            self.target = (next.min(u64::from(u32::MAX)) as u32).clamp(self.min, self.max);
        } else if held < Self::CALM_HELD && !standing {
            let since = *self.calm_since.get_or_insert(then);
            if now.saturating_duration_since(since) >= Self::PROBE_AFTER && old < self.max {
                self.target = (u64::from(old) * (100 + self.probe_step) / 100).min(u64::from(self.max)) as u32;
                self.probe_step = (self.probe_step * 3 / 2).min(Self::MAX_STEP);
                self.calm_since = Some(now);
            }
        } else {
            self.calm_since = None;
        }
        (self.target != old).then_some(self.target)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    #[test]
    fn unpaced_until_the_viewer_acknowledges() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        for i in 0..50 {
            p.on_sent(i, 1000, t);
        }
        assert!(p.may_send(t + ms(5000)), "older viewers never ack: behave as before");
    }

    #[test]
    fn skips_while_the_oldest_frame_waits_too_long() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        // Learn a 20 ms round trip.
        p.on_sent(1, 1000, t);
        p.on_ack(1, t + ms(20));
        assert_eq!(p.stats().min_rtt, Some(ms(20)));

        p.on_sent(2, 1000, t + ms(30));
        assert!(p.may_send(t + ms(40)), "within rtt + budget");
        assert!(p.may_send(t + ms(30) + ms(20) + QUEUE_BUDGET));
        assert!(!p.may_send(t + ms(30) + ms(21) + QUEUE_BUDGET), "queue building up");
        assert_eq!(p.stats().waits, 1);

        // The ack drains the queue and sending resumes.
        p.on_ack(2, t + ms(200));
        assert!(p.may_send(t + ms(201)));
        assert_eq!(p.stats().in_flight, 0);
    }

    #[test]
    fn an_ack_covers_all_earlier_frames() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        for i in 1..=5 {
            p.on_sent(i * 33, 500, t + ms(i * 33));
        }
        p.on_ack(99, t + ms(130));
        let s = p.stats();
        assert_eq!((s.acked, s.in_flight, s.bytes_in_flight), (3, 2, 1000));
    }

    #[test]
    fn frame_count_is_capped() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        p.on_sent(0, 1, t);
        p.on_ack(0, t + ms(500)); // long round trip: time alone wouldn't stop us
        for i in 1..=MAX_IN_FLIGHT as u64 {
            p.on_sent(i, 1, t + ms(500));
        }
        assert!(!p.may_send(t + ms(501)));
    }

    #[test]
    fn lost_acks_cannot_stall_forever() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        p.on_sent(0, 1, t);
        p.on_ack(0, t + ms(10));
        p.on_sent(1, 1, t + ms(20));
        assert!(!p.may_send(t + ms(500)));
        assert!(p.may_send(t + ms(20) + GIVE_UP_AFTER + ms(1)));
    }

    #[test]
    fn min_rtt_is_relearnt_after_the_window() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        p.on_sent(0, 1, t);
        p.on_ack(0, t + ms(5));
        let later = t + MIN_RTT_WINDOW + ms(100);
        p.on_sent(1, 1, later);
        p.on_ack(1, later + ms(80));
        assert_eq!(p.stats().min_rtt, Some(ms(80)));
    }

    /// Cumulative stats: bytes acked and gate holding so far, and the RTT picture
    /// (`recent_min` over the last 500 ms vs the path's `min`).
    fn stats(acked_bytes: u64, held_ms: u64, recent_min: u64, min: u64) -> PacerStats {
        PacerStats {
            acked_bytes,
            held: ms(held_ms),
            recent_min_rtt: Some(ms(recent_min)),
            min_rtt: Some(ms(min)),
            ..Default::default()
        }
    }

    #[test]
    fn gate_hold_time_is_measured() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        p.on_sent(0, 1, t);
        p.on_ack(0, t + ms(10));
        p.on_sent(1, 1, t + ms(20));
        assert!(p.may_send(t + ms(30)));
        assert!(!p.may_send(t + ms(100)));
        assert!(!p.may_send(t + ms(140)));
        p.on_ack(1, t + ms(150));
        assert!(p.may_send(t + ms(160)));
        assert_eq!(p.stats().held, ms(60));
    }

    #[test]
    fn jitter_widens_the_gate_and_does_not_look_like_a_queue() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        // Round trips alternating 30 and 110 ms: heavy jitter, no queue.
        for i in 0..40u64 {
            let sent = t + ms(i * 33);
            p.on_sent(i, 1000, sent);
            p.on_ack(i, sent + ms(if i % 2 == 0 { 30 } else { 110 }));
        }
        let s = p.stats();
        assert!(p.budget() > QUEUE_BUDGET, "budget {:?}", p.budget());
        assert!(p.budget() <= MAX_BUDGET);
        assert_eq!(s.recent_min_rtt, Some(ms(30)), "low samples keep appearing");
        assert_eq!(s.min_rtt, Some(ms(30)));
    }

    #[test]
    fn a_standing_queue_lifts_the_recent_minimum() {
        let mut p = FramePacer::new();
        let t = Instant::now();
        for i in 0..20u64 {
            let sent = t + ms(i * 33);
            p.on_sent(i, 1000, sent);
            p.on_ack(i, sent + ms(30));
        }
        // Then every frame waits behind a queue.
        for i in 20..60u64 {
            let sent = t + ms(i * 33);
            p.on_sent(i, 1000, sent);
            p.on_ack(i, sent + ms(130));
        }
        let s = p.stats();
        assert_eq!(s.min_rtt, Some(ms(30)));
        assert_eq!(s.recent_min_rtt, Some(ms(130)));
    }

    #[test]
    fn cuts_on_a_standing_queue_toward_the_delivery_rate() {
        let t = Instant::now();
        let mut r = RateController::new(4_000_000, 100_000);
        assert_eq!(r.update(t, stats(0, 0, 40, 40)), None);
        // Queue standing 60 ms deep: one window could be jitter, the second one cuts
        // (3.2 Mbit/s delivered in it: 90 % of that).
        assert_eq!(r.update(t + ms(500), stats(200_000, 0, 100, 40)), None);
        assert_eq!(r.update(t + ms(700), stats(200_000, 0, 100, 40)), None, "too soon");
        assert_eq!(r.update(t + ms(1000), stats(400_000, 0, 100, 40)), Some(2_880_000));
        // Delivered almost nothing: still at most a 30 % cut per step.
        assert_eq!(r.update(t + ms(1500), stats(400_100, 0, 100, 40)), Some(2_016_000));
    }

    #[test]
    fn jitter_holds_without_a_standing_queue_do_not_cut() {
        let t = Instant::now();
        let mut r = RateController::new(4_000_000, 100_000);
        r.update(t, stats(0, 0, 40, 40));
        let mut now = t;
        for i in 1..=40u64 {
            now += ms(500);
            // The gate holds 20 % of the time, but low round trips keep showing up.
            assert_eq!(r.update(now, stats(i * 200_000, i * 100, 45, 40)), None);
        }
        assert_eq!(r.target(), 4_000_000);
    }

    #[test]
    fn cuts_when_acks_stop() {
        let t = Instant::now();
        let mut r = RateController::new(4_000_000, 100_000);
        r.update(t, stats(0, 0, 40, 40));
        assert_eq!(r.update(t + ms(500), stats(0, 400, 40, 40)), Some(2_800_000));
    }

    #[test]
    fn recovers_after_a_bad_patch() {
        let t = Instant::now();
        let mut r = RateController::new(4_000_000, 100_000);
        r.update(t, stats(0, 0, 40, 40));
        let (mut now, mut held) = (t, 0);
        for _ in 0..6 {
            now += ms(500);
            held += 100;
            r.update(now, stats(0, held, 150, 40));
        }
        let low = r.target();
        assert!(low < 1_000_000, "{low}");
        let mut seen = vec![];
        for _ in 0..60 {
            now += ms(500);
            held += 50; // 10 % held: lossy but calm
            if let Some(b) = r.update(now, stats(0, held, 42, 40)) {
                seen.push(b);
            }
        }
        assert!(seen.windows(2).all(|w| w[1] > w[0]), "only rises while calm: {seen:?}");
        assert_eq!(r.target(), 4_000_000, "{low} -> {}", r.target());
    }

    #[test]
    fn never_below_min() {
        let t = Instant::now();
        let mut r = RateController::new(120_000, 100_000);
        r.update(t, stats(0, 0, 40, 40));
        assert_eq!(r.update(t + ms(500), stats(0, 500, 40, 40)), Some(100_000));
    }

    #[test]
    fn one_window_of_jitter_burst_does_not_cut() {
        let t = Instant::now();
        let mut r = RateController::new(4_000_000, 100_000);
        r.update(t, stats(0, 0, 40, 40));
        assert_eq!(r.update(t + ms(500), stats(100_000, 0, 90, 40)), None);
        assert_eq!(r.update(t + ms(1000), stats(200_000, 0, 45, 40)), None);
        assert_eq!(r.update(t + ms(1500), stats(300_000, 0, 90, 40)), None);
        assert_eq!(r.target(), 4_000_000);
    }

    #[test]
    fn unacknowledged_record_stays_bounded() {
        let mut p = FramePacer::new();
        let t0 = Instant::now();
        // 30 fps for 60 s from a peer that never acknowledges.
        for i in 0..1800u64 {
            let now = t0 + Duration::from_millis(i * 33);
            assert!(p.may_send(now));
            p.on_sent(i, 1000, now);
        }
        assert!(p.in_flight.len() <= 62, "{}", p.in_flight.len());
    }
}
