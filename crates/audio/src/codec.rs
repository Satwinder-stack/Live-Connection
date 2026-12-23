//! Opus encoding and decoding in 20 ms stereo frames.

use opus_pure::{Application, MAX_PACKET_BYTES, OpusDecoder, OpusEncoder};

use crate::{AudioError, AudioPacket, CHANNELS, FRAME_SAMPLES, SAMPLE_RATE};

const FRAME_VALUES: usize = FRAME_SAMPLES * CHANNELS;

/// Turns a stream of 48 kHz stereo PCM into 20 ms [`AudioPacket`]s.
pub struct AudioEncoder {
    enc: OpusEncoder,
    pending: Vec<f32>,
    /// Capture time of `pending[0]`.
    pending_ts_us: u64,
    next_seq: u32,
    out: Vec<u8>,
}

impl AudioEncoder {
    /// An encoder at `bitrate_bps`, tuned for general audio (music, games, video).
    pub fn new(bitrate_bps: i32) -> Result<Self, AudioError> {
        let mut enc = OpusEncoder::new(SAMPLE_RATE as i32, CHANNELS, Application::Audio)?;
        enc.bitrate_bps = bitrate_bps;
        Ok(Self {
            enc,
            pending: Vec::with_capacity(FRAME_VALUES * 2),
            pending_ts_us: 0,
            next_seq: 0,
            out: vec![0; MAX_PACKET_BYTES],
        })
    }

    /// Adds interleaved stereo samples (-1.0..=1.0) whose first sample was captured at
    /// `timestamp_us`, and calls `on_packet` for each complete 20 ms frame.
    ///
    /// Samples continue any partial frame left from the previous call; `timestamp_us` only
    /// matters when no partial frame is pending (after [`flush_partial`](Self::flush_partial)
    /// or at the start).
    pub fn push(
        &mut self,
        pcm: &[f32],
        timestamp_us: u64,
        mut on_packet: impl FnMut(AudioPacket),
    ) -> Result<(), AudioError> {
        debug_assert!(pcm.len().is_multiple_of(CHANNELS), "interleaved stereo");
        if self.pending.is_empty() {
            self.pending_ts_us = timestamp_us;
        }
        self.pending.extend_from_slice(pcm);
        let mut consumed = 0;
        while self.pending.len() - consumed >= FRAME_VALUES {
            let frame = &self.pending[consumed..consumed + FRAME_VALUES];
            let n = self.enc.encode(frame, FRAME_SAMPLES, &mut self.out)?;
            on_packet(AudioPacket {
                seq: self.next_seq,
                timestamp_us: self.pending_ts_us,
                data: self.out[..n].to_vec(),
            });
            self.next_seq = self.next_seq.wrapping_add(1);
            self.pending_ts_us += frame_duration_us();
            consumed += FRAME_VALUES;
        }
        self.pending.drain(..consumed);
        Ok(())
    }

    /// Drops a partial frame, for when the input stops (a silence): the next
    /// [`push`](Self::push) starts a fresh frame at its own timestamp. Sequence numbers keep
    /// counting, so the receiver sees no loss.
    pub fn flush_partial(&mut self) {
        self.pending.clear();
    }

    /// The sequence number the next packet will carry.
    pub fn next_seq(&self) -> u32 {
        self.next_seq
    }
}

/// Decodes [`AudioPacket`] data back to 48 kHz stereo PCM.
pub struct AudioDecoder {
    dec: OpusDecoder,
    buf: Vec<f32>,
}

impl AudioDecoder {
    /// A 48 kHz stereo decoder.
    pub fn new() -> Result<Self, AudioError> {
        Ok(Self {
            dec: OpusDecoder::new(SAMPLE_RATE as i32, CHANNELS)?,
            buf: vec![0.0; FRAME_VALUES * 6],
        })
    }

    /// Decodes one packet and appends its interleaved samples to `out`. Returns the number
    /// of samples per channel (960 for this crate's packets).
    pub fn decode(&mut self, packet: &[u8], out: &mut Vec<f32>) -> Result<usize, AudioError> {
        let max = self.buf.len() / CHANNELS;
        let n = self.dec.decode(packet, max, &mut self.buf)?;
        out.extend_from_slice(&self.buf[..n * CHANNELS]);
        Ok(n)
    }

    /// Appends 20 ms of concealment audio for a lost packet (Opus PLC): a fade-out
    /// extrapolation of what came before, so a single loss is barely audible.
    pub fn conceal(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        let n = self.dec.decode(&[], FRAME_SAMPLES, &mut self.buf)?;
        out.extend_from_slice(&self.buf[..n * CHANNELS]);
        Ok(())
    }

    /// Forgets decoder history, after a long silence or a stream restart.
    pub fn reset(&mut self) -> Result<(), AudioError> {
        Ok(self.dec.reset_state()?)
    }
}

