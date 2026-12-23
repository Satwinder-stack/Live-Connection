//! Network impairment for testing Connected sessions over bad links on one PC (Phase 6).
//!
//! ```text
//! controller ──UDP──▶ netsim (listen 127.0.0.1:31117) ──UDP──▶ host 127.0.0.1:21117
//!            ◀──────── impaired both ways ◀────────────────────
//! ```
//!
//! Connect the controller to the proxy's address instead of the host's; QUIC does not care
//! that the source address changed. Each direction gets its own [`Link`]:
//! - **latency** plus uniform **jitter** (± jitter/2 around the latency),
//! - random **loss**, **duplication** and **reordering** (a reordered packet is held back by
//!   an extra latency so later packets overtake it),
//! - a **bandwidth** cap with a drop-tail queue (packets that would wait longer than
//!   `max_queue` are dropped, like a router buffer).
//!
//! Unless `reorder` is set, packets leave in the order they arrived; jitter only varies the
//! delay, like a queue would. Randomness comes
//! from a seeded generator, so a run with the same seed and traffic is reproducible.

pub mod proxy;

use std::time::Duration;

/// Settings for one direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Impairment {
    /// Base one-way delay.
    pub latency: Duration,
    /// Total jitter range: delay varies uniformly in latency ± jitter/2.
    pub jitter: Duration,
    /// Probability of dropping a packet (0.0–1.0).
    pub loss: f64,
    /// Probability of sending a packet twice.
    pub duplicate: f64,
    /// Probability of delaying a packet extra so that later ones overtake it.
    pub reorder: f64,
    /// Bandwidth cap in bits per second; `None` = unlimited.
    pub rate_bps: Option<u64>,
    /// Longest a packet may wait for bandwidth before being dropped.
    pub max_queue: Duration,
}

impl Default for Impairment {
    fn default() -> Self {
        Self {
            latency: Duration::ZERO,
            jitter: Duration::ZERO,
            loss: 0.0,
            duplicate: 0.0,
            reorder: 0.0,
            rate_bps: None,
            max_queue: Duration::from_millis(200),
        }
    }
}

/// A named profile for `--preset`, as (upstream, downstream) settings.
pub fn preset(name: &str) -> Option<(Impairment, Impairment)> {
    let ms = Duration::from_millis;
    let p = match name {
        // Congested 2.4 GHz Wi-Fi: bursty delay, some loss and reordering, ~8 Mbit/s.
        "bad-wifi" => Impairment {
            latency: ms(25),
            jitter: ms(40),
            loss: 0.02,
            duplicate: 0.002,
            reorder: 0.01,
            rate_bps: Some(8_000_000),
            max_queue: ms(150),
        },
        // Mobile hotspot on a weak 4G signal.
        "mobile" => Impairment {
            latency: ms(60),
            jitter: ms(30),
            loss: 0.01,
            rate_bps: Some(4_000_000),
            max_queue: ms(300),
            ..Default::default()
        },
        // Far away but clean (e.g. Europe ↔ US west coast).
        "long-haul" => Impairment { latency: ms(80), jitter: ms(4), loss: 0.001, ..Default::default() },
        // Barely usable: tests that the session degrades instead of failing.
        "terrible" => Impairment {
            latency: ms(150),
            jitter: ms(100),
            loss: 0.08,
            reorder: 0.03,
            rate_bps: Some(1_000_000),
            max_queue: ms(500),
            ..Default::default()
        },
        _ => return None,
    };
    Some((p, p))
}

/// Names accepted by [`preset`].
pub const PRESETS: &[&str] = &["bad-wifi", "mobile", "long-haul", "terrible"];

/// What to do with one packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// Drop it (random loss or a full queue).
    Drop,
    /// Send copies at these offsets from its arrival time (one, or two if duplicated).
    Deliver(Vec<Duration>),
}

