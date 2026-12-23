//! OpenDesk wire protocol, shared by both ends of a session (and later by the servers).
//!
//! A session is one QUIC connection with:
//! * one **bidirectional control stream**, opened by the controller, carrying
//!   length-prefixed JSON [`Control`] messages in both directions;
//! * one **unidirectional video stream**, opened by the host, carrying [`VideoFrameHeader`]
//!   + H.264 Annex-B payloads.
//!
//! Any incompatible change must bump [`PROTOCOL_VERSION`] and [`ALPN`]. Adding a message
//! type or an optional field is compatible: a message type a peer doesn't know decodes as
//! [`Control::Unknown`] and is dropped by the reader, and unknown fields are ignored.

use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

/// [`Control::HostNotice`]: the window in front on the host runs as administrator, so input
/// can't reach it (Windows UIPI) unless the host allows control of administrator windows.
pub const NOTICE_ELEVATED_WINDOW: &str = "elevatedWindow";
/// TLS ALPN identifier; peers speaking another version fail the TLS handshake cleanly.
pub const ALPN: &[u8] = b"opendesk/1";
/// Default QUIC (UDP) port a host listens on.
pub const DEFAULT_SESSION_PORT: u16 = 21117;
/// UDP port for LAN discovery broadcasts.
pub const DISCOVERY_PORT: u16 = 21118;
/// Upper bound for one control message, to stop a peer making us allocate unbounded memory.
/// Room for [`MAX_CLIPBOARD_BYTES`] of text even after JSON escaping.
pub const MAX_CONTROL_LEN: usize = 4 * 1024 * 1024;
/// Upper bound for one encoded video frame.
pub const MAX_FRAME_LEN: usize = 16 * 1024 * 1024;

/// Which end of the session a peer is.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// Shares its screen and receives input.
    Host,
    /// Views and controls.
    Controller,
}

impl Role {
    pub fn tag(self) -> u8 {
        match self {
            Role::Host => b'H',
            Role::Controller => b'C',
        }
    }
}

/// What the controller is allowed to do. Decided by the host's user, changeable at any time.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Permissions {
    pub view: bool,
    pub mouse: bool,
    pub keyboard: bool,
    /// Copying text on either computer puts it on the other's clipboard. Off when absent.
    #[serde(default)]
    pub clipboard: bool,
    /// The host's sound (what its speakers play, never the microphone) is streamed to the
    /// controller. Off when absent.
    #[serde(default)]
    pub audio: bool,
    /// The controller may send files, saved on the host and never opened. Off when absent.
    #[serde(default)]
    pub files: bool,
}

impl Default for Permissions {
    fn default() -> Self {
        Permissions { view: true, mouse: true, keyboard: true, clipboard: true, audio: true, files: true }
    }
}

/// Picture quality the controller asked for.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Quality {
    /// Lower resolution and bitrate: for slow or busy connections.
    Speed,
    #[default]
    Balanced,
    /// Twice the bitrate: sharper text and detail on fast connections.
    Sharp,
}

impl Quality {
    /// Widest picture sent (wider screens are scaled down by a whole factor).
    pub fn max_width(self) -> u32 {
        match self {
            Quality::Speed => 1280,
            Quality::Balanced | Quality::Sharp => 1920,
        }
    }

    /// Multiplier on the encoder's default bitrate for the picture size, in percent.
    pub fn bitrate_percent(self) -> u32 {
        match self {
            Quality::Speed => 60,
            Quality::Balanced => 100,
            Quality::Sharp => 200,
        }
    }
}

/// Largest clipboard text synced (UTF-8 bytes). Larger copies are not sent.
pub const MAX_CLIPBOARD_BYTES: usize = 512 * 1024;

/// First byte of a QUIC datagram that carries one Opus audio packet (host to controller).
pub const AUDIO_DATAGRAM: u8 = 1;
/// Header size of an audio datagram: kind, seq (u32 LE), capture time in µs (u64 LE).
pub const AUDIO_HEADER_LEN: usize = 1 + 4 + 8;
/// Largest Opus payload accepted in one audio datagram (a 20 ms Opus packet is far smaller).
pub const MAX_AUDIO_PAYLOAD: usize = 1275;

/// One audio packet as carried in a QUIC datagram. Datagrams are unreliable and unordered,
/// which suits live sound: a late packet is useless, so nothing is retransmitted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioDatagram<'a> {
    pub seq: u32,
    pub timestamp_us: u64,
    pub data: &'a [u8],
}

