//! Video encoding for screen sharing.
//!
//! [`H264Encoder`] picks the best available backend, in order (see docs/decisions/ADR-002):
//! 1. a hardware H.264 encoder MFT through Media Foundation (NVENC, Quick Sync, AMF);
//! 2. the Microsoft software H.264 encoder MFT;
//! 3. openh264 (software, built from source), which works everywhere, including Windows "N"
//!    editions without Media Foundation.
//!
//! If a backend fails, during set-up or in the middle of a stream (a hardware encoder that stops
//! producing output, a driver reset...), the encoder moves on to the next one and the
//! next frame is a keyframe, so the viewer recovers by itself.
//!
//! Output is H.264 Annex B (start-code delimited), BT.709 limited range, no B-frames, low
//! latency, which WebCodecs in WebView2 decodes in hardware. Every keyframe starts with SPS
//! and PPS, so the WebCodecs codec string can be read from it ([`avc1_codec_string`]). The
//! profile is constrained baseline where the encoder supports it, otherwise baseline or main.

mod annexb;
mod convert;
#[cfg(windows)]
mod mf;
mod nv12;
mod soft;

use std::collections::VecDeque;
use std::sync::Mutex;

pub use annexb::{Normalizer, avc1_codec_string, is_idr, nal, nal_type, nal_units};
pub use convert::{bgra_to_i420, output_size};
pub use nv12::{i420_to_nv12, i420_to_nv12_into, yuv420_size};

#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("video encoder error: {0}")]
    Encoder(String),
    #[error("invalid frame: {0}")]
    Frame(&'static str),
}

impl From<openh264::Error> for CodecError {
    fn from(e: openh264::Error) -> Self {
        CodecError::Encoder(e.to_string())
    }
}

/// One encoded access unit.
pub struct EncodedFrame {
    pub data: Vec<u8>,
    pub keyframe: bool,
    pub width: u32,
    pub height: u32,
}

/// Reasonable starting bitrate for screen content (bits per second).
/// The lowest rate [`H264Encoder::set_bitrate`] accepts; lower requests are raised to it.
pub const MIN_BITRATE: u32 = 100_000;

pub fn default_bitrate(width: u32, height: u32, fps: u32) -> u32 {
    // ~0.07 bits per pixel per frame, clamped: 1080p30 ≈ 4.4 Mbit/s.
    let bps = (width as f64 * height as f64 * fps as f64 * 0.07) as u32;
    bps.clamp(500_000, 20_000_000)
}

/// An encoder implementation [`H264Encoder`] can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Backend {
    /// Hardware encoder MFTs (NVENC, Quick Sync, AMF), best first.
    MediaFoundationHardware,
    /// The Microsoft software H.264 encoder MFT.
    MediaFoundationSoftware,
    /// openh264.
    OpenH264,
}

impl Backend {
    /// The order [`H264Encoder::new`] tries.
    pub const AUTO: [Backend; 3] = [
        Backend::MediaFoundationHardware,
        Backend::MediaFoundationSoftware,
        Backend::OpenH264,
    ];
}

/// Names of the registered Media Foundation H.264 encoders, `(name, is_hardware)`, hardware
/// first. For diagnostics and logs; empty outside Windows.
pub fn available_media_foundation_encoders() -> Vec<(String, bool)> {
    #[cfg(windows)]
    {
        mf::available_encoders()
    }
    #[cfg(not(windows))]
    {
        Vec::new()
    }
}

/// Result of trying one Media Foundation encoder ([`probe_media_foundation_encoders`]).
#[derive(Debug, Clone)]
pub struct EncoderProbe {
    /// The encoder's friendly name.
    pub name: String,
    /// True for a hardware MFT.
    pub hardware: bool,
    /// `Ok(description)` if it encoded test frames, `Err(reason)` otherwise.
    pub result: Result<String, String>,
}

