//! Local SQLite database.
//!
//! Schema changes are applied as numbered migrations tracked with
//! `PRAGMA user_version`. Never edit a migration that has shipped; append a new one.

use std::path::Path;

use rusqlite::Connection;

use crate::Result;

/// Ordered list of migrations. Index `i` upgrades the schema from version `i` to `i + 1`.
const MIGRATIONS: &[&str] = &[
    // v1 — Phase 1 foundation.
    r#"
    CREATE TABLE identity (
        singleton   INTEGER PRIMARY KEY CHECK (singleton = 1),
        device_id   TEXT    NOT NULL,
        uuid        TEXT    NOT NULL,
        public_key  BLOB    NOT NULL,
        created_at  INTEGER NOT NULL
    );

    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    );

    CREATE TABLE devices (
        id                INTEGER PRIMARY KEY,
        device_id         TEXT    NOT NULL UNIQUE,
        name              TEXT    NOT NULL,
        favorite          INTEGER NOT NULL DEFAULT 0,
        trusted           INTEGER NOT NULL DEFAULT 0,
        created_at        INTEGER NOT NULL,
        last_connected_at INTEGER
    );

    CREATE TABLE history (
        id                INTEGER PRIMARY KEY,
        device_id         TEXT    NOT NULL,
        device_name       TEXT,
        direction         TEXT    NOT NULL CHECK (direction IN ('outgoing', 'incoming')),
        started_at        INTEGER NOT NULL,
        ended_at          INTEGER,
        status            TEXT    NOT NULL,
        bytes_transferred INTEGER NOT NULL DEFAULT 0
    );

    CREATE INDEX history_started_at ON history (started_at DESC);
    "#,
    // v2 — Phase 2: public keys of devices we have had sessions with (trust on first use).
    r#"
    CREATE TABLE known_keys (
        device_id   TEXT    PRIMARY KEY,
        public_key  BLOB    NOT NULL,
        first_seen  INTEGER NOT NULL,
        last_seen   INTEGER NOT NULL
    );
    "#,
    // v3 — Phase 5: devices the owner trusts for unattended access (ID and key at the time).
    r#"
    CREATE TABLE trusted_devices (
        device_id   TEXT    PRIMARY KEY,
        public_key  BLOB    NOT NULL,
        label       TEXT    NOT NULL,
        added_at    INTEGER NOT NULL
    );
    "#,
];

/// Handle to the local database. Not `Sync`: wrap it in a `Mutex` to share it.
pub struct Database {
    conn: Connection,
}

impl Database {
    /// Opens (creating if needed) the database file and applies pending migrations.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| {
                crate::Error::invalid(format!("cannot create data folder {}: {e}", parent.display()))
            })?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        Self::init(conn)
    }

    /// In-memory database, used by tests.
    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut db = Database { conn };
        db.migrate()?;
        Ok(db)
    }

    fn migrate(&mut self) -> Result<()> {
        let current: usize =
            self.conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))? as usize;
        if current > MIGRATIONS.len() {
            return Err(crate::Error::invalid(format!(
                "the local database (version {current}) was created by a newer Connected; please update the app"
            )));
        }
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(current) {
            let tx = self.conn.transaction()?;
            tx.execute_batch(sql)?;
            tx.pragma_update(None, "user_version", (i + 1) as i64)?;
            tx.commit()?;
            tracing::info!(version = i + 1, "applied database migration");
        }
        Ok(())
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    pub fn schema_version(&self) -> Result<i64> {
        Ok(self.conn.query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_apply_and_are_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("opendesk.db");
        let db = Database::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
        drop(db);
        // Re-opening must not re-run migrations.
        let db = Database::open(&path).unwrap();
        assert_eq!(db.schema_version().unwrap(), MIGRATIONS.len() as i64);
    }

    #[test]
    fn refuses_database_from_newer_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opendesk.db");
        drop(Database::open(&path).unwrap());
        let conn = Connection::open(&path).unwrap();
        conn.pragma_update(None, "user_version", 999).unwrap();
        drop(conn);
        assert!(Database::open(&path).is_err());
    }
}