impl<'a> AudioDatagram<'a> {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(AUDIO_HEADER_LEN + self.data.len());
        out.push(AUDIO_DATAGRAM);
        out.extend_from_slice(&self.seq.to_le_bytes());
        out.extend_from_slice(&self.timestamp_us.to_le_bytes());
        out.extend_from_slice(self.data);
        out
    }

    /// `None` for anything that is not a well-formed audio datagram.
    pub fn decode(buf: &'a [u8]) -> Option<Self> {
        let (header, data) = buf.split_at_checked(AUDIO_HEADER_LEN)?;
        if header[0] != AUDIO_DATAGRAM || data.is_empty() || data.len() > MAX_AUDIO_PAYLOAD {
            return None;
        }
        Some(AudioDatagram {
            seq: u32::from_le_bytes(header[1..5].try_into().ok()?),
            timestamp_us: u64::from_le_bytes(header[5..13].try_into().ok()?),
            data,
        })
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    Back,
    Forward,
}

/// Input from controller to host. Coordinates are normalized to the shared display (0.0–1.0),
/// so differing resolutions and DPI scaling need no negotiation.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum InputEvent {
    MouseMove { x: f32, y: f32 },
    MouseButton { button: MouseButton, down: bool, x: f32, y: f32 },
    /// Wheel deltas in Windows units (120 = one notch). Positive `dy` scrolls up.
    Wheel { dx: i32, dy: i32 },
    /// `code` is a W3C `KeyboardEvent.code` (physical key, layout independent), e.g. "KeyA".
    Key { code: String, down: bool },
    /// Release every key and button the controller may be holding (sent on focus loss).
    ReleaseAll,
}

/// Messages on the control stream.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum Control {
    /// First message from each side. `signature` (hex) is the peer's Ed25519 signature over
    /// [`hello_transcript`], binding its device key to this exact TLS session.
    #[serde(rename_all = "camelCase")]
    Hello {
        protocol: u32,
        device_id: String,
        device_name: String,
        public_key: String,
        signature: String,
        app_version: String,
        /// `windows`, `macos`, … (Rust's `std::env::consts::OS`). Empty from older versions,
        /// which only ran on Windows. Not covered by the signature: only used for key mapping.
        #[serde(default)]
        os: String,
    },
    /// Host → controller: the user approved. Video follows on a unidirectional stream.
    Accepted { permissions: Permissions },
    /// Host → controller: the user declined, or the request timed out.
    Rejected { reason: String },
    /// Host → controller: the host's user changed what is allowed.
    PermissionsChanged { permissions: Permissions },
    /// Controller → host: the decoder needs a fresh keyframe.
    RequestKeyframe,
    /// Controller → host: press Ctrl+Alt+Del on the host (the secure attention sequence,
    /// which no app can type). Only honoured in an unattended session that still has keyboard
    /// control, through the host's OpenDesk service.
    SendSas,
    /// Controller → host: every video frame up to this capture timestamp has fully arrived.
    /// Lets the host skip frames instead of queueing them on slow links. Sent at most once
    /// per frame; older hosts ignore it.
    #[serde(rename_all = "camelCase")]
    VideoAck { timestamp_us: u64 },
    Input { event: InputEvent },
    /// Host → controller: the host's monitors and which one is being shared. Sent after
    /// `Accepted` and again whenever the shared monitor changes.
    Monitors { monitors: Vec<MonitorDesc>, current: String },
    /// Controller → host: share the monitor with this [`MonitorDesc::id`] instead.
    SelectMonitor { id: String },
    /// Controller → host: trade picture quality for speed (or back).
    SetQuality { quality: Quality },
    /// Either side: text the user copied (LF line endings, at most [`MAX_CLIPBOARD_BYTES`]).
    /// Only sent, and only applied, while [`Permissions::clipboard`] is on.
    Clipboard { text: String },
    /// Either side, before closing.
    Bye { reason: String },
    /// Controller → host, first message after the handshake: asks for unattended access
    /// instead of a request someone has to accept.
    UnattendedHello,
    /// Host → controller: Argon2id salt (hex) and costs for the unattended password.
    #[serde(rename_all = "camelCase")]
    UnattendedChallenge { salt: String, m_kib: u32, t: u32, p: u32 },
    /// Controller → host: HMAC proof (hex) of the password, bound to this TLS session.
    UnattendedProof { proof: String },
    /// Host → controller: something the controller's user should know, as a fixed code (see
    /// [`NOTICE_ELEVATED_WINDOW`]). The controller shows its own text for codes it knows and
    /// ignores the rest; the host never sends free text to be displayed.
    HostNotice { notice: String },
    /// Any message type from a newer version. Never sent. The control-stream reader drops it,
    /// so session code never sees it (in particular never as `Bye` or a permission change).
    #[serde(other)]
    Unknown,
}

/// Most monitors a host lists; more are ignored.
pub const MAX_MONITORS: usize = 16;

