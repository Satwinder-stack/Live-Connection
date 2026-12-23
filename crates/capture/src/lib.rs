//! Screen capture using Windows Graphics Capture (WGC).
//!
//! On macOS the same API is backed by ScreenCaptureKit (see the `macos` module), which needs
//! Screen Recording permission: [`has_permission`], [`request_permission`],
//! [`CaptureError::PermissionDenied`]. Other platforms build, but [`ScreenCapture`] returns
//! [`CaptureError::Unsupported`] and [`monitors`] is empty.
//!
//! WGC is used rather than DXGI Desktop Duplication because duplication fails with
//! `DXGI_ERROR_UNSUPPORTED` on many hybrid-GPU laptops (Intel + NVIDIA), and WGC works on any
//! adapter. Frames arrive only when the screen changes; the capture keeps just the **latest**
//! frame, so a slow encoder skips stale frames instead of building up latency.
//!
//! [`monitors`] lists the displays; [`ScreenCapture::monitor`] captures any one of them. If
//! the captured monitor is unplugged, Windows closes the capture and [`FrameSlot::take`]
//! returns [`CaptureError::Closed`].

mod monitors;
mod scale;

pub use monitors::{MonitorInfo, monitors};
pub use scale::Scaler;

#[cfg(windows)]
mod wgc;
#[cfg(windows)]
pub use wgc::ScreenCapture;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::ScreenCapture;

#[cfg(not(any(windows, target_os = "macos")))]
mod unsupported;
#[cfg(not(any(windows, target_os = "macos")))]
pub use unsupported::ScreenCapture;

/// Whether this process may capture the screen. On macOS, whether Screen Recording is granted
/// (it never prompts). Elsewhere always true.
pub fn has_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::has_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// On macOS, shows the system's Screen Recording prompt if the user hasn't decided yet, and
/// returns whether access is granted. Call it only from an explicit user action. Starting a
/// capture never asks by itself: it returns [`CaptureError::PermissionDenied`]. A grant
/// usually takes effect after the app restarts. Elsewhere it does nothing and returns true.
pub fn request_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        macos::request_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

/// The app's default bound for [`ScreenCapture::monitor_scaled`]: the longest side at most
/// 2560 pixels (a 5K Retina display is captured at 2560×1440, a 1440p one as it is).
pub const DEFAULT_MAX_SIDE: u32 = 2560;

/// The largest even size that fits in `max_width` × `max_height` with the aspect ratio of
/// `width` × `height`. Never scales up: a source that already fits is kept as it is, except
/// that odd sides are rounded down to even (H.264 4:2:0 needs even sizes). A bound of 0
/// means no limit on that side. Never returns less than 2×2.
pub fn scaled_size(width: u32, height: u32, max_width: u32, max_height: u32) -> (u32, u32) {
    let even = |v: u64| (v.max(2) & !1) as u32;
    let (w, h) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let max_w = if max_width == 0 {
        w
    } else {
        u64::from(max_width).min(w)
    };
    let max_h = if max_height == 0 {
        h
    } else {
        u64::from(max_height).min(h)
    };
    // Scale by the tighter of the two bounds, in integers (rounding down keeps it inside).
    if max_w * h <= max_h * w {
        (even(max_w), even(max_w * h / w))
    } else {
        (even(max_h * w / h), even(max_h))
    }
}

