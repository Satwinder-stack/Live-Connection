//! Ctrl+Alt+Del (the secure attention sequence) from the service.
//!
//! `SendSAS` in sas.dll generates the SAS, but only if the `SoftwareSASGeneration` policy
//! (`HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System`, DWORD) allows it:
//! bit 1 = services, bit 2 = Ease of Access applications. `install --allow-software-sas` sets
//! bit 1 if it is not set already and records the previous value, so `uninstall` restores
//! exactly what was there. The same policy is "Disable or enable software Secure Attention
//! Sequence" in the Group Policy editor; a domain policy may override it.

use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE, KEY_WOW64_64KEY, REG_DWORD, REG_SAM_FLAGS,
    REG_VALUE_TYPE, RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows::core::{BOOL, s, w};

use super::util::win;
use crate::ServiceError;

struct Key(HKEY);

impl Drop for Key {
    fn drop(&mut self) {
        // SAFETY: we own the key.
        let _ = unsafe { RegCloseKey(self.0) };
    }
}

fn open_policy_key(access: REG_SAM_FLAGS) -> Result<Key, ServiceError> {
    let mut key = HKEY::default();
    // SAFETY: valid out-pointer; constant key path.
    unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System"),
            None,
            REG_SAM_FLAGS(access.0 | KEY_WOW64_64KEY.0),
            &mut key,
        )
    }
    .ok()
    .map_err(win("open the system policy key"))?;
    Ok(Key(key))
}

/// The current `SoftwareSASGeneration` value (`None` if unset or unreadable).
pub fn policy_value() -> Option<u32> {
    let key = open_policy_key(KEY_READ).ok()?;
    let (mut value, mut size, mut kind) = (0u32, 4u32, REG_VALUE_TYPE::default());
    // SAFETY: a 4-byte buffer for a DWORD.
    unsafe {
        RegQueryValueExW(
            key.0,
            w!("SoftwareSASGeneration"),
            None,
            Some(&mut kind),
            Some(&mut value as *mut u32 as *mut u8),
            Some(&mut size),
        )
    }
    .ok()
    .ok()?;
    (kind == REG_DWORD && size == 4).then_some(value)
}

/// Sets the value, or deletes it for `None`. Needs administrator rights.
///
/// # Errors
///
/// [`ServiceError::Windows`] if the registry refuses.
pub fn set_policy_value(value: Option<u32>) -> Result<(), ServiceError> {
    let key = open_policy_key(KEY_SET_VALUE)?;
    // SAFETY: valid key and value name; a 4-byte DWORD payload.
    let result = unsafe {
        match value {
            Some(v) => RegSetValueExW(
                key.0,
                w!("SoftwareSASGeneration"),
                None,
                REG_DWORD,
                Some(&v.to_le_bytes()),
            ),
            None => RegDeleteValueW(key.0, w!("SoftwareSASGeneration")),
        }
    };
    if value.is_none() && result == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    result
        .ok()
        .map_err(win("write the SoftwareSASGeneration policy"))
}

/// Sends Ctrl+Alt+Del to the console session, as the service (`SendSAS(FALSE)`).
///
/// Works only from a service running as SYSTEM and only while the policy allows services to
/// generate the SAS. `SendSAS` itself reports no errors; this checks the policy first.
///
/// # Errors
///
/// [`ServiceError::Refused`] if the policy does not allow it;
/// [`ServiceError::Windows`] if sas.dll cannot be loaded.
pub fn send_sas() -> Result<(), ServiceError> {
    if !crate::config::sas_allowed(policy_value()) {
        return Err(ServiceError::Refused(
            "Ctrl+Alt+Del is not allowed: the SoftwareSASGeneration policy does not let services send it \
             (reinstall with --allow-software-sas, or set it in Group Policy)"
                .into(),
        ));
    }
    // SAFETY: loading a system DLL by name and calling its documented export with the
    // documented signature `VOID SendSAS(BOOL AsUser)`.
    unsafe {
        let dll = LoadLibraryW(w!("sas.dll")).map_err(win("load sas.dll"))?;
        let proc = GetProcAddress(dll, s!("SendSAS"))
            .ok_or_else(|| ServiceError::Refused("sas.dll has no SendSAS".into()))?;
        let send: unsafe extern "system" fn(BOOL) = std::mem::transmute(proc);
        send(BOOL(0));
    }
    Ok(())
}
