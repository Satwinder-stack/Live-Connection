//! Connected secrets in the macOS Keychain.
//!
//! Each secret is a *generic password* item:
//! - service [`SERVICE`] (`app.connected.desktop`), account = the secret's name;
//! - `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly`: readable after the first unlock since
//!   boot (so a background agent works while the screen is locked), and never migrated to
//!   another device through a backup;
//! - `kSecAttrSynchronizable = false`: never synced through iCloud Keychain.
//!
//! The items go to the user's login keychain, the file-based keychain an unsigned or
//! ad-hoc-signed build can use. Its access list trusts the app binary that created the item, so
//! after an update with a different code signature macOS asks once whether the new version may
//! read it. The data-protection keychain (`kSecUseDataProtectionKeychain`) would avoid that, but
//! it needs a signed app with a keychain-access-groups entitlement. Revisit when releases are
//! signed.
//!
//! Secrets never appear in errors or logs. On other platforms [`Keychain`] exists but every
//! call returns [`KeychainError::Unsupported`].
//!
//! Thread safety: SecItem* functions are thread-safe; [`Keychain`] is `Send + Sync`.

/// Keychain service of every Connected item.
pub const SERVICE: &str = "app.connected.desktop";

/// Longest accepted secret name, in bytes.
pub const MAX_NAME_LEN: usize = 200;

/// Errors from the Keychain. Never contain secret material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeychainError {
    /// The name is empty, too long, or has characters outside the allowed set.
    #[error("invalid secret name: {0}")]
    InvalidName(&'static str),
    /// Not macOS.
    #[error("the macOS Keychain is only available on macOS")]
    Unsupported,
    /// The Keychain refused (`OSStatus` and the system's message).
    #[error("Keychain error {status}: {message}")]
    Keychain {
        /// `OSStatus`.
        status: i32,
        /// `SecCopyErrorMessageString`.
        message: String,
    },
}

/// Checks a secret name (the item's account). Allowed: 1..=[`MAX_NAME_LEN`] bytes of ASCII
/// letters, digits and `/ - _ . :`, not starting or ending with `/`, and no empty path segments.
/// Matches names such as `OpenDesk/device-key/<uuid>`.
pub fn validate_name(name: &str) -> Result<(), KeychainError> {
    if name.is_empty() {
        return Err(KeychainError::InvalidName("empty"));
    }
    if name.len() > MAX_NAME_LEN {
        return Err(KeychainError::InvalidName("too long"));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"/-_.:".contains(&b))
    {
        return Err(KeychainError::InvalidName(
            "only letters, digits and / - _ . : are allowed",
        ));
    }
    if name.starts_with('/') || name.ends_with('/') || name.contains("//") {
        return Err(KeychainError::InvalidName("empty path segment"));
    }
    Ok(())
}

/// The Keychain, for one service.
#[derive(Debug, Clone)]
pub struct Keychain {
    service: String,
}

impl Default for Keychain {
    fn default() -> Self {
        Self::new()
    }
}

impl Keychain {
    /// Connected's items ([`SERVICE`]).
    pub fn new() -> Self {
        Keychain {
            service: SERVICE.to_owned(),
        }
    }

    /// Items under another service (tests use their own so they never touch real secrets).
    pub fn with_service(service: impl Into<String>) -> Self {
        Keychain {
            service: service.into(),
        }
    }

    /// The service name.
    pub fn service(&self) -> &str {
        &self.service
    }

    /// Reads a secret; `None` if there is no such item.
    ///
    /// # Errors
    ///
    /// [`KeychainError`].
    pub fn get(&self, name: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        validate_name(name)?;
        imp::get(&self.service, name)
    }

    /// Creates or replaces a secret.
    ///
    /// # Errors
    ///
    /// [`KeychainError`].
    pub fn set(&self, name: &str, secret: &[u8]) -> Result<(), KeychainError> {
        validate_name(name)?;
        imp::set(&self.service, name, secret)
    }

    /// Deletes a secret. Deleting one that does not exist is not an error.
    ///
    /// # Errors
    ///
    /// [`KeychainError`].
    pub fn delete(&self, name: &str) -> Result<(), KeychainError> {
        validate_name(name)?;
        imp::delete(&self.service, name)
    }
}

#[cfg(feature = "core")]
impl opendesk_core::secrets::SecretStore for Keychain {
    fn get(&self, name: &str) -> opendesk_core::Result<Option<Vec<u8>>> {
        Keychain::get(self, name).map_err(to_core)
    }

    fn set(&self, name: &str, secret: &[u8]) -> opendesk_core::Result<()> {
        Keychain::set(self, name, secret).map_err(to_core)
    }

    fn delete(&self, name: &str) -> opendesk_core::Result<()> {
        Keychain::delete(self, name).map_err(to_core)
    }
}

