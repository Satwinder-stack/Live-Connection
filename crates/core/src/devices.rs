//! Saved devices and favorites.

use rusqlite::{ErrorCode, params};
use serde::Serialize;

use crate::{Database, DeviceId, Error, Result};

const MAX_NAME_CHARS: usize = 64;

#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SavedDevice {
    pub id: i64,
    pub device_id: String,
    pub device_id_formatted: String,
    pub name: String,
    pub favorite: bool,
    pub trusted: bool,
    pub created_at: i64,
    pub last_connected_at: Option<i64>,
}

fn clean_name(name: &str) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(Error::invalid("Enter a name for the device."));
    }
    if name.chars().count() > MAX_NAME_CHARS {
        return Err(Error::invalid(format!("Device names can be at most {MAX_NAME_CHARS} characters.")));
    }
    if name.chars().any(char::is_control) {
        return Err(Error::invalid("Device names cannot contain control characters."));
    }
    Ok(name.to_owned())
}

fn row_to_device(r: &rusqlite::Row<'_>) -> rusqlite::Result<SavedDevice> {
    let device_id: String = r.get(1)?;
    let formatted = DeviceId::parse(&device_id).map(|d| d.formatted()).unwrap_or_else(|_| device_id.clone());
    Ok(SavedDevice {
        id: r.get(0)?,
        device_id,
        device_id_formatted: formatted,
        name: r.get(2)?,
        favorite: r.get(3)?,
        trusted: r.get(4)?,
        created_at: r.get(5)?,
        last_connected_at: r.get(6)?,
    })
}

const SELECT: &str =
    "SELECT id, device_id, name, favorite, trusted, created_at, last_connected_at FROM devices";

/// All saved devices: favorites first, then by name.
pub fn list(db: &Database) -> Result<Vec<SavedDevice>> {
    let mut stmt = db
        .conn()
        .prepare(&format!("{SELECT} ORDER BY favorite DESC, name COLLATE NOCASE, id"))?;
    let rows = stmt.query_map([], row_to_device)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn get(db: &Database, id: i64) -> Result<SavedDevice> {
    db.conn()
        .query_row(&format!("{SELECT} WHERE id = ?1"), [id], row_to_device)
        .map_err(|e| match e {
            rusqlite::Error::QueryReturnedNoRows => Error::NotFound,
            e => e.into(),
        })
}

pub fn add(db: &Database, device_id: DeviceId, name: &str, favorite: bool) -> Result<SavedDevice> {
    let name = clean_name(name)?;
    let res = db.conn().execute(
        "INSERT INTO devices (device_id, name, favorite, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![device_id.to_string(), name, favorite, crate::time::now_ms()],
    );
    match res {
        Ok(_) => get(db, db.conn().last_insert_rowid()),
        Err(rusqlite::Error::SqliteFailure(e, _)) if e.code == ErrorCode::ConstraintViolation => {
            Err(Error::invalid(format!("Device {} is already saved.", device_id.formatted())))
        }
        Err(e) => Err(e.into()),
    }
}

fn expect_changed(n: usize) -> Result<()> {
    if n == 0 { Err(Error::NotFound) } else { Ok(()) }
}

pub fn rename(db: &Database, id: i64, name: &str) -> Result<SavedDevice> {
    let name = clean_name(name)?;
    expect_changed(db.conn().execute("UPDATE devices SET name = ?1 WHERE id = ?2", params![name, id])?)?;
    get(db, id)
}

pub fn set_favorite(db: &Database, id: i64, favorite: bool) -> Result<SavedDevice> {
    expect_changed(db.conn().execute("UPDATE devices SET favorite = ?1 WHERE id = ?2", params![favorite, id])?)?;
    get(db, id)
}

pub fn remove(db: &Database, id: i64) -> Result<()> {
    expect_changed(db.conn().execute("DELETE FROM devices WHERE id = ?1", [id])?)
}

pub fn find_by_device_id(db: &Database, device_id: DeviceId) -> Result<Option<SavedDevice>> {
    match db.conn().query_row(&format!("{SELECT} WHERE device_id = ?1"), [device_id.to_string()], row_to_device) {
        Ok(d) => Ok(Some(d)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Records that a session with this device just started (no-op if it is not saved).
pub fn touch_connected(db: &Database, device_id: DeviceId) -> Result<()> {
    db.conn().execute(
        "UPDATE devices SET last_connected_at = ?1 WHERE device_id = ?2",
        params![crate::time::now_ms(), device_id.to_string()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(s: &str) -> DeviceId {
        DeviceId::parse(s).unwrap()
    }

    #[test]
    fn crud() {
        let db = Database::open_in_memory().unwrap();
        let a = add(&db, id("111222333"), "  Office PC ", false).unwrap();
        assert_eq!(a.name, "Office PC");
        assert_eq!(a.device_id_formatted, "111 222 333");

        let b = add(&db, id("444555666"), "alpha laptop", false).unwrap();
        assert_eq!(list(&db).unwrap().iter().map(|d| d.id).collect::<Vec<_>>(), vec![b.id, a.id]);

        set_favorite(&db, a.id, true).unwrap();
        assert_eq!(list(&db).unwrap()[0].id, a.id, "favorites sort first");

        assert_eq!(rename(&db, b.id, "Laptop").unwrap().name, "Laptop");

        remove(&db, a.id).unwrap();
        assert!(matches!(remove(&db, a.id), Err(Error::NotFound)));
        assert_eq!(list(&db).unwrap().len(), 1);
    }

    #[test]
    fn rejects_duplicates_and_bad_names() {
        let db = Database::open_in_memory().unwrap();
        add(&db, id("111222333"), "PC", false).unwrap();
        assert!(add(&db, id("111222333"), "Again", false).is_err());
        assert!(add(&db, id("999888777"), "   ", false).is_err());
        assert!(add(&db, id("999888777"), &"x".repeat(65), false).is_err());
        assert!(add(&db, id("999888777"), "bad\nname", false).is_err());
        assert!(matches!(rename(&db, 12345, "x"), Err(Error::NotFound)));
    }
}