/// The impairment model for one direction. Pure: give it arrival times, get send times.
pub struct Link {
    cfg: Impairment,
    rng: SplitMix64,
    /// When the bandwidth "wire" is next free, as an offset on the caller's clock.
    wire_free_at: Duration,
    /// Latest send time handed out, so delivery stays in order when it should.
    last_send: Duration,
    /// Counters.
    pub stats: LinkStats,
}

/// Packet counters for one direction.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkStats {
    /// Packets offered.
    pub packets: u64,
    /// Dropped at random.
    pub lost: u64,
    /// Dropped because the bandwidth queue was full.
    pub queue_drops: u64,
    /// Sent twice.
    pub duplicated: u64,
    /// Held back so later packets overtake them.
    pub reordered: u64,
}

impl Link {
    /// A link with `cfg`, randomness seeded with `seed`.
    pub fn new(cfg: Impairment, seed: u64) -> Self {
        Self { cfg, rng: SplitMix64(seed), wire_free_at: Duration::ZERO, last_send: Duration::ZERO, stats: LinkStats::default() }
    }

    /// Replaces the settings. Bandwidth and ordering state carry over, so a lower rate takes
    /// effect from the current queue.
    pub fn set_config(&mut self, cfg: Impairment) {
        self.cfg = cfg;
    }

    /// The current settings.
    pub fn config(&self) -> Impairment {
        self.cfg
    }

    /// Decides the fate of a packet of `len` bytes arriving at `now` (any monotonic clock,
    /// as an offset; calls must have non-decreasing `now`). Returned offsets are absolute on
    /// the same clock.
    pub fn offer(&mut self, now: Duration, len: usize) -> Verdict {
        self.stats.packets += 1;
        if self.rng.chance(self.cfg.loss) {
            self.stats.lost += 1;
            return Verdict::Drop;
        }
        // Bandwidth: the packet occupies the wire for len*8/rate after it is free.
        let mut depart = now;
        if let Some(rate) = self.cfg.rate_bps.filter(|r| *r > 0) {
            let start = self.wire_free_at.max(now);
            if start - now > self.cfg.max_queue {
                self.stats.queue_drops += 1;
                return Verdict::Drop;
            }
            let tx = Duration::from_nanos((len as u64 * 8).saturating_mul(1_000_000_000) / rate);
            self.wire_free_at = start + tx;
            depart = self.wire_free_at;
        }
        let jitter = if self.cfg.jitter.is_zero() {
            Duration::ZERO
        } else {
            self.cfg.jitter.mul_f64(self.rng.unit())
        };
        let mut at = depart + self.cfg.latency.saturating_sub(self.cfg.jitter / 2) + jitter;
        if self.rng.chance(self.cfg.reorder) {
            self.stats.reordered += 1;
            // Held back on purpose; not counted in `last_send`, so later packets overtake it.
            at += self.cfg.latency.max(Duration::from_millis(10));
        } else {
            // Jitter acts like queueing delay: it varies the delay but never lets a packet
            // overtake an earlier one. Real links rarely reorder, and QUIC treats packets
            // reordered by more than 3 as lost, so per-packet jitter would collapse throughput.
            // Only the explicit `reorder` probability reorders.
            at = at.max(self.last_send);
            self.last_send = at;
        }
        let mut out = vec![at];
        if self.rng.chance(self.cfg.duplicate) {
            self.stats.duplicated += 1;
            out.push(at + Duration::from_micros(100));
        }
        Verdict::Deliver(out)
    }
}

/// Small, fast, seedable PRNG (SplitMix64). Not for cryptography.
struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn chance(&mut self, p: f64) -> bool {
        p > 0.0 && self.unit() < p
    }
}

/// Why a command-line value could not be parsed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("invalid {what}: {value:?} ({hint})")]
pub struct ParseError {
    what: &'static str,
    value: String,
    hint: &'static str,
}

