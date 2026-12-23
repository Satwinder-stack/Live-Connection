//! Tailscale peer lookup.
//!
//! OpenDesk reaches PCs over the internet only through the user's own Tailscale network
//! (docs/decisions/ADR-004). This crate asks the local Tailscale client which peers exist by
//! running `tailscale status --json`; it talks to no OpenDesk server and needs no Tailscale
//! API key. The caller then sends OpenDesk discovery to each online peer's 100.x address.
//!
//! - [`status`] runs the CLI (with a timeout and no console window) and parses its output.
//! - [`parse_status`] is the pure parser, used by `status` and by the tests.
//!
//! A missing, stopped or logged-out Tailscale is an ordinary outcome, not a panic: either a
//! [`TailnetError`] (CLI not installed, service not running) or a [`TailnetStatus`] whose
//! [`BackendState`] is not [`BackendState::Running`].

mod cli;

use std::collections::HashMap;
use std::net::Ipv4Addr;

use serde::Deserialize;

pub use cli::{COMMAND_TIMEOUT, locate_cli, status};

/// Why the tailnet could not be read.
#[derive(Debug, thiserror::Error)]
pub enum TailnetError {
    /// No `tailscale` executable on PATH or in the default install folder.
    #[error("Tailscale is not installed")]
    NotInstalled,
    /// The CLI ran but could not reach the Tailscale service (tailscaled is not running).
    #[error("the Tailscale service is not running: {0}")]
    ServiceUnavailable(String),
    /// The CLI did not finish within [`COMMAND_TIMEOUT`]; it was killed.
    #[error("tailscale status timed out")]
    Timeout,
    /// The CLI exited with an error other than an unreachable service.
    #[error("tailscale status failed (exit code {code:?}): {stderr}")]
    CommandFailed {
        /// Process exit code, if it exited normally.
        code: Option<i32>,
        /// Trimmed standard error output.
        stderr: String,
    },
    /// Starting or reading from the CLI process failed.
    #[error("could not run tailscale: {0}")]
    Io(#[from] std::io::Error),
    /// The CLI's output was not the expected JSON.
    #[error("could not parse tailscale status: {0}")]
    Parse(#[from] serde_json::Error),
}

/// The local Tailscale client's state (`BackendState` in the JSON).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackendState {
    /// Connected to the tailnet; peers are usable.
    Running,
    /// Tailscale is turned off ("Disconnect" in the tray menu).
    Stopped,
    /// Logged out, or the login has expired.
    NeedsLogin,
    /// Logged in, but an admin must approve this machine.
    NeedsMachineAuth,
    /// Connecting.
    Starting,
    /// The service has not reported a state yet.
    NoState,
    /// A state this version does not know; holds the raw value.
    Other(String),
}

impl BackendState {
    fn from_raw(raw: &str) -> Self {
        match raw {
            "Running" => Self::Running,
            "Stopped" => Self::Stopped,
            "NeedsLogin" => Self::NeedsLogin,
            "NeedsMachineAuth" => Self::NeedsMachineAuth,
            "Starting" => Self::Starting,
            "NoState" | "" => Self::NoState,
            other => Self::Other(other.to_owned()),
        }
    }

    /// Whether peers can be reached right now.
    pub fn is_running(&self) -> bool {
        *self == Self::Running
    }
}

/// What the local Tailscale client knows about the tailnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailnetStatus {
    /// The client's state. Peers are only reachable when it is [`BackendState::Running`].
    pub state: BackendState,
    /// This PC's tailnet IPv4 address, if it has one.
    pub self_ip: Option<Ipv4Addr>,
    /// The tailnet's MagicDNS suffix, e.g. `example.ts.net`, if any.
    pub magic_dns_suffix: Option<String>,
    /// Health warnings from the client, e.g. "Tailscale is stopped."
    pub health: Vec<String>,
    /// Other machines in the tailnet, sorted by host name. Includes offline ones.
    pub peers: Vec<TailnetPeer>,
}

