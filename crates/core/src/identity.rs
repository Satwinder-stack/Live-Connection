//! Persistent device identity.
//!
//! Each installation has:
//! * a 9-digit **device ID** people type to connect (e.g. `847 291 563`),
//! * a random **UUID** used internally,
//! * an **Ed25519 key pair**. The public key is stored in SQLite; the private key
//!   is stored only in OS secret storage. In Phase 3 the signaling server binds the
//!   device ID to the public key, which is what makes sessions end-to-end verifiable.
//!
//! The identity is created once and reused on every launch.

use std::fmt;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use rusqlite::{OptionalExtension, params};
use serde::Serialize;
use uuid::Uuid;
use zeroize::Zeroize;

use crate::secrets::SecretStore;
use crate::{Database, Error, Result};

const MIN_ID: u32 = 100_000_000;
const ID_SPAN: u32 = 900_000_000;

/// A 9-digit device ID. The first digit is never zero.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct DeviceId(u32);

impl DeviceId {
    /// Parses user input. Spaces and dashes are ignored, so `847 291 563`,
    /// `847-291-563` and `847291563` are all accepted.
    pub fn parse(input: &str) -> Result<Self> {
        let digits: String = input.chars().filter(|c| !matches!(c, ' ' | '-' | '\u{a0}')).collect();
        if digits.is_empty() {
            return Err(Error::invalid("Enter a device ID."));
        }
        if !digits.chars().all(|c| c.is_ascii_digit()) {
            return Err(Error::invalid("A device ID contains only digits."));
        }
        if digits.len() != 9 {
            return Err(Error::invalid("A device ID has exactly 9 digits."));
        }
        let n: u32 = digits.parse().map_err(|_| Error::invalid("Invalid device ID."))?;
        if n < MIN_ID {
            return Err(Error::invalid("A device ID cannot start with 0."));
        }
        Ok(DeviceId(n))
    }

    /// Uniformly random ID from the OS CSPRNG.
    pub fn random() -> Result<Self> {
        // Rejection sampling avoids modulo bias.
        let limit = u32::MAX - (u32::MAX % ID_SPAN);
        loop {
            let mut b = [0u8; 4];
            getrandom::fill(&mut b).map_err(|_| Error::Rng)?;
            let v = u32::from_le_bytes(b);
            if v < limit {
                return Ok(DeviceId(MIN_ID + v % ID_SPAN));
            }
        }
    }

    /// Display form with thin grouping: `847 291 563`.
    pub fn formatted(&self) -> String {
        let s = self.0.to_string();
        format!("{} {} {}", &s[0..3], &s[3..6], &s[6..9])
    }
}

/// Canonical form: 9 digits with no separators.
impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// What the UI may see about this device. Contains no secret material.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct IdentityInfo {
    pub device_id: String,
    pub device_id_formatted: String,
    pub uuid: String,
    pub public_key_fingerprint: String,
    pub created_at: i64,
}

pub struct DeviceIdentity {
    pub id: DeviceId,
    pub uuid: Uuid,
    pub created_at: i64,
    signing_key: SigningKey,
}

impl fmt::Debug for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print the private key.
        f.debug_struct("DeviceIdentity")
            .field("id", &self.id)
            .field("uuid", &self.uuid)
            .finish_non_exhaustive()
    }
}

fn secret_name(uuid: &Uuid) -> String {
    format!("Connected/device-key/{uuid}")
}

fn new_signing_key() -> Result<SigningKey> {
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|_| Error::Rng)?;
    let key = SigningKey::from_bytes(&seed);
    seed.zeroize();
    Ok(key)
}

