//! Stand-in for platforms without a capture backend yet: every start fails with
//! [`CaptureError::Unsupported`].

use crate::{CaptureError, FrameSlot};

/// A running capture of one monitor. Never constructed on this platform.
pub struct ScreenCapture {
    slot: FrameSlot,
}

impl ScreenCapture {
    /// Always [`CaptureError::Unsupported`] on this platform.
    pub fn primary(_max_fps: u32) -> Result<Self, CaptureError> {
        Err(CaptureError::Unsupported)
    }

    /// Always [`CaptureError::Unsupported`] on this platform.
    pub fn monitor(_index: usize, _max_fps: u32) -> Result<Self, CaptureError> {
        Err(CaptureError::Unsupported)
    }

    /// The mailbox holding the newest frame.
    pub fn frames(&self) -> &FrameSlot {
        &self.slot
    }
}
