//! The macOS keyboard hook: a `CGEventTap` at the session level, inserted at the head, on its
//! own run-loop thread. All `unsafe` for macOS is here.
//!
//! # Permission
//!
//! An event tap that can swallow keys needs the user's consent in System Settings → Privacy
//! & Security (Input Monitoring; recent macOS versions may also ask for Accessibility).
//! [`has_permission`] only checks, and [`request_permission`] shows the system prompt. Nothing
//! here asks by itself: installing without permission returns
//! [`KeyHookError::PermissionDenied`].
//!
//! # Limits
//!
//! - While any app has Secure Event Input on (a password field, Terminal's "Secure Keyboard
//!   Entry"), macOS gives taps no keys at all. Shortcuts then act locally.
//! - The Power-button and Touch ID sequences, and media/brightness keys
//!   (`NX_SYSDEFINED` events), are not keyboard events and always stay local.
//! - Whether Cmd+Option+Esc can be taken depends on the macOS version. If it can't, it opens
//!   Force Quit locally, as the user would expect.
//! - Events not from the HID system (posted by software, including our own host-side input
//!   injection) are ignored, as `LLKHF_INJECTED` events are on Windows.
//! - macOS disables a tap whose callback is too slow (`kCGEventTapDisabledByTimeout`), and
//!   when the user's input disables it. The callback re-enables it at once. Like the Windows
//!   hook, it only checks focus and sends to a channel.

use std::cell::RefCell;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::{NonNull, null_mut};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;

use objc2_core_foundation::{
    CFMachPort, CFRetained, CFRunLoop, kCFRunLoopCommonModes, kCFRunLoopDefaultMode,
};
use objc2_core_graphics::{
    CGEvent, CGEventField, CGEventFlags, CGEventMask, CGEventSource, CGEventSourceStateID,
    CGEventTapLocation, CGEventTapOptions, CGEventTapPlacement, CGEventTapProxy, CGEventType,
    CGPreflightListenEventAccess, CGRequestListenEventAccess,
};

use crate::mac_codes::{code_for_mac, held_modifiers, modifier_down};
use crate::policy::{Platform, Router};
use crate::{FocusFilter, KeyEvent, KeyHookError};

/// Whether this process may install the tap (Input Monitoring granted). Never prompts.
pub fn has_permission() -> bool {
    CGPreflightListenEventAccess()
}

/// Shows the system's Input Monitoring prompt if the user hasn't decided yet, and returns
/// whether access is granted now. If the user already said no, macOS shows nothing and they
/// must change it in System Settings. Usually the grant only takes effect after the app
/// restarts.
pub fn request_permission() -> bool {
    CGRequestListenEventAccess()
}

struct TapState {
    filter: FocusFilter,
    tx: Sender<KeyEvent>,
    router: Router,
    /// Set right after creation, for re-enabling the tap from the callback.
    tap: Option<CFRetained<CFMachPort>>,
}

impl TapState {
    /// Runs inside the tap: no blocking, no allocation beyond the event's code string.
    fn on_event(&mut self, kind: CGEventType, event: &CGEvent) -> bool {
        let state_id = CGEvent::integer_value_field(Some(event), CGEventField::EventSourceStateID);
        if state_id != i64::from(CGEventSourceStateID::HIDSystemState.0) {
            return false; // posted by software, including our own host side
        }
        let keycode =
            CGEvent::integer_value_field(Some(event), CGEventField::KeyboardEventKeycode) as u16;
        let Some(code) = code_for_mac(keycode) else {
            return false;
        };
        let flags = CGEvent::flags(Some(event));
        let down = match kind {
            CGEventType::KeyDown => true,
            CGEventType::KeyUp => false,
            CGEventType::FlagsChanged => match modifier_down(keycode, flags.0) {
                Some(down) => down,
                None => return false, // Caps Lock, Fn
            },
            _ => return false,
        };
        let filter = &self.filter;
        let take = self.router.handle(
            code,
            down,
            flags.contains(CGEventFlags::MaskAlternate),
            || filter(),
        );
        if take {
            // An unbounded std channel: send never blocks.
            let _ = self.tx.send(KeyEvent {
                code: code.to_owned(),
                down,
            });
        }
        take
    }
}

unsafe extern "C-unwind" fn tap_callback(
    _proxy: CGEventTapProxy,
    kind: CGEventType,
    event: NonNull<CGEvent>,
    user_info: *mut c_void,
) -> *mut CGEvent {
    let pass = event.as_ptr();
    // SAFETY: user_info is the `RefCell<TapState>` that `run` keeps alive until after the
    // tap is invalidated and removed from the run loop, and the tap only calls back on that
    // thread.
    let state = unsafe { &*(user_info as *const RefCell<TapState>) };
    if kind == CGEventType::TapDisabledByTimeout || kind == CGEventType::TapDisabledByUserInput {
        if let Ok(s) = state.try_borrow()
            && let Some(tap) = &s.tap
        {
            CGEvent::tap_enable(tap, true);
            tracing::debug!("keyboard tap re-enabled after {kind:?}");
        }
        return pass;
    }
    // SAFETY: the event is valid for the duration of the callback.
    let event = unsafe { event.as_ref() };
    // Never unwind into the window server: a panicking filter just lets the key through.
    let take = catch_unwind(AssertUnwindSafe(|| {
        state
            .try_borrow_mut()
            .is_ok_and(|mut s| s.on_event(kind, event))
    }))
    .unwrap_or(false);
    if take { null_mut() } else { pass }
}

