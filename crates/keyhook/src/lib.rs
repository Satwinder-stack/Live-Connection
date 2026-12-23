//! Sends system shortcuts to the remote PC while the session window has focus.
//!
//! The local system handles keys like Win, Alt+Tab or Ctrl+Esc before any window sees them, so
//! the session window's webview cannot forward them. [`KeyHook`] installs a low-level keyboard
//! hook (`WH_KEYBOARD_LL`) that takes those keys while the session window is focused: it
//! swallows them locally and reports them through a callback, as W3C `KeyboardEvent.code`
//! values that `opendesk_input::keymap` accepts. All other keys pass through untouched and
//! reach the webview as usual. See [`is_system_shortcut`] for the exact list.
//!
//! On macOS a `CGEventTap` does the same job (Cmd+Tab, Cmd+Space, Cmd+Q, Ctrl+arrows...; see
//! [`is_mac_system_shortcut`]). It needs the user's Input Monitoring permission: see
//! [`has_permission`] and [`request_permission`], and the `mac` module's limits.
//!
//! # Limits (Windows)
//!
//! - **Ctrl+Alt+Del** is the secure attention sequence. Windows handles it in the kernel and
//!   Winlogon, below any hook, so it always goes to the local PC. The session needs its own
//!   "send Ctrl+Alt+Del" action.
//! - **Win+L** (lock) is also handled below hooks and locks the local PC.
//! - Events injected with `SendInput` (`LLKHF_INJECTED`) are ignored, so a host on the same PC
//!   cannot loop its own input back.
//! - Windows silently removes a low-level hook whose callback takes too long (about 1 s, the
//!   `LowLevelHooksTimeout`). The callback only checks focus and sends to a channel. Your
//!   `on_key` runs on a separate thread and may take its time.
//! - While the session window is focused, Alt+Tab goes to the remote PC, so the user leaves
//!   the session window with the mouse. That is the point. Make the focus filter return
//!   false when the user turns "send system keys" off.

mod codes;
#[cfg(windows)]
mod hook;
#[cfg(target_os = "macos")]
mod mac;
mod mac_codes;
mod policy;

use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

pub use codes::code_for;
pub use mac_codes::code_for_mac;
pub use policy::{Modifiers, Platform, Router, is_mac_system_shortcut, is_system_shortcut};

/// Whether this process may install the hook. On macOS, whether Input Monitoring is granted
/// (it never prompts). Elsewhere always true: Windows needs no permission.
pub fn has_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::has_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// On macOS, shows the system's Input Monitoring prompt if the user hasn't decided yet, and
/// returns whether access is granted. Call it only from an explicit user action ("Allow
/// keyboard shortcuts..."). [`KeyHook::install`] never asks by itself. A grant usually takes
/// effect after the app restarts, and a refusal can only be changed in System Settings →
/// Privacy & Security → Input Monitoring. Elsewhere it does nothing and returns true.
pub fn request_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::request_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// A key the hook took from the local system, for the remote PC.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyEvent {
    /// W3C `KeyboardEvent.code`, e.g. `"MetaLeft"`, `"Tab"`, `"AltLeft"`.
    pub code: String,
    /// True for press (and auto-repeat), false for release.
    pub down: bool,
}

/// "Should system keys go to the remote PC right now?", typically "is the session window
/// focused?". Called inside the hook, only for keys that would be taken. It must return
/// within a few milliseconds: read an `AtomicBool` kept up to date by the window's focus
/// events, rather than calling into the UI.
pub type FocusFilter = Arc<dyn Fn() -> bool + Send + Sync>;

/// Errors from installing the hook.
#[derive(Debug, thiserror::Error)]
pub enum KeyHookError {
    /// `SetWindowsHookExW` failed.
    #[error("could not install the keyboard hook: {0}")]
    Install(String),
    /// A thread could not be started.
    #[error("keyboard hook thread: {0}")]
    Thread(String),
    /// macOS: the user hasn't granted Input Monitoring (or Accessibility) to this app.
    #[error(
        "keyboard shortcuts need permission: allow this app in System Settings → Privacy & \
         Security → Input Monitoring (and Accessibility), then restart it"
    )]
    PermissionDenied,
    /// Keyboard hooks are only implemented on Windows and macOS.
    #[error("keyboard hooks are not supported on this platform")]
    Unsupported,
}

/// An installed low-level keyboard hook. Dropping it removes the hook.
///
/// It uses two threads: one runs the hook and its message loop, the other calls `on_key`.
/// On drop, the remote PC receives a release for every taken key that is still down, so
/// nothing stays stuck there.
pub struct KeyHook {
    #[cfg(windows)]
    hook: hook::HookThread,
    #[cfg(target_os = "macos")]
    hook: mac::TapThread,
    dispatcher: Option<JoinHandle<()>>,
}

impl KeyHook {
    /// Installs the hook.
    ///
    /// `filter` decides whether system keys currently go to the remote PC (see [`FocusFilter`]).
    /// `on_key` receives each taken key, in order, on a dedicated thread.
    ///
    /// # Errors
    ///
    /// [`KeyHookError::Install`] if the system refuses the hook, [`KeyHookError::Thread`] if a
    /// thread cannot start, [`KeyHookError::PermissionDenied`] on macOS without Input
    /// Monitoring, [`KeyHookError::Unsupported`] elsewhere.
    pub fn install<F>(filter: FocusFilter, mut on_key: F) -> Result<KeyHook, KeyHookError>
    where
        F: FnMut(KeyEvent) + Send + 'static,
    {
        let (tx, rx) = mpsc::channel::<KeyEvent>();
        let dispatcher = std::thread::Builder::new()
            .name("opendesk-keyhook-events".into())
            .spawn(move || {
                for event in rx {
                    on_key(event);
                }
            })
            .map_err(|e| KeyHookError::Thread(e.to_string()))?;
        #[cfg(windows)]
        {
            // If start fails, tx is dropped inside it and the dispatcher ends by itself.
            let hook = hook::HookThread::start(filter, tx)?;
            Ok(KeyHook {
                hook,
                dispatcher: Some(dispatcher),
            })
        }
        #[cfg(target_os = "macos")]
        {
            let hook = mac::TapThread::start(filter, tx)?;
            Ok(KeyHook {
                hook,
                dispatcher: Some(dispatcher),
            })
        }
        #[cfg(not(any(windows, target_os = "macos")))]
        {
            let _ = (filter, tx, dispatcher);
            Err(KeyHookError::Unsupported)
        }
    }
}

impl Drop for KeyHook {
    fn drop(&mut self) {
        #[cfg(any(windows, target_os = "macos"))]
        self.hook.stop();
        // The hook thread owned the only sender, so the dispatcher drains the final releases
        // and ends.
        if let Some(d) = self.dispatcher.take()
            && d.join().is_err()
        {
            tracing::warn!("keyboard hook event thread panicked");
        }
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;

    /// Installs a real hook for a moment. With the filter returning false it takes no keys,
    /// but it still sees the user's typing, so it is not run by default:
    ///   cargo test -p opendesk-keyhook -- --ignored
    #[test]
    #[ignore = "installs a system-wide keyboard hook"]
    fn installs_and_removes_a_real_hook() {
        if !has_permission() {
            println!("no Input Monitoring permission; skipped");
            return;
        }
        let hook = KeyHook::install(Arc::new(|| false), |_| {}).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(100));
        drop(hook);
    }
}
