//! macOS unattended access, step 1: a **per-user LaunchAgent** that starts Connected in the
//! background when the user logs in, and restarts it if it crashes.
//!
//! - It's a LaunchAgent in `~/Library/LaunchAgents`, loaded into the user's GUI session
//!   (`launchctl bootstrap gui/<uid>`). It is never a LaunchDaemon, and nothing runs as root.
//! - Nothing installs it automatically. [`install`] is only for an explicit user action
//!   ("Start Connected at login for unattended access"), and [`uninstall`] removes everything
//!   it created.
//! - The agent runs `<app> --minimized --unattended-agent`. `RunAtLoad` starts it at login,
//!   and `KeepAlive { SuccessfulExit = false }` restarts it after a crash but not after a
//!   clean quit, so the user can still quit Connected. `ProcessType Interactive` and
//!   `LimitLoadToSessionType Aqua` keep it in the logged-in user's GUI session (screen capture
//!   and input injection need a window server connection).
//!
//! # Limits
//!
//! - **Only after login.** macOS gives no app access to the login window or the lock screen.
//!   Until the user logs in, there is nothing to connect to; FileVault's pre-boot unlock is
//!   also out of reach. A Mac set to log in automatically avoids this, but that's the user's
//!   choice in System Settings.
//! - **Permissions still apply.** The agent is the same app, so it only works if the user has
//!   already granted Screen Recording and Accessibility (and Input Monitoring for shortcuts)
//!   in System Settings → Privacy & Security. A LaunchAgent cannot grant them, and macOS
//!   never lets software grant them by itself.
//!
//! The plist generation and the `launchctl print` parsing are pure, and are tested on every
//! platform. Only [`install`], [`uninstall`] and [`status`] touch the system, and only on
//! macOS.

use std::path::{Path, PathBuf};

/// The launchd label, and the plist's file name (`<LABEL>.plist`).
pub const LABEL: &str = "app.connected.agent";

/// Arguments the agent passes to the app after its path.
pub const AGENT_ARGS: [&str; 2] = ["--minimized", "--unattended-agent"];

#[derive(Debug, thiserror::Error)]
pub enum AgentError {
    /// The app path must be absolute: launchd has no working directory to resolve it against.
    #[error("the app path must be absolute: {0}")]
    RelativePath(String),
    /// The path can't go into a plist (not UTF-8, or contains control characters XML forbids).
    #[error("the app path can't be used in a launchd plist: {0}")]
    InvalidPath(String),
    #[error("could not find the home folder ($HOME is not set)")]
    NoHome,
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// `launchctl` failed.
    #[error("launchctl {action} failed ({status}): {stderr}")]
    Launchctl {
        action: &'static str,
        status: i32,
        stderr: String,
    },
    /// LaunchAgents only exist on macOS.
    #[error("the login agent is only available on macOS")]
    Unsupported,
}

/// Whether the agent is installed and running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentStatus {
    /// No plist in `~/Library/LaunchAgents`.
    NotInstalled,
    /// The plist exists, but launchd hasn't loaded it (e.g. it was bootstrapped out by hand).
    /// It loads at the next login.
    Installed,
    /// Loaded in the user's GUI session. `pid` is the running agent, if it's running now.
    Loaded { pid: Option<u32> },
}

/// `~/Library/LaunchAgents/app.connected.agent.plist` under `home`.
pub fn plist_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{LABEL}.plist"))
}

/// Escapes text for an XML element's content.
fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

/// Checks that `app` can be the agent's program: absolute, UTF-8, and free of control
/// characters (XML 1.0 can't carry them; tab, CR and LF are refused too, since they have no
/// place in a path). Absolute here means starting with `/`: a macOS path. It is checked as
/// text, so the rule is the same when testing on Windows.
fn checked_app_path(app: &Path) -> Result<&str, AgentError> {
    let text = app
        .to_str()
        .ok_or_else(|| AgentError::InvalidPath(app.to_string_lossy().into_owned()))?;
    if !text.starts_with('/') {
        return Err(AgentError::RelativePath(text.to_owned()));
    }
    if text.chars().any(char::is_control) {
        return Err(AgentError::InvalidPath(text.escape_debug().to_string()));
    }
    Ok(text)
}

