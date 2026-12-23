use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};

use opendesk_core::{Database, DeviceIdentity, Settings, history};

use crate::session::Sessions;
use crate::session::lan::Lan;

pub struct AppState {
    db: Mutex<Database>,
    settings: RwLock<Settings>,
    pub identity: Arc<DeviceIdentity>,
    pub data_dir: PathBuf,
    /// Shown to the other side in connection requests (the Windows computer name).
    pub device_name: String,
    pub version: String,
    pub sessions: Sessions,
    lan: OnceLock<Arc<Lan>>,
    pub unattended: crate::unattended::Unattended,
}

impl AppState {
    pub fn init(data_dir: &Path, version: String) -> Result<Self, Box<dyn std::error::Error>> {
        let db = Database::open(&data_dir.join("opendesk.db"))?;

        let secrets = crate::secrets::store();

        let identity = DeviceIdentity::load_or_create(&db, &secrets)?;
        let settings = Settings::load(&db)?;
        let closed = history::close_dangling(&db)?;
        if closed > 0 {
            tracing::warn!(closed, "closed sessions left open by a previous crash");
        }
        let device_name = computer_name();

        Ok(AppState {
            db: Mutex::new(db),
            settings: RwLock::new(settings),
            identity: Arc::new(identity),
            data_dir: data_dir.to_path_buf(),
            device_name,
            version,
            sessions: Sessions::default(),
            lan: OnceLock::new(),
            unattended: Default::default(),
        })
    }

    pub fn db(&self) -> MutexGuard<'_, Database> {
        // A panic while holding the lock cannot leave SQLite inconsistent (each statement is atomic),
        // so recover from poisoning rather than taking the app down.
        self.db.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn db_mutex(&self) -> &Mutex<Database> {
        &self.db
    }

    /// Saves settings to the database and makes them current.
    pub fn save_settings(&self, s: Settings) -> opendesk_core::Result<Settings> {
        let saved = s.save(&self.db())?;
        self.set_settings(saved.clone());
        Ok(saved)
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().unwrap_or_else(|p| p.into_inner()).clone()
    }

    pub fn set_settings(&self, s: Settings) {
        *self.settings.write().unwrap_or_else(|p| p.into_inner()) = s;
    }

    pub fn lan(&self) -> Option<Arc<Lan>> {
        self.lan.get().cloned()
    }

    pub fn set_lan(&self, lan: Arc<Lan>) {
        let _ = self.lan.set(lan);
    }

    pub fn reconcile_autostart(&self, enabled: bool) {
        let mut s = self.settings();
        if s.start_with_windows != enabled {
            s.start_with_windows = enabled;
            match s.save(&self.db()) {
                Ok(saved) => self.set_settings(saved),
                Err(e) => tracing::warn!("could not reconcile autostart setting: {e}"),
            }
        }
    }
}

/// The name people see for this computer (Windows: COMPUTERNAME; macOS: the Sharing name).
fn computer_name() -> String {
    #[cfg(windows)]
    let name = std::env::var("COMPUTERNAME").ok();
    #[cfg(target_os = "macos")]
    let name = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| String::from_utf8(o.stdout).ok());
    #[cfg(not(any(windows, target_os = "macos")))]
    let name: Option<String> = None;
    name.map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| if cfg!(target_os = "macos") { "Mac" } else { "Windows PC" }.into())
}
