//! Windows Graphics Capture backend.

use std::sync::Arc;
use std::time::{Duration, Instant};

use windows_capture::capture::{CaptureControl, Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};

use crate::{CaptureError, CapturedFrame, FrameSlot, Scaler, monitors, scaled_size};

/// What the capture thread's handler is started with.
struct Flags {
    slot: Arc<FrameSlot>,
    /// Bounds for the frames (width, height; 0 = no limit), see `monitor_scaled`.
    max: (u32, u32),
}

struct Handler {
    slot: Arc<FrameSlot>,
    max: (u32, u32),
    /// Kept between frames: the filter weights only change with the monitor's size.
    scaler: Option<Scaler>,
}

/// Whether a `width`×`height` frame exceeds `max` (0 = no limit) and must be shrunk.
fn exceeds(width: u32, height: u32, max: (u32, u32)) -> bool {
    (max.0 != 0 && width > max.0) || (max.1 != 0 && height > max.1)
}

/// The frame's rows, `stride` bytes apart in `raw`, as one tightly packed copy.
fn packed(raw: &[u8], stride: usize, width: u32, height: u32) -> Vec<u8> {
    let (row, h) = (width as usize * 4, height as usize);
    if stride == row {
        return raw[..row * h].to_vec();
    }
    let mut data = Vec::with_capacity(row * h);
    for y in 0..h {
        data.extend_from_slice(&raw[y * stride..][..row]);
    }
    data
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Handler {
            slot: ctx.flags.slot,
            max: ctx.flags.max,
            scaler: None,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let captured_at = Instant::now();
        let mut buffer = frame.buffer()?;
        let (width, height) = (buffer.width(), buffer.height());
        let stride = buffer.row_pitch() as usize;
        let raw = buffer.as_raw_buffer();
        // Read straight from the mapped texture: one pass, either scaling or packing.
        let (width, height, data) = if exceeds(width, height, self.max) {
            let (w, h) = scaled_size(width, height, self.max.0, self.max.1);
            let scaler = match &self.scaler {
                Some(s) if s.source_size() == (width, height) && s.output_size() == (w, h) => s,
                _ => self.scaler.insert(Scaler::new(width, height, w, h)),
            };
            let mut data = Vec::new();
            scaler.scale(raw, stride, &mut data);
            (w, h, data)
        } else {
            (width, height, packed(raw, stride, width, height))
        };
        self.slot.put(CapturedFrame {
            width,
            height,
            data,
            captured_at,
        });
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.slot.close();
        Ok(())
    }
}

/// A running capture of one monitor. Stops when dropped.
pub struct ScreenCapture {
    control: Option<CaptureControl<Handler, Box<dyn std::error::Error + Send + Sync>>>,
    slot: Arc<FrameSlot>,
}

impl ScreenCapture {
    /// Captures the primary monitor (cursor included), delivering at most `max_fps` frames/s.
    pub fn primary(max_fps: u32) -> Result<Self, CaptureError> {
        Self::start(max_fps, (0, 0), || {
            Monitor::primary().map_err(|e| CaptureError::Start(e.to_string()))
        })
    }

    /// Captures the monitor at `index` in [`monitors`]'s order (0 is the primary), cursor
    /// included, delivering at most `max_fps` frames/s. Frames have that monitor's physical
    /// resolution.
    pub fn monitor(index: usize, max_fps: u32) -> Result<Self, CaptureError> {
        Self::monitor_bounded(index, max_fps, (0, 0))
    }

    /// [`ScreenCapture::monitor`] with frames larger than `max` (width, height; 0 = no limit)
    /// shrunk on the CPU. Behind `ScreenCapture::monitor_scaled` in lib.rs.
    pub(crate) fn monitor_bounded(
        index: usize,
        max_fps: u32,
        max: (u32, u32),
    ) -> Result<Self, CaptureError> {
        Self::start(max_fps, max, || {
            monitors::monitor_handle(index)
                .ok_or_else(|| CaptureError::Start(format!("no monitor {index}")))
        })
    }

    fn start(
        max_fps: u32,
        max: (u32, u32),
        monitor: impl Fn() -> Result<Monitor, CaptureError>,
    ) -> Result<Self, CaptureError> {
        let interval = Duration::from_micros(1_000_000 / max_fps.max(1) as u64);
        // The yellow "being captured" border can only be hidden on newer Windows 11 builds;
        // fall back to the default border elsewhere. The session indicator window is the
        // user-facing notice either way.
        let mut last_err = String::new();
        for border in [
            DrawBorderSettings::WithoutBorder,
            DrawBorderSettings::Default,
        ] {
            let slot = Arc::new(FrameSlot::default());
            let settings = Settings::new(
                monitor()?,
                CursorCaptureSettings::WithCursor,
                border,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Custom(interval),
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                Flags {
                    slot: slot.clone(),
                    max,
                },
            );
            match Handler::start_free_threaded(settings) {
                Ok(control) => {
                    return Ok(ScreenCapture {
                        control: Some(control),
                        slot,
                    });
                }
                Err(e) => {
                    tracing::warn!("capture start failed with {border:?}: {e}");
                    last_err = e.to_string();
                }
            }
        }
        Err(CaptureError::Start(last_err))
    }

    /// The mailbox holding the newest frame.
    pub fn frames(&self) -> &FrameSlot {
        &self.slot
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        if let Some(c) = self.control.take()
            && let Err(e) = c.stop()
        {
            tracing::debug!("capture stop: {e}");
        }
        self.slot.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exceeds_only_past_a_bound() {
        assert!(exceeds(3840, 2160, (2560, 2560)));
        assert!(exceeds(1440, 2560 + 1, (2560, 2560)));
        assert!(!exceeds(2560, 1440, (2560, 2560)));
        assert!(
            !exceeds(1365, 767, (2560, 2560)),
            "odd sizes that fit pass through"
        );
        assert!(!exceeds(7680, 4320, (0, 0)));
        assert!(exceeds(3840, 2160, (0, 1080)));
    }

    #[test]
    fn packed_drops_row_padding() {
        // 2×2 pixels, 12-byte rows; the last row ends right after its pixels.
        let raw: Vec<u8> = (0..20).collect();
        assert_eq!(
            packed(&raw, 12, 2, 2),
            [0, 1, 2, 3, 4, 5, 6, 7, 12, 13, 14, 15, 16, 17, 18, 19]
        );
        let tight: Vec<u8> = (0..16).collect();
        assert_eq!(packed(&tight, 8, 2, 2), tight);
    }
}
