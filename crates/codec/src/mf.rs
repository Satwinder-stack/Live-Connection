//! Media Foundation H.264 encoder MFTs: hardware (NVENC, Quick Sync, AMF through the vendors'
//! MFTs) and the Microsoft software encoder. No vendor SDKs: everything goes through MF.
//!
//! Hardware MFTs are asynchronous: they ask for input and announce output through
//! `IMFMediaEventGenerator` events (`METransformNeedInput` / `METransformHaveOutput`) and must be
//! unlocked with `MF_TRANSFORM_ASYNC_UNLOCK`. The software MFT is synchronous. Both are driven
//! one frame at a time, waiting briefly for each frame's output to keep latency at one frame.

use std::cell::Cell;
use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonBufferSize, CODECAPI_AVEncCommonMaxBitRate,
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, MEError, METransformHaveOutput,
    METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT,
    MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSTARTUP_LITE, MFShutdown, MFStartup, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_CBR,
    eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncH264VProfile_Base,
    eAVEncH264VProfile_ConstrainedBase, eAVEncH264VProfile_Main,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PWSTR};

use crate::CodecError;
use crate::nv12::{i420_to_nv12_into, yuv420_size};

/// How long an async MFT may take to ask for input before we give up on it.
const INPUT_TIMEOUT: Duration = Duration::from_secs(1);
/// How long to wait for the very first output (hardware warm-up).
const FIRST_OUTPUT_WAIT: Duration = Duration::from_secs(1);
/// How long to wait for each later frame's output before returning without one.
const OUTPUT_WAIT: Duration = Duration::from_millis(60);
/// Consecutive frames without output before the encoder counts as broken.
const MAX_STARVED: u32 = 5;
const POLL: Duration = Duration::from_micros(250);

// MF enum values used as plain UINT32 attributes.
const MF_VIDEO_TRANSFER_MATRIX_BT709: u32 = 1;
const MF_NOMINAL_RANGE_16_235: u32 = 2;
const MF_VIDEO_PRIMARIES_BT709: u32 = 2;
const MF_VIDEO_TRANS_FUNC_709: u32 = 5;

fn mf_err(context: &'static str) -> impl Fn(windows::core::Error) -> CodecError {
    move |e| CodecError::Encoder(format!("{context}: {e}"))
}

/// Joins this thread to the multithreaded apartment once. MF objects are free-threaded, so
/// the encoder may be created on one thread and used on another, as long as both are in the MTA.
fn ensure_com() {
    thread_local!(static DONE: Cell<bool> = const { Cell::new(false) });
    DONE.with(|done| {
        if !done.get() {
            // SAFETY: no preconditions. S_FALSE / RPC_E_CHANGED_MODE are fine: MF objects are
            // free-threaded either way. Never balanced, so the apartment stays alive.
            let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            done.set(true);
        }
    });
}

/// One `MFStartup`, balanced by `MFShutdown` on drop (MF reference-counts these).
struct Runtime;

impl Runtime {
    fn start() -> Result<Self, CodecError> {
        ensure_com();
        // SAFETY: no preconditions.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.map_err(mf_err("MFStartup"))?;
        Ok(Runtime)
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        // SAFETY: balances the MFStartup in `start`.
        let _ = unsafe { MFShutdown() };
    }
}

struct Candidate {
    activate: IMFActivate,
    name: String,
}

/// Registered H.264 encoders taking NV12, best first. `hardware` picks async hardware MFTs;
/// otherwise synchronous software MFTs.
fn enumerate(hardware: bool) -> Vec<Candidate> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let kind = if hardware {
        MFT_ENUM_FLAG_HARDWARE
    } else {
        MFT_ENUM_FLAG_SYNCMFT
    };
    let flags = MFT_ENUM_FLAG(kind.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: valid pointers to locals; on success `list` is a CoTaskMem array of `count`.
    let res = unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input as *const _),
            Some(&output as *const _),
            &mut list,
            &mut count,
        )
    };
    if let Err(e) = res {
        tracing::debug!("MFTEnumEx (hardware={hardware}) failed: {e}");
        return Vec::new();
    }
    let mut out = Vec::new();
    if !list.is_null() {
        // SAFETY: MFTEnumEx returned `count` initialised entries; we take ownership of each.
        let items = unsafe { std::slice::from_raw_parts_mut(list, count as usize) };
        for item in items.iter_mut() {
            if let Some(activate) = item.take() {
                let name =
                    friendly_name(&activate).unwrap_or_else(|| "H.264 encoder MFT".to_owned());
                out.push(Candidate { activate, name });
            }
        }
        // SAFETY: the array itself was allocated by MFTEnumEx with CoTaskMemAlloc.
        unsafe { CoTaskMemFree(Some(list as *const _)) };
    }
    out
}

