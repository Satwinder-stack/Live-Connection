//! Clipboard sync for one session, used by both roles.
//!
//! While the host's user allows it (`Permissions::clipboard`), text copied on either computer
//! is sent to the other and put on its clipboard. Nothing already on the clipboard when the
//! session starts or the permission is turned on is sent; only new copies are.

use opendesk_clipboard::{ClipboardContent, ClipboardError, DEFAULT_POLL_INTERVAL, Watcher};
use opendesk_proto::MAX_CLIPBOARD_BYTES;
use tokio::sync::mpsc;

/// Watches the local clipboard while enabled and forwards copied text to `out`.
pub struct ClipboardSync {
    watcher: Option<Watcher>,
    out: mpsc::Sender<String>,
}

impl ClipboardSync {
    /// Returns the sync (initially off) and the receiver of locally copied text.
    pub fn new() -> (Self, mpsc::Receiver<String>) {
        let (out, rx) = mpsc::channel(4);
        (ClipboardSync { watcher: None, out }, rx)
    }

    /// Starts or stops watching to match the permission.
    pub fn set_enabled(&mut self, on: bool) {
        match (on, self.watcher.is_some()) {
            (true, false) => {
                let out = self.out.clone();
                match Watcher::start(DEFAULT_POLL_INTERVAL, move |change| match change {
                    Ok(ClipboardContent::Text(text)) if text.len() <= MAX_CLIPBOARD_BYTES => {
                        // Only the length is logged, never the text.
                        tracing::debug!(len = text.len(), "clipboard copy sent to the other computer");
                        // A full queue means the network is behind; the newest copy wins next time.
                        let _ = out.try_send(text);
                    }
                    Ok(_) => tracing::debug!("clipboard content not synced (too large or unsupported)"),
                    Err(ClipboardError::TooLarge { size, .. }) => {
                        tracing::info!(size, "copied text is too large to sync")
                    }
                    Err(e) => tracing::debug!("clipboard watch: {e}"),
                }) {
                    Ok(w) => self.watcher = Some(w),
                    Err(e) => tracing::warn!("clipboard sync unavailable: {e}"),
                }
            }
            (false, true) => self.watcher = None, // drop stops the thread
            _ => {}
        }
    }
}

/// Puts text received from the other computer on the local clipboard (off the async runtime;
/// the clipboard can be briefly held by another app).
pub fn apply_remote(text: String) {
    if text.len() > MAX_CLIPBOARD_BYTES {
        tracing::warn!(len = text.len(), "ignored oversized clipboard text from the other computer");
        return;
    }
    tracing::debug!(len = text.len(), "clipboard text received from the other computer");
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(e) = opendesk_clipboard::write(&ClipboardContent::Text(text)) {
            tracing::info!("could not set the clipboard: {e}");
        }
    });
}
