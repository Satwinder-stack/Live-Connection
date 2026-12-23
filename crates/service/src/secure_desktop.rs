//! The secure-desktop helper: pure parts (wire format, desktop names, start/stop decisions).
//!
//! # Why it exists
//!
//! The agent (the Connected app) runs as the signed-in user on `winsta0\default`. The lock
//! screen, the sign-in screen after a lock, the Ctrl+Alt+Del screen and UAC prompts are on the
//! *secure desktop* (`winsta0\Winlogon`), which a user process can neither capture nor control.
//!
//! # How it works
//!
//! - The app tells the service a remote session is active ([`crate::Request::RemoteSession`],
//!   a lease refreshed at least every [`REMOTE_SESSION_LEASE`]).
//! - While that holds and unattended access is on, the service runs `--desktop-probe` (SYSTEM,
//!   console session) every couple of seconds. It reports the *input* desktop through its exit
//!   code ([`ProbeResult`]). The service cannot check this itself: it lives in session 0.
//! - When the input desktop is Winlogon, the service starts `--secure-desktop-helper <session>
//!   <service-pid>` as SYSTEM, with `TokenSessionId` = the console session, on
//!   `winsta0\Winlogon` ([`helper_action`]).
//! - The helper first creates a visible, topmost banner ([`BANNER_TEXT`]). If that fails, it
//!   exits before capturing anything. It then serves [`pipe_path`]`(session)`: the DACL admits
//!   SYSTEM and the console user only, remote clients are rejected, the client's session is
//!   checked, and every operation has a timeout.
//! - The app sends [`HelperRequest`]s (JSON with the service protocol's length prefix). For
//!   [`HelperRequest::GetFrame`] the helper answers with a raw frame ([`write_frame`]) at most
//!   every [`MIN_FRAME_INTERVAL`] (10 fps). [`HelperRequest::Input`] is injected with `SendInput`
//!   and gets no answer. The app does all encoding; the helper has no codecs.
//! - The helper exits when the input desktop is no longer Winlogon, when the service process
//!   ends, or after [`IDLE_TIMEOUT`] without a request ([`helper_exit_reason`]). The service also
//!   stops it when the remote session or unattended access ends.
//! - Ctrl+Alt+Del stays [`crate::Request::SendSas`] on the service pipe.
//!
//! Not covered: the sign-in screen after boot or sign-out. No user is signed in, so there is no
//! agent to carry the session.

use std::io::{self, Read, Write};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Text of the helper's banner on the secure desktop.
pub const BANNER_TEXT: &str = "Connected: remote session in progress";
/// Fastest frame rate: one frame per 100 ms (10 fps).
pub const MIN_FRAME_INTERVAL: Duration = Duration::from_millis(100);
/// The helper exits after this long without a request.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
/// Time for one request or answer once it has started.
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a [`crate::Request::RemoteSession`] `active: true` lasts unless refreshed.
pub const REMOTE_SESSION_LEASE: Duration = Duration::from_secs(15);
/// Largest input batch accepted in one request.
pub const MAX_EVENTS_PER_REQUEST: usize = 256;

/// The helper's pipe for a console session.
pub fn pipe_path(session: u32) -> String {
    format!(r"\\.\pipe\opendesk-secure-{session}")
}

// ---- Frames ---------------------------------------------------------------------------------

/// `format` value for 32-bit BGRA (byte order B, G, R, A), rows top to bottom.
pub const FORMAT_BGRA: u32 = 1;
/// Size of [`FrameHeader`] on the wire.
pub const HEADER_LEN: usize = 16;
/// Largest width or height accepted.
pub const MAX_DIMENSION: u32 = 16_384;
/// Largest pixel payload accepted (an 8K BGRA frame is about 133 MB).
pub const MAX_PIXEL_BYTES: usize = 256 * 1024 * 1024;

/// Describes the pixels that follow it. On the wire: four `u32` LE (width, height, stride,
/// format), after the message's `u32` LE length (header plus pixels).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bytes per row (at least `width * 4`).
    pub stride: u32,
    /// Pixel format ([`FORMAT_BGRA`]).
    pub format: u32,
}