fn friendly_name(activate: &IMFActivate) -> Option<String> {
    let mut value = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: valid out-pointers; the string is CoTaskMem-allocated and freed below.
    unsafe { activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut value, &mut len) }
        .ok()?;
    // SAFETY: GetAllocatedString returns a valid NUL-terminated string.
    let name = unsafe { value.to_string() }.ok();
    // SAFETY: allocated by GetAllocatedString.
    unsafe { CoTaskMemFree(Some(value.0 as *const _)) };
    name
}

/// Sets one encoder property; returns whether the encoder accepted it.
fn set_codec_value(api: &ICodecAPI, key: &GUID, value: VARIANT, what: &str) -> bool {
    // SAFETY: valid GUID and VARIANT pointers for the duration of the call.
    match unsafe { api.SetValue(key, &value) } {
        Ok(()) => true,
        Err(e) => {
            tracing::debug!("encoder does not accept {what}: {e}");
            false
        }
    }
}

/// Rate control: peak-constrained VBR with mean = peak = `bitrate`, so the stream never
/// exceeds the budget but a static screen costs only what its changes need (CBR made Quick
/// Sync pad still frames up to the full rate). Encoders that refuse it get CBR.
/// The rate-control buffer (VBV), as a fraction of a second of the creation bitrate: 100 ms.
/// It bounds how large one frame may be, which is what keeps keyframes small. At 1080p
/// (4.4 Mbit/s), Quick Sync's opening keyframe went from 165 to 86 KB (static) and from 179 to
/// 73 KB (busy), and long-haul e2e p95 went from ~380–440 to ~150–160 ms. The cost is a higher
/// rate on an idle screen, since the frames after a softer keyframe refine it (2.0 → 2.7
/// Mbit/s). Larger buffers (≥ 250 ms) made no difference.
/// The encoder's very first IDR was the same size with or without it, and the Microsoft
/// software MFT ignores it; keyframes requested later (on loss, every 10 s) are the ones it
/// bounds.
const VBV_DIVISOR: u32 = 10;

/// `keyframe_cap` sets the VBV buffer (see [`VBV_DIVISOR`]). It is set here, at creation
/// only: [`MfEncoder::set_bitrate`] never touches it, so after a lower runtime rate the
/// buffer is relatively larger (more than 100 ms), which is fine.
fn set_rate_control(api: &ICodecAPI, bitrate: u32, keyframe_cap: bool) {
    let vbr = set_codec_value(
        api,
        &CODECAPI_AVEncCommonRateControlMode,
        VARIANT::from(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32),
        "peak-constrained VBR",
    ) && set_codec_value(
        api,
        &CODECAPI_AVEncCommonMaxBitRate,
        VARIANT::from(bitrate),
        "peak bitrate",
    );
    if !vbr {
        set_codec_value(
            api,
            &CODECAPI_AVEncCommonRateControlMode,
            VARIANT::from(eAVEncCommonRateControlMode_CBR.0 as u32),
            "CBR",
        );
    }
    tracing::debug!(
        "H.264 rate control: {}",
        if vbr { "peak-constrained VBR" } else { "CBR" }
    );
    set_codec_value(
        api,
        &CODECAPI_AVEncCommonMeanBitRate,
        VARIANT::from(bitrate),
        "bitrate",
    );
    if keyframe_cap {
        set_codec_value(
            api,
            &CODECAPI_AVEncCommonBufferSize,
            VARIANT::from(bitrate / VBV_DIVISOR),
            "VBV buffer size",
        );
    }
}

