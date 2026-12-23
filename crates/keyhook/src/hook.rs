//! The Windows low-level keyboard hook. All `unsafe` in the crate is here.

use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{self, Sender};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_ALTDOWN, LLKHF_EXTENDED,
    LLKHF_INJECTED, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_QUIT, WM_SYSKEYDOWN,
};
use windows::core::PCWSTR;

use crate::codes::code_for;
use crate::policy::Router;
use crate::{FocusFilter, KeyEvent, KeyHookError};

struct HookState {
    filter: FocusFilter,
    tx: Sender<KeyEvent>,
    router: Router,
}

impl HookState {
    /// Runs inside the hook: no blocking, no allocation beyond the event's code string.
    fn on_event(&mut self, kb: &KBDLLHOOKSTRUCT, down: bool) -> bool {
        if kb.flags.contains(LLKHF_INJECTED) {
            return false; // SendInput from anyone, including our own host side.
        }
        let Some(code) = code_for(kb.vkCode, kb.scanCode, kb.flags.contains(LLKHF_EXTENDED)) else {
            return false;
        };
        let filter = &self.filter;
        let take = self
            .router
            .handle(code, down, kb.flags.contains(LLKHF_ALTDOWN), || filter());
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

thread_local! {
    static STATE: RefCell<Option<HookState>> = const { RefCell::new(None) };
}

unsafe extern "system" fn hook_proc(ncode: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if ncode == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT valid for this call.
        let kb = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let down = matches!(wparam.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        // Never unwind into Windows: a panicking filter just lets the key through.
        let take = catch_unwind(AssertUnwindSafe(|| {
            STATE.with(|s| match s.try_borrow_mut() {
                Ok(mut s) => s.as_mut().is_some_and(|st| st.on_event(kb, down)),
                Err(_) => false,
            })
        }))
        .unwrap_or(false);
        if take {
            return LRESULT(1);
        }
    }
    // SAFETY: forwarding the unmodified arguments, as the hook contract requires.
    unsafe { CallNextHookEx(None, ncode, wparam, lparam) }
}

/// Modifiers already held when the hook starts. The Windows keys are left out: their presses
/// went to the local system, so treating them as held would send half a combination.
fn held_modifiers() -> Vec<&'static str> {
    const MODS: [(i32, &str); 6] = [
        (0xA0, "ShiftLeft"),
        (0xA1, "ShiftRight"),
        (0xA2, "ControlLeft"),
        (0xA3, "ControlRight"),
        (0xA4, "AltLeft"),
        (0xA5, "AltRight"),
    ];
    MODS.iter()
        // SAFETY: no preconditions.
        .filter(|(vk, _)| unsafe { GetAsyncKeyState(*vk) } < 0)
        .map(|&(_, code)| code)
        .collect()
}

pub(crate) struct HookThread {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl HookThread {
    pub(crate) fn start(
        filter: FocusFilter,
        tx: Sender<KeyEvent>,
    ) -> Result<HookThread, KeyHookError> {
        let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, KeyHookError>>();
        let thread = std::thread::Builder::new()
            .name("opendesk-keyhook".into())
            .spawn(move || run(filter, tx, &ready_tx))
            .map_err(|e| KeyHookError::Thread(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(HookThread {
                thread_id,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(e)
            }
            Err(_) => {
                let _ = thread.join();
                Err(KeyHookError::Thread(
                    "hook thread exited during start-up".into(),
                ))
            }
        }
    }

    pub(crate) fn stop(&mut self) {
        if let Some(thread) = self.thread.take() {
            // SAFETY: posting to a thread id we own; the thread has a message queue.
            if let Err(e) =
                unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, WPARAM(0), LPARAM(0)) }
            {
                tracing::warn!("could not stop the keyboard hook thread: {e}");
                return; // Leave it detached rather than hang in join.
            }
            if thread.join().is_err() {
                tracing::warn!("keyboard hook thread panicked");
            }
        }
    }
}

fn run(filter: FocusFilter, tx: Sender<KeyEvent>, ready: &Sender<Result<u32, KeyHookError>>) {
    let mut msg = MSG::default();
    // Create this thread's message queue so PostThreadMessageW(WM_QUIT) works from the start.
    // SAFETY: valid out-pointer; PM_NOREMOVE leaves the queue untouched.
    let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };

    let mut router = Router::new();
    for code in held_modifiers() {
        router.seed_modifier(code);
    }
    STATE.with(|s| *s.borrow_mut() = Some(HookState { filter, tx, router }));

    // SAFETY: the module handle of our own executable; hook_proc lives for the whole program.
    let hook = unsafe {
        GetModuleHandleW(PCWSTR::null()).and_then(|module| {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(hook_proc),
                Some(HINSTANCE::from(module)),
                0,
            )
        })
    };
    let hook = match hook {
        Ok(h) => h,
        Err(e) => {
            STATE.with(|s| s.borrow_mut().take());
            let _ = ready.send(Err(KeyHookError::Install(e.to_string())));
            return;
        }
    };
    // SAFETY: no preconditions.
    let _ = ready.send(Ok(unsafe { GetCurrentThreadId() }));

    // Low-level hooks are called through this thread's message loop.
    // SAFETY: valid out-pointer. Returns 0 on WM_QUIT and -1 on error.
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}

    // SAFETY: the hook was installed above on this thread.
    if let Err(e) = unsafe { UnhookWindowsHookEx(hook) } {
        tracing::warn!("UnhookWindowsHookEx failed: {e}");
    }
    if let Some(mut state) = STATE.with(|s| s.borrow_mut().take()) {
        // Release on the remote PC anything we pressed there and never released.
        for code in state.router.drain_taken() {
            let _ = state.tx.send(KeyEvent {
                code: code.to_owned(),
                down: false,
            });
        }
    }
}