/// A malformed frame.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    /// The pipe failed.
    #[error("pipe error: {0}")]
    Io(#[from] io::Error),
    /// Unknown pixel format.
    #[error("unknown pixel format {0}")]
    Format(u32),
    /// Dimensions, stride or length are inconsistent or too large.
    #[error("invalid frame: {0}")]
    Invalid(&'static str),
}

impl FrameHeader {
    /// A tightly packed BGRA frame.
    pub fn bgra(width: u32, height: u32) -> Self {
        FrameHeader {
            width,
            height,
            stride: width.saturating_mul(4),
            format: FORMAT_BGRA,
        }
    }

    /// Bytes of pixel data that follow the header.
    pub fn pixel_len(&self) -> usize {
        self.stride as usize * self.height as usize
    }

    /// Checks the header is something the protocol allows.
    ///
    /// # Errors
    ///
    /// [`FrameError::Format`] or [`FrameError::Invalid`].
    pub fn validate(&self) -> Result<(), FrameError> {
        if self.format != FORMAT_BGRA {
            return Err(FrameError::Format(self.format));
        }
        if self.width == 0 || self.height == 0 {
            return Err(FrameError::Invalid("empty frame"));
        }
        if self.width > MAX_DIMENSION || self.height > MAX_DIMENSION {
            return Err(FrameError::Invalid("frame too large"));
        }
        if (self.stride as u64) < self.width as u64 * 4 || !self.stride.is_multiple_of(4) {
            return Err(FrameError::Invalid("bad stride"));
        }
        if self.pixel_len() > MAX_PIXEL_BYTES {
            return Err(FrameError::Invalid("frame too large"));
        }
        Ok(())
    }

    /// The header's wire bytes.
    pub fn to_bytes(&self) -> [u8; HEADER_LEN] {
        let mut out = [0u8; HEADER_LEN];
        for (chunk, v) in out.as_chunks_mut::<4>().0.iter_mut().zip([
            self.width,
            self.height,
            self.stride,
            self.format,
        ]) {
            chunk.copy_from_slice(&v.to_le_bytes());
        }
        out
    }

    /// Parses wire bytes (not validated).
    pub fn from_bytes(b: &[u8; HEADER_LEN]) -> Self {
        let u = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        FrameHeader {
            width: u(0),
            height: u(4),
            stride: u(8),
            format: u(12),
        }
    }
}

/// Writes one frame: `u32` LE length, header, pixels.
///
/// # Errors
///
/// A header that fails [`FrameHeader::validate`], a pixel buffer of the wrong size, or I/O.
pub fn write_frame<W: Write>(
    w: &mut W,
    header: &FrameHeader,
    pixels: &[u8],
) -> Result<(), FrameError> {
    header.validate()?;
    if pixels.len() != header.pixel_len() {
        return Err(FrameError::Invalid(
            "pixel buffer does not match the header",
        ));
    }
    let len = (HEADER_LEN + pixels.len()) as u32;
    w.write_all(&len.to_le_bytes())?;
    w.write_all(&header.to_bytes())?;
    w.write_all(pixels)?;
    w.flush()?;
    Ok(())
}

/// Reads one frame written by [`write_frame`].
///
/// # Errors
///
/// An invalid header or length (checked before allocating), or I/O.
pub fn read_frame<R: Read>(r: &mut R) -> Result<(FrameHeader, Vec<u8>), FrameError> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    let mut head = [0u8; HEADER_LEN];
    if len < HEADER_LEN {
        return Err(FrameError::Invalid("frame shorter than its header"));
    }
    r.read_exact(&mut head)?;
    let header = FrameHeader::from_bytes(&head);
    header.validate()?;
    if len - HEADER_LEN != header.pixel_len() {
        return Err(FrameError::Invalid("length does not match the header"));
    }
    let mut pixels = vec![0u8; header.pixel_len()];
    r.read_exact(&mut pixels)?;
    Ok((header, pixels))
}

/// How long to wait before capturing the next frame so the rate stays at most 10 fps.
pub fn frame_delay(last: Option<Instant>, now: Instant) -> Duration {
    last.map_or(Duration::ZERO, |t| {
        MIN_FRAME_INTERVAL.saturating_sub(now.saturating_duration_since(t))
    })
}

// ---- Requests -------------------------------------------------------------------------------

