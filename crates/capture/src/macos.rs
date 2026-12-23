//! macOS backend: ScreenCaptureKit (macOS 12.3+). All `unsafe` for macOS capture is here.
//!
//! `SCShareableContent` → the `SCDisplay` for the monitor → `SCContentFilter` (that display,
//! no windows excluded) → `SCStream`, configured for BGRA at the display's pixel size, with
//! the cursor shown and a minimum frame interval from `max_fps`. Frames arrive on a private
//! dispatch queue, where the output object copies each `CVPixelBuffer` row by row (rows can
//! be padded: `bytesPerRow` ≥ width × 4) into the same single-slot [`FrameSlot`] the Windows
//! backend uses. ScreenCaptureKit sends nothing while the screen doesn't change, and frames
//! with no image (status idle/blank) are skipped.
//!
//! # Permission
//!
//! Needs Screen Recording permission (System Settings → Privacy & Security). Starting without
//! it returns [`CaptureError::PermissionDenied`]. Nothing here prompts: the caller decides
//! when to call [`request_permission`].

use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_graphics::{
    CGDirectDisplayID, CGMainDisplayID, CGPreflightScreenCaptureAccess,
    CGRequestScreenCaptureAccess,
};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSArray, NSError};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamOutput, SCStreamOutputType,
};

use crate::{CaptureError, CapturedFrame, FrameSlot, monitors};

/// How long to wait for ScreenCaptureKit's completion handlers.
const CALL_TIMEOUT: Duration = Duration::from_secs(5);
/// `SCStreamErrorUserDeclined`: Screen Recording permission was refused.
const USER_DECLINED: isize = -3801;
/// Frames ScreenCaptureKit may hold for us. Three keeps the stream flowing while one is
/// being copied; the slot then keeps only the newest.
const QUEUE_DEPTH: isize = 3;

/// Whether this process may record the screen. Never prompts.
pub fn has_permission() -> bool {
    CGPreflightScreenCaptureAccess()
}

/// Shows the system's Screen Recording prompt if the user hasn't decided yet, and returns
/// whether access is granted now. If the user already refused, macOS shows nothing, and they
/// must change it in System Settings. A grant usually takes effect after the app restarts.
pub fn request_permission() -> bool {
    CGRequestScreenCaptureAccess()
}

/// What the output object needs, shared with the dispatch queue.
struct OutputState {
    slot: Arc<FrameSlot>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and this class has no Drop impl.
    #[unsafe(super(NSObject))]
    #[name = "OpenDeskScreenCaptureOutput"]
    #[ivars = OutputState]
    struct StreamOutput;

    unsafe impl NSObjectProtocol for StreamOutput {}

    unsafe impl SCStreamOutput for StreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            let captured_at = Instant::now();
            // Never unwind into ScreenCaptureKit.
            let frame = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                copy_frame(sample, captured_at)
            }));
            if let Ok(Some(frame)) = frame {
                self.ivars().slot.put(frame);
            }
        }
    }

    unsafe impl SCStreamDelegate for StreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop(&self, _stream: &SCStream, error: &NSError) {
            tracing::warn!("screen capture stopped: {}", error.localizedDescription());
            self.ivars().slot.close();
        }
    }
);

impl StreamOutput {
    fn new(slot: Arc<FrameSlot>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(OutputState { slot });
        // SAFETY: NSObject's designated initialiser.
        unsafe { msg_send![super(this), init] }
    }
}