/// Opens every registered Media Foundation H.264 encoder and encodes a few black frames with
/// it, to see which ones work on this PC (hybrid laptops list encoders for every GPU). Takes
/// up to about a second per encoder. For diagnostics; empty outside Windows.
pub fn probe_media_foundation_encoders(width: u32, height: u32) -> Vec<EncoderProbe> {
    #[cfg(windows)]
    {
        mf::probe(width, height)
    }
    #[cfg(not(windows))]
    {
        let _ = (width, height);
        Vec::new()
    }
}

enum Active {
    #[cfg(windows)]
    MediaFoundation(Box<mf::MfEncoder>),
    OpenH264(Box<soft::OpenH264Encoder>),
}

/// H.264 encoder with automatic backend selection and fallback (see the crate docs).
pub struct H264Encoder {
    width: u32,
    height: u32,
    fps: u32,
    bitrate: u32,
    /// Bound frame sizes with a 100 ms rate-control buffer (Media Foundation; see
    /// `mf::VBV_DIVISOR`). Always on outside tests.
    #[cfg_attr(not(windows), allow(dead_code))] // Media Foundation only
    keyframe_cap: bool,
    force_keyframe: bool,
    active: Option<Active>,
    backend_name: &'static str,
    hardware: bool,
    /// Backends not yet given up on; the front one is active or next.
    queue: VecDeque<Backend>,
    /// Next Media Foundation candidate to try, for software [0] and hardware [1].
    #[cfg_attr(not(windows), allow(dead_code))] // Media Foundation only
    next_mf: [usize; 2],
    normalizer: Normalizer,
    codec_string: Option<String>,
    fallbacks: u32,
    #[cfg(test)]
    fail_next: bool,
}

impl H264Encoder {
    /// Creates an encoder for `width`×`height` (even, non-zero) frames, trying hardware, then
    /// the Microsoft software encoder, then openh264.
    pub fn new(width: u32, height: u32, fps: u32, bitrate_bps: u32) -> Result<Self, CodecError> {
        Self::with_backends(width, height, fps, bitrate_bps, &Backend::AUTO)
    }

    /// Like [`H264Encoder::new`], restricted to `backends`, tried in the given order.
    pub fn with_backends(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        backends: &[Backend],
    ) -> Result<Self, CodecError> {
        Self::build(width, height, fps, bitrate_bps, backends, true)
    }

