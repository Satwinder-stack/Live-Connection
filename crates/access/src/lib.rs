//! Unattended access (Phase 5): letting a trusted device connect without someone clicking
//! Accept, protected by a password.
//!
//! Pure logic, no Tauri and no networking. The session layer calls it; storage is behind
//! traits ([`SecretBytes`], [`TrustedDevices`]) so it can live in Credential Manager / SQLite.
//!
//! # Rules (from the spec)
//! - Off unless the owner turns it on, and the owner can turn it off at any time.
//! - Only devices the owner explicitly trusted, and only with the key they had when trusted.
//! - A strong password; only a verifier is stored, never the password.
//! - Repeated failures lock out the device and the address ([`Limiter`]).
//! - Connection notifications are always shown; this crate never decides to hide anything.
//!
//! # Protocol
//! After the usual device-key handshake (which proves both device keys on this TLS session):
//! 1. Host → controller: a [`Challenge`] `{salt, params}` (only to trusted devices).
//! 2. Controller: `K = argon2id(password, salt, params)` and
//!    `proof = HMAC-SHA256(K, "opendesk-unattended-v1" ‖ 'C' ‖ exporter ‖ controller_pubkey)`
//!    ([`respond`]).
//! 3. Host: recomputes with its stored `K` and compares in constant time ([`UnattendedHost`]).
//!
//! The password never crosses the wire, and the TLS exporter makes a proof useless on any
//! other connection (no replay, no relay).
//!
//! # Known limit
//! This is not a PAKE: whoever receives a proof can try to guess the password offline (at
//! Argon2id cost per guess). The controller must therefore only answer a challenge from a
//! host whose device key it has pinned (known_keys `Match`), and [`respond`] refuses weak
//! KDF parameters, so a host impersonator cannot make guessing cheap. A PAKE (OPAQUE) would
//! remove the limit; see the ADR to be written for Phase 5.

mod limiter;
mod password;
mod trusted;

use std::net::IpAddr;
use std::time::{Duration, Instant};

pub use limiter::{Limiter, LimiterConfig};
pub use password::{
    Challenge, KdfParams, MemorySecretBytes, PROOF_LABEL, PasswordManager, PolicyError,
    SecretBytes, Verifier, check_policy, proof, respond,
};
pub use trusted::{MemoryTrustedDevices, TrustStatus, TrustedDevice, TrustedDevices, trust_status};

/// Why unattended access was refused or could not be set up.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AccessError {
    /// The owner has not turned unattended access on.
    #[error("unattended access is turned off on this computer")]
    Disabled,
    /// No unattended password has been set.
    #[error("no unattended access password is set")]
    NoPassword,
    /// The device is not on the trusted list.
    #[error("this device is not trusted for unattended access")]
    NotTrusted,
    /// The device is trusted, but presented a different key than when it was trusted.
    #[error("this device's identity key changed since it was trusted")]
    KeyMismatch,
    /// Too many failures; try again later.
    #[error("too many failed attempts; try again in {} s", retry_after.as_secs().max(1))]
    Locked {
        /// How long until another attempt is allowed.
        retry_after: Duration,
    },
    /// The password proof did not match.
    #[error("wrong password")]
    BadProof,
    /// The password does not meet the policy.
    #[error("{0}")]
    Policy(#[from] PolicyError),
    /// KDF parameters out of the accepted range (too weak or absurdly expensive).
    #[error("unacceptable password parameters: {0}")]
    BadParams(String),
    /// Argon2 failed.
    #[error("password hashing failed: {0}")]
    Kdf(String),
    /// Reading or writing the stored verifier or trusted list failed.
    #[error("storage: {0}")]
    Store(String),
}

/// Host side: decides on unattended connection attempts.
pub struct UnattendedHost<'a, S: SecretBytes, T: TrustedDevices> {
    /// Whether the owner has turned unattended access on.
    pub enabled: bool,
    /// The stored password verifier.
    pub passwords: &'a PasswordManager<S>,
    /// Devices allowed to use it.
    pub trusted: &'a T,
    /// Shared failure counters (one per app, behind a mutex).
    pub limiter: &'a std::sync::Mutex<Limiter>,
}

