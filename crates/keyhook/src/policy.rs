//! Which keys to take from the local system, as pure functions of key, modifier state and focus.

use std::collections::HashSet;

/// Modifier keys currently held, as seen by the hook.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modifiers {
    /// Either Ctrl.
    pub ctrl: bool,
    /// Either Alt.
    pub alt: bool,
    /// Either Shift.
    pub shift: bool,
    /// Either Windows key (Command on macOS).
    pub win: bool,
}

/// Whose system shortcuts a [`Router`] takes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Platform {
    /// [`is_system_shortcut`].
    #[default]
    Windows,
    /// [`is_mac_system_shortcut`].
    Mac,
}

impl Platform {
    /// The platform this build runs on (Windows rules everywhere but macOS).
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Windows
        }
    }

    fn is_system_shortcut(self, code: &str, m: Modifiers) -> bool {
        match self {
            Platform::Windows => is_system_shortcut(code, m),
            Platform::Mac => is_mac_system_shortcut(code, m),
        }
    }
}

/// True for keys that the local system would act on before the session window's webview
/// could see them, so they must be taken by the hook and sent to the remote PC:
///
/// - the Windows keys, the Menu (Apps) key and PrintScreen, alone;
/// - Tab, Escape and F4 with Alt or Ctrl (Alt+Tab, Alt+Esc, Ctrl+Esc, Ctrl+Shift+Esc,
///   Alt+F4...);
/// - Space with Alt (the window menu);
/// - every key while a Windows key is held (Win+R, Win+D, Win+Shift+S...). The Windows key never
///   reaches the webview, so the rest of the combination must travel the same path, in order.
pub fn is_system_shortcut(code: &str, m: Modifiers) -> bool {
    match code {
        "MetaLeft" | "MetaRight" | "ContextMenu" | "PrintScreen" => true,
        "Tab" | "Escape" | "F4" if m.alt || m.ctrl => true,
        "Space" if m.alt => true,
        _ => m.win,
    }
}

/// The macOS counterpart of [`is_system_shortcut`]: keys macOS acts on before the session
/// window's webview could see them. `m.win` means Command.
///
/// - Command alone, and **every** key while Command is held: Cmd+Tab (app switcher),
///   Cmd+Space (Spotlight), Cmd+Q/W/H/M (the local app's menu would act on them),
///   Cmd+Option+Esc (Force Quit), Cmd+Shift+3/4/5 (screenshots)... Like the Windows key, the
///   rest of the combination must travel the same path as Command, in order. Command reaches
///   the remote PC as `MetaLeft`/`MetaRight`; mapping it to Control for a Windows remote is
///   the caller's choice.
/// - Control with the arrows (Mission Control, App Exposé, switching Spaces), with Space
///   (input source) and with digits (switching to Desktop N, when enabled).
pub fn is_mac_system_shortcut(code: &str, m: Modifiers) -> bool {
    match code {
        "MetaLeft" | "MetaRight" => true,
        "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown" | "Space" if m.ctrl => true,
        _ if m.ctrl && code.starts_with("Digit") => true,
        _ => m.win,
    }
}

/// Per-hook state: tracks modifiers and which keys were taken, and decides each event.
///
/// The rule that prevents stuck keys: once a key's press has been taken, its repeats and its
/// release are taken too, even if the session window has lost focus by then. The local
/// system never saw the press, so it must not see a lone release. The remote PC saw the
/// press, so it must see the release. A key whose press went to the local system keeps
/// going there.
#[derive(Debug, Default)]
pub struct Router {
    platform: Platform,
    held_modifiers: HashSet<&'static str>,
    taken: HashSet<&'static str>,
}

impl Router {
    /// A router with no keys held, applying the Windows rules.
    pub fn new() -> Self {
        Self::default()
    }

    /// A router with no keys held, applying `platform`'s rules.
    pub fn for_platform(platform: Platform) -> Self {
        Router {
            platform,
            ..Self::default()
        }
    }

    /// Records a modifier that was already held when the hook started.
    pub fn seed_modifier(&mut self, code: &'static str) {
        if modifier_kind(code).is_some() {
            self.held_modifiers.insert(code);
        }
    }

    /// The modifier state the router has observed.
    pub fn modifiers(&self) -> Modifiers {
        let mut m = Modifiers::default();
        for code in &self.held_modifiers {
            match modifier_kind(code) {
                Some(Kind::Ctrl) => m.ctrl = true,
                Some(Kind::Alt) => m.alt = true,
                Some(Kind::Shift) => m.shift = true,
                Some(Kind::Win) => m.win = true,
                None => {}
            }
        }
        m
    }