/// The tap thread's run loop, so `stop` can end it from another thread.
struct RunLoopHandle(CFRetained<CFRunLoop>);

// SAFETY: CFRunLoopStop and CFRunLoopWakeUp may be called from any thread (Apple's
// thread-safety summary for Core Foundation run loops); nothing else is called through it.
unsafe impl Send for RunLoopHandle {}

pub(crate) struct TapThread {
    run_loop: RunLoopHandle,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl TapThread {
    pub(crate) fn start(
        filter: FocusFilter,
        tx: Sender<KeyEvent>,
    ) -> Result<TapThread, KeyHookError> {
        if !has_permission() {
            return Err(KeyHookError::PermissionDenied);
        }
        let stopping = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<RunLoopHandle, KeyHookError>>();
        let thread = {
            let stopping = stopping.clone();
            std::thread::Builder::new()
                .name("opendesk-keyhook".into())
                .spawn(move || run(filter, tx, &stopping, &ready_tx))
                .map_err(|e| KeyHookError::Thread(e.to_string()))?
        };
        match ready_rx.recv() {
            Ok(Ok(run_loop)) => Ok(TapThread {
                run_loop,
                stopping,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(KeyHookError::Thread(
                    "keyboard tap thread exited during start-up".into(),
                ))
            }
        }
    }

    pub(crate) fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // The flag covers a stop that lands between two run-loop slices.
            self.stopping.store(true, Ordering::SeqCst);
            self.run_loop.0.stop();
            self.run_loop.0.wake_up();
            if thread.join().is_err() {
                tracing::warn!("keyboard tap thread panicked");
            }
        }
    }
}

fn run(
    filter: FocusFilter,
    tx: Sender<KeyEvent>,
    stopping: &AtomicBool,
    ready: &Sender<Result<RunLoopHandle, KeyHookError>>,
) {
    let mut router = Router::for_platform(Platform::Mac);
    for code in held_modifiers(CGEventSource::flags_state(CGEventSourceStateID::HIDSystemState).0) {
        router.seed_modifier(code);
    }
    let state = Box::new(RefCell::new(TapState {
        filter,
        tx,
        router,
        tap: None,
    }));
    let state_ptr: *const RefCell<TapState> = &*state;

    let mask: CGEventMask = (1 << CGEventType::KeyDown.0)
        | (1 << CGEventType::KeyUp.0)
        | (1 << CGEventType::FlagsChanged.0);
    // SAFETY: the callback matches CGEventTapCallBack, and user_info points to `state`, which
    // outlives the tap (see the end of this function).
    let tap = unsafe {
        CGEvent::tap_create(
            CGEventTapLocation::SessionEventTap,
            CGEventTapPlacement::HeadInsertEventTap,
            CGEventTapOptions::Default,
            mask,
            Some(tap_callback),
            state_ptr as *mut c_void,
        )
    };
    let Some(tap) = tap else {
        // Preflight said yes, but creation still failed: typically Accessibility is also
        // required on this macOS version.
        let _ = ready.send(Err(KeyHookError::PermissionDenied));
        return;
    };
    let Some(source) = CFMachPort::new_run_loop_source(None, Some(&tap), 0) else {
        tap.invalidate();
        let _ = ready.send(Err(KeyHookError::Install(
            "could not create a run-loop source for the keyboard tap".into(),
        )));
        return;
    };
    let Some(run_loop) = CFRunLoop::current() else {
        tap.invalidate();
        let _ = ready.send(Err(KeyHookError::Install("no run loop".into())));
        return;
    };
    state.borrow_mut().tap = Some(tap.clone());
    // SAFETY: reading Core Foundation's constant mode names.
    let (common, default) = unsafe { (kCFRunLoopCommonModes, kCFRunLoopDefaultMode) };
    run_loop.add_source(Some(&source), common);
    CGEvent::tap_enable(&tap, true);
    let _ = ready.send(Ok(RunLoopHandle(run_loop.clone())));

    // Short slices, so a stop that arrives before the first slice starts is still seen.
    while !stopping.load(Ordering::SeqCst) {
        CFRunLoop::run_in_mode(default, 0.25, false);
    }

    CGEvent::tap_enable(&tap, false);
    source.invalidate();
    tap.invalidate();
    // The tap can no longer call back, so `state` may go.
    let mut state = state.into_inner();
    state.tap = None;
    // Release on the remote PC anything we pressed there and never released.
    for code in state.router.drain_taken() {
        let _ = state.tx.send(KeyEvent {
            code: code.to_owned(),
            down: false,
        });
    }
}
