//! Session audio: what the host PC plays, heard on the controlling PC.
//!
//! - **Host:** [`AudioCapture`] records the default output device through WASAPI loopback
//!   (the mix the user hears, not the microphone), encodes it to Opus and hands out
//!   [`AudioPacket`]s through a callback. Nothing is captured until `start` is called; the
//!   caller gates that behind the session's audio permission.
//! - **Controller:** [`AudioPlayer`] takes those packets in any order, smooths network jitter
//!   with a [`JitterBuffer`], decodes (concealing lost packets with Opus PLC) and plays them on
//!   the default output device.
//!
//! The crate knows nothing about the network: carry [`AudioPacket`] however you like (it
//! derives serde). Audio is always 48 kHz stereo in 20 ms Opus frames.
//!
//! ## Choices
//! - **Opus: `opus-pure`**, a pure-Rust port checked byte-exact against libopus. The usual
//!   `audiopus_sys` builds libopus with cmake, which is not on PATH on a standard Windows dev
//!   machine; `opus-pure` adds no build prerequisite.
//! - **WASAPI: the `windows` crate directly**, at the version `opendesk-input` already uses,
//!   rather than a wrapper crate. Shared mode with `AUTOCONVERTPCM` makes Windows convert the
//!   device's mix format to 48 kHz stereo float for us, so there is no resampler here.

mod codec;
#[cfg(target_os = "macos")]
mod coreaudio;
mod feed;
mod jitter;
#[cfg(target_os = "macos")]
mod sck;
#[cfg(windows)]
mod wasapi;

pub use codec::{AudioDecoder, AudioEncoder};
pub use jitter::{JitterBuffer, JitterConfig, JitterOutput, JitterStats};

use serde::{Deserialize, Serialize};

/// Sample rate of all audio in this crate, in Hz.
pub const SAMPLE_RATE: u32 = 48_000;
/// Channel count (interleaved stereo: L, R, L, R…).
pub const CHANNELS: usize = 2;
/// Duration of one Opus packet, in milliseconds.
pub const FRAME_MS: u32 = 20;
/// Samples per channel in one packet (960 at 48 kHz).
pub const FRAME_SAMPLES: usize = (SAMPLE_RATE / 1000 * FRAME_MS) as usize;
/// Default encoder bitrate: enough for music and game sound in stereo.
pub const DEFAULT_BITRATE_BPS: i32 = 96_000;

/// One 20 ms Opus packet, as sent from host to controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioPacket {
    /// Increases by one per packet and wraps at `u32::MAX`. Gaps mean lost packets.
    pub seq: u32,
    /// Capture time of the packet's first sample, in microseconds since capture started.
    /// It jumps forward across silences, during which Windows delivers no audio and no
    /// packets are sent.
    pub timestamp_us: u64,
    /// The Opus packet.
    pub data: Vec<u8>,
}

/// Why audio failed.
#[derive(Debug, thiserror::Error)]
pub enum AudioError {
    /// Opus encoding or decoding failed.
    #[error("opus: {0}")]
    Opus(String),
    /// An audio device call failed (no output device, device in exclusive use, …).
    #[error("audio device: {0}")]
    Device(String),
    /// macOS: the Screen Recording permission (needed for system audio) is not granted. We
    /// never prompt; the app asks only when the user clicks.
    #[error("screen recording permission is needed to capture system audio")]
    PermissionDenied,
    /// Not implemented on this platform (Windows and macOS are).
    #[error("audio is not supported on this platform")]
    Unsupported,
}

impl From<opus_pure::Error> for AudioError {
    fn from(e: opus_pure::Error) -> Self {
        Self::Opus(e.to_string())
    }
}

/// Host side: settings for [`AudioCapture`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureConfig {
    /// Opus bitrate in bits per second (64 000–96 000 suits voice and music).
    pub bitrate_bps: i32,
}

impl Default for CaptureConfig {
    fn default() -> Self {
        Self {
            bitrate_bps: DEFAULT_BITRATE_BPS,
        }
    }
}

/// Host side: captures what the PC plays and encodes it. Stops when dropped.
pub struct AudioCapture {
    /// Held only so that dropping `AudioCapture` stops the thread.
    #[cfg(windows)]
    _thread: wasapi::CaptureThread,
    #[cfg(target_os = "macos")]
    _stream: sck::CaptureStream,
}

impl AudioCapture {
    /// Starts capturing the default output device on a background thread and calls
    /// `on_packet` (on that thread) for every encoded packet.
    ///
    /// Returns once the device is open, so a missing device is reported here. If the default
    /// device changes or disappears later, capture reopens the new default by itself.
    pub fn start(
        config: CaptureConfig,
        on_packet: impl FnMut(AudioPacket) + Send + 'static,
    ) -> Result<Self, AudioError> {
        #[cfg(windows)]
        {
            Ok(Self {
                _thread: wasapi::CaptureThread::start(config, Box::new(on_packet))?,
            })
        }
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                _stream: sck::CaptureStream::start(config, Box::new(on_packet))?,
            })
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (config, on_packet);
            Err(AudioError::Unsupported)
        }
    }

    /// Stops capturing and waits for the thread to end. Same as dropping.
    pub fn stop(self) {}
}

/// Controller side: settings for [`AudioPlayer`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlayerConfig {
    /// Jitter buffer depth and limits.
    pub jitter: JitterConfig,
}

/// Controller side: plays packets from the host. Stops when dropped.
pub struct AudioPlayer {
    #[cfg(windows)]
    inner: wasapi::PlaybackThread,
    #[cfg(target_os = "macos")]
    inner: coreaudio::PlaybackUnit,
}

impl AudioPlayer {
    /// Opens the default output device and starts playing on a background thread. Until
    /// packets arrive it plays silence.
    pub fn start(config: PlayerConfig) -> Result<Self, AudioError> {
        #[cfg(windows)]
        {
            Ok(Self {
                inner: wasapi::PlaybackThread::start(config)?,
            })
        }
        #[cfg(target_os = "macos")]
        {
            Ok(Self {
                inner: coreaudio::PlaybackUnit::start(config)?,
            })
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = config;
            Err(AudioError::Unsupported)
        }
    }

    /// Queues a packet received from the host. Any order; duplicates and late packets are
    /// dropped. Never blocks for long (a short mutex hold).
    pub fn push(&self, packet: AudioPacket) {
        #[cfg(any(windows, target_os = "macos"))]
        self.inner.push(packet);
        #[cfg(not(any(windows, target_os = "macos")))]
        let _ = packet;
    }

    /// Jitter buffer counters, for diagnostics.
    pub fn stats(&self) -> JitterStats {
        #[cfg(any(windows, target_os = "macos"))]
        {
            self.inner.stats()
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            JitterStats::default()
        }
    }

    /// Stops playback and waits for the thread to end. Same as dropping.
    pub fn stop(self) {}
}