    fn build(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
        backends: &[Backend],
        keyframe_cap: bool,
    ) -> Result<Self, CodecError> {
        if width == 0 || height == 0 || !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(CodecError::Frame("dimensions must be even and non-zero"));
        }
        let mut encoder = H264Encoder {
            width,
            height,
            fps: fps.max(1),
            bitrate: bitrate_bps,
            keyframe_cap,
            force_keyframe: true,
            active: None,
            backend_name: "none",
            hardware: false,
            queue: backends.iter().copied().collect(),
            next_mf: [0, 0],
            normalizer: Normalizer::new(),
            codec_string: None,
            fallbacks: 0,
            #[cfg(test)]
            fail_next: false,
        };
        encoder.open_next()?;
        Ok(encoder)
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The backend in use, for logs and the UI: the Media Foundation encoder's name (e.g.
    /// "NVIDIA H.264 Encoder MFT", "H264 Encoder MFT") or "openh264". May change after a
    /// fallback.
    pub fn backend(&self) -> &'static str {
        self.backend_name
    }

    /// True if the backend in use is a hardware encoder.
    pub fn is_hardware(&self) -> bool {
        self.hardware
    }

    /// How many times a backend failed mid-stream and was replaced.
    pub fn fallbacks(&self) -> u32 {
        self.fallbacks
    }

    /// WebCodecs codec string (`avc1.PPCCLL`) of the stream, from the last keyframe's SPS.
    /// `None` before the first keyframe. It can change after a fallback.
    pub fn codec_string(&self) -> Option<&str> {
        self.codec_string.as_deref()
    }

    /// The current target bitrate, in bit/s.
    pub fn bitrate(&self) -> u32 {
        self.bitrate
    }

    /// Changes the target bitrate of the running encoder, for adapting to the network: the
    /// encoder is not recreated and no keyframe is forced, so the stream continues seamlessly
    /// and the new rate applies within a few frames.
    ///
    /// The rate-control buffer that bounds keyframe size is sized once, from the creation
    /// bitrate, and is left as it is here (a lower rate just gets a relatively larger buffer).
    ///
    /// Going *above* the bitrate the encoder was created with raises the Media Foundation
    /// peak, which makes Quick Sync and the Microsoft software encoder emit a keyframe. Create
    /// the encoder at the highest rate you intend to use and adapt downwards (and back up to it)
    /// for seamless changes.
    ///
    /// How well each backend follows (1080p, measured with `opendesk-bench --bitrate-steps`):
    /// Quick Sync within a few frames. openh264 follows, but its own rate control has a floor
    /// of about 1.5 Mbit/s on high-motion 1080p. The Microsoft software MFT accepts the
    /// change but keeps encoding near its starting rate at 1080p (it does follow at 640×360),
    /// so recreate it if the rate must really drop.
    ///
    /// The value is remembered even when this fails, and a backend opened later (after a
    /// fallback) starts with it.
    ///
    /// # Errors
    ///
    /// [`CodecError::Encoder`] if the active encoder refused the change. It keeps encoding at
    /// its previous rate.
    pub fn set_bitrate(&mut self, bitrate_bps: u32) -> Result<(), CodecError> {
        let bps = bitrate_bps.max(MIN_BITRATE);
        let old = std::mem::replace(&mut self.bitrate, bps);
        if bps == old {
            return Ok(());
        }
        match self.active.as_mut().expect("an encoder is always open") {
            #[cfg(windows)]
            Active::MediaFoundation(enc) => {
                if enc.set_bitrate(bps) {
                    Ok(())
                } else {
                    Err(CodecError::Encoder(format!(
                        "{} does not accept bitrate changes",
                        self.backend_name
                    )))
                }
            }
            Active::OpenH264(enc) => enc.set_bitrate(bps),
        }
    }

    /// The next encoded frame will be an IDR keyframe.
    pub fn request_keyframe(&mut self) {
        self.force_keyframe = true;
    }

    /// Encodes one I420 frame (`width*height*3/2` bytes). Returns `None` if the encoder
    /// produced no output for this frame.
    // Without Media Foundation (non-Windows) the only backend returns from inside the match,
    // so the fallback handling below is unreachable there.
    #[cfg_attr(
        not(windows),
        allow(unreachable_code, unused_assignments, unused_mut, clippy::never_loop)
    )]
    pub fn encode(&mut self, i420: Vec<u8>) -> Result<Option<EncodedFrame>, CodecError> {
        if i420.len() != yuv420_size(self.width, self.height) {
            return Err(CodecError::Frame("I420 buffer has the wrong size"));
        }
        let mut force = std::mem::take(&mut self.force_keyframe);
        loop {
            let result: Result<Option<(Vec<u8>, bool)>, CodecError> = match self
                .active
                .as_mut()
                .expect("an encoder is always open")
            {
                #[cfg(windows)]
                Active::MediaFoundation(enc) => {
                    #[cfg(test)]
                    let injected = std::mem::take(&mut self.fail_next);
                    #[cfg(not(test))]
                    let injected = false;
                    if injected {
                        Err(CodecError::Encoder("injected failure".into()))
                    } else {
                        enc.encode(&i420, force)
                            .map(|au| au.map(|au| self.normalizer.normalize(&au)))
                    }
                }
                Active::OpenH264(enc) => {
                    // The last resort: its errors are returned as they are.
                    let (data, keyframe) = enc.encode(i420, force)?;
                    return Ok(self.frame(data, keyframe));
                }
            };
            match result {
                Ok(Some((data, keyframe))) => return Ok(self.frame(data, keyframe)),
                Ok(None) => return Ok(None),
                Err(e) => {
                    tracing::warn!("{} failed ({e}); switching encoder", self.backend_name);
                    self.fallbacks += 1;
                    self.active = None;
                    self.open_next()?;
                    force = true;
                }
            }
        }
    }

    fn frame(&mut self, data: Vec<u8>, keyframe: bool) -> Option<EncodedFrame> {
        if data.is_empty() {
            return None;
        }
        if keyframe && let Some(codec) = avc1_codec_string(&data) {
            self.codec_string = Some(codec);
        }
        Some(EncodedFrame {
            data,
            keyframe,
            width: self.width,
            height: self.height,
        })
    }

    /// Opens the next working backend from the queue.
    fn open_next(&mut self) -> Result<(), CodecError> {
        let mut last_error = None;
        while let Some(&backend) = self.queue.front() {
            match backend {
                Backend::OpenH264 => {
                    self.queue.pop_front();
                    match soft::OpenH264Encoder::new(
                        self.width,
                        self.height,
                        self.fps,
                        self.bitrate,
                    ) {
                        Ok(enc) => {
                            self.activate(Active::OpenH264(Box::new(enc)), "openh264", false, &[]);
                            return Ok(());
                        }
                        Err(e) => last_error = Some(e),
                    }
                }
                Backend::MediaFoundationHardware | Backend::MediaFoundationSoftware => {
                    #[cfg(windows)]
                    {
                        let hardware = backend == Backend::MediaFoundationHardware;
                        let index = self.next_mf[usize::from(hardware)];
                        self.next_mf[usize::from(hardware)] += 1;
                        match mf::MfEncoder::open(
                            hardware,
                            index,
                            self.width,
                            self.height,
                            self.fps,
                            self.bitrate,
                            self.keyframe_cap,
                        ) {
                            Ok(Some(enc)) => {
                                let name = intern(enc.name());
                                tracing::info!(
                                    "H.264 encoder: {name} (hardware: {}, profile {})",
                                    enc.is_hardware(),
                                    enc.profile()
                                );
                                let header = enc.sequence_header().to_vec();
                                self.activate(
                                    Active::MediaFoundation(Box::new(enc)),
                                    name,
                                    hardware,
                                    &header,
                                );
                                return Ok(());
                            }
                            Ok(None) => {
                                self.queue.pop_front();
                            }
                            Err(e) => {
                                tracing::info!("skipping encoder: {e}");
                                last_error = Some(e);
                            }
                        }
                    }
                    #[cfg(not(windows))]
                    {
                        self.queue.pop_front();
                    }
                }
            }
        }
        Err(last_error
            .unwrap_or_else(|| CodecError::Encoder("no H.264 encoder is available".into())))
    }

    fn activate(
        &mut self,
        active: Active,
        name: &'static str,
        hardware: bool,
        sequence_header: &[u8],
    ) {
        self.active = Some(active);
        self.backend_name = name;
        self.hardware = hardware;
        self.normalizer = Normalizer::new();
        self.normalizer.seed(sequence_header);
        self.force_keyframe = true;
    }
}

