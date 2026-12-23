//! Clipboard sync for remote sessions: read, write and watch the local clipboard.
//!
//! Windows and macOS share this API; other platforms get [`ClipboardError::Unsupported`].
//!
//! # macOS
//!
//! The `mac` module uses the general `NSPasteboard` (`NSPasteboardTypeString`) through
//! `objc2-app-kit`: `stringForType`, `clearContents` + `setString:forType:`, and `changeCount`
//! for the watcher. NSPasteboard is not a main-thread-only class (objc2 does not mark it
//! `MainThreadOnly`) and the general pasteboard may be used from any thread, so the watcher
//! thread polls it directly. Every call runs inside an autorelease pool, because the watcher
//! thread has none of its own. macOS text uses LF, so [`write`] does not convert line endings
//! there.
//!
//! # Approach (Windows)
//!
//! This crate calls the Win32 clipboard API directly through the `windows` crate
//! (`OpenClipboard`, `GetClipboardData`, `SetClipboardData`, `GetClipboardSequenceNumber`).
//! `windows` 0.101 is already in the workspace for `opendesk-input`, so this adds no new
//! third-party code, and the unsafe surface is small (one format, `CF_UNICODETEXT`) and kept in
//! the `win` module. A wrapper crate such as `clipboard-win` would save about 100 lines, but it
//! would add a dependency for that small gain.
//!
//! # Model
//!
//! - [`read`] returns the clipboard's text, with line endings normalised to LF (`\n`), the
//!   platform-neutral form to send over the wire.
//! - [`write`] converts line endings to CRLF (what Windows apps expect) and replaces the clipboard.
//! - [`Watcher`] polls the clipboard sequence number on a background thread and reports local
//!   changes. It never reports changes made by [`write`], so remote → local → remote echo loops
//!   cannot happen.
//! - Text larger than [`MAX_TEXT_BYTES`] (UTF-8) is refused with [`ClipboardError::TooLarge`]
//!   in both directions.
//!
//! Only text is supported for now. [`ClipboardContent`] is `#[non_exhaustive]` so that images
//! (and later files) can be added without breaking callers.

mod echo;
#[cfg(target_os = "macos")]
mod mac;
mod text;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
use mac as sys;
#[cfg(windows)]
use win as sys;

use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

pub use text::{MAX_TEXT_BYTES, check_size, to_crlf, to_lf};

/// Content of the clipboard in a form that can be synchronised.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[non_exhaustive]
pub enum ClipboardContent {
    /// Unicode text. Line endings are LF when produced by [`read`]; [`write`] accepts any.
    Text(String),
}

/// Errors from clipboard operations.
#[derive(Debug, thiserror::Error)]
pub enum ClipboardError {
    /// The content exceeds the sync limit ([`MAX_TEXT_BYTES`] for text).
    #[error("clipboard content is too large ({size} bytes, limit {limit})")]
    TooLarge {
        /// Size of the content in bytes (UTF-8 for text). For clipboard data refused before
        /// decoding, this is a lower bound.
        size: usize,
        /// The limit that was exceeded.
        limit: usize,
    },
    /// Another application kept the clipboard open, even after a few retries.
    #[error("the clipboard is in use by another application")]
    Busy,
    /// A Windows clipboard call failed.
    #[error("clipboard error: {0}")]
    Os(String),
    /// Clipboard access is not implemented on this platform.
    #[error("clipboard access is not supported on this platform")]
    Unsupported,
}

/// Reads the clipboard.
///
/// Returns `Ok(None)` when the clipboard holds nothing this crate can sync (empty, or only
/// non-text formats). Text comes back with LF line endings.
///
/// # Errors
///
/// [`ClipboardError::TooLarge`] if the text exceeds [`MAX_TEXT_BYTES`];
/// [`ClipboardError::Busy`] if another application holds the clipboard open;
/// [`ClipboardError::Os`] for other Windows failures.
pub fn read() -> Result<Option<ClipboardContent>, ClipboardError> {
    #[cfg(any(windows, target_os = "macos"))]
    {
        let Some(raw) = sys::read_text(MAX_TEXT_BYTES)? else {
            return Ok(None);
        };
        let content = ClipboardContent::Text(to_lf(&raw));
        check_size(&content)?;
        Ok(Some(content))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err(ClipboardError::Unsupported)
    }
}

/// Replaces the clipboard with `content`, converting text to the platform's line endings
/// (CRLF on Windows, LF on macOS).
///
/// A running [`Watcher`] will not report this change.
///
/// # Errors
///
/// [`ClipboardError::TooLarge`] if the content exceeds the limit (nothing is written);
/// [`ClipboardError::Busy`] or [`ClipboardError::Os`] if Windows refuses the write.
pub fn write(content: &ClipboardContent) -> Result<(), ClipboardError> {
    check_size(content)?;
    #[cfg(any(windows, target_os = "macos"))]
    {
        let ClipboardContent::Text(text) = content;
        // Record the content before touching the clipboard, so a watcher that reads it in the
        // window between our close and `record_own_seq` still recognises it as ours.
        echo::global().record_own_content(content);
        sys::write_text(&sys::native_line_endings(text))?;
        echo::global().record_own_seq(sys::sequence_number());
        Ok(())
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        Err(ClipboardError::Unsupported)
    }
}