fn video_type(
    subtype: &GUID,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<IMFMediaType, CodecError> {
    let set = mf_err("media type");
    // SAFETY: plain attribute calls on a fresh media type.
    unsafe {
        let t = MFCreateMediaType().map_err(mf_err("MFCreateMediaType"))?;
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(&set)?;
        t.SetGUID(&MF_MT_SUBTYPE, subtype).map_err(&set)?;
        t.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(width) << 32) | u64::from(height),
        )
        .map_err(&set)?;
        t.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1)
            .map_err(&set)?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1u64 << 32) | 1)
            .map_err(&set)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
            .map_err(&set)?;
        // BT.709 limited range, matching the I420 conversion.
        t.SetUINT32(&MF_MT_YUV_MATRIX, MF_VIDEO_TRANSFER_MATRIX_BT709)
            .map_err(&set)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MF_NOMINAL_RANGE_16_235)
            .map_err(&set)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MF_VIDEO_PRIMARIES_BT709)
            .map_err(&set)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MF_VIDEO_TRANS_FUNC_709)
            .map_err(&set)?;
        Ok(t)
    }
}

/// One configured, streaming Media Foundation H.264 encoder.
pub(crate) struct MfEncoder {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    /// The peak bitrate set on the encoder (peak-constrained VBR).
    peak_bps: u32,
    activate: IMFActivate,
    name: String,
    hardware: bool,
    profile: u32,
    width: u32,
    height: u32,
    frame_duration: i64,
    frame_index: i64,
    need_input: u32,
    outputs: VecDeque<Vec<u8>>,
    provides_samples: bool,
    output_buffer_size: u32,
    starved: u32,
    produced_any: bool,
    sequence_header: Vec<u8>,
    // Last: MFShutdown only after every MF object above is released.
    _runtime: Runtime,
}

// SAFETY: Media Foundation transforms and their attributes are free-threaded COM objects used
// from the multithreaded apartment (every entry point calls `ensure_com`). The encoder is only
// ever used through `&mut self`, so one thread at a time.
unsafe impl Send for MfEncoder {}

impl MfEncoder {
    /// Opens the `index`th hardware or software encoder. `Ok(None)` when there is no such
    /// encoder; `Err` when it exists but could not be configured.
    pub(crate) fn open(
        hardware: bool,
        index: usize,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        keyframe_cap: bool,
    ) -> Result<Option<MfEncoder>, CodecError> {
        let runtime = Runtime::start()?;
        let mut list = enumerate(hardware);
        if index >= list.len() {
            return Ok(None);
        }
        let Candidate { activate, name } = list.swap_remove(index);
        drop(list);
        match Self::configure(&activate, width, height, fps, bitrate, keyframe_cap) {
            Ok(parts) => Ok(Some(MfEncoder {
                transform: parts.transform,
                events: parts.events,
                codec_api: parts.codec_api,
                peak_bps: bitrate,
                activate,
                name,
                hardware,
                profile: parts.profile,
                width,
                height,
                frame_duration: 10_000_000 / i64::from(fps.max(1)),
                frame_index: 0,
                need_input: 0,
                outputs: VecDeque::new(),
                provides_samples: parts.provides_samples,
                output_buffer_size: parts.output_buffer_size,
                starved: 0,
                produced_any: false,
                sequence_header: parts.sequence_header,
                _runtime: runtime,
            })),
            Err(e) => {
                // SAFETY: releases whatever ActivateObject created.
                let _ = unsafe { activate.ShutdownObject() };
                let reason = match e {
                    CodecError::Encoder(msg) => msg,
                    other => other.to_string(),
                };
                Err(CodecError::Encoder(format!("{name}: {reason}")))
            }
        }
    }

