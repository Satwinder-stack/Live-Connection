//! The optional "Connected Unattended Access" Windows service ([`opendesk_service`]).
//!
//! The service keeps Connected running in the signed-in user's session, so unattended access
//! survives restarts and sign-out. Nothing here happens on its own:
//! - the status is only read (no elevation);
//! - installing or removing runs the service exe (`INSTALLED_EXE_NAME`) elevated, so Windows shows its UAC
//!   prompt. That prompt is the owner's consent, and it only appears after a click in
//!   Settings → Security.
//!
//! In the instance the service starts (`--unattended-agent`), [`run_agent_lease`] tells the
//! service while an unattended session is in progress (a lease it needs to serve the secure
//! desktop), and stops renewing it when the session ends.

use serde::Serialize;
use tauri::{AppHandle, State};

use crate::state::AppState;

#[derive(Serialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct ServiceView {
    /// Windows only: the service can be used on this OS.
    pub supported: bool,
    /// the service exe (`INSTALLED_EXE_NAME`) sits next to the app, so it can be installed from here.
    pub installer_found: bool,
    pub installed: bool,
    /// "running", "stopped", …
    pub state: Option<String>,
    /// "automatic", "manual" or "disabled".
    pub start_type: Option<String>,
    /// The service keeps Connected running for unattended access right now.
    pub unattended_active: Option<bool>,
    /// This window belongs to the instance the service started.
    pub this_is_agent: bool,
    /// "Allow control of administrator windows" (the service's input helper); unknown while
    /// the service isn't running.
    pub elevated_input_allowed: Option<bool>,
}

#[cfg(windows)]
mod imp {
    use std::path::PathBuf;

    use opendesk_service::config::INSTALLED_EXE_NAME;
    use opendesk_service::quote::quote_arg;
    use opendesk_service::win::scm;
    use windows::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, HWND, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
    use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows::core::{HSTRING, PCWSTR, w};

    use super::ServiceView;

    /// the service exe (`INSTALLED_EXE_NAME`) next to this app (installed together; the dev build puts both in
    /// `target\debug`).
    pub fn installer() -> Option<PathBuf> {
        let exe = std::env::current_exe().ok()?;
        let p = exe.parent()?.join(INSTALLED_EXE_NAME);
        p.is_file().then_some(p)
    }

    pub fn status() -> ServiceView {
        let mut v = ServiceView {
            supported: true,
            installer_found: installer().is_some(),
            this_is_agent: crate::is_unattended_agent(),
            ..Default::default()
        };
        match scm::status() {
            Ok(s) => {
                v.installed = s.installed;
                v.state = s.state.map(str::to_string);
                v.start_type = s.start_type.map(str::to_string);
                v.unattended_active = s.live.as_ref().map(|l| l.unattended_active);
                v.elevated_input_allowed = s.live.as_ref().map(|l| l.elevated_input_allowed);
            }
            Err(e) => tracing::warn!("could not read the service status: {e}"),
        }
        v
    }

    /// Runs the service exe with `<args>` elevated (Windows shows the UAC prompt) and waits.
    pub fn run_elevated(args: &[&str], parent: Option<isize>) -> Result<(), String> {
        let exe = installer().ok_or_else(|| {
            format!("The Connected service program ({INSTALLED_EXE_NAME}) is missing from the install folder. Reinstall Connected.")
        })?;
        let params: Vec<String> = args.iter().map(|a| quote_arg(a)).collect();
        let file = HSTRING::from(exe.as_os_str());
        let params = HSTRING::from(params.join(" "));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            hwnd: HWND(parent.unwrap_or(0) as *mut core::ffi::c_void),
            lpVerb: w!("runas"),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        // SAFETY: `info` is fully initialised and its strings outlive the call.
        if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
            if e.code() == ERROR_CANCELLED.to_hresult() {
                return Err("Cancelled: Windows did not get administrator approval.".into());
            }
            return Err(format!("Could not start the service installer: {e}"));
        }
        let mut code = 1u32;
        // SAFETY: SEE_MASK_NOCLOSEPROCESS gave us the process handle; closed below.
        unsafe {
            if WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0 {
                let _ = GetExitCodeProcess(info.hProcess, &mut code);
            }
            let _ = CloseHandle(info.hProcess);
        }
        if code == 0 { Ok(()) } else { Err(format!("The service installer failed (exit code {code}).")) }
    }
}

/// Reads whether the service is installed and running. Never elevates.
#[tauri::command]
pub async fn get_service_status() -> ServiceView {
    #[cfg(windows)]
    {
        tauri::async_runtime::spawn_blocking(imp::status).await.unwrap_or_default()
    }
    #[cfg(not(windows))]
    {
        ServiceView::default()
    }
}

