//! openh264 backend: software, works on every machine (including Windows "N" editions).

use openh264::OpenH264API;
use openh264::encoder::{
    BitRate, ColorPrimaries, Complexity, Encoder, EncoderConfig, FrameRate, FrameType,
    IntraFramePeriod, MatrixCoefficients, Profile, RateControlMode, SpsPpsStrategy,
    TransferCharacteristics, UsageType, VuiConfig,
};
use openh264::formats::YUVBuffer;
use openh264_sys2::{ENCODER_OPTION_BITRATE, SBitrateInfo, SPATIAL_LAYER_ALL};

use crate::CodecError;

const MAX_SLICE_BYTES: u32 = 16_000;

fn encoder_threads() -> u16 {
    std::thread::available_parallelism().map_or(1, |n| n.get().min(4) as u16)
}

pub(crate) struct OpenH264Encoder {
    encoder: Encoder,
    width: u32,
    height: u32,
    fps: u32,
    /// The openh264 crate initialises the encoder on the first frame; options can only be
    /// set after that.
    started: bool,
}

impl OpenH264Encoder {
    pub(crate) fn new(
        width: u32,
        height: u32,
        fps: u32,
        bitrate_bps: u32,
    ) -> Result<Self, CodecError> {
        let vui = VuiConfig::new()
            .color_primaries(ColorPrimaries::Bt709)
            .transfer_characteristics(TransferCharacteristics::Bt709)
            .matrix_coefficients(MatrixCoefficients::Bt709)
            .full_range(false);
        let config = EncoderConfig::new()
            // ScreenContentRealTime was 3x slower on busy content (games, video) for the same
            // output size in `bench_threads_real_screen`, enough to drop below 10 fps at 1080p.
            .usage_type(UsageType::CameraVideoRealTime)
            .profile(Profile::Baseline)
            .rate_control_mode(RateControlMode::Bitrate)
            .bitrate(BitRate::from_bps(bitrate_bps))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            // Every frame must produce output: the controller's decoder relies on an unbroken chain.
            .skip_frames(false)
            .complexity(Complexity::Low)
            // A periodic keyframe bounds how long any corruption can last.
            .intra_frame_period(IntraFramePeriod::from_num_frames(fps * 10))
            // Repeat SPS/PPS with every keyframe so a decoder can join at any IDR.
            .sps_pps_strategy(SpsPpsStrategy::ConstantId)
            // openh264 only parallelises across slices: size-limited slices plus a few threads
            // roughly halve 1080p encode time (measured by `bench_threads`).
            .num_threads(encoder_threads())
            .max_slice_len(MAX_SLICE_BYTES)
            .vui(vui);
        let encoder = Encoder::with_api_config(OpenH264API::from_source(), config)?;
        Ok(OpenH264Encoder {
            encoder,
            width,
            height,
            fps,
            started: false,
        })
    }

    /// Changes the target bitrate while encoding, through openh264's `SetOption`, which
    /// updates rate control without restarting the stream (no keyframe). The total target is
    /// set, and openh264 spreads it over its single spatial layer. The layer's peak is left
    /// alone: it defaults to the level maximum, and openh264 rejects a peak below the
    /// current target.
    pub(crate) fn set_bitrate(&mut self, bps: u32) -> Result<(), CodecError> {
        if !self.started {
            // Nothing encoded yet, so nothing to keep: start over with the new rate.
            *self = Self::new(self.width, self.height, self.fps, bps)?;
            return Ok(());
        }
        let mut info = SBitrateInfo {
            iLayer: SPATIAL_LAYER_ALL,
            iBitrate: i32::try_from(bps).unwrap_or(i32::MAX),
        };
        // SAFETY: a live encoder, and a pointer to an SBitrateInfo, which is what
        // ENCODER_OPTION_BITRATE takes; openh264 only reads it during the call.
        let rc = unsafe {
            self.encoder
                .raw_api()
                .set_option(ENCODER_OPTION_BITRATE, (&raw mut info).cast())
        };
        if rc == 0 {
            Ok(())
        } else {
            Err(CodecError::Encoder(format!(
                "openh264 refused the bitrate {bps}: error {rc}"
            )))
        }
    }

    /// Encodes one I420 frame. Returns the Annex B access unit (empty if none) and whether it
    /// is a keyframe.
    pub(crate) fn encode(
        &mut self,
        i420: Vec<u8>,
        force_keyframe: bool,
    ) -> Result<(Vec<u8>, bool), CodecError> {
        if force_keyframe {
            self.encoder.force_intra_frame();
        }
        let yuv = YUVBuffer::from_vec(i420, self.width as usize, self.height as usize);
        let bitstream = self.encoder.encode(&yuv)?;
        self.started = true;
        let keyframe = matches!(bitstream.frame_type(), FrameType::IDR | FrameType::I);
        Ok((bitstream.to_vec(), keyframe))
    }
}