    fn configure(
        activate: &IMFActivate,
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        keyframe_cap: bool,
    ) -> Result<Parts, CodecError> {
        // SAFETY: standard MFT set-up sequence; every pointer passed is to a live local.
        unsafe {
            let transform: IMFTransform = activate
                .ActivateObject()
                .map_err(mf_err("ActivateObject"))?;
            let attrs = transform.GetAttributes().ok();
            let is_async = attrs
                .as_ref()
                .is_some_and(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC) == Ok(1));
            if let Some(a) = &attrs {
                if is_async {
                    a.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .map_err(mf_err("async unlock"))?;
                }
                let _ = a.SetUINT32(&MF_LOW_LATENCY, 1);
            }

            // Rate control and latency must be set before the media types.
            let codec_api: Option<ICodecAPI> = transform.cast().ok();
            if let Some(api) = &codec_api {
                set_codec_value(
                    api,
                    &CODECAPI_AVLowLatencyMode,
                    VARIANT::from(true),
                    "low latency",
                );
                set_rate_control(api, bitrate, keyframe_cap);
                set_codec_value(
                    api,
                    &CODECAPI_AVEncMPVDefaultBPictureCount,
                    VARIANT::from(0u32),
                    "no B-frames",
                );
                set_codec_value(
                    api,
                    &CODECAPI_AVEncMPVGOPSize,
                    VARIANT::from(fps * 10),
                    "GOP size",
                );
            }

            // Encoders want the output type first. Constrained baseline is preferred; plain
            // baseline and then main are accepted (WebCodecs decodes all three).
            let mut profile = None;
            for p in [
                eAVEncH264VProfile_ConstrainedBase,
                eAVEncH264VProfile_Base,
                eAVEncH264VProfile_Main,
            ] {
                let t = video_type(&MFVideoFormat_H264, width, height, fps)?;
                t.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)
                    .map_err(mf_err("media type"))?;
                t.SetUINT32(&MF_MT_MPEG2_PROFILE, p.0 as u32)
                    .map_err(mf_err("media type"))?;
                if transform.SetOutputType(0, &t, 0).is_ok() {
                    profile = Some(p.0 as u32);
                    break;
                }
            }
            let profile =
                profile.ok_or_else(|| CodecError::Encoder("no supported H.264 profile".into()))?;

            let input = video_type(&MFVideoFormat_NV12, width, height, fps)?;
            input
                .SetUINT32(&MF_MT_DEFAULT_STRIDE, width)
                .map_err(mf_err("media type"))?;
            if transform.SetInputType(0, &input, 0).is_err() {
                set_available_nv12_input(&transform, width, height, fps)?;
            }

