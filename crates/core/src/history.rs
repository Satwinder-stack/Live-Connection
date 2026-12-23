//! Connection history.
//!
//! Records who was connected, when, for how long and how it ended. It never
//! stores passwords, screen contents, clipboard data or file names.
//! Sessions start writing here in Phase 2.

use rusqlite::params;
use serde::{Deserialize, Serialize};

use crate::{Database, DeviceId, Error, Result};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// This device controlled another one.
    Outgoing,
    /// Another device connected to this one.
    Incoming,
}

impl Direction {
    fn as_str(self) -> &'static str {
        match self {
            Direction::Outgoing => "outgoing",
            Direction::Incoming => "incoming",
        }
    }
}

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HistoryEntry {
    pub id: i64,
    pub device_id: String,
    pub device_id_formatted: String,
    pub device_name: Option<String>,
    pub direction: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub duration_secs: Option<i64>,
    /// `active`, `ended`, `rejected`, `failed`.
    pub status: String,
    pub bytes_transferred: i64,
}

pub fn list(db: &Database, limit: u32) -> Result<Vec<HistoryEntry>> {
    let mut stmt = db.conn().prepare(
        "SELECT id, device_id, device_name, direction, started_at, ended_at, status, bytes_transferred
         FROM history ORDER BY started_at DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit], |r| {
        let device_id: String = r.get(1)?;
        let started_at: i64 = r.get(4)?;
        let ended_at: Option<i64> = r.get(5)?;
        Ok(HistoryEntry {
            id: r.get(0)?,
            device_id_formatted: DeviceId::parse(&device_id)
                .map(|d| d.formatted())
                .unwrap_or_else(|_| device_id.clone()),
            device_id,
            device_name: r.get(2)?,
            direction: r.get(3)?,
            started_at,
            ended_at,
            duration_secs: ended_at.map(|e| ((e - started_at).max(0)) / 1000),
            status: r.get(6)?,
            bytes_transferred: r.get(7)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Records the start of a session and returns its history row id.
pub fn record_start(db: &Database, device_id: DeviceId, device_name: Option<&str>, direction: Direction) -> Result<i64> {
    db.conn().execute(
        "INSERT INTO history (device_id, device_name, direction, started_at, status) VALUES (?1, ?2, ?3, ?4, 'active')",
        params![device_id.to_string(), device_name, direction.as_str(), crate::time::now_ms()],
    )?;
    Ok(db.conn().last_insert_rowid())
}

/// Marks a session as finished with the given status (`ended`, `rejected`, `failed`).
pub fn record_end(db: &Database, id: i64, status: &str, bytes_transferred: i64) -> Result<()> {
    if !matches!(status, "ended" | "rejected" | "failed") {
        return Err(Error::invalid("invalid history status"));
    }
    let n = db.conn().execute(
        "UPDATE history SET ended_at = ?1, status = ?2, bytes_transferred = ?3 WHERE id = ?4",
        params![crate::time::now_ms(), status, bytes_transferred, id],
    )?;
    if n == 0 { Err(Error::NotFound) } else { Ok(()) }
}

/// On startup, sessions left `active` by a crash are closed as `failed`.
pub fn close_dangling(db: &Database) -> Result<usize> {
    Ok(db.conn().execute(
        "UPDATE history SET status = 'failed', ended_at = COALESCE(ended_at, started_at) WHERE status = 'active'",
        [],
    )?)
}

pub fn remove(db: &Database, id: i64) -> Result<()> {
    let n = db.conn().execute("DELETE FROM history WHERE id = ?1", [id])?;
    if n == 0 { Err(Error::NotFound) } else { Ok(()) }
}

pub fn clear(db: &Database) -> Result<usize> {
    Ok(db.conn().execute("DELETE FROM history", [])?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lifecycle() {
        let db = Database::open_in_memory().unwrap();
        let dev = DeviceId::parse("123456789").unwrap();
        let a = record_start(&db, dev, Some("Office"), Direction::Outgoing).unwrap();
        let b = record_start(&db, dev, None, Direction::Incoming).unwrap();

        let rows = list(&db, 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r.status == "active" && r.duration_secs.is_none()));

        record_end(&db, a, "ended", 2048).unwrap();
        assert!(record_end(&db, a, "bogus", 0).is_err());
        let ended = list(&db, 10).unwrap().into_iter().find(|r| r.id == a).unwrap();
        assert_eq!(ended.status, "ended");
        assert_eq!(ended.bytes_transferred, 2048);
        assert!(ended.duration_secs.is_some());

        assert_eq!(close_dangling(&db).unwrap(), 1);
        let failed = list(&db, 10).unwrap().into_iter().find(|r| r.id == b).unwrap();
        assert_eq!(failed.status, "failed");

        remove(&db, a).unwrap();
        assert_eq!(list(&db, 10).unwrap().len(), 1);
        assert_eq!(clear(&db).unwrap(), 1);
        assert!(list(&db, 10).unwrap().is_empty());
    }
}
