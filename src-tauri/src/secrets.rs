//! The operating system's credential store: Windows Credential Manager, or the macOS Keychain.
//! Device keys and the unattended-access verifier live here, never in the database or logs.

#[cfg(windows)]
pub fn store() -> opendesk_core::secrets::WindowsCredentialStore {
    opendesk_core::secrets::WindowsCredentialStore
}

#[cfg(target_os = "macos")]
pub fn store() -> opendesk_keychain::Keychain {
    opendesk_keychain::Keychain::new()
}

#[cfg(not(any(windows, target_os = "macos")))]
compile_error!("Connected supports Windows and macOS: add a SecretStore for this OS.");