/// Encoder names live for the whole program (there are only a handful), so `backend()` can
/// hand out `&'static str`.
#[cfg_attr(not(windows), allow(dead_code))]
fn intern(name: &str) -> &'static str {
    static NAMES: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&known) = names.iter().find(|&&n| n == name) {
        return known;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.push(leaked);
    leaked
}

#[cfg(test)]
mod tests {
    use openh264::OpenH264API;
    use openh264::decoder::Decoder;
    use openh264::encoder::{
        BitRate, Complexity, Encoder, EncoderConfig, FrameRate, Profile, RateControlMode, UsageType,
    };
    use openh264::formats::{YUVBuffer, YUVSource};

    use super::*;

    #[test]
    #[ignore = "timing experiment; run with --release --ignored --nocapture"]
    fn bench_threads_synthetic() {
        let (w, h) = (1920u32, 1080u32);
        // Busy, moving content (worst case, like video or a game).
        let frames: Vec<Vec<u8>> = (0..30u32).map(|f| busy_i420(w, h, f)).collect();
        bench_configs(&frames, w, h);
    }

    #[test]
    #[ignore = "timing experiment on the real primary screen; run with --release --ignored --nocapture"]
    fn bench_threads_real_screen() {
        let cap = opendesk_capture::ScreenCapture::primary(30).unwrap();
        let mut frames = Vec::new();
        let (mut w, mut h) = (0, 0);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(4);
        while frames.len() < 60 && std::time::Instant::now() < until {
            if let Some(f) = cap
                .frames()
                .take(std::time::Duration::from_millis(100))
                .unwrap()
            {
                let (i420, ow, oh) = bgra_to_i420(&f.data, f.width, f.height, 1920);
                (w, h) = (ow, oh);
                frames.push(i420);
            }
        }
        println!("captured {} frames at {w}x{h}", frames.len());
        assert!(
            !frames.is_empty(),
            "the screen did not change during capture"
        );
        bench_configs(&frames, w, h);
    }

