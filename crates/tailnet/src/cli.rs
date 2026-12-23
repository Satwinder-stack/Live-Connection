//! Finding and running the `tailscale` CLI.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use crate::{TailnetError, TailnetStatus, parse_status};

/// How long `tailscale status --json` may run before it is killed.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(3);

#[cfg(windows)]
const EXE_NAME: &str = "tailscale.exe";
#[cfg(not(windows))]
const EXE_NAME: &str = "tailscale";

/// Asks the local Tailscale client for the tailnet's state and peers.
///
/// Blocks for up to [`COMMAND_TIMEOUT`]; call it from a blocking thread (for example
/// `tokio::task::spawn_blocking`), not directly on an async executor.
pub fn status() -> Result<TailnetStatus, TailnetError> {
    let exe = locate_cli().ok_or(TailnetError::NotInstalled)?;
    let out = run(&exe, &["status", "--json"], COMMAND_TIMEOUT)?;
    // When the service is reachable the CLI prints JSON and exits 0, even when Tailscale is
    // stopped or logged out; that state is then in `BackendState`.
    if out.status.success() {
        return parse_status(&out.stdout);
    }
    let stderr = out.stderr.trim().to_owned();
    if is_service_unavailable(&stderr) {
        Err(TailnetError::ServiceUnavailable(stderr))
    } else {
        Err(TailnetError::CommandFailed {
            code: out.status.code(),
            stderr,
        })
    }
}

/// Finds the `tailscale` executable: first on PATH, then in the default install folder
/// (`%ProgramFiles%\Tailscale`, falling back to `C:\Program Files\Tailscale`).
pub fn locate_cli() -> Option<PathBuf> {
    let on_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|dir| dir.join(EXE_NAME));
    on_path.chain(known_locations()).find(|p| p.is_file())
}

/// Where the installers put the CLI, for when it isn't on PATH.
#[cfg(windows)]
fn known_locations() -> Vec<PathBuf> {
    std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .into_iter()
        .chain([PathBuf::from(r"C:\Program Files")])
        .map(|dir| dir.join("Tailscale").join(EXE_NAME))
        .collect()
}

/// Where the installers put the CLI, for when it isn't on PATH. Apps started from Finder get
/// a minimal PATH, so these matter on macOS. The Tailscale app's own binary doubles as the
/// CLI (both the App Store and the standalone builds).
#[cfg(target_os = "macos")]
fn known_locations() -> Vec<PathBuf> {
    [
        "/Applications/Tailscale.app/Contents/MacOS/Tailscale",
        "/opt/homebrew/bin/tailscale",
        "/usr/local/bin/tailscale",
    ]
    .into_iter()
    .map(PathBuf::from)
    .collect()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn known_locations() -> Vec<PathBuf> {
    ["/usr/bin/tailscale", "/usr/local/bin/tailscale"].into_iter().map(PathBuf::from).collect()
}

/// Whether the CLI's error text means tailscaled could not be reached.
fn is_service_unavailable(stderr: &str) -> bool {
    let s = stderr.to_lowercase();
    s.contains("failed to connect")
        || s.contains("is tailscale running")
        || s.contains("not running")
}

struct Output {
    status: ExitStatus,
    stdout: String,
    stderr: String,
}

/// Runs a command without a console window, killing it after `timeout`.
fn run(exe: &Path, args: &[&str], timeout: Duration) -> Result<Output, TailnetError> {
    let mut cmd = Command::new(exe);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn()?;

    // Drain both pipes on their own threads so a full pipe can't stall the child.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());

    let status = match wait_with_deadline(&mut child, timeout)? {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(TailnetError::Timeout);
        }
    };
    Ok(Output {
        status,
        stdout: join(stdout)?,
        stderr: join(stderr)?,
    })
}

fn wait_with_deadline(child: &mut Child, timeout: Duration) -> std::io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

type Reader = Option<thread::JoinHandle<std::io::Result<String>>>;

fn drain(pipe: Option<impl Read + Send + 'static>) -> Reader {
    pipe.map(|mut p| {
        thread::spawn(move || {
            let mut buf = Vec::new();
            p.read_to_end(&mut buf)?;
            Ok(String::from_utf8_lossy(&buf).into_owned())
        })
    })
}

fn join(reader: Reader) -> std::io::Result<String> {
    match reader {
        Some(h) => h.join().unwrap_or_else(|_| Ok(String::new())),
        None => Ok(String::new()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_service_unavailable_messages() {
        assert!(is_service_unavailable(
            "failed to connect to local Tailscale service; is Tailscale running?"
        ));
        assert!(is_service_unavailable("Tailscale is not running"));
        assert!(!is_service_unavailable("unknown flag: --jsn"));
    }

    #[cfg(windows)]
    #[test]
    fn run_captures_output_and_exit_code() {
        let out = run(
            Path::new("cmd.exe"),
            &["/C", "echo hello & echo oops 1>&2 & exit 3"],
            COMMAND_TIMEOUT,
        )
        .unwrap();
        assert_eq!(out.stdout.trim(), "hello");
        assert_eq!(out.stderr.trim(), "oops");
        assert_eq!(out.status.code(), Some(3));
    }

    #[cfg(windows)]
    #[test]
    fn run_kills_on_timeout() {
        let start = Instant::now();
        let err = run(
            Path::new("powershell.exe"),
            &["-NoProfile", "-Command", "Start-Sleep 10"],
            Duration::from_millis(300),
        )
        .err()
        .unwrap();
        assert!(matches!(err, TailnetError::Timeout), "{err:?}");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn missing_exe_is_io_error() {
        let err = run(
            Path::new("definitely-not-a-real-binary-xyz"),
            &[],
            COMMAND_TIMEOUT,
        )
        .err()
        .unwrap();
        assert!(matches!(err, TailnetError::Io(_)), "{err:?}");
    }

    /// Talks to the real Tailscale on this machine; whatever state it is in, it must not
    /// panic. Run: `cargo test -p opendesk-tailnet -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_status() {
        println!("cli: {:?}", locate_cli());
        match status() {
            Ok(s) => println!(
                "state {:?}, self {:?}, {} peers",
                s.state,
                s.self_ip,
                s.peers.len()
            ),
            Err(e) => println!("error: {e}"),
        }
    }
}
