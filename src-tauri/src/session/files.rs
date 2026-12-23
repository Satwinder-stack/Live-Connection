//! File transfer, controller to host.
//!
//! The controller picks files in a dialog opened by Rust (the session window's webview never
//! names local paths, so a compromised viewer cannot send arbitrary files) and sends them over
//! a new QUIC bidirectional stream per transfer. The host accepts only while its user allows
//! it (`Permissions::files`) and saves into `Downloads\Connected`. Received files are never
//! opened or run. Paths are sanitized, partial files keep a `.connected-part` suffix until
//! their SHA-256 matches, and nothing is overwritten (see `opendesk_filetransfer`).
//!
//! Progress goes as `transfer-progress` events to the red bar and the session's own window.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use opendesk_filetransfer::{CancelToken, Offer, Progress, ReceiveOptions, SendPlan, TransferError};
use opendesk_proto::Permissions;
use quinn::Connection;
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::watch;
use tokio::task::JoinSet;

/// Most bytes accepted in one transfer (a guard against filling the host's disk).
const MAX_TOTAL_BYTES: u64 = 100 * 1024 * 1024 * 1024;
/// The sender must make its offer promptly after opening the stream.
const OFFER_TIMEOUT: Duration = Duration::from_secs(10);
/// Progress events per transfer are limited to about five a second.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);

#[derive(Serialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum TransferState {
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TransferView {
    pub session_id: u64,
    pub transfer_id: u64,
    /// `outgoing` (this computer sends) or `incoming`.
    pub direction: &'static str,
    /// "report.pdf" or "report.pdf and 3 more".
    pub label: String,
    pub bytes_done: u64,
    pub total_bytes: u64,
    pub files_done: u32,
    pub total_files: u32,
    pub state: TransferState,
    pub message: Option<String>,
    /// Incoming: the folder the files are saved in.
    pub folder: Option<String>,
}

/// Cancel switches of running transfers, by (session, transfer).
static RUNNING: LazyLock<Mutex<HashMap<(u64, u64), CancelToken>>> = LazyLock::new(Default::default);
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn running() -> std::sync::MutexGuard<'static, HashMap<(u64, u64), CancelToken>> {
    RUNNING.lock().unwrap_or_else(|p| p.into_inner())
}

/// Cancels one transfer of a session. Errors if it is not running.
pub fn cancel(session_id: u64, transfer_id: u64) -> Result<(), String> {
    running().get(&(session_id, transfer_id)).ok_or("That transfer has already finished.")?.cancel();
    Ok(())
}

/// Cancels every transfer of a session (it ended, or the permission was revoked).
pub fn cancel_session(session_id: u64) {
    for ((s, _), t) in running().iter() {
        if *s == session_id {
            t.cancel();
        }
    }
}

/// Removes the token when the transfer ends, however it ends.
struct Registered(u64, u64);
impl Registered {
    fn new(session_id: u64, transfer_id: u64, token: &CancelToken) -> Self {
        running().insert((session_id, transfer_id), token.clone());
        Registered(session_id, transfer_id)
    }
}
impl Drop for Registered {
    fn drop(&mut self) {
        running().remove(&(self.0, self.1));
    }
}

fn label_for(offer: &Offer) -> String {
    let first = offer.files.first().map(|f| f.relative_path.rsplit('/').next().unwrap_or("").to_string()).unwrap_or_default();
    let first = opendesk_proto::sanitize_display_name(&first);
    match offer.files.len() {
        0 | 1 => first,
        n => format!("{first} and {} more", n - 1),
    }
}

/// Only the windows that show transfers hear of them: the host's red bar and the
/// controller's own session window, not every window of the app.
fn emit_progress(app: &AppHandle, view: &TransferView) {
    let _ = app.emit_to("indicator", "transfer-progress", view);
    let _ = app.emit_to(crate::windows::session_label(view.session_id).as_str(), "transfer-progress", view);
}

/// Emits progress, throttled, always letting state changes through.
struct Reporter {
    app: AppHandle,
    view: TransferView,
    last: Option<Instant>,
}

impl Reporter {
    fn progress(&mut self, p: Progress) {
        self.view.bytes_done = p.bytes_done;
        self.view.total_bytes = p.total_bytes;
        self.view.files_done = p.files_done;
        self.view.total_files = p.total_files;
        if self.last.is_none_or(|t| t.elapsed() >= PROGRESS_INTERVAL) {
            self.last = Some(Instant::now());
            emit_progress(&self.app, &self.view);
        }
    }