/// The LaunchAgent plist for `app`, the app's executable (e.g.
/// `/Applications/Connected.app/Contents/MacOS/Connected`).
pub fn plist(app: &Path) -> Result<String, AgentError> {
    let app = checked_app_path(app)?;
    let mut args = format!("        <string>{}</string>\n", xml_escape(app));
    for a in AGENT_ARGS {
        args += &format!("        <string>{}</string>\n", xml_escape(a));
    }
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{label}</string>
    <key>ProgramArguments</key>
    <array>
{args}    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <dict>
        <key>SuccessfulExit</key>
        <false/>
    </dict>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>LimitLoadToSessionType</key>
    <string>Aqua</string>
</dict>
</plist>
"#,
        label = xml_escape(LABEL),
    ))
}

/// The running agent's pid from `launchctl print gui/<uid>/<label>` output (`pid = 1234`),
/// or `None` if it's loaded but not running.
pub fn parse_print_pid(output: &str) -> Option<u32> {
    output.lines().find_map(|line| {
        let (key, value) = line.trim().split_once('=')?;
        if key.trim() == "pid" {
            value.trim().parse().ok()
        } else {
            None
        }
    })
}

#[cfg(target_os = "macos")]
mod mac {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::{AgentError, AgentStatus, LABEL, parse_print_pid, plist, plist_path};

    const LAUNCHCTL: &str = "/bin/launchctl";

    unsafe extern "C" {
        fn getuid() -> u32;
    }

    fn uid() -> u32 {
        // SAFETY: getuid has no preconditions and cannot fail.
        unsafe { getuid() }
    }

    fn home() -> Result<PathBuf, AgentError> {
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
            .ok_or(AgentError::NoHome)
    }

