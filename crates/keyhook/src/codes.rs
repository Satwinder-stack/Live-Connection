//! Windows key identity (virtual key, scan code, extended flag) → W3C `KeyboardEvent.code`.
//!
//! The table mirrors `opendesk_input::keymap::lookup` (code → scan code), so every code this
//! produces is one the host can inject. A test checks the two stay in step.

const VK_PAUSE: u32 = 0x13;
const VK_SNAPSHOT: u32 = 0x2C;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_APPS: u32 = 0x5D;
const VK_NUMLOCK: u32 = 0x90;
const VK_LSHIFT: u32 = 0xA0;
const VK_RSHIFT: u32 = 0xA1;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;

/// The W3C code for a key event as a low-level keyboard hook reports it.
///
/// `scan` is `KBDLLHOOKSTRUCT::scanCode` and `extended` is its `LLKHF_EXTENDED` flag. Returns
/// `None` for keys with no W3C code here, and for the fake keys the keyboard driver
/// synthesises: the extra Shift around navigation keys when NumLock is on (E0 2A / E0 36), and
/// the left Ctrl that AltGr layouts send with Right Alt (scan code 0x21D).
pub fn code_for(vk: u32, scan: u32, extended: bool) -> Option<&'static str> {
    if scan & 0x200 != 0 {
        return None; // AltGr's fake left Ctrl.
    }
    if extended && (scan == 0x2A || scan == 0x36) {
        return None; // NumLock fake Shift.
    }
    // Keys whose scan code is ambiguous or unreliable in hooks: go by virtual key.
    let by_vk = match vk {
        VK_PAUSE => Some("Pause"),
        VK_NUMLOCK => Some("NumLock"),
        VK_SNAPSHOT => Some("PrintScreen"), // also Alt+PrintScreen, which reports scan 0x54
        VK_LWIN => Some("MetaLeft"),
        VK_RWIN => Some("MetaRight"),
        VK_APPS => Some("ContextMenu"),
        VK_LSHIFT => Some("ShiftLeft"),
        VK_RSHIFT => Some("ShiftRight"),
        VK_LCONTROL => Some("ControlLeft"),
        VK_RCONTROL => Some("ControlRight"),
        VK_LMENU => Some("AltLeft"),
        VK_RMENU => Some("AltRight"),
        _ => None,
    };
    if by_vk.is_some() {
        return by_vk;
    }
    let scan = scan as u16;
    SCAN_TABLE
        .iter()
        .find(|&&(s, e, _)| s == scan && e == extended)
        .map(|&(_, _, code)| code)
}

/// (scan code, extended, code). Same values as `opendesk_input::keymap`.
pub(crate) const SCAN_TABLE: &[(u16, bool, &str)] = &[
    (0x01, false, "Escape"),
    (0x02, false, "Digit1"),
    (0x03, false, "Digit2"),
    (0x04, false, "Digit3"),
    (0x05, false, "Digit4"),
    (0x06, false, "Digit5"),
    (0x07, false, "Digit6"),
    (0x08, false, "Digit7"),
    (0x09, false, "Digit8"),
    (0x0A, false, "Digit9"),
    (0x0B, false, "Digit0"),
    (0x0C, false, "Minus"),
    (0x0D, false, "Equal"),
    (0x0E, false, "Backspace"),
    (0x0F, false, "Tab"),
    (0x10, false, "KeyQ"),
    (0x11, false, "KeyW"),
    (0x12, false, "KeyE"),
    (0x13, false, "KeyR"),
    (0x14, false, "KeyT"),
    (0x15, false, "KeyY"),
    (0x16, false, "KeyU"),
    (0x17, false, "KeyI"),
    (0x18, false, "KeyO"),
    (0x19, false, "KeyP"),
    (0x1A, false, "BracketLeft"),
    (0x1B, false, "BracketRight"),
    (0x1C, false, "Enter"),
    (0x1D, false, "ControlLeft"),
    (0x1E, false, "KeyA"),
    (0x1F, false, "KeyS"),
    (0x20, false, "KeyD"),
    (0x21, false, "KeyF"),
    (0x22, false, "KeyG"),
    (0x23, false, "KeyH"),
    (0x24, false, "KeyJ"),
    (0x25, false, "KeyK"),
    (0x26, false, "KeyL"),
    (0x27, false, "Semicolon"),
    (0x28, false, "Quote"),
    (0x29, false, "Backquote"),
    (0x2A, false, "ShiftLeft"),
    (0x2B, false, "Backslash"),
    (0x2C, false, "KeyZ"),
    (0x2D, false, "KeyX"),
    (0x2E, false, "KeyC"),
    (0x2F, false, "KeyV"),
    (0x30, false, "KeyB"),
    (0x31, false, "KeyN"),
    (0x32, false, "KeyM"),
    (0x33, false, "Comma"),
    (0x34, false, "Period"),
    (0x35, false, "Slash"),
    (0x36, false, "ShiftRight"),
    (0x37, false, "NumpadMultiply"),
    (0x38, false, "AltLeft"),
    (0x39, false, "Space"),
    (0x3A, false, "CapsLock"),
    (0x3B, false, "F1"),
    (0x3C, false, "F2"),
    (0x3D, false, "F3"),
    (0x3E, false, "F4"),
    (0x3F, false, "F5"),
    (0x40, false, "F6"),
    (0x41, false, "F7"),
    (0x42, false, "F8"),
    (0x43, false, "F9"),
    (0x44, false, "F10"),
    (0x46, false, "ScrollLock"),
    (0x47, false, "Numpad7"),
    (0x48, false, "Numpad8"),
    (0x49, false, "Numpad9"),
    (0x4A, false, "NumpadSubtract"),
    (0x4B, false, "Numpad4"),
    (0x4C, false, "Numpad5"),
    (0x4D, false, "Numpad6"),
    (0x4E, false, "NumpadAdd"),
    (0x4F, false, "Numpad1"),
    (0x50, false, "Numpad2"),
    (0x51, false, "Numpad3"),
    (0x52, false, "Numpad0"),
    (0x53, false, "NumpadDecimal"),
    (0x56, false, "IntlBackslash"),
    (0x57, false, "F11"),
    (0x58, false, "F12"),
    (0x64, false, "F13"),
    (0x65, false, "F14"),
    (0x66, false, "F15"),
    (0x67, false, "F16"),
    (0x68, false, "F17"),
    (0x69, false, "F18"),
    (0x6A, false, "F19"),
    (0x6B, false, "F20"),
    (0x6C, false, "F21"),
    (0x6D, false, "F22"),
    (0x6E, false, "F23"),
    (0x76, false, "F24"),
    (0x70, false, "KanaMode"),
    (0x73, false, "IntlRo"),
    (0x79, false, "Convert"),
    (0x7B, false, "NonConvert"),
    (0x7D, false, "IntlYen"),
    (0xF2, false, "Lang1"),
    (0xF1, false, "Lang2"),
    (0x10, true, "MediaTrackPrevious"),
    (0x19, true, "MediaTrackNext"),
    (0x1C, true, "NumpadEnter"),
    (0x1D, true, "ControlRight"),
    (0x20, true, "AudioVolumeMute"),
    (0x22, true, "MediaPlayPause"),
    (0x24, true, "MediaStop"),
    (0x2E, true, "AudioVolumeDown"),
    (0x30, true, "AudioVolumeUp"),
    (0x35, true, "NumpadDivide"),
    (0x37, true, "PrintScreen"),
    (0x38, true, "AltRight"),
    (0x47, true, "Home"),
    (0x48, true, "ArrowUp"),
    (0x49, true, "PageUp"),
    (0x4B, true, "ArrowLeft"),
    (0x4D, true, "ArrowRight"),
    (0x4F, true, "End"),
    (0x50, true, "ArrowDown"),
    (0x51, true, "PageDown"),
    (0x52, true, "Insert"),
    (0x53, true, "Delete"),
    (0x5B, true, "MetaLeft"),
    (0x5C, true, "MetaRight"),
    (0x5D, true, "ContextMenu"),
];