    fn finish(mut self, state: TransferState, message: Option<String>) {
        self.view.state = state;
        self.view.message = message;
        emit_progress(&self.app, &self.view);
    }
}

fn outcome(e: &TransferError) -> (TransferState, String) {
    match e {
        TransferError::CancelledLocally => (TransferState::Cancelled, "Cancelled".into()),
        TransferError::CancelledByPeer => (TransferState::Cancelled, "Cancelled by the other computer".into()),
        // The peer's reason text is not shown (it could say anything); the common cases are
        // a revoked permission or a full disk.
        // Our own constant, matched exactly: the only rejection text worth showing.
        TransferError::Rejected(r) if r == opendesk_filetransfer::VERSION_MISMATCH => {
            (TransferState::Failed, opendesk_filetransfer::VERSION_MISMATCH.into())
        }
        TransferError::Rejected(_) => (TransferState::Failed, "The other computer did not accept the files".into()),
        TransferError::PeerFailed { .. } => (TransferState::Failed, "The other computer could not save the files".into()),
        other => (TransferState::Failed, other.to_string()),
    }
}

// ---- controller: send -------------------------------------------------------------------

/// Sends `paths` to the host over a new stream. Returns the transfer id at once; progress
/// and the result arrive as events.
pub fn start_send(app: &AppHandle, conn: Connection, session_id: u64, paths: Vec<PathBuf>) -> Result<u64, String> {
    let transfer_id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let plan = SendPlan::new(transfer_id, &paths).map_err(|e| e.to_string())?;
    let mut reporter = Reporter {
        app: app.clone(),
        view: TransferView {
            session_id,
            transfer_id,
            direction: "outgoing",
            label: label_for(plan.offer()),
            bytes_done: 0,
            total_bytes: plan.offer().total_size,
            files_done: 0,
            total_files: plan.offer().files.len() as u32,
            state: TransferState::Running,
            message: None,
            folder: None,
        },
        last: None,
    };
    emit_progress(app, &reporter.view);
    let token = CancelToken::new();
    let reg = Registered::new(session_id, transfer_id, &token);
    tauri::async_runtime::spawn(async move {
        let _reg = reg;
        let result = async {
            // Waits here while the host's stream limit is reached (other transfers running).
            let (mut send, mut recv) = tokio::select! {
                s = conn.open_bi() => s.map_err(|e| TransferError::Protocol(e.to_string()))?,
                () = token.cancelled() => return Err(TransferError::CancelledLocally),
            };
            let r = opendesk_filetransfer::send(&mut recv, &mut send, plan, &token, |p| reporter.progress(p)).await;
            let _ = send.finish();
            r
        }
        .await;
        match result {
            Ok(()) => {
                tracing::info!(session = session_id, transfer = transfer_id, "files sent");
                reporter.finish(TransferState::Done, None)
            }
            Err(e) => {
                tracing::info!(session = session_id, transfer = transfer_id, "file transfer ended: {e}");
                let (state, msg) = outcome(&e);
                reporter.finish(state, Some(msg))
            }
        }
    });
    Ok(transfer_id)
}

// ---- host: receive ----------------------------------------------------------------------

fn destination(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().download_dir().map_err(|e| e.to_string())?.join("Connected");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Host side: accepts transfer streams for the whole session. Each transfer is checked against
/// the files permission when it starts, and revoking the permission cancels the running ones.
/// Never returns; dropping it aborts the transfers (their partial files stay for a resume).
pub async fn receive_loop(app: AppHandle, conn: Connection, session_id: u64, mut perms: watch::Receiver<Permissions>) {
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            stream = conn.accept_bi() => {
                let Ok((send, recv)) = stream else {
                    // Connection gone; the session notices and ends.
                    std::future::pending::<()>().await;
                    return;
                };
                tasks.spawn(receive_one(app.clone(), session_id, send, recv, perms.clone()));
            }
            changed = perms.changed() => {
                if changed.is_err() {
                    std::future::pending::<()>().await;
                }
                if !perms.borrow_and_update().files {
                    cancel_session(session_id);
                }
            }
            Some(_) = tasks.join_next(), if !tasks.is_empty() => {}
        }
    }
}

