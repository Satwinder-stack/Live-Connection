//! Turns jitter-buffer output into a steady stream of interleaved stereo samples for a
//! pull-style output device (Core Audio's render callback asks for N frames at a time).
//! Platform-independent so it is unit-tested everywhere.

#![cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]

use std::collections::VecDeque;
use std::sync::Mutex;

use crate::jitter::{JitterBuffer, JitterOutput};
use crate::{AudioDecoder, AudioError};

/// Decoded samples waiting to be played, plus the decoder that makes them.
pub(crate) struct Feeder {
    decoder: AudioDecoder,
    queue: VecDeque<f32>,
    scratch: Vec<f32>,
}

impl Feeder {
    pub(crate) fn new() -> Result<Self, AudioError> {
        Ok(Self { decoder: AudioDecoder::new()?, queue: VecDeque::new(), scratch: Vec::new() })
    }

    /// Fills `out` (interleaved stereo f32) completely: decoded audio while the jitter buffer
    /// has it, concealment for lost packets, silence on underrun. Never blocks: if the jitter
    /// buffer is locked by a `push`, the rest of `out` is silence this time. Returns the
    /// number of samples that were real or concealed audio (not silence).
    pub(crate) fn fill(&mut self, jitter: &Mutex<JitterBuffer>, out: &mut [f32]) -> usize {
        while self.queue.len() < out.len() {
            let next = match jitter.try_lock() {
                Ok(mut j) => j.pop(),
                Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner().pop(),
                Err(std::sync::TryLockError::WouldBlock) => break,
            };
            self.scratch.clear();
            let ok = match next {
                JitterOutput::Packet(p) => {
                    self.decoder.decode(&p.data, &mut self.scratch).is_ok()
                        || self.decoder.conceal(&mut self.scratch).is_ok()
                }
                JitterOutput::Lost => self.decoder.conceal(&mut self.scratch).is_ok(),
                JitterOutput::Underrun => break,
            };
            if !ok {
                break;
            }
            self.queue.extend(self.scratch.iter().copied());
        }
        let n = self.queue.len().min(out.len());
        for (o, v) in out.iter_mut().zip(self.queue.drain(..n)) {
            *o = v.clamp(-1.0, 1.0);
        }
        out[n..].fill(0.0);
        n
    }
}

/// Planar left/right → interleaved stereo.
pub(crate) fn interleave(l: &[f32], r: &[f32], out: &mut Vec<f32>) {
    let n = l.len().min(r.len());
    out.reserve(n * crate::CHANNELS);
    for i in 0..n {
        out.push(l[i]);
        out.push(r[i]);
    }
}

/// Interleaved with `channels` channels → interleaved stereo (mono is duplicated, extra
/// channels are dropped).
pub(crate) fn from_interleaved(src: &[f32], channels: usize, out: &mut Vec<f32>) {
    for frame in src.chunks_exact(channels) {
        let l = frame[0];
        let r = if channels > 1 { frame[1] } else { l };
        out.push(l);
        out.push(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AudioEncoder, AudioPacket, CHANNELS, FRAME_SAMPLES, JitterConfig};

    fn packets(n: usize) -> Vec<AudioPacket> {
        let mut enc = AudioEncoder::new(96_000).unwrap();
        let pcm: Vec<f32> = (0..FRAME_SAMPLES * n)
            .flat_map(|i| {
                let v = 0.3 * (i as f32 * 0.05).sin();
                [v, v]
            })
            .collect();
        let mut out = Vec::new();
        enc.push(&pcm, 0, |p| out.push(p)).unwrap();
        out
    }

    #[test]
    fn underrun_gives_silence_and_audio_flows_after_buffering() {
        let jitter = Mutex::new(JitterBuffer::new(JitterConfig::default()));
        let mut f = Feeder::new().unwrap();
        let mut out = vec![1.0f32; 512 * CHANNELS];
        assert_eq!(f.fill(&jitter, &mut out), 0);
        assert!(out.iter().all(|v| *v == 0.0), "silence while empty");

        // 8 packets: under the 200 ms maximum, so none are dropped as overflow.
        for p in packets(8) {
            jitter.lock().unwrap().push(p);
        }
        // Pull in odd-sized chunks, as Core Audio does.
        let mut audio = 0;
        for _ in 0..30 {
            audio += f.fill(&jitter, &mut out[..471 * CHANNELS]);
        }
        assert!(audio > FRAME_SAMPLES * CHANNELS * 5, "{audio}");
    }

    #[test]
    fn sample_layouts_become_interleaved_stereo() {
        let mut out = Vec::new();
        interleave(&[1.0, 2.0, 3.0], &[-1.0, -2.0], &mut out);
        assert_eq!(out, [1.0, -1.0, 2.0, -2.0]);
        out.clear();
        from_interleaved(&[0.5, 0.25], 1, &mut out);
        assert_eq!(out, [0.5, 0.5, 0.25, 0.25], "mono is duplicated");
        out.clear();
        from_interleaved(&[1.0, 2.0, 9.0, 3.0, 4.0, 9.0], 3, &mut out);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0], "extra channels dropped");
    }

    #[test]
    fn a_held_lock_never_blocks_the_callback() {
        let jitter = Mutex::new(JitterBuffer::new(JitterConfig::default()));
        let mut f = Feeder::new().unwrap();
        let _held = jitter.lock().unwrap();
        let mut out = vec![1.0f32; 256 * CHANNELS];
        assert_eq!(f.fill(&jitter, &mut out), 0);
        assert!(out.iter().all(|v| *v == 0.0));
    }
}
