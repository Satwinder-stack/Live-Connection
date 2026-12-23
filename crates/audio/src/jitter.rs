//! Jitter buffer: reorders packets and decides, every 20 ms, what to play.

use std::collections::BTreeMap;

use crate::{AudioPacket, FRAME_MS};

/// Jitter buffer depth and limits, in milliseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JitterConfig {
    /// Audio to collect before playing, and to fall back to after an overflow.
    pub target_ms: u32,
    /// Buffered audio beyond this is too much latency: the oldest is dropped down to
    /// `target_ms`.
    pub max_ms: u32,
}

impl Default for JitterConfig {
    fn default() -> Self {
        Self {
            target_ms: 60,
            max_ms: 200,
        }
    }
}

/// What to play for the next 20 ms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JitterOutput {
    /// Decode and play this packet.
    Packet(AudioPacket),
    /// The packet is missing but later ones arrived: play loss concealment (PLC).
    Lost,
    /// Nothing to play yet (filling up, or the stream paused): play silence.
    Underrun,
}

/// Counters for diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct JitterStats {
    /// Packets handed out for playing.
    pub played: u64,
    /// Gaps filled with concealment.
    pub concealed: u64,
    /// Packets that arrived after their turn had passed.
    pub late: u64,
    /// Packets received twice.
    pub duplicates: u64,
    /// Packets discarded because too much was buffered.
    pub overflow_dropped: u64,
    /// Times the stream restarted (host restarted capture, or a huge sequence jump).
    pub resets: u64,
}

/// Reorders incoming packets and paces them out one per 20 ms.
///
/// Sequence numbers are unwrapped onto a 64-bit line around the last one seen, so wrapping
/// at `u32::MAX` is invisible. Playback starts once `target_ms` is buffered; if the buffer
/// runs dry it stops and refills to `target_ms` again, so a pause in the stream (Windows
/// sends no audio during silence) does not turn into a run of concealment.
pub struct JitterBuffer {
    packets: BTreeMap<i64, AudioPacket>,
    target: usize,
    max: usize,
    /// Unwrapped seq of the last packet received, the reference for unwrapping.
    anchor: Option<i64>,
    /// Unwrapped seq to play next; `None` while filling up.
    next: Option<i64>,
    stats: JitterStats,
}

impl JitterBuffer {
    /// An empty buffer.
    pub fn new(config: JitterConfig) -> Self {
        let frames = |ms: u32| (ms.div_ceil(FRAME_MS) as usize).max(1);
        let target = frames(config.target_ms);
        Self {
            packets: BTreeMap::new(),
            target,
            max: frames(config.max_ms).max(target),
            anchor: None,
            next: None,
            stats: JitterStats::default(),
        }
    }

    /// Adds a received packet.
    pub fn push(&mut self, packet: AudioPacket) {
        let key = match self.anchor {
            None => i64::from(packet.seq),
            Some(a) => a + i64::from(packet.seq.wrapping_sub(a as u32) as i32),
        };
        if let Some(a) = self.anchor
            && key < a - 2 * self.max as i64
        {
            // Far behind everything we have: the host restarted its encoder at seq 0.
            self.packets.clear();
            self.next = None;
            self.anchor = Some(i64::from(packet.seq));
            self.stats.resets += 1;
            return self.push(packet);
        }
        if self.next.is_some_and(|n| key < n) {
            self.stats.late += 1;
            return;
        }
        if self.packets.contains_key(&key) {
            self.stats.duplicates += 1;
            return;
        }
        self.anchor = Some(self.anchor.map_or(key, |a| a.max(key)));
        self.packets.insert(key, packet);

        if self.packets.len() > self.max {
            while self.packets.len() > self.target {
                self.packets.pop_first();
                self.stats.overflow_dropped += 1;
            }
            if self.next.is_some() {
                self.next = self.packets.keys().next().copied();
            }
        }
    }

    /// What to play for the next 20 ms. Call once per frame from the playback clock.
    pub fn pop(&mut self) -> JitterOutput {
        let next = match self.next {
            Some(n) => n,
            None if self.packets.len() >= self.target => {
                *self.packets.keys().next().expect("non-empty")
            }
            None => return JitterOutput::Underrun,
        };
        let Some(&first) = self.packets.keys().next() else {
            // Ran dry: refill before playing again.
            self.next = None;
            return JitterOutput::Underrun;
        };
        // A gap longer than the whole buffer is a restart or a long outage, not loss worth
        // concealing frame by frame: skip ahead.
        let next = if first - next > self.max as i64 {
            self.stats.resets += 1;
            first
        } else {
            next
        };
        self.next = Some(next + 1);
        match self.packets.remove(&next) {
            Some(p) => {
                self.stats.played += 1;
                JitterOutput::Packet(p)
            }
            None => {
                self.stats.concealed += 1;
                JitterOutput::Lost
            }
        }
    }

    /// Buffered audio, in milliseconds.
    pub fn buffered_ms(&self) -> u32 {
        self.packets.len() as u32 * FRAME_MS
    }