/// One of the host's monitors, as offered to the controller.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct MonitorDesc {
    /// Stable identifier while the monitor stays connected (the Windows device name).
    pub id: String,
    /// Display name for the UI.
    pub name: String,
    /// Physical pixels.
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// Longest peer-supplied display name kept (device and monitor names).
pub const MAX_NAME_CHARS: usize = 64;

/// Cleans a name that came from another computer before it is shown anywhere: removes
/// control and invisible formatting characters (bidi overrides that reorder text, zero-width
/// characters that make look-alike names), collapses whitespace and limits the length.
pub fn sanitize_display_name(name: &str) -> String {
    fn invisible(c: char) -> bool {
        c.is_control()
            || matches!(c as u32,
                0x00AD | 0x0600..=0x0605 | 0x061C | 0x06DD | 0x070F | 0x180E
                | 0x200B..=0x200F | 0x202A..=0x202E | 0x2060..=0x2064 | 0x2066..=0x206F
                | 0xFEFF | 0xFFF9..=0xFFFB | 0xE0001 | 0xE0020..=0xE007F)
    }
    let cleaned: String = name.chars().filter(|c| !invisible(*c)).collect();
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(MAX_NAME_CHARS).collect()
}

/// Data each side signs in its Hello. `exporter` is TLS keying material unique to the
/// connection, so a signature cannot be replayed on another connection or by a relay.
pub fn hello_transcript(role: Role, exporter: &[u8; 32], public_key: &[u8; 32]) -> Vec<u8> {
    let mut t = Vec::with_capacity(64 + 18);
    t.extend_from_slice(b"opendesk-hello-v1");
    t.push(role.tag());
    t.extend_from_slice(exporter);
    t.extend_from_slice(public_key);
    t
}

/// Label for TLS keying-material export (RFC 5705 / 8446 §7.5).
pub const EXPORTER_LABEL: &[u8] = b"EXPORTER-opendesk-session-binding";

/// Fixed-size header before every video frame on the video stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoFrameHeader {
    pub len: u32,
    pub keyframe: bool,
    pub width: u16,
    pub height: u16,
    /// Capture time in microseconds since the session started.
    pub timestamp_us: u64,
}

impl VideoFrameHeader {
    pub const SIZE: usize = 4 + 1 + 2 + 2 + 8;

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut b = [0u8; Self::SIZE];
        b[0..4].copy_from_slice(&self.len.to_le_bytes());
        b[4] = self.keyframe as u8;
        b[5..7].copy_from_slice(&self.width.to_le_bytes());
        b[7..9].copy_from_slice(&self.height.to_le_bytes());
        b[9..17].copy_from_slice(&self.timestamp_us.to_le_bytes());
        b
    }

    pub fn decode(b: &[u8; Self::SIZE]) -> Result<Self, ProtoError> {
        let h = VideoFrameHeader {
            len: u32::from_le_bytes(b[0..4].try_into().unwrap()),
            keyframe: b[4] != 0,
            width: u16::from_le_bytes(b[5..7].try_into().unwrap()),
            height: u16::from_le_bytes(b[7..9].try_into().unwrap()),
            timestamp_us: u64::from_le_bytes(b[9..17].try_into().unwrap()),
        };
        if h.len as usize > MAX_FRAME_LEN || h.width == 0 || h.height == 0 {
            return Err(ProtoError::Invalid("bad video frame header"));
        }
        Ok(h)
    }
}

/// LAN discovery packets (UDP, JSON).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum Discovery {
    /// "Is device `target` on this network?"
    #[serde(rename_all = "camelCase")]
    Query { v: u32, target: String, nonce: u64 },
    /// Unicast reply from the device. The public key is checked again in the QUIC handshake.
    #[serde(rename_all = "camelCase")]
    Answer { v: u32, device_id: String, device_name: String, port: u16, public_key: String, nonce: u64 },
}

