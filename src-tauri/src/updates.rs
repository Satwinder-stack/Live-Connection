//! Automatic update checks against GitHub Releases (tauri-plugin-updater).
//!
//! Rules:
//! - Checks are quiet (at startup, then every 24 h) and only tell the user an update exists.
//! - Nothing is downloaded or installed until the user clicks "Install", and never while
//!   a session is active (checked again after downloading, right before installing).
//! - The installer package is verified against the public key in `tauri.conf.json`
//!   by the plugin before it is run.
//! - While the release key or the endpoint are still placeholders, updates count as
//!   "not configured": no network check is made and the UI hides itself.
//! - The unattended agent started by the Windows service never checks or updates.

use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::state::AppState;

const CHECK_EVERY: Duration = Duration::from_secs(24 * 60 * 60);
/// Give the app time to settle before the first check.
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(20);
pub const STATUS_EVENT: &str = "update-status";

#[derive(Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct UpdateStatus {
    /// False while the release key/endpoint in tauri.conf.json are placeholders.
    pub configured: bool,
    /// A check is running.
    pub checking: bool,
    /// Version offered by the latest release, when newer than this build.
    pub available: Option<String>,
    pub notes: Option<String>,
    /// Download progress 0–100 while installing.
    pub installing: Option<u8>,
    /// Last check time, Unix seconds.
    pub last_checked: Option<i64>,
    /// Last error, in words for the user.
    pub error: Option<String>,
}

#[derive(Default)]
pub struct Updates {
    status: Mutex<UpdateStatus>,
    pending: Mutex<Option<Update>>,
    /// Serialises checks and installs.
    busy: tokio::sync::Mutex<()>,
}

impl Updates {
    pub fn status(&self) -> UpdateStatus {
        self.status.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn change(&self, app: &AppHandle, f: impl FnOnce(&mut UpdateStatus)) {
        let snapshot = {
            let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
            f(&mut s);
            s.clone()
        };
        let _ = app.emit(STATUS_EVENT, snapshot);
    }

    fn set_pending(&self, u: Option<Update>) {
        *self.pending.lock().unwrap_or_else(|e| e.into_inner()) = u;
    }

    fn pending(&self) -> Option<Update> {
        self.pending.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// True when tauri.conf.json carries a real release key and endpoint.
pub fn configured(app: &AppHandle) -> bool {
    app.config().plugins.0.get("updater").is_some_and(configured_from)
}

fn configured_from(cfg: &serde_json::Value) -> bool {
    let pubkey = cfg.get("pubkey").and_then(|v| v.as_str()).unwrap_or("");
    let endpoints: Vec<&str> = cfg
        .get("endpoints")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|e| e.as_str()).collect())
        .unwrap_or_default();
    !pubkey.trim().is_empty()
        && !pubkey.starts_with("REPLACE_")
        && !endpoints.is_empty()
        && endpoints.iter().all(|e| !e.contains("OWNER/REPO") && e.starts_with("https://"))
}

/// Starts the quiet background checks. Not called in the unattended agent.
pub fn start(app: &AppHandle) {
    let updates = Updates::default();
    let is_configured = configured(app);
    updates.status.lock().unwrap_or_else(|e| e.into_inner()).configured = is_configured;
    app.manage(updates);
    if !is_configured {
        tracing::info!("updates not configured (placeholder release key or endpoint); no checks");
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        loop {
            let _ = check(&app).await;
            tokio::time::sleep(CHECK_EVERY).await;
        }
    });
}

/// The background copy started by the Windows service for unattended access never updates
/// itself; the copy the user runs does.
const AGENT: &str = "This background copy of Connected does not install updates.";

