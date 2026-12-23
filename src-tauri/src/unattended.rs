//! Unattended access (Phase 5): a trusted device that knows the owner's password may connect
//! without someone pressing Accept.
//!
//! Rules (from the spec), enforced here and in `opendesk_access`:
//! - Off until the owner turns it on in Settings → Security, after setting a password. Nothing
//!   turns it on automatically; the general settings update cannot change it.
//! - Only devices the owner trusted (ID and key), and only after their key is pinned.
//! - The password is never stored: Credential Manager holds an Argon2id verifier.
//! - Repeated failures lock out the device and the address.
//! - Every unattended session shows the red bar, and a Windows notification.

use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Instant;

use opendesk_access::{
    AccessError, Challenge, KdfParams, Limiter, LimiterConfig, PasswordManager, SecretBytes, TrustedDevice, TrustedDevices,
    UnattendedHost,
};
use opendesk_core::Database;
use opendesk_core::secrets::SecretStore;
use opendesk_proto::Permissions;
use serde::Serialize;
use zeroize::Zeroizing;

use crate::state::AppState;

const VERIFIER_NAME: &str = "Connected/unattended-verifier";

/// [`SecretBytes`] over the OS credential store (Credential Manager / Keychain).
pub struct CredentialStore;

impl SecretBytes for CredentialStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, AccessError> {
        SecretStore::get(&crate::secrets::store(), name).map_err(|e| AccessError::Store(e.to_string()))
    }
    fn set(&self, name: &str, secret: &[u8]) -> Result<(), AccessError> {
        SecretStore::set(&crate::secrets::store(), name, secret).map_err(|e| AccessError::Store(e.to_string()))
    }
    fn delete(&self, name: &str) -> Result<(), AccessError> {
        SecretStore::delete(&crate::secrets::store(), name).map_err(|e| AccessError::Store(e.to_string()))
    }
}

/// [`TrustedDevices`] over the app database.
struct DbTrusted<'a>(&'a Mutex<Database>);

impl DbTrusted<'_> {
    fn db(&self) -> std::sync::MutexGuard<'_, Database> {
        self.0.lock().unwrap_or_else(|p| p.into_inner())
    }
}

fn store_err(e: opendesk_core::Error) -> AccessError {
    AccessError::Store(e.to_string())
}

impl TrustedDevices for DbTrusted<'_> {
    fn list(&self) -> Result<Vec<TrustedDevice>, AccessError> {
        Ok(opendesk_core::trusted::list(&self.db())
            .map_err(store_err)?
            .into_iter()
            .map(|d| TrustedDevice::new(d.device_id, d.public_key, d.label, d.added_at))
            .collect())
    }
    fn get(&self, device_id: &str) -> Result<Option<TrustedDevice>, AccessError> {
        Ok(opendesk_core::trusted::get(&self.db(), device_id)
            .map_err(store_err)?
            .map(|d| TrustedDevice::new(d.device_id, d.public_key, d.label, d.added_at)))
    }
    fn add(&self, d: TrustedDevice) -> Result<(), AccessError> {
        let d = opendesk_core::trusted::TrustedDevice {
            device_id: d.device_id,
            public_key: d.public_key,
            label: d.label,
            added_at: d.added_at_ms,
        };
        opendesk_core::trusted::add(&self.db(), &d).map_err(store_err)
    }
    fn revoke(&self, device_id: &str) -> Result<bool, AccessError> {
        opendesk_core::trusted::revoke(&self.db(), device_id).map_err(store_err)
    }
}

/// App-wide unattended state: the password verifier and the failure counters.
pub struct Unattended {
    passwords: PasswordManager<CredentialStore>,
    limiter: Mutex<Limiter>,
}

impl Default for Unattended {
    fn default() -> Self {
        Unattended {
            passwords: PasswordManager::new(CredentialStore, VERIFIER_NAME),
            limiter: Mutex::new(Limiter::new(LimiterConfig::default())),
        }
    }
}

/// What Settings → Security shows.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UnattendedStatus {
    pub enabled: bool,
    pub password_set: bool,
    pub permissions: opendesk_core::UnattendedPermissions,
    pub trusted: Vec<TrustedView>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TrustedView {
    pub device_id: String,
    pub device_id_formatted: String,
    pub label: String,
    pub fingerprint: String,
    pub added_at: i64,
}

fn formatted(id: &str) -> String {
    opendesk_core::DeviceId::parse(id).map(|d| d.formatted()).unwrap_or_else(|_| id.to_string())
}

pub fn status(st: &AppState) -> Result<UnattendedStatus, String> {
    let settings = st.settings();
    let trusted = opendesk_core::trusted::list(&st.db())
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|d| TrustedView {
            device_id_formatted: formatted(&d.device_id),
            fingerprint: opendesk_transport::session::fingerprint(&d.public_key),
            device_id: d.device_id,
            label: d.label,
            added_at: d.added_at,
        })
        .collect();
    Ok(UnattendedStatus {
        enabled: settings.unattended_enabled,
        password_set: st.unattended.passwords.is_set().map_err(|e| e.to_string())?,
        permissions: settings.unattended_permissions,
        trusted,
    })
}

