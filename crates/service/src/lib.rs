//! Connected Unattended Access: an opt-in Windows service.
//!
//! An administrator installs it explicitly (`connected-service install`); it is never installed,
//! enabled or elevated automatically. It runs as LocalSystem, is visible in services.msc as
//! "Connected Unattended Access", and while unattended access is on it keeps the normal Connected
//! app (with its tray icon and on-screen indicator) running in the console user's session. It
//! also serves `\\.\pipe\opendesk-service` for the app: status, Ctrl+Alt+Del, and turning
//! unattended access on (if an administrator allowed it) or off.
//!
//! With `--allow-elevated-input` it can also inject the remote input into administrator windows
//! ([`input_helper`]).
//!
//! Pure, portable parts: [`cli`], [`config`], [`protocol`], [`quote`], [`sddl`],
//! [`secure_desktop`], [`input_helper`]. Windows parts: [`win`].

pub mod auth;
pub mod cli;
pub mod config;
mod error;
pub mod input_helper;
pub mod protocol;
pub mod quote;
pub mod sddl;
pub mod secure_desktop;
#[cfg(windows)]
pub mod win;

pub use error::ServiceError;
pub use protocol::{Request, Response, ServiceStatus};

/// The pipe the service listens on.
pub const PIPE_PATH: &str = r"\\.\pipe\opendesk-service";

/// Sends one request to the running service (for the Connected app).
///
/// # Errors
///
/// [`ServiceError::Refused`] if the service is not running, protocol errors, or
/// [`ServiceError::Unsupported`] off Windows.
pub fn request(req: &Request) -> Result<Response, ServiceError> {
    #[cfg(windows)]
    {
        win::pipe::request(req)
    }
    #[cfg(not(windows))]
    {
        let _ = req;
        Err(ServiceError::Unsupported)
    }
}