impl ScreenCapture {
    /// Like [`ScreenCapture::monitor`], but frames are at most `max_width` × `max_height`
    /// pixels (0 = no limit), with the display's aspect ratio and even sides (see
    /// [`scaled_size`]). The app uses [`DEFAULT_MAX_SIDE`] for both.
    ///
    /// - **macOS:** ScreenCaptureKit scales on the GPU, so a Retina display isn't copied and
    ///   encoded at full resolution.
    /// - **Windows:** WGC can't scale, so a frame larger than the bounds is shrunk on the CPU
    ///   with an area-average filter ([`Scaler`]), straight from the mapped texture: about
    ///   7 ms for 4K → 1440p on 4 threads. A frame that already fits is passed through at its
    ///   own size (odd sides included), exactly as [`ScreenCapture::monitor`] gives it.
    pub fn monitor_scaled(
        index: usize,
        max_fps: u32,
        max_width: u32,
        max_height: u32,
    ) -> Result<Self, CaptureError> {
        #[cfg(target_os = "macos")]
        {
            macos::ScreenCapture::monitor_bounded(index, max_fps, (max_width, max_height))
        }
        #[cfg(windows)]
        {
            wgc::ScreenCapture::monitor_bounded(index, max_fps, (max_width, max_height))
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (max_width, max_height);
            Self::monitor(index, max_fps)
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("could not start screen capture: {0}")]
    Start(String),
    #[error("screen capture stopped")]
    Closed,
    /// macOS: Screen Recording permission hasn't been granted to this app.
    #[error(
        "screen recording needs permission: allow this app in System Settings → Privacy & \
         Security → Screen Recording, then restart it"
    )]
    PermissionDenied,
    #[error("screen capture is not supported on this platform yet")]
    Unsupported,
}

/// One captured frame: tightly packed BGRA (no row padding).
pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
    pub captured_at: Instant,
}

#[derive(Default)]
struct SlotState {
    frame: Option<CapturedFrame>,
    closed: bool,
}

/// Single-slot mailbox between the capture thread and the encoder.
#[derive(Default)]
pub struct FrameSlot {
    state: Mutex<SlotState>,
    cv: Condvar,
}