/// Copies one screen sample into a tightly packed BGRA frame. `None` for samples without an
/// image (idle or blank frames) or in an unexpected format.
fn copy_frame(sample: &CMSampleBuffer, captured_at: Instant) -> Option<CapturedFrame> {
    // SAFETY: a valid sample buffer for the duration of the callback.
    let pixels = unsafe { sample.image_buffer() }?;
    if CVPixelBufferGetPixelFormatType(&pixels) != kCVPixelFormatType_32BGRA {
        return None;
    }
    // SAFETY: locking for reading, unlocked below before `pixels` is released.
    if unsafe { CVPixelBufferLockBaseAddress(&pixels, CVPixelBufferLockFlags::ReadOnly) } != 0 {
        return None;
    }
    let width = CVPixelBufferGetWidth(&pixels);
    let height = CVPixelBufferGetHeight(&pixels);
    let stride = CVPixelBufferGetBytesPerRow(&pixels);
    let base = CVPixelBufferGetBaseAddress(&pixels) as *const u8;
    let row = width * 4;
    let frame = (!base.is_null() && stride >= row && width > 0 && height > 0).then(|| {
        let mut data = Vec::with_capacity(row * height);
        for y in 0..height {
            // SAFETY: the buffer is locked and holds `height` rows of `stride` bytes, of
            // which the first `row` are pixels.
            let line = unsafe { std::slice::from_raw_parts(base.add(y * stride), row) };
            data.extend_from_slice(line);
        }
        CapturedFrame {
            width: width as u32,
            height: height as u32,
            data,
            captured_at,
        }
    });
    // SAFETY: matches the lock above.
    unsafe { CVPixelBufferUnlockBaseAddress(&pixels, CVPixelBufferLockFlags::ReadOnly) };
    frame
}

/// A ScreenCaptureKit object handed back from a completion handler on another thread.
struct Handoff<T>(T);
// SAFETY: used only for SCShareableContent and NSError, immutable objects that
// ScreenCaptureKit creates on its own queues and that may be read from any thread.
unsafe impl<T> Send for Handoff<T> {}

fn error_text(error: &NSError) -> String {
    error.localizedDescription().to_string()
}

fn start_error(error: &NSError) -> CaptureError {
    if error.code() == USER_DECLINED {
        CaptureError::PermissionDenied
    } else {
        CaptureError::Start(error_text(error))
    }
}

/// `SCShareableContent.getShareableContent`, waited for.
fn shareable_content() -> Result<Retained<SCShareableContent>, CaptureError> {
    type Reply = Result<Handoff<Retained<SCShareableContent>>, Handoff<Retained<NSError>>>;
    let (tx, rx) = mpsc::channel::<Reply>();
    let tx = Mutex::new(Some(tx));
    let block = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: ScreenCaptureKit passes valid objects or null; retaining keeps them alive.
            let reply = match unsafe { (Retained::retain(content), Retained::retain(error)) } {
                (Some(c), _) => Ok(Handoff(c)),
                (None, Some(e)) => Err(Handoff(e)),
                (None, None) => return,
            };
            if let Some(tx) = tx.lock().ok().and_then(|mut t| t.take()) {
                let _ = tx.send(reply);
            }
        },
    );
    // SAFETY: the block lives until the handler has run (ScreenCaptureKit copies it).
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
    match rx.recv_timeout(CALL_TIMEOUT) {
        Ok(Ok(Handoff(content))) => Ok(content),
        Ok(Err(Handoff(error))) => Err(start_error(&error)),
        Err(_) => Err(CaptureError::Start(
            "ScreenCaptureKit did not list the displays in time".into(),
        )),
    }
}

/// Calls `start`/`stopCapture` with a completion handler and waits for it.
fn wait_for_completion(
    call: impl FnOnce(&block2::DynBlock<dyn Fn(*mut NSError)>),
) -> Result<(), CaptureError> {
    let (tx, rx) = mpsc::channel::<Option<Handoff<Retained<NSError>>>>();
    let tx = Mutex::new(Some(tx));
    let block = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: a valid NSError or null.
        let error = unsafe { Retained::retain(error) }.map(Handoff);
        if let Some(tx) = tx.lock().ok().and_then(|mut t| t.take()) {
            let _ = tx.send(error);
        }
    });
    call(&block);
    match rx.recv_timeout(CALL_TIMEOUT) {
        Ok(None) => Ok(()),
        Ok(Some(Handoff(error))) => Err(start_error(&error)),
        Err(_) => Err(CaptureError::Start(
            "ScreenCaptureKit did not answer in time".into(),
        )),
    }
}

/// A running capture of one display. Stops when dropped.
pub struct ScreenCapture {
    stream: Option<Retained<SCStream>>,
    /// Kept alive while the stream may call it.
    _output: Retained<StreamOutput>,
    slot: Arc<FrameSlot>,
}

// SAFETY: SCStream is documented as usable from any thread; we only call stopCapture on it
// (in Drop). The output object is only touched by ScreenCaptureKit's queue and its ivars are
// Sync (an Arc<FrameSlot>).
unsafe impl Send for ScreenCapture {}

