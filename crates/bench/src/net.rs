//! Host and controller QUIC endpoints on loopback, optionally with netsim in between.
//!
//! Everything binds 127.0.0.1 only. A wildcard (0.0.0.0) socket from a new exe can make
//! Windows show a firewall dialog, which this tool must never do.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use std::sync::Arc;

use opendesk_netsim::proxy::{Proxy, ProxyConfig};
use opendesk_transport::endpoint;
use quinn::{Connection, Endpoint};

/// A connected host/controller pair. Keeps the endpoints and the proxy alive.
pub struct Link {
    pub host: Connection,
    pub controller: Connection,
    _host_endpoint: Endpoint,
    _controller_endpoint: Endpoint,
    proxy: Option<Arc<Proxy>>,
}

fn loopback_any_port() -> SocketAddr {
    SocketAddr::from((Ipv4Addr::LOCALHOST, 0))
}

/// The host (server) and controller (client) endpoints, both on 127.0.0.1 with the
/// transport's real TLS and flow-control settings.
fn loopback_endpoints() -> Result<(Endpoint, Endpoint), String> {
    let host = endpoint::bind_exact(loopback_any_port()).map_err(|e| e.to_string())?;
    let controller = endpoint::client_on(loopback_any_port()).map_err(|e| e.to_string())?;
    for ep in [&host, &controller] {
        ensure_loopback(ep.local_addr().map_err(|e| e.to_string())?)?;
    }
    Ok((host, controller))
}

/// netsim settings for a preset name. `passthrough` is netsim with no impairment at all, to
/// measure the proxy's own cost.
pub fn impairments(
    name: &str,
) -> Option<(opendesk_netsim::Impairment, opendesk_netsim::Impairment)> {
    if name == PASSTHROUGH {
        return Some(Default::default());
    }
    opendesk_netsim::preset(name)
}

/// Preset name for netsim without impairment.
pub const PASSTHROUGH: &str = "passthrough";

/// Refuses anything that is not a loopback address (a guard against future changes).
fn ensure_loopback(addr: SocketAddr) -> Result<(), String> {
    if addr.ip().is_loopback() {
        Ok(())
    } else {
        Err(format!("refusing to use non-loopback address {addr}"))
    }
}

impl Link {
    /// The netsim proxy, if the run uses one (for `--preset-schedule`).
    pub fn proxy(&self) -> Option<Arc<Proxy>> {
        self.proxy.clone()
    }

    /// Binds both endpoints, starts netsim with `preset` if given, and connects.
    pub async fn open(preset: Option<&str>) -> Result<Link, String> {
        let (host_ep, ctl_ep) = loopback_endpoints()?;
        let target = host_ep.local_addr().map_err(|e| e.to_string())?;
        let proxy = match preset {
            Some(name) => {
                let (upstream, downstream) =
                    impairments(name).ok_or_else(|| format!("unknown preset `{name}`"))?;
                let cfg = ProxyConfig {
                    listen: loopback_any_port(),
                    target,
                    upstream,
                    downstream,
                    seed: 1,
                };
                Some(
                    Proxy::start(cfg)
                        .await
                        .map_err(|e| format!("netsim: {e}"))?,
                )
            }
            None => None,
        };
        let dial = proxy.as_ref().map_or(target, Proxy::local_addr);
        ensure_loopback(dial)?;
        let accept = {
            let host_ep = host_ep.clone();
            tokio::spawn(async move {
                let incoming = host_ep.accept().await.ok_or("the host endpoint closed")?;
                incoming.await.map_err(|e| e.to_string())
            })
        };
        let controller = endpoint::connect(&ctl_ep, dial, Duration::from_secs(15))
            .await
            .map_err(|e| e.to_string())?;
        let host = accept.await.map_err(|e| e.to_string())??;
        Ok(Link {
            host,
            controller,
            _host_endpoint: host_ep,
            _controller_endpoint: ctl_ep,
            proxy: proxy.map(Arc::new),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_loopback_is_accepted() {
        assert!(ensure_loopback("127.0.0.1:5000".parse().unwrap()).is_ok());
        assert!(ensure_loopback("[::1]:5000".parse().unwrap()).is_ok());
        assert!(ensure_loopback("0.0.0.0:5000".parse().unwrap()).is_err());
        assert!(ensure_loopback("192.168.1.2:5000".parse().unwrap()).is_err());
    }
}
