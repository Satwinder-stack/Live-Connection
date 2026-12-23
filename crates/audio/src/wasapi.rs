//! WASAPI loopback capture and render threads. All `unsafe` in the crate lives here.
//!
//! Both threads poll in shared mode with `AUTOCONVERTPCM`, so Windows converts between the
//! device's mix format and 48 kHz stereo float. Polling every few milliseconds is simpler
//! than event mode, which loopback capture does not reliably signal on older Windows 10.
//! If the device fails (unplugged, default device changed), the thread reopens the current
//! default device after a short pause.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioCaptureClient,
    IAudioClient, IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    eConsole, eRender,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};

use crate::{
    AudioDecoder, AudioEncoder, AudioError, AudioPacket, CHANNELS, CaptureConfig, FRAME_SAMPLES,
    JitterBuffer, JitterOutput, JitterStats, PlayerConfig, SAMPLE_RATE,
};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
/// Capture buffer: 100 ms, in 100 ns units.
const CAPTURE_BUFFER_HNS: i64 = 1_000_000;
/// Render buffer: 40 ms. Small, because the jitter buffer already holds the slack.
const RENDER_BUFFER_HNS: i64 = 400_000;
const POLL: Duration = Duration::from_millis(5);
const REOPEN_DELAY: Duration = Duration::from_millis(500);
/// Keep at least this much queued on the render device, padding with silence if needed.
const RENDER_MIN_QUEUED: u32 = SAMPLE_RATE / 100; // 10 ms

fn dev_err(context: &str, e: windows::core::Error) -> AudioError {
    AudioError::Device(format!("{context}: {e}"))
}

fn stream_format() -> WAVEFORMATEX {
    let block_align = (CHANNELS * 4) as u16;
    WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
        nChannels: CHANNELS as u16,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(block_align),
        nBlockAlign: block_align,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// COM for the current thread, uninitialised on drop. Declare it before any COM object so
/// it drops after them.
struct Com;

impl Com {
    fn init() -> Result<Self, AudioError> {
        // SAFETY: called once at the start of a thread this crate owns.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|e| dev_err("CoInitializeEx", e))?;
        Ok(Com)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: pairs with the successful CoInitializeEx in `init`, on the same thread.
        unsafe { CoUninitialize() };
    }
}

/// Opens an `IAudioClient` on the default render device, initialised for 48 kHz stereo
/// float in shared mode, plus `flags`.
fn open_default_render_client(flags: u32, buffer_hns: i64) -> Result<IAudioClient, AudioError> {
    // SAFETY: COM is initialised on this thread (callers hold a `Com`). Pointers passed are
    // to live locals.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
                .map_err(|e| dev_err("device enumerator", e))?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|e| dev_err("no default output device", e))?;
        let client: IAudioClient = device
            .Activate(CLSCTX_ALL, None)
            .map_err(|e| dev_err("activate", e))?;
        let format = stream_format();
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                flags
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                buffer_hns,
                0,
                &format,
                None,
            )
            .map_err(|e| dev_err("initialize", e))?;
        Ok(client)
    }
}

/// Spawns `body` on a named thread and waits until it reports that its device is open.
fn spawn_device_thread(
    name: &str,
    body: impl FnOnce(SyncSender<Result<(), AudioError>>) + Send + 'static,
) -> Result<JoinHandle<()>, AudioError> {
    let (ready_tx, ready_rx) = mpsc::sync_channel(1);
    let handle = thread::Builder::new()
        .name(name.into())
        .spawn(move || body(ready_tx))
        .map_err(|e| AudioError::Device(format!("spawn thread: {e}")))?;
    match ready_rx.recv() {
        Ok(Ok(())) => Ok(handle),
        Ok(Err(e)) => {
            let _ = handle.join();
            Err(e)
        }
        Err(_) => {
            let _ = handle.join();
            Err(AudioError::Device(format!(
                "{name} thread ended during start"
            )))
        }
    }
}