impl ScreenCapture {
    /// Captures the main display (cursor included), delivering at most `max_fps` frames/s.
    pub fn primary(max_fps: u32) -> Result<Self, CaptureError> {
        Self::start(CGMainDisplayID(), max_fps, (0, 0))
    }

    /// Captures the display at `index` in [`monitors`]'s order (0 is the main display),
    /// cursor included, at its pixel resolution, delivering at most `max_fps` frames/s.
    ///
    /// [`monitors`]: crate::monitors
    pub fn monitor(index: usize, max_fps: u32) -> Result<Self, CaptureError> {
        Self::monitor_bounded(index, max_fps, (0, 0))
    }

    /// [`ScreenCapture::monitor`] with frames scaled to fit `max` (width, height; 0 = no
    /// limit) by ScreenCaptureKit. Behind `ScreenCapture::monitor_scaled` in lib.rs.
    pub(crate) fn monitor_bounded(
        index: usize,
        max_fps: u32,
        max: (u32, u32),
    ) -> Result<Self, CaptureError> {
        let id = monitors::monitor_handle(index)
            .ok_or_else(|| CaptureError::Start(format!("no monitor {index}")))?;
        Self::start(id, max_fps, max)
    }

    fn start(
        display_id: CGDirectDisplayID,
        max_fps: u32,
        max: (u32, u32),
    ) -> Result<Self, CaptureError> {
        if !has_permission() {
            return Err(CaptureError::PermissionDenied);
        }
        let content = shareable_content()?;
        // SAFETY: plain getters on a valid SCShareableContent.
        let display: Retained<SCDisplay> = unsafe { content.displays() }
            .iter()
            .find(|d| unsafe { d.displayID() } == display_id)
            .ok_or_else(|| CaptureError::Start(format!("display {display_id} not shareable")))?;
        let info = monitors::monitors()
            .into_iter()
            .find(|m| m.device_name == display_id.to_string());
        let (width, height) = match &info {
            Some(m) => (m.rect.2, m.rect.3),
            // SAFETY: getters on a valid SCDisplay (points; used only if Core Graphics failed).
            None => unsafe { (display.width() as u32, display.height() as u32) },
        };
        // ScreenCaptureKit scales to the configured size; even sides for H.264.
        let (width, height) = crate::scaled_size(width, height, max.0, max.1);
        let (width, height) = (width as usize, height as usize);

        // SAFETY: standard ScreenCaptureKit set-up; every object passed is alive.
        unsafe {
            let filter = SCContentFilter::initWithDisplay_excludingWindows(
                SCContentFilter::alloc(),
                &display,
                &NSArray::new(),
            );
            let config = SCStreamConfiguration::new();
            config.setWidth(width);
            config.setHeight(height);
            config.setPixelFormat(kCVPixelFormatType_32BGRA);
            config.setMinimumFrameInterval(CMTime::new(1, max_fps.clamp(1, 240) as i32));
            config.setShowsCursor(true);
            config.setQueueDepth(QUEUE_DEPTH);

            let slot = Arc::new(FrameSlot::default());
            let output = StreamOutput::new(slot.clone());
            let stream = SCStream::initWithFilter_configuration_delegate(
                SCStream::alloc(),
                &filter,
                &config,
                Some(ProtocolObject::from_ref(&*output)),
            );
            let queue = DispatchQueue::new("app.opendesk.capture", None);
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Screen,
                    Some(&queue),
                )
                .map_err(|e| CaptureError::Start(error_text(&e)))?;
            wait_for_completion(|done| stream.startCaptureWithCompletionHandler(Some(done)))?;
            Ok(ScreenCapture {
                stream: Some(stream),
                _output: output,
                slot,
            })
        }
    }

    /// The mailbox holding the newest frame.
    pub fn frames(&self) -> &FrameSlot {
        &self.slot
    }
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            // SAFETY: stopping a started stream; waits so no frame arrives after drop.
            let stopped = wait_for_completion(|done| unsafe {
                stream.stopCaptureWithCompletionHandler(Some(done))
            });
            if let Err(e) = stopped {
                tracing::debug!("capture stop: {e}");
            }
        }
        self.slot.close();
    }
}