#[cfg(feature = "core")]
fn to_core(e: KeychainError) -> opendesk_core::Error {
    match e {
        KeychainError::InvalidName(why) => {
            opendesk_core::Error::Invalid(format!("invalid secret name: {why}"))
        }
        other => opendesk_core::Error::Secret(other.to_string()),
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::KeychainError;

    pub fn get(_service: &str, _name: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        Err(KeychainError::Unsupported)
    }

    pub fn set(_service: &str, _name: &str, _secret: &[u8]) -> Result<(), KeychainError> {
        Err(KeychainError::Unsupported)
    }

    pub fn delete(_service: &str, _name: &str) -> Result<(), KeychainError> {
        Err(KeychainError::Unsupported)
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use core_foundation::base::{CFGetTypeID, CFRelease, CFType, CFTypeRef, TCFType};
    use core_foundation::boolean::CFBoolean;
    use core_foundation::data::{CFData, CFDataRef};
    use core_foundation::dictionary::CFDictionary;
    use core_foundation::string::{CFString, CFStringRef};
    use security_framework_sys::access_control::kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly;
    use security_framework_sys::base::{errSecDuplicateItem, errSecItemNotFound, errSecSuccess};
    use security_framework_sys::item::{
        kSecAttrAccount, kSecAttrLabel, kSecAttrService, kSecAttrSynchronizable, kSecClass,
        kSecClassGenericPassword, kSecReturnData, kSecValueData,
    };
    use security_framework_sys::keychain_item::{
        SecItemAdd, SecItemCopyMatching, SecItemDelete, SecItemUpdate,
    };

    use super::KeychainError;

    // The attribute *key* is not declared by security-framework-sys (only its values are).
    #[link(name = "Security", kind = "framework")]
    unsafe extern "C" {
        static kSecAttrAccessible: CFStringRef;
    }

    type Pairs = Vec<(CFString, CFType)>;

    /// Wraps a `kSec*` constant (a static, never released).
    fn k(constant: CFStringRef) -> CFString {
        // SAFETY: Security framework constants are valid CFStrings for the life of the process.
        unsafe { CFString::wrap_under_get_rule(constant) }
    }

    fn dict(pairs: &Pairs) -> CFDictionary<CFString, CFType> {
        CFDictionary::from_CFType_pairs(pairs)
    }

    fn fail(status: i32) -> KeychainError {
        let message = security_framework::base::Error::from_code(status)
            .message()
            .unwrap_or_else(|| "unknown error".to_owned());
        KeychainError::Keychain { status, message }
    }

    /// The query that identifies one item: generic password, our service, the name, and
    /// not synchronizable.
    fn identity(service: &str, name: &str) -> Pairs {
        // SAFETY (for the statics read below): linked Security framework constants.
        unsafe {
            vec![
                (k(kSecClass), k(kSecClassGenericPassword).into_CFType()),
                (k(kSecAttrService), CFString::new(service).into_CFType()),
                (k(kSecAttrAccount), CFString::new(name).into_CFType()),
                (
                    k(kSecAttrSynchronizable),
                    CFBoolean::false_value().into_CFType(),
                ),
            ]
        }
    }

    pub fn get(service: &str, name: &str) -> Result<Option<Vec<u8>>, KeychainError> {
        let mut query = identity(service, name);
        // SAFETY: linked constant.
        query.push((
            k(unsafe { kSecReturnData }),
            CFBoolean::true_value().into_CFType(),
        ));
        let query = dict(&query);
        let mut out: CFTypeRef = std::ptr::null();
        // SAFETY: a valid dictionary and out-pointer; on success we own `out` (Copy rule).
        let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), &mut out) };
        if status == errSecItemNotFound {
            return Ok(None);
        }
        if status != errSecSuccess {
            return Err(fail(status));
        }
        if out.is_null() {
            return Err(fail(security_framework_sys::base::errSecParam));
        }
        // SAFETY: `out` is a live CF object we own.
        if unsafe { CFGetTypeID(out) } != CFData::type_id() {
            // SAFETY: we own it and do not use it afterwards.
            unsafe { CFRelease(out) };
            return Err(fail(security_framework_sys::base::errSecParam));
        }
        // SAFETY: a CFData we own (Create rule): released when `data` drops.
        let data = unsafe { CFData::wrap_under_create_rule(out as CFDataRef) };
        Ok(Some(data.bytes().to_vec()))
    }

    pub fn set(service: &str, name: &str, secret: &[u8]) -> Result<(), KeychainError> {
        // SAFETY: linked constants.
        let (accessible, after_first_unlock, value_data, label) = unsafe {
            (
                k(kSecAttrAccessible),
                k(kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly),
                k(kSecValueData),
                k(kSecAttrLabel),
            )
        };
        let data = CFData::from_buffer(secret);
        let mut attrs = identity(service, name);
        attrs.push((accessible.clone(), after_first_unlock.clone().into_CFType()));
        attrs.push((label, CFString::new("Connected").into_CFType()));
        attrs.push((value_data.clone(), data.clone().into_CFType()));
        let attrs = dict(&attrs);
        // SAFETY: a valid dictionary; no result requested.
        let status = unsafe { SecItemAdd(attrs.as_concrete_TypeRef(), std::ptr::null_mut()) };
        if status == errSecSuccess {
            return Ok(());
        }
        if status != errSecDuplicateItem {
            return Err(fail(status));
        }
        // It exists: replace the data, and re-assert the accessibility.
        let query = dict(&identity(service, name));
        let update = dict(&vec![
            (value_data, data.into_CFType()),
            (accessible, after_first_unlock.into_CFType()),
        ]);
        // SAFETY: valid dictionaries.
        let status =
            unsafe { SecItemUpdate(query.as_concrete_TypeRef(), update.as_concrete_TypeRef()) };
        if status == errSecSuccess {
            Ok(())
        } else {
            Err(fail(status))
        }
    }

    pub fn delete(service: &str, name: &str) -> Result<(), KeychainError> {
        let query = dict(&identity(service, name));
        // SAFETY: a valid dictionary.
        let status = unsafe { SecItemDelete(query.as_concrete_TypeRef()) };
        if status == errSecSuccess || status == errSecItemNotFound {
            Ok(())
        } else {
            Err(fail(status))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_used_by_opendesk_are_valid() {
        for name in [
            "Connected/device-key/6f1c1a2e-1b7a-4c55-9a7e-0b7c2a1d9f10",
            "Connected/unattended-password",
            "Connected/test/abc",
            "a",
            "x.y_z-1:2",
        ] {
            assert_eq!(validate_name(name), Ok(()), "{name}");
        }
        assert_eq!(validate_name(&"a".repeat(MAX_NAME_LEN)), Ok(()));
    }

    #[test]
    fn bad_names_are_refused() {
        for name in [
            "",
            "/leading",
            "trailing/",
            "double//slash",
            "space here",
            "tab\there",
            "nul\0",
            "ünïcode",
            "quote\"",
            "back\\slash",
            "new\nline",
        ] {
            assert!(
                matches!(validate_name(name), Err(KeychainError::InvalidName(_))),
                "{name:?}"
            );
        }
        assert!(validate_name(&"a".repeat(MAX_NAME_LEN + 1)).is_err());
    }

    #[test]
    fn invalid_names_fail_before_touching_the_keychain() {
        let k = Keychain::with_service("app.connected.test");
        assert!(matches!(k.get(""), Err(KeychainError::InvalidName(_))));
        assert!(matches!(
            k.set("a b", b"x"),
            Err(KeychainError::InvalidName(_))
        ));
        assert!(matches!(k.delete("/x"), Err(KeychainError::InvalidName(_))));
    }

    #[test]
    fn service_defaults_to_opendesk() {
        assert_eq!(Keychain::new().service(), "app.connected.desktop");
        assert_eq!(Keychain::default().service(), SERVICE);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn other_platforms_are_unsupported() {
        let k = Keychain::new();
        assert_eq!(k.get("a"), Err(KeychainError::Unsupported));
        assert_eq!(k.set("a", b"x"), Err(KeychainError::Unsupported));
        assert_eq!(k.delete("a"), Err(KeychainError::Unsupported));
    }

    #[cfg(feature = "core")]
    #[test]
    fn core_errors_keep_their_meaning() {
        use opendesk_core::secrets::SecretStore;
        let k = Keychain::new();
        assert!(matches!(
            SecretStore::get(&k, "bad name"),
            Err(opendesk_core::Error::Invalid(_))
        ));
        #[cfg(not(target_os = "macos"))]
        assert!(matches!(
            SecretStore::get(&k, "ok"),
            Err(opendesk_core::Error::Secret(_))
        ));
    }

    /// Round trip against the real login keychain. Run on a Mac:
    /// `cargo test -p opendesk-keychain -- --ignored`
    #[test]
    #[ignore = "uses the real macOS Keychain"]
    fn keychain_round_trip() {
        let k = Keychain::with_service("app.connected.test");
        let name = format!("Connected/test/{}", std::process::id());
        k.delete(&name).unwrap();
        assert_eq!(k.get(&name).unwrap(), None);
        k.set(&name, &[1, 2, 3, 0, 255]).unwrap();
        assert_eq!(k.get(&name).unwrap(), Some(vec![1, 2, 3, 0, 255]));
        k.set(&name, b"replaced").unwrap();
        assert_eq!(k.get(&name).unwrap(), Some(b"replaced".to_vec()));
        k.set(&name, b"").unwrap();
        assert_eq!(k.get(&name).unwrap(), Some(Vec::new()));
        k.delete(&name).unwrap();
        k.delete(&name).unwrap(); // idempotent
        assert_eq!(k.get(&name).unwrap(), None);
    }
}