/// App → helper. Sent with the service protocol's framing ([`crate::protocol::write_message`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HelperRequest {
    /// Capture the secure desktop; answered with one frame ([`read_frame`]).
    GetFrame,
    /// Inject input; no answer. At most [`MAX_EVENTS_PER_REQUEST`] events.
    Input {
        /// Events, applied in order.
        events: Vec<InputEvent>,
    },
}

/// One input event. Coordinates are pixels of the last frame (its top-left is 0,0).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputEvent {
    /// Move the pointer.
    MouseMove {
        /// X in frame pixels.
        x: i32,
        /// Y in frame pixels.
        y: i32,
    },
    /// Press or release a button.
    MouseButton {
        /// Which button.
        button: MouseButton,
        /// Pressed.
        down: bool,
    },
    /// Scroll, in wheel units (120 = one notch).
    Wheel {
        /// Amount; positive is up (or right).
        delta: i32,
        /// Horizontal wheel.
        horizontal: bool,
    },
    /// Press or release a key by Windows virtual-key code.
    Key {
        /// Virtual-key code.
        vk: u16,
        /// Pressed.
        down: bool,
    },
}

/// A mouse button.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    /// Left.
    Left,
    /// Right.
    Right,
    /// Middle.
    Middle,
}

/// Checks a request before acting on it.
///
/// # Errors
///
/// A reason to log.
pub fn check_request(req: &HelperRequest) -> Result<(), String> {
    if let HelperRequest::Input { events } = req
        && events.len() > MAX_EVENTS_PER_REQUEST
    {
        return Err(format!(
            "{} input events in one request (max {MAX_EVENTS_PER_REQUEST})",
            events.len()
        ));
    }
    Ok(())
}

/// Maps a frame pixel to `SendInput`'s absolute range (0..=65535 across the virtual desktop,
/// with `MOUSEEVENTF_VIRTUALDESK`), clamping to the frame.
pub fn to_absolute(x: i32, y: i32, width: u32, height: u32) -> (i32, i32) {
    let scale = |v: i32, size: u32| -> i32 {
        let max = size.saturating_sub(1).max(1) as i64;
        let v = (v as i64).clamp(0, max);
        ((v * 65_535 + max / 2) / max) as i32
    };
    (scale(x, width), scale(y, height))
}

/// True for virtual keys that `SendInput` must send with `KEYEVENTF_EXTENDEDKEY` (navigation
/// block, arrows, right Ctrl/Alt, Windows and menu keys, numpad divide, Num Lock, Print Screen).
pub fn is_extended_vk(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 | 0x2C | 0x2D | 0x2E | 0x5B | 0x5C | 0x5D | 0x6F | 0x90 | 0xA3 | 0xA5
    )
}

// ---- Desktops and decisions -----------------------------------------------------------------

/// The input desktop of the console session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputDesktop {
    /// The user's normal desktop.
    Default,
    /// The secure desktop (lock, sign-in, Ctrl+Alt+Del, UAC).
    Winlogon,
    /// Something else (e.g. a screen saver desktop).
    Other,
}

/// Classifies a desktop name from `GetUserObjectInformationW(UOI_NAME)`.
pub fn classify_desktop(name: &str) -> InputDesktop {
    let name = name.trim_end_matches('\0');
    if name.eq_ignore_ascii_case("Winlogon") {
        InputDesktop::Winlogon
    } else if name.eq_ignore_ascii_case("Default") {
        InputDesktop::Default
    } else {
        InputDesktop::Other
    }
}

/// What `--desktop-probe` found, carried in its exit code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProbeResult {
    /// The input desktop.
    Desktop(InputDesktop),
    /// It could not be determined.
    Failed,
}

impl ProbeResult {
    /// Exit code for the probe process.
    pub fn exit_code(self) -> u8 {
        match self {
            ProbeResult::Desktop(InputDesktop::Default) => 10,
            ProbeResult::Desktop(InputDesktop::Winlogon) => 11,
            ProbeResult::Desktop(InputDesktop::Other) => 12,
            ProbeResult::Failed => 13,
        }
    }

