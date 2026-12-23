//! Password policy, Argon2id verifier, and the HMAC proof bound to the TLS session.

use std::collections::HashMap;
use std::sync::Mutex;

use argon2::{Algorithm, Argon2, Params, Version};
use hmac::{Hmac, KeyInit, Mac};
use serde::{Deserialize, Serialize};
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::AccessError;

/// Domain separation for the proof.
pub const PROOF_LABEL: &[u8] = b"opendesk-unattended-v1";
/// Role tag of the prover (the controller), as in `opendesk_proto::Role::tag`.
const CONTROLLER_TAG: u8 = b'C';
const SALT_LEN: usize = 16;
const KEY_LEN: usize = 32;

/// Argon2id cost parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KdfParams {
    /// Memory in KiB.
    pub m_kib: u32,
    /// Iterations.
    pub t: u32,
    /// Parallelism (lanes).
    pub p: u32,
}

impl KdfParams {
    /// What new passwords use: 64 MiB, 3 passes (≈0.2–0.5 s on a laptop, done once per
    /// connection on each side).
    pub const DEFAULT: KdfParams = KdfParams {
        m_kib: 64 * 1024,
        t: 3,
        p: 1,
    };
    /// The weakest a controller accepts from a host (OWASP's Argon2id minimum). Stops a host
    /// impersonator from asking for cheap parameters to make offline guessing fast.
    pub const MIN: KdfParams = KdfParams {
        m_kib: 19 * 1024,
        t: 2,
        p: 1,
    };
    /// The most a controller is willing to spend (1 GiB, 10 passes, 8 lanes).
    pub const MAX: KdfParams = KdfParams {
        m_kib: 1024 * 1024,
        t: 10,
        p: 8,
    };
    /// Cheap parameters for tests only. Hosts never create these, and [`respond`] accepts
    /// them only when the caller passes them as its own minimum.
    pub const TEST: KdfParams = KdfParams {
        m_kib: 64,
        t: 1,
        p: 1,
    };

    fn within(self, min: KdfParams, max: KdfParams) -> Result<(), AccessError> {
        let ok = (min.m_kib..=max.m_kib).contains(&self.m_kib)
            && (min.t..=max.t).contains(&self.t)
            && (min.p..=max.p).contains(&self.p);
        if ok {
            Ok(())
        } else {
            Err(AccessError::BadParams(format!("{self:?}")))
        }
    }
}

/// Host → controller: what to derive the key with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Challenge {
    /// Random per password (not per connection: the stored key depends on it).
    pub salt: [u8; SALT_LEN],
    /// Argon2id costs.
    pub params: KdfParams,
}

/// What the host stores instead of the password.
#[derive(Clone, Serialize, Deserialize)]
pub struct Verifier {
    salt: [u8; SALT_LEN],
    params: KdfParams,
    key: [u8; KEY_LEN],
}

impl std::fmt::Debug for Verifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Verifier")
            .field("params", &self.params)
            .finish_non_exhaustive()
    }
}

impl Drop for Verifier {
    fn drop(&mut self) {
        zeroize::Zeroize::zeroize(&mut self.key);
    }
}

impl Verifier {
    fn create(password: &str, params: KdfParams) -> Result<Self, AccessError> {
        let mut salt = [0u8; SALT_LEN];
        getrandom::fill(&mut salt).map_err(|e| AccessError::Kdf(format!("random salt: {e}")))?;
        let key = derive(password, &salt, params)?;
        Ok(Self {
            salt,
            params,
            key: *key,
        })
    }

    /// The challenge to send to a controller.
    pub fn challenge(&self) -> Challenge {
        Challenge {
            salt: self.salt,
            params: self.params,
        }
    }

    /// Constant-time check of a controller's proof.
    pub fn verify(
        &self,
        exporter: &[u8; 32],
        controller_public_key: &[u8; 32],
        proof: &[u8],
    ) -> bool {
        mac(&self.key, exporter, controller_public_key)
            .verify_slice(proof)
            .is_ok()
    }
}

/// Why a password was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// Shorter than 12 characters.
    #[error("use at least 12 characters (a few words make a good password)")]
    TooShort,
    /// Longer than 256 characters.
    #[error("use at most 256 characters")]
    TooLong,
    /// Too few different characters, e.g. "aaaaaaaaaaaa" or "121212121212".
    #[error("use more different characters")]
    TooRepetitive,
    /// A well-known password.
    #[error("that password is too common")]
    TooCommon,
}