    /// Decides one key event. Returns true if the key is taken: swallowed locally and sent
    /// to the remote PC.
    ///
    /// `alt_flag` is the hook's own "Alt is down" flag (`LLKHF_ALTDOWN`), combined with the
    /// tracked state. `focused` is only called for keys that would be taken, so it can be
    /// relatively costly. It must still be fast: it runs inside the hook.
    pub fn handle(
        &mut self,
        code: &'static str,
        down: bool,
        alt_flag: bool,
        focused: impl FnOnce() -> bool,
    ) -> bool {
        let take = if self.taken.contains(code) {
            if !down {
                self.taken.remove(code);
            }
            true
        } else if down {
            let mut mods = self.modifiers();
            mods.alt |= alt_flag;
            let take = self.platform.is_system_shortcut(code, mods) && focused();
            if take {
                self.taken.insert(code);
            }
            take
        } else {
            false
        };
        if modifier_kind(code).is_some() {
            if down {
                self.held_modifiers.insert(code);
            } else {
                self.held_modifiers.remove(code);
            }
        }
        take
    }

    /// Keys whose press was taken and whose release has not happened yet. Send a release for
    /// each when the hook goes away, so nothing stays down on the remote PC.
    pub fn drain_taken(&mut self) -> Vec<&'static str> {
        let mut keys: Vec<_> = self.taken.drain().collect();
        keys.sort_unstable();
        keys
    }
}

enum Kind {
    Ctrl,
    Alt,
    Shift,
    Win,
}

