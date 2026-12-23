//! The app's network presence on the local network.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opendesk_transport::discovery::{self, Announcement};
use opendesk_transport::endpoint;
use quinn::Endpoint;
use serde::Serialize;
use tauri::{AppHandle, Manager};

use crate::state::AppState;

pub struct Lan {
    pub endpoint: Endpoint,
    pub port: u16,
    announce: Arc<Announcement>,
    responder: Mutex<Option<tokio::task::JoinHandle<()>>>,
    incoming: AtomicBool,
    discovery_ok: AtomicBool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct LanStatus {
    pub port: u16,
    pub accepting_requests: bool,
    pub discoverable: bool,
}

impl Lan {
    /// Binds the endpoint and starts accepting requests if allowed. Call inside the Tokio runtime.
    pub fn start(app: &AppHandle) -> Result<Arc<Lan>, String> {
        let st = app.state::<AppState>();
        let endpoint = endpoint::bind(None).map_err(|e| e.to_string())?;
        let port = endpoint.local_addr().map_err(|e| e.to_string())?.port();
        let announce = Arc::new(Announcement {
            device_id: st.identity.id,
            device_name: st.device_name.clone(),
            public_key: st.identity.public_key().to_bytes(),
            session_port: port,
        });
        let lan = Arc::new(Lan {
            endpoint: endpoint.clone(),
            port,
            announce,
            responder: Mutex::new(None),
            incoming: AtomicBool::new(false),
            discovery_ok: AtomicBool::new(false),
        });
        lan.set_incoming(st.settings().allow_incoming)?;
        tauri::async_runtime::spawn(super::host::accept_loop(app.clone(), endpoint));
        tracing::info!(port, "listening on the local network");
        Ok(lan)
    }

    /// Turns incoming requests (and LAN discoverability) on or off. Outgoing connections
    /// always work.
    pub fn set_incoming(&self, enabled: bool) -> Result<(), String> {
        let mut responder = self.responder.lock().unwrap_or_else(|p| p.into_inner());
        if enabled {
            self.endpoint.set_server_config(Some(endpoint::server_config().map_err(|e| e.to_string())?));
            if responder.is_none() {
                match discovery::spawn_responder(self.announce.clone()) {
                    Ok(h) => {
                        *responder = Some(h);
                        self.discovery_ok.store(true, Ordering::Relaxed);
                    }
                    Err(e) => {
                        // Connecting by IP address still works without discovery.
                        tracing::warn!("LAN discovery unavailable: {e}");
                        self.discovery_ok.store(false, Ordering::Relaxed);
                    }
                }
            }
        } else {
            self.endpoint.set_server_config(None);
            if let Some(h) = responder.take() {
                h.abort();
            }
            self.discovery_ok.store(false, Ordering::Relaxed);
        }
        self.incoming.store(enabled, Ordering::Relaxed);
        Ok(())
    }

    pub fn status(&self) -> LanStatus {
        LanStatus {
            port: self.port,
            accepting_requests: self.incoming.load(Ordering::Relaxed),
            discoverable: self.discovery_ok.load(Ordering::Relaxed),
        }
    }
}
