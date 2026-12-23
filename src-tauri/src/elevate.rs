//! "Restart Connected as administrator" (Windows), so the other computer can control apps that
//! run as administrator on this one (Windows blocks input from a normal app into them).
//!
//! Only the main window can ask, after a local click: the controller has no way to trigger it,
//! and Windows shows its UAC prompt, which is the owner's consent. The elevated copy waits for
//! this one to exit before starting, so the single-instance check doesn't hand it back to us.

use tauri::AppHandle;

use crate::state::AppState;

/// `--after-exit <pid>`: wait for that process to end before starting.
pub const AFTER_EXIT_FLAG: &str = "--after-exit";

/// Called first thing in `run()`: if this copy was started by [`restart_as_admin`], wait (at
/// most 15 s) for the previous copy to exit.
pub fn wait_for_previous() {
    let args: Vec<String> = std::env::args().collect();
    let Some(pid) = args
        .iter()
        .position(|a| a == AFTER_EXIT_FLAG)
        .and_then(|i| args.get(i + 1))
        .and_then(|p| p.parse::<u32>().ok())
    else {
        return;
    };
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: the handle is checked and closed; waiting on a process handle is harmless.
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                let _ = WaitForSingleObject(h, 15_000);
                let _ = CloseHandle(h);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = pid;
}

/// Whether this copy runs as administrator.
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        opendesk_input::this_process_elevated()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Starts an elevated copy (Windows asks for approval) and quits this one. Refused while a
/// session is running, in the service's background copy, and if already elevated.
#[tauri::command]
pub async fn restart_as_admin(
    app: AppHandle,
    window: tauri::WebviewWindow,
    state: tauri::State<'_, AppState>,
) -> Result<(), String> {
    if crate::is_unattended_agent() {
        return Err("This copy of Connected was started by its service and can't restart itself.".into());
    }
    if is_elevated() {
        return Err("Connected already runs as administrator.".into());
    }
    if !state.sessions.list().is_empty() {
        return Err("End the current session first.".into());
    }
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let parent = window.hwnd().ok().map(|h| h.0 as isize);
        let params = format!("{AFTER_EXIT_FLAG} {}", std::process::id());
        tauri::async_runtime::spawn_blocking(move || launch_elevated(&exe, &params, parent))
            .await
            .map_err(|e| e.to_string())??;
        tracing::info!("restarting as administrator (owner clicked restart)");
        app.exit(0);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (app, window);
        Err("Only available on Windows.".into())
    }
}

#[cfg(windows)]
fn launch_elevated(exe: &std::path::Path, params: &str, parent: Option<isize>) -> Result<(), String> {
    use windows::Win32::Foundation::{ERROR_CANCELLED, HWND};
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    let file = HSTRING::from(exe.as_os_str());
    let params = HSTRING::from(params);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        hwnd: HWND(parent.unwrap_or(0) as *mut core::ffi::c_void),
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(params.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: `info` is fully initialised and its strings outlive the call.
    match unsafe { ShellExecuteExW(&mut info) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => {
            Err("Cancelled: Windows did not get administrator approval.".into())
        }
        Err(e) => Err(format!("Could not restart Connected as administrator: {e}")),
    }
}