    /// Times every available backend at 1920x1080 on synthetic busy frames.
    #[test]
    #[ignore = "timing experiment; run with --release --ignored --nocapture bench_backends"]
    fn bench_backends_1080p() {
        let (w, h) = (1920u32, 1080u32);
        let frames: Vec<Vec<u8>> = (0..60u32).map(|f| busy_i420(w, h, f)).collect();
        println!(
            "registered MF encoders: {:?}",
            available_media_foundation_encoders()
        );
        for backend in Backend::AUTO {
            let Ok(mut enc) =
                H264Encoder::with_backends(w, h, 30, default_bitrate(w, h, 30), &[backend])
            else {
                println!("{backend:?}: not available");
                continue;
            };
            let name = enc.backend();
            let (mut total, mut bytes, mut outputs) = (std::time::Duration::ZERO, 0usize, 0);
            for f in &frames {
                let t = std::time::Instant::now();
                if let Some(out) = enc.encode(f.clone()).unwrap() {
                    bytes += out.data.len();
                    outputs += 1;
                }
                total += t.elapsed();
            }
            println!(
                "{backend:?} [{name}] -> {}: {:.1} ms/frame, {:.0} KB/frame, {outputs}/{} outputs, {:?}",
                enc.backend(),
                total.as_secs_f64() * 1000.0 / frames.len() as f64,
                bytes as f64 / outputs.max(1) as f64 / 1024.0,
                frames.len(),
                enc.codec_string(),
            );
        }
    }

    fn busy_i420(w: u32, h: u32, f: u32) -> Vec<u8> {
        let mut v = vec![128u8; (w * h * 3 / 2) as usize];
        for y in 0..h {
            for x in 0..w {
                v[(y * w + x) as usize] = ((x * 7 + y * 13 + f * 9) ^ (x * y / 97)) as u8;
            }
        }
        v
    }