/// Runs `session` until `stop`, reopening the device after failures. The first open's
/// result goes to `ready`; later failures are logged.
fn run_with_reopen(
    stop: &AtomicBool,
    ready: SyncSender<Result<(), AudioError>>,
    what: &str,
    mut session: impl FnMut(&mut dyn FnMut()) -> Result<(), AudioError>,
) {
    let _com = match Com::init() {
        Ok(c) => c,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let mut ready = Some(ready);
    while !stop.load(Ordering::Relaxed) {
        let mut opened = || {
            if let Some(r) = ready.take() {
                let _ = r.send(Ok(()));
            }
        };
        if let Err(e) = session(&mut opened) {
            if let Some(r) = ready.take() {
                let _ = r.send(Err(e));
                return;
            }
            tracing::warn!("{what}: {e}; reopening the default device");
            sleep_unless_stopped(stop, REOPEN_DELAY);
        }
    }
}

fn sleep_unless_stopped(stop: &AtomicBool, total: Duration) {
    let step = Duration::from_millis(20);
    let mut slept = Duration::ZERO;
    while slept < total && !stop.load(Ordering::Relaxed) {
        thread::sleep(step);
        slept += step;
    }
}

// ---------------------------------------------------------------- capture (host)

pub(crate) struct CaptureThread {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl CaptureThread {
    pub(crate) fn start(
        config: CaptureConfig,
        mut on_packet: Box<dyn FnMut(AudioPacket) + Send>,
    ) -> Result<Self, AudioError> {
        let mut encoder = AudioEncoder::new(config.bitrate_bps)?;
        let stop = Arc::new(AtomicBool::new(false));
        let stop_t = stop.clone();
        let handle = spawn_device_thread("opendesk-audio-capture", move |ready| {
            let mut qpc_origin: Option<u64> = None;
            run_with_reopen(&stop_t, ready, "audio capture", |opened| {
                capture_session(
                    &stop_t,
                    opened,
                    &mut encoder,
                    &mut qpc_origin,
                    &mut *on_packet,
                )
            });
        })?;
        Ok(Self {
            stop,
            handle: Some(handle),
        })
    }
}

impl Drop for CaptureThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn capture_session(
    stop: &AtomicBool,
    opened: &mut dyn FnMut(),
    encoder: &mut AudioEncoder,
    qpc_origin: &mut Option<u64>,
    on_packet: &mut dyn FnMut(AudioPacket),
) -> Result<(), AudioError> {
    let client = open_default_render_client(AUDCLNT_STREAMFLAGS_LOOPBACK, CAPTURE_BUFFER_HNS)?;
    // SAFETY: `client` is initialised; COM is initialised on this thread.
    let capture: IAudioCaptureClient =
        unsafe { client.GetService() }.map_err(|e| dev_err("capture service", e))?;
    // SAFETY: as above.
    unsafe { client.Start() }.map_err(|e| dev_err("start", e))?;
    opened();

    let mut pcm: Vec<f32> = Vec::new();
    let mut idle_polls = 0u32;
    let result = (|| {
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(POLL);
            let mut got_any = false;
            loop {
                // SAFETY: the client is started.
                let next = unsafe { capture.GetNextPacketSize() }
                    .map_err(|e| dev_err("packet size", e))?;
                if next == 0 {
                    break;
                }
                let (mut data, mut frames, mut flags, mut qpc) =
                    (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                // SAFETY: out-pointers are live locals; the buffer is released below before
                // the next GetBuffer.
                unsafe {
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut qpc))
                }
                .map_err(|e| dev_err("get buffer", e))?;
                pcm.clear();
                let values = frames as usize * CHANNELS;
                if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    pcm.resize(values, 0.0);
                } else {
                    // SAFETY: WASAPI hands `frames` frames in our requested format (stereo f32),
                    // valid until ReleaseBuffer.
                    pcm.extend_from_slice(unsafe {
                        std::slice::from_raw_parts(data as *const f32, values)
                    });
                }
                // SAFETY: releases exactly the frames we were given.
                unsafe { capture.ReleaseBuffer(frames) }
                    .map_err(|e| dev_err("release buffer", e))?;

                // QPC position is in 100 ns units; timestamps are relative to the first.
                let origin = *qpc_origin.get_or_insert(qpc);
                let ts_us = qpc.saturating_sub(origin) / 10;
                encoder.push(&pcm, ts_us, &mut *on_packet)?;
                got_any = true;
            }
            // Windows delivers nothing while nothing plays. After a frame's worth of quiet,
            // drop the partial frame so the next sound starts on its own timestamp.
            idle_polls = if got_any { 0 } else { idle_polls + 1 };
            if idle_polls as usize * POLL.as_millis() as usize >= crate::FRAME_MS as usize {
                encoder.flush_partial();
            }
        }
        Ok(())
    })();
    // SAFETY: stopping a started client; harmless if it already failed.
    let _ = unsafe { client.Stop() };
    result
}

