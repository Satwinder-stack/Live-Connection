//! The elevated-input helper: pure parts (wire format, limits, start and exit decisions), and
//! the client the Connected app uses ([`Client`]).
//!
//! # Why it exists
//!
//! The Connected app runs at medium integrity. Windows' UIPI stops it from injecting input into
//! windows of elevated processes (Device Manager, an administrator's command prompt, installers):
//! over those, the remote mouse and keyboard simply stop working.
//!
//! # How it works
//!
//! - An administrator opts in: `connected-service install … --allow-elevated-input` or
//!   `connected-service elevated-input on` ([`crate::config::ServiceConfig::allow_elevated_input`],
//!   default off). With it off, the helper is never started.
//! - While a remote session has mouse or keyboard permission, the app calls
//!   [`Client::connect`]. That sends [`crate::Request::StartInputHelper`] to the service, which
//!   checks the caller ([`start_check`]): the setting is on, the client's image is the installed
//!   app (`config.app_path`), and it runs in the console session. Only then does the service
//!   start `--input-helper <session> <service-pid> <client-pid>` as SYSTEM in the console
//!   session, on `winsta0\default` ([`start_decision`] keeps it to one client at a time).
//! - The helper serves [`pipe_path`]`(session)`. The DACL admits SYSTEM and the console user,
//!   remote clients are rejected, and only `client-pid` in that session may connect. The client
//!   checks the pipe is owned by SYSTEM, so a squatter cannot collect keystrokes.
//! - The client says [`ClientMessage::Hello`] and gets [`HelperMessage::Ready`] or
//!   [`HelperMessage::Refused`]. Then it sends [`ClientMessage::Input`] batches of
//!   `opendesk_input::RawInput` ([`check_batch`]); there is no answer, for latency.
//! - The helper injects only while the input desktop is `Default`. On the secure desktop (UAC,
//!   lock screen) it drops input; that desktop is the secure-desktop helper's
//!   ([`crate::secure_desktop`]).
//! - It tracks what it pressed ([`Pressed`]) and releases all of it on
//!   [`ClientMessage::ReleaseAll`], on disconnect and on exit, so nothing stays stuck.
//! - Rate limit [`MAX_INPUTS_PER_SEC`] ([`RateLimiter`]); releases always pass.
//! - The connection is the lease: the helper exits ([`exit_reason`]) when the client
//!   disconnects or ends, if nobody connects within [`CONNECT_TIMEOUT`], when the service ends or
//!   signals it to stop, or when the console session changes.
//! - It logs counts only, never which keys.

use std::time::{Duration, Instant};

use opendesk_input::RawInput;
use opendesk_input::keymap::KeyCode;
use opendesk_proto::MouseButton;
use serde::{Deserialize, Serialize};

/// Version of this pipe protocol, sent in [`ClientMessage::Hello`].
pub const PROTOCOL_VERSION: u32 = 1;
/// Most inputs in one [`ClientMessage::Input`].
pub const MAX_BATCH: usize = 64;
/// Most inputs injected per second; the excess is dropped (releases always pass).
pub const MAX_INPUTS_PER_SEC: u32 = 2000;
/// The helper exits if its client has not connected this long after it started.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long [`Client::connect`] waits for the helper's pipe after the service started it.
pub const START_WAIT: Duration = Duration::from_secs(3);
/// Time the client has to send [`ClientMessage::Hello`], and the helper to answer it.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(5);

/// [`HelperMessage::Refused`] reason: the client speaks another protocol version.
pub const REFUSED_VERSION: &str = "version";
/// [`HelperMessage::Refused`] reason: elevated input is not allowed, or the client is not.
pub const REFUSED_NOT_ALLOWED: &str = "not_allowed";
/// [`HelperMessage::Refused`] reason: another client is being served.
pub const REFUSED_BUSY: &str = "busy";

/// The helper's pipe for a console session.
pub fn pipe_path(session: u32) -> String {
    format!(r"\\.\pipe\opendesk-input-{session}")
}

/// Name of the event the service sets to stop the helper cleanly (SYSTEM-only DACL).
pub fn stop_event_name(service_pid: u32) -> String {
    format!(r"Global\OpenDeskInputHelperStop-{service_pid}")
}

/// SDDL of the stop event: SYSTEM only.
pub const STOP_EVENT_SDDL: &str = "D:P(A;;GA;;;SY)";

// ---- Messages -------------------------------------------------------------------------------

