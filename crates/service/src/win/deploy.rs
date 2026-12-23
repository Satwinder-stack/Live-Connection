//! The service's own copy in `%ProgramFiles%\Connected\Service`.
//!
//! The service runs as LocalSystem, so the exe the SCM starts must not be writable by ordinary
//! users. The Connected installer is per-user (`%LOCALAPPDATA%\Connected`), and any process of
//! that user could replace a file there. `install` therefore copies itself into Program Files,
//! puts a protected ACL on that folder ([`PROGRAM_DIR_SDDL`]), and registers that copy.

use std::path::{Path, PathBuf};
use std::time::Duration;

use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1, SE_FILE_OBJECT,
    SetNamedSecurityInfoW,
};
use windows::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR,
};
use windows::Win32::Storage::FileSystem::{MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::{BOOL, HSTRING, PCWSTR};

use super::util::win;
use crate::ServiceError;
use crate::config::{INSTALLED_EXE_NAME, PROGRAM_DIR_SDDL, installed_exe, is_within, program_dir};

/// The Program Files folder (`FOLDERID_ProgramFiles`, never an environment variable).
///
/// # Errors
///
/// If the shell cannot resolve it.
pub fn program_files() -> Result<PathBuf, ServiceError> {
    // SAFETY: a known-folder GUID; the returned string is freed with CoTaskMemFree.
    let raw = unsafe { SHGetKnownFolderPath(&FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, None) }
        .map_err(win("find the Program Files folder"))?;
    // SAFETY: a valid NUL-terminated string from the shell.
    let path = unsafe { raw.to_string() };
    // SAFETY: allocated by SHGetKnownFolderPath.
    unsafe { CoTaskMemFree(Some(raw.0.cast())) };
    path.map(PathBuf::from)
        .map_err(|_| ServiceError::Refused("the Program Files path is not valid Unicode".into()))
}

/// The path the SCM should start.
///
/// # Errors
///
/// See [`program_files`].
pub fn service_exe() -> Result<PathBuf, ServiceError> {
    Ok(installed_exe(&program_files()?))
}

/// Applies `sddl`'s DACL to `dir` as a protected DACL. Inheritable entries reach existing
/// files in it too. Needs an elevated prompt.
fn restrict_dir(dir: &Path, sddl: &str) -> Result<(), ServiceError> {
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: a NUL-terminated SDDL string; `sd` is LocalFree'd below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            &HSTRING::from(sddl),
            SDDL_REVISION_1,
            &mut sd,
            None,
        )
    }
    .map_err(win("build the program folder's security descriptor"))?;
    let result = (|| {
        let (mut present, mut defaulted) = (BOOL(0), BOOL(0));
        let mut dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `sd` is a valid descriptor from the conversion above.
        unsafe { GetSecurityDescriptorDacl(sd, &mut present, &mut dacl, &mut defaulted) }
            .map_err(win("read the program folder's DACL"))?;
        if !present.as_bool() || dacl.is_null() {
            return Err(ServiceError::Refused(
                "the program folder SDDL has no DACL".into(),
            ));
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
        err.ok()
            .map_err(win(format!("restrict access to {}", dir.display())))
    })();
    // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
    unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    result
}

fn same_path(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Copies the running exe to `%ProgramFiles%\Connected\Service\connected-service.exe` (via a
/// temporary name, then a rename) after creating the folder, or reapplying its ACL if it
/// already exists. Returns the installed path. Needs an elevated prompt.
///
/// # Errors
///
/// I/O or ACL errors.
pub fn deploy_self() -> Result<PathBuf, ServiceError> {
    let program_files = program_files()?;
    let dir = program_dir(&program_files);
    std::fs::create_dir_all(&dir)?;
    restrict_dir(&dir, PROGRAM_DIR_SDDL)?;
    let target = installed_exe(&program_files);
    debug_assert!(is_within(&target, &program_files));
    let source = std::env::current_exe()?;
    if !same_path(&source, &target) {
        let tmp = dir.join(format!("{INSTALLED_EXE_NAME}.tmp"));
        std::fs::copy(&source, &tmp)?;
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e.into());
        }
    }
    Ok(target)
}

/// What happened to the installed copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ProgramRemoval {
    /// There was nothing to remove.
    #[default]
    NotPresent,
    /// Deleted, with its folder.
    Removed,
    /// In use (e.g. this is the running exe); Windows deletes it at the next restart.
    AtReboot,
}

/// Deletes the installed copy, its folder, and `%ProgramFiles%\Connected` if that is then
/// empty. The service must already be stopped; a just-stopped exe can stay locked briefly, so
/// this retries for a few seconds. Needs an elevated prompt.
///
/// # Errors
///
/// I/O errors other than "in use".
pub fn remove_deployed() -> Result<ProgramRemoval, ServiceError> {
    let program_files = program_files()?;
    let dir = program_dir(&program_files);
    let target = installed_exe(&program_files);
    let _ = std::fs::remove_file(dir.join(format!("{INSTALLED_EXE_NAME}.tmp")));
    let mut outcome = ProgramRemoval::NotPresent;
    if target.exists() {
        let mut last = None;
        for _ in 0..20 {
            match std::fs::remove_file(&target) {
                Ok(()) => {
                    last = None;
                    break;
                }
                Err(e) => last = Some(e),
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        outcome = match last {
            None => ProgramRemoval::Removed,
            Some(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.raw_os_error() == Some(32) =>
            {
                // Locked (typically: uninstall is running from this very copy).
                for path in [&target, &dir] {
                    // SAFETY: a NUL-terminated path; a null destination means "delete".
                    unsafe {
                        MoveFileExW(
                            &HSTRING::from(path.as_os_str()),
                            PCWSTR::null(),
                            MOVEFILE_DELAY_UNTIL_REBOOT,
                        )
                    }
                    .map_err(win(format!("schedule {} for deletion", path.display())))?;
                }
                ProgramRemoval::AtReboot
            }
            Some(e) => return Err(e.into()),
        };
    }
    if outcome != ProgramRemoval::AtReboot {
        let _ = std::fs::remove_dir(&dir);
    }
    if let Some(parent) = dir.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(outcome)
}