/// Default polling interval for [`Watcher::start`].
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Background watcher that reports local clipboard changes.
///
/// It polls a change counter (`GetClipboardSequenceNumber` on Windows, `NSPasteboard.changeCount`
/// on macOS; both cheap) and only reads the clipboard when that number changes. It skips:
/// - changes made by this process's [`write`] (echo suppression);
/// - content identical to the last content reported or written;
/// - content this crate cannot sync (non-text formats).
///
/// What is on the clipboard when the watcher starts is **not** reported. Nothing is shared
/// until the user copies something during the session. Call [`read`] for an initial sync.
///
/// The thread stops when the watcher is dropped or [`Watcher::stop`] is called.
pub struct Watcher {
    stop_tx: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Watcher {
    /// Starts watching on a new thread, polling every `interval`.
    ///
    /// `on_change` runs on the watcher thread with each new local content, or with an error
    /// the session may want to show (for example [`ClipboardError::TooLarge`] when the user
    /// copies a huge text). [`ClipboardError::Busy`] is not reported: the read is retried on
    /// the next poll.
    ///
    /// # Errors
    ///
    /// Returns an error if the thread cannot be spawned, or [`ClipboardError::Unsupported`]
    /// on platforms other than Windows and macOS.
    pub fn start<F>(interval: Duration, on_change: F) -> Result<Watcher, ClipboardError>
    where
        F: FnMut(Result<ClipboardContent, ClipboardError>) + Send + 'static,
    {
        #[cfg(any(windows, target_os = "macos"))]
        {
            let (stop_tx, stop_rx) = mpsc::channel::<()>();
            let thread = std::thread::Builder::new()
                .name("opendesk-clipboard-watch".into())
                .spawn(move || watch_loop(interval, &stop_rx, on_change))
                .map_err(|e| ClipboardError::Os(format!("spawn watcher thread: {e}")))?;
            Ok(Watcher {
                stop_tx: Some(stop_tx),
                thread: Some(thread),
            })
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (interval, on_change);
            Err(ClipboardError::Unsupported)
        }
    }

    /// Stops the watcher and waits for its thread to finish (at most one callback).
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        // Dropping the sender wakes the thread immediately (recv_timeout → Disconnected).
        self.stop_tx.take();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::warn!("clipboard watcher thread panicked");
        }
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(any(windows, target_os = "macos"))]
fn watch_loop<F>(interval: Duration, stop_rx: &mpsc::Receiver<()>, mut on_change: F)
where
    F: FnMut(Result<ClipboardContent, ClipboardError>),
{
    let mut last_seq = sys::sequence_number();
    loop {
        match stop_rx.recv_timeout(interval) {
            Err(RecvTimeoutError::Timeout) => {}
            Ok(()) | Err(RecvTimeoutError::Disconnected) => return,
        }
        let seq = sys::sequence_number();
        if seq == last_seq {
            continue;
        }
        if echo::global().is_own_seq(seq) {
            last_seq = seq;
            continue;
        }
        match read() {
            // Keep last_seq so the read is retried on the next poll.
            Err(ClipboardError::Busy) => continue,
            Ok(Some(content)) => {
                last_seq = seq;
                if echo::global().should_report(&content) {
                    on_change(Ok(content));
                }
            }
            Ok(None) => last_seq = seq,
            Err(e) => {
                last_seq = seq;
                on_change(Err(e));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_refuses_oversized_text_before_touching_clipboard() {
        let big = ClipboardContent::Text("x".repeat(MAX_TEXT_BYTES + 1));
        assert!(matches!(write(&big), Err(ClipboardError::TooLarge { .. })));
    }

    // The tests below use the real clipboard: they replace its contents for a moment (and
    // restore text afterwards). They are ignored by default. Run them with:
    //   cargo test -p opendesk-clipboard -- --ignored --test-threads=1
    #[cfg(any(windows, target_os = "macos"))]
    mod real_clipboard {
        use super::*;
        use std::sync::mpsc;

        fn with_saved_clipboard(f: impl FnOnce()) {
            let saved = read().ok().flatten();
            f();
            if let Some(c) = saved {
                let _ = write(&c);
            }
        }

        #[test]
        #[ignore = "uses the real clipboard"]
        fn round_trip_normalises_line_endings() {
            with_saved_clipboard(|| {
                let text = "line one\nline two\r\nline three ünïcödé 🎉";
                write(&ClipboardContent::Text(text.into())).unwrap();
                let back = read().unwrap().unwrap();
                assert_eq!(back, ClipboardContent::Text(to_lf(text)));
            });
        }

        #[test]
        #[ignore = "uses the real clipboard"]
        fn watcher_ignores_own_writes() {
            with_saved_clipboard(|| {
                let (tx, rx) = mpsc::channel();
                let w = Watcher::start(Duration::from_millis(50), move |c| {
                    let _ = tx.send(c.map_err(|e| e.to_string()));
                })
                .unwrap();
                write(&ClipboardContent::Text("written by opendesk".into())).unwrap();
                assert!(
                    rx.recv_timeout(Duration::from_millis(400)).is_err(),
                    "own write must not be reported"
                );
                w.stop();
            });
        }
    }
}
