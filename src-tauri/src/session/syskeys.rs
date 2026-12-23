//! Controller side: system shortcuts (Win, Alt+Tab, Ctrl+Esc, …) for the remote computer.
//!
//! Windows handles those keys before the session window's webview sees them, so a low-level
//! keyboard hook ([`opendesk_keyhook`]) takes them instead, but only while all of these hold:
//! the session's own window is the foreground window, the host allows keyboard control, and
//! the local user has not switched the feature off in the session toolbar. Otherwise every key
//! behaves locally as usual. Ctrl+Alt+Del and Win+L always stay local (Windows limits).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use opendesk_keyhook::KeyHook;
use opendesk_proto::{Control, InputEvent};
use tokio::sync::mpsc;

pub struct SystemKeys {
    /// The session window's handle; 0 until the window attaches (Windows).
    hwnd: AtomicIsize,
    /// Whether the session window has keyboard focus, from window events (macOS, where there
    /// is no cheap foreground-window query the hook thread could make).
    focused: AtomicBool,
    /// The local user's toolbar switch.
    enabled: AtomicBool,
    /// The host's keyboard permission.
    allowed: AtomicBool,
    /// Send Cmd as Ctrl (a Mac controlling a Windows PC, so Cmd+C copies there too).
    cmd_as_ctrl: AtomicBool,
}

impl SystemKeys {
    pub fn new(allowed: bool) -> Arc<Self> {
        Arc::new(SystemKeys {
            hwnd: AtomicIsize::new(0),
            focused: AtomicBool::new(false),
            enabled: AtomicBool::new(true),
            allowed: AtomicBool::new(allowed),
            cmd_as_ctrl: AtomicBool::new(false),
        })
    }

    pub fn set_window(&self, hwnd: isize) {
        self.hwnd.store(hwnd, Ordering::Relaxed);
    }

    pub fn set_focused(&self, on: bool) {
        self.focused.store(on, Ordering::Relaxed);
    }

    pub fn set_cmd_as_ctrl(&self, on: bool) {
        self.cmd_as_ctrl.store(on, Ordering::Relaxed);
    }

    /// The key code to send for `code`: Cmd (Meta) becomes Ctrl when Cmd→Ctrl is on.
    /// Every key from this computer passes here, whether from the page or the hook.
    pub fn map_code(&self, code: &mut String) {
        if self.cmd_as_ctrl.load(Ordering::Relaxed) {
            match code.as_str() {
                "MetaLeft" => *code = "ControlLeft".into(),
                "MetaRight" => *code = "ControlRight".into(),
                _ => {}
            }
        }
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    pub fn set_allowed(&self, on: bool) {
        self.allowed.store(on, Ordering::Relaxed);
    }

    /// Called inside the hook: must stay a few atomic loads (and one cheap Win32 call).
    fn active(&self) -> bool {
        self.enabled.load(Ordering::Relaxed) && self.allowed.load(Ordering::Relaxed) && self.has_focus()
    }

    #[cfg(windows)]
    fn has_focus(&self) -> bool {
        let hwnd = self.hwnd.load(Ordering::Relaxed);
        hwnd != 0 && opendesk_input::foreground_window() == hwnd
    }

    #[cfg(not(windows))]
    fn has_focus(&self) -> bool {
        self.focused.load(Ordering::Relaxed)
    }
}

/// Installs the hook for one session. `None` (logged) if Windows refuses it: the session then
/// works without system shortcuts. Dropping the hook sends releases for any key still held.
pub fn install(keys: Arc<SystemKeys>, outbound: mpsc::Sender<Control>) -> Option<KeyHook> {
    let filter: opendesk_keyhook::FocusFilter = Arc::new(move || keys.active());
    let hook = KeyHook::install(filter, move |k| {
        // try_send: this runs on the hook's own thread, and must never wait on a session that
        // has stopped reading (dropping the hook joins this thread).
        let _ = outbound.try_send(Control::Input { event: InputEvent::Key { code: k.code, down: k.down } });
    });
    match hook {
        Ok(h) => Some(h),
        Err(e) => {
            tracing::warn!("system shortcuts will stay on this computer: {e}");
            None
        }
    }
}

/// Whether Cmd→Ctrl applies at all: this computer is a Mac and the other one isn't.
pub fn cmd_as_ctrl_applies(peer_os: &str) -> bool {
    cfg!(target_os = "macos") && peer_os != "macos"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmd_becomes_ctrl_only_when_on() {
        let k = SystemKeys::new(true);
        let mut c = "MetaLeft".to_string();
        k.map_code(&mut c);
        assert_eq!(c, "MetaLeft");
        k.set_cmd_as_ctrl(true);
        for (from, to) in [("MetaLeft", "ControlLeft"), ("MetaRight", "ControlRight"), ("AltLeft", "AltLeft"), ("KeyC", "KeyC")] {
            let mut c = from.to_string();
            k.map_code(&mut c);
            assert_eq!(c, to);
        }
    }
}