/// Sets (or replaces) the password. Argon2id with 64 MiB takes a moment: call off the UI thread.
/// Unattended sessions that logged in with the old password end.
pub fn set_password(st: &AppState, password: Zeroizing<String>) -> Result<(), String> {
    st.unattended.passwords.set_password(&password).map_err(|e| e.to_string())?;
    tracing::info!("unattended access password changed");
    end_unattended(st, None, "The unattended access password was changed");
    Ok(())
}

/// Withdrawing access takes effect at once, not at the next connection: ends the running
/// unattended sessions (of one device, or all) and voids every unattended resume grant.
fn end_unattended(st: &AppState, device_id: Option<&str>, reason: &str) {
    crate::session::host::forget_unattended_resumes();
    for s in st.sessions.list() {
        if s.role == opendesk_proto::Role::Host && s.unattended && device_id.is_none_or(|d| s.peer_device_id == d) {
            tracing::info!(session = s.id, "ending unattended session: {reason}");
            st.sessions.end(s.id, reason);
        }
    }
}

/// Whether a dropped unattended session may resume: only if it could start afresh now.
pub fn may_resume(st: &AppState, device_id: &str, public_key: &[u8; 32]) -> bool {
    st.settings().unattended_enabled
        && st.unattended.passwords.is_set().unwrap_or(false)
        && is_trusted(st, device_id, public_key)
}

/// Removes the password, which also turns unattended access off.
pub fn clear_password(st: &AppState) -> Result<(), String> {
    set_enabled(st, false)?;
    st.unattended.passwords.clear().map_err(|e| e.to_string())?;
    tracing::info!("unattended access password removed");
    Ok(())
}

pub fn set_enabled(st: &AppState, on: bool) -> Result<(), String> {
    if on && !cfg!(windows) {
        return Err("Unattended access is only available on Windows so far.".into());
    }
    if on && !st.unattended.passwords.is_set().map_err(|e| e.to_string())? {
        return Err("Set an unattended access password first.".into());
    }
    let mut s = st.settings();
    s.unattended_enabled = on;
    st.save_settings(s).map_err(|e| e.to_string())?;
    tracing::info!(enabled = on, "unattended access setting changed by the owner");
    if !on {
        end_unattended(st, None, "Unattended access was turned off");
    }
    Ok(())
}

pub fn set_permissions(st: &AppState, p: opendesk_core::UnattendedPermissions) -> Result<(), String> {
    let mut s = st.settings();
    s.unattended_permissions = p;
    st.save_settings(s).map(|_| ()).map_err(|e| e.to_string())
}

pub fn trust(st: &AppState, device_id: &str, public_key: [u8; 32], label: &str) -> Result<(), String> {
    let d = opendesk_core::trusted::TrustedDevice {
        device_id: device_id.to_string(),
        public_key,
        label: opendesk_proto::sanitize_display_name(label),
        added_at: crate::session::now_ms(),
    };
    opendesk_core::trusted::add(&st.db(), &d).map_err(|e| e.to_string())?;
    tracing::info!(device = device_id, "device trusted for unattended access");
    Ok(())
}

pub fn revoke(st: &AppState, device_id: &str) -> Result<(), String> {
    opendesk_core::trusted::revoke(&st.db(), device_id).map_err(|e| e.to_string())?;
    tracing::info!(device = device_id, "unattended trust revoked");
    end_unattended(st, Some(device_id), "This device is no longer trusted for unattended access");
    Ok(())
}

pub fn is_trusted(st: &AppState, device_id: &str, public_key: &[u8; 32]) -> bool {
    matches!(opendesk_core::trusted::get(&st.db(), device_id), Ok(Some(d)) if d.public_key == *public_key)
}

/// Host step 1: a challenge (with the back-off delay to wait first), or why not.
pub fn challenge(
    st: &AppState,
    device_id: &str,
    public_key: &[u8; 32],
    ip: IpAddr,
) -> Result<(Challenge, std::time::Duration), AccessError> {
    let trusted = DbTrusted(st.db_mutex());
    let host = UnattendedHost {
        enabled: st.settings().unattended_enabled,
        passwords: &st.unattended.passwords,
        trusted: &trusted,
        limiter: &st.unattended.limiter,
    };
    host.challenge(device_id, public_key, ip, Instant::now())
}

/// Host step 3: checks the proof. Records the outcome for lockout.
pub fn verify(
    st: &AppState,
    device_id: &str,
    public_key: &[u8; 32],
    ip: IpAddr,
    exporter: &[u8; 32],
    proof: &[u8],
) -> Result<(), AccessError> {
    let trusted = DbTrusted(st.db_mutex());
    let host = UnattendedHost {
        enabled: st.settings().unattended_enabled,
        passwords: &st.unattended.passwords,
        trusted: &trusted,
        limiter: &st.unattended.limiter,
    };
    host.verify(device_id, public_key, ip, exporter, proof, Instant::now())
}

/// The permissions an unattended session starts with.
pub fn session_permissions(st: &AppState) -> Permissions {
    let p = st.settings().unattended_permissions;
    Permissions { view: true, mouse: p.mouse, keyboard: p.keyboard, clipboard: p.clipboard, audio: p.audio, files: p.files }
}

/// Controller: answers a challenge (Argon2id; run off the async workers).
pub fn respond(password: &str, c: &Challenge, exporter: &[u8; 32], own_key: &[u8; 32]) -> Result<[u8; 32], String> {
    opendesk_access::respond(password, c, exporter, own_key, KdfParams::MIN).map_err(|e| e.to_string())
}
