//! Which desktop receives input (`OpenInputDesktop` + `GetUserObjectInformationW(UOI_NAME)`).
//!
//! This only means something in the console session's window station. The service lives in
//! session 0, so it asks `--desktop-probe` ([`run_probe`]), started as SYSTEM in the console
//! session ([`probe_console_desktop`]).

use std::path::Path;
use std::time::Duration;

use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, DESKTOP_READOBJECTS,
    GetUserObjectInformationW, OpenInputDesktop, UOI_NAME,
};

use super::agent::launch_system_in_session;
use crate::secure_desktop::{InputDesktop, ProbeResult, classify_desktop};

/// The name of the input desktop of this process's window station, if it can be opened.
/// From a user process this fails while the secure desktop is active (access denied).
pub fn input_desktop_name() -> Option<String> {
    // SAFETY: no pointers; the handle is closed below.
    let desk = unsafe {
        OpenInputDesktop(
            DESKTOP_CONTROL_FLAGS(0),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0),
        )
    }
    .ok()?;
    let mut buf = [0u16; 256];
    let mut needed = 0u32;
    // SAFETY: a desktop handle and a buffer of the size given.
    let ok = unsafe {
        GetUserObjectInformationW(
            HANDLE(desk.0),
            UOI_NAME,
            Some(buf.as_mut_ptr().cast()),
            std::mem::size_of_val(&buf) as u32,
            Some(&mut needed),
        )
    };
    // SAFETY: opened above.
    let _ = unsafe { CloseDesktop(desk) };
    ok.ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

/// The input desktop of this process's window station.
pub fn input_desktop() -> Option<InputDesktop> {
    input_desktop_name().as_deref().map(classify_desktop)
}

/// `--desktop-probe`: the exit code describing the input desktop.
pub fn run_probe() -> u8 {
    input_desktop()
        .map_or(ProbeResult::Failed, ProbeResult::Desktop)
        .exit_code()
}

/// Runs `exe --desktop-probe` as SYSTEM in `session` and returns what it found (waits up to
/// 3 s). Service only.
pub fn probe_console_desktop(exe: &Path, session: u32) -> ProbeResult {
    let probe =
        match launch_system_in_session(exe, &["--desktop-probe"], session, r"winsta0\Winlogon") {
            Ok(p) => p,
            Err(e) => {
                tracing::debug!("desktop probe did not start: {e}");
                return ProbeResult::Failed;
            }
        };
    match probe.wait(Duration::from_secs(3)) {
        Some(code) => ProbeResult::from_exit_code(code),
        None => {
            probe.terminate();
            ProbeResult::Failed
        }
    }
}
