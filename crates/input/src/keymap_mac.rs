//! W3C `KeyboardEvent.code` → macOS virtual key code (`kVK_*` from Carbon's `Events.h`), for
//! injecting on a Mac host.
//!
//! Virtual key codes are positional, like scan codes: the host's own layout decides which
//! character a key produces. The table is the inverse of `opendesk_keyhook`'s macOS table, and
//! every code in it is one [`keymap::lookup`] accepts, so the controller never sends a code
//! that only one platform understands. Compiled on every platform so it is tested everywhere.
//!
//! [`keymap::lookup`]: crate::keymap::lookup

use crate::keymap::{self, KeyCode};

/// The macOS virtual key code for a W3C code, or `None` if the Mac has no such key (Pause,
/// ScrollLock, PrintScreen, the media-track keys...). Unmapped keys are ignored by the sink.
pub fn kvk(code: &str) -> Option<u16> {
    MAC_KEYS.iter().find(|&&(c, _)| c == code).map(|&(_, k)| k)
}

/// The macOS virtual key code for a key as [`keymap::lookup`] encodes it (what
/// [`RawInput::Key`](crate::RawInput::Key) carries).
pub fn kvk_for(key: KeyCode) -> Option<u16> {
    MAC_KEYS
        .iter()
        .find(|&&(code, _)| keymap::lookup(code) == Some(key))
        .map(|&(_, k)| k)
}

/// Modifier keys: (kVK, device-dependent flag bit, device-independent flag mask). The device
/// bits (IOKit's `NX_DEVICE*KEYMASK`) tell left from right; apps read either.
pub const MODIFIERS: &[(u16, u64, u64)] = &[
    (0x3B, 0x0000_0001, 0x0004_0000), // ControlLeft
    (0x3E, 0x0000_2000, 0x0004_0000), // ControlRight
    (0x38, 0x0000_0002, 0x0002_0000), // ShiftLeft
    (0x3C, 0x0000_0004, 0x0002_0000), // ShiftRight
    (0x3A, 0x0000_0020, 0x0008_0000), // AltLeft (Option)
    (0x3D, 0x0000_0040, 0x0008_0000), // AltRight
    (0x37, 0x0000_0008, 0x0010_0000), // MetaLeft (Command)
    (0x36, 0x0000_0010, 0x0010_0000), // MetaRight
];

