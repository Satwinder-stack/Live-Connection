//! Tailscale integration (ADR-004): read the local Tailscale client's view of the tailnet so
//! the UI can show its state and online devices, and so device IDs can be found on peers
//! that LAN broadcasts don't reach. Connected never changes Tailscale's configuration.

use std::net::IpAddr;
use std::time::Duration;

use opendesk_tailnet::{BackendState, TailnetError};
use serde::Serialize;

/// Tailscale state as the UI shows it.
#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TailnetView {
    /// `running`, `stopped`, `needsLogin`, `needsApproval`, `starting`, `notInstalled`,
    /// `serviceDown` or `error`.
    pub state: &'static str,
    /// Extra detail for `error` and `serviceDown`.
    pub message: Option<String>,
    pub self_ip: Option<String>,
    pub peers: Vec<PeerView>,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct PeerView {
    pub name: String,
    pub dns_name: String,
    pub ip: Option<String>,
    pub online: bool,
    pub os: String,
}

/// Reads the tailnet. Blocks for at most the CLI timeout, so call it off the async runtime.
pub fn view() -> TailnetView {
    let empty = |state: &'static str, message: Option<String>| TailnetView { state, message, self_ip: None, peers: vec![] };
    match opendesk_tailnet::status() {
        Ok(s) => {
            let state = match s.state {
                BackendState::Running => "running",
                BackendState::Stopped => "stopped",
                BackendState::NeedsLogin => "needsLogin",
                BackendState::NeedsMachineAuth => "needsApproval",
                BackendState::Starting | BackendState::NoState => "starting",
                BackendState::Other(_) => "error",
            };
            TailnetView {
                state,
                message: None,
                self_ip: s.self_ip.map(|ip| ip.to_string()),
                peers: s
                    .peers
                    .into_iter()
                    .map(|p| PeerView {
                        name: p.host_name,
                        dns_name: p.dns_name,
                        ip: p.ipv4.map(|ip| ip.to_string()),
                        online: p.online,
                        os: p.os,
                    })
                    .collect(),
            }
        }
        Err(TailnetError::NotInstalled) => empty("notInstalled", None),
        Err(TailnetError::ServiceUnavailable(_)) => empty("serviceDown", None),
        Err(e) => {
            tracing::warn!("reading Tailscale status failed: {e}");
            empty("error", Some(e.to_string()))
        }
    }
}

/// Addresses of online tailnet peers, for unicast discovery. Empty when Tailscale isn't
/// running or doesn't answer within `timeout`.
pub async fn reachable_peer_ips(timeout: Duration) -> Vec<IpAddr> {
    let task = tokio::task::spawn_blocking(|| {
        let s = opendesk_tailnet::status().ok()?;
        s.state.is_running().then(|| s.reachable_peers().filter_map(|p| p.ipv4).map(IpAddr::V4).collect::<Vec<_>>())
    });
    match tokio::time::timeout(timeout, task).await {
        Ok(Ok(Some(ips))) => ips,
        _ => vec![],
    }
}