impl DeviceIdentity {
    /// Loads the identity, creating it on first run.
    ///
    /// If the private key has disappeared from secret storage (for example the
    /// user cleared Credential Manager) the device ID is kept and a new key pair
    /// is generated, so the ID people already know keeps working.
    pub fn load_or_create(db: &Database, secrets: &dyn SecretStore) -> Result<Self> {
        let row = db
            .conn()
            .query_row(
                "SELECT device_id, uuid, public_key, created_at FROM identity WHERE singleton = 1",
                [],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Vec<u8>>(2)?,
                        r.get::<_, i64>(3)?,
                    ))
                },
            )
            .optional()?;

        let Some((id_str, uuid_str, stored_pub, created_at)) = row else {
            return Self::create(db, secrets);
        };

        let id = DeviceId::parse(&id_str)?;
        let uuid = Uuid::parse_str(&uuid_str)
            .map_err(|_| Error::invalid("stored device UUID is corrupt"))?;
        let name = secret_name(&uuid);

        let existing = match secrets.get(&name)? {
            Some(mut bytes) => {
                let key = <[u8; 32]>::try_from(bytes.as_slice()).ok().map(|seed| SigningKey::from_bytes(&seed));
                bytes.zeroize();
                key.filter(|k| k.verifying_key().as_bytes().as_slice() == stored_pub.as_slice())
            }
            None => None,
        };

        let signing_key = match existing {
            Some(k) => k,
            None => {
                tracing::warn!("device private key missing or mismatched; generating a new key pair");
                let key = new_signing_key()?;
                secrets.set(&name, key.as_bytes())?;
                db.conn().execute(
                    "UPDATE identity SET public_key = ?1 WHERE singleton = 1",
                    params![key.verifying_key().as_bytes().as_slice()],
                )?;
                key
            }
        };

        Ok(DeviceIdentity { id, uuid, created_at, signing_key })
    }

    fn create(db: &Database, secrets: &dyn SecretStore) -> Result<Self> {
        let id = DeviceId::random()?;
        let uuid = Uuid::new_v4();
        let signing_key = new_signing_key()?;
        let created_at = crate::time::now_ms();

        // Store the secret first: a row without a key is recoverable, a key without a row is not.
        secrets.set(&secret_name(&uuid), signing_key.as_bytes())?;
        db.conn().execute(
            "INSERT INTO identity (singleton, device_id, uuid, public_key, created_at) VALUES (1, ?1, ?2, ?3, ?4)",
            params![
                id.to_string(),
                uuid.to_string(),
                signing_key.verifying_key().as_bytes().as_slice(),
                created_at
            ],
        )?;
        tracing::info!(device_id = %id, "created new device identity");
        Ok(DeviceIdentity { id, uuid, created_at, signing_key })
    }

    pub fn public_key(&self) -> VerifyingKey {
        self.signing_key.verifying_key()
    }

    /// Signs a message with the device key (used by the connection protocol from Phase 2).
    pub fn sign(&self, message: &[u8]) -> Signature {
        self.signing_key.sign(message)
    }

    /// Short, human-comparable fingerprint of the public key, e.g. `3F2A-91C0-…`.
    pub fn fingerprint(&self) -> String {
        self.public_key().as_bytes()[..8]
            .chunks(2)
            .map(|c| format!("{:02X}{:02X}", c[0], c[1]))
            .collect::<Vec<_>>()
            .join("-")
    }

    pub fn info(&self) -> IdentityInfo {
        IdentityInfo {
            device_id: self.id.to_string(),
            device_id_formatted: self.id.formatted(),
            uuid: self.uuid.to_string(),
            public_key_fingerprint: self.fingerprint(),
            created_at: self.created_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use ed25519_dalek::Verifier;

    use super::*;
    use crate::secrets::MemorySecretStore;

    #[test]
    fn parse_accepts_common_formats() {
        for s in ["847291563", "847 291 563", "847-291-563", "  847 291-563 "] {
            assert_eq!(DeviceId::parse(s).unwrap().to_string(), "847291563");
        }
    }

    #[test]
    fn parse_rejects_bad_input() {
        for s in ["", "12345678", "1234567890", "084729156", "84729156a", "847.291.563"] {
            assert!(DeviceId::parse(s).is_err(), "{s:?} should be rejected");
        }
    }

    #[test]
    fn formatted_groups_digits() {
        assert_eq!(DeviceId::parse("847291563").unwrap().formatted(), "847 291 563");
    }

    #[test]
    fn random_ids_are_valid() {
        for _ in 0..10_000 {
            let id = DeviceId::random().unwrap();
            assert_eq!(id.to_string().len(), 9);
            assert_eq!(DeviceId::parse(&id.to_string()).unwrap(), id);
        }
    }

    #[test]
    fn identity_persists_across_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("opendesk.db");
        let secrets = MemorySecretStore::default();

        let first = DeviceIdentity::load_or_create(&Database::open(&path).unwrap(), &secrets).unwrap();
        let second = DeviceIdentity::load_or_create(&Database::open(&path).unwrap(), &secrets).unwrap();

        assert_eq!(first.id, second.id);
        assert_eq!(first.uuid, second.uuid);
        assert_eq!(first.public_key(), second.public_key());
        assert_eq!(first.created_at, second.created_at);
    }

    #[test]
    fn lost_private_key_keeps_device_id() {
        let db = Database::open_in_memory().unwrap();
        let secrets = MemorySecretStore::default();
        let first = DeviceIdentity::load_or_create(&db, &secrets).unwrap();
        secrets.delete(&secret_name(&first.uuid)).unwrap();

        let second = DeviceIdentity::load_or_create(&db, &secrets).unwrap();
        assert_eq!(first.id, second.id);
        assert_ne!(first.public_key(), second.public_key());

        // And the new key is itself persisted.
        let third = DeviceIdentity::load_or_create(&db, &secrets).unwrap();
        assert_eq!(second.public_key(), third.public_key());
    }

    #[test]
    fn signatures_verify() {
        let db = Database::open_in_memory().unwrap();
        let id = DeviceIdentity::load_or_create(&db, &MemorySecretStore::default()).unwrap();
        let sig = id.sign(b"hello");
        assert!(id.public_key().verify(b"hello", &sig).is_ok());
        assert!(id.public_key().verify(b"hellO", &sig).is_err());
    }

    #[test]
    fn private_key_never_in_database() {
        let db = Database::open_in_memory().unwrap();
        let secrets = MemorySecretStore::default();
        let id = DeviceIdentity::load_or_create(&db, &secrets).unwrap();
        let seed = secrets.get(&secret_name(&id.uuid)).unwrap().unwrap();
        let stored: Vec<u8> =
            db.conn().query_row("SELECT public_key FROM identity", [], |r| r.get(0)).unwrap();
        assert_ne!(stored, seed);
        assert!(!format!("{id:?}").contains(&format!("{:?}", &seed[..4])));
    }
}