/// Parses `50ms`, `1.5s`, `200us` or a bare number of milliseconds.
pub fn parse_duration(s: &str) -> Result<Duration, ParseError> {
    let err = || ParseError { what: "duration", value: s.into(), hint: "e.g. 50ms, 1.5s, 200us" };
    let t = s.trim().to_ascii_lowercase();
    let (num, unit) = split_unit(&t);
    let v: f64 = num.parse().map_err(|_| err())?;
    if !v.is_finite() || v < 0.0 {
        return Err(err());
    }
    let secs = match unit {
        "" | "ms" => v / 1e3,
        "s" => v,
        "us" | "µs" => v / 1e6,
        _ => return Err(err()),
    };
    Ok(Duration::from_secs_f64(secs))
}

/// Parses a probability: `1%`, `0.5%` or `0.01`.
pub fn parse_probability(s: &str) -> Result<f64, ParseError> {
    let err = || ParseError { what: "probability", value: s.into(), hint: "e.g. 1% or 0.01" };
    let t = s.trim();
    let v = match t.strip_suffix('%') {
        Some(p) => p.trim().parse::<f64>().map_err(|_| err())? / 100.0,
        None => t.parse::<f64>().map_err(|_| err())?,
    };
    if (0.0..=1.0).contains(&v) { Ok(v) } else { Err(err()) }
}

/// Parses a rate in bits per second: `5mbit`, `500kbit`, `1gbit`, `64000` (bit/s).
pub fn parse_rate(s: &str) -> Result<u64, ParseError> {
    let err = || ParseError { what: "rate", value: s.into(), hint: "e.g. 5mbit, 500kbit" };
    let t = s.trim().to_ascii_lowercase();
    let (num, unit) = split_unit(&t);
    let v: f64 = num.parse().map_err(|_| err())?;
    // Accept 5m, 5mb, 5mbit, 5mbps, 5mbit/s (all bits, never bytes).
    let unit = unit.trim_end_matches("/s").trim_end_matches("ps");
    let unit = unit.strip_suffix("bit").or_else(|| unit.strip_suffix('b')).unwrap_or(unit);
    let mult = match unit {
        "" => 1.0,
        "k" => 1e3,
        "m" => 1e6,
        "g" => 1e9,
        _ => return Err(err()),
    };
    let bps = v * mult;
    if !bps.is_finite() || bps < 1.0 {
        return Err(err());
    }
    Ok(bps as u64)
}