            let info = transform
                .GetOutputStreamInfo(0)
                .map_err(mf_err("GetOutputStreamInfo"))?;
            let provides_samples = info.dwFlags
                & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32
                    | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0 as u32)
                != 0;
            let output_buffer_size = info.cbSize.max(yuv420_size(width, height) as u32);

            let sequence_header = transform
                .GetOutputCurrentType(0)
                .ok()
                .and_then(|t| {
                    let size = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()?;
                    let mut buf = vec![0u8; size as usize];
                    t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut buf, None)
                        .ok()?;
                    Some(buf)
                })
                .unwrap_or_default();

            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(mf_err("begin streaming"))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(mf_err("start of stream"))?;
            let events = if is_async {
                Some(
                    transform
                        .cast::<IMFMediaEventGenerator>()
                        .map_err(mf_err("event generator"))?,
                )
            } else {
                None
            };
            Ok(Parts {
                transform,
                events,
                codec_api,
                profile,
                provides_samples,
                output_buffer_size,
                sequence_header,
            })
        }
    }

    /// The encoder's friendly name, e.g. "NVIDIA H.264 Encoder MFT".
    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    /// True for a hardware MFT.
    pub(crate) fn is_hardware(&self) -> bool {
        self.hardware
    }

    /// The `eAVEncH264VProfile` value that was accepted (256 constrained baseline, 66 baseline,
    /// 77 main).
    pub(crate) fn profile(&self) -> u32 {
        self.profile
    }

    /// SPS/PPS from the output media type, if the encoder publishes them out of band.
    pub(crate) fn sequence_header(&self) -> &[u8] {
        &self.sequence_header
    }

    /// Changes the target bitrate while encoding (Media Foundation H.264 encoders accept
    /// mean bitrate changes mid-stream, Windows 8+). Only the mean changes: changing the peak
    /// made both Quick Sync and the Microsoft software encoder insert an IDR frame, while a
    /// mean change does not. The peak, set at start, stays as the ceiling. A mean above it is
    /// the one case that raises the peak, accepting that keyframe, since a mean above the peak
    /// is invalid. Returns false if the encoder refused the new mean.
    pub(crate) fn set_bitrate(&mut self, bps: u32) -> bool {
        ensure_com();
        let Some(api) = &self.codec_api else {
            return false;
        };
        // Ignored by encoders that fell back to CBR, which has no separate peak.
        if bps > self.peak_bps
            && set_codec_value(
                api,
                &CODECAPI_AVEncCommonMaxBitRate,
                VARIANT::from(bps),
                "peak bitrate",
            )
        {
            self.peak_bps = bps;
        }
        set_codec_value(
            api,
            &CODECAPI_AVEncCommonMeanBitRate,
            VARIANT::from(bps),
            "bitrate",
        )
    }

    /// Encodes one I420 frame; returns an Annex B access unit, or `None` if the encoder has not
    /// produced one yet. An error means the encoder is unusable: the caller falls back.
    pub(crate) fn encode(
        &mut self,
        i420: &[u8],
        force_keyframe: bool,
    ) -> Result<Option<Vec<u8>>, CodecError> {
        ensure_com();
        if force_keyframe && let Some(api) = &self.codec_api {
            set_codec_value(
                api,
                &CODECAPI_AVEncVideoForceKeyFrame,
                VARIANT::from(1u32),
                "force keyframe",
            );
        }
        let sample = self.input_sample(i420)?;
        if self.events.is_some() {
            self.encode_async(&sample)?;
        } else {
            self.encode_sync(&sample)?;
        }
        self.frame_index += 1;
        match self.outputs.pop_front() {
            Some(au) => {
                self.starved = 0;
                self.produced_any = true;
                Ok(Some(au))
            }
            None => {
                self.starved += 1;
                let async_never_started = self.events.is_some() && !self.produced_any;
                if async_never_started || self.starved >= MAX_STARVED {
                    Err(CodecError::Encoder(format!(
                        "{} produced no output",
                        self.name
                    )))
                } else {
                    Ok(None)
                }
            }
        }
    }

    fn encode_sync(&mut self, sample: &IMFSample) -> Result<(), CodecError> {
        // SAFETY: a valid sample for input stream 0.
        match unsafe { self.transform.ProcessInput(0, sample, 0) } {
            Err(e) if e.code() == MF_E_NOTACCEPTING => {
                self.drain_sync()?;
                // SAFETY: as above.
                unsafe { self.transform.ProcessInput(0, sample, 0) }
                    .map_err(mf_err("ProcessInput"))?;
            }
            r => r.map_err(mf_err("ProcessInput"))?,
        }
        self.drain_sync()
    }

    fn drain_sync(&mut self) -> Result<(), CodecError> {
        // Bounded: a stream change returns true without output, once.
        for _ in 0..16 {
            if !self.process_output()? {
                break;
            }
        }
        Ok(())
    }

    fn encode_async(&mut self, sample: &IMFSample) -> Result<(), CodecError> {
        let deadline = Instant::now() + INPUT_TIMEOUT;
        while self.need_input == 0 {
            if !self.pump()? {
                if Instant::now() > deadline {
                    return Err(CodecError::Encoder(format!(
                        "{} stopped requesting input",
                        self.name
                    )));
                }
                std::thread::sleep(POLL);
            }
        }
        // SAFETY: the MFT asked for input; a valid sample for stream 0.
        unsafe { self.transform.ProcessInput(0, sample, 0) }.map_err(mf_err("ProcessInput"))?;
        self.need_input -= 1;

        let wait = if self.produced_any {
            OUTPUT_WAIT
        } else {
            FIRST_OUTPUT_WAIT
        };
        let deadline = Instant::now() + wait;
        while self.outputs.is_empty() {
            if !self.pump()? {
                if Instant::now() > deadline {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }
        // Collect whatever else is ready (input requests, more output) without waiting.
        while self.pump()? {}
        Ok(())
    }

    /// Handles one pending event of an async MFT. Returns false if there was none.
    fn pump(&mut self) -> Result<bool, CodecError> {
        let event = {
            let Some(events) = &self.events else {
                return Ok(false);
            };
            // SAFETY: non-blocking query of the MFT's event queue.
            match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(false),
                Err(e) => return Err(mf_err("GetEvent")(e)),
            }
        };
        // SAFETY: reading attributes of a valid event.
        let (kind, status) = unsafe {
            (
                event.GetType().map_err(mf_err("event type"))?,
                event.GetStatus().map_err(mf_err("event status"))?,
            )
        };
        status.ok().map_err(mf_err("encoder event"))?;
        if kind == METransformNeedInput.0 as u32 {
            self.need_input += 1;
        } else if kind == METransformHaveOutput.0 as u32 {
            self.process_output()?;
        } else if kind == MEError.0 as u32 {
            return Err(CodecError::Encoder(format!(
                "{} reported an error",
                self.name
            )));
        }
        Ok(true)
    }

    /// One `ProcessOutput` call. Returns true if it produced output or handled a format change.
    fn process_output(&mut self) -> Result<bool, CodecError> {
        let sample = if self.provides_samples {
            None
        } else {
            Some(self.output_sample()?)
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(sample),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        // SAFETY: one output buffer for stream 0, as the MFT expects.
        let result = unsafe { self.transform.ProcessOutput(0, &mut buffers, &mut status) };
        // SAFETY: each field is taken exactly once; we own the references now.
        let (out_sample, events) = unsafe {
            (
                ManuallyDrop::take(&mut buffers[0].pSample),
                ManuallyDrop::take(&mut buffers[0].pEvents),
            )
        };
        drop(events);
        match result {
            Ok(()) => {
                if let Some(sample) = out_sample {
                    let bytes = sample_bytes(&sample)?;
                    if !bytes.is_empty() {
                        self.outputs.push_back(bytes);
                    }
                }
                Ok(true)
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(false),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // SAFETY: renegotiate the output type the MFT now proposes.
                unsafe {
                    let t = self
                        .transform
                        .GetOutputAvailableType(0, 0)
                        .map_err(mf_err("stream change"))?;
                    self.transform
                        .SetOutputType(0, &t, 0)
                        .map_err(mf_err("stream change"))?;
                    let info = self
                        .transform
                        .GetOutputStreamInfo(0)
                        .map_err(mf_err("GetOutputStreamInfo"))?;
                    self.output_buffer_size = info.cbSize.max(self.output_buffer_size);
                }
                Ok(true)
            }
            Err(e) => Err(mf_err("ProcessOutput")(e)),
        }
    }

    fn output_sample(&self) -> Result<IMFSample, CodecError> {
        // SAFETY: plain allocations.
        unsafe {
            let buffer = MFCreateMemoryBuffer(self.output_buffer_size)
                .map_err(mf_err("MFCreateMemoryBuffer"))?;
            let sample = MFCreateSample().map_err(mf_err("MFCreateSample"))?;
            sample.AddBuffer(&buffer).map_err(mf_err("AddBuffer"))?;
            Ok(sample)
        }
    }

    fn input_sample(&self, i420: &[u8]) -> Result<IMFSample, CodecError> {
        let size = yuv420_size(self.width, self.height);
        if i420.len() != size {
            return Err(CodecError::Frame("I420 buffer has the wrong size"));
        }
        // SAFETY: the buffer is locked while we write exactly `size` bytes into it.
        unsafe {
            let buffer =
                MFCreateMemoryBuffer(size as u32).map_err(mf_err("MFCreateMemoryBuffer"))?;
            let mut ptr = std::ptr::null_mut();
            let mut max = 0u32;
            buffer
                .Lock(&mut ptr, Some(&mut max), None)
                .map_err(mf_err("Lock"))?;
            if ptr.is_null() || (max as usize) < size {
                let _ = buffer.Unlock();
                return Err(CodecError::Encoder("input buffer too small".into()));
            }
            i420_to_nv12_into(
                i420,
                self.width,
                self.height,
                std::slice::from_raw_parts_mut(ptr, size),
            );
            buffer.Unlock().map_err(mf_err("Unlock"))?;
            buffer
                .SetCurrentLength(size as u32)
                .map_err(mf_err("SetCurrentLength"))?;
            let sample = MFCreateSample().map_err(mf_err("MFCreateSample"))?;
            sample.AddBuffer(&buffer).map_err(mf_err("AddBuffer"))?;
            sample
                .SetSampleTime(self.frame_index * self.frame_duration)
                .map_err(mf_err("SetSampleTime"))?;
            sample
                .SetSampleDuration(self.frame_duration)
                .map_err(mf_err("SetSampleDuration"))?;
            Ok(sample)
        }
    }
}

impl Drop for MfEncoder {
    fn drop(&mut self) {
        // SAFETY: orderly shutdown of a streaming MFT; errors are irrelevant at this point.
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

struct Parts {
    transform: IMFTransform,
    events: Option<IMFMediaEventGenerator>,
    codec_api: Option<ICodecAPI>,
    profile: u32,
    provides_samples: bool,
    output_buffer_size: u32,
    sequence_header: Vec<u8>,
}

/// Fallback for MFTs that reject our hand-built input type: take their own NV12 proposal and
/// set our frame size and rate on it.
fn set_available_nv12_input(
    transform: &IMFTransform,
    width: u32,
    height: u32,
    fps: u32,
) -> Result<(), CodecError> {
    for i in 0..32 {
        // SAFETY: enumerating the MFT's proposed input types.
        let Ok(t) = (unsafe { transform.GetInputAvailableType(0, i) }) else {
            break;
        };
        // SAFETY: attribute calls on a valid media type.
        unsafe {
            if t.GetGUID(&MF_MT_SUBTYPE).ok() != Some(MFVideoFormat_NV12) {
                continue;
            }
            let _ = t.SetUINT64(
                &MF_MT_FRAME_SIZE,
                (u64::from(width) << 32) | u64::from(height),
            );
            let _ = t.SetUINT64(&MF_MT_FRAME_RATE, (u64::from(fps) << 32) | 1);
            if transform.SetInputType(0, &t, 0).is_ok() {
                return Ok(());
            }
        }
    }
    Err(CodecError::Encoder(
        "encoder rejects NV12 input at this size".into(),
    ))
}

fn sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, CodecError> {
    // SAFETY: the buffer is locked while we copy `len` bytes out of it.
    unsafe {
        let buffer = sample
            .ConvertToContiguousBuffer()
            .map_err(mf_err("ConvertToContiguousBuffer"))?;
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        buffer
            .Lock(&mut ptr, None, Some(&mut len))
            .map_err(mf_err("Lock"))?;
        let bytes = if ptr.is_null() {
            Vec::new()
        } else {
            std::slice::from_raw_parts(ptr, len as usize).to_vec()
        };
        let _ = buffer.Unlock();
        Ok(bytes)
    }
}

/// Names of the registered encoders, hardware first, for diagnostics.
pub(crate) fn available_encoders() -> Vec<(String, bool)> {
    let Ok(_runtime) = Runtime::start() else {
        return Vec::new();
    };
    let mut names: Vec<_> = enumerate(true)
        .into_iter()
        .map(|c| (c.name, true))
        .collect();
    names.extend(enumerate(false).into_iter().map(|c| (c.name, false)));
    names
}

/// Opens every registered encoder in turn and encodes a few black frames with it.
pub(crate) fn probe(width: u32, height: u32) -> Vec<crate::EncoderProbe> {
    let mut out = Vec::new();
    for (index_in_kind, (name, hardware)) in
        available_encoders()
            .into_iter()
            .scan((0usize, 0usize), |counts, (name, hw)| {
                let slot = if hw { &mut counts.0 } else { &mut counts.1 };
                let index = *slot;
                *slot += 1;
                Some((index, (name, hw)))
            })
    {
        let result =
            match MfEncoder::open(hardware, index_in_kind, width, height, 30, 2_000_000, true) {
                Ok(Some(mut enc)) => {
                    let frame = vec![16u8; yuv420_size(width, height)];
                    let mut result = Err("no output after 3 frames".to_owned());
                    for _ in 0..3 {
                        match enc.encode(&frame, false) {
                            Ok(Some(_)) => {
                                result = Ok(format!("works, H.264 profile {}", enc.profile()));
                                break;
                            }
                            Ok(None) => {}
                            Err(e) => {
                                result = Err(e.to_string());
                                break;
                            }
                        }
                    }
                    result
                }
                Ok(None) => Err("disappeared during the probe".to_owned()),
                Err(e) => Err(e.to_string()),
            };
        out.push(crate::EncoderProbe {
            name,
            hardware,
            result,
        });
    }
    out
}
