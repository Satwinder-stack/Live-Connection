//! LAN discovery: find which address a device ID is at, by UDP broadcast.
//!
//! The controller broadcasts `Query{target}` on every IPv4 interface; the device with that ID
//! answers by unicast with its session port and public key. Answers are not trusted for
//! identity: the session handshake proves the key, and the caller pins it.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::{Duration, Instant};

use opendesk_core::DeviceId;
use opendesk_proto::{DISCOVERY_PORT, Discovery};
use socket2::{Domain, Protocol, Socket, Type};
use tokio::net::UdpSocket;

use crate::{Result, TransportError};

const MAX_PACKET: usize = 2048;
/// After the first valid answer, keep listening this long for a second device claiming the
/// same ID. Anyone on the LAN or tailnet can answer a query, so the first answer alone proves
/// nothing; two different keys for one ID means someone is impersonating it.
const CONFLICT_GRACE: Duration = Duration::from_millis(300);

#[derive(Clone, Debug)]
pub struct Found {
    pub addr: SocketAddr,
    pub device_name: String,
    pub public_key: [u8; 32],
}

/// What this device announces when asked.
#[derive(Clone)]
pub struct Announcement {
    pub device_id: DeviceId,
    pub device_name: String,
    pub public_key: [u8; 32],
    pub session_port: u16,
}

fn udp_socket(port: u16) -> std::io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, port)).into())?;
    UdpSocket::from_std(s.into())
}

/// Answers queries for our device ID until the returned task is aborted.
pub fn spawn_responder(announce: Arc<Announcement>) -> Result<tokio::task::JoinHandle<()>> {
    let socket = udp_socket(DISCOVERY_PORT)?;
    Ok(tokio::spawn(async move {
        let mut buf = [0u8; MAX_PACKET];
        let own_id = announce.device_id.to_string();
        let mut window_start = Instant::now();
        let mut answered_in_window = 0u32;
        loop {
            let Ok((n, from)) = socket.recv_from(&mut buf).await else { continue };
            let Ok(Discovery::Query { v: 1, target, nonce }) = serde_json::from_slice::<Discovery>(&buf[..n]) else {
                continue;
            };
            if target != own_id {
                continue;
            }
            // Simple rate limit so the responder cannot be used to flood the network.
            if window_start.elapsed() > Duration::from_secs(1) {
                window_start = Instant::now();
                answered_in_window = 0;
            }
            answered_in_window += 1;
            if answered_in_window > 20 {
                continue;
            }
            let answer = Discovery::Answer {
                v: 1,
                device_id: own_id.clone(),
                device_name: announce.device_name.clone(),
                port: announce.session_port,
                public_key: hex::encode(announce.public_key),
                nonce,
            };
            if let Ok(bytes) = serde_json::to_vec(&answer) {
                let _ = socket.send_to(&bytes, from).await;
            }
        }
    }))
}

/// Broadcast destinations: the limited broadcast, each interface's subnet broadcast, and
/// loopback (another OpenDesk on this same PC).
fn destinations() -> Vec<SocketAddr> {
    let mut out = vec![
        SocketAddr::from((Ipv4Addr::BROADCAST, DISCOVERY_PORT)),
        SocketAddr::from((Ipv4Addr::LOCALHOST, DISCOVERY_PORT)),
    ];
    if let Ok(ifaces) = if_addrs::get_if_addrs() {
        for i in ifaces {
            if let if_addrs::IfAddr::V4(v4) = i.addr
                && let Some(b) = v4.broadcast
            {
                let a = SocketAddr::from((b, DISCOVERY_PORT));
                if !out.contains(&a) {
                    out.push(a);
                }
            }
        }
    }
    out
}

/// Collects answers for one query and refuses when they disagree.
#[derive(Default)]
struct Answers {
    first: Option<Found>,
}

impl Answers {
    /// Records a valid answer. The same key again (the device seen through a second
    /// interface or address) is fine; the first address is kept. A different key is an error.
    fn offer(&mut self, target: DeviceId, found: Found) -> Result<()> {
        match &self.first {
            None => {
                self.first = Some(found);
                Ok(())
            }
            Some(f) if f.public_key == found.public_key => Ok(()),
            Some(f) => {
                tracing::warn!(first = %f.addr, second = %found.addr, "two devices answered for one ID");
                Err(TransportError::Auth(format!(
                    "Two different computers ({} and {}) answered as device {}. One of them may be impersonating \
                     it, so Connected will not connect. Connect by IP address instead if you know which one is right.",
                    f.addr.ip(),
                    found.addr.ip(),
                    target.formatted()
                )))
            }
        }
    }
}

/// Looks for `target` on the local network for up to `timeout`.
pub async fn resolve(target: DeviceId, timeout: Duration) -> Result<Option<Found>> {
    resolve_with(target, &[], timeout).await
}