fn split_unit(t: &str) -> (&str, &str) {
    let i = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    (&t[..i], t[i..].trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(v: u64) -> Duration {
        Duration::from_millis(v)
    }

    fn times(v: &Verdict) -> &[Duration] {
        match v {
            Verdict::Deliver(t) => t,
            Verdict::Drop => &[],
        }
    }

    #[test]
    fn clean_link_is_pure_latency_in_order() {
        let mut l = Link::new(Impairment { latency: ms(40), ..Default::default() }, 1);
        for i in 0..100 {
            assert_eq!(l.offer(ms(i), 1200), Verdict::Deliver(vec![ms(i + 40)]));
        }
    }

    #[test]
    fn loss_rate_is_close_to_the_setting() {
        let mut l = Link::new(Impairment { loss: 0.05, ..Default::default() }, 42);
        let n = 100_000;
        let dropped = (0..n).filter(|i| l.offer(ms(*i), 100) == Verdict::Drop).count();
        let rate = dropped as f64 / n as f64;
        assert!((0.045..0.055).contains(&rate), "{rate}");
        assert_eq!(l.stats.lost as usize, dropped);
    }

    #[test]
    fn jitter_stays_in_range_and_averages_to_latency() {
        let cfg = Impairment { latency: ms(50), jitter: ms(20), ..Default::default() };
        let mut l = Link::new(cfg, 7);
        let mut sum = 0.0;
        for i in 0..10_000u64 {
            let t = times(&l.offer(ms(i), 100))[0] - ms(i);
            assert!(t >= ms(40) && t <= ms(60), "{t:?}");
            sum += t.as_secs_f64();
        }
        let mean = sum / 10_000.0;
        // Keeping order pushes some packets later, so the mean sits a little above latency.
        assert!((0.049..0.056).contains(&mean), "{mean}");
    }

    #[test]
    fn jitter_never_reorders_on_its_own() {
        let cfg = Impairment { latency: ms(20), jitter: ms(30), ..Default::default() };
        let mut l = Link::new(cfg, 11);
        let mut last = Duration::ZERO;
        // Packets 50 µs apart, much closer than the jitter range.
        for i in 0..5_000u64 {
            let t = times(&l.offer(Duration::from_micros(i * 50), 1200))[0];
            assert!(t >= last, "packet {i} overtook an earlier one");
            last = t;
        }
    }

    #[test]
    fn bandwidth_paces_and_queue_drops() {
        // 1 Mbit/s, 1250-byte packets = 10 ms each on the wire; 50 ms queue.
        let cfg = Impairment { rate_bps: Some(1_000_000), max_queue: ms(50), ..Default::default() };
        let mut l = Link::new(cfg, 1);
        let sends: Vec<Verdict> = (0..10).map(|_| l.offer(Duration::ZERO, 1250)).collect();
        // A burst at t=0: 10 ms, 20 ms, ... until the queue exceeds 50 ms.
        assert_eq!(times(&sends[0]), [ms(10)]);
        assert_eq!(times(&sends[4]), [ms(50)]);
        assert_eq!(times(&sends[5]), [ms(60)], "starts after 50 ms of queue: still allowed");
        assert_eq!(sends[6], Verdict::Drop, "would wait 60 ms > 50 ms");
        assert!(l.stats.queue_drops >= 1);
        // Once the queue drains, packets flow again.
        assert_eq!(times(&l.offer(ms(200), 1250)), [ms(210)]);
    }

    #[test]
    fn reorder_and_duplicate_are_counted_and_seeded() {
        let cfg = Impairment { latency: ms(20), reorder: 0.1, duplicate: 0.1, ..Default::default() };
        let run = |seed| {
            let mut l = Link::new(cfg, seed);
            let v: Vec<Verdict> = (0..1000).map(|i| l.offer(ms(i), 100)).collect();
            (v, l.stats)
        };
        let (a, sa) = run(9);
        let (b, _) = run(9);
        assert_eq!(a, b, "same seed, same result");
        assert!((50..150).contains(&sa.reordered) && (50..150).contains(&sa.duplicated), "{sa:?}");
        assert!(a.iter().any(|v| times(v).len() == 2));
        // Some packet is overtaken by a later one.
        let firsts: Vec<Duration> = a.iter().map(|v| times(v)[0]).collect();
        assert!(firsts.windows(2).any(|w| w[1] < w[0]));
    }

    #[test]
    fn presets_exist() {
        for name in PRESETS {
            assert!(preset(name).is_some(), "{name}");
        }
        assert!(preset("nope").is_none());
        assert_eq!(preset("bad-wifi").unwrap().0.loss, 0.02);
    }

    #[test]
    fn parsing() {
        assert_eq!(parse_duration("50ms").unwrap(), ms(50));
        assert_eq!(parse_duration("1.5s").unwrap(), ms(1500));
        assert_eq!(parse_duration("200us").unwrap(), Duration::from_micros(200));
        assert_eq!(parse_duration("30").unwrap(), ms(30));
        assert!(parse_duration("-5ms").is_err() && parse_duration("5h").is_err() && parse_duration("").is_err());
        assert_eq!(parse_probability("1%").unwrap(), 0.01);
        assert_eq!(parse_probability("0.25").unwrap(), 0.25);
        assert!(parse_probability("150%").is_err() && parse_probability("x").is_err());
        assert_eq!(parse_rate("5mbit").unwrap(), 5_000_000);
        assert_eq!(parse_rate("500kbit").unwrap(), 500_000);
        assert_eq!(parse_rate("2Mbps").unwrap(), 2_000_000);
        assert_eq!(parse_rate("64000").unwrap(), 64_000);
        assert!(parse_rate("0").is_err() && parse_rate("fast").is_err());
    }
}
