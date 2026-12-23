//! Session sound: what the host's speakers play, heard on the controlling computer.
//!
//! The host captures its output mix (WASAPI loopback, never the microphone) only while its
//! user allows it (`Permissions::audio`), and sends each 20 ms Opus packet as one QUIC
//! datagram. Datagrams are not retransmitted, so a lost packet costs 20 ms of concealed sound
//! instead of delaying everything behind it. The controller opens its speakers only when the
//! first packet arrives, and can mute locally.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use opendesk_audio::{AudioCapture, AudioPacket, AudioPlayer, CaptureConfig, PlayerConfig};
use opendesk_proto::{AudioDatagram, MAX_AUDIO_PAYLOAD};
use quinn::Connection;

/// Host side: captures and sends sound while enabled.
pub struct HostAudio {
    conn: Connection,
    capture: Option<AudioCapture>,
}

impl HostAudio {
    pub fn new(conn: Connection) -> Self {
        HostAudio { conn, capture: None }
    }

    /// Starts or stops capturing to match the permission. Opening and closing the device
    /// blocks briefly, so it runs off the async worker's hot path.
    pub fn set_enabled(&mut self, on: bool) {
        match (on, self.capture.is_some()) {
            (true, false) => {
                let conn = self.conn.clone();
                let started = tokio::task::block_in_place(|| {
                    AudioCapture::start(CaptureConfig::default(), move |p| {
                        if p.data.len() > MAX_AUDIO_PAYLOAD {
                            return;
                        }
                        let d = AudioDatagram { seq: p.seq, timestamp_us: p.timestamp_us, data: &p.data };
                        // Fails only when the connection is gone or the peer refuses datagrams;
                        // the session notices the first on its own.
                        let _ = conn.send_datagram(d.encode().into());
                    })
                });
                match started {
                    Ok(c) => {
                        tracing::info!("sharing this computer's sound");
                        self.capture = Some(c);
                    }
                    Err(e) => tracing::warn!("sound cannot be shared: {e}"),
                }
            }
            (false, true) => {
                let c = self.capture.take();
                tokio::task::block_in_place(move || {
                    // Stopping capture blocks briefly (it joins its thread).
                    let _stopped = c;
                });
                tracing::info!("stopped sharing this computer's sound");
            }
            _ => {}
        }
    }
}

impl Drop for HostAudio {
    fn drop(&mut self) {
        if self.capture.is_some() {
            self.set_enabled(false);
        }
    }
}

/// Controller side: plays the host's sound until the connection ends. `muted` is the local
/// mute switch; while it is set the speakers are released and packets are discarded.
/// Returns the reason the connection ended.
pub async fn play(conn: Connection, muted: Arc<AtomicBool>) -> String {
    let mut player: Option<AudioPlayer> = None;
    let mut unavailable = false;
    let mut first = true;
    loop {
        let buf = match conn.read_datagram().await {
            Ok(b) => b,
            Err(e) => {
                release(&mut player);
                return super::close_reason(&e);
            }
        };
        if first {
            first = false;
            tracing::info!("receiving the other computer's sound");
        }
        if muted.load(Ordering::Relaxed) {
            release(&mut player);
            continue;
        }
        let Some(d) = AudioDatagram::decode(&buf) else {
            tracing::debug!(len = buf.len(), "ignored a malformed datagram");
            continue;
        };
        if player.is_none() && !unavailable {
            match tokio::task::block_in_place(|| AudioPlayer::start(PlayerConfig::default())) {
                Ok(p) => {
                    tracing::info!("playing the other computer's sound");
                    player = Some(p);
                }
                Err(e) => {
                    // No output device: keep the session, just without sound.
                    tracing::warn!("cannot play the other computer's sound: {e}");
                    unavailable = true;
                }
            }
        }
        if let Some(p) = &player {
            p.push(AudioPacket { seq: d.seq, timestamp_us: d.timestamp_us, data: d.data.to_vec() });
        }
    }
}

fn release(player: &mut Option<AudioPlayer>) {
    if let Some(p) = player.take() {
        tokio::task::block_in_place(|| drop(p));
    }
}
