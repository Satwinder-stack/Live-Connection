//! Commands callable from the frontend via `invoke`.
//!
//! Errors are returned as user-readable strings. Nothing returned here contains secrets.

use opendesk_core::devices::{self, SavedDevice};
use opendesk_core::history::{self, HistoryEntry};
use opendesk_core::{DeviceId, IdentityInfo, Settings, known_keys};
use opendesk_proto::{InputEvent, Permissions};
use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_autostart::ManagerExt;

use crate::session::lan::LanStatus;
use crate::session::{Decision, RequestInfo, SessionInfo, controller};
use crate::state::AppState;
use crate::windows;

type CmdResult<T> = Result<T, String>;

fn msg(e: opendesk_core::Error) -> String {
    e.to_string()
}

#[tauri::command]
pub fn get_identity(state: State<'_, AppState>) -> IdentityInfo {
    state.identity.info()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkStatus {
    /// Network status; `None` if networking failed to start. Internet connections use the
    /// same endpoint through Tailscale (ADR-004), so there is no separate server status.
    pub lan: Option<LanStatus>,
}

#[tauri::command]
pub fn get_network_status(state: State<'_, AppState>) -> NetworkStatus {
    NetworkStatus { lan: state.lan().map(|l| l.status()) }
}

/// The local Tailscale client's state and the devices on the tailnet (ADR-004).
#[tauri::command]
pub async fn get_tailnet_status() -> CmdResult<crate::tailnet::TailnetView> {
    tauri::async_runtime::spawn_blocking(crate::tailnet::view).await.map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AppInfo {
    pub version: String,
    /// `windows`, `macos`, …: the UI hides what this OS can't do (being controlled, unattended access).
    pub platform: &'static str,
    /// Whether this computer can be controlled (host side) on this OS.
    pub can_host: bool,
    /// Whether unattended access exists on this OS (Windows only so far).
    pub can_unattended: bool,
    /// Windows: this copy runs as administrator (so input reaches apps run as administrator).
    pub elevated: bool,
    pub data_dir: String,
    pub device_name: String,
}

#[tauri::command]
pub fn get_app_info(state: State<'_, AppState>) -> AppInfo {
    AppInfo {
        version: state.version.clone(),
        platform: std::env::consts::OS,
        can_host: cfg!(any(windows, target_os = "macos")),
        can_unattended: cfg!(windows),
        elevated: crate::elevate::is_elevated(),
        data_dir: state.data_dir.display().to_string(),
        device_name: state.device_name.clone(),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoteTargetCheck {
    /// `device` or `address`.
    pub kind: &'static str,
    /// 9-digit ID (for `device`), or the address as typed.
    pub value: String,
    pub formatted: String,
}

/// Validates what the user typed in the Connect box: a device ID or an IP address.
#[tauri::command]
pub fn validate_remote_id(state: State<'_, AppState>, input: String) -> CmdResult<RemoteTargetCheck> {
    match controller::parse_target(&input, state.identity.id)? {
        controller::Target::Device(id) => {
            Ok(RemoteTargetCheck { kind: "device", value: id.to_string(), formatted: id.formatted() })
        }
        controller::Target::Address(a) => {
            Ok(RemoteTargetCheck { kind: "address", value: a.to_string(), formatted: a.to_string() })
        }
    }
}

#[tauri::command]
pub fn list_devices(state: State<'_, AppState>) -> CmdResult<Vec<SavedDevice>> {
    devices::list(&state.db()).map_err(msg)
}

#[tauri::command]
pub fn add_device(state: State<'_, AppState>, device_id: String, name: String, favorite: bool) -> CmdResult<SavedDevice> {
    let id = DeviceId::parse(&device_id).map_err(msg)?;
    if id == state.identity.id {
        return Err("You cannot save this device's own ID.".into());
    }
    devices::add(&state.db(), id, &name, favorite).map_err(msg)
}

#[tauri::command]
pub fn rename_device(state: State<'_, AppState>, id: i64, name: String) -> CmdResult<SavedDevice> {
    devices::rename(&state.db(), id, &name).map_err(msg)
}

#[tauri::command]
pub fn set_device_favorite(state: State<'_, AppState>, id: i64, favorite: bool) -> CmdResult<SavedDevice> {
    devices::set_favorite(&state.db(), id, favorite).map_err(msg)
}

#[tauri::command]
pub fn remove_device(state: State<'_, AppState>, id: i64) -> CmdResult<()> {
    devices::remove(&state.db(), id).map_err(msg)
}

#[tauri::command]
pub fn list_history(state: State<'_, AppState>, limit: Option<u32>) -> CmdResult<Vec<HistoryEntry>> {
    history::list(&state.db(), limit.unwrap_or(50).min(500)).map_err(msg)
}

#[tauri::command]
pub fn remove_history_entry(state: State<'_, AppState>, id: i64) -> CmdResult<()> {
    history::remove(&state.db(), id).map_err(msg)
}

#[tauri::command]
pub fn clear_history(state: State<'_, AppState>) -> CmdResult<usize> {
    history::clear(&state.db()).map_err(msg)
}

#[tauri::command]
pub fn get_settings(state: State<'_, AppState>) -> Settings {
    state.settings()
}

/// Validates and saves settings, applying side effects (autostart, listening) first so the
/// stored value never claims something that did not happen.
#[tauri::command]
pub fn update_settings(app: AppHandle, state: State<'_, AppState>, settings: Settings) -> CmdResult<Settings> {
    let current = state.settings();
    // Unattended access has its own commands (Settings → Security); never change it here.
    let mut settings = settings;
    settings.unattended_enabled = current.unattended_enabled;
    settings.unattended_permissions = current.unattended_permissions;
    if settings.start_with_windows != current.start_with_windows {
        let autolaunch = app.autolaunch();
        let res = if settings.start_with_windows { autolaunch.enable() } else { autolaunch.disable() };
        res.map_err(|e| format!("Could not change the Windows startup setting: {e}"))?;
    }
    if settings.allow_incoming != current.allow_incoming
        && let Some(lan) = state.lan()
    {
        lan.set_incoming(settings.allow_incoming)?;
    }
    let saved = settings.save(&state.db()).map_err(msg)?;
    state.set_settings(saved.clone());
    Ok(saved)
}

// ---- sessions ---------------------------------------------------------------

#[tauri::command]
pub async fn connect_remote(app: AppHandle, target: String, password: Option<String>) -> CmdResult<SessionInfo> {
    let own = app.state::<AppState>().identity.id;
    let target = controller::parse_target(&target, own)?;
    // Empty means "ask for approval as usual". Wiped from memory when the attempt ends.
    let password = password.filter(|p| !p.is_empty()).map(zeroize::Zeroizing::new);
    controller::connect(app, target, password).await
}

// ---- unattended access (main window only) ---------------------------------

#[tauri::command]
pub fn get_unattended_status(state: State<'_, AppState>) -> CmdResult<crate::unattended::UnattendedStatus> {
    crate::unattended::status(&state)
}

/// Checks the password policy, then stores an Argon2id verifier (never the password).
#[tauri::command]
pub async fn set_unattended_password(app: AppHandle, password: String) -> CmdResult<crate::unattended::UnattendedStatus> {
    let password = zeroize::Zeroizing::new(password);
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || crate::unattended::set_password(&app2.state::<AppState>(), password))
        .await
        .map_err(|e| e.to_string())??;
    crate::unattended::status(&app.state::<AppState>())
}

#[tauri::command]
pub fn clear_unattended_password(state: State<'_, AppState>) -> CmdResult<crate::unattended::UnattendedStatus> {
    crate::unattended::clear_password(&state)?;
    crate::unattended::status(&state)
}

#[tauri::command]
pub fn set_unattended_enabled(state: State<'_, AppState>, enabled: bool) -> CmdResult<crate::unattended::UnattendedStatus> {
    crate::unattended::set_enabled(&state, enabled)?;
    crate::unattended::status(&state)
}

#[tauri::command]
pub fn set_unattended_permissions(
    state: State<'_, AppState>,
    permissions: opendesk_core::UnattendedPermissions,
) -> CmdResult<crate::unattended::UnattendedStatus> {
    crate::unattended::set_permissions(&state, permissions)?;
    crate::unattended::status(&state)
}

#[tauri::command]
pub fn revoke_trusted_device(state: State<'_, AppState>, device_id: String) -> CmdResult<crate::unattended::UnattendedStatus> {
    crate::unattended::revoke(&state, &device_id)?;
    crate::unattended::status(&state)
}

#[tauri::command]
pub fn cancel_connect(state: State<'_, AppState>) {
    state.sessions.cancel_outgoing();
}

/// After a "key changed" warning, the user chose to trust the device's new key.
#[tauri::command]
pub fn forget_device_key(state: State<'_, AppState>, device_id: String) -> CmdResult<()> {
    let id = DeviceId::parse(&device_id).map_err(msg)?;
    known_keys::forget(&state.db(), id).map_err(msg)
}

#[tauri::command]
pub fn list_sessions(state: State<'_, AppState>) -> Vec<SessionInfo> {
    state.sessions.list()
}

#[tauri::command]
pub fn get_session(state: State<'_, AppState>, window: tauri::WebviewWindow, id: u64) -> Option<SessionInfo> {
    own_session(&window, id).ok()?;
    state.sessions.get(id)
}

/// Why a session ended, for a session window that opened after it already had.
#[tauri::command]
pub fn get_session_end_reason(state: State<'_, AppState>, window: tauri::WebviewWindow, id: u64) -> Option<String> {
    own_session(&window, id).ok()?;
    state.sessions.end_reason(id)
}

#[tauri::command]
pub fn end_session(state: State<'_, AppState>, window: tauri::WebviewWindow, id: u64) -> CmdResult<()> {
    own_session(&window, id)?;
    if state.sessions.end(id, "Session ended") { Ok(()) } else { Err("That session has already ended.".into()) }
}

#[tauri::command]
pub fn focus_session(app: AppHandle, id: u64) -> CmdResult<()> {
    if windows::focus_session_window(&app, id) { Ok(()) } else { Err("That session has no window.".into()) }
}

/// A session window (label `session-<id>`) may act only on its own session. The main and
/// indicator windows are limited by their capabilities instead.
fn own_session(window: &tauri::WebviewWindow, id: u64) -> CmdResult<()> {
    let label = window.label();
    if label.starts_with("session-") && crate::windows::session_id_from_label(label) != Some(id) {
        return Err("This window does not show that session.".into());
    }
    Ok(())
}

/// The session window hands over a channel; encoded video frames are pushed into it.
#[tauri::command]
pub fn attach_video(
    window: tauri::WebviewWindow,
    state: State<'_, AppState>,
    session_id: u64,
    on_frame: Channel<InvokeResponseBody>,
) -> CmdResult<()> {
    // A session window may only attach to its own session.
    if crate::windows::session_id_from_label(window.label()) != Some(session_id) {
        return Err("This window does not show that session.".into());
    }
    let hwnd = window_handle(&window);
    state.sessions.attach_video(session_id, on_frame, hwnd)
}

#[cfg(windows)]
fn window_handle(window: &tauri::WebviewWindow) -> Option<isize> {
    window.hwnd().ok().map(|h| h.0 as isize)
}

#[cfg(not(windows))]
fn window_handle(_: &tauri::WebviewWindow) -> Option<isize> {
    None
}

/// Controller side: pick files in a dialog (opened here, so the webview never names local
/// paths) and send them to the other computer. `None` if the user closed the dialog.
#[tauri::command]
pub async fn send_files(app: AppHandle, window: tauri::WebviewWindow, session_id: u64) -> CmdResult<Option<u64>> {
    use tauri_plugin_dialog::DialogExt;
    if crate::windows::session_id_from_label(window.label()) != Some(session_id) {
        return Err("This window does not show that session.".into());
    }
    let state = app.state::<AppState>();
    state.sessions.controller_connection(session_id)?;
    let dialog = app.dialog().file().set_title("Send files").set_parent(&window);
    let picked = tauri::async_runtime::spawn_blocking(move || dialog.blocking_pick_files())
        .await
        .map_err(|e| e.to_string())?;
    let Some(picked) = picked else { return Ok(None) };
    let paths: Vec<std::path::PathBuf> = picked.into_iter().filter_map(|p| p.into_path().ok()).collect();
    if paths.is_empty() {
        return Ok(None);
    }
    // Checked again: the permission may have been revoked while the dialog was open.
    let conn = state.sessions.controller_connection(session_id)?;
    crate::session::files::start_send(&app, conn, session_id, paths).map(Some)
}

/// Controller side: picture quality (speed, balanced or sharp).
#[tauri::command]
pub fn set_quality(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64, quality: opendesk_proto::Quality) -> CmdResult<SessionInfo> {
    own_session(&window, session_id)?;
    state.sessions.set_quality(session_id, quality)
}

/// Cancels a file transfer (either side).
#[tauri::command]
pub fn cancel_transfer(window: tauri::WebviewWindow, session_id: u64, transfer_id: u64) -> CmdResult<()> {
    own_session(&window, session_id)?;
    crate::session::files::cancel(session_id, transfer_id)
}

/// What this computer allows for being controlled (macOS: Screen Recording, Accessibility;
/// always both on Windows). Never prompts.
#[tauri::command]
pub fn get_host_permissions() -> CmdResult<crate::session::platform::HostPermissions> {
    Ok(crate::session::platform::permissions())
}

/// macOS: shows the system prompt for `screen` or `input`. Only from the owner's click.
#[tauri::command]
pub fn request_host_permission(kind: String) -> CmdResult<crate::session::platform::HostPermissions> {
    tracing::info!(%kind, "asking macOS for a permission (owner clicked Allow)");
    crate::session::platform::request(&kind)
}

/// Controller side: press Ctrl+Alt+Del on the other computer (unattended sessions only).
#[tauri::command]
pub fn send_ctrl_alt_del(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64) -> CmdResult<()> {
    own_session(&window, session_id)?;
    state.sessions.send_ctrl_alt_del(session_id)
}

/// Controller side (Mac): show the Input Monitoring prompt so system shortcuts can be sent.
/// Only from the user's click on the toolbar button.
#[tauri::command]
pub fn request_system_keys_permission(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64) -> CmdResult<SessionInfo> {
    own_session(&window, session_id)?;
    state.sessions.request_system_keys_permission(session_id)
}

/// Controller side (Mac): send Cmd as Ctrl to a Windows PC, or as the Windows key.
#[tauri::command]
pub fn set_cmd_as_ctrl(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64, on: bool) -> CmdResult<SessionInfo> {
    own_session(&window, session_id)?;
    state.sessions.set_cmd_as_ctrl(session_id, on)
}

/// Controller side: send system shortcuts (Win, Alt+Tab…) to the other computer, or not.
#[tauri::command]
pub fn set_system_keys(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64, on: bool) -> CmdResult<SessionInfo> {
    own_session(&window, session_id)?;
    state.sessions.set_system_keys(session_id, on)
}

#[tauri::command]
pub fn request_keyframe(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64) -> CmdResult<()> {
    own_session(&window, session_id)?;
    state.sessions.request_keyframe(session_id)
}

#[tauri::command]
pub fn send_input(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64, event: InputEvent) -> CmdResult<()> {
    own_session(&window, session_id)?;
    state.sessions.send_input(session_id, event)
}

/// Controller side: ask the host to share another of its monitors.
#[tauri::command]
pub fn select_monitor(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64, monitor_id: String) -> CmdResult<()> {
    own_session(&window, session_id)?;
    state.sessions.select_monitor(session_id, monitor_id)
}

/// Controller side: mute or unmute the other computer's sound here.
#[tauri::command]
pub fn set_audio_muted(state: State<'_, AppState>, window: tauri::WebviewWindow, session_id: u64, muted: bool) -> CmdResult<SessionInfo> {
    own_session(&window, session_id)?;
    state.sessions.set_audio_muted(session_id, muted)
}

#[tauri::command]
pub fn list_requests(state: State<'_, AppState>) -> Vec<RequestInfo> {
    state.sessions.pending()
}

#[tauri::command]
pub fn respond_request(
    state: State<'_, AppState>,
    id: u64,
    accept: bool,
    permissions: Option<Permissions>,
    trust: Option<bool>,
) -> CmdResult<()> {
    let decision = if accept {
        // Fail closed: without an explicit choice the controller may only watch.
        let p = permissions.unwrap_or(Permissions { view: true, mouse: false, keyboard: false, clipboard: false, audio: false, files: false });
        if !p.view {
            return Err("Viewing the screen is required for a session.".into());
        }
        Decision::Accept { permissions: p, trust: trust.unwrap_or(false) }
    } else {
        Decision::Reject("declined by the user".into())
    };
    state.sessions.respond(id, decision)
}

#[tauri::command]
pub fn set_session_permissions(state: State<'_, AppState>, id: u64, permissions: Permissions) -> CmdResult<SessionInfo> {
    if !permissions.view {
        return Err("To stop sharing the screen, disconnect the session.".into());
    }
    state.sessions.set_permissions(id, permissions)
}
