//! Lockout and back-off for password attempts.
//!
//! In memory, by choice: a restart forgets the counters, but every attempt still costs an
//! Argon2id evaluation on the attacker's side, the per-device and per-address windows fill
//! again within five tries, and only trusted devices with a matching key get a challenge at
//! all. Persisting counters would add a file that a local user could reset anyway.

use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use crate::AccessError;

/// Lockout settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimiterConfig {
    /// Failures allowed per device ID and per address within `window`.
    pub max_failures: usize,
    /// Sliding window for `max_failures`.
    pub window: Duration,
    /// Consecutive failures (any device) before the global back-off starts.
    pub global_free: u32,
    /// First global delay; doubles with each further failure.
    pub global_base: Duration,
    /// Cap on the global delay.
    pub global_max: Duration,
    /// Keys tracked at most per map; the stalest are evicted beyond this.
    pub max_tracked: usize,
}

impl Default for LimiterConfig {
    fn default() -> Self {
        Self {
            max_failures: 5,
            window: Duration::from_secs(15 * 60),
            global_free: 3,
            global_base: Duration::from_secs(1),
            global_max: Duration::from_secs(60),
            max_tracked: 4096,
        }
    }
}

/// Counts failures per device ID, per IP address and globally.
pub struct Limiter {
    cfg: LimiterConfig,
    by_device: HashMap<String, VecDeque<Instant>>,
    by_ip: HashMap<IpAddr, VecDeque<Instant>>,
    global_failures: u32,
    last_global_failure: Option<Instant>,
}

impl Limiter {
    /// An empty limiter.
    pub fn new(cfg: LimiterConfig) -> Self {
        Self {
            cfg,
            by_device: HashMap::new(),
            by_ip: HashMap::new(),
            global_failures: 0,
            last_global_failure: None,
        }
    }

    /// May `device`/`ip` try now? `Ok(delay)` is the global back-off to wait before
    /// answering; `Err(Locked)` if either has `max_failures` within the window.
    pub fn check(
        &mut self,
        device: &str,
        ip: IpAddr,
        now: Instant,
    ) -> Result<Duration, AccessError> {
        let device_retry = retry_after(&mut self.by_device, device, now, &self.cfg);
        let ip_retry = retry_after(&mut self.by_ip, &ip, now, &self.cfg);
        if let Some(r) = device_retry.into_iter().chain(ip_retry).max() {
            return Err(AccessError::Locked { retry_after: r });
        }
        Ok(self.global_delay(now))
    }

    /// Records a wrong password.
    pub fn record_failure(&mut self, device: &str, ip: IpAddr, now: Instant) {
        push(&mut self.by_device, device.to_owned(), now, &self.cfg);
        push(&mut self.by_ip, ip, now, &self.cfg);
        if self
            .last_global_failure
            .is_some_and(|t| now.saturating_duration_since(t) > self.cfg.window)
        {
            self.global_failures = 0;
        }
        self.global_failures = self.global_failures.saturating_add(1);
        self.last_global_failure = Some(now);
    }

    /// Records a correct password: clears that device's and address's failures and the
    /// global streak.
    pub fn record_success(&mut self, device: &str, ip: IpAddr) {
        self.by_device.remove(device);
        self.by_ip.remove(&ip);
        self.global_failures = 0;
    }

    fn global_delay(&self, now: Instant) -> Duration {
        let stale = self
            .last_global_failure
            .is_none_or(|t| now.saturating_duration_since(t) > self.cfg.window);
        if stale || self.global_failures <= self.cfg.global_free {
            return Duration::ZERO;
        }
        let exp = (self.global_failures - self.cfg.global_free - 1).min(16);
        self.cfg
            .global_base
            .saturating_mul(1 << exp)
            .min(self.cfg.global_max)
    }
}

fn retry_after<K: Hash + Eq + ?Sized, Q: Hash + Eq + std::borrow::Borrow<K>>(
    map: &mut HashMap<Q, VecDeque<Instant>>,
    key: &K,
    now: Instant,
    cfg: &LimiterConfig,
) -> Option<Duration> {
    let q = map.get_mut(key)?;
    while q
        .front()
        .is_some_and(|t| now.saturating_duration_since(*t) >= cfg.window)
    {
        q.pop_front();
    }
    if q.len() >= cfg.max_failures {
        // Locked until the oldest failure in the window expires.
        let oldest = *q.front().expect("non-empty");
        return Some(
            cfg.window
                .saturating_sub(now.saturating_duration_since(oldest)),
        );
    }
    if q.is_empty() {
        map.remove(key);
    }
    None
}