/// App → helper. Framed like the service protocol ([`crate::protocol::write_message`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ClientMessage {
    /// First message: the protocol version.
    Hello {
        /// [`PROTOCOL_VERSION`].
        v: u32,
    },
    /// Inject these, in order. At most [`MAX_BATCH`], all valid, or the batch is dropped.
    Input {
        /// The inputs.
        inputs: Vec<RawInput>,
    },
    /// Release every key and button the helper is holding down.
    ReleaseAll,
}

/// Helper → app: the answer to [`ClientMessage::Hello`], sent once.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum HelperMessage {
    /// Input will be injected.
    Ready,
    /// Nothing will be injected; the helper closes the connection.
    Refused {
        /// [`REFUSED_VERSION`], [`REFUSED_NOT_ALLOWED`] or [`REFUSED_BUSY`].
        reason: String,
    },
}

/// The answer to a hello.
pub fn hello_answer(v: u32) -> HelperMessage {
    if v == PROTOCOL_VERSION {
        HelperMessage::Ready
    } else {
        HelperMessage::Refused {
            reason: REFUSED_VERSION.into(),
        }
    }
}

/// Checks a batch before anything in it is injected: size, and every input
/// [`RawInput::is_valid`].
///
/// # Errors
///
/// A reason to log (it names no keys).
pub fn check_batch(inputs: &[RawInput]) -> Result<(), String> {
    if inputs.len() > MAX_BATCH {
        return Err(format!(
            "{} inputs in one batch (max {MAX_BATCH})",
            inputs.len()
        ));
    }
    if let Some(i) = inputs.iter().position(|r| !r.is_valid()) {
        return Err(format!("input {i} of the batch is out of range"));
    }
    Ok(())
}

// ---- Rate limit and held keys ---------------------------------------------------------------

/// True for a key or button release. Releases are never dropped, so the limit cannot leave
/// anything stuck.
pub fn is_release(input: &RawInput) -> bool {
    matches!(
        input,
        RawInput::Key { down: false, .. } | RawInput::MouseButton { down: false, .. }
    )
}

/// A token bucket of [`MAX_INPUTS_PER_SEC`] per second, holding at most one second's worth.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    /// A full bucket.
    pub fn new(now: Instant) -> Self {
        RateLimiter {
            tokens: MAX_INPUTS_PER_SEC as f64,
            last: now,
        }
    }

    /// The inputs of `batch` that may be injected at `now`, in order: everything while tokens
    /// last, then only releases.
    pub fn admit(&mut self, batch: &[RawInput], now: Instant) -> Vec<RawInput> {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        let rate = MAX_INPUTS_PER_SEC as f64;
        self.tokens = (self.tokens + elapsed * rate).min(rate);
        batch
            .iter()
            .filter(|input| {
                if self.tokens >= 1.0 {
                    self.tokens -= 1.0;
                    true
                } else {
                    is_release(input)
                }
            })
            .copied()
            .collect()
    }
}

/// Keys and buttons the helper pressed and has not released.
#[derive(Debug, Clone, Default)]
pub struct Pressed {
    keys: Vec<KeyCode>,
    buttons: Vec<MouseButton>,
}

/// Bound on tracked keys (a keyboard has about 110; anything beyond is ignored).
const MAX_TRACKED: usize = 256;

impl Pressed {
    /// Records inputs that were injected.
    pub fn record(&mut self, inputs: &[RawInput]) {
        for input in inputs {
            match *input {
                RawInput::Key { key, down } => track(&mut self.keys, key, down),
                RawInput::MouseButton { button, down } => track(&mut self.buttons, button, down),
                RawInput::MouseMoveAbs { .. } | RawInput::Wheel { .. } => {}
            }
        }
    }

    /// Releases for everything held (keys first, then buttons), and forgets it.
    pub fn release_all(&mut self) -> Vec<RawInput> {
        let keys = self
            .keys
            .drain(..)
            .rev()
            .map(|key| RawInput::Key { key, down: false });
        let buttons = self
            .buttons
            .drain(..)
            .rev()
            .map(|button| RawInput::MouseButton {
                button,
                down: false,
            });
        keys.chain(buttons).collect()
    }

    /// Nothing is held.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }
}

fn track<T: PartialEq>(held: &mut Vec<T>, item: T, down: bool) {
    let at = held.iter().position(|h| *h == item);
    match (down, at) {
        (true, None) if held.len() < MAX_TRACKED => held.push(item),
        (false, Some(i)) => {
            held.remove(i);
        }
        _ => {}
    }
}

// ---- Service-side decisions -----------------------------------------------------------------

