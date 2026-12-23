//! Machine-scope secret storage for the Phase 5 SYSTEM service (docs/decisions/ADR-003).
//!
//! The desktop app keeps its device key in the user's Credential Manager, which a service
//! running as SYSTEM cannot read and which does not exist before anyone logs in. Unattended
//! access needs a key that is available at boot, so [`MachineSecretStore`] keeps each secret
//! in its own file, encrypted with **machine-scope DPAPI**, in a folder whose ACL admits only
//! SYSTEM and Administrators.
//!
//! Machine-scope DPAPI can be decrypted by any process on this PC; it protects against the
//! file being copied to another machine, not against local users. The **folder ACL** is what
//! keeps standard users out, which is why [`MachineSecretStore::open`] applies it before
//! writing anything. An optional per-application entropy value makes blobs from other
//! DPAPI users useless here and ours useless to them.
//!
//! Files are written to a temporary name and renamed, so a crash never leaves half a secret.

use std::fs;
use std::path::{Path, PathBuf};

use opendesk_core::secrets::SecretStore;
use opendesk_core::{Error, Result};

/// SDDL for the secrets folder: protected DACL (no inherited entries); full control for
/// SYSTEM (`SY`) and built-in Administrators (`BA`), inherited by files and subfolders.
pub const DEFAULT_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// Entropy mixed into every blob (DPAPI's "optional entropy"); not a secret, but it must
/// match to decrypt.
#[cfg(windows)]
const ENTROPY: &[u8] = b"opendesk-machine-secrets-v1";

/// Secrets as DPAPI machine-scope blobs, one file per name, in an ACL-restricted folder.
pub struct MachineSecretStore {
    dir: PathBuf,
}

impl MachineSecretStore {
    /// Opens (creating if needed) the store in `dir` and restricts the folder to `sddl`
    /// (normally [`DEFAULT_SDDL`]). Pass `None` to leave the ACL alone, e.g. in tests run
    /// without admin rights.
    ///
    /// Applying [`DEFAULT_SDDL`] needs administrator or SYSTEM rights; the service installer
    /// or the service itself calls this.
    pub fn open(dir: impl Into<PathBuf>, sddl: Option<&str>) -> Result<Self> {
        let dir = dir.into();
        fs::create_dir_all(&dir).map_err(|e| secret_err("create folder", e))?;
        if let Some(sddl) = sddl {
            platform::restrict_folder(&dir, sddl)?;
        }
        Ok(Self { dir })
    }

    /// The folder holding the secrets.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(file_name(name))
    }
}

impl SecretStore for MachineSecretStore {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let blob = match fs::read(self.path(name)) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(secret_err("read", e)),
        };
        platform::unprotect(&blob).map(Some)
    }

    fn set(&self, name: &str, secret: &[u8]) -> Result<()> {
        let blob = platform::protect(secret)?;
        let path = self.path(name);
        let tmp = path.with_extension("tmp");
        fs::write(&tmp, &blob).map_err(|e| secret_err("write", e))?;
        fs::rename(&tmp, &path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            secret_err("replace", e)
        })
    }

    fn delete(&self, name: &str) -> Result<()> {
        match fs::remove_file(self.path(name)) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(secret_err("delete", e)),
        }
    }
}

/// A file name for any secret name: hex of its UTF-8 bytes, so names like
/// `OpenDesk/device-key/<uuid>` never become paths and never collide.
fn file_name(name: &str) -> String {
    let mut s: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    s.push_str(".secret");
    s
}

fn secret_err(what: &str, e: impl std::fmt::Display) -> Error {
    Error::Secret(format!("machine secret {what} failed: {e}"))
}

#[cfg(windows)]
mod platform {
    use std::path::Path;

    use opendesk_core::{Error, Result};
    use windows::Win32::Foundation::{HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
        SetNamedSecurityInfoW,
    };
    use windows::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_LOCAL_MACHINE, CRYPTPROTECT_UI_FORBIDDEN,
        CryptProtectData, CryptUnprotectData,
    };
    use windows::Win32::Security::{
        ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl,
        PROTECTED_DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR,
    };
    use windows::core::{BOOL, HSTRING, PCWSTR};

    use super::ENTROPY;

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    /// Copies a DPAPI output blob and frees it with LocalFree.
    fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        if out.pbData.is_null() {
            return Vec::new();
        }
        // SAFETY: DPAPI returned `cbData` bytes at `pbData`, valid until LocalFree.
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        // SAFETY: the buffer was allocated by DPAPI with LocalAlloc.
        unsafe { LocalFree(Some(HLOCAL(out.pbData.cast()))) };
        v
    }

    pub(super) fn protect(secret: &[u8]) -> Result<Vec<u8>> {
        let (input, entropy) = (blob(secret), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: input and entropy point to live slices; `out` receives a LocalAlloc buffer.
        unsafe {
            CryptProtectData(
                &input,
                PCWSTR::null(),
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_LOCAL_MACHINE | CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|e| Error::Secret(format!("DPAPI protect failed ({})", e.code())))?;
        Ok(take(out))
    }

    pub(super) fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
        let (input, entropy) = (blob(data), blob(ENTROPY));
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: as in `protect`.
        unsafe {
            CryptUnprotectData(
                &input,
                None,
                Some(&entropy),
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
        .map_err(|e| {
            Error::Secret(format!(
                "DPAPI unprotect failed ({}); was the file copied from another PC?",
                e.code()
            ))
        })?;
        Ok(take(out))
    }

    pub(super) fn restrict_folder(dir: &Path, sddl: &str) -> Result<()> {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `sddl` is converted to a NUL-terminated wide string that lives for the call;
        // `sd` receives a LocalAlloc buffer freed below.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
        }
        .map_err(|e| Error::Secret(format!("invalid SDDL ({})", e.code())))?;

        let result = (|| {
            let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
            let mut dacl: *mut ACL = std::ptr::null_mut();
            // SAFETY: `sd` is a valid self-relative descriptor from the conversion above.
            unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) }
                .map_err(|e| Error::Secret(format!("SDDL has no DACL ({})", e.code())))?;
            if !present.as_bool() || dacl.is_null() {
                return Err(Error::Secret("SDDL has no DACL".into()));
            }
            // SAFETY: `dacl` points into `sd`, alive until LocalFree below.
            let err = unsafe {
                SetNamedSecurityInfoW(
                    &HSTRING::from(dir.as_os_str()),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                    None,
                    None,
                    Some(dacl),
                    None,
                )
            };
            if err.is_err() {
                return Err(Error::Secret(format!(
                    "could not restrict {} (error {}); administrator rights are needed",
                    dir.display(),
                    err.0
                )));
            }
            Ok(())
        })();
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(Some(HLOCAL(sd.0))) };
        result
    }
}

