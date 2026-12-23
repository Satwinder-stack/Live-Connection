//! Security notifications (Phase 5): Windows toasts for events the owner must know about even
//! when Connected's window is hidden. Plain text only; peer-supplied names are sanitized.

use std::path::Path;

/// Registers Connected's toast identity for this user (with its icon), once per start.
pub fn register(data_dir: &Path) {
    let icon = data_dir.join("notify-icon.png");
    let dir = data_dir.to_path_buf();
    std::thread::spawn(move || {
        let _ = std::fs::create_dir_all(&dir);
        let icon = std::fs::write(&icon, include_bytes!("../icons/128x128.png")).ok().map(|()| icon);
        if let Err(e) = opendesk_notify::register_app_id(opendesk_notify::AUMID, "Connected", icon.as_deref()) {
            tracing::warn!("notifications unavailable: {e}");
        }
    });
}

/// Shows a toast without blocking the caller. Failures are logged (Focus Assist may hide it,
/// which is the user's choice).
pub fn show(title: impl Into<String>, body: impl Into<String>) {
    let (title, body) = (title.into(), body.into());
    // Debug builds only: automated tests set this so no pop-ups appear on the tester's screen.
    if cfg!(debug_assertions) && std::env::var_os("OPENDESK_NO_TOASTS").is_some() {
        tracing::info!(%title, "notification suppressed (test run)");
        return;
    }
    std::thread::spawn(move || {
        if let Err(e) = opendesk_notify::notify(&title, &body) {
            tracing::info!("notification not shown: {e}");
        }
    });
}