/// Checks a new unattended password: at least 12 characters (a passphrase of a few words
/// qualifies), at least 5 distinct characters, and not a well-known password.
pub fn check_policy(password: &str) -> Result<(), PolicyError> {
    let n = password.chars().count();
    if n < 12 {
        return Err(PolicyError::TooShort);
    }
    if n > 256 {
        return Err(PolicyError::TooLong);
    }
    let mut distinct: Vec<char> = password.chars().flat_map(char::to_lowercase).collect();
    distinct.sort_unstable();
    distinct.dedup();
    if distinct.len() < 5 {
        return Err(PolicyError::TooRepetitive);
    }
    let lower = password.to_lowercase();
    const COMMON: &[&str] = &[
        "password1234",
        "passwordpassword",
        "123456789012",
        "qwertyuiopas",
        "qwerty123456",
        "iloveyou1234",
        "administrator",
        "letmein12345",
        "opendesk1234",
        "welcome12345",
        "abcdefghijkl",
        "password123!",
    ];
    if COMMON.contains(&lower.as_str())
        || lower.starts_with("password")
        || lower.starts_with("qwerty")
    {
        return Err(PolicyError::TooCommon);
    }
    Ok(())
}

fn derive(
    password: &str,
    salt: &[u8],
    params: KdfParams,
) -> Result<Zeroizing<[u8; KEY_LEN]>, AccessError> {
    let p = Params::new(params.m_kib, params.t, params.p, Some(KEY_LEN))
        .map_err(|e| AccessError::Kdf(e.to_string()))?;
    let mut out = Zeroizing::new([0u8; KEY_LEN]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, p)
        .hash_password_into(password.as_bytes(), salt, out.as_mut())
        .map_err(|e| AccessError::Kdf(e.to_string()))?;
    Ok(out)
}

fn mac(key: &[u8; KEY_LEN], exporter: &[u8; 32], controller_public_key: &[u8; 32]) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(PROOF_LABEL);
    m.update(&[CONTROLLER_TAG]);
    m.update(exporter);
    m.update(controller_public_key);
    m
}

/// The proof for a derived key: `HMAC-SHA256(K, label ‖ 'C' ‖ exporter ‖ controller_pubkey)`.
pub fn proof(
    key: &[u8; KEY_LEN],
    exporter: &[u8; 32],
    controller_public_key: &[u8; 32],
) -> [u8; 32] {
    mac(key, exporter, controller_public_key)
        .finalize()
        .into_bytes()
        .into()
}

/// Controller side: answers a host's challenge. `min_params` is the weakest KDF the
/// controller accepts (pass [`KdfParams::MIN`] in the app); [`KdfParams::MAX`] bounds the
/// cost. Only call this for a host whose key is pinned (see the crate docs).
pub fn respond(
    password: &str,
    challenge: &Challenge,
    exporter: &[u8; 32],
    own_public_key: &[u8; 32],
    min_params: KdfParams,
) -> Result<[u8; 32], AccessError> {
    challenge.params.within(min_params, KdfParams::MAX)?;
    let key = derive(password, &challenge.salt, challenge.params)?;
    Ok(proof(&key, exporter, own_public_key))
}

/// Byte storage for the verifier, e.g. Windows Credential Manager. Same shape as
/// `opendesk_core::secrets::SecretStore`; implement it with a two-line adapter.
pub trait SecretBytes: Send + Sync {
    /// Reads a secret, `None` if absent.
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, AccessError>;
    /// Writes (replaces) a secret.
    fn set(&self, name: &str, secret: &[u8]) -> Result<(), AccessError>;
    /// Deletes a secret; absent is fine.
    fn delete(&self, name: &str) -> Result<(), AccessError>;
}

/// In-memory [`SecretBytes`] for tests.
#[derive(Default)]
pub struct MemorySecretBytes(Mutex<HashMap<String, Vec<u8>>>);

impl SecretBytes for MemorySecretBytes {
    fn get(&self, name: &str) -> Result<Option<Vec<u8>>, AccessError> {
        Ok(self.0.lock().unwrap().get(name).cloned())
    }
    fn set(&self, name: &str, secret: &[u8]) -> Result<(), AccessError> {
        self.0.lock().unwrap().insert(name.into(), secret.into());
        Ok(())
    }
    fn delete(&self, name: &str) -> Result<(), AccessError> {
        self.0.lock().unwrap().remove(name);
        Ok(())
    }
}

/// Sets, reads and clears the unattended password's verifier in a [`SecretBytes`] store.
pub struct PasswordManager<S: SecretBytes> {
    store: S,
    name: String,
}

impl<S: SecretBytes> PasswordManager<S> {
    /// `name` is the secret's name in the store, e.g. `OpenDesk/unattended/<device uuid>`.
    pub fn new(store: S, name: impl Into<String>) -> Self {
        Self {
            store,
            name: name.into(),
        }
    }

    /// Checks the policy, then replaces the stored verifier (new salt, so old proofs and
    /// derived keys stop working).
    pub fn set_password(&self, password: &str) -> Result<(), AccessError> {
        self.set_password_with(password, KdfParams::DEFAULT)
    }

    /// [`set_password`](Self::set_password) with explicit costs (tests use cheap ones).
    pub fn set_password_with(&self, password: &str, params: KdfParams) -> Result<(), AccessError> {
        check_policy(password)?;
        let v = Verifier::create(password, params)?;
        let bytes =
            Zeroizing::new(serde_json::to_vec(&v).map_err(|e| AccessError::Store(e.to_string()))?);
        self.store.set(&self.name, &bytes)
    }