/// Receives one transfer. The files permission is read when the offer arrives, not when the
/// stream was opened (a sender could open streams while allowed and offer after a revoke), and
/// again once the transfer is registered, so a revoke at any point stops it: before
/// registration by these checks, after it by `cancel_session` and the watch below.
async fn receive_one(
    app: AppHandle,
    session_id: u64,
    mut send: quinn::SendStream,
    mut recv: quinn::RecvStream,
    mut perms: watch::Receiver<Permissions>,
) {
    let offer = match tokio::time::timeout(OFFER_TIMEOUT, opendesk_filetransfer::read_offer(&mut recv)).await {
        Ok(Ok(o)) => o,
        Ok(Err(TransferError::VersionMismatch)) => {
            // A newer sender: tell it why instead of just closing the stream (the offer's
            // transfer id couldn't be read, hence 0).
            tracing::info!(session = session_id, "file offer from a different Connected version");
            let _ = opendesk_filetransfer::reject(&mut send, 0, opendesk_filetransfer::VERSION_MISMATCH).await;
            let _ = send.finish();
            return;
        }
        Ok(Err(e)) => return tracing::info!(session = session_id, "bad file offer: {e}"),
        Err(_) => return tracing::info!(session = session_id, "file offer timed out"),
    };
    if !perms.borrow_and_update().files {
        tracing::info!(session = session_id, "refused files: not allowed");
        let _ = opendesk_filetransfer::reject(&mut send, offer.transfer_id, "File transfer is not allowed").await;
        let _ = send.finish();
        return;
    }
    let dest = match destination(&app) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!("no folder for received files: {e}");
            let _ = opendesk_filetransfer::reject(&mut send, offer.transfer_id, "No folder to save files in").await;
            let _ = send.finish();
            return;
        }
    };
    let transfer_id = offer.transfer_id;
    let mut reporter = Reporter {
        app: app.clone(),
        view: TransferView {
            session_id,
            transfer_id,
            direction: "incoming",
            label: label_for(&offer),
            bytes_done: 0,
            total_bytes: offer.total_size,
            files_done: 0,
            total_files: offer.files.len() as u32,
            state: TransferState::Running,
            message: None,
            folder: Some(dest.display().to_string()),
        },
        last: None,
    };
    let token = CancelToken::new();
    // The sender chooses the id; a duplicate within the session is refused.
    if running().contains_key(&(session_id, transfer_id)) {
        let _ = opendesk_filetransfer::reject(&mut send, transfer_id, "Duplicate transfer").await;
        return;
    }
    let _reg = Registered::new(session_id, transfer_id, &token);
    // A revoke between the check above and registering would have missed this transfer.
    if !perms.borrow_and_update().files {
        tracing::info!(session = session_id, "refused files: permission revoked");
        let _ = opendesk_filetransfer::reject(&mut send, transfer_id, "File transfer is not allowed").await;
        let _ = send.finish();
        return;
    }
    // Received files carry Mark-of-the-Web / quarantine (ReceiveOptions::mark_downloaded).
    // Partial files are keyed to the sender's (handshake-proven) device ID, so only it can
    // resume them. The session is registered before its file receiver starts.
    let Some(sender) = app.state::<crate::state::AppState>().sessions.get(session_id).map(|s| s.peer_device_id) else {
        let _ = opendesk_filetransfer::reject(&mut send, transfer_id, "Session ended").await;
        let _ = send.finish();
        return;
    };
    let options = ReceiveOptions { max_total_bytes: MAX_TOTAL_BYTES, sender, ..ReceiveOptions::default() };
    let result = {
        let receiving =
            opendesk_filetransfer::receive(&mut recv, &mut send, &offer, &dest, &options, &token, |p| reporter.progress(p));
        tokio::pin!(receiving);
        // Belt and braces next to cancel_session: this transfer watches the permission itself.
        let revoked = async {
            loop {
                if perms.changed().await.is_err() {
                    return std::future::pending::<()>().await;
                }
                if !perms.borrow_and_update().files {
                    return;
                }
            }
        };
        tokio::select! {
            r = &mut receiving => r,
            // Cancelled through the token, so the sender is told and the transfer ends cleanly.
            () = revoked => {
                token.cancel();
                receiving.await
            }
        }
    };
    let _ = send.finish();
    match result {
        Ok(saved) => {
            tracing::info!(session = session_id, files = saved.len(), "files received");
            reporter.finish(TransferState::Done, None)
        }
        Err(e) => {
            tracing::info!(session = session_id, "receiving files ended: {e}");
            let (state, msg) = outcome(&e);
            reporter.finish(state, Some(msg))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_version_mismatch_rejection_is_shown_verbatim() {
        let vm = opendesk_filetransfer::VERSION_MISMATCH;
        assert_eq!(outcome(&TransferError::Rejected(vm.into())).1, vm);
        assert_eq!(outcome(&TransferError::VersionMismatch).1, vm);
        let other = outcome(&TransferError::Rejected("Click here to win".into())).1;
        assert_eq!(other, "The other computer did not accept the files");
    }
}
