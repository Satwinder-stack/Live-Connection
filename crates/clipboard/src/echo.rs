//! Echo suppression, kept free of OS calls so it can be unit tested.
//!
//! Two layers, because neither alone is airtight:
//! 1. Sequence number: after `write` closes the clipboard it records the sequence number. The
//!    watcher skips that number without even opening the clipboard.
//! 2. Content: `write` records a hash of what it is about to write *before* writing. The watcher
//!    drops any content equal to the last content written or reported. This covers a watcher
//!    poll that lands between our write and step 1, and repeated identical copies.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, MutexGuard, OnceLock};

use crate::ClipboardContent;

/// Echo-suppression state shared by `write` and the watcher.
#[derive(Debug, Default)]
pub(crate) struct EchoFilter {
    own_seq: Option<u64>,
    last_content: Option<u64>,
}

impl EchoFilter {
    /// Called by `write` before it touches the clipboard.
    pub(crate) fn record_own_content(&mut self, content: &ClipboardContent) {
        self.last_content = Some(fingerprint(content));
    }

    /// Called by `write` after it has closed the clipboard.
    pub(crate) fn record_own_seq(&mut self, seq: u64) {
        self.own_seq = Some(seq);
    }

    /// True if `seq` is the sequence number left by our own last write.
    pub(crate) fn is_own_seq(&self, seq: u64) -> bool {
        self.own_seq == Some(seq)
    }

    /// Decides whether a locally observed `content` should be reported, and remembers it.
    /// Returns false for content equal to the last one written or reported.
    pub(crate) fn should_report(&mut self, content: &ClipboardContent) -> bool {
        let fp = fingerprint(content);
        if self.last_content == Some(fp) {
            return false;
        }
        self.last_content = Some(fp);
        true
    }
}

fn fingerprint(content: &ClipboardContent) -> u64 {
    let mut h = DefaultHasher::new();
    content.hash_key(&mut h);
    h.finish()
}

impl ClipboardContent {
    fn hash_key(&self, h: &mut impl Hasher) {
        match self {
            ClipboardContent::Text(t) => {
                0u8.hash(h);
                t.hash(h);
            }
        }
    }
}

/// The process-wide filter. The clipboard is process-global too, so one instance is correct.
#[cfg_attr(not(any(windows, target_os = "macos")), allow(dead_code))]
pub(crate) fn global() -> MutexGuard<'static, EchoFilter> {
    static FILTER: OnceLock<Mutex<EchoFilter>> = OnceLock::new();
    FILTER
        .get_or_init(Mutex::default)
        .lock()
        // The state is plain data and every update leaves it valid, so a poisoned lock is safe.
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> ClipboardContent {
        ClipboardContent::Text(s.into())
    }

    #[test]
    fn own_write_is_not_reported() {
        let mut f = EchoFilter::default();
        f.record_own_content(&text("from remote"));
        f.record_own_seq(42);
        assert!(f.is_own_seq(42));
        assert!(!f.is_own_seq(43));
        // Even if the watcher reads it (seq raced), the content layer catches it.
        assert!(!f.should_report(&text("from remote")));
    }

    #[test]
    fn local_changes_are_reported_once() {
        let mut f = EchoFilter::default();
        assert!(f.should_report(&text("a")));
        assert!(!f.should_report(&text("a")));
        assert!(f.should_report(&text("b")));
        assert!(f.should_report(&text("a")));
    }

    #[test]
    fn local_copy_of_new_text_after_remote_write_is_reported() {
        let mut f = EchoFilter::default();
        f.record_own_content(&text("remote"));
        f.record_own_seq(1);
        assert!(f.should_report(&text("local")));
        // A later remote write of the same text as the last local copy is also not echoed.
        f.record_own_content(&text("local"));
        assert!(!f.should_report(&text("local")));
    }

    #[test]
    fn no_seq_recorded_means_nothing_is_own() {
        let f = EchoFilter::default();
        assert!(!f.is_own_seq(0));
    }
}
