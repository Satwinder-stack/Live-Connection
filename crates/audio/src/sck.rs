//! macOS system-audio capture (host side) through ScreenCaptureKit (macOS 13+).
//!
//! ScreenCaptureKit needs a display in its content filter even for audio only, so the stream
//! is set to a 2×2 video at 1 fps and only an audio output is added. Our own process's audio
//! is excluded so a controller session on the same Mac doesn't loop. Needs the Screen
//! Recording permission; without it [`AudioError::PermissionDenied`] (we never prompt here).

use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;

use block2::RcBlock;
use dispatch2::DispatchQueue;
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_audio_types::{AudioBuffer, AudioStreamBasicDescription, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved};
use objc2_core_graphics::CGPreflightScreenCaptureAccess;
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMBlockBuffer, CMSampleBuffer, CMTime,
    kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
};
use objc2_foundation::{NSArray, NSError, NSObject, NSObjectProtocol};
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput, SCStreamOutputType,
};

use crate::feed::{from_interleaved, interleave};
use crate::{AudioEncoder, AudioError, AudioPacket, CHANNELS, CaptureConfig, SAMPLE_RATE};

const START_TIMEOUT: Duration = Duration::from_secs(5);

/// Up to two buffers: ScreenCaptureKit delivers planar (one buffer per channel) float audio.
#[repr(C)]
struct BufferList2 {
    number_buffers: u32,
    buffers: [AudioBuffer; 2],
}

/// Per-stream state touched only from the (serial) sample-handler queue.
struct State {
    encoder: AudioEncoder,
    on_packet: Box<dyn FnMut(AudioPacket) + Send>,
    first_pts_us: Option<i64>,
    interleaved: Vec<f32>,
}

struct Ivars {
    state: Mutex<State>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "OpenDeskAudioCaptureOutput"]
    #[ivars = Ivars]
    struct Output;

    unsafe impl NSObjectProtocol for Output {}

    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind != SCStreamOutputType::Audio {
                return;
            }
            // Never unwind into ScreenCaptureKit.
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut state = self.ivars().state.lock().unwrap_or_else(|p| p.into_inner());
                // SAFETY: `sample` is a valid audio sample buffer for the duration of this call.
                unsafe { handle_sample(&mut state, sample) };
            }));
        }
    }
);

