//! Secret storage backed by the operating system.
//!
//! On Windows secrets live in the user's Credential Manager (DPAPI-protected,
//! persisted for this user on this machine only — never roamed). Secrets are
//! never written to the SQLite database or to logs.

use std::collections::HashMap;
use std::sync::Mutex;

use crate::Result;

pub trait SecretStore: Send + Sync {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>>;
    fn set(&self, name: &str, secret: &[u8]) -> Result<()>;
    fn delete(&self, name: &str) -> Result<()>;
}

/// Process-local store for tests.
#[derive(Default)]
pub struct MemorySecretStore {
    items: Mutex<HashMap<String, Vec<u8>>>,
}

impl SecretStore for MemorySecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.items.lock().unwrap().get(name).cloned())
    }
    fn set(&self, name: &str, secret: &[u8]) -> Result<()> {
        self.items.lock().unwrap().insert(name.to_owned(), secret.to_vec());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<()> {
        self.items.lock().unwrap().remove(name);
        Ok(())
    }
}

#[cfg(windows)]
pub use windows_store::WindowsCredentialStore;

#[cfg(windows)]
mod windows_store {
    use std::ptr;

    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CRED_FLAGS, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW,
        CredFree, CredReadW, CredWriteW,
    };
    use windows::core::{PCWSTR, PWSTR};

    use super::SecretStore;
    use crate::{Error, Result};

    /// Generic credentials in Windows Credential Manager.
    pub struct WindowsCredentialStore;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn not_found(e: &windows::core::Error) -> bool {
        e.code() == ERROR_NOT_FOUND.to_hresult()
    }

    impl SecretStore for WindowsCredentialStore {
        fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
            let target = wide(name);
            let mut cred: *mut CREDENTIALW = ptr::null_mut();
            // SAFETY: `target` is a NUL-terminated UTF-16 string that outlives the call;
            // on success `cred` points to a buffer we free with CredFree below.
            match unsafe { CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut cred) } {
                Ok(()) => {
                    // SAFETY: CredReadW succeeded, so `cred` is valid until CredFree.
                    let bytes = unsafe {
                        let c = &*cred;
                        let blob = if c.CredentialBlob.is_null() || c.CredentialBlobSize == 0 {
                            Vec::new()
                        } else {
                            std::slice::from_raw_parts(c.CredentialBlob, c.CredentialBlobSize as usize)
                                .to_vec()
                        };
                        CredFree(cred as *const _);
                        blob
                    };
                    Ok(Some(bytes))
                }
                Err(e) if not_found(&e) => Ok(None),
                Err(e) => Err(Error::Secret(format!("read failed ({})", e.code()))),
            }
        }

        fn set(&self, name: &str, secret: &[u8]) -> Result<()> {
            let mut target = wide(name);
            let mut user = wide("Connected");
            let cred = CREDENTIALW {
                Flags: CRED_FLAGS(0),
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(target.as_mut_ptr()),
                Comment: PWSTR::null(),
                LastWritten: Default::default(),
                CredentialBlobSize: secret.len() as u32,
                CredentialBlob: secret.as_ptr() as *mut u8,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                AttributeCount: 0,
                Attributes: ptr::null_mut(),
                TargetAlias: PWSTR::null(),
                UserName: PWSTR(user.as_mut_ptr()),
            };
            // SAFETY: all pointers in `cred` reference live buffers for the duration of the call.
            unsafe { CredWriteW(&cred, 0) }
                .map_err(|e| Error::Secret(format!("write failed ({})", e.code())))
        }

        fn delete(&self, name: &str) -> Result<()> {
            let target = wide(name);
            // SAFETY: `target` is a NUL-terminated UTF-16 string.
            match unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) } {
                Ok(()) => Ok(()),
                Err(e) if not_found(&e) => Ok(()),
                Err(e) => Err(Error::Secret(format!("delete failed ({})", e.code()))),
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn round_trip_in_credential_manager() {
            let store = WindowsCredentialStore;
            let name = format!("Connected/test/{}", uuid::Uuid::new_v4());
            assert_eq!(store.get(&name).unwrap(), None);
            store.set(&name, &[1, 2, 3, 255]).unwrap();
            assert_eq!(store.get(&name).unwrap(), Some(vec![1, 2, 3, 255]));
            store.delete(&name).unwrap();
            assert_eq!(store.get(&name).unwrap(), None);
            // Deleting a missing secret is not an error.
            store.delete(&name).unwrap();
        }
    }
}