#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    #[error("malformed message: {0}")]
    Json(#[from] serde_json::Error),
    #[error("protocol violation: {0}")]
    Invalid(&'static str),
}

pub fn encode_control(msg: &Control) -> Result<Vec<u8>, ProtoError> {
    let body = serde_json::to_vec(msg)?;
    if body.len() > MAX_CONTROL_LEN {
        return Err(ProtoError::Invalid("control message too large"));
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

pub fn decode_control(body: &[u8]) -> Result<Control, ProtoError> {
    Ok(serde_json::from_slice(body)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_datagram_round_trip_and_rejects_garbage() {
        let d = AudioDatagram { seq: 7, timestamp_us: 123_456, data: &[1, 2, 3] };
        let bytes = d.encode();
        assert_eq!(bytes.len(), AUDIO_HEADER_LEN + 3);
        assert_eq!(AudioDatagram::decode(&bytes), Some(d));
        assert_eq!(AudioDatagram::decode(&bytes[..AUDIO_HEADER_LEN]), None, "empty payload");
        assert_eq!(AudioDatagram::decode(&bytes[..5]), None, "short header");
        let mut wrong = bytes.clone();
        wrong[0] = 9;
        assert_eq!(AudioDatagram::decode(&wrong), None, "unknown kind");
        let big = AudioDatagram { seq: 0, timestamp_us: 0, data: &[0; MAX_AUDIO_PAYLOAD + 1] }.encode();
        assert_eq!(AudioDatagram::decode(&big), None, "oversized");
    }

    #[test]
    fn permissions_from_older_peers_default_new_features_off() {
        let p: Permissions = serde_json::from_str(r#"{"view":true,"mouse":true,"keyboard":false}"#).unwrap();
        assert!(!p.clipboard && !p.audio && !p.files);
    }

    #[test]
    fn control_round_trip() {
        let msgs = vec![
            Control::Accepted { permissions: Permissions::default() },
            Control::Input { event: InputEvent::MouseButton { button: MouseButton::Left, down: true, x: 0.5, y: 0.25 } },
            Control::Input { event: InputEvent::Key { code: "KeyA".into(), down: false } },
            Control::Input { event: InputEvent::ReleaseAll },
            Control::RequestKeyframe,
            Control::SendSas,
            Control::HostNotice { notice: NOTICE_ELEVATED_WINDOW.into() },
            Control::Monitors {
                monitors: vec![MonitorDesc { id: r"\\.\DISPLAY1".into(), name: "G2755".into(), width: 1920, height: 1080, primary: true }],
                current: r"\\.\DISPLAY1".into(),
            },
            Control::SelectMonitor { id: r"\\.\DISPLAY2".into() },
            Control::SetQuality { quality: Quality::Sharp },
            Control::UnattendedHello,
            Control::UnattendedChallenge { salt: "00ff".into(), m_kib: 65536, t: 3, p: 1 },
            Control::UnattendedProof { proof: "ab".into() },
        ];
        for m in msgs {
            let framed = encode_control(&m).unwrap();
            let len = u32::from_le_bytes(framed[0..4].try_into().unwrap()) as usize;
            assert_eq!(len, framed.len() - 4);
            assert_eq!(decode_control(&framed[4..]).unwrap(), m);
        }
    }

    #[test]
    fn video_header_round_trip_and_validation() {
        let h = VideoFrameHeader { len: 1234, keyframe: true, width: 1920, height: 1080, timestamp_us: 99 };
        assert_eq!(VideoFrameHeader::decode(&h.encode()).unwrap(), h);
        let bad = VideoFrameHeader { len: u32::MAX, ..h };
        assert!(VideoFrameHeader::decode(&bad.encode()).is_err());
        let zero = VideoFrameHeader { width: 0, ..h };
        assert!(VideoFrameHeader::decode(&zero.encode()).is_err());
    }

    #[test]
    fn display_names_are_cleaned() {
        // Right-to-left override would show "exe.txt" as "txt.exe"-style tricks.
        assert_eq!(sanitize_display_name("Dad\u{202E}s PC"), "Dads PC");
        assert_eq!(sanitize_display_name("Off\u{200B}ice\u{FEFF}  PC\n\t"), "Office PC");
        assert_eq!(sanitize_display_name("  spaced   out  "), "spaced out");
        assert_eq!(sanitize_display_name(&"x".repeat(500)).len(), MAX_NAME_CHARS);
        assert_eq!(sanitize_display_name("Ünïcödé 名前"), "Ünïcödé 名前");
    }

    #[test]
    fn transcript_differs_by_role() {
        let e = [7u8; 32];
        let k = [9u8; 32];
        assert_ne!(hello_transcript(Role::Host, &e, &k), hello_transcript(Role::Controller, &e, &k));
    }

    #[test]
    fn unknown_message_type_decodes_as_unknown() {
        // A newer peer's message type: tolerated, not an error.
        assert_eq!(decode_control(br#"{"type":"formatDisk"}"#).unwrap(), Control::Unknown);
        assert_eq!(decode_control(br#"{"type":"somethingNew","a":1,"b":[2]}"#).unwrap(), Control::Unknown);
        // A newer peer's extra field on a known message: ignored.
        assert_eq!(
            decode_control(br#"{"type":"bye","reason":"x","later":true}"#).unwrap(),
            Control::Bye { reason: "x".into() }
        );
        // Still errors: garbage, no type, a known type with missing or wrong fields.
        assert!(decode_control(b"\xff\x00").is_err());
        assert!(decode_control(br#"{"reason":"x"}"#).is_err());
        assert!(decode_control(br#"{"type":"bye"}"#).is_err());
        assert!(decode_control(br#"{"type":"permissionsChanged","permissions":7}"#).is_err());
    }
}