/// Asks the release endpoint for a newer version. Downloads nothing.
async fn check(app: &AppHandle) -> Result<UpdateStatus, String> {
    if crate::is_unattended_agent() {
        return Err(AGENT.into());
    }
    let updates = app.state::<Updates>();
    if !updates.status().configured {
        return Err("Updates are not set up for this build".into());
    }
    let Ok(_guard) = updates.busy.try_lock() else {
        return Ok(updates.status());
    };
    updates.change(app, |s| {
        s.checking = true;
        s.error = None;
    });
    let result = match app.updater() {
        Ok(u) => u.check().await.map_err(|e| e.to_string()),
        Err(e) => Err(e.to_string()),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .ok();
    match result {
        Ok(found) => {
            let (version, notes) = match &found {
                Some(u) => (Some(u.version.clone()), u.body.clone()),
                None => (None, None),
            };
            match &version {
                Some(v) => tracing::info!(version = %v, "update available"),
                None => tracing::info!("no update available"),
            }
            updates.set_pending(found);
            updates.change(app, |s| {
                s.checking = false;
                s.available = version;
                s.notes = notes;
                s.last_checked = now;
            });
            Ok(updates.status())
        }
        Err(e) => {
            tracing::warn!("update check failed: {e}");
            updates.change(app, |s| {
                s.checking = false;
                s.last_checked = now;
                s.error = Some("Could not check for updates. Check the internet connection.".into());
            });
            Err("Could not check for updates. Check the internet connection.".into())
        }
    }
}

fn sessions_active(app: &AppHandle) -> bool {
    app.try_state::<AppState>().is_some_and(|st| !st.sessions.list().is_empty())
}

const BUSY: &str = "Finish or disconnect the remote session first, then install the update.";

#[tauri::command]
pub fn get_update_status(updates: State<'_, Updates>) -> UpdateStatus {
    updates.status()
}

#[tauri::command]
pub async fn check_for_update(app: AppHandle) -> Result<UpdateStatus, String> {
    check(&app).await
}

/// Downloads, verifies and runs the installer for the update found by the last check.
/// The installer closes Connected and reopens it when done.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    if crate::is_unattended_agent() {
        return Err(AGENT.into());
    }
    let updates = app.state::<Updates>();
    if sessions_active(&app) {
        return Err(BUSY.into());
    }
    let Some(update) = updates.pending() else {
        return Err("No update to install. Check for updates first.".into());
    };
    let Ok(_guard) = updates.busy.try_lock() else {
        return Err("An update check is already running.".into());
    };
    tracing::info!(version = %update.version, "downloading update (user clicked install)");
    updates.change(&app, |s| {
        s.installing = Some(0);
        s.error = None;
    });

    let progress_app = app.clone();
    let mut done: u64 = 0;
    let mut last_pct = 0u8;
    let bytes = update
        .download(
            move |chunk, total| {
                done += chunk as u64;
                if let Some(total) = total.filter(|t| *t > 0) {
                    let pct = ((done * 100) / total).min(100) as u8;
                    if pct != last_pct {
                        last_pct = pct;
                        progress_app.state::<Updates>().change(&progress_app, |s| s.installing = Some(pct));
                    }
                }
            },
            || {},
        )
        .await;
    let bytes = match bytes {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!("update download failed: {e}");
            let msg = "The update could not be downloaded or its signature did not match.".to_string();
            updates.change(&app, |s| {
                s.installing = None;
                s.error = Some(msg.clone());
            });
            return Err(msg);
        }
    };
    // Someone may have connected while it downloaded.
    if sessions_active(&app) {
        updates.change(&app, |s| s.installing = None);
        return Err(BUSY.into());
    }
    tracing::info!(version = %update.version, "installing update; Connected will restart");
    if let Some(st) = app.try_state::<AppState>() {
        st.sessions.end_all("Connected is updating");
    }
    // On Windows this starts the installer and exits the app; the installer restarts it.
    if let Err(e) = update.install(bytes) {
        tracing::warn!("update install failed: {e}");
        let msg = "The update could not be installed.".to_string();
        updates.change(&app, |s| {
            s.installing = None;
            s.error = Some(msg.clone());
        });
        return Err(msg);
    }
    app.restart();
}

#[cfg(test)]
mod tests {
    use super::configured_from;
    use serde_json::json;

    #[test]
    fn placeholders_mean_not_configured() {
        let shipped: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("tauri.conf.json parses");
        // Whatever the release state, the check must agree with the placeholder rule.
        let cfg = &shipped["plugins"]["updater"];
        let placeholder = cfg["pubkey"].as_str().unwrap_or("").starts_with("REPLACE_")
            || cfg["endpoints"].to_string().contains("OWNER/REPO");
        assert_eq!(configured_from(cfg), !placeholder);

        let url = "https://github.com/a/b/releases/latest/download/latest.json";
        assert!(!configured_from(&json!({"pubkey": "REPLACE_WITH_KEY", "endpoints": [url]})));
        assert!(!configured_from(&json!({"pubkey": "dW50cnVzdGVk", "endpoints": [
            "https://github.com/OWNER/REPO/releases/latest/download/latest.json"]})));
        assert!(!configured_from(&json!({"pubkey": "", "endpoints": [url]})));
        assert!(!configured_from(&json!({"pubkey": "dW50cnVzdGVk", "endpoints": []})));
        assert!(!configured_from(&json!({"pubkey": "dW50cnVzdGVk", "endpoints": ["http://example.com/l.json"]})));
        assert!(configured_from(&json!({"pubkey": "dW50cnVzdGVk", "endpoints": [url]})));
    }
}
