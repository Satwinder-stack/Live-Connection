//! Host-side differences between Windows and macOS, so `host.rs` is the same on both:
//! the input sink and own-window probe, the desktop rectangles input is mapped into, and the
//! OS permissions being controlled needs.
//!
//! On macOS, being controlled needs **Screen Recording** (to capture the screen) and
//! **Accessibility** (to move the mouse and type). Connected only asks for them when the owner
//! clicks "Allow" in Settings; it never prompts by itself.

use opendesk_input::Rect;
use serde::Serialize;

#[cfg(windows)]
pub use opendesk_input::WindowsProbe as Probe;
#[cfg(windows)]
pub use win_sink::HostSink as Sink;
#[cfg(target_os = "macos")]
pub use opendesk_input::{MacEventSink as Sink, MacProbe as Probe};

pub use opendesk_input::{primary_monitor_rect, virtual_desktop_rect};

/// The input sink for a new session.
pub fn sink() -> Sink {
    #[cfg(windows)]
    {
        win_sink::HostSink::new()
    }
    #[cfg(target_os = "macos")]
    {
        opendesk_input::MacEventSink::new(virtual_desktop_rect())
    }
}

/// After displays change: the sink learns the new desktop (macOS maps absolute positions
/// itself; Windows' SendInput needs nothing).
pub fn retarget(sink: &mut Sink, desktop: Rect) {
    #[cfg(target_os = "macos")]
    sink.set_desktop(desktop);
    #[cfg(windows)]
    let _ = (sink, desktop);
}

/// Whether this sink's input reaches administrator windows (through the Connected service's
/// input helper). Until then, `SendInput` can't.
pub fn reaches_elevated(sink: &mut Sink) -> bool {
    #[cfg(windows)]
    {
        sink.helper_connected()
    }
    #[cfg(target_os = "macos")]
    {
        let _ = sink;
        false
    }
}

/// Whether the session wants the input helper: mouse or keyboard allowed. Connecting happens
/// in the background; without the helper, input goes through `SendInput` as before.
pub fn want_helper(sink: &mut Sink, wanted: bool) {
    #[cfg(windows)]
    sink.set_wanted(wanted);
    #[cfg(target_os = "macos")]
    let _ = (sink, wanted);
}

/// Windows: input for apps that run as administrator goes through the Connected service's
/// input helper when the owner allowed it ("Allow control of administrator windows"), and
/// through `SendInput` otherwise or whenever the helper fails. Every permission check has
/// already happened in the host before input reaches this sink.
#[cfg(windows)]
mod win_sink {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use opendesk_input::{InputSink, RawInput, SendInputSink};
    use opendesk_service::input_helper::Client;

    /// After a failed or refused connect, wait this long before trying again.
    const RETRY_AFTER: Duration = Duration::from_secs(15);
    const POLL: Duration = Duration::from_millis(500);

    #[derive(Default)]
    struct Shared {
        client: Mutex<Option<Client>>,
        wanted: AtomicBool,
        stop: AtomicBool,
    }

    pub struct HostSink {
        local: SendInputSink,
        shared: Arc<Shared>,
    }

    impl HostSink {
        pub fn new() -> Self {
            let shared = Arc::new(Shared::default());
            let link = shared.clone();
            // Connecting can take seconds (the service starts the helper): never on the
            // session's input path.
            let _ = std::thread::Builder::new().name("input-helper".into()).spawn(move || run_link(&link));
            Self { local: SendInputSink, shared }
        }

        pub fn helper_connected(&self) -> bool {
            self.shared.client.lock().map(|c| c.is_some()).unwrap_or(false)
        }

        pub fn set_wanted(&mut self, wanted: bool) {
            self.shared.wanted.store(wanted, Ordering::Relaxed);
        }
    }

    impl InputSink for HostSink {
        fn send(&mut self, inputs: &[RawInput]) {
            if let Ok(mut guard) = self.shared.client.lock()
                && let Some(client) = guard.as_mut()
            {
                match client.send(inputs) {
                    Ok(()) => return,
                    Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                        tracing::warn!("input helper refused a batch: {e}");
                        return;
                    }
                    Err(e) => {
                        tracing::warn!("input helper connection failed; using SendInput: {e}");
                        *guard = None;
                    }
                }
            }
            self.local.send(inputs);
        }
    }

    impl Drop for HostSink {
        fn drop(&mut self) {
            self.shared.stop.store(true, Ordering::Relaxed);
            if let Ok(mut guard) = self.shared.client.lock()
                && let Some(mut c) = guard.take()
            {
                let _ = c.release_all();
            }
        }
    }

    fn run_link(shared: &Shared) {
        let mut next_try = Instant::now();
        while !shared.stop.load(Ordering::Relaxed) {
            let wanted = shared.wanted.load(Ordering::Relaxed);
            let connected = shared.client.lock().map(|c| c.is_some()).unwrap_or(false);
            if wanted && !connected && Instant::now() >= next_try {
                match Client::connect() {
                    Ok(c) => {
                        if shared.stop.load(Ordering::Relaxed) {
                            break;
                        }
                        tracing::info!("input helper connected: administrator windows can be controlled");
                        if let Ok(mut g) = shared.client.lock() {
                            *g = Some(c);
                        }
                    }
                    Err(e) => {
                        tracing::debug!("input helper not available: {e}");
                        next_try = Instant::now() + RETRY_AFTER;
                    }
                }
            } else if !wanted
                && connected
                && let Ok(mut g) = shared.client.lock()
                && let Some(mut c) = g.take()
            {
                // Mouse and keyboard were both turned off: close the helper's lease.
                let _ = c.release_all();
                tracing::info!("input helper closed: mouse and keyboard are off");
            }
            std::thread::sleep(POLL);
        }
    }
}

/// The foreground window, if it belongs to an app running as administrator that `SendInput`
/// can't reach. Its handle, so callers can tell one window from the next.
pub fn elevated_foreground() -> Option<isize> {
    #[cfg(windows)]
    {
        opendesk_input::foreground_is_elevated()
            .unwrap_or(false)
            .then(opendesk_input::foreground_window)
    }
    #[cfg(target_os = "macos")]
    {
        None
    }
}

pub const PROBE: Probe = {
    #[cfg(windows)]
    {
        opendesk_input::WindowsProbe
    }
    #[cfg(target_os = "macos")]
    {
        opendesk_input::MacProbe
    }
};

/// What this computer has allowed for being controlled.
#[derive(Serialize, Clone, Copy, Debug)]
#[serde(rename_all = "camelCase")]
pub struct HostPermissions {
    /// The screen can be captured (macOS Screen Recording).
    pub screen: bool,
    /// Mouse and keyboard can be injected (macOS Accessibility).
    pub input: bool,
}

pub fn permissions() -> HostPermissions {
    HostPermissions { screen: opendesk_capture::has_permission(), input: opendesk_input::has_input_permission() }
}

/// Shows the OS prompt for one permission (`screen` or `input`). Only from a click.
pub fn request(kind: &str) -> Result<HostPermissions, String> {
    match kind {
        "screen" => {
            opendesk_capture::request_permission();
        }
        "input" => {
            opendesk_input::request_input_permission();
        }
        _ => return Err("Unknown permission.".into()),
    }
    Ok(permissions())
}