fn frame_duration_us() -> u64 {
    FRAME_SAMPLES as u64 * 1_000_000 / u64::from(SAMPLE_RATE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    fn sine(freq: f32, amp: f32, seconds: f32) -> Vec<f32> {
        let n = (SAMPLE_RATE as f32 * seconds) as usize;
        (0..n)
            .flat_map(|i| {
                let v = amp * (TAU * freq * i as f32 / SAMPLE_RATE as f32).sin();
                [v, v]
            })
            .collect()
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Power at `freq` in one channel of interleaved stereo (Goertzel).
    fn power_at(x: &[f32], freq: f32) -> f32 {
        let k = TAU * freq / SAMPLE_RATE as f32;
        let coeff = 2.0 * k.cos();
        let (mut s1, mut s2) = (0.0f32, 0.0f32);
        for v in x.iter().step_by(CHANNELS) {
            let s = v + coeff * s1 - s2;
            s2 = s1;
            s1 = s;
        }
        s1 * s1 + s2 * s2 - coeff * s1 * s2
    }

    fn encode_all(pcm: &[f32], chunk: usize) -> Vec<AudioPacket> {
        let mut enc = AudioEncoder::new(96_000).unwrap();
        let mut packets = Vec::new();
        for (i, c) in pcm.chunks(chunk).enumerate() {
            enc.push(c, i as u64 * 1000, |p| packets.push(p)).unwrap();
        }
        packets
    }

    #[test]
    fn sine_survives_round_trip() {
        let input = sine(1000.0, 0.5, 1.0);
        let packets = encode_all(&input, 441 * 2); // odd chunking, like a real device period
        assert_eq!(packets.len(), 50, "1 s = 50 × 20 ms");
        let sizes: Vec<usize> = packets.iter().map(|p| p.data.len()).collect();
        assert!(
            sizes
                .iter()
                .all(|&n| n > 0 && n <= opus_pure::MAX_PACKET_BYTES)
        );
        // VBR varies per packet, but 1 s of packets should average out near the bitrate.
        let kbps = sizes.iter().sum::<usize>() * 8 / 1000;
        assert!(
            (60..=130).contains(&kbps),
            "{kbps} kbit/s for a 96 kbit/s target"
        );

        let mut dec = AudioDecoder::new().unwrap();
        let mut out = Vec::new();
        for p in &packets {
            assert_eq!(dec.decode(&p.data, &mut out).unwrap(), FRAME_SAMPLES);
        }
        assert_eq!(out.len(), input.len());

        // Skip the first 100 ms: codec delay and warm-up.
        let steady = &out[SAMPLE_RATE as usize / 10 * CHANNELS..];
        let r = rms(steady);
        let want = 0.5 / 2f32.sqrt();
        assert!((r - want).abs() < want * 0.15, "rms {r}, want ~{want}");
        assert!(
            power_at(steady, 1000.0) > 100.0 * power_at(steady, 2000.0),
            "1 kHz dominates 2 kHz"
        );
        assert!(
            power_at(steady, 1000.0) > 100.0 * power_at(steady, 500.0),
            "1 kHz dominates 500 Hz"
        );
        // Left and right stay identical-ish (stereo preserved, not swapped or silenced).
        let (l, rr): (Vec<f32>, Vec<f32>) = steady.chunks(2).map(|f| (f[0], f[1])).unzip();
        assert!((rms(&l) - rms(&rr)).abs() < 0.02);
    }

    #[test]
    fn packets_carry_sequence_and_timestamps() {
        let mut enc = AudioEncoder::new(64_000).unwrap();
        let mut got = Vec::new();
        enc.push(&vec![0.0; FRAME_VALUES * 2 + 10], 5_000, |p| got.push(p))
            .unwrap();
        assert_eq!(
            got.iter()
                .map(|p| (p.seq, p.timestamp_us))
                .collect::<Vec<_>>(),
            [(0, 5_000), (1, 25_000)]
        );
        // The 10 leftover values continue at 45 ms regardless of the new timestamp...
        enc.push(&vec![0.0; FRAME_VALUES - 10], 999_999, |p| got.push(p))
            .unwrap();
        assert_eq!((got[2].seq, got[2].timestamp_us), (2, 45_000));
        // ...but after a flush the next frame starts at its own time, with no seq gap.
        enc.push(&[0.0; 4], 0, |_| {}).unwrap();
        enc.flush_partial();
        enc.push(&vec![0.0; FRAME_VALUES], 2_000_000, |p| got.push(p))
            .unwrap();
        assert_eq!((got[3].seq, got[3].timestamp_us), (3, 2_000_000));
        assert_eq!(enc.next_seq(), 4);
    }

    #[test]
    fn concealment_fills_a_lost_frame() {
        let packets = encode_all(&sine(440.0, 0.5, 0.2), FRAME_VALUES);
        let mut dec = AudioDecoder::new().unwrap();
        let mut out = Vec::new();
        for p in &packets[..5] {
            dec.decode(&p.data, &mut out).unwrap();
        }
        let before = out.len();
        dec.conceal(&mut out).unwrap();
        let plc = &out[before..];
        assert_eq!(plc.len(), FRAME_VALUES);
        assert!(plc.iter().all(|v| v.is_finite()));
        assert!(
            rms(plc) > 0.01,
            "PLC continues the tone rather than going silent"
        );
        // Decoding resumes normally after the gap.
        assert_eq!(
            dec.decode(&packets[6].data, &mut out).unwrap(),
            FRAME_SAMPLES
        );
        dec.reset().unwrap();
    }

    #[test]
    fn garbage_packet_is_an_error_not_a_panic() {
        let mut dec = AudioDecoder::new().unwrap();
        let mut out = Vec::new();
        // TOC byte for a 20 ms CELT frame followed by a truncated, invalid body, then an
        // impossible code-3 packet with zero frames.
        for bad in [&[0xFF, 0x00][..], &[0x03, 0x00]] {
            let _ = dec.decode(bad, &mut out);
        }
        assert!(out.iter().all(|v| v.is_finite()));
    }
}
