//! macOS playback (controller side) through Core Audio's default output unit.
//!
//! The output unit pulls audio on its own real-time thread through a render callback. The
//! callback never blocks: it fills from [`Feeder`] with `try_lock`, and plays silence for
//! anything it can't get right away. We ask for 48 kHz interleaved stereo f32; the unit
//! converts to whatever the device uses. Capture (host side) is not implemented on macOS yet.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use objc2_audio_toolbox::{
    AURenderCallbackStruct, AudioComponentDescription, AudioComponentFindNext,
    AudioComponentInstanceDispose, AudioComponentInstanceNew, AudioOutputUnitStart,
    AudioOutputUnitStop, AudioUnit, AudioUnitInitialize, AudioUnitRenderActionFlags,
    AudioUnitSetProperty, AudioUnitUninitialize, kAudioUnitManufacturer_Apple,
    kAudioUnitProperty_SetRenderCallback, kAudioUnitProperty_StreamFormat, kAudioUnitScope_Input,
    kAudioUnitSubType_DefaultOutput, kAudioUnitType_Output,
};
use objc2_core_audio_types::{
    AudioBufferList, AudioStreamBasicDescription, AudioTimeStamp, kAudioFormatFlagIsFloat,
    kAudioFormatFlagIsPacked, kAudioFormatLinearPCM,
};

use crate::feed::Feeder;
use crate::jitter::{JitterBuffer, JitterStats};
use crate::{AudioError, AudioPacket, CHANNELS, PlayerConfig, SAMPLE_RATE};

/// What the render callback reads. Boxed so its address stays fixed while the unit runs.
struct Shared {
    jitter: Arc<Mutex<JitterBuffer>>,
    feeder: Mutex<Feeder>,
}

pub(crate) struct PlaybackUnit {
    unit: AudioUnit,
    jitter: Arc<Mutex<JitterBuffer>>,
    /// Must outlive the unit; freed in `Drop` after the unit is disposed.
    shared: *mut Shared,
}

// SAFETY: the AudioUnit handle may be used from any thread; `shared` is only freed in Drop
// after the unit has stopped calling back.
unsafe impl Send for PlaybackUnit {}

fn check(status: i32, what: &str) -> Result<(), AudioError> {
    if status == 0 { Ok(()) } else { Err(AudioError::Device(format!("{what} failed (OSStatus {status})"))) }
}

impl PlaybackUnit {
    pub(crate) fn start(config: PlayerConfig) -> Result<Self, AudioError> {
        let jitter = Arc::new(Mutex::new(JitterBuffer::new(config.jitter)));
        let shared = Box::into_raw(Box::new(Shared { jitter: jitter.clone(), feeder: Mutex::new(Feeder::new()?) }));
        let mut me = Self { unit: std::ptr::null_mut(), jitter, shared };

        let mut desc = AudioComponentDescription {
            componentType: kAudioUnitType_Output,
            componentSubType: kAudioUnitSubType_DefaultOutput,
            componentManufacturer: kAudioUnitManufacturer_Apple,
            componentFlags: 0,
            componentFlagsMask: 0,
        };
        // SAFETY: plain Core Audio C calls with valid pointers. On any error `me` is dropped,
        // which disposes whatever was created.
        unsafe {
            let comp = AudioComponentFindNext(std::ptr::null_mut(), NonNull::from(&mut desc));
            if comp.is_null() {
                return Err(AudioError::Device("no default output device".into()));
            }
            check(AudioComponentInstanceNew(comp, NonNull::from(&mut me.unit)), "AudioComponentInstanceNew")?;

            let bytes = (std::mem::size_of::<f32>() * CHANNELS) as u32;
            let format = AudioStreamBasicDescription {
                mSampleRate: f64::from(SAMPLE_RATE),
                mFormatID: kAudioFormatLinearPCM,
                mFormatFlags: kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked,
                mBytesPerPacket: bytes,
                mFramesPerPacket: 1,
                mBytesPerFrame: bytes,
                mChannelsPerFrame: CHANNELS as u32,
                mBitsPerChannel: 32,
                mReserved: 0,
            };
            check(
                AudioUnitSetProperty(
                    me.unit,
                    kAudioUnitProperty_StreamFormat,
                    kAudioUnitScope_Input,
                    0,
                    (&raw const format).cast(),
                    std::mem::size_of_val(&format) as u32,
                ),
                "set stream format",
            )?;
            let callback = AURenderCallbackStruct { inputProc: Some(render), inputProcRefCon: me.shared.cast() };
            check(
                AudioUnitSetProperty(
                    me.unit,
                    kAudioUnitProperty_SetRenderCallback,
                    kAudioUnitScope_Input,
                    0,
                    (&raw const callback).cast(),
                    std::mem::size_of_val(&callback) as u32,
                ),
                "set render callback",
            )?;
            check(AudioUnitInitialize(me.unit), "AudioUnitInitialize")?;
            check(AudioOutputUnitStart(me.unit), "AudioOutputUnitStart")?;
        }
        Ok(me)
    }

    pub(crate) fn push(&self, packet: AudioPacket) {
        self.jitter.lock().unwrap_or_else(|p| p.into_inner()).push(packet);
    }

    pub(crate) fn stats(&self) -> JitterStats {
        self.jitter.lock().unwrap_or_else(|p| p.into_inner()).stats()
    }
}

impl Drop for PlaybackUnit {
    fn drop(&mut self) {
        // SAFETY: stop → uninitialise → dispose; after AudioOutputUnitStop returns, the
        // render callback is no longer running, so `shared` can be freed.
        unsafe {
            if !self.unit.is_null() {
                AudioOutputUnitStop(self.unit);
                AudioUnitUninitialize(self.unit);
                AudioComponentInstanceDispose(self.unit);
            }
            drop(Box::from_raw(self.shared));
        }
    }
}

/// Core Audio render callback: fill `io_data` with `frames` interleaved stereo frames.
unsafe extern "C-unwind" fn render(
    refcon: NonNull<c_void>,
    _flags: NonNull<AudioUnitRenderActionFlags>,
    _time: NonNull<AudioTimeStamp>,
    _bus: u32,
    frames: u32,
    io_data: *mut AudioBufferList,
) -> i32 {
    // SAFETY: refcon is the `Shared` we registered, alive until Drop stops the unit.
    let shared = unsafe { refcon.cast::<Shared>().as_ref() };
    let Some(list) = (unsafe { io_data.as_mut() }) else { return 0 };
    if list.mNumberBuffers == 0 {
        return 0;
    }
    let buf = &mut list.mBuffers[0];
    if buf.mData.is_null() {
        return 0;
    }
    let len = (frames as usize * CHANNELS).min(buf.mDataByteSize as usize / std::mem::size_of::<f32>());
    // SAFETY: Core Audio gives a buffer of mDataByteSize bytes in the format we set
    // (interleaved f32, one buffer).
    let out = unsafe { std::slice::from_raw_parts_mut(buf.mData.cast::<f32>(), len) };
    // Never unwind into Core Audio: on a panic, play silence.
    let filled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match shared.feeder.try_lock() {
        Ok(mut f) => {
            f.fill(&shared.jitter, out);
            true
        }
        Err(_) => false,
    }));
    if !matches!(filled, Ok(true)) {
        out.fill(0.0);
    }
    0
}
