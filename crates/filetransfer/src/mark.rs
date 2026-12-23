//! Marks received files as coming from another computer, the way a browser marks a download,
//! so the operating system applies its usual checks before they are opened or run:
//!
//! - **Windows:** a `Zone.Identifier` alternate data stream with `ZoneId=3` (Internet).
//!   SmartScreen, Office Protected View and "This file came from another computer" use it.
//! - **macOS:** the `com.apple.quarantine` extended attribute, which Gatekeeper checks.
//!
//! The mark is put on the `.connected-part` file as soon as it is created, and the rename to
//! the final name keeps it (NTFS streams and extended attributes move with the file), so a
//! received file is never unmarked, even briefly. Marking is best effort: a file system
//! without streams or attributes (FAT, some network shares) leaves the file unmarked, and
//! that is logged rather than failing the transfer.

use std::path::Path;

/// The `Zone.Identifier` stream's content: "downloaded from the Internet".
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) const ZONE_IDENTIFIER: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// Marks `path` as downloaded. Never fails; see the module docs.
pub(crate) fn mark_downloaded(path: &Path) {
    if let Err(e) = imp(path) {
        tracing::debug!(file = %path.display(), "could not mark the file as downloaded: {e}");
    }
}

#[cfg(windows)]
fn imp(path: &Path) -> std::io::Result<()> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    std::fs::write(stream, ZONE_IDENTIFIER)
}

#[cfg(target_os = "macos")]
fn imp(path: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let file = CString::new(path.as_os_str().as_bytes())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    // flags;timestamp (hex);agent;event id. 0081 = quarantined, downloaded by an app.
    let value = format!("0081;{now:08x};Connected;");
    // SAFETY: both strings are NUL-terminated and outlive the call; the value pointer and
    // length describe `value`.
    let r = unsafe {
        libc::setxattr(
            file.as_ptr(),
            c"com.apple.quarantine".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            0,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
fn imp(_path: &Path) -> std::io::Result<()> {
    Ok(())
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    fn zone(path: &Path) -> Option<String> {
        let mut stream = path.as_os_str().to_owned();
        stream.push(":Zone.Identifier");
        std::fs::read_to_string(stream).ok()
    }

    #[test]
    fn mark_survives_rename() {
        let dir = TempDir::new();
        let part = dir.path().join("a.exe.connected-part");
        std::fs::write(&part, b"MZ").unwrap();
        assert_eq!(zone(&part), None);
        mark_downloaded(&part);
        assert_eq!(zone(&part).as_deref(), Some(ZONE_IDENTIFIER));
        let done = dir.path().join("a.exe");
        std::fs::rename(&part, &done).unwrap();
        assert_eq!(zone(&done).as_deref(), Some(ZONE_IDENTIFIER));
        assert_eq!(std::fs::read(&done).unwrap(), b"MZ", "content untouched");
    }
}
