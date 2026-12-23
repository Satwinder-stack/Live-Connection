//! Errors of the service crate. Messages never contain secrets.

use crate::protocol::ProtocolError;

/// Everything that can go wrong in the service, its CLI or its client.
#[derive(Debug, thiserror::Error)]
pub enum ServiceError {
    /// The command needs an elevated (administrator) prompt.
    #[error("this needs an administrator: run it from an elevated command prompt")]
    NotElevated,
    /// The service is not installed.
    #[error("the Connected service is not installed")]
    NotInstalled,
    /// The service is already installed.
    #[error("the Connected service is already installed (run `connected-service uninstall` first)")]
    AlreadyInstalled,
    /// The app path given to install is unusable.
    #[error("invalid app path: {0}")]
    InvalidApp(String),
    /// No session is attached to the physical console.
    #[error("no session is attached to the console")]
    NoConsoleSession,
    /// Nobody is signed in to the console session.
    #[error("no user is signed in to the console session")]
    NoUserSignedIn,
    /// The request was refused (policy, state or permissions).
    #[error("{0}")]
    Refused(String),
    /// A Windows API failed.
    #[error("could not {context}: {message} (0x{code:08X})")]
    Windows {
        /// What we were doing.
        context: String,
        /// Windows' message.
        message: String,
        /// HRESULT.
        code: i32,
    },
    /// File I/O failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The pipe protocol failed.
    #[error(transparent)]
    Protocol(#[from] ProtocolError),
    /// The machine secret store failed.
    #[error("secret store: {0}")]
    Secret(String),
    /// Designed but not built yet.
    #[error("not implemented: {0}")]
    NotImplemented(&'static str),
    /// Not available on this platform.
    #[error("the Connected service is only available on Windows")]
    Unsupported,
}
