//! Host side on systems where Connected can't be controlled yet (macOS for now).
//!
//! The listener still runs, so another computer that tries to connect gets a clear answer
//! instead of a timeout: the handshake completes (both sides prove their identity as usual),
//! then the request is declined with [`NOT_SUPPORTED`]. Nothing is captured and no input is
//! ever injected here. The attempt is recorded in the connection history.

use std::sync::Arc;
use std::time::Duration;

use opendesk_core::history::{self, Direction};
use opendesk_proto::{Control, Role};
use opendesk_transport::session;
use quinn::{Endpoint, Incoming};
use tauri::{AppHandle, Manager};
use tokio::sync::Semaphore;

use crate::state::AppState;

pub const NOT_SUPPORTED: &str = "This Mac can't be controlled yet. Connected on macOS can only control other computers for now.";
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Unauthenticated connections handled at once; more are refused outright.
const MAX_PENDING: usize = 4;

pub async fn accept_loop(app: AppHandle, endpoint: Endpoint) {
    let slots = Arc::new(Semaphore::new(MAX_PENDING));
    while let Some(incoming) = endpoint.accept().await {
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            incoming.refuse();
            continue;
        };
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = decline(app, incoming).await {
                tracing::info!("incoming connection closed: {e}");
            }
            drop(slot);
        });
    }
}

async fn decline(app: AppHandle, incoming: Incoming) -> Result<(), String> {
    let st = app.state::<AppState>();
    let prove = async {
        let conn = incoming.await.map_err(|e| e.to_string())?;
        let (mut writer, mut reader) = session::accept_control(&conn).await.map_err(|e| e.to_string())?;
        let peer =
            session::handshake(&conn, Role::Host, &st.identity, &st.device_name, &st.version, &mut writer, &mut reader)
                .await
                .map_err(|e| e.to_string())?;
        Ok::<_, String>((conn, writer, peer))
    };
    let (conn, mut writer, peer) = tokio::time::timeout(HANDSHAKE_TIMEOUT, prove)
        .await
        .map_err(|_| "the peer did not complete the handshake in time".to_string())??;
    tracing::info!(peer = %peer.device_id, "declined a request to control this computer (not supported on this OS)");
    {
        let db = st.db();
        if let Ok(h) = history::record_start(&db, peer.device_id, Some(&peer.device_name), Direction::Incoming) {
            let _ = history::record_end(&db, h, "rejected", 0);
        }
    }
    let _ = writer.send(&Control::Rejected { reason: NOT_SUPPORTED.into() }).await;
    writer.bye("rejected").await;
    let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
    conn.close(0u32.into(), b"rejected");
    Ok(())
}

/// Nothing to forget: this platform never hosts, so it holds no resume grants.
pub fn forget_unattended_resumes() {}