    /// Counters since creation.
    pub fn stats(&self) -> JitterStats {
        self.stats
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(seq: u32) -> AudioPacket {
        AudioPacket {
            seq,
            timestamp_us: u64::from(seq) * 20_000,
            data: vec![seq as u8],
        }
    }

    fn played(out: &JitterOutput) -> Option<u32> {
        match out {
            JitterOutput::Packet(p) => Some(p.seq),
            _ => None,
        }
    }

    fn buf() -> JitterBuffer {
        JitterBuffer::new(JitterConfig::default()) // 3 frames target, 10 max
    }

    #[test]
    fn waits_for_target_then_plays_in_order() {
        let mut jb = buf();
        jb.push(pkt(0));
        jb.push(pkt(1));
        assert_eq!(jb.pop(), JitterOutput::Underrun, "60 ms not buffered yet");
        jb.push(pkt(2));
        assert_eq!(jb.buffered_ms(), 60);
        let seqs: Vec<_> = (0..3).map(|_| played(&jb.pop())).collect();
        assert_eq!(seqs, [Some(0), Some(1), Some(2)]);
        assert_eq!(jb.stats().played, 3);
    }

    #[test]
    fn reorders_out_of_order_arrival() {
        let mut jb = buf();
        for s in [2, 0, 4, 1, 3] {
            jb.push(pkt(s));
        }
        let seqs: Vec<_> = (0..5).map(|_| played(&jb.pop()).unwrap()).collect();
        assert_eq!(seqs, [0, 1, 2, 3, 4]);
    }

    #[test]
    fn gap_becomes_concealment_and_late_packet_is_dropped() {
        let mut jb = buf();
        for s in [0, 1, 3, 4] {
            jb.push(pkt(s));
        }
        assert_eq!(played(&jb.pop()), Some(0));
        assert_eq!(played(&jb.pop()), Some(1));
        assert_eq!(jb.pop(), JitterOutput::Lost, "2 is missing, 3 is here");
        jb.push(pkt(2)); // arrives after its turn
        assert_eq!(played(&jb.pop()), Some(3));
        assert_eq!(played(&jb.pop()), Some(4));
        let s = jb.stats();
        assert_eq!((s.concealed, s.late), (1, 1));
    }

    #[test]
    fn duplicates_are_ignored() {
        let mut jb = buf();
        for s in [0, 1, 1, 2, 0] {
            jb.push(pkt(s));
        }
        assert_eq!(jb.stats().duplicates, 2);
        assert_eq!(jb.buffered_ms(), 60);
    }

    #[test]
    fn overflow_drops_oldest_down_to_target() {
        let mut jb = buf();
        for s in 0..10 {
            jb.push(pkt(s));
        }
        assert_eq!(jb.buffered_ms(), 200, "200 ms is still allowed");
        jb.push(pkt(10));
        assert_eq!(
            jb.buffered_ms(),
            60,
            "over 200 ms: back to the 60 ms target"
        );
        assert_eq!(jb.stats().overflow_dropped, 8);
        assert_eq!(played(&jb.pop()), Some(8), "plays the newest audio");
    }

    #[test]
    fn overflow_while_playing_jumps_ahead() {
        let mut jb = buf();
        for s in 0..3 {
            jb.push(pkt(s));
        }
        assert_eq!(played(&jb.pop()), Some(0));
        for s in 3..13 {
            jb.push(pkt(s)); // a burst after a network stall
        }
        // Pushing 11 overflowed {1..=11} down to {9, 10, 11}; 12 then joined.
        assert_eq!(played(&jb.pop()), Some(9));
        assert_eq!(jb.stats().overflow_dropped, 8);
    }

    #[test]
    fn underrun_refills_before_resuming() {
        let mut jb = buf();
        for s in 0..3 {
            jb.push(pkt(s));
        }
        for _ in 0..3 {
            jb.pop();
        }
        assert_eq!(jb.pop(), JitterOutput::Underrun, "dry");
        // Silence on the host: the stream resumes with the next seq after a pause.
        jb.push(pkt(3));
        assert_eq!(
            jb.pop(),
            JitterOutput::Underrun,
            "refilling, not concealing"
        );
        jb.push(pkt(4));
        jb.push(pkt(5));
        assert_eq!(played(&jb.pop()), Some(3));
        assert_eq!(jb.stats().concealed, 0);
    }

    #[test]
    fn sequence_wraparound_is_seamless() {
        let mut jb = buf();
        for s in [u32::MAX - 1, u32::MAX, 0, 1] {
            jb.push(pkt(s));
        }
        let seqs: Vec<_> = (0..4).map(|_| played(&jb.pop()).unwrap()).collect();
        assert_eq!(seqs, [u32::MAX - 1, u32::MAX, 0, 1]);
    }

    #[test]
    fn host_restart_resets_the_stream() {
        let mut jb = buf();
        for s in 5000..5003 {
            jb.push(pkt(s));
        }
        assert_eq!(played(&jb.pop()), Some(5000));
        for s in 0..3 {
            jb.push(pkt(s)); // new capture session counts from 0 again
        }
        assert_eq!(jb.stats().resets, 1);
        assert_eq!(played(&jb.pop()), Some(0));
    }

    #[test]
    fn long_gap_skips_instead_of_concealing_forever() {
        let mut jb = buf();
        for s in 0..3 {
            jb.push(pkt(s));
        }
        for _ in 0..3 {
            jb.pop();
        }
        // Next packets arrive 500 seq later while still "playing" (no underrun pop in between).
        jb.next = Some(3);
        for s in 500..503 {
            jb.push(pkt(s));
        }
        assert_eq!(played(&jb.pop()), Some(500));
        assert_eq!(jb.stats().concealed, 0);
    }
}
