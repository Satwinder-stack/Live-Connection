//! App windows: main, per-session viewer windows, and the host's "being controlled" indicator.

use tauri::{AppHandle, LogicalSize, Manager, PhysicalPosition, UserAttentionType, WebviewUrl, WebviewWindowBuilder};

use crate::session::SessionInfo;
use crate::state::AppState;

pub const INDICATOR: &str = "indicator";

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

pub fn request_attention(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.request_user_attention(Some(UserAttentionType::Critical));
    }
}

pub fn session_label(id: u64) -> String {
    format!("session-{id}")
}

pub fn session_id_from_label(label: &str) -> Option<u64> {
    label.strip_prefix("session-")?.parse().ok()
}

pub fn open_session_window(app: &AppHandle, info: &SessionInfo) {
    let url = WebviewUrl::App(format!("index.html#/session/{}", info.id).into());
    let title = format!("{} ({}) — Connected", info.peer_name, info.peer_device_id_formatted);
    let res = WebviewWindowBuilder::new(app, session_label(info.id), url)
        .title(title)
        .inner_size(1280.0, 780.0)
        .min_inner_size(640.0, 420.0)
        .center()
        .build();
    if let Err(e) = res {
        tracing::error!("could not open session window: {e}");
    }
}

pub fn focus_session_window(app: &AppHandle, id: u64) -> bool {
    match app.get_webview_window(&session_label(id)) {
        Some(w) => {
            let _ = w.unminimize();
            let _ = w.set_focus();
            true
        }
        None => false,
    }
}

/// Shows, resizes, moves or removes the always-on-top bar that tells the local user their
/// computer is being controlled. It exists exactly while at least one host session is active,
/// and sits at the top centre of the monitor being shared (the newest session's, if several),
/// so it is in front of the user's eyes and in the controller's view. Call it again whenever
/// a session starts, ends or switches monitor. Returns false if the bar is needed but could
/// not be shown: the caller must then end the session, because nobody may be controlled
/// without a visible notice.
pub fn refresh_indicator(app: &AppHandle) -> bool {
    let hosts: Vec<SessionInfo> = app
        .state::<AppState>()
        .sessions
        .list()
        .into_iter()
        .filter(|s| s.role == opendesk_proto::Role::Host)
        .collect();
    let existing = app.get_webview_window(INDICATOR);
    if hosts.is_empty() {
        if let Some(w) = existing {
            let _ = w.destroy();
        }
        return true;
    }
    // `list()` is sorted by id, so the last one is the newest session.
    let shared = hosts.last().and_then(|s| s.monitor.clone());
    let size = LogicalSize::new(640.0, 52.0 + 44.0 * (hosts.len() as f64 - 1.0));
    let w = match existing {
        Some(w) => {
            let _ = w.set_size(size);
            let _ = w.show();
            w
        }
        None => {
            let built = WebviewWindowBuilder::new(app, INDICATOR, WebviewUrl::App("index.html#/indicator".into()))
                .title("Connected — your computer is being controlled")
                .inner_size(size.width, size.height)
                .resizable(false)
                .decorations(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .focused(false)
                .build();
            match built {
                Ok(w) => w,
                Err(e) => {
                    tracing::error!("could not show the session indicator: {e}");
                    return false;
                }
            }
        }
    };
    place_indicator(&w, shared.as_deref());
    true
}

/// Moves the bar to the top centre of the monitor named `device` (a Windows device name such
/// as `\\.\DISPLAY2`, which is what Tauri's `Monitor::name` returns on Windows), or of the
/// primary monitor if that one is unknown or gone.
fn place_indicator(w: &tauri::WebviewWindow, device: Option<&str>) {
    let target = device
        .and_then(|d| w.available_monitors().ok()?.into_iter().find(|m| m.name().is_some_and(|n| n.eq_ignore_ascii_case(d))))
        .or_else(|| w.primary_monitor().ok().flatten());
    let (Some(m), Ok(scale_now)) = (target, w.scale_factor()) else {
        return;
    };
    // The bar's logical size is fixed; its physical width depends on the target monitor's
    // scale, not the one it is on now.
    let outer_width = w.outer_size().map(|s| f64::from(s.width) / scale_now * m.scale_factor()).unwrap_or(640.0);
    let x = m.position().x + (f64::from(m.size().width) - outer_width).max(0.0) as i32 / 2;
    let y = m.position().y + (10.0 * m.scale_factor()) as i32;
    let _ = w.set_position(PhysicalPosition::new(x, y));
}