/// (W3C code, `kVK_*`).
pub const MAC_KEYS: &[(&str, u16)] = &[
    ("KeyA", 0x00),
    ("KeyS", 0x01),
    ("KeyD", 0x02),
    ("KeyF", 0x03),
    ("KeyH", 0x04),
    ("KeyG", 0x05),
    ("KeyZ", 0x06),
    ("KeyX", 0x07),
    ("KeyC", 0x08),
    ("KeyV", 0x09),
    ("IntlBackslash", 0x0A), // kVK_ISO_Section
    ("KeyB", 0x0B),
    ("KeyQ", 0x0C),
    ("KeyW", 0x0D),
    ("KeyE", 0x0E),
    ("KeyR", 0x0F),
    ("KeyY", 0x10),
    ("KeyT", 0x11),
    ("Digit1", 0x12),
    ("Digit2", 0x13),
    ("Digit3", 0x14),
    ("Digit4", 0x15),
    ("Digit6", 0x16),
    ("Digit5", 0x17),
    ("Equal", 0x18),
    ("Digit9", 0x19),
    ("Digit7", 0x1A),
    ("Minus", 0x1B),
    ("Digit8", 0x1C),
    ("Digit0", 0x1D),
    ("BracketRight", 0x1E),
    ("KeyO", 0x1F),
    ("KeyU", 0x20),
    ("BracketLeft", 0x21),
    ("KeyI", 0x22),
    ("KeyP", 0x23),
    ("Enter", 0x24), // kVK_Return
    ("KeyL", 0x25),
    ("KeyJ", 0x26),
    ("Quote", 0x27),
    ("KeyK", 0x28),
    ("Semicolon", 0x29),
    ("Backslash", 0x2A),
    ("Comma", 0x2B),
    ("Slash", 0x2C),
    ("KeyN", 0x2D),
    ("KeyM", 0x2E),
    ("Period", 0x2F),
    ("Tab", 0x30),
    ("Space", 0x31),
    ("Backquote", 0x32),
    ("Backspace", 0x33), // kVK_Delete
    ("Escape", 0x35),
    ("MetaRight", 0x36),
    ("MetaLeft", 0x37),
    ("ShiftLeft", 0x38),
    ("CapsLock", 0x39),
    ("AltLeft", 0x3A),
    ("ControlLeft", 0x3B),
    ("ShiftRight", 0x3C),
    ("AltRight", 0x3D),
    ("ControlRight", 0x3E),
    ("F17", 0x40),
    ("NumpadDecimal", 0x41),
    ("NumpadMultiply", 0x43),
    ("NumpadAdd", 0x45),
    ("NumLock", 0x47), // kVK_ANSI_KeypadClear
    ("AudioVolumeUp", 0x48),
    ("AudioVolumeDown", 0x49),
    ("AudioVolumeMute", 0x4A),
    ("NumpadDivide", 0x4B),
    ("NumpadEnter", 0x4C),
    ("NumpadSubtract", 0x4E),
    ("F18", 0x4F),
    ("F19", 0x50),
    ("Numpad0", 0x52),
    ("Numpad1", 0x53),
    ("Numpad2", 0x54),
    ("Numpad3", 0x55),
    ("Numpad4", 0x56),
    ("Numpad5", 0x57),
    ("Numpad6", 0x58),
    ("Numpad7", 0x59),
    ("F20", 0x5A),
    ("Numpad8", 0x5B),
    ("Numpad9", 0x5C),
    ("IntlYen", 0x5D),
    ("IntlRo", 0x5E), // kVK_JIS_Underscore
    ("F5", 0x60),
    ("F6", 0x61),
    ("F7", 0x62),
    ("F3", 0x63),
    ("F8", 0x64),
    ("F9", 0x65),
    ("Lang2", 0x66), // kVK_JIS_Eisu
    ("F11", 0x67),
    ("Lang1", 0x68), // kVK_JIS_Kana
    ("F13", 0x69),
    ("F16", 0x6A),
    ("F14", 0x6B),
    ("F10", 0x6D),
    ("ContextMenu", 0x6E), // kVK_ContextualMenu
    ("F12", 0x6F),
    ("F15", 0x71),
    ("Insert", 0x72), // kVK_Help
    ("Home", 0x73),
    ("PageUp", 0x74),
    ("Delete", 0x75), // kVK_ForwardDelete
    ("F4", 0x76),
    ("End", 0x77),
    ("F2", 0x78),
    ("PageDown", 0x79),
    ("F1", 0x7A),
    ("ArrowLeft", 0x7B),
    ("ArrowRight", 0x7C),
    ("ArrowDown", 0x7D),
    ("ArrowUp", 0x7E),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_is_known_to_keymap_and_unique() {
        for &(code, k) in MAC_KEYS {
            assert!(
                keymap::lookup(code).is_some(),
                "{code} (kVK {k:#x}) unknown to keymap"
            );
        }
        let mut codes: Vec<_> = MAC_KEYS.iter().map(|e| e.0).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), MAC_KEYS.len(), "no W3C code listed twice");
        let mut keys: Vec<_> = MAC_KEYS.iter().map(|e| e.1).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), MAC_KEYS.len(), "no kVK listed twice");
    }

    #[test]
    fn round_trips_through_keymap_encoding() {
        for &(code, k) in MAC_KEYS {
            assert_eq!(kvk_for(keymap::lookup(code).unwrap()), Some(k), "{code}");
        }
    }

    #[test]
    fn common_keys() {
        assert_eq!(kvk("KeyA"), Some(0x00));
        assert_eq!(kvk("Enter"), Some(0x24));
        assert_eq!(kvk("Backspace"), Some(0x33));
        assert_eq!(kvk("Delete"), Some(0x75));
        assert_eq!(kvk("MetaLeft"), Some(0x37));
        assert_eq!(kvk("ControlLeft"), Some(0x3B));
        assert_eq!(kvk("ArrowUp"), Some(0x7E));
        assert_eq!(kvk("F12"), Some(0x6F));
    }

    #[test]
    fn keys_a_mac_lacks_are_unmapped() {
        for code in [
            "Pause",
            "ScrollLock",
            "PrintScreen",
            "MediaTrackNext",
            "F24",
        ] {
            assert_eq!(kvk(code), None, "{code}");
            if let Some(key) = keymap::lookup(code) {
                assert_eq!(kvk_for(key), None, "{code}");
            }
        }
    }

    #[test]
    fn modifiers_are_in_the_table() {
        for &(k, device, independent) in MODIFIERS {
            assert!(MAC_KEYS.iter().any(|&(_, kk)| kk == k), "{k:#x}");
            assert_eq!(device.count_ones(), 1);
            assert_eq!(independent.count_ones(), 1);
        }
    }
}
