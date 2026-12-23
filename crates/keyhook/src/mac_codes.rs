//! macOS key identity (virtual key code, `kVK_*` from Carbon's `Events.h`) → W3C
//! `KeyboardEvent.code`, and the modifier state of `flagsChanged` events.
//!
//! Pure tables, compiled on every platform so they are tested everywhere. Every code produced
//! is one `opendesk_input::keymap` accepts, so a Windows host can inject what a Mac sends; a
//! test checks that. Codes are physical: Command is `MetaLeft`/`MetaRight` and Option is
//! `AltLeft`/`AltRight`, the same as a browser on a Mac reports them.

/// The W3C code for a macOS virtual key code, or `None` for keys with no code here (Fn,
/// keypad `=` and `,`, and anything unknown).
pub fn code_for_mac(keycode: u16) -> Option<&'static str> {
    MAC_TABLE
        .iter()
        .find(|&&(k, _)| k == keycode)
        .map(|&(_, code)| code)
}

/// (`kVK_*` value, W3C code).
pub(crate) const MAC_TABLE: &[(u16, &str)] = &[
    (0x00, "KeyA"),
    (0x01, "KeyS"),
    (0x02, "KeyD"),
    (0x03, "KeyF"),
    (0x04, "KeyH"),
    (0x05, "KeyG"),
    (0x06, "KeyZ"),
    (0x07, "KeyX"),
    (0x08, "KeyC"),
    (0x09, "KeyV"),
    (0x0A, "IntlBackslash"), // kVK_ISO_Section
    (0x0B, "KeyB"),
    (0x0C, "KeyQ"),
    (0x0D, "KeyW"),
    (0x0E, "KeyE"),
    (0x0F, "KeyR"),
    (0x10, "KeyY"),
    (0x11, "KeyT"),
    (0x12, "Digit1"),
    (0x13, "Digit2"),
    (0x14, "Digit3"),
    (0x15, "Digit4"),
    (0x16, "Digit6"),
    (0x17, "Digit5"),
    (0x18, "Equal"),
    (0x19, "Digit9"),
    (0x1A, "Digit7"),
    (0x1B, "Minus"),
    (0x1C, "Digit8"),
    (0x1D, "Digit0"),
    (0x1E, "BracketRight"),
    (0x1F, "KeyO"),
    (0x20, "KeyU"),
    (0x21, "BracketLeft"),
    (0x22, "KeyI"),
    (0x23, "KeyP"),
    (0x24, "Enter"), // kVK_Return
    (0x25, "KeyL"),
    (0x26, "KeyJ"),
    (0x27, "Quote"),
    (0x28, "KeyK"),
    (0x29, "Semicolon"),
    (0x2A, "Backslash"),
    (0x2B, "Comma"),
    (0x2C, "Slash"),
    (0x2D, "KeyN"),
    (0x2E, "KeyM"),
    (0x2F, "Period"),
    (0x30, "Tab"),
    (0x31, "Space"),
    (0x32, "Backquote"),
    (0x33, "Backspace"), // kVK_Delete
    (0x35, "Escape"),
    (0x36, "MetaRight"), // kVK_RightCommand
    (0x37, "MetaLeft"),  // kVK_Command
    (0x38, "ShiftLeft"),
    (0x39, "CapsLock"),
    (0x3A, "AltLeft"), // kVK_Option
    (0x3B, "ControlLeft"),
    (0x3C, "ShiftRight"),
    (0x3D, "AltRight"),
    (0x3E, "ControlRight"),
    (0x40, "F17"),
    (0x41, "NumpadDecimal"),
    (0x43, "NumpadMultiply"),
    (0x45, "NumpadAdd"),
    (0x47, "NumLock"), // kVK_ANSI_KeypadClear: the key in NumLock's place
    (0x48, "AudioVolumeUp"),
    (0x49, "AudioVolumeDown"),
    (0x4A, "AudioVolumeMute"),
    (0x4B, "NumpadDivide"),
    (0x4C, "NumpadEnter"),
    (0x4E, "NumpadSubtract"),
    (0x4F, "F18"),
    (0x50, "F19"),
    (0x52, "Numpad0"),
    (0x53, "Numpad1"),
    (0x54, "Numpad2"),
    (0x55, "Numpad3"),
    (0x56, "Numpad4"),
    (0x57, "Numpad5"),
    (0x58, "Numpad6"),
    (0x59, "Numpad7"),
    (0x5A, "F20"),
    (0x5B, "Numpad8"),
    (0x5C, "Numpad9"),
    (0x5D, "IntlYen"),
    (0x5E, "IntlRo"), // kVK_JIS_Underscore
    (0x60, "F5"),
    (0x61, "F6"),
    (0x62, "F7"),
    (0x63, "F3"),
    (0x64, "F8"),
    (0x65, "F9"),
    (0x66, "Lang2"), // kVK_JIS_Eisu
    (0x67, "F11"),
    (0x68, "Lang1"), // kVK_JIS_Kana
    (0x69, "F13"),
    (0x6A, "F16"),
    (0x6B, "F14"),
    (0x6D, "F10"),
    (0x6E, "ContextMenu"), // kVK_ContextualMenu
    (0x6F, "F12"),
    (0x71, "F15"),
    (0x72, "Insert"), // kVK_Help: the key in Insert's place on PC-style keyboards
    (0x73, "Home"),
    (0x74, "PageUp"),
    (0x75, "Delete"), // kVK_ForwardDelete
    (0x76, "F4"),
    (0x77, "End"),
    (0x78, "F2"),
    (0x79, "PageDown"),
    (0x7A, "F1"),
    (0x7B, "ArrowLeft"),
    (0x7C, "ArrowRight"),
    (0x7D, "ArrowDown"),
    (0x7E, "ArrowUp"),
];