impl FrameSlot {
    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    fn put(&self, frame: CapturedFrame) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.frame = Some(frame); // replaces any frame the encoder has not taken yet
        self.cv.notify_one();
    }

    #[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
    fn close(&self) {
        self.state.lock().unwrap_or_else(|p| p.into_inner()).closed = true;
        self.cv.notify_all();
    }

    /// Takes the newest frame, waiting up to `timeout` for one. `Ok(None)` means no change yet.
    pub fn take(&self, timeout: Duration) -> Result<Option<CapturedFrame>, CaptureError> {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if s.frame.is_none() && !s.closed {
            s = self
                .cv
                .wait_timeout(s, timeout)
                .unwrap_or_else(|p| p.into_inner())
                .0;
        }
        if let Some(f) = s.frame.take() {
            return Ok(Some(f));
        }
        if s.closed {
            Err(CaptureError::Closed)
        } else {
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slot_keeps_only_latest() {
        let slot = FrameSlot::default();
        for w in 1..=3 {
            slot.put(CapturedFrame {
                width: w,
                height: 1,
                data: vec![],
                captured_at: Instant::now(),
            });
        }
        assert_eq!(slot.take(Duration::ZERO).unwrap().unwrap().width, 3);
        assert!(slot.take(Duration::from_millis(10)).unwrap().is_none());
        slot.close();
        assert!(slot.take(Duration::ZERO).is_err());
    }

    /// Captures real frames from the primary monitor. Reads the screen only (no input).
    #[test]
    #[cfg(any(windows, target_os = "macos"))]
    #[ignore = "needs an interactive desktop (and Screen Recording permission on macOS); run with --ignored"]
    fn captures_primary_monitor() {
        let cap = ScreenCapture::primary(30).expect("start capture");
        let deadline = Instant::now() + Duration::from_secs(5);
        let frame = loop {
            if let Some(f) = cap.frames().take(Duration::from_millis(200)).unwrap() {
                break f;
            }
            assert!(Instant::now() < deadline, "no frame within 5s");
        };
        assert!(frame.width > 0 && frame.height > 0);
        assert_eq!(frame.data.len(), (frame.width * frame.height * 4) as usize);
    }

    /// Captures one frame from every monitor and checks it has that monitor's size. Reads the
    /// screens only (no input), but the yellow capture border may flash on each one.
    #[test]
    #[cfg(any(windows, target_os = "macos"))]
    #[ignore = "needs an interactive desktop (and Screen Recording permission on macOS); run with --ignored"]
    fn captures_each_monitor_at_its_size() {
        for m in monitors() {
            let cap = ScreenCapture::monitor(m.index, 30).expect("start capture");
            let deadline = Instant::now() + Duration::from_secs(5);
            let frame = loop {
                if let Some(f) = cap.frames().take(Duration::from_millis(200)).unwrap() {
                    break f;
                }
                assert!(
                    Instant::now() < deadline,
                    "no frame from {} within 5s",
                    m.device_name
                );
            };
            println!(
                "{} {:?}: {}x{}",
                m.device_name, m.rect, frame.width, frame.height
            );
            assert_eq!(
                (frame.width, frame.height),
                (m.rect.2, m.rect.3),
                "{}",
                m.device_name
            );
            assert_eq!(frame.data.len(), (frame.width * frame.height * 4) as usize);
        }
    }

    #[test]
    fn scaled_size_keeps_aspect_and_evenness() {
        let m = DEFAULT_MAX_SIDE;
        // 5K and 4K Retina, and the 16:10 MacBook panels.
        assert_eq!(scaled_size(5120, 2880, m, m), (2560, 1440));
        assert_eq!(scaled_size(3840, 2160, m, m), (2560, 1440));
        assert_eq!(scaled_size(3024, 1964, m, m), (2560, 1662));
        assert_eq!(scaled_size(2880, 1800, m, m), (2560, 1600));
        // Portrait: the height is the long side.
        assert_eq!(scaled_size(2160, 3840, m, m), (1440, 2560));
        // Already fits: unchanged (never scaled up), odd sides rounded down.
        assert_eq!(scaled_size(1920, 1080, m, m), (1920, 1080));
        assert_eq!(scaled_size(1366, 768, 4000, 4000), (1366, 768));
        assert_eq!(scaled_size(1365, 767, m, m), (1364, 766));
        // Bounded by height, by width, and unlimited.
        assert_eq!(scaled_size(3840, 2160, 0, 1080), (1920, 1080));
        assert_eq!(scaled_size(3840, 2160, 1280, 0), (1280, 720));
        assert_eq!(scaled_size(5120, 2880, 0, 0), (5120, 2880));
        // Degenerate input stays usable.
        assert_eq!(scaled_size(0, 0, m, m), (2, 2));
        assert_eq!(scaled_size(10_000, 1, 100, 100), (100, 2));
        for (w, h) in [
            (3456, 2234),
            (3024, 1964),
            (2560, 1664),
            (7680, 4320),
            (1001, 999),
        ] {
            let (sw, sh) = scaled_size(w, h, m, m);
            assert!(
                sw <= m && sh <= m && sw % 2 == 0 && sh % 2 == 0,
                "{w}x{h} → {sw}x{sh}"
            );
            let (a, b) = (f64::from(w) / f64::from(h), f64::from(sw) / f64::from(sh));
            assert!((a - b).abs() / a < 0.01, "{w}x{h} → {sw}x{sh}");
        }
    }

    #[test]
    #[cfg(any(windows, target_os = "macos"))]
    fn out_of_range_monitor_is_a_start_error() {
        let err = ScreenCapture::monitor(usize::MAX, 30)
            .err()
            .expect("no such monitor");
        assert!(matches!(err, CaptureError::Start(_)), "{err:?}");
    }

    #[test]
    #[cfg(not(any(windows, target_os = "macos")))]
    fn unsupported_elsewhere() {
        assert!(matches!(
            ScreenCapture::primary(30).err(),
            Some(CaptureError::Unsupported)
        ));
        assert!(matches!(
            ScreenCapture::monitor(0, 30).err(),
            Some(CaptureError::Unsupported)
        ));
    }
}