    fn bench_configs(frames: &[Vec<u8>], w: u32, h: u32) {
        let n = frames.len() as f64;
        use UsageType::{CameraVideoRealTime as Cam, ScreenContentRealTime as Scr};
        for (usage, threads, slice) in [
            (Scr, 1u16, None),
            (Scr, 4, Some(16_000u32)),
            (Cam, 1, None),
            (Cam, 4, Some(16_000)),
        ] {
            let mut cfg = EncoderConfig::new()
                .usage_type(usage)
                .profile(Profile::Baseline)
                .rate_control_mode(RateControlMode::Bitrate)
                .bitrate(BitRate::from_bps(default_bitrate(w, h, 30)))
                .max_frame_rate(FrameRate::from_hz(30.0))
                .skip_frames(false)
                .complexity(Complexity::Low)
                .num_threads(threads);
            if let Some(s) = slice {
                cfg = cfg.max_slice_len(s);
            }
            let mut enc = Encoder::with_api_config(OpenH264API::from_source(), cfg).unwrap();
            let (mut total, mut bytes) = (std::time::Duration::ZERO, 0usize);
            for f in frames {
                let yuv = YUVBuffer::from_vec(f.clone(), w as usize, h as usize);
                let t = std::time::Instant::now();
                bytes += std::hint::black_box(enc.encode(&yuv).unwrap().to_vec()).len();
                total += t.elapsed();
            }
            println!(
                "{usage:?} threads={threads} slice={slice:?}: {:.1} ms/frame, {:.0} KB/frame",
                total.as_secs_f64() * 1000.0 / n,
                bytes as f64 / n / 1024.0
            );
        }
    }

