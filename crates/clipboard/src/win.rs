//! Win32 clipboard calls. All `unsafe` in the crate lives here.

use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};

use crate::ClipboardError;

/// `CF_UNICODETEXT`, defined here to avoid pulling in the `Win32_System_Ole` feature.
const CF_UNICODETEXT: u32 = 13;

/// Attempts to open the clipboard before giving up with `Busy`.
const OPEN_ATTEMPTS: u32 = 10;
const OPEN_RETRY_DELAY: Duration = Duration::from_millis(10);

fn os_err(context: &str, e: windows::core::Error) -> ClipboardError {
    ClipboardError::Os(format!("{context}: {e}"))
}

/// The current clipboard sequence number. It changes whenever the contents change.
pub(crate) fn sequence_number() -> u64 {
    // SAFETY: no arguments, no preconditions.
    u64::from(unsafe { GetClipboardSequenceNumber() })
}

/// Windows apps expect CRLF.
pub(crate) fn native_line_endings(text: &str) -> String {
    crate::to_crlf(text)
}

/// An open clipboard. Closed on drop.
struct OpenGuard;

impl OpenGuard {
    fn open() -> Result<OpenGuard, ClipboardError> {
        for attempt in 0..OPEN_ATTEMPTS {
            // SAFETY: a NULL owner is allowed; the clipboard is closed by Drop.
            if unsafe { OpenClipboard(None) }.is_ok() {
                return Ok(OpenGuard);
            }
            if attempt + 1 < OPEN_ATTEMPTS {
                std::thread::sleep(OPEN_RETRY_DELAY);
            }
        }
        Err(ClipboardError::Busy)
    }
}

impl Drop for OpenGuard {
    fn drop(&mut self) {
        // SAFETY: we opened the clipboard on this thread.
        if let Err(e) = unsafe { CloseClipboard() } {
            tracing::warn!("CloseClipboard failed: {e}");
        }
    }
}

/// Reads `CF_UNICODETEXT`, or `None` if there is no text. Refuses text that cannot fit in
/// `max_utf8_bytes` without copying it.
pub(crate) fn read_text(max_utf8_bytes: usize) -> Result<Option<String>, ClipboardError> {
    // SAFETY: no preconditions; checks availability without opening the clipboard.
    if unsafe { IsClipboardFormatAvailable(CF_UNICODETEXT) }.is_err() {
        return Ok(None);
    }
    let _open = OpenGuard::open()?;
    // SAFETY: the clipboard is open. The handle stays owned by the clipboard; we only lock it.
    let handle = match unsafe { GetClipboardData(CF_UNICODETEXT) } {
        Ok(h) => h,
        // The format vanished between the check and the open.
        Err(_) => return Ok(None),
    };
    let hglobal = HGLOBAL(handle.0);
    // SAFETY: `hglobal` is a valid global memory handle owned by the clipboard while open.
    let byte_len = unsafe { GlobalSize(hglobal) };
    // SAFETY: as above; unlocked below before returning.
    let ptr = unsafe { GlobalLock(hglobal) } as *const u16;
    if ptr.is_null() {
        return Err(ClipboardError::Os("GlobalLock returned null".into()));
    }
    let result = (|| {
        let units_cap = byte_len / 2;
        // SAFETY: the locked block is at least `byte_len` bytes, u16-aligned (global memory is
        // 8-byte aligned), and is not modified while we hold the clipboard open.
        let all = unsafe { std::slice::from_raw_parts(ptr, units_cap) };
        let units = all.iter().position(|&u| u == 0).map_or(all, |n| &all[..n]);
        // Each UTF-16 unit encodes to at least one UTF-8 byte, so this is a safe early refusal.
        if units.len() > max_utf8_bytes {
            return Err(ClipboardError::TooLarge {
                size: units.len(),
                limit: max_utf8_bytes,
            });
        }
        Ok(Some(String::from_utf16_lossy(units)))
    })();
    // SAFETY: matches the GlobalLock above. It reports an "error" when the lock count reaches
    // zero, which is the normal case, so the result is ignored.
    let _ = unsafe { GlobalUnlock(hglobal) };
    result
}

/// Replaces the clipboard contents with `text` as `CF_UNICODETEXT`.
pub(crate) fn write_text(text: &str) -> Result<(), ClipboardError> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let bytes = wide.len() * 2;

    // SAFETY: plain allocation; freed below unless ownership passes to the clipboard.
    let hglobal =
        unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes) }.map_err(|e| os_err("GlobalAlloc", e))?;
    let free = |h: HGLOBAL| {
        // SAFETY: we still own `h` (SetClipboardData did not take it).
        let _ = unsafe { GlobalFree(Some(h)) };
    };

    // SAFETY: freshly allocated, movable block of `bytes` bytes.
    let dst = unsafe { GlobalLock(hglobal) } as *mut u16;
    if dst.is_null() {
        free(hglobal);
        return Err(ClipboardError::Os("GlobalLock returned null".into()));
    }
    // SAFETY: `dst` points to `bytes` writable bytes = `wide.len()` u16s; the regions are distinct.
    unsafe {
        std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
        let _ = GlobalUnlock(hglobal);
    }

    let open = match OpenGuard::open() {
        Ok(g) => g,
        Err(e) => {
            free(hglobal);
            return Err(e);
        }
    };
    // SAFETY: the clipboard is open on this thread.
    if let Err(e) = unsafe { EmptyClipboard() } {
        free(hglobal);
        return Err(os_err("EmptyClipboard", e));
    }
    // SAFETY: the clipboard is open and emptied; on success the system owns `hglobal`.
    if let Err(e) = unsafe { SetClipboardData(CF_UNICODETEXT, Some(HANDLE(hglobal.0))) } {
        free(hglobal);
        return Err(os_err("SetClipboardData", e));
    }
    drop(open);
    Ok(())
}