impl<S: SecretBytes, T: TrustedDevices> UnattendedHost<'_, S, T> {
    /// Step 1: may this device try, and with what challenge? Checks, in order: enabled,
    /// password set, trusted with the same key, not locked out. The returned delay is the
    /// global back-off the caller should wait before sending the challenge.
    pub fn challenge(
        &self,
        device_id: &str,
        public_key: &[u8; 32],
        ip: IpAddr,
        now: Instant,
    ) -> Result<(Challenge, Duration), AccessError> {
        let verifier = self.precheck(device_id, public_key)?;
        let delay = self
            .limiter
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .check(device_id, ip, now)?;
        Ok((verifier.challenge(), delay))
    }

    /// Step 3: checks the controller's proof. Records the outcome in the limiter, so call it
    /// exactly once per attempt.
    pub fn verify(
        &self,
        device_id: &str,
        public_key: &[u8; 32],
        ip: IpAddr,
        exporter: &[u8; 32],
        proof: &[u8],
        now: Instant,
    ) -> Result<(), AccessError> {
        let verifier = self.precheck(device_id, public_key)?;
        let mut limiter = self.limiter.lock().unwrap_or_else(|p| p.into_inner());
        limiter.check(device_id, ip, now)?;
        if verifier.verify(exporter, public_key, proof) {
            limiter.record_success(device_id, ip);
            Ok(())
        } else {
            limiter.record_failure(device_id, ip, now);
            tracing::warn!(device = device_id, %ip, "unattended access: wrong password");
            Err(AccessError::BadProof)
        }
    }

    fn precheck(&self, device_id: &str, public_key: &[u8; 32]) -> Result<Verifier, AccessError> {
        if !self.enabled {
            return Err(AccessError::Disabled);
        }
        let verifier = self.passwords.verifier()?.ok_or(AccessError::NoPassword)?;
        match trust_status(self.trusted, device_id, public_key)? {
            TrustStatus::Trusted => Ok(verifier),
            TrustStatus::NotTrusted => Err(AccessError::NotTrusted),
            TrustStatus::KeyMismatch => Err(AccessError::KeyMismatch),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::password::MemorySecretBytes;
    use std::sync::Mutex;

    const PW: &str = "correct horse battery staple";

    struct Fixture {
        passwords: PasswordManager<MemorySecretBytes>,
        trusted: MemoryTrustedDevices,
        limiter: Mutex<Limiter>,
    }

    fn fixture() -> Fixture {
        let passwords = PasswordManager::new(MemorySecretBytes::default(), "test");
        passwords.set_password_with(PW, KdfParams::TEST).unwrap();
        let trusted = MemoryTrustedDevices::default();
        trusted
            .add(TrustedDevice::new("111222333", [1; 32], "Laptop", 0))
            .unwrap();
        Fixture {
            passwords,
            trusted,
            limiter: Mutex::new(Limiter::new(LimiterConfig::default())),
        }
    }

    fn host(f: &Fixture) -> UnattendedHost<'_, MemorySecretBytes, MemoryTrustedDevices> {
        UnattendedHost {
            enabled: true,
            passwords: &f.passwords,
            trusted: &f.trusted,
            limiter: &f.limiter,
        }
    }

    const IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(100, 64, 0, 2));
    const EXPORTER: [u8; 32] = [7; 32];

    fn answer(ch: &Challenge, password: &str, exporter: &[u8; 32]) -> [u8; 32] {
        respond(password, ch, exporter, &[1; 32], KdfParams::TEST).unwrap()
    }

    #[test]
    fn full_flow_succeeds_with_the_right_password() {
        let f = fixture();
        let h = host(&f);
        let now = Instant::now();
        let (ch, delay) = h.challenge("111222333", &[1; 32], IP, now).unwrap();
        assert_eq!(delay, Duration::ZERO);
        let p = answer(&ch, PW, &EXPORTER);
        h.verify("111222333", &[1; 32], IP, &EXPORTER, &p, now)
            .unwrap();
    }

    #[test]
    fn wrong_password_and_wrong_exporter_fail() {
        let f = fixture();
        let h = host(&f);
        let now = Instant::now();
        let (ch, _) = h.challenge("111222333", &[1; 32], IP, now).unwrap();
        let wrong = answer(&ch, "correct horse battery stapler", &EXPORTER);
        assert_eq!(
            h.verify("111222333", &[1; 32], IP, &EXPORTER, &wrong, now),
            Err(AccessError::BadProof)
        );
        // A genuine proof from another connection (different exporter) is a replay: refused.
        let replay = answer(&ch, PW, &[8; 32]);
        assert_eq!(
            h.verify("111222333", &[1; 32], IP, &EXPORTER, &replay, now),
            Err(AccessError::BadProof)
        );
        // Truncated proof.
        let good = answer(&ch, PW, &EXPORTER);
        assert_eq!(
            h.verify("111222333", &[1; 32], IP, &EXPORTER, &good[..31], now),
            Err(AccessError::BadProof)
        );
    }

    #[test]
    fn refused_before_any_password_check() {
        let f = fixture();
        let now = Instant::now();
        let mut h = host(&f);
        assert_eq!(
            h.challenge("999888777", &[1; 32], IP, now).unwrap_err(),
            AccessError::NotTrusted
        );
        assert_eq!(
            h.challenge("111222333", &[2; 32], IP, now).unwrap_err(),
            AccessError::KeyMismatch
        );
        h.enabled = false;
        assert_eq!(
            h.challenge("111222333", &[1; 32], IP, now).unwrap_err(),
            AccessError::Disabled
        );

        let empty = PasswordManager::new(MemorySecretBytes::default(), "none");
        let h2 = UnattendedHost {
            enabled: true,
            passwords: &empty,
            trusted: &f.trusted,
            limiter: &f.limiter,
        };
        assert_eq!(
            h2.challenge("111222333", &[1; 32], IP, now).unwrap_err(),
            AccessError::NoPassword
        );
    }

    #[test]
    fn revoked_device_is_refused() {
        let f = fixture();
        assert!(f.trusted.revoke("111222333").unwrap());
        assert_eq!(
            host(&f)
                .challenge("111222333", &[1; 32], IP, Instant::now())
                .unwrap_err(),
            AccessError::NotTrusted
        );
    }

    #[test]
    fn five_failures_lock_out_even_the_right_password() {
        let f = fixture();
        let h = host(&f);
        let now = Instant::now();
        let (ch, _) = h.challenge("111222333", &[1; 32], IP, now).unwrap();
        let wrong = answer(&ch, "definitely not it!!", &EXPORTER);
        for _ in 0..5 {
            assert_eq!(
                h.verify("111222333", &[1; 32], IP, &EXPORTER, &wrong, now),
                Err(AccessError::BadProof)
            );
        }
        let good = answer(&ch, PW, &EXPORTER);
        assert!(matches!(
            h.verify("111222333", &[1; 32], IP, &EXPORTER, &good, now),
            Err(AccessError::Locked { .. })
        ));
        assert!(matches!(
            h.challenge("111222333", &[1; 32], IP, now),
            Err(AccessError::Locked { .. })
        ));
        // After the window it works again.
        let later = now + Duration::from_secs(15 * 60 + 1);
        h.verify("111222333", &[1; 32], IP, &EXPORTER, &good, later)
            .unwrap();
    }
}
