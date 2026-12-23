//! Pure text helpers: size limits and line-ending normalisation.

use crate::{ClipboardContent, ClipboardError};

/// Largest text, in UTF-8 bytes, that is synced (1 MiB).
///
/// Bigger clipboards (whole log files, data dumps) are refused with
/// [`ClipboardError::TooLarge`] rather than flooding the session.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;

/// Checks `content` against the sync limits.
///
/// # Errors
///
/// [`ClipboardError::TooLarge`] if text is longer than [`MAX_TEXT_BYTES`] UTF-8 bytes.
pub fn check_size(content: &ClipboardContent) -> Result<(), ClipboardError> {
    let ClipboardContent::Text(text) = content;
    if text.len() > MAX_TEXT_BYTES {
        return Err(ClipboardError::TooLarge {
            size: text.len(),
            limit: MAX_TEXT_BYTES,
        });
    }
    Ok(())
}

/// Normalises line endings to LF: `\r\n` and lone `\r` both become `\n`.
pub fn to_lf(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\r' {
            if chars.peek() == Some(&'\n') {
                chars.next();
            }
            out.push('\n');
        } else {
            out.push(c);
        }
    }
    out
}

/// Normalises line endings to CRLF, the Windows convention. Input may use LF, CRLF, lone CR or
/// a mix. Existing CRLF pairs are not doubled.
pub fn to_crlf(text: &str) -> String {
    let lf = to_lf(text);
    let newlines = lf.bytes().filter(|&b| b == b'\n').count();
    let mut out = String::with_capacity(lf.len() + newlines);
    for c in lf.chars() {
        if c == '\n' {
            out.push('\r');
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lf_normalisation() {
        assert_eq!(to_lf("a\r\nb\rc\nd"), "a\nb\nc\nd");
        assert_eq!(to_lf("\r\r\n"), "\n\n");
        assert_eq!(to_lf("no newlines"), "no newlines");
        assert_eq!(to_lf(""), "");
        assert_eq!(to_lf("trailing\r"), "trailing\n");
    }

    #[test]
    fn crlf_normalisation_does_not_double() {
        assert_eq!(to_crlf("a\nb"), "a\r\nb");
        assert_eq!(to_crlf("a\r\nb"), "a\r\nb");
        assert_eq!(to_crlf("a\rb\n\r\n"), "a\r\nb\r\n\r\n");
        assert_eq!(to_crlf("é\n🎉"), "é\r\n🎉");
    }

    #[test]
    fn round_trip_is_stable() {
        let s = "x\ny\r\nz\r";
        assert_eq!(to_crlf(&to_crlf(s)), to_crlf(s));
        assert_eq!(to_lf(&to_crlf(s)), to_lf(s));
    }

    #[test]
    fn size_limit_is_inclusive_and_counts_utf8_bytes() {
        assert!(check_size(&ClipboardContent::Text("a".repeat(MAX_TEXT_BYTES))).is_ok());
        let err = check_size(&ClipboardContent::Text("a".repeat(MAX_TEXT_BYTES + 1))).unwrap_err();
        assert!(matches!(err, ClipboardError::TooLarge { size, limit }
            if size == MAX_TEXT_BYTES + 1 && limit == MAX_TEXT_BYTES));
        // "é" is 2 UTF-8 bytes: half as many characters already hit the limit.
        let wide = "é".repeat(MAX_TEXT_BYTES / 2 + 1);
        assert!(check_size(&ClipboardContent::Text(wide)).is_err());
    }
}
