//! Path safety for received files. Every path in an offer goes through
//! [`sanitize_relative_path`] before anything touches the disk.

use std::path::PathBuf;

use crate::PathRejection;

/// Longest allowed name of one file or folder, in characters.
pub const MAX_COMPONENT_CHARS: usize = 200;
/// Longest allowed relative path, in characters.
pub const MAX_PATH_CHARS: usize = 1024;
/// Deepest allowed folder nesting.
pub const MAX_DEPTH: usize = 64;

/// Checks a relative path from an offer and turns it into a [`PathBuf`] that is safe to join
/// onto the destination folder.
///
/// `/` and `\` are both accepted as separators. Rejected: empty paths and components;
/// absolute, UNC and `\\?\` paths; any `:` (drive letters, alternate data streams); `.` and
/// `..`; characters Windows forbids; names ending in a dot or space; reserved device names
/// (`CON`, `PRN`, `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9`, `CONIN$`, `CONOUT$`, also with an
/// extension); and over-long or over-deep paths.
///
/// # Errors
///
/// The first [`PathRejection`] that applies.
pub fn sanitize_relative_path(path: &str) -> Result<PathBuf, PathRejection> {
    if path.is_empty() {
        return Err(PathRejection::Empty);
    }
    if path.chars().count() > MAX_PATH_CHARS {
        return Err(PathRejection::TooLong);
    }
    if path.starts_with(['/', '\\']) {
        return Err(PathRejection::Absolute);
    }
    if path.contains(':') {
        return Err(PathRejection::DriveOrStream);
    }
    let mut out = PathBuf::new();
    for (depth, component) in path.split(['/', '\\']).enumerate() {
        if depth >= MAX_DEPTH {
            return Err(PathRejection::TooDeep);
        }
        check_component(component)?;
        out.push(component);
    }
    Ok(out)
}

fn check_component(c: &str) -> Result<(), PathRejection> {
    match c {
        "" => return Err(PathRejection::EmptyComponent),
        "." => return Err(PathRejection::CurrentDir),
        ".." => return Err(PathRejection::ParentDir),
        _ => {}
    }
    if c.chars().count() > MAX_COMPONENT_CHARS {
        return Err(PathRejection::TooLong);
    }
    if let Some(ch) = c
        .chars()
        .find(|&ch| (ch as u32) < 0x20 || matches!(ch, '<' | '>' | '"' | '|' | '?' | '*'))
    {
        return Err(PathRejection::InvalidChar(ch));
    }
    if c.ends_with(['.', ' ']) {
        return Err(PathRejection::TrailingDotOrSpace);
    }
    if is_reserved_name(c) {
        return Err(PathRejection::ReservedName);
    }
    Ok(())
}

