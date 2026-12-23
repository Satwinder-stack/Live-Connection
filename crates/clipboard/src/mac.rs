//! macOS clipboard: the general `NSPasteboard`, plain text only.
//!
//! Threading: `NSPasteboard` is not main-thread-only (objc2-app-kit does not mark it
//! `MainThreadOnly`, so these calls type-check off the main thread), and the general pasteboard
//! may be read and written from any thread. Each function wraps its work in an autorelease
//! pool, because the watcher thread has no pool of its own and AppKit returns autoreleased
//! objects.
//!
//! Memory: objc2 returns `Retained<T>` (owned, released on drop). Nothing escapes a pool except
//! plain Rust values (`String`, integers).

use objc2::rc::autoreleasepool;
use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
use objc2_foundation::NSString;

use crate::ClipboardError;

/// `changeCount`: increases with every change to the pasteboard, by any app.
pub(crate) fn sequence_number() -> u64 {
    autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() as u64)
}

/// macOS apps use LF.
pub(crate) fn native_line_endings(text: &str) -> String {
    crate::to_lf(text)
}

/// The pasteboard's text, if it has any. Text longer than `max_utf8_bytes` is refused before
/// it is copied into Rust.
pub(crate) fn read_text(max_utf8_bytes: usize) -> Result<Option<String>, ClipboardError> {
    autoreleasepool(|_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        // SAFETY: reading an AppKit-exported constant (an immutable NSString).
        let kind = unsafe { NSPasteboardTypeString };
        let Some(text) = pasteboard.stringForType(kind) else {
            return Ok(None);
        };
        let size = text.len(); // UTF-8 bytes
        if size > max_utf8_bytes {
            return Err(ClipboardError::TooLarge {
                size,
                limit: max_utf8_bytes,
            });
        }
        Ok(Some(text.to_string()))
    })
}

/// Replaces the pasteboard's contents with `text`.
pub(crate) fn write_text(text: &str) -> Result<(), ClipboardError> {
    autoreleasepool(|_| {
        let pasteboard = NSPasteboard::generalPasteboard();
        // SAFETY: as in read_text.
        let kind = unsafe { NSPasteboardTypeString };
        pasteboard.clearContents();
        if pasteboard.setString_forType(&NSString::from_str(text), kind) {
            Ok(())
        } else {
            Err(ClipboardError::Os("NSPasteboard refused the text".into()))
        }
    })
}
