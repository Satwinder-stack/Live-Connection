//! The app ↔ service protocol on `\\.\pipe\opendesk-service` (pure).
//!
//! One request and one response per connection. Each message is a `u32` little-endian length
//! followed by that many bytes of JSON. Messages are at most [`MAX_MESSAGE`] bytes.

use std::io::{self, Read, Write};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Largest message accepted, in bytes.
pub const MAX_MESSAGE: usize = 64 * 1024;

/// App → service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    /// What the service is doing.
    Status,
    /// Send Ctrl+Alt+Del (the secure attention sequence) to this PC.
    SendSas,
    /// Turn unattended access on or off for now. Turning it *on* only works if an
    /// administrator allowed it (`connected-service unattended on`); anyone in the console
    /// session can turn it off.
    EnableUnattended {
        /// The new state.
        enabled: bool,
    },
    /// The app has (`true`) or no longer has (`false`) a remote session in progress. `true` is
    /// a lease of [`crate::secure_desktop::REMOTE_SESSION_LEASE`]: send it again while the
    /// session lasts. The secure-desktop helper runs only under this lease.
    RemoteSession {
        /// A session is in progress.
        active: bool,
    },
    /// Start the elevated-input helper for the calling process
    /// ([`crate::input_helper::Client::connect`] sends it). Allowed only if an administrator
    /// turned elevated input on, and only for the installed app in the console session.
    StartInputHelper,
}

/// Service → app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    /// Answer to [`Request::Status`].
    Status(ServiceStatus),
    /// The request was carried out.
    Ok,
    /// The request was refused or failed.
    Error {
        /// Human-readable reason.
        message: String,
    },
}

/// The service's state, as reported to the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceStatus {
    /// Service version.
    pub version: String,
    /// An administrator allowed unattended access.
    pub unattended_allowed: bool,
    /// Unattended access is on right now (the agent is kept running).
    pub unattended_active: bool,
    /// The service's agent (the Connected app it launched) is running.
    pub agent_running: bool,
    /// The active console session, if any.
    pub console_session: Option<u32>,
    /// The `SoftwareSASGeneration` policy lets the service send Ctrl+Alt+Del.
    pub software_sas_allowed: bool,
    /// The secure-desktop helper is running (its pipe is
    /// [`crate::secure_desktop::pipe_path`]`(console_session)`).
    #[serde(default)]
    pub secure_desktop_helper_running: bool,
    /// An administrator allowed the elevated-input helper.
    #[serde(default)]
    pub elevated_input_allowed: bool,
    /// The elevated-input helper is running.
    #[serde(default)]
    pub input_helper_running: bool,
}

/// Errors reading or writing protocol messages.
#[derive(Debug, thiserror::Error)]
pub enum ProtocolError {
    /// The pipe failed.
    #[error("pipe error: {0}")]
    Io(#[from] io::Error),
    /// A message was larger than [`MAX_MESSAGE`].
    #[error("message of {0} bytes is too large")]
    TooLarge(usize),
    /// The JSON did not match the protocol.
    #[error("invalid message: {0}")]
    Json(#[from] serde_json::Error),
}

/// Encodes a message with its length prefix.
///
/// # Errors
///
/// [`ProtocolError::TooLarge`] or a JSON error.
pub fn encode<T: Serialize>(message: &T) -> Result<Vec<u8>, ProtocolError> {
    let json = serde_json::to_vec(message)?;
    if json.len() > MAX_MESSAGE {
        return Err(ProtocolError::TooLarge(json.len()));
    }
    let mut out = Vec::with_capacity(4 + json.len());
    out.extend_from_slice(&(json.len() as u32).to_le_bytes());
    out.extend_from_slice(&json);
    Ok(out)
}

/// Decodes a message body (without the length prefix).
///
/// # Errors
///
/// A JSON error if the body is not a valid message.
pub fn decode<T: DeserializeOwned>(body: &[u8]) -> Result<T, ProtocolError> {
    Ok(serde_json::from_slice(body)?)
}

/// Writes one message and flushes.
///
/// # Errors
///
/// See [`encode`]; I/O errors.
pub fn write_message<W: Write, T: Serialize>(
    writer: &mut W,
    message: &T,
) -> Result<(), ProtocolError> {
    writer.write_all(&encode(message)?)?;
    writer.flush()?;
    Ok(())
}

/// Reads one message.
///
/// # Errors
///
/// [`ProtocolError::TooLarge`] (checked before allocating), JSON or I/O errors.
pub fn read_message<R: Read, T: DeserializeOwned>(reader: &mut R) -> Result<T, ProtocolError> {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len)?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return Err(ProtocolError::TooLarge(len));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body)?;
    decode(&body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(m: T) {
        let bytes = encode(&m).unwrap();
        assert_eq!(
            u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize,
            bytes.len() - 4
        );
        let mut r: &[u8] = &bytes;
        assert_eq!(read_message::<_, T>(&mut r).unwrap(), m);
    }

    #[test]
    fn requests_and_responses_round_trip() {
        round_trip(Request::Status);
        round_trip(Request::SendSas);
        round_trip(Request::EnableUnattended { enabled: true });
        round_trip(Response::Ok);
        round_trip(Response::Error {
            message: "no".into(),
        });
        round_trip(Response::Status(ServiceStatus {
            version: "0.1.0".into(),
            unattended_allowed: true,
            unattended_active: false,
            agent_running: false,
            console_session: Some(1),
            software_sas_allowed: true,
            secure_desktop_helper_running: false,
            elevated_input_allowed: true,
            input_helper_running: false,
        }));
        round_trip(Request::StartInputHelper);
    }

    #[test]
    fn older_status_without_the_new_fields_still_parses() {
        let old = br#"{"type":"status","version":"0.1.0","unattended_allowed":false,"unattended_active":false,"agent_running":false,"console_session":1,"software_sas_allowed":false}"#;
        let Response::Status(s) = decode::<Response>(old).unwrap() else {
            panic!("not a status")
        };
        assert!(!s.elevated_input_allowed && !s.input_helper_running);
        assert_eq!(
            &encode(&Request::StartInputHelper).unwrap()[4..],
            br#"{"type":"start_input_helper"}"#
        );
    }

    #[test]
    fn wire_format_is_stable_json() {
        assert_eq!(
            &encode(&Request::SendSas).unwrap()[4..],
            br#"{"type":"send_sas"}"#
        );
        assert_eq!(
            &encode(&Request::EnableUnattended { enabled: false }).unwrap()[4..],
            br#"{"type":"enable_unattended","enabled":false}"#
        );
        assert_eq!(
            decode::<Request>(br#"{"type":"status"}"#).unwrap(),
            Request::Status
        );
    }

    #[test]
    fn rejects_bad_messages() {
        assert!(decode::<Request>(br#"{"type":"format_disk"}"#).is_err());
        assert!(decode::<Request>(b"not json").is_err());
        let huge = ((MAX_MESSAGE + 1) as u32).to_le_bytes();
        let mut r: &[u8] = &huge;
        assert!(matches!(
            read_message::<_, Request>(&mut r),
            Err(ProtocolError::TooLarge(_))
        ));
        let mut truncated: &[u8] = &[10, 0, 0, 0, b'{'];
        assert!(matches!(
            read_message::<_, Request>(&mut truncated),
            Err(ProtocolError::Io(_))
        ));
    }
}
