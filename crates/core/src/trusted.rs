//! Devices the owner trusts for unattended access (Phase 5).
//!
//! Trust covers a device ID *and* the key it had when it was trusted: a reinstalled device
//! (new key) is not trusted until the owner trusts it again.

use rusqlite::{OptionalExtension, params};

use crate::{Database, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedDevice {
    pub device_id: String,
    pub public_key: [u8; 32],
    pub label: String,
    pub added_at: i64,
}

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TrustedDevice> {
    let key: Vec<u8> = r.get(1)?;
    let public_key: [u8; 32] = key
        .try_into()
        .map_err(|_| rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Blob, "bad key length".into()))?;
    Ok(TrustedDevice { device_id: r.get(0)?, public_key, label: r.get(2)?, added_at: r.get(3)? })
}

pub fn list(db: &Database) -> Result<Vec<TrustedDevice>> {
    let mut st = db.conn().prepare("SELECT device_id, public_key, label, added_at FROM trusted_devices ORDER BY added_at DESC")?;
    let out = st.query_map([], row)?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(out)
}

pub fn get(db: &Database, device_id: &str) -> Result<Option<TrustedDevice>> {
    Ok(db
        .conn()
        .query_row("SELECT device_id, public_key, label, added_at FROM trusted_devices WHERE device_id = ?1", [device_id], row)
        .optional()?)
}

/// Adds or replaces the entry for `device.device_id`.
pub fn add(db: &Database, device: &TrustedDevice) -> Result<()> {
    db.conn().execute(
        "INSERT INTO trusted_devices (device_id, public_key, label, added_at) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT(device_id) DO UPDATE SET public_key = excluded.public_key, label = excluded.label, added_at = excluded.added_at",
        params![device.device_id, device.public_key.as_slice(), device.label, device.added_at],
    )?;
    Ok(())
}

/// Removes trust; `true` if the device was trusted.
pub fn revoke(db: &Database, device_id: &str) -> Result<bool> {
    Ok(db.conn().execute("DELETE FROM trusted_devices WHERE device_id = ?1", [device_id])? > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_list_replace_revoke() {
        let db = Database::open_in_memory().unwrap();
        assert!(list(&db).unwrap().is_empty());
        let d = TrustedDevice { device_id: "123456789".into(), public_key: [7; 32], label: "Laptop".into(), added_at: 5 };
        add(&db, &d).unwrap();
        assert_eq!(get(&db, "123456789").unwrap(), Some(d.clone()));
        // Re-trusting after a reinstall replaces the key.
        let d2 = TrustedDevice { public_key: [8; 32], added_at: 6, ..d };
        add(&db, &d2).unwrap();
        assert_eq!(list(&db).unwrap(), vec![d2]);
        assert!(revoke(&db, "123456789").unwrap());
        assert!(!revoke(&db, "123456789").unwrap());
        assert_eq!(get(&db, "123456789").unwrap(), None);
    }
}