impl TailnetStatus {
    /// Peers that are online and have an IPv4 address: the ones worth probing.
    pub fn reachable_peers(&self) -> impl Iterator<Item = &TailnetPeer> {
        self.peers.iter().filter(|p| p.online && p.ipv4.is_some())
    }
}

/// Another machine in the tailnet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TailnetPeer {
    /// The machine's own host name, e.g. `office-pc`.
    pub host_name: String,
    /// Its MagicDNS name without the trailing dot, e.g. `office-pc.example.ts.net`; empty
    /// when MagicDNS is off.
    pub dns_name: String,
    /// Its tailnet IPv4 address (100.64.0.0/10 preferred), if it has one.
    pub ipv4: Option<Ipv4Addr>,
    /// Whether the coordination server currently sees it as connected.
    pub online: bool,
    /// Operating system as Tailscale reports it, e.g. `windows`, `linux`, `iOS`.
    pub os: String,
    /// When it was last seen, as the RFC 3339 string from Tailscale; `None` when never
    /// reported (Tailscale sends the zero time `0001-01-01T00:00:00Z` for that).
    pub last_seen: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawStatus {
    #[serde(default)]
    backend_state: String,
    #[serde(rename = "Self")]
    self_node: Option<RawNode>,
    #[serde(rename = "MagicDNSSuffix", default)]
    magic_dns_suffix: Option<String>,
    #[serde(default)]
    health: Option<Vec<String>>,
    #[serde(default)]
    peer: Option<HashMap<String, RawNode>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct RawNode {
    #[serde(default)]
    host_name: String,
    #[serde(rename = "DNSName", default)]
    dns_name: String,
    #[serde(rename = "TailscaleIPs", default)]
    tailscale_ips: Option<Vec<String>>,
    #[serde(default)]
    online: bool,
    #[serde(rename = "OS", default)]
    os: String,
    #[serde(default)]
    last_seen: Option<String>,
}

/// Parses the output of `tailscale status --json`.
///
/// Unknown fields are ignored and missing or `null` ones take defaults, so output from
/// newer or older Tailscale versions still parses.
pub fn parse_status(json: &str) -> Result<TailnetStatus, TailnetError> {
    let raw: RawStatus = serde_json::from_str(json)?;

    let mut peers: Vec<TailnetPeer> = raw
        .peer
        .unwrap_or_default()
        .into_values()
        .map(into_peer)
        .collect();
    peers.sort_by(|a, b| {
        a.host_name
            .to_lowercase()
            .cmp(&b.host_name.to_lowercase())
            .then(a.ipv4.cmp(&b.ipv4))
    });

    Ok(TailnetStatus {
        state: BackendState::from_raw(&raw.backend_state),
        self_ip: raw
            .self_node
            .as_ref()
            .and_then(|n| pick_ipv4(n.tailscale_ips.as_deref())),
        magic_dns_suffix: raw.magic_dns_suffix.filter(|s| !s.is_empty()),
        health: raw.health.unwrap_or_default(),
        peers,
    })
}

fn into_peer(node: RawNode) -> TailnetPeer {
    TailnetPeer {
        ipv4: pick_ipv4(node.tailscale_ips.as_deref()),
        dns_name: node.dns_name.trim_end_matches('.').to_owned(),
        host_name: node.host_name,
        online: node.online,
        os: node.os,
        last_seen: node
            .last_seen
            .filter(|t| !t.is_empty() && !t.starts_with("0001-01-01")),
    }
}

/// Picks the tailnet IPv4 address: the first in 100.64.0.0/10 (Tailscale's range), else the
/// first IPv4 address at all. IPv6 addresses are skipped.
fn pick_ipv4(ips: Option<&[String]>) -> Option<Ipv4Addr> {
    let v4: Vec<Ipv4Addr> = ips
        .unwrap_or_default()
        .iter()
        .filter_map(|s| s.parse().ok())
        .collect();
    v4.iter()
        .copied()
        .find(|ip| is_cgnat(*ip))
        .or_else(|| v4.first().copied())
}

fn is_cgnat(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 100 && (64..=127).contains(&b)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A running client with three peers: one online Windows PC, one offline Linux box, and an
    /// online phone whose IPv6 address is listed first.
    const RUNNING: &str = r#"{
      "Version": "1.76.6-t1234abcd",
      "TUN": true,
      "BackendState": "Running",
      "AuthURL": "",
      "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1234:5678"],
      "Self": {
        "ID": "nSELF1CNTRL", "PublicKey": "nodekey:aaaa", "HostName": "home-pc",
        "DNSName": "home-pc.example-tailnet.ts.net.", "OS": "windows", "UserID": 1,
        "TailscaleIPs": ["100.101.102.103", "fd7a:115c:a1e0::1234:5678"],
        "Online": true, "Active": false, "LastSeen": "0001-01-01T00:00:00Z", "ExitNode": false
      },
      "Health": [],
      "MagicDNSSuffix": "example-tailnet.ts.net",
      "CurrentTailnet": { "Name": "user@example.com", "MagicDNSSuffix": "example-tailnet.ts.net", "MagicDNSEnabled": true },
      "CertDomains": null,
      "Peer": {
        "nodekey:bbbb": {
          "ID": "nPEER1CNTRL", "PublicKey": "nodekey:bbbb", "HostName": "Office-PC",
          "DNSName": "office-pc.example-tailnet.ts.net.", "OS": "windows", "UserID": 1,
          "TailscaleIPs": ["100.88.1.2", "fd7a:115c:a1e0::aaaa:bbbb"],
          "Relay": "lhr", "CurAddr": "203.0.113.7:41641", "Online": true, "Active": true,
          "LastSeen": "2026-12-21T09:30:00Z", "RxBytes": 1024, "TxBytes": 2048
        },
        "nodekey:cccc": {
          "ID": "nPEER2CNTRL", "PublicKey": "nodekey:cccc", "HostName": "nas",
          "DNSName": "nas.example-tailnet.ts.net.", "OS": "linux", "UserID": 1,
          "TailscaleIPs": ["100.70.0.9"], "Online": false, "Active": false,
          "LastSeen": "2026-12-01T18:04:11Z"
        },
        "nodekey:dddd": {
          "ID": "nPEER3CNTRL", "PublicKey": "nodekey:dddd", "HostName": "phone",
          "DNSName": "phone.example-tailnet.ts.net.", "OS": "iOS", "UserID": 1,
          "TailscaleIPs": ["fd7a:115c:a1e0::dddd", "100.99.5.5"], "Online": true
        }
      },
      "User": { "1": { "ID": 1, "LoginName": "user@example.com", "DisplayName": "User" } }
    }"#;

    /// A logged-out client, shaped like real 1.7x output: `Peer` and IP lists are null.
    const NEEDS_LOGIN: &str = r#"{
      "Version": "1.76.6-t1234abcd", "TUN": true, "BackendState": "NeedsLogin",
      "AuthURL": "", "TailscaleIPs": null,
      "Self": {
        "ID": "", "PublicKey": "nodekey:0000", "HostName": "home-pc", "DNSName": "",
        "OS": "windows", "UserID": 0, "TailscaleIPs": null, "Online": false,
        "LastSeen": "0001-01-01T00:00:00Z"
      },
      "Health": ["Tailscale is stopped."],
      "MagicDNSSuffix": "", "CurrentTailnet": null, "Peer": null, "User": null
    }"#;

    #[test]
    fn parses_running_tailnet() {
        let s = parse_status(RUNNING).unwrap();
        assert_eq!(s.state, BackendState::Running);
        assert!(s.state.is_running());
        assert_eq!(s.self_ip, Some(Ipv4Addr::new(100, 101, 102, 103)));
        assert_eq!(
            s.magic_dns_suffix.as_deref(),
            Some("example-tailnet.ts.net")
        );
        assert!(s.health.is_empty());

        let names: Vec<&str> = s.peers.iter().map(|p| p.host_name.as_str()).collect();
        assert_eq!(
            names,
            ["nas", "Office-PC", "phone"],
            "sorted case-insensitively"
        );

        let office = &s.peers[1];
        assert_eq!(office.dns_name, "office-pc.example-tailnet.ts.net");
        assert_eq!(office.ipv4, Some(Ipv4Addr::new(100, 88, 1, 2)));
        assert!(office.online);
        assert_eq!(office.os, "windows");
        assert_eq!(office.last_seen.as_deref(), Some("2026-12-21T09:30:00Z"));

        let phone = &s.peers[2];
        assert_eq!(
            phone.ipv4,
            Some(Ipv4Addr::new(100, 99, 5, 5)),
            "IPv4 even when IPv6 comes first"
        );
        assert_eq!(phone.last_seen, None, "missing LastSeen");
    }

    #[test]
    fn reachable_peers_skips_offline() {
        let s = parse_status(RUNNING).unwrap();
        let reachable: Vec<&str> = s.reachable_peers().map(|p| p.host_name.as_str()).collect();
        assert_eq!(reachable, ["Office-PC", "phone"]);
    }

    #[test]
    fn parses_logged_out_client_with_nulls() {
        let s = parse_status(NEEDS_LOGIN).unwrap();
        assert_eq!(s.state, BackendState::NeedsLogin);
        assert!(!s.state.is_running());
        assert_eq!(s.self_ip, None);
        assert_eq!(s.magic_dns_suffix, None);
        assert_eq!(s.health, ["Tailscale is stopped."]);
        assert!(s.peers.is_empty());
        assert_eq!(s.reachable_peers().count(), 0);
    }

    #[test]
    fn maps_every_backend_state() {
        for (raw, want) in [
            ("Running", BackendState::Running),
            ("Stopped", BackendState::Stopped),
            ("NeedsLogin", BackendState::NeedsLogin),
            ("NeedsMachineAuth", BackendState::NeedsMachineAuth),
            ("Starting", BackendState::Starting),
            ("NoState", BackendState::NoState),
            ("", BackendState::NoState),
            (
                "InUseOtherUser",
                BackendState::Other("InUseOtherUser".into()),
            ),
        ] {
            let json = format!(r#"{{"BackendState": "{raw}"}}"#);
            assert_eq!(parse_status(&json).unwrap().state, want, "{raw:?}");
        }
    }

    #[test]
    fn tolerates_minimal_and_sparse_json() {
        let s = parse_status("{}").unwrap();
        assert_eq!(s.state, BackendState::NoState);
        assert!(s.peers.is_empty());

        // A peer with nothing but a host name.
        let s =
            parse_status(r#"{"BackendState":"Running","Peer":{"k":{"HostName":"bare"}}}"#).unwrap();
        let p = &s.peers[0];
        assert_eq!(
            (
                p.host_name.as_str(),
                p.ipv4,
                p.online,
                p.last_seen.as_deref()
            ),
            ("bare", None, false, None)
        );
    }

    #[test]
    fn rejects_non_json() {
        assert!(matches!(
            parse_status("failed to connect"),
            Err(TailnetError::Parse(_))
        ));
        assert!(matches!(parse_status(""), Err(TailnetError::Parse(_))));
    }

    #[test]
    fn ipv4_choice_prefers_tailnet_range() {
        let ips = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            pick_ipv4(Some(&ips(&["192.168.1.5", "100.64.0.1"]))),
            Some(Ipv4Addr::new(100, 64, 0, 1))
        );
        assert_eq!(
            pick_ipv4(Some(&ips(&["100.128.0.1", "100.127.255.254"]))),
            Some(Ipv4Addr::new(100, 127, 255, 254))
        );
        assert_eq!(
            pick_ipv4(Some(&ips(&["192.168.1.5"]))),
            Some(Ipv4Addr::new(192, 168, 1, 5)),
            "fallback"
        );
        assert_eq!(pick_ipv4(Some(&ips(&["fd7a::1", "garbage"]))), None);
        assert_eq!(pick_ipv4(None), None);
    }
}