/// Normalizes a Windows path for comparison: no `\\?\` prefix, backslashes, lower case.
pub fn normalize_path(path: &str) -> String {
    let p = path.strip_prefix(r"\\?\").unwrap_or(path);
    p.replace('/', "\\").to_lowercase()
}

/// Checks a [`crate::Request::StartInputHelper`] caller.
///
/// # Errors
///
/// A message for the app (and the log).
pub fn start_check(
    allowed: bool,
    app_path: &str,
    client_image: Option<&str>,
    client_session: Option<u32>,
    console_session: Option<u32>,
) -> Result<(), String> {
    if !allowed {
        return Err("Control of administrator windows is off. An administrator can turn it on with `connected-service elevated-input on`.".into());
    }
    let Some(console) = console_session else {
        return Err("no session is attached to the console".into());
    };
    if client_session != Some(console) {
        return Err("only the Connected app in the console session may ask for this".into());
    }
    match client_image {
        Some(image) if normalize_path(image) == normalize_path(app_path) => Ok(()),
        _ => Err("only the installed Connected app may ask for this".into()),
    }
}

/// What the service does with a start request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartDecision {
    /// Start a helper for the requester.
    Start,
    /// A helper for this requester is already running.
    AlreadyRunning,
    /// A helper for another live client is running.
    Busy,
}

/// `running` is the client PID of the running helper, if one runs.
pub fn start_decision(running: Option<u32>, requester: u32) -> StartDecision {
    match running {
        None => StartDecision::Start,
        Some(pid) if pid == requester => StartDecision::AlreadyRunning,
        Some(_) => StartDecision::Busy,
    }
}

/// Why the helper ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitReason {
    /// The client closed the connection.
    ClientDisconnected,
    /// The client process ended.
    ClientStopped,
    /// The client did not connect within [`CONNECT_TIMEOUT`].
    NeverConnected,
    /// The service process ended, or set the stop event.
    ServiceStopped,
    /// The helper's session is no longer the console's.
    SessionChanged,
}

/// What the helper sees on each tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelperState {
    /// The service process is alive and has not set the stop event.
    pub service_running: bool,
    /// The client process is alive.
    pub client_alive: bool,
    /// The console session is still the helper's.
    pub same_session: bool,
    /// A client has connected at some point.
    pub connected_once: bool,
    /// A client is connected now.
    pub connected: bool,
    /// Time since the helper started.
    pub since_start: Duration,
}

/// The helper's exit rule, checked every tick.
pub fn exit_reason(s: HelperState) -> Option<ExitReason> {
    if !s.service_running {
        Some(ExitReason::ServiceStopped)
    } else if !s.client_alive {
        Some(ExitReason::ClientStopped)
    } else if !s.same_session {
        Some(ExitReason::SessionChanged)
    } else if s.connected_once && !s.connected {
        Some(ExitReason::ClientDisconnected)
    } else if !s.connected_once && s.since_start >= CONNECT_TIMEOUT {
        Some(ExitReason::NeverConnected)
    } else {
        None
    }
}

// ---- Client ---------------------------------------------------------------------------------

/// The app's connection to the elevated-input helper. Keep it open for the whole remote
/// session; dropping it (or the app ending) makes the helper release everything and exit.
pub struct Client {
    #[cfg(windows)]
    inner: crate::win::input_helper::ClientPipe,
    #[cfg(not(windows))]
    never: std::convert::Infallible,
}