fn push<K: Hash + Eq + Clone>(
    map: &mut HashMap<K, VecDeque<Instant>>,
    key: K,
    now: Instant,
    cfg: &LimiterConfig,
) {
    if !map.contains_key(&key) && map.len() >= cfg.max_tracked {
        // Evict the key whose latest failure is oldest, so an address-spraying attacker
        // cannot grow memory without bound.
        if let Some(stalest) = map
            .iter()
            .min_by_key(|(_, q)| q.back().copied())
            .map(|(k, _)| k.clone())
        {
            map.remove(&stalest);
        }
    }
    let q = map.entry(key).or_default();
    q.push_back(now);
    while q.len() > cfg.max_failures {
        q.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    fn ip(n: u8) -> IpAddr {
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))
    }

    #[test]
    fn per_device_lockout_and_expiry() {
        let mut l = Limiter::new(LimiterConfig::default());
        let t0 = Instant::now();
        for i in 0..5 {
            assert!(l.check("dev", ip(i), t0).is_ok());
            l.record_failure("dev", ip(i), t0 + Duration::from_secs(u64::from(i)));
        }
        // Different addresses each time, but the device is locked.
        let at = t0 + Duration::from_secs(10);
        let Err(AccessError::Locked { retry_after }) = l.check("dev", ip(99), at) else {
            panic!("locked")
        };
        assert_eq!(retry_after, Duration::from_secs(15 * 60 - 10));
        assert!(
            l.check("other-dev", ip(99), at).is_ok(),
            "another device from a fresh address is unaffected"
        );
        assert!(
            l.check("dev", ip(99), t0 + Duration::from_secs(15 * 60))
                .is_ok(),
            "oldest expired"
        );
    }

    #[test]
    fn per_ip_lockout_across_device_ids() {
        let mut l = Limiter::new(LimiterConfig {
            global_free: 100,
            ..Default::default()
        });
        let t0 = Instant::now();
        for i in 0..5 {
            l.record_failure(&format!("dev{i}"), ip(1), t0);
        }
        assert!(matches!(
            l.check("fresh", ip(1), t0),
            Err(AccessError::Locked { .. })
        ));
        assert!(l.check("fresh", ip(2), t0).is_ok());
    }

    #[test]
    fn global_backoff_doubles_and_caps_and_resets() {
        let mut l = Limiter::new(LimiterConfig::default());
        let t0 = Instant::now();
        let mut delays = vec![];
        for i in 0..12u8 {
            l.record_failure(&format!("d{i}"), ip(i), t0);
            delays.push(l.check("x", ip(200), t0).unwrap().as_secs());
        }
        assert_eq!(delays, [0, 0, 0, 1, 2, 4, 8, 16, 32, 60, 60, 60]);
        l.record_success("x", ip(200));
        assert_eq!(l.check("x", ip(200), t0).unwrap(), Duration::ZERO);
        // A long quiet period also resets the streak.
        for i in 0..6u8 {
            l.record_failure(&format!("e{i}"), ip(i), t0);
        }
        assert_eq!(
            l.check("x", ip(200), t0 + Duration::from_secs(16 * 60))
                .unwrap(),
            Duration::ZERO
        );
    }

    #[test]
    fn success_clears_the_device() {
        let mut l = Limiter::new(LimiterConfig::default());
        let t0 = Instant::now();
        for _ in 0..4 {
            l.record_failure("dev", ip(1), t0);
        }
        l.record_success("dev", ip(1));
        l.record_failure("dev", ip(1), t0);
        assert!(l.check("dev", ip(1), t0).is_ok(), "count restarted");
    }

    #[test]
    fn memory_is_bounded() {
        let mut l = Limiter::new(LimiterConfig {
            max_tracked: 10,
            ..Default::default()
        });
        let t0 = Instant::now();
        for i in 0..1000u32 {
            l.record_failure(
                &format!("d{i}"),
                IpAddr::V4(Ipv4Addr::from(i)),
                t0 + Duration::from_millis(u64::from(i)),
            );
        }
        assert!(l.by_device.len() <= 10 && l.by_ip.len() <= 10);
        assert!(l.by_device.contains_key("d999"), "newest kept");
    }
}