fn modifier_kind(code: &str) -> Option<Kind> {
    Some(match code {
        "ControlLeft" | "ControlRight" => Kind::Ctrl,
        "AltLeft" | "AltRight" => Kind::Alt,
        "ShiftLeft" | "ShiftRight" => Kind::Shift,
        "MetaLeft" | "MetaRight" => Kind::Win,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NONE: Modifiers = Modifiers {
        ctrl: false,
        alt: false,
        shift: false,
        win: false,
    };
    const ALT: Modifiers = Modifiers { alt: true, ..NONE };
    const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };
    const WIN: Modifiers = Modifiers { win: true, ..NONE };
    const SHIFT: Modifiers = Modifiers {
        shift: true,
        ..NONE
    };

    #[test]
    fn decision_table() {
        let cases: &[(&str, Modifiers, bool)] = &[
            ("MetaLeft", NONE, true),
            ("MetaRight", NONE, true),
            ("ContextMenu", NONE, true),
            ("PrintScreen", NONE, true),
            ("PrintScreen", ALT, true),
            ("Tab", NONE, false),
            ("Tab", SHIFT, false),
            ("Tab", ALT, true),
            (
                "Tab",
                Modifiers {
                    alt: true,
                    shift: true,
                    ..NONE
                },
                true,
            ),
            ("Tab", CTRL, true),
            ("Escape", NONE, false),
            ("Escape", CTRL, true),
            (
                "Escape",
                Modifiers {
                    ctrl: true,
                    shift: true,
                    ..NONE
                },
                true,
            ),
            ("Escape", ALT, true),
            ("F4", NONE, false),
            ("F4", ALT, true),
            ("F4", CTRL, true),
            ("Space", NONE, false),
            ("Space", ALT, true),
            ("KeyR", NONE, false),
            ("KeyR", WIN, true),
            ("KeyD", WIN, true),
            ("ShiftLeft", WIN, true),
            ("KeyC", CTRL, false),
            ("KeyV", CTRL, false),
            ("F5", NONE, false),
            ("AltLeft", NONE, false),
            ("ControlLeft", NONE, false),
            ("Enter", ALT, false),
        ];
        for &(code, m, want) in cases {
            assert_eq!(is_system_shortcut(code, m), want, "{code} with {m:?}");
        }
    }

    #[test]
    fn mac_decision_table() {
        let cases: &[(&str, Modifiers, bool)] = &[
            ("MetaLeft", NONE, true),
            ("MetaRight", NONE, true),
            ("Tab", WIN, true),   // Cmd+Tab
            ("Space", WIN, true), // Spotlight
            ("KeyQ", WIN, true),  // Quit, must not quit the local app
            ("KeyH", WIN, true),
            (
                "Escape",
                Modifiers {
                    win: true,
                    alt: true,
                    ..NONE
                },
                true,
            ), // Force Quit
            (
                "Digit4",
                Modifiers {
                    win: true,
                    shift: true,
                    ..NONE
                },
                true,
            ),
            ("ArrowLeft", CTRL, true), // Spaces
            ("ArrowUp", CTRL, true),   // Mission Control
            ("ArrowDown", CTRL, true), // App Exposé
            ("Space", CTRL, true),     // input source
            ("Digit2", CTRL, true),    // Desktop 2
            // Not shortcuts on a Mac: they reach the webview normally.
            ("Tab", ALT, false),
            ("Tab", CTRL, false),
            ("Escape", CTRL, false),
            ("F4", ALT, false),
            ("Space", ALT, false),
            ("ContextMenu", NONE, false),
            ("PrintScreen", NONE, false),
            ("ArrowLeft", NONE, false),
            ("ArrowLeft", SHIFT, false),
            ("KeyC", CTRL, false),
            ("KeyQ", NONE, false),
            ("ControlLeft", NONE, false),
            ("AltLeft", NONE, false),
        ];
        for &(code, m, want) in cases {
            assert_eq!(is_mac_system_shortcut(code, m), want, "{code} with {m:?}");
        }
    }

    #[test]
    fn mac_router_cmd_tab_and_release() {
        let mut r = Router::for_platform(Platform::Mac);
        assert!(r.handle("MetaLeft", true, false, || true));
        assert!(r.handle("Tab", true, false, || true));
        assert!(r.handle("Tab", false, false, || true));
        // Focus leaves while Command is held: its release still goes to the remote.
        assert!(r.handle("MetaLeft", false, false, || false));
        // Alt+Tab is not a Mac shortcut, but the Windows router takes it.
        r.handle("AltLeft", true, false, || true);
        assert!(!r.handle("Tab", true, true, || true));
        let mut w = Router::new();
        assert!(w.handle("Tab", true, true, || true));
    }

    #[test]
    fn mac_cmd_q_stays_local_without_focus() {
        let mut r = Router::for_platform(Platform::Mac);
        assert!(!r.handle("MetaLeft", true, false, || false));
        assert!(!r.handle("KeyQ", true, false, || false));
        assert!(!r.handle("KeyQ", false, false, || false));
        assert!(!r.handle("MetaLeft", false, false, || false));
    }

    #[test]
    fn current_platform() {
        let want = if cfg!(target_os = "macos") {
            Platform::Mac
        } else {
            Platform::Windows
        };
        assert_eq!(Platform::current(), want);
    }

    #[test]
    fn nothing_is_taken_without_focus() {
        let mut r = Router::new();
        assert!(!r.handle("MetaLeft", true, false, || false));
        assert!(!r.handle("MetaLeft", false, false, || false));
        r.handle("AltLeft", true, false, || false);
        assert!(!r.handle("Tab", true, true, || false));
    }

    #[test]
    fn alt_tab_takes_only_the_tab() {
        let mut r = Router::new();
        assert!(
            !r.handle("AltLeft", true, false, || true),
            "Alt goes to the webview"
        );
        assert!(r.handle("Tab", true, true, || true));
        assert!(r.handle("Tab", false, true, || true));
        assert!(
            r.handle("Tab", true, true, || true),
            "second Tab while Alt held"
        );
        assert!(r.handle("Tab", false, true, || true));
        assert!(!r.handle("AltLeft", false, false, || true));
        assert!(
            !r.handle("Tab", true, false, || true),
            "plain Tab is the webview's"
        );
    }

    #[test]
    fn alt_flag_alone_counts_as_alt() {
        // Alt was held before the hook started, so only the hook flag knows.
        let mut r = Router::new();
        assert!(r.handle("Tab", true, true, || true));
    }

    #[test]
    fn win_combination_travels_together() {
        let mut r = Router::new();
        assert!(r.handle("MetaLeft", true, false, || true));
        assert!(r.modifiers().win);
        assert!(r.handle("KeyR", true, false, || true));
        assert!(r.handle("KeyR", false, false, || true));
        assert!(r.handle("MetaLeft", false, false, || true));
        assert!(!r.modifiers().win);
        assert!(!r.handle("KeyR", true, false, || true));
    }

    #[test]
    fn release_after_focus_loss_is_still_taken() {
        let mut r = Router::new();
        assert!(r.handle("MetaLeft", true, false, || true));
        // Focus moves away while the key is held: repeats and the release stay with the remote.
        assert!(r.handle("MetaLeft", true, false, || false));
        assert!(r.handle("MetaLeft", false, false, || false));
        // Fully released: the next press follows focus again.
        assert!(!r.handle("MetaLeft", true, false, || false));
    }

    #[test]
    fn press_given_to_local_system_keeps_its_release_local() {
        let mut r = Router::new();
        assert!(!r.handle("MetaLeft", true, false, || false));
        // Focus arrives while held: the release must reach the local system, or Win sticks.
        assert!(!r.handle("MetaLeft", false, false, || true));
    }

    #[test]
    fn focus_is_only_queried_for_candidates() {
        let mut r = Router::new();
        let mut calls = 0;
        r.handle("KeyA", true, false, || {
            calls += 1;
            true
        });
        r.handle("KeyA", false, false, || {
            calls += 1;
            true
        });
        assert_eq!(calls, 0);
        r.handle("MetaLeft", true, false, || {
            calls += 1;
            true
        });
        assert_eq!(calls, 1);
    }

    #[test]
    fn drain_returns_keys_still_down() {
        let mut r = Router::new();
        r.handle("MetaLeft", true, false, || true);
        r.handle("KeyD", true, false, || true);
        r.handle("ControlLeft", true, false, || true);
        assert_eq!(r.drain_taken(), vec!["ControlLeft", "KeyD", "MetaLeft"]);
        assert!(r.drain_taken().is_empty());
    }

    #[test]
    fn seeded_modifiers_count() {
        let mut r = Router::new();
        r.seed_modifier("ControlRight");
        r.seed_modifier("KeyA");
        assert_eq!(r.modifiers(), CTRL);
        assert!(r.handle("Escape", true, false, || true));
    }
}
