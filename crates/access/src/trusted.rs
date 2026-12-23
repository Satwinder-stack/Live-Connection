//! Devices the owner trusts for unattended access.

use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use crate::AccessError;

/// One trusted device. Trust is for the device ID *and* the key it had when trusted: a
/// reinstalled device (new key) must be trusted again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrustedDevice {
    /// 9-digit device ID.
    pub device_id: String,
    /// Its Ed25519 public key at the time it was trusted.
    pub public_key: [u8; 32],
    /// The owner's name for it.
    pub label: String,
    /// When it was trusted (ms since the Unix epoch).
    pub added_at_ms: i64,
}

impl TrustedDevice {
    /// A new entry.
    pub fn new(
        device_id: impl Into<String>,
        public_key: [u8; 32],
        label: impl Into<String>,
        added_at_ms: i64,
    ) -> Self {
        Self {
            device_id: device_id.into(),
            public_key,
            label: label.into(),
            added_at_ms,
        }
    }
}

/// Storage for trusted devices (SQLite in the app, memory in tests).
pub trait TrustedDevices: Send + Sync {
    /// All entries, in any order.
    fn list(&self) -> Result<Vec<TrustedDevice>, AccessError>;
    /// The entry for `device_id`, if trusted.
    fn get(&self, device_id: &str) -> Result<Option<TrustedDevice>, AccessError>;
    /// Adds or replaces the entry for `device.device_id`.
    fn add(&self, device: TrustedDevice) -> Result<(), AccessError>;
    /// Removes trust; `true` if it was trusted.
    fn revoke(&self, device_id: &str) -> Result<bool, AccessError>;
}

/// Result of [`trust_status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustStatus {
    /// Trusted, and the key matches.
    Trusted,
    /// Not on the list.
    NotTrusted,
    /// On the list, but with a different key: refuse, and tell the owner.
    KeyMismatch,
}

/// Whether `device_id` presenting `public_key` is trusted.
pub fn trust_status(
    store: &(impl TrustedDevices + ?Sized),
    device_id: &str,
    public_key: &[u8; 32],
) -> Result<TrustStatus, AccessError> {
    Ok(match store.get(device_id)? {
        None => TrustStatus::NotTrusted,
        Some(d) if d.public_key == *public_key => TrustStatus::Trusted,
        Some(_) => TrustStatus::KeyMismatch,
    })
}

/// In-memory [`TrustedDevices`].
#[derive(Default)]
pub struct MemoryTrustedDevices(Mutex<Vec<TrustedDevice>>);

impl TrustedDevices for MemoryTrustedDevices {
    fn list(&self) -> Result<Vec<TrustedDevice>, AccessError> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn get(&self, device_id: &str) -> Result<Option<TrustedDevice>, AccessError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|d| d.device_id == device_id)
            .cloned())
    }
    fn add(&self, device: TrustedDevice) -> Result<(), AccessError> {
        let mut v = self.0.lock().unwrap();
        v.retain(|d| d.device_id != device.device_id);
        v.push(device);
        Ok(())
    }
    fn revoke(&self, device_id: &str) -> Result<bool, AccessError> {
        let mut v = self.0.lock().unwrap();
        let before = v.len();
        v.retain(|d| d.device_id != device_id);
        Ok(v.len() != before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_replace_list_revoke() {
        let s = MemoryTrustedDevices::default();
        s.add(TrustedDevice::new("111222333", [1; 32], "Laptop", 5))
            .unwrap();
        s.add(TrustedDevice::new("444555666", [2; 32], "Desktop", 6))
            .unwrap();
        s.add(TrustedDevice::new(
            "111222333",
            [3; 32],
            "Laptop (reinstalled)",
            7,
        ))
        .unwrap();
        assert_eq!(s.list().unwrap().len(), 2);
        assert_eq!(
            trust_status(&s, "111222333", &[3; 32]).unwrap(),
            TrustStatus::Trusted
        );
        assert_eq!(
            trust_status(&s, "111222333", &[1; 32]).unwrap(),
            TrustStatus::KeyMismatch
        );
        assert_eq!(
            trust_status(&s, "999", &[1; 32]).unwrap(),
            TrustStatus::NotTrusted
        );
        assert!(s.revoke("111222333").unwrap());
        assert!(!s.revoke("111222333").unwrap());
        assert_eq!(
            trust_status(&s, "111222333", &[3; 32]).unwrap(),
            TrustStatus::NotTrusted
        );
    }
}