impl Client {
    /// Asks the service to start the helper, connects to it, and says hello.
    ///
    /// # Errors
    ///
    /// The service's or helper's refusal (as [`std::io::ErrorKind::PermissionDenied`] with its
    /// message), a missing service or helper, a pipe not owned by SYSTEM, or I/O.
    /// [`std::io::ErrorKind::Unsupported`] off Windows.
    pub fn connect() -> std::io::Result<Client> {
        #[cfg(windows)]
        {
            Ok(Client {
                inner: crate::win::input_helper::ClientPipe::connect()?,
            })
        }
        #[cfg(not(windows))]
        {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "elevated input is only available on Windows",
            ))
        }
    }

    /// Sends one batch (at most [`MAX_BATCH`] valid inputs; longer input is split).
    ///
    /// # Errors
    ///
    /// I/O: the helper is gone. Invalid input is refused here, before it is sent.
    pub fn send(&mut self, inputs: &[RawInput]) -> std::io::Result<()> {
        for chunk in inputs.chunks(MAX_BATCH) {
            check_batch(chunk)
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
            self.write(&ClientMessage::Input {
                inputs: chunk.to_vec(),
            })?;
        }
        Ok(())
    }

    /// Asks the helper to release every key and button it holds.
    ///
    /// # Errors
    ///
    /// I/O: the helper is gone.
    pub fn release_all(&mut self) -> std::io::Result<()> {
        self.write(&ClientMessage::ReleaseAll)
    }

    fn write(&mut self, message: &ClientMessage) -> std::io::Result<()> {
        #[cfg(windows)]
        {
            self.inner.write(message)
        }
        #[cfg(not(windows))]
        {
            let _ = message;
            match self.never {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{decode, encode, read_message};

    fn key(scan: u16, down: bool) -> RawInput {
        RawInput::Key {
            key: KeyCode::Scan(scan, false),
            down,
        }
    }

    fn mv(x: i32) -> RawInput {
        RawInput::MouseMoveAbs { x, y: 100 }
    }

    #[test]
    fn wire_format() {
        assert_eq!(
            &encode(&ClientMessage::Hello { v: 1 }).unwrap()[4..],
            br#"{"type":"hello","v":1}"#
        );
        assert_eq!(
            &encode(&ClientMessage::ReleaseAll).unwrap()[4..],
            br#"{"type":"releaseAll"}"#
        );
        assert_eq!(
            &encode(&HelperMessage::Ready).unwrap()[4..],
            br#"{"type":"ready"}"#
        );
        assert_eq!(
            &encode(&HelperMessage::Refused {
                reason: REFUSED_BUSY.into()
            })
            .unwrap()[4..],
            br#"{"type":"refused","reason":"busy"}"#
        );
        let input = ClientMessage::Input {
            inputs: vec![mv(5), key(0x1E, true)],
        };
        let bytes = encode(&input).unwrap();
        let mut r: &[u8] = &bytes;
        assert_eq!(read_message::<_, ClientMessage>(&mut r).unwrap(), input);
        assert_eq!(
            decode::<ClientMessage>(
                br#"{"type":"input","inputs":[{"t":"mouseMoveAbs","x":1,"y":2}]}"#
            )
            .unwrap(),
            ClientMessage::Input {
                inputs: vec![RawInput::MouseMoveAbs { x: 1, y: 2 }]
            }
        );
    }

    #[test]
    fn rejects_unknown_messages_and_fields_of_other_shapes() {
        assert!(decode::<ClientMessage>(br#"{"type":"run","cmd":"cmd.exe"}"#).is_err());
        assert!(
            decode::<ClientMessage>(br#"{"type":"input","inputs":[{"t":"unicode","c":65}]}"#)
                .is_err()
        );
        assert!(decode::<ClientMessage>(br#"{"type":"hello"}"#).is_err());
        assert!(decode::<ClientMessage>(b"[]").is_err());
    }

    #[test]
    fn hello_checks_the_version() {
        assert_eq!(hello_answer(PROTOCOL_VERSION), HelperMessage::Ready);
        assert_eq!(
            hello_answer(2),
            HelperMessage::Refused {
                reason: REFUSED_VERSION.into()
            }
        );
    }

    #[test]
    fn batches_are_bounded_and_all_valid() {
        assert!(check_batch(&[]).is_ok());
        assert!(check_batch(&vec![mv(1); MAX_BATCH]).is_ok());
        assert!(check_batch(&vec![mv(1); MAX_BATCH + 1]).is_err());
        assert!(
            check_batch(&[mv(1), mv(70_000)]).is_err(),
            "off the desktop"
        );
        assert!(check_batch(&[key(0, true)]).is_err(), "scan code 0");
        assert!(
            check_batch(&[RawInput::Wheel {
                horizontal: false,
                delta: 100_000
            }])
            .is_err()
        );
        assert!(
            check_batch(&[RawInput::Key {
                key: KeyCode::Vk(0xFF),
                down: true
            }])
            .is_err()
        );
    }

    #[test]
    fn rate_limit_drops_the_excess_but_never_releases() {
        let t0 = Instant::now();
        let mut limit = RateLimiter::new(t0);
        let burst = vec![mv(1); MAX_INPUTS_PER_SEC as usize];
        assert_eq!(limit.admit(&burst, t0).len(), burst.len());
        // The bucket is empty: moves and presses are dropped, releases pass.
        let next = [mv(2), key(0x1E, true), key(0x1E, false)];
        assert_eq!(limit.admit(&next, t0), vec![key(0x1E, false)]);
        // Half a second refills half the bucket.
        let later = t0 + Duration::from_millis(500);
        let admitted = limit.admit(&burst, later).len();
        assert_eq!(admitted, MAX_INPUTS_PER_SEC as usize / 2);
        // It never holds more than one second's worth.
        let much_later = later + Duration::from_secs(60);
        let twice = vec![mv(3); 2 * MAX_INPUTS_PER_SEC as usize];
        assert_eq!(
            limit.admit(&twice, much_later).len(),
            MAX_INPUTS_PER_SEC as usize
        );
    }

    #[test]
    fn pressed_keys_and_buttons_are_released() {
        let mut p = Pressed::default();
        p.record(&[
            key(0x1D, true),
            key(0x1E, true),
            key(0x1E, true), // autorepeat: still one press
            RawInput::MouseButton {
                button: MouseButton::Left,
                down: true,
            },
            mv(5),
            key(0x1E, false),
        ]);
        assert!(!p.is_empty());
        assert_eq!(
            p.release_all(),
            vec![
                key(0x1D, false),
                RawInput::MouseButton {
                    button: MouseButton::Left,
                    down: false
                }
            ]
        );
        assert!(p.is_empty());
        assert!(p.release_all().is_empty());
        // A release of something never pressed is not tracked.
        p.record(&[key(0x2A, false)]);
        assert!(p.is_empty());
    }

    #[test]
    fn tracking_is_bounded() {
        let mut p = Pressed::default();
        let many: Vec<RawInput> = (1..=0xFF).flat_map(|s| [key(s, true)]).collect();
        p.record(&many);
        p.record(&[RawInput::Key {
            key: KeyCode::Vk(0x13),
            down: true,
        }]);
        assert!(p.release_all().len() <= MAX_TRACKED);
    }

    #[test]
    fn start_needs_the_setting_the_app_and_the_console_session() {
        let app = r"C:\Users\a\AppData\Local\Connected\Connected.exe";
        assert!(start_check(true, app, Some(app), Some(1), Some(1)).is_ok());
        assert!(
            start_check(
                true,
                app,
                Some(r"\\?\c:\users\A\appdata\local\connected\CONNECTED.EXE"),
                Some(1),
                Some(1)
            )
            .is_ok(),
            "case and the long-path prefix do not matter"
        );
        let off = start_check(false, app, Some(app), Some(1), Some(1)).unwrap_err();
        assert!(off.contains("elevated-input on"), "{off}");
        assert!(start_check(true, app, Some(r"C:\Temp\Connected.exe"), Some(1), Some(1)).is_err());
        assert!(start_check(true, app, None, Some(1), Some(1)).is_err());
        assert!(
            start_check(true, app, Some(app), Some(2), Some(1)).is_err(),
            "other session"
        );
        assert!(start_check(true, app, Some(app), None, Some(1)).is_err());
        assert!(
            start_check(true, app, Some(app), Some(1), None).is_err(),
            "no console"
        );
    }

    #[test]
    fn one_client_at_a_time() {
        assert_eq!(start_decision(None, 7), StartDecision::Start);
        assert_eq!(start_decision(Some(7), 7), StartDecision::AlreadyRunning);
        assert_eq!(start_decision(Some(8), 7), StartDecision::Busy);
    }

    #[test]
    fn exit_rules() {
        let ok = HelperState {
            service_running: true,
            client_alive: true,
            same_session: true,
            connected_once: true,
            connected: true,
            since_start: Duration::from_secs(600),
        };
        assert_eq!(
            exit_reason(ok),
            None,
            "a connected client keeps it alive indefinitely"
        );
        let waiting = HelperState {
            connected_once: false,
            connected: false,
            since_start: Duration::from_secs(1),
            ..ok
        };
        assert_eq!(exit_reason(waiting), None);
        assert_eq!(
            exit_reason(HelperState {
                since_start: CONNECT_TIMEOUT,
                ..waiting
            }),
            Some(ExitReason::NeverConnected)
        );
        assert_eq!(
            exit_reason(HelperState {
                connected: false,
                ..ok
            }),
            Some(ExitReason::ClientDisconnected)
        );
        assert_eq!(
            exit_reason(HelperState {
                client_alive: false,
                ..ok
            }),
            Some(ExitReason::ClientStopped)
        );
        assert_eq!(
            exit_reason(HelperState {
                same_session: false,
                ..ok
            }),
            Some(ExitReason::SessionChanged)
        );
        assert_eq!(
            exit_reason(HelperState {
                service_running: false,
                client_alive: false,
                ..ok
            }),
            Some(ExitReason::ServiceStopped)
        );
    }

    #[test]
    fn names() {
        assert_eq!(pipe_path(3), r"\\.\pipe\opendesk-input-3");
        assert_ne!(pipe_path(1), crate::secure_desktop::pipe_path(1));
        assert_eq!(stop_event_name(42), r"Global\OpenDeskInputHelperStop-42");
        assert_eq!(STOP_EVENT_SDDL, "D:P(A;;GA;;;SY)");
    }

    #[test]
    fn client_is_unsupported_off_windows() {
        if !cfg!(windows) {
            let e = Client::connect().err().unwrap();
            assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
        }
    }
}
