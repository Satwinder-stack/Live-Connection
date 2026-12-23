//! User preferences.
//!
//! Stored as one JSON document so new fields can be added without a migration:
//! unknown fields are ignored and missing fields take their defaults.
//! A setting only appears here once the feature it controls exists.
//! (Phase 1's `serverAddress` was removed when internet access moved to Tailscale, ADR-004;
//! old databases that still contain it load fine because unknown fields are ignored.)

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{Database, Result};

const KEY: &str = "app";

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct Settings {
    pub theme: Theme,
    /// Launch OpenDesk when the user signs in to Windows.
    pub start_with_windows: bool,
    /// Closing the window hides it to the system tray instead of quitting.
    pub minimize_to_tray: bool,
    /// Listen for connection requests from other devices. Every request still needs approval,
    /// except unattended access below.
    pub allow_incoming: bool,
    /// Trusted devices that know the unattended password may connect without someone pressing
    /// Accept. Off by default, and only ever turned on by the owner in Settings → Security
    /// (the general settings update cannot change it).
    pub unattended_enabled: bool,
    /// What an unattended session may do (the owner can still change it during the session).
    pub unattended_permissions: UnattendedPermissions,
}

/// Permissions given to unattended sessions.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", default)]
pub struct UnattendedPermissions {
    pub mouse: bool,
    pub keyboard: bool,
    pub clipboard: bool,
    pub audio: bool,
    pub files: bool,
}

impl Default for UnattendedPermissions {
    fn default() -> Self {
        UnattendedPermissions { mouse: true, keyboard: true, clipboard: true, audio: true, files: false }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: Theme::Dark,
            start_with_windows: false,
            minimize_to_tray: true,
            allow_incoming: true,
            unattended_enabled: false,
            unattended_permissions: UnattendedPermissions::default(),
        }
    }
}

impl Settings {
    pub fn load(db: &Database) -> Result<Settings> {
        let raw: Option<String> = db
            .conn()
            .query_row("SELECT value FROM settings WHERE key = ?1", [KEY], |r| r.get(0))
            .optional()?;
        match raw {
            None => Ok(Settings::default()),
            Some(json) => match serde_json::from_str(&json) {
                Ok(s) => Ok(s),
                Err(e) => {
                    tracing::warn!("settings were unreadable, using defaults: {e}");
                    Ok(Settings::default())
                }
            },
        }
    }

    /// Saves and returns the settings as stored.
    pub fn save(self, db: &Database) -> Result<Settings> {
        let json = serde_json::to_string(&self)?;
        db.conn().execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![KEY, json],
        )?;
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_when_empty() {
        let db = Database::open_in_memory().unwrap();
        assert_eq!(Settings::load(&db).unwrap(), Settings::default());
    }

    #[test]
    fn save_and_load_round_trip() {
        let db = Database::open_in_memory().unwrap();
        let s = Settings {
            theme: Theme::Light,
            start_with_windows: true,
            minimize_to_tray: false,
            allow_incoming: false,
            unattended_enabled: true,
            unattended_permissions: UnattendedPermissions { files: true, ..UnattendedPermissions::default() },
        };
        let saved = s.save(&db).unwrap();
        assert_eq!(Settings::load(&db).unwrap(), saved);
    }

    #[test]
    fn tolerates_unknown_and_missing_fields() {
        let db = Database::open_in_memory().unwrap();
        // Includes the removed Phase 1 field `serverAddress`.
        db.conn()
            .execute(
                "INSERT INTO settings (key, value) VALUES ('app', '{\"theme\":\"light\",\"serverAddress\":\"x.example:1\",\"futureThing\":1}')",
                [],
            )
            .unwrap();
        let s = Settings::load(&db).unwrap();
        assert_eq!(s.theme, Theme::Light);
        assert!(s.minimize_to_tray);
    }
}