/// True if `name` is a Windows reserved device name, alone or with an extension
/// (`nul`, `CON.txt`, `com1.tar.gz`, `LPT¹`). Case-insensitive; spaces before the
/// extension are ignored as Windows does (`CON .txt`).
pub fn is_reserved_name(name: &str) -> bool {
    let base = name
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ')
        .to_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    let digit = base
        .strip_prefix("COM")
        .or_else(|| base.strip_prefix("LPT"));
    matches!(digit, Some(d) if {
        let mut chars = d.chars();
        matches!((chars.next(), chars.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
    })
}

/// The `n`th alternative for a name that is taken: `report.pdf` → `report (1).pdf`,
/// `archive.tar.gz` → `archive.tar (1).gz`, `.gitignore` → `.gitignore (1)`.
pub fn numbered_name(name: &str, n: u32) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{} ({n}){}", &name[..i], &name[i..]),
        _ => format!("{name} ({n})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use PathRejection::*;

    fn rejects(path: &str, why: PathRejection) {
        assert_eq!(sanitize_relative_path(path), Err(why), "{path:?}");
    }

    #[test]
    fn accepts_ordinary_paths() {
        for p in [
            "a.txt",
            "folder/b.txt",
            "folder\\sub\\c",
            "ünïcödé/🎉.png",
            ".gitignore",
            "a..b",
            "con-tract.pdf",
            "console.log",
            "COM10",
            "LPT",
            "file .txt",
            " leading space",
        ] {
            assert!(
                sanitize_relative_path(p).is_ok(),
                "{p:?} should be accepted"
            );
        }
        let p = sanitize_relative_path("a/b/c.txt").unwrap();
        assert_eq!(p.components().count(), 3);
    }

    #[test]
    fn rejects_empty() {
        rejects("", Empty);
    }

    #[test]
    fn rejects_absolute_unc_and_device_paths() {
        rejects("/etc/passwd", Absolute);
        rejects("\\Windows\\System32", Absolute);
        rejects("\\\\server\\share\\x", Absolute);
        rejects("//server/share/x", Absolute);
        rejects("\\\\?\\C:\\x", Absolute);
        rejects("\\\\.\\PhysicalDrive0", Absolute);
    }

    #[test]
    fn rejects_drive_letters_and_streams() {
        rejects("C:\\x.txt", DriveOrStream);
        rejects("C:x.txt", DriveOrStream);
        rejects("c:", DriveOrStream);
        rejects("a.txt:hidden", DriveOrStream);
        rejects("a.txt::$DATA", DriveOrStream);
        rejects("dir/a:b", DriveOrStream);
    }

    #[test]
    fn rejects_dot_components() {
        rejects("..", ParentDir);
        rejects("../x", ParentDir);
        rejects("a/../../x", ParentDir);
        rejects("a\\..\\..\\x", ParentDir);
        rejects(".", CurrentDir);
        rejects("./a", CurrentDir);
    }

    #[test]
    fn rejects_empty_components() {
        rejects("a//b", EmptyComponent);
        rejects("a/", EmptyComponent);
        rejects("a\\", EmptyComponent);
    }

    #[test]
    fn rejects_invalid_characters() {
        for c in ['<', '>', '"', '|', '?', '*', '\0', '\n', '\x1f'] {
            rejects(&format!("a{c}b"), InvalidChar(c));
        }
    }

    #[test]
    fn rejects_trailing_dots_and_spaces() {
        rejects("a.", TrailingDotOrSpace);
        rejects("a ", TrailingDotOrSpace);
        rejects("dir./x", TrailingDotOrSpace);
        rejects("dir /x", TrailingDotOrSpace);
        rejects("...", TrailingDotOrSpace);
        rejects(" ", TrailingDotOrSpace);
    }

    #[test]
    fn rejects_reserved_names() {
        for n in [
            "CON",
            "con",
            "Con.txt",
            "PRN",
            "AUX",
            "NUL",
            "nul.tar.gz",
            "COM1",
            "com9.log",
            "COM0",
            "LPT1",
            "lpt9",
            "COM¹",
            "LPT³.txt",
            "CONIN$",
            "conout$",
            "CON .txt",
            "dir/NUL",
            "NUL/x",
        ] {
            rejects(n, ReservedName);
        }
    }

    #[test]
    fn rejects_overlong_and_deep_paths() {
        rejects(&"a".repeat(MAX_COMPONENT_CHARS + 1), TooLong);
        rejects(&"a/".repeat(MAX_PATH_CHARS / 2 + 1), TooLong);
        let deep = vec!["d"; MAX_DEPTH + 1].join("/");
        rejects(&deep, TooDeep);
        let ok = vec!["d"; MAX_DEPTH].join("/");
        assert!(sanitize_relative_path(&ok).is_ok());
    }

    #[test]
    fn numbered_names() {
        assert_eq!(numbered_name("report.pdf", 1), "report (1).pdf");
        assert_eq!(numbered_name("archive.tar.gz", 2), "archive.tar (2).gz");
        assert_eq!(numbered_name("README", 3), "README (3)");
        assert_eq!(numbered_name(".gitignore", 1), ".gitignore (1)");
    }
}