impl Output {
    fn new(state: State) -> Retained<Self> {
        let this = Self::alloc().set_ivars(Ivars { state: Mutex::new(state) });
        // SAFETY: NSObject's init on a freshly allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

fn pts_us(t: CMTime) -> Option<i64> {
    (t.timescale > 0).then(|| (i128::from(t.value) * 1_000_000 / i128::from(t.timescale)) as i64)
}

/// Copies the sample buffer's audio into interleaved stereo and feeds the encoder.
unsafe fn handle_sample(state: &mut State, sample: &CMSampleBuffer) {
    // SAFETY (whole fn): CoreMedia calls on a valid sample buffer; the buffer list points into
    // `block`, which we hold until the end of the function.
    unsafe {
        if !sample.is_valid() || !sample.data_is_ready() {
            return;
        }
        let Some(desc) = sample.format_description() else { return };
        let asbd: *const AudioStreamBasicDescription = CMAudioFormatDescriptionGetStreamBasicDescription(&desc);
        let Some(asbd) = asbd.as_ref() else { return };
        if asbd.mFormatFlags & kAudioFormatFlagIsFloat == 0 || asbd.mBitsPerChannel != 32 {
            return; // ScreenCaptureKit always sends f32; anything else we skip.
        }
        let channels = asbd.mChannelsPerFrame.max(1) as usize;
        let planar = asbd.mFormatFlags & kAudioFormatFlagIsNonInterleaved != 0;

        let mut list = BufferList2 { number_buffers: 0, buffers: [AudioBuffer { mNumberChannels: 0, mDataByteSize: 0, mData: std::ptr::null_mut() }; 2] };
        let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
        let status = sample.audio_buffer_list_with_retained_block_buffer(
            std::ptr::null_mut(),
            (&raw mut list).cast(),
            std::mem::size_of::<BufferList2>(),
            None,
            None,
            kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment,
            &mut block,
        );
        if status != 0 {
            return;
        }
        // Release the retained block buffer when we're done.
        let _block = (!block.is_null()).then(|| objc2_core_foundation::CFRetained::from_raw(std::ptr::NonNull::new_unchecked(block)));

        let slice = |b: &AudioBuffer| -> &[f32] {
            if b.mData.is_null() { &[] } else { std::slice::from_raw_parts(b.mData.cast::<f32>(), b.mDataByteSize as usize / 4) }
        };
        let n = list.number_buffers as usize;
        state.interleaved.clear();
        match (planar, n) {
            (true, 2..) => interleave(slice(&list.buffers[0]), slice(&list.buffers[1]), &mut state.interleaved),
            (true, 1) => interleave(slice(&list.buffers[0]), slice(&list.buffers[0]), &mut state.interleaved),
            (false, 1..) => from_interleaved(slice(&list.buffers[0]), channels, &mut state.interleaved),
            _ => return,
        }

        let Some(pts) = pts_us(sample.presentation_time_stamp()) else { return };
        let first = *state.first_pts_us.get_or_insert(pts);
        let ts = (pts - first).max(0) as u64;
        let State { encoder, on_packet, interleaved, .. } = state;
        if let Err(e) = encoder.push(interleaved, ts, &mut **on_packet) {
            eprintln!("opendesk-audio: encode failed: {e}");
        }
    }
}

pub(crate) struct CaptureStream {
    stream: Retained<SCStream>,
    _output: Retained<Output>,
}

// SAFETY: SCStream may be started and stopped from any thread; the output object's state is
// behind a Mutex.
unsafe impl Send for CaptureStream {}

fn ns_err(what: &str, e: &NSError) -> AudioError {
    AudioError::Device(format!("{what}: {}", e.localizedDescription()))
}

impl CaptureStream {
    pub(crate) fn start(config: CaptureConfig, on_packet: Box<dyn FnMut(AudioPacket) + Send>) -> Result<Self, AudioError> {
        if !CGPreflightScreenCaptureAccess() {
            return Err(AudioError::PermissionDenied);
        }
        let encoder = AudioEncoder::new(config.bitrate_bps)?;

        // 1. The display to anchor the filter (audio is system-wide regardless).
        let (tx, rx) = mpsc::channel::<Result<Retained<SCShareableContent>, String>>();
        let done = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
            // SAFETY: the pointers are valid for the duration of the callback.
            let r = unsafe {
                match (Retained::retain(content), error.as_ref()) {
                    (Some(c), _) => Ok(c),
                    (None, Some(e)) => Err(e.localizedDescription().to_string()),
                    (None, None) => Err("no shareable content".into()),
                }
            };
            let _ = tx.send(r);
        });
        // SAFETY: plain ScreenCaptureKit call with a valid block.
        unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&done) };
        let content = rx
            .recv_timeout(START_TIMEOUT)
            .map_err(|_| AudioError::Device("ScreenCaptureKit did not answer".into()))?
            .map_err(AudioError::Device)?;
        // SAFETY: plain property access.
        let displays = unsafe { content.displays() };
        let display = displays.firstObject().ok_or_else(|| AudioError::Device("no display".into()))?;

        // SAFETY (rest): ScreenCaptureKit object setup with valid arguments.
        unsafe {
            let filter = SCContentFilter::initWithDisplay_excludingWindows(SCContentFilter::alloc(), &display, &NSArray::new());
            let cfg = SCStreamConfiguration::new();
            cfg.setCapturesAudio(true);
            cfg.setSampleRate(SAMPLE_RATE as isize);
            cfg.setChannelCount(CHANNELS as isize);
            cfg.setExcludesCurrentProcessAudio(true);
            // Minimal video: ScreenCaptureKit requires a display filter even for audio only.
            cfg.setWidth(2);
            cfg.setHeight(2);
            cfg.setMinimumFrameInterval(CMTime { value: 1, timescale: 1, flags: objc2_core_media::CMTimeFlags::Valid, epoch: 0 });

            let stream = SCStream::initWithFilter_configuration_delegate(SCStream::alloc(), &filter, &cfg, None);
            let output = Output::new(State { encoder, on_packet, first_pts_us: None, interleaved: Vec::new() });
            let queue = DispatchQueue::new("app.opendesk.audio-capture", None);
            stream
                .addStreamOutput_type_sampleHandlerQueue_error(
                    ProtocolObject::from_ref(&*output),
                    SCStreamOutputType::Audio,
                    Some(&queue),
                )
                .map_err(|e| ns_err("add audio output", &e))?;

            let (tx, rx) = mpsc::channel::<Option<String>>();
            let started = RcBlock::new(move |error: *mut NSError| {
                let _ = tx.send(error.as_ref().map(|e| e.localizedDescription().to_string()));
            });
            stream.startCaptureWithCompletionHandler(Some(&started));
            match rx.recv_timeout(START_TIMEOUT) {
                Ok(None) => {}
                Ok(Some(e)) => return Err(AudioError::Device(format!("start capture: {e}"))),
                Err(_) => return Err(AudioError::Device("start capture timed out".into())),
            }
            Ok(Self { stream, _output: output })
        }
    }
}

impl Drop for CaptureStream {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel::<()>();
        let done = RcBlock::new(move |_error: *mut NSError| {
            let _ = tx.send(());
        });
        // SAFETY: stopping a started stream; we wait so no callback runs after the output is
        // released.
        unsafe { self.stream.stopCaptureWithCompletionHandler(Some(&done)) };
        let _ = rx.recv_timeout(Duration::from_secs(2));
    }
}