    fn launchctl(action: &'static str, args: &[&str]) -> Result<String, AgentError> {
        let out = Command::new(LAUNCHCTL).arg(action).args(args).output()?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).into_owned())
        } else {
            Err(AgentError::Launchctl {
                action,
                status: out.status.code().unwrap_or(-1),
                stderr: String::from_utf8_lossy(&out.stderr).trim().to_owned(),
            })
        }
    }

    fn domain() -> String {
        format!("gui/{}", uid())
    }

    fn service() -> String {
        format!("{}/{LABEL}", domain())
    }

    /// Unloads the agent if it's loaded; "not loaded" is not an error.
    fn bootout() {
        if let Err(e) = launchctl("bootout", &[&service()]) {
            tracing::debug!("launchctl bootout: {e} (fine if it wasn't loaded)");
        }
    }

    pub fn install(app: &Path) -> Result<(), AgentError> {
        let content = plist(app)?;
        let path = plist_path(&home()?);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Write then rename, so launchd never reads a half-written file.
        let tmp = path.with_extension("plist.tmp");
        std::fs::write(&tmp, content)?;
        std::fs::rename(&tmp, &path)?;
        // Reinstalling (e.g. after the app moved) replaces the loaded copy.
        bootout();
        let path_text = path.to_string_lossy().into_owned();
        launchctl("bootstrap", &[&domain(), &path_text])?;
        tracing::info!("login agent installed: {path_text}");
        Ok(())
    }

    pub fn uninstall() -> Result<(), AgentError> {
        bootout();
        let path = plist_path(&home()?);
        match std::fs::remove_file(&path) {
            Ok(()) => tracing::info!("login agent removed: {}", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
        Ok(())
    }

    pub fn status() -> Result<AgentStatus, AgentError> {
        if !plist_path(&home()?).exists() {
            return Ok(AgentStatus::NotInstalled);
        }
        Ok(match launchctl("print", &[&service()]) {
            Ok(out) => AgentStatus::Loaded {
                pid: parse_print_pid(&out),
            },
            Err(_) => AgentStatus::Installed,
        })
    }
}

/// Installs and loads the login agent for `app`, the app's absolute executable path. Replaces
/// an earlier install. Only for an explicit user action: Connected never calls it by itself.
pub fn install(app: &Path) -> Result<(), AgentError> {
    #[cfg(target_os = "macos")]
    {
        mac::install(app)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = app;
        Err(AgentError::Unsupported)
    }
}

/// Unloads the agent and deletes its plist. Succeeds if it was never installed.
pub fn uninstall() -> Result<(), AgentError> {
    #[cfg(target_os = "macos")]
    {
        mac::uninstall()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(AgentError::Unsupported)
    }
}

/// Whether the agent is installed, loaded and running. Read-only.
pub fn status() -> Result<AgentStatus, AgentError> {
    #[cfg(target_os = "macos")]
    {
        mac::status()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Err(AgentError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: &str = "/Applications/Connected.app/Contents/MacOS/Connected";

    #[test]
    fn plist_has_every_key() {
        let p = plist(Path::new(APP)).unwrap();
        for needle in [
            "<key>Label</key>\n    <string>app.connected.agent</string>",
            "<string>/Applications/Connected.app/Contents/MacOS/Connected</string>\n        <string>--minimized</string>\n        <string>--unattended-agent</string>\n    </array>",
            "<key>RunAtLoad</key>\n    <true/>",
            "<key>KeepAlive</key>\n    <dict>\n        <key>SuccessfulExit</key>\n        <false/>\n    </dict>",
            "<key>ProcessType</key>\n    <string>Interactive</string>",
            "<key>LimitLoadToSessionType</key>\n    <string>Aqua</string>",
        ] {
            assert!(p.contains(needle), "missing:\n{needle}\nin:\n{p}");
        }
        assert!(p.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist"));
        assert!(p.trim_end().ends_with("</plist>"));
        assert!(
            !p.contains("UserName") && !p.contains("LaunchDaemon"),
            "never a daemon"
        );
    }

    #[test]
    fn paths_are_xml_escaped() {
        let p = plist(Path::new("/Users/a&b/<x>/\"q\"/it's/Connected")).unwrap();
        assert!(p.contains(
            "<string>/Users/a&amp;b/&lt;x&gt;/&quot;q&quot;/it&apos;s/Connected</string>"
        ));
        assert!(!p.contains("a&b"));
        // Non-ASCII is fine in UTF-8 XML.
        let p = plist(Path::new("/Users/zoë/Apps/Connected")).unwrap();
        assert!(p.contains("<string>/Users/zoë/Apps/Connected</string>"));
    }

    #[test]
    fn relative_and_bad_paths_are_rejected() {
        for rel in [
            "Connected",
            "./Connected",
            "Applications/Connected.app",
            "~/Connected",
            "",
        ] {
            assert!(
                matches!(plist(Path::new(rel)), Err(AgentError::RelativePath(_))),
                "{rel:?}"
            );
        }
        for bad in [
            "/Apps/Open\nDesk",
            "/Apps/Open\u{0}Desk",
            "/Apps/\u{1b}[31m",
        ] {
            assert!(
                matches!(plist(Path::new(bad)), Err(AgentError::InvalidPath(_))),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn plist_location() {
        assert_eq!(
            plist_path(Path::new("/Users/alex")),
            Path::new("/Users/alex/Library/LaunchAgents/app.connected.agent.plist")
        );
    }

    #[test]
    fn pid_from_launchctl_print() {
        let running = "gui/501/app.connected.agent = {\n\tactive count = 1\n\tpath = /Users/a/Library/LaunchAgents/app.connected.agent.plist\n\tstate = running\n\tpid = 4321\n\tprogram = /Applications/Connected.app/Contents/MacOS/Connected\n}";
        assert_eq!(parse_print_pid(running), Some(4321));
        let stopped =
            "gui/501/app.connected.agent = {\n\tstate = not running\n\tlast exit code = 0\n}";
        assert_eq!(parse_print_pid(stopped), None);
        assert_eq!(parse_print_pid("\tpid = abc"), None);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn unsupported_off_macos() {
        assert!(matches!(
            install(Path::new(APP)),
            Err(AgentError::Unsupported)
        ));
        assert!(matches!(uninstall(), Err(AgentError::Unsupported)));
        assert!(matches!(status(), Err(AgentError::Unsupported)));
    }

    /// Installs, checks and removes the real agent for the current user. It launches the app
    /// at `OPENDESK_TEST_APP` in the background, so it's only run by hand on a Mac:
    ///   OPENDESK_TEST_APP=/path/to/Connected cargo test -p opendesk-macagent -- --ignored
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "installs a real LaunchAgent for the current user"]
    fn install_status_uninstall() {
        let app = std::env::var("OPENDESK_TEST_APP").expect("set OPENDESK_TEST_APP");
        install(Path::new(&app)).unwrap();
        assert!(matches!(status().unwrap(), AgentStatus::Loaded { .. }));
        uninstall().unwrap();
        assert_eq!(status().unwrap(), AgentStatus::NotInstalled);
    }
}