    fn test_pattern(w: u32, h: u32, t: u32) -> Vec<u8> {
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                bgra[i] = ((x + t * 4) % 256) as u8;
                bgra[i + 1] = (y % 256) as u8;
                bgra[i + 2] = if (x / 32 + y / 32) % 2 == 0 { 220 } else { 30 };
                bgra[i + 3] = 255;
            }
        }
        bgra
    }

    #[test]
    fn encodes_decodable_h264() {
        let (w, h) = (320u32, 240u32);
        let mut enc = H264Encoder::new(w, h, 30, default_bitrate(w, h, 30)).unwrap();
        println!("backend: {}", enc.backend());
        let mut dec = Decoder::new().unwrap();
        let mut keyframes = 0;
        for t in 0..10 {
            let (i420, ow, oh) = bgra_to_i420(&test_pattern(w, h, t), w, h, w);
            assert_eq!((ow, oh), (w, h));
            let f = enc.encode(i420).unwrap().expect("frame output");
            if t == 0 {
                assert!(f.keyframe, "first frame must be a keyframe");
                // Annex B start code followed by an SPS NAL (type 7).
                assert_eq!(&f.data[..4], &[0, 0, 0, 1]);
                assert_eq!(f.data[4] & 0x1f, 7);
            }
            keyframes += f.keyframe as u32;
            let yuv = dec.decode(&f.data).unwrap().expect("decoded picture");
            assert_eq!(yuv.dimensions(), (w as usize, h as usize));
        }
        assert_eq!(keyframes, 1, "only the first frame should be a keyframe");

        enc.request_keyframe();
        let (i420, _, _) = bgra_to_i420(&test_pattern(w, h, 11), w, h, w);
        assert!(enc.encode(i420).unwrap().unwrap().keyframe);
    }

    #[test]
    fn rejects_odd_sizes_and_wrong_buffers() {
        assert!(H264Encoder::new(321, 240, 30, 1_000_000).is_err());
        let mut enc = H264Encoder::new(64, 64, 30, 1_000_000).unwrap();
        assert!(enc.encode(vec![0; 10]).is_err());
    }

    /// Checks one backend's stream: SPS, PPS, IDR first; decodable; right size; one output per
    /// frame once started; a requested keyframe arrives.
    fn check_backend(backend: Backend, w: u32, h: u32) {
        let Ok(mut enc) =
            H264Encoder::with_backends(w, h, 30, default_bitrate(w, h, 30), &[backend])
        else {
            println!("{backend:?}: not available on this PC");
            return;
        };
        let name = enc.backend();
        let mut dec = Decoder::new().unwrap();
        let mut outputs = 0;
        for t in 0..30 {
            let (i420, _, _) = bgra_to_i420(&test_pattern(w, h, t), w, h, w);
            if t == 20 {
                enc.request_keyframe();
            }
            let Some(f) = enc.encode(i420).unwrap() else {
                continue;
            };
            assert_eq!(
                enc.backend(),
                name,
                "{backend:?} must not fall back on a healthy stream"
            );
            if outputs == 0 {
                assert!(f.keyframe, "{name}: first output must be a keyframe");
                let types: Vec<u8> = nal_units(&f.data).iter().map(|n| nal_type(n)).collect();
                assert_eq!(
                    &types[..2],
                    &[7, 8],
                    "{name}: SPS and PPS first, got {types:?}"
                );
                assert!(
                    types.contains(&5),
                    "{name}: IDR slice in the first frame, got {types:?}"
                );
            }
            if (20..=22).contains(&t) && f.keyframe {
                outputs += 1000; // marks that the requested keyframe arrived
            }
            let yuv = dec.decode(&f.data).unwrap().expect("decoded picture");
            assert_eq!(yuv.dimensions(), (w as usize, h as usize), "{name}");
            outputs += 1;
        }
        assert!(
            outputs >= 1000,
            "{name}: requested keyframe did not arrive within 3 frames"
        );
        assert!(
            outputs - 1000 >= 27,
            "{name}: only {} outputs for 30 frames",
            outputs - 1000
        );
        println!(
            "{backend:?}: {name}, codec {:?}, {} outputs",
            enc.codec_string(),
            outputs - 1000
        );
    }

    #[test]
    fn hardware_backend_stream_is_valid() {
        check_backend(Backend::MediaFoundationHardware, 640, 360);
    }

    #[test]
    fn software_mf_backend_stream_is_valid() {
        check_backend(Backend::MediaFoundationSoftware, 640, 360);
    }

    #[test]
    fn openh264_backend_stream_is_valid() {
        check_backend(Backend::OpenH264, 640, 360);
    }

    #[test]
    fn falls_back_mid_stream_with_a_keyframe() {
        let (w, h) = (320u32, 240u32);
        let mut enc = H264Encoder::new(w, h, 30, default_bitrate(w, h, 30)).unwrap();
        for t in 0..3 {
            let (i420, _, _) = bgra_to_i420(&test_pattern(w, h, t), w, h, w);
            enc.encode(i420).unwrap();
        }
        let before = enc.backend();
        if before == "openh264" {
            println!("no Media Foundation encoder here; nothing to fall back from");
            return;
        }
        enc.fail_next = true;
        let (i420, _, _) = bgra_to_i420(&test_pattern(w, h, 3), w, h, w);
        let f = enc
            .encode(i420)
            .unwrap()
            .expect("output from the next backend");
        // The next backend may share the name (Quick Sync registers one MFT per adapter).
        assert_eq!(enc.fallbacks(), 1, "switched encoder");
        assert!(f.keyframe, "first frame after a fallback is a keyframe");
        // A fresh decoder can join here.
        let mut dec = Decoder::new().unwrap();
        assert!(dec.decode(&f.data).unwrap().is_some());
        println!("fell back from {before} to {}", enc.backend());
    }

    #[test]
    fn falls_back_to_openh264_when_nothing_else_is_listed() {
        let mut enc =
            H264Encoder::with_backends(64, 64, 30, 1_000_000, &[Backend::OpenH264]).unwrap();
        assert_eq!(enc.backend(), "openh264");
        assert!(!enc.is_hardware());
        let f = enc.encode(vec![16; yuv420_size(64, 64)]).unwrap().unwrap();
        assert!(f.keyframe);
        assert_eq!(enc.codec_string().map(|s| &s[..7]), Some("avc1.42"));
    }

    /// Cuts the bitrate to a tenth mid-stream: frames must shrink, and the change must add no
    /// keyframe compared with an identical encoder fed the same frames without the change
    /// (openh264 puts its own IDRs into this synthetic content, so "exactly one" won't do).
    /// Backends missing on this machine are skipped.
    fn bitrate_change_without_keyframe(backend: Backend) {
        let (w, h) = (640u32, 360u32);
        let open = || H264Encoder::with_backends(w, h, 30, 2_000_000, &[backend]);
        let (Ok(mut enc), Ok(mut control)) = (open(), open()) else {
            println!("{backend:?} not available here; skipped");
            return;
        };
        let (mut before, mut after) = (0usize, 0usize);
        let (mut keyframes, mut control_keyframes) = (Vec::new(), Vec::new());
        for f in 0..120u32 {
            if f == 60 {
                enc.set_bitrate(200_000).unwrap();
                assert_eq!(enc.bitrate(), 200_000);
            }
            let frame = busy_i420(w, h, f);
            if let Some(out) = control.encode(frame.clone()).unwrap()
                && out.keyframe
            {
                control_keyframes.push(f);
            }
            if let Some(out) = enc.encode(frame).unwrap() {
                if out.keyframe {
                    keyframes.push(f);
                }
                // Skip the frames right after the change: rate control needs a moment.
                match f {
                    0..60 => before += out.data.len(),
                    70.. => after += out.data.len(),
                    _ => {}
                }
            }
        }
        assert_eq!(enc.fallbacks(), 0, "{backend:?}");
        assert_eq!(
            keyframes, control_keyframes,
            "{backend:?}: keyframes at frames"
        );
        let (before, after) = (before / 60, after / 50);
        println!("{backend:?}: {before} -> {after} bytes/frame, keyframes at {keyframes:?}");
        assert!(
            after * 10 < before * 7,
            "{backend:?}: {before} -> {after} bytes/frame"
        );
    }

    #[test]
    fn openh264_bitrate_changes_at_run_time() {
        bitrate_change_without_keyframe(Backend::OpenH264);
    }

    #[test]
    fn media_foundation_bitrate_changes_at_run_time() {
        bitrate_change_without_keyframe(Backend::MediaFoundationHardware);
        bitrate_change_without_keyframe(Backend::MediaFoundationSoftware);
    }

    /// The 100 ms rate-control buffer must shrink keyframes requested mid-stream on the
    /// hardware encoder. (The encoder's very first IDR came out the same size with and without
    /// it, and the Microsoft software MFT ignores the buffer size, so neither is asserted.)
    /// Skipped without a hardware encoder.
    #[cfg(windows)]
    #[test]
    fn keyframe_cap_shrinks_keyframes() {
        let (w, h) = (1280u32, 720u32);
        let bitrate = default_bitrate(w, h, 30);
        let requested_keyframe = |cap: bool| -> Option<usize> {
            let backends = [Backend::MediaFoundationHardware];
            let mut enc = H264Encoder::build(w, h, 30, bitrate, &backends, cap).ok()?;
            let mut size = None;
            for f in 0..25u32 {
                if f == 20 {
                    enc.request_keyframe();
                }
                if let Some(out) = enc.encode(busy_i420(w, h, f)).unwrap()
                    && out.keyframe
                    && f >= 20
                {
                    size = Some(out.data.len());
                }
            }
            size
        };
        let (Some(capped), Some(uncapped)) = (requested_keyframe(true), requested_keyframe(false))
        else {
            println!("no hardware encoder here; skipped");
            return;
        };
        println!("keyframe {uncapped} -> {capped} bytes");
        assert!(
            capped * 10 < uncapped * 9,
            "keyframe {uncapped} -> {capped} bytes"
        );
    }

    #[test]
    fn bitrate_floor_and_no_op() {
        let mut enc =
            H264Encoder::with_backends(64, 64, 30, 500_000, &[Backend::OpenH264]).unwrap();
        enc.set_bitrate(1).unwrap();
        assert_eq!(enc.bitrate(), MIN_BITRATE);
        enc.set_bitrate(MIN_BITRATE).unwrap();
    }

    #[test]
    fn empty_backend_list_is_an_error() {
        assert!(H264Encoder::with_backends(64, 64, 30, 1_000_000, &[]).is_err());
    }
}