/// Like [`resolve`], but also asks each address in `peers` directly. Used for Tailscale
/// peers, which broadcasts do not reach.
///
/// Returns after the first valid answer plus [`CONFLICT_GRACE`], or an error if another
/// answer for the same ID carries a different key.
pub async fn resolve_with(target: DeviceId, peers: &[IpAddr], timeout: Duration) -> Result<Option<Found>> {
    let socket = udp_socket(0)?;
    let mut nonce_bytes = [0u8; 8];
    getrandom::fill(&mut nonce_bytes).map_err(|_| std::io::Error::other("random number generator failed"))?;
    let nonce = u64::from_le_bytes(nonce_bytes);
    let query = serde_json::to_vec(&Discovery::Query { v: 1, target: target.to_string(), nonce })
        .map_err(std::io::Error::other)?;
    let mut dests = destinations();
    for ip in peers {
        let a = match ip {
            IpAddr::V4(v4) => SocketAddr::from((*v4, DISCOVERY_PORT)),
            IpAddr::V6(_) => continue, // the socket is IPv4-only
        };
        if !dests.contains(&a) {
            dests.push(a);
        }
    }

    let deadline = tokio::time::Instant::now() + timeout;
    let mut end = deadline;
    let mut answers = Answers::default();
    let mut buf = [0u8; MAX_PACKET];
    let mut next_send = tokio::time::Instant::now();
    loop {
        if answers.first.is_none() && tokio::time::Instant::now() >= next_send {
            for d in &dests {
                // Some interfaces refuse broadcasts; that is fine as long as one works.
                let _ = socket.send_to(&query, d).await;
            }
            next_send += Duration::from_millis(400);
        }
        let wait_until = if answers.first.is_none() { next_send.min(end) } else { end };
        match tokio::time::timeout_at(wait_until, socket.recv_from(&mut buf)).await {
            Ok(Ok((n, from))) => {
                if let Ok(Discovery::Answer { v: 1, device_id, device_name, port, public_key, nonce: n2 }) =
                    serde_json::from_slice::<Discovery>(&buf[..n])
                {
                    let key: Option<[u8; 32]> = hex::decode(&public_key).ok().and_then(|b| b.try_into().ok());
                    if n2 == nonce
                        && device_id == target.to_string()
                        && port != 0
                        && let Some(public_key) = key
                    {
                        let ip: IpAddr = from.ip();
                        let device_name = opendesk_proto::sanitize_display_name(&device_name);
                        let was_first = answers.first.is_none();
                        answers.offer(target, Found { addr: SocketAddr::new(ip, port), device_name, public_key })?;
                        if was_first {
                            end = tokio::time::Instant::now() + CONFLICT_GRACE;
                        }
                    }
                }
            }
            Ok(Err(e)) => tracing::debug!("discovery receive error: {e}"),
            Err(_) => {}
        }
        if tokio::time::Instant::now() >= end {
            return Ok(answers.first);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "binds the discovery port on all interfaces and broadcasts on the LAN; a new test exe can trigger a Windows Firewall prompt"]
    async fn finds_a_responder_on_this_machine_and_ignores_other_ids() {
        let id = DeviceId::parse("987654321").unwrap();
        let ann = Arc::new(Announcement {
            device_id: id,
            device_name: "test-pc".into(),
            public_key: [5u8; 32],
            session_port: 40000,
        });
        let task = spawn_responder(ann).unwrap();

        let found = resolve(id, Duration::from_secs(3)).await.unwrap().expect("responder found");
        assert_eq!(found.addr.port(), 40000);
        assert_eq!(found.public_key, [5u8; 32]);
        assert_eq!(found.device_name, "test-pc");

        let other = DeviceId::parse("123123123").unwrap();
        assert!(resolve(other, Duration::from_millis(900)).await.unwrap().is_none());
        task.abort();
    }

    fn found(ip: [u8; 4], key: u8) -> Found {
        Found { addr: SocketAddr::from((ip, 21117)), device_name: "pc".into(), public_key: [key; 32] }
    }

    #[test]
    fn same_key_from_two_addresses_keeps_the_first() {
        let id = DeviceId::parse("123456789").unwrap();
        let mut a = Answers::default();
        a.offer(id, found([192, 168, 1, 5], 1)).unwrap();
        a.offer(id, found([100, 64, 0, 5], 1)).unwrap();
        assert_eq!(a.first.unwrap().addr.ip(), IpAddr::from([192, 168, 1, 5]));
    }

    #[test]
    fn different_keys_for_one_id_are_refused() {
        let id = DeviceId::parse("123456789").unwrap();
        let mut a = Answers::default();
        a.offer(id, found([192, 168, 1, 5], 1)).unwrap();
        let err = a.offer(id, found([192, 168, 1, 66], 2)).unwrap_err();
        let msg = err.to_string();
        assert!(matches!(err, TransportError::Auth(_)));
        assert!(msg.contains("192.168.1.5") && msg.contains("192.168.1.66") && msg.contains("123 456 789"), "{msg}");
    }
}