#[cfg(not(windows))]
mod platform {
    use std::path::Path;

    use opendesk_core::{Error, Result};

    pub(super) fn protect(_: &[u8]) -> Result<Vec<u8>> {
        Err(Error::Secret("machine secrets need Windows".into()))
    }
    pub(super) fn unprotect(_: &[u8]) -> Result<Vec<u8>> {
        Err(Error::Secret("machine secrets need Windows".into()))
    }
    pub(super) fn restrict_folder(_: &Path, _: &str) -> Result<()> {
        Err(Error::Secret("machine secrets need Windows".into()))
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            Self(std::env::temp_dir().join(format!("opendesk-machinekey-{tag}-{nanos}")))
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn round_trip_overwrite_and_delete() {
        let dir = TempDir::new("rt");
        let store = MachineSecretStore::open(&dir.0, None).unwrap();
        let name = "Connected/device-key/1234-abcd";
        assert_eq!(store.get(name).unwrap(), None);
        store.set(name, b"first secret").unwrap();
        assert_eq!(
            store.get(name).unwrap().as_deref(),
            Some(&b"first secret"[..])
        );
        store.set(name, &[0u8; 64]).unwrap();
        assert_eq!(store.get(name).unwrap().unwrap(), vec![0u8; 64]);
        store.set("other", b"").unwrap();
        assert_eq!(store.get("other").unwrap().unwrap(), Vec::<u8>::new());
        store.delete(name).unwrap();
        store.delete(name).unwrap(); // idempotent
        assert_eq!(store.get(name).unwrap(), None);
        assert_eq!(store.get("other").unwrap().unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn plaintext_is_not_on_disk_and_files_are_flat() {
        let dir = TempDir::new("disk");
        let store = MachineSecretStore::open(&dir.0, None).unwrap();
        let secret = b"VERY-RECOGNISABLE-SECRET-BYTES";
        store.set("a/b\\c:..", secret).unwrap();
        let entries: Vec<_> = fs::read_dir(&dir.0)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        assert_eq!(
            entries.len(),
            1,
            "one file, no subfolders, no temp left over"
        );
        let file = &entries[0];
        assert_eq!(file.parent().unwrap(), dir.0.as_path());
        let raw = fs::read(file).unwrap();
        assert!(
            !raw.windows(secret.len()).any(|w| w == secret),
            "DPAPI-encrypted"
        );
    }

    #[test]
    fn tampered_or_foreign_blob_is_an_error() {
        let dir = TempDir::new("tamper");
        let store = MachineSecretStore::open(&dir.0, None).unwrap();
        store.set("k", b"secret").unwrap();
        let path = store.path("k");
        let mut raw = fs::read(&path).unwrap();
        let last = raw.len() - 1;
        raw[last] ^= 0xFF;
        fs::write(&path, &raw).unwrap();
        assert!(store.get("k").is_err());
        fs::write(&path, b"not a dpapi blob").unwrap();
        assert!(store.get("k").is_err());
    }

    #[test]
    fn file_names_are_unique_and_safe() {
        assert_eq!(file_name("ab"), "6162.secret");
        assert_ne!(file_name("a/b"), file_name("a_b"));
        for n in ["../x", "C:\\x", "con", "a:b"] {
            let f = file_name(n);
            let stem = f.strip_suffix(".secret").expect("extension");
            assert!(stem.chars().all(|c| c.is_ascii_hexdigit()), "{f}");
        }
    }

    #[test]
    fn restricting_with_an_sddl_that_keeps_us_works() {
        // Owner rights + Everyone, so a non-admin test run can still clean up. The real
        // DEFAULT_SDDL is only applied by the elevated installer/service.
        let dir = TempDir::new("acl");
        let store =
            MachineSecretStore::open(&dir.0, Some("D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;WD)")).unwrap();
        store.set("k", b"v").unwrap();
        assert_eq!(store.get("k").unwrap().unwrap(), b"v");
        assert!(MachineSecretStore::open(&dir.0, Some("not sddl")).is_err());
    }

    #[test]
    fn default_sddl_parses() {
        // Applying it needs admin; parsing it does not. Apply to a scratch folder only when
        // elevated, otherwise just check the error is the expected access problem.
        let dir = TempDir::new("default");
        match MachineSecretStore::open(&dir.0, Some(DEFAULT_SDDL)) {
            Ok(_) => {}
            Err(e) => assert!(e.to_string().contains("administrator"), "{e}"),
        }
    }
}
