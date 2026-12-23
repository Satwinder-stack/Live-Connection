//! Windows command-line quoting (pure), compatible with `CommandLineToArgvW` and the MSVC
//! runtime. Used for the service's binary path and the agent's command line, both of which
//! commonly contain spaces ("anydesk alternative", "Program Files").

use std::path::Path;

/// Quotes one argument so that `CommandLineToArgvW` gives it back unchanged.
pub fn quote_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        return arg.to_owned();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are doubled, and the quote itself is escaped.
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                backslashes = 0;
                out.push(c);
            }
        }
    }
    // Backslashes before the closing quote are doubled.
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
    out
}

/// A full command line: the program (always quoted, so a path with spaces can never be
/// misread as `C:\Program.exe`) followed by its arguments.
pub fn command_line(program: &Path, args: &[&str]) -> String {
    let program = program.to_string_lossy();
    let mut line = format!("\"{program}\"");
    for a in args {
        line.push(' ');
        line.push_str(&quote_arg(a));
    }
    line
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `CommandLineToArgvW` rules (post-2008), to check our quoting round-trips.
    fn split(line: &str) -> Vec<String> {
        let mut args = Vec::new();
        let mut chars = line.chars().peekable();
        loop {
            while chars.peek().is_some_and(|c| *c == ' ' || *c == '\t') {
                chars.next();
            }
            if chars.peek().is_none() {
                return args;
            }
            let (mut arg, mut quoted) = (String::new(), false);
            while let Some(&c) = chars.peek() {
                if (c == ' ' || c == '\t') && !quoted {
                    break;
                }
                chars.next();
                match c {
                    '\\' => {
                        let mut n = 1;
                        while chars.peek() == Some(&'\\') {
                            chars.next();
                            n += 1;
                        }
                        if chars.peek() == Some(&'"') {
                            arg.extend(std::iter::repeat_n('\\', n / 2));
                            if n % 2 == 1 {
                                chars.next();
                                arg.push('"');
                            }
                        } else {
                            arg.extend(std::iter::repeat_n('\\', n));
                        }
                    }
                    '"' => {
                        if quoted && chars.peek() == Some(&'"') {
                            chars.next();
                            arg.push('"');
                        } else {
                            quoted = !quoted;
                        }
                    }
                    _ => arg.push(c),
                }
            }
            args.push(arg);
        }
    }

    #[test]
    fn plain_arguments_are_untouched() {
        assert_eq!(quote_arg("--service"), "--service");
        assert_eq!(quote_arg(r"C:\x\y.exe"), r"C:\x\y.exe");
    }

    #[test]
    fn spaces_quotes_and_backslashes_round_trip() {
        for arg in [
            r"C:\Users\srjee\Downloads\anydesk alternative\target\release\opendesk.exe",
            r"C:\Program Files\Connected\",
            r#"say "hi""#,
            r#"a\"b"#,
            r"trailing\\",
            "",
            "tab\there",
        ] {
            let q = quote_arg(arg);
            assert_eq!(split(&q), vec![arg.to_owned()], "{arg:?} quoted as {q}");
        }
    }

    #[test]
    fn service_image_path_with_spaces() {
        let exe = Path::new(
            r"C:\Users\srjee\Downloads\anydesk alternative\target\release\connected-service.exe",
        );
        let line = command_line(exe, &["--service"]);
        assert_eq!(
            line,
            r#""C:\Users\srjee\Downloads\anydesk alternative\target\release\connected-service.exe" --service"#
        );
        assert_eq!(
            split(&line),
            vec![exe.to_string_lossy().into_owned(), "--service".into()]
        );
    }

    #[test]
    fn agent_command_line() {
        let app = Path::new(r"C:\Program Files\Connected\opendesk.exe");
        let line = command_line(app, &["--minimized", "--unattended-agent"]);
        assert_eq!(
            split(&line),
            vec![
                r"C:\Program Files\Connected\opendesk.exe",
                "--minimized",
                "--unattended-agent"
            ]
        );
    }
}