// ---------------------------------------------------------------- playback (controller)

pub(crate) struct PlaybackThread {
    jitter: Arc<Mutex<JitterBuffer>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl PlaybackThread {
    pub(crate) fn start(config: PlayerConfig) -> Result<Self, AudioError> {
        let jitter = Arc::new(Mutex::new(JitterBuffer::new(config.jitter)));
        let mut decoder = AudioDecoder::new()?;
        let stop = Arc::new(AtomicBool::new(false));
        let (stop_t, jitter_t) = (stop.clone(), jitter.clone());
        let handle = spawn_device_thread("opendesk-audio-playback", move |ready| {
            run_with_reopen(&stop_t, ready, "audio playback", |opened| {
                playback_session(&stop_t, opened, &jitter_t, &mut decoder)
            });
        })?;
        Ok(Self {
            jitter,
            stop,
            handle: Some(handle),
        })
    }

    pub(crate) fn push(&self, packet: AudioPacket) {
        self.jitter
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(packet);
    }

    pub(crate) fn stats(&self) -> JitterStats {
        self.jitter
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .stats()
    }
}

impl Drop for PlaybackThread {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn playback_session(
    stop: &AtomicBool,
    opened: &mut dyn FnMut(),
    jitter: &Mutex<JitterBuffer>,
    decoder: &mut AudioDecoder,
) -> Result<(), AudioError> {
    let client = open_default_render_client(0, RENDER_BUFFER_HNS)?;
    // SAFETY: `client` is initialised; COM is initialised on this thread.
    let (render, buffer_frames): (IAudioRenderClient, u32) = unsafe {
        (
            client
                .GetService()
                .map_err(|e| dev_err("render service", e))?,
            client
                .GetBufferSize()
                .map_err(|e| dev_err("buffer size", e))?,
        )
    };
    // Decoded audio waiting for room on the device, interleaved stereo.
    let mut queue: std::collections::VecDeque<f32> = std::collections::VecDeque::new();
    let mut decoded: Vec<f32> = Vec::with_capacity(FRAME_SAMPLES * CHANNELS * 2);
    let mut started = false;

    let result = (|| {
        while !stop.load(Ordering::Relaxed) {
            // SAFETY: the client is initialised.
            let padding =
                unsafe { client.GetCurrentPadding() }.map_err(|e| dev_err("padding", e))?;
            let room = buffer_frames.saturating_sub(padding);

            // Pull 20 ms frames from the jitter buffer until the device's free space is covered.
            let mut underrun = false;
            while queue.len() < room as usize * CHANNELS {
                let next = jitter.lock().unwrap_or_else(|p| p.into_inner()).pop();
                decoded.clear();
                match next {
                    JitterOutput::Packet(p) => {
                        if let Err(e) = decoder.decode(&p.data, &mut decoded) {
                            tracing::debug!("bad audio packet {}: {e}", p.seq);
                            decoder.conceal(&mut decoded)?;
                        }
                    }
                    JitterOutput::Lost => decoder.conceal(&mut decoded)?,
                    JitterOutput::Underrun => {
                        underrun = true;
                        break;
                    }
                }
                queue.extend(decoded.iter().copied());
            }

            let mut frames = (queue.len() / CHANNELS).min(room as usize) as u32;
            // With nothing to play, keep a little silence queued so the device never starves.
            let silence = underrun && frames == 0 && padding < RENDER_MIN_QUEUED;
            if silence {
                frames = RENDER_MIN_QUEUED.min(room);
            }
            if frames > 0 {
                // SAFETY: `frames <= room`; the buffer holds `frames` stereo f32 frames
                // until ReleaseBuffer.
                unsafe {
                    let dst = render
                        .GetBuffer(frames)
                        .map_err(|e| dev_err("get buffer", e))?
                        as *mut f32;
                    let flags = if silence {
                        AUDCLNT_BUFFERFLAGS_SILENT.0 as u32
                    } else {
                        let out = std::slice::from_raw_parts_mut(dst, frames as usize * CHANNELS);
                        for (o, v) in out
                            .iter_mut()
                            .zip(queue.drain(..frames as usize * CHANNELS))
                        {
                            *o = v.clamp(-1.0, 1.0);
                        }
                        0
                    };
                    render
                        .ReleaseBuffer(frames, flags)
                        .map_err(|e| dev_err("release buffer", e))?;
                }
                if !started {
                    // SAFETY: start after the first write so playback begins with data queued.
                    unsafe { client.Start() }.map_err(|e| dev_err("start", e))?;
                    started = true;
                    opened();
                }
            } else if !started {
                // SAFETY: nothing to write yet; start anyway so `opened` reports success.
                unsafe { client.Start() }.map_err(|e| dev_err("start", e))?;
                started = true;
                opened();
            }
            thread::sleep(POLL);
        }
        Ok(())
    })();
    // SAFETY: stopping the client; harmless if it never started.
    let _ = unsafe { client.Stop() };
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn stream_format_is_48k_stereo_float() {
        let f = stream_format();
        let (rate, ch, bits, align, avg) = (
            f.nSamplesPerSec,
            f.nChannels,
            f.wBitsPerSample,
            f.nBlockAlign,
            f.nAvgBytesPerSec,
        );
        assert_eq!((rate, ch, bits, align, avg), (48_000, 2, 32, 8, 384_000));
    }

    /// Records 2 s of whatever this PC is playing and reports the packets. Captures audio
    /// silently (nothing is played); start some sound first to see non-silent packets.
    /// Run: `cargo test -p opendesk-audio -- --ignored live_capture --nocapture`
    #[test]
    #[ignore = "uses the real output device"]
    fn live_capture() {
        let packets = Arc::new(Mutex::new(Vec::new()));
        let p = packets.clone();
        let cap = crate::AudioCapture::start(CaptureConfig::default(), move |pkt| {
            p.lock().unwrap().push(pkt)
        })
        .unwrap();
        thread::sleep(Duration::from_secs(2));
        let t = Instant::now();
        drop(cap);
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "drop stops promptly"
        );
        let packets = packets.lock().unwrap();
        println!(
            "{} packets, {} bytes",
            packets.len(),
            packets.iter().map(|p| p.data.len()).sum::<usize>()
        );
    }

    /// PLAYS SOUND: a 440 Hz tone for 1 s through the default output device.
    /// Run: `cargo test -p opendesk-audio -- --ignored live_playback --nocapture`
    #[test]
    #[ignore = "plays sound on the real output device"]
    fn live_playback() {
        let pcm: Vec<f32> = (0..SAMPLE_RATE as usize)
            .flat_map(|i| {
                let v = 0.2 * (std::f32::consts::TAU * 440.0 * i as f32 / SAMPLE_RATE as f32).sin();
                [v, v]
            })
            .collect();
        let mut enc = AudioEncoder::new(96_000).unwrap();
        let mut packets = Vec::new();
        enc.push(&pcm, 0, |p| packets.push(p)).unwrap();

        let player = crate::AudioPlayer::start(PlayerConfig::default()).unwrap();
        for p in packets {
            player.push(p);
            thread::sleep(Duration::from_millis(20));
        }
        thread::sleep(Duration::from_millis(200));
        println!("{:?}", player.stats());
    }
}