#[cfg(test)]
mod tests {
    use super::*;
    use opendesk_input::keymap::{KeyCode, lookup};

    #[test]
    fn table_matches_the_input_crate() {
        for &(scan, ext, code) in SCAN_TABLE {
            assert_eq!(lookup(code), Some(KeyCode::Scan(scan, ext)), "{code}");
        }
        let mut codes: Vec<_> = SCAN_TABLE.iter().map(|e| e.2).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), SCAN_TABLE.len(), "no code listed twice");
    }

    #[test]
    fn every_produced_code_is_injectable() {
        for vk in 0..=0xFF {
            for scan in 0..=0x7F {
                for ext in [false, true] {
                    if let Some(code) = code_for(vk, scan, ext) {
                        assert!(
                            lookup(code).is_some(),
                            "{code} from vk {vk:#x} scan {scan:#x}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn system_keys() {
        assert_eq!(code_for(VK_LWIN, 0x5B, true), Some("MetaLeft"));
        assert_eq!(code_for(VK_RWIN, 0x5C, true), Some("MetaRight"));
        assert_eq!(code_for(VK_APPS, 0x5D, true), Some("ContextMenu"));
        assert_eq!(code_for(VK_SNAPSHOT, 0x37, true), Some("PrintScreen"));
        assert_eq!(
            code_for(VK_SNAPSHOT, 0x54, false),
            Some("PrintScreen"),
            "Alt+PrintScreen (SysRq)"
        );
        assert_eq!(code_for(0x09, 0x0F, false), Some("Tab"));
        assert_eq!(code_for(0x1B, 0x01, false), Some("Escape"));
        assert_eq!(code_for(0x73, 0x3E, false), Some("F4"));
        assert_eq!(code_for(0x52, 0x13, false), Some("KeyR"));
    }

    #[test]
    fn left_right_and_extended_variants() {
        assert_eq!(code_for(VK_LMENU, 0x38, false), Some("AltLeft"));
        assert_eq!(code_for(VK_RMENU, 0x38, true), Some("AltRight"));
        assert_eq!(code_for(VK_LCONTROL, 0x1D, false), Some("ControlLeft"));
        assert_eq!(code_for(VK_RCONTROL, 0x1D, true), Some("ControlRight"));
        assert_eq!(code_for(VK_RSHIFT, 0x36, false), Some("ShiftRight"));
        assert_eq!(code_for(0x0D, 0x1C, false), Some("Enter"));
        assert_eq!(code_for(0x0D, 0x1C, true), Some("NumpadEnter"));
        assert_eq!(code_for(0x25, 0x4B, true), Some("ArrowLeft"));
        assert_eq!(code_for(0x64, 0x4B, false), Some("Numpad4"));
    }

    #[test]
    fn pause_and_numlock_share_a_scan_code() {
        assert_eq!(code_for(VK_PAUSE, 0x45, false), Some("Pause"));
        assert_eq!(code_for(VK_NUMLOCK, 0x45, true), Some("NumLock"));
    }

    #[test]
    fn synthetic_keys_are_ignored() {
        assert_eq!(code_for(VK_LSHIFT, 0x2A, true), None, "NumLock fake shift");
        assert_eq!(code_for(VK_RSHIFT, 0x36, true), None, "NumLock fake shift");
        assert_eq!(code_for(VK_LCONTROL, 0x21D, false), None, "AltGr fake ctrl");
        assert_eq!(code_for(0xFF, 0x7F, false), None);
    }
}