/// Installs the service with unattended access on (start with Windows). Shows the UAC prompt.
#[tauri::command]
pub async fn install_service(window: tauri::WebviewWindow, state: State<'_, AppState>) -> Result<ServiceView, String> {
    #[cfg(windows)]
    {
        if !state.settings().unattended_enabled {
            return Err("Turn on unattended access first.".into());
        }
        let app = std::env::current_exe().map_err(|e| e.to_string())?;
        let app = app.to_string_lossy().into_owned();
        let parent = window.hwnd().ok().map(|h| h.0 as isize);
        tracing::info!("installing the unattended access service (owner clicked install)");
        tauri::async_runtime::spawn_blocking(move || imp::run_elevated(&["install", "--app", &app, "--unattended"], parent))
            .await
            .map_err(|e| e.to_string())??;
        tracing::info!("unattended access service installed");
        Ok(tauri::async_runtime::spawn_blocking(imp::status).await.unwrap_or_default())
    }
    #[cfg(not(windows))]
    {
        let _ = (window, state);
        Err("The unattended access service is only available on Windows.".into())
    }
}

/// "Allow control of administrator windows": turns the service's input helper on or off,
/// installing the service first if needed. Shows the UAC prompt; only a click in Settings
/// calls this (main window only).
#[tauri::command]
pub async fn set_elevated_input(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    on: bool,
) -> Result<ServiceView, String> {
    #[cfg(windows)]
    {
        let current = tauri::async_runtime::spawn_blocking(imp::status).await.unwrap_or_default();
        let app = std::env::current_exe().map_err(|e| e.to_string())?.to_string_lossy().into_owned();
        let args: Vec<String> = if current.installed {
            vec!["elevated-input".into(), if on { "on" } else { "off" }.into()]
        } else if on {
            let mut a = vec!["install".into(), "--app".into(), app, "--allow-elevated-input".into()];
            if state.settings().unattended_enabled {
                a.push("--unattended".into());
            }
            a
        } else {
            return Ok(current);
        };
        let parent = window.hwnd().ok().map(|h| h.0 as isize);
        tracing::info!(on, "changing control of administrator windows (owner clicked)");
        tauri::async_runtime::spawn_blocking(move || {
            let refs: Vec<&str> = args.iter().map(String::as_str).collect();
            imp::run_elevated(&refs, parent)
        })
        .await
        .map_err(|e| e.to_string())??;
        Ok(tauri::async_runtime::spawn_blocking(imp::status).await.unwrap_or_default())
    }
    #[cfg(not(windows))]
    {
        let _ = (window, state, on);
        Err("Only available on Windows.".into())
    }
}

/// Stops and removes the service. Shows the UAC prompt.
#[tauri::command]
pub async fn uninstall_service(window: tauri::WebviewWindow) -> Result<ServiceView, String> {
    #[cfg(windows)]
    {
        let parent = window.hwnd().ok().map(|h| h.0 as isize);
        tracing::info!("removing the unattended access service (owner clicked remove)");
        tauri::async_runtime::spawn_blocking(move || imp::run_elevated(&["uninstall"], parent))
            .await
            .map_err(|e| e.to_string())??;
        Ok(tauri::async_runtime::spawn_blocking(imp::status).await.unwrap_or_default())
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        Err("The unattended access service is only available on Windows.".into())
    }
}

/// Asks the service to press Ctrl+Alt+Del. The service only accepts this from the instance it
/// started, and only if an administrator allowed it (`--allow-software-sas`).
#[cfg(windows)]
pub fn send_sas() -> Result<(), String> {
    use opendesk_service::{Request, Response, request};
    match request(&Request::SendSas) {
        Ok(Response::Ok) => Ok(()),
        Ok(Response::Error { message }) => Err(message),
        Ok(other) => Err(format!("unexpected answer: {other:?}")),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(not(windows))]
pub fn send_sas() -> Result<(), String> {
    Err("Ctrl+Alt+Del is only available on Windows.".into())
}

/// In the agent instance: renews the service's remote-session lease while an unattended
/// session is in progress, and ends it when the session does.
#[cfg(windows)]
pub fn run_agent_lease(app: AppHandle) {
    use opendesk_service::{Request, request};
    use tauri::Manager;
    const RENEW: std::time::Duration = std::time::Duration::from_secs(5);
    std::thread::Builder::new()
        .name("service-lease".into())
        .spawn(move || {
            let mut was_active = false;
            loop {
                std::thread::sleep(RENEW);
                let Some(st) = app.try_state::<AppState>() else { continue };
                let active = st.sessions.list().iter().any(|s| s.unattended && s.role == opendesk_proto::Role::Host);
                if (active || was_active)
                    && let Err(e) = request(&Request::RemoteSession { active })
                {
                    tracing::debug!("service lease not renewed: {e}");
                }
                was_active = active;
            }
        })
        .map(|_| ())
        .unwrap_or_else(|e| tracing::warn!("could not start the service lease thread: {e}"));
}

#[cfg(not(windows))]
pub fn run_agent_lease(_app: AppHandle) {}