    /// Reads a probe's exit code. Codes the probe never uses (e.g. a crash) are failures.
    pub fn from_exit_code(code: u32) -> Self {
        match code {
            10 => ProbeResult::Desktop(InputDesktop::Default),
            11 => ProbeResult::Desktop(InputDesktop::Winlogon),
            12 => ProbeResult::Desktop(InputDesktop::Other),
            _ => ProbeResult::Failed,
        }
    }
}

/// What the service should do with the helper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperAction {
    /// Start it.
    Start,
    /// Stop it.
    Stop,
    /// Leave things as they are.
    Keep,
}

/// The service's decision. `desktop` is `None` when it was not probed (or the probe failed).
///
/// The helper runs only while a remote session is active, unattended access is on, and the
/// input desktop is Winlogon.
pub fn helper_action(
    remote_session: bool,
    unattended_active: bool,
    desktop: Option<InputDesktop>,
    helper_running: bool,
) -> HelperAction {
    let allowed = remote_session && unattended_active;
    match (helper_running, allowed, desktop) {
        (true, false, _) => HelperAction::Stop,
        (true, true, Some(InputDesktop::Default | InputDesktop::Other)) => HelperAction::Stop,
        (false, true, Some(InputDesktop::Winlogon)) => HelperAction::Start,
        _ => HelperAction::Keep,
    }
}

/// True if the service should probe the desktop now: only when a helper could be started.
pub fn should_probe(remote_session: bool, unattended_active: bool, helper_running: bool) -> bool {
    remote_session && unattended_active && !helper_running
}

/// Why the helper ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// The input desktop is no longer Winlogon.
    DesktopChanged,
    /// The service process ended.
    ServiceStopped,
    /// The agent (the only allowed client) ended.
    AgentStopped,
    /// No request for [`IDLE_TIMEOUT`].
    Idle,
    /// The banner could not be shown (or disappeared).
    BannerUnavailable,
}

/// The helper's own check, run several times a second.
pub fn helper_exit_reason(
    desktop: Option<InputDesktop>,
    service_alive: bool,
    agent_alive: bool,
    banner_visible: bool,
    idle: Duration,
) -> Option<ExitReason> {
    if !banner_visible {
        Some(ExitReason::BannerUnavailable)
    } else if !service_alive {
        Some(ExitReason::ServiceStopped)
    } else if !agent_alive {
        Some(ExitReason::AgentStopped)
    } else if desktop != Some(InputDesktop::Winlogon) {
        Some(ExitReason::DesktopChanged)
    } else if idle >= IDLE_TIMEOUT {
        Some(ExitReason::Idle)
    } else {
        None
    }
}

/// The app's "a remote session is active" lease.
#[derive(Debug, Clone, Copy, Default)]
pub struct RemoteSessionLease {
    until: Option<Instant>,
}

impl RemoteSessionLease {
    /// Records `RemoteSession { active }` received at `now`.
    pub fn set(&mut self, active: bool, now: Instant) {
        self.until = active.then(|| now + REMOTE_SESSION_LEASE);
    }

