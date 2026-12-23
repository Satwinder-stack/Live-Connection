//! Public keys of devices this one has had sessions with ("trust on first use").
//!
//! The first successful session with a device pins its key. If a later connection presents a
//! different key for the same device ID, something is wrong (reinstalled device, or an
//! impostor), and the user is warned. From Phase 3 the signaling server also vouches for keys.

use rusqlite::{OptionalExtension, params};

use crate::{Database, DeviceId, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStatus {
    /// Never seen this device before.
    New,
    /// Same key as last time.
    Match,
    /// A different key than the one pinned.
    Changed,
}

pub fn check(db: &Database, device_id: DeviceId, public_key: &[u8; 32]) -> Result<KeyStatus> {
    let stored: Option<Vec<u8>> = db
        .conn()
        .query_row("SELECT public_key FROM known_keys WHERE device_id = ?1", [device_id.to_string()], |r| r.get(0))
        .optional()?;
    Ok(match stored {
        None => KeyStatus::New,
        Some(k) if k.as_slice() == public_key.as_slice() => KeyStatus::Match,
        Some(_) => KeyStatus::Changed,
    })
}

/// Pins (or re-pins) the key and updates `last_seen`.
pub fn pin(db: &Database, device_id: DeviceId, public_key: &[u8; 32]) -> Result<()> {
    let now = crate::time::now_ms();
    db.conn().execute(
        "INSERT INTO known_keys (device_id, public_key, first_seen, last_seen) VALUES (?1, ?2, ?3, ?3)
         ON CONFLICT(device_id) DO UPDATE SET
           first_seen = CASE WHEN public_key = excluded.public_key THEN first_seen ELSE excluded.first_seen END,
           public_key = excluded.public_key,
           last_seen = excluded.last_seen",
        params![device_id.to_string(), public_key.as_slice(), now],
    )?;
    Ok(())
}

pub fn forget(db: &Database, device_id: DeviceId) -> Result<()> {
    db.conn().execute("DELETE FROM known_keys WHERE device_id = ?1", [device_id.to_string()])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trust_on_first_use() {
        let db = Database::open_in_memory().unwrap();
        let id = DeviceId::parse("123456789").unwrap();
        let (a, b) = ([1u8; 32], [2u8; 32]);
        assert_eq!(check(&db, id, &a).unwrap(), KeyStatus::New);
        pin(&db, id, &a).unwrap();
        assert_eq!(check(&db, id, &a).unwrap(), KeyStatus::Match);
        assert_eq!(check(&db, id, &b).unwrap(), KeyStatus::Changed);
        forget(&db, id).unwrap();
        assert_eq!(check(&db, id, &b).unwrap(), KeyStatus::New);
        pin(&db, id, &b).unwrap();
        pin(&db, id, &b).unwrap();
        assert_eq!(check(&db, id, &b).unwrap(), KeyStatus::Match);
    }
}