/// Device-dependent modifier bits in `CGEventFlags` (IOKit's `NX_DEVICE*KEYMASK`). The
/// device-independent bits (`MaskCommand`...) can't tell left from right, so they would miss
/// the release of one Command while the other is still held.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const DEVICE_MODIFIER_BITS: &[(u16, u64)] = &[
    (0x3B, 0x0000_0001), // left Control
    (0x38, 0x0000_0002), // left Shift
    (0x3C, 0x0000_0004), // right Shift
    (0x37, 0x0000_0008), // left Command
    (0x36, 0x0000_0010), // right Command
    (0x3A, 0x0000_0020), // left Option
    (0x3D, 0x0000_0040), // right Option
    (0x3E, 0x0000_2000), // right Control
];

/// For a `flagsChanged` event: whether the modifier `keycode` is now down, from the event's
/// flags. `None` for keys that are not tracked modifiers: Caps Lock (a toggle; it is never a
/// system shortcut on its own) and Fn.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn modifier_down(keycode: u16, flags: u64) -> Option<bool> {
    DEVICE_MODIFIER_BITS
        .iter()
        .find(|&&(k, _)| k == keycode)
        .map(|&(_, bit)| flags & bit != 0)
}

/// The modifiers held according to `flags`, as W3C codes, for seeding the router when the
/// tap starts. Command is left out, as Windows leaves out the Windows keys: its press went
/// to the local system, so treating it as held would send half a combination.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn held_modifiers(flags: u64) -> Vec<&'static str> {
    DEVICE_MODIFIER_BITS
        .iter()
        .filter(|&&(k, bit)| flags & bit != 0 && k != 0x37 && k != 0x36)
        .filter_map(|&(k, _)| code_for_mac(k))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use opendesk_input::keymap::lookup;

    #[test]
    fn every_code_is_injectable_and_unique() {
        for &(k, code) in MAC_TABLE {
            assert!(lookup(code).is_some(), "{code} from kVK {k:#x}");
        }
        let mut keys: Vec<_> = MAC_TABLE.iter().map(|e| e.0).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), MAC_TABLE.len(), "no key code listed twice");
        let mut codes: Vec<_> = MAC_TABLE.iter().map(|e| e.1).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), MAC_TABLE.len(), "no W3C code listed twice");
    }

    #[test]
    fn system_shortcut_keys() {
        assert_eq!(code_for_mac(0x37), Some("MetaLeft"));
        assert_eq!(code_for_mac(0x36), Some("MetaRight"));
        assert_eq!(code_for_mac(0x30), Some("Tab"));
        assert_eq!(code_for_mac(0x31), Some("Space"));
        assert_eq!(code_for_mac(0x0C), Some("KeyQ"));
        assert_eq!(code_for_mac(0x35), Some("Escape"));
        assert_eq!(code_for_mac(0x3A), Some("AltLeft"));
        assert_eq!(code_for_mac(0x3B), Some("ControlLeft"));
        assert_eq!(code_for_mac(0x7B), Some("ArrowLeft"));
        assert_eq!(code_for_mac(0x7E), Some("ArrowUp"));
        assert_eq!(code_for_mac(0x12), Some("Digit1"));
    }

    #[test]
    fn keys_whose_mac_names_differ() {
        assert_eq!(code_for_mac(0x24), Some("Enter"), "Return");
        assert_eq!(code_for_mac(0x33), Some("Backspace"), "Delete");
        assert_eq!(code_for_mac(0x75), Some("Delete"), "Forward Delete");
        assert_eq!(code_for_mac(0x4C), Some("NumpadEnter"));
        assert_eq!(code_for_mac(0x0A), Some("IntlBackslash"), "ISO §");
    }

    #[test]
    fn unmapped_keys() {
        assert_eq!(code_for_mac(0x3F), None, "Fn");
        assert_eq!(code_for_mac(0x51), None, "keypad =");
        assert_eq!(code_for_mac(0xFFFF), None);
    }

    #[test]
    fn modifier_state_from_flags() {
        // Left Command down (device bit 0x08 plus the independent MaskCommand bit).
        let cmd = 0x0010_0000 | 0x08;
        assert_eq!(modifier_down(0x37, cmd), Some(true));
        // Right Command released while left is still held: the independent bit stays set.
        assert_eq!(modifier_down(0x36, cmd), Some(false));
        assert_eq!(modifier_down(0x3E, 0x0004_0000 | 0x2000), Some(true));
        assert_eq!(modifier_down(0x3B, 0x0004_0000 | 0x2000), Some(false));
        assert_eq!(
            modifier_down(0x39, 0x0001_0000),
            None,
            "Caps Lock is a toggle"
        );
        assert_eq!(modifier_down(0x00, cmd), None, "not a modifier");
    }

    #[test]
    fn seeding_skips_command() {
        let flags = 0x08 | 0x10 | 0x01 | 0x40;
        assert_eq!(held_modifiers(flags), vec!["ControlLeft", "AltRight"]);
        assert!(held_modifiers(0).is_empty());
    }
}