    /// True while the lease has not expired.
    pub fn is_active(&self, now: Instant) -> bool {
        self.until.is_some_and(|t| now < t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_round_trip_and_layout() {
        let h = FrameHeader::bgra(1920, 1080);
        assert_eq!(h.stride, 7680);
        let b = h.to_bytes();
        assert_eq!(&b[0..4], &1920u32.to_le_bytes());
        assert_eq!(&b[12..16], &FORMAT_BGRA.to_le_bytes());
        assert_eq!(FrameHeader::from_bytes(&b), h);
        assert!(h.validate().is_ok());
    }

    #[test]
    fn header_validation() {
        assert!(matches!(
            FrameHeader {
                format: 2,
                ..FrameHeader::bgra(4, 4)
            }
            .validate(),
            Err(FrameError::Format(2))
        ));
        assert!(FrameHeader::bgra(0, 4).validate().is_err());
        assert!(FrameHeader::bgra(MAX_DIMENSION + 1, 4).validate().is_err());
        assert!(
            FrameHeader {
                stride: 12,
                ..FrameHeader::bgra(4, 4)
            }
            .validate()
            .is_err()
        );
        assert!(
            FrameHeader {
                stride: 18,
                ..FrameHeader::bgra(4, 4)
            }
            .validate()
            .is_err()
        );
        assert!(
            FrameHeader {
                stride: 32,
                ..FrameHeader::bgra(4, 4)
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn frame_round_trip() {
        let h = FrameHeader::bgra(3, 2);
        let pixels: Vec<u8> = (0..24).collect();
        let mut wire = Vec::new();
        write_frame(&mut wire, &h, &pixels).unwrap();
        assert_eq!(wire.len(), 4 + HEADER_LEN + 24);
        assert_eq!(&wire[0..4], &((HEADER_LEN + 24) as u32).to_le_bytes());
        let (h2, p2) = read_frame(&mut wire.as_slice()).unwrap();
        assert_eq!((h2, p2), (h, pixels));
    }

    #[test]
    fn frame_rejects_mismatches() {
        let h = FrameHeader::bgra(3, 2);
        assert!(write_frame(&mut Vec::new(), &h, &[0u8; 23]).is_err());
        let mut wire = Vec::new();
        write_frame(&mut wire, &h, &[0u8; 24]).unwrap();
        wire[0] = wire[0].wrapping_add(1); // length no longer matches the header
        assert!(read_frame(&mut wire.as_slice()).is_err());
        let short = 8u32.to_le_bytes();
        assert!(matches!(
            read_frame(&mut short.as_slice()),
            Err(FrameError::Invalid(_))
        ));
        // A huge header is refused before allocating.
        let mut big = Vec::new();
        big.extend_from_slice(&u32::MAX.to_le_bytes());
        big.extend_from_slice(&FrameHeader::bgra(MAX_DIMENSION, MAX_DIMENSION).to_bytes());
        assert!(read_frame(&mut big.as_slice()).is_err());
    }

    #[test]
    fn frame_rate_is_capped_at_10_fps() {
        let t = Instant::now();
        assert_eq!(frame_delay(None, t), Duration::ZERO);
        assert_eq!(frame_delay(Some(t), t), MIN_FRAME_INTERVAL);
        assert_eq!(
            frame_delay(Some(t), t + Duration::from_millis(40)),
            Duration::from_millis(60)
        );
        assert_eq!(
            frame_delay(Some(t), t + Duration::from_millis(250)),
            Duration::ZERO
        );
    }

    #[test]
    fn requests_serialize_and_are_bounded() {
        let req = HelperRequest::Input {
            events: vec![
                InputEvent::MouseMove { x: 5, y: 6 },
                InputEvent::MouseButton {
                    button: MouseButton::Left,
                    down: true,
                },
                InputEvent::Key {
                    vk: 0x0D,
                    down: false,
                },
            ],
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains(r#""type":"input""#) && json.contains(r#""kind":"mouse_move""#));
        assert_eq!(serde_json::from_str::<HelperRequest>(&json).unwrap(), req);
        assert_eq!(
            serde_json::to_string(&HelperRequest::GetFrame).unwrap(),
            r#"{"type":"get_frame"}"#
        );
        assert!(check_request(&req).is_ok());
        let flood = HelperRequest::Input {
            events: vec![InputEvent::Key { vk: 65, down: true }; 257],
        };
        assert!(check_request(&flood).is_err());
    }

    #[test]
    fn absolute_coordinates() {
        assert_eq!(to_absolute(0, 0, 1920, 1080), (0, 0));
        assert_eq!(to_absolute(1919, 1079, 1920, 1080), (65_535, 65_535));
        assert_eq!(to_absolute(-50, 5000, 1920, 1080), (0, 65_535));
        let (mx, _) = to_absolute(960, 0, 1921, 1);
        assert_eq!(mx, 32_768);
        assert_eq!(to_absolute(0, 0, 1, 1), (0, 0)); // no division by zero
    }

    #[test]
    fn extended_keys() {
        for vk in [0x25u16, 0x26, 0x2E, 0x24, 0xA3, 0xA5, 0x5B, 0x6F] {
            assert!(is_extended_vk(vk), "{vk:#x}");
        }
        for vk in [0x41u16, 0x0D, 0x10, 0xA2, 0xA4, 0x60, 0x20] {
            assert!(!is_extended_vk(vk), "{vk:#x}");
        }
    }

    #[test]
    fn desktop_names() {
        assert_eq!(classify_desktop("Winlogon"), InputDesktop::Winlogon);
        assert_eq!(classify_desktop("winlogon\0"), InputDesktop::Winlogon);
        assert_eq!(classify_desktop("Default"), InputDesktop::Default);
        assert_eq!(classify_desktop("Screen-saver"), InputDesktop::Other);
        assert_eq!(classify_desktop(""), InputDesktop::Other);
    }

    #[test]
    fn probe_exit_codes_round_trip() {
        for r in [
            ProbeResult::Desktop(InputDesktop::Default),
            ProbeResult::Desktop(InputDesktop::Winlogon),
            ProbeResult::Desktop(InputDesktop::Other),
            ProbeResult::Failed,
        ] {
            assert_eq!(ProbeResult::from_exit_code(r.exit_code().into()), r);
        }
        assert_eq!(ProbeResult::from_exit_code(0), ProbeResult::Failed);
        assert_eq!(
            ProbeResult::from_exit_code(0xC000_0005),
            ProbeResult::Failed
        );
    }

    #[test]
    fn start_only_with_session_unattended_and_winlogon() {
        use InputDesktop::*;
        let w = Some(Winlogon);
        assert_eq!(helper_action(true, true, w, false), HelperAction::Start);
        assert_eq!(helper_action(false, true, w, false), HelperAction::Keep);
        assert_eq!(helper_action(true, false, w, false), HelperAction::Keep);
        assert_eq!(
            helper_action(true, true, Some(Default), false),
            HelperAction::Keep
        );
        assert_eq!(helper_action(true, true, None, false), HelperAction::Keep);
        assert_eq!(helper_action(true, true, w, true), HelperAction::Keep);
    }

    #[test]
    fn stop_when_session_or_unattended_ends_or_desktop_leaves_winlogon() {
        use InputDesktop::*;
        assert_eq!(helper_action(false, true, None, true), HelperAction::Stop);
        assert_eq!(helper_action(true, false, None, true), HelperAction::Stop);
        assert_eq!(
            helper_action(true, true, Some(Default), true),
            HelperAction::Stop
        );
        assert_eq!(
            helper_action(true, true, Some(Other), true),
            HelperAction::Stop
        );
        assert_eq!(helper_action(true, true, None, true), HelperAction::Keep);
        assert!(should_probe(true, true, false));
        assert!(!should_probe(true, true, true));
        assert!(!should_probe(false, true, false));
        assert!(!should_probe(true, false, false));
    }

    #[test]
    fn helper_exit_rules() {
        use InputDesktop::*;
        let w = Some(Winlogon);
        let s = Duration::from_secs(1);
        assert_eq!(helper_exit_reason(w, true, true, true, s), None);
        assert_eq!(
            helper_exit_reason(w, true, true, false, s),
            Some(ExitReason::BannerUnavailable)
        );
        assert_eq!(
            helper_exit_reason(w, false, true, true, s),
            Some(ExitReason::ServiceStopped)
        );
        assert_eq!(
            helper_exit_reason(Some(Default), true, true, true, s),
            Some(ExitReason::DesktopChanged)
        );
        assert_eq!(
            helper_exit_reason(None, true, true, true, s),
            Some(ExitReason::DesktopChanged)
        );
        assert_eq!(
            helper_exit_reason(w, true, true, true, IDLE_TIMEOUT),
            Some(ExitReason::Idle)
        );
        assert_eq!(
            helper_exit_reason(w, true, false, true, s),
            Some(ExitReason::AgentStopped)
        );
        // The banner check comes first: never keep running without it.
        assert_eq!(
            helper_exit_reason(Some(Default), false, true, false, IDLE_TIMEOUT),
            Some(ExitReason::BannerUnavailable)
        );
    }

    #[test]
    fn remote_session_lease_expires() {
        let t = Instant::now();
        let mut lease = RemoteSessionLease::default();
        assert!(!lease.is_active(t));
        lease.set(true, t);
        assert!(lease.is_active(t + Duration::from_secs(14)));
        assert!(!lease.is_active(t + REMOTE_SESSION_LEASE));
        lease.set(false, t);
        assert!(!lease.is_active(t));
    }

    #[test]
    fn pipe_names_are_per_session() {
        assert_eq!(pipe_path(1), r"\\.\pipe\opendesk-secure-1");
        assert_ne!(pipe_path(1), pipe_path(2));
    }
}
