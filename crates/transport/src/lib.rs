//! Networking for OpenDesk sessions.
//!
//! * [`endpoint`]  – one QUIC endpoint per app that both accepts and makes connections.
//! * [`session`]   – the control stream, the mutual-authentication handshake and video framing.
//! * [`pacing`]    – keeps video live on slow links (skip frames instead of queueing them).
//! * [`discovery`] – find a device ID on the local network by UDP broadcast.
//!
//! Security model: QUIC gives TLS 1.3 encryption, but certificates are throwaway
//! (self-signed per launch). Peers authenticate each other by signing TLS-exported keying
//! material with their Ed25519 device keys (see [`session::handshake`]), which binds the
//! device identity to this exact encrypted connection. Whether a key belongs to the device
//! the user meant is decided by the caller (pinned keys now, the signaling server in Phase 3).

pub mod discovery;
pub mod endpoint;
pub mod pacing;
pub mod session;

#[derive(Debug, thiserror::Error)]
pub enum TransportError {
    #[error("could not connect: {0}")]
    Connect(String),
    #[error("connection lost: {0}")]
    Connection(#[from] quinn::ConnectionError),
    #[error("network error: {0}")]
    Io(#[from] std::io::Error),
    #[error("stream error: {0}")]
    Write(#[from] quinn::WriteError),
    #[error("stream error: {0}")]
    Read(#[from] quinn::ReadExactError),
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("authentication failed: {0}")]
    Auth(String),
    #[error("timed out")]
    Timeout,
    #[error("TLS setup failed: {0}")]
    Tls(String),
}

impl From<opendesk_proto::ProtoError> for TransportError {
    fn from(e: opendesk_proto::ProtoError) -> Self {
        TransportError::Protocol(e.to_string())
    }
}

pub type Result<T> = std::result::Result<T, TransportError>;