    /// Removes the password; unattended access then refuses everyone ([`AccessError::NoPassword`]).
    pub fn clear(&self) -> Result<(), AccessError> {
        self.store.delete(&self.name)
    }

    /// Whether a password is set.
    pub fn is_set(&self) -> Result<bool, AccessError> {
        Ok(self.store.get(&self.name)?.is_some())
    }

    /// The stored verifier, if any.
    pub fn verifier(&self) -> Result<Option<Verifier>, AccessError> {
        let Some(bytes) = self.store.get(&self.name)?.map(Zeroizing::new) else {
            return Ok(None);
        };
        serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|e| AccessError::Store(format!("corrupt verifier: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy() {
        assert_eq!(check_policy("short"), Err(PolicyError::TooShort));
        assert_eq!(check_policy("elevenchars"), Err(PolicyError::TooShort));
        assert_eq!(
            check_policy("aaaaaaaaaaaaaaaa"),
            Err(PolicyError::TooRepetitive)
        );
        assert_eq!(
            check_policy("121212121212"),
            Err(PolicyError::TooRepetitive)
        );
        assert_eq!(check_policy("Password1234"), Err(PolicyError::TooCommon));
        assert_eq!(check_policy("qwertyuiopas"), Err(PolicyError::TooCommon));
        assert_eq!(check_policy(&"ab".repeat(200)), Err(PolicyError::TooLong));
        check_policy("correct horse battery staple").unwrap();
        check_policy("Tr0ub4dor&3xyz").unwrap();
        check_policy("ünïcödé paß wörd").unwrap();
    }

    #[test]
    fn stored_verifier_never_contains_the_password_and_rotates_salt() {
        let m = PasswordManager::new(MemorySecretBytes::default(), "n");
        assert!(!m.is_set().unwrap());
        m.set_password_with("correct horse battery staple", KdfParams::TEST)
            .unwrap();
        let raw = m.store.get("n").unwrap().unwrap();
        assert!(!String::from_utf8_lossy(&raw).contains("horse"));
        let s1 = m.verifier().unwrap().unwrap().challenge().salt;
        m.set_password_with("correct horse battery staple", KdfParams::TEST)
            .unwrap();
        assert_ne!(
            s1,
            m.verifier().unwrap().unwrap().challenge().salt,
            "new salt each time"
        );
        m.clear().unwrap();
        assert!(m.verifier().unwrap().is_none());
    }

    #[test]
    fn proof_binds_exporter_and_controller_key() {
        let m = PasswordManager::new(MemorySecretBytes::default(), "n");
        m.set_password_with("correct horse battery staple", KdfParams::TEST)
            .unwrap();
        let v = m.verifier().unwrap().unwrap();
        let ch = v.challenge();
        let p = respond(
            "correct horse battery staple",
            &ch,
            &[1; 32],
            &[2; 32],
            KdfParams::TEST,
        )
        .unwrap();
        assert!(v.verify(&[1; 32], &[2; 32], &p));
        assert!(!v.verify(&[9; 32], &[2; 32], &p), "other connection");
        assert!(!v.verify(&[1; 32], &[3; 32], &p), "other controller key");
    }

    #[test]
    fn controller_refuses_weak_or_absurd_params() {
        let weak = Challenge {
            salt: [0; 16],
            params: KdfParams::TEST,
        };
        assert!(matches!(
            respond("x", &weak, &[0; 32], &[0; 32], KdfParams::MIN),
            Err(AccessError::BadParams(_))
        ));
        let huge = Challenge {
            salt: [0; 16],
            params: KdfParams {
                m_kib: 4 * 1024 * 1024,
                t: 3,
                p: 1,
            },
        };
        assert!(matches!(
            respond("x", &huge, &[0; 32], &[0; 32], KdfParams::MIN),
            Err(AccessError::BadParams(_))
        ));
        let lanes = Challenge {
            salt: [0; 16],
            params: KdfParams {
                m_kib: 64 * 1024,
                t: 3,
                p: 64,
            },
        };
        assert!(matches!(
            respond("x", &lanes, &[0; 32], &[0; 32], KdfParams::MIN),
            Err(AccessError::BadParams(_))
        ));
    }

    #[test]
    fn default_params_are_within_the_accepted_range() {
        KdfParams::DEFAULT
            .within(KdfParams::MIN, KdfParams::MAX)
            .unwrap();
    }

    #[test]
    fn debug_output_hides_key_and_salt() {
        let m = PasswordManager::new(MemorySecretBytes::default(), "n");
        m.set_password_with("correct horse battery staple", KdfParams::TEST)
            .unwrap();
        let s = format!("{:?}", m.verifier().unwrap().unwrap());
        assert!(!s.contains("key") && !s.contains("salt"), "{s}");
    }
}
