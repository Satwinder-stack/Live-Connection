//! OpenDesk core library.
//!
//! Everything here is UI-agnostic and network-agnostic so it can be shared by
//! the desktop app now and by a background Windows service later.
//!
//! * [`identity`] – the persistent device ID and Ed25519 device key pair.
//! * [`secrets`]  – OS-backed secret storage (Windows Credential Manager).
//! * [`db`]       – the local SQLite database and its migrations.
//! * [`settings`] – user preferences.
//! * [`devices`]  – saved devices and favorites.
//! * [`history`]  – connection history.

pub mod db;
pub mod devices;
pub mod error;
pub mod history;
pub mod identity;
pub mod known_keys;
pub mod secrets;
pub mod settings;
pub mod trusted;

mod time;

pub use db::Database;
pub use error::{Error, Result};
pub use identity::{DeviceId, DeviceIdentity, IdentityInfo};
pub use settings::{Settings, Theme, UnattendedPermissions};
