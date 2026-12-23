//! Turns [`InputEvent`]s from a controller into OS input on the host.
//!
//! The translation ([`Translator`]) is pure and unit-tested; only [`SendInputSink`] touches the
//! OS. The caller (the host session) is responsible for permission checks: an `Injector` is
//! only fed events the host's user has allowed, and is dropped the moment a session ends.
//! Every key and button still held is released on drop, so nothing stays "stuck".

pub mod keymap;
pub mod keymap_mac;
#[cfg(target_os = "macos")]
mod mac;
mod mac_state;

use std::collections::HashSet;

use opendesk_proto::{InputEvent, MouseButton};

use keymap::KeyCode;

/// A rectangle in physical desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Platform-neutral input action. Also the wire format to the Windows input helper (the
/// SYSTEM service that injects into administrator windows): a closed set, checked with
/// [`RawInput::is_valid`] before it is injected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "t", rename_all = "camelCase")]
pub enum RawInput {
    /// Absolute position, normalized to 0..=65535 across the whole virtual desktop.
    MouseMoveAbs { x: i32, y: i32 },
    MouseButton { button: MouseButton, down: bool },
    Wheel { horizontal: bool, delta: i32 },
    Key { key: KeyCode, down: bool },
}

/// Largest wheel step accepted from the wire (ten notches).
pub const MAX_WHEEL_DELTA: i32 = 1200;

impl RawInput {
    /// Whether this is something [`Translator`] could have produced: coordinates within the
    /// normalized desktop, a bounded wheel step, a real scan code or virtual key. The input
    /// helper drops anything else.
    pub fn is_valid(&self) -> bool {
        match *self {
            RawInput::MouseMoveAbs { x, y } => (0..=65535).contains(&x) && (0..=65535).contains(&y),
            RawInput::MouseButton { .. } => true,
            RawInput::Wheel { delta, .. } => (-MAX_WHEEL_DELTA..=MAX_WHEEL_DELTA).contains(&delta),
            RawInput::Key { key: KeyCode::Scan(scan, _), .. } => (1..=0xFF).contains(&scan),
            RawInput::Key { key: KeyCode::Vk(vk), .. } => (1..=0xFE).contains(&vk),
        }
    }
}

pub trait InputSink {
    fn send(&mut self, inputs: &[RawInput]);
}

/// Stateful translation from protocol events to raw input.
pub struct Translator {
    /// Area of the desktop the controller sees (the shared monitor).
    target: Rect,
    /// Bounding box of all monitors (what absolute coordinates are relative to).
    virtual_desktop: Rect,
    keys_down: HashSet<String>,
    buttons_down: HashSet<u8>,
}

fn button_id(b: MouseButton) -> u8 {
    match b {
        MouseButton::Left => 0,
        MouseButton::Right => 1,
        MouseButton::Middle => 2,
        MouseButton::Back => 3,
        MouseButton::Forward => 4,
    }
}

fn button_from_id(id: u8) -> MouseButton {
    match id {
        0 => MouseButton::Left,
        1 => MouseButton::Right,
        2 => MouseButton::Middle,
        3 => MouseButton::Back,
        _ => MouseButton::Forward,
    }
}

impl Translator {
    pub fn new(target: Rect, virtual_desktop: Rect) -> Self {
        Translator { target, virtual_desktop, keys_down: HashSet::new(), buttons_down: HashSet::new() }
    }

    /// Points input at another monitor (when the controller switches the shared screen).
    /// `virtual_desktop` is passed again because it changes when monitors are rearranged.
    pub fn set_target(&mut self, target: Rect, virtual_desktop: Rect) {
        self.target = target;
        self.virtual_desktop = virtual_desktop;
    }

    /// The physical screen point a normalized position lands on.
    pub fn screen_point(&self, nx: f32, ny: f32) -> (i32, i32) {
        let nx = if nx.is_finite() { nx.clamp(0.0, 1.0) } else { 0.0 };
        let ny = if ny.is_finite() { ny.clamp(0.0, 1.0) } else { 0.0 };
        let px = self.target.x as f64 + nx as f64 * (self.target.width - 1).max(0) as f64;
        let py = self.target.y as f64 + ny as f64 * (self.target.height - 1).max(0) as f64;
        (px.round() as i32, py.round() as i32)
    }

    fn absolute(&self, nx: f32, ny: f32) -> RawInput {
        let nx = if nx.is_finite() { nx.clamp(0.0, 1.0) } else { 0.0 };
        let ny = if ny.is_finite() { ny.clamp(0.0, 1.0) } else { 0.0 };
        let px = self.target.x as f64 + nx as f64 * (self.target.width - 1).max(0) as f64;
        let py = self.target.y as f64 + ny as f64 * (self.target.height - 1).max(0) as f64;
        let v = self.virtual_desktop;
        let ax = ((px - v.x as f64) * 65535.0 / (v.width - 1).max(1) as f64).round() as i32;
        let ay = ((py - v.y as f64) * 65535.0 / (v.height - 1).max(1) as f64).round() as i32;
        RawInput::MouseMoveAbs { x: ax.clamp(0, 65535), y: ay.clamp(0, 65535) }
    }

    pub fn translate(&mut self, event: &InputEvent) -> Vec<RawInput> {
        match event {
            InputEvent::MouseMove { x, y } => vec![self.absolute(*x, *y)],
            InputEvent::MouseButton { button, down, x, y } => {
                let id = button_id(*button);
                // Ignore an "up" for a button we never pressed (e.g. pressed before the session).
                if !*down && !self.buttons_down.remove(&id) {
                    return vec![];
                }
                if *down {
                    self.buttons_down.insert(id);
                }
                vec![self.absolute(*x, *y), RawInput::MouseButton { button: *button, down: *down }]
            }
            InputEvent::Wheel { dx, dy } => {
                let mut out = vec![];
                if *dy != 0 {
                    out.push(RawInput::Wheel { horizontal: false, delta: (*dy).clamp(-MAX_WHEEL_DELTA, MAX_WHEEL_DELTA) });
                }
                if *dx != 0 {
                    out.push(RawInput::Wheel { horizontal: true, delta: (*dx).clamp(-MAX_WHEEL_DELTA, MAX_WHEEL_DELTA) });
                }
                out
            }
            InputEvent::Key { code, down } => {
                let Some(key) = keymap::lookup(code) else {
                    tracing::debug!(code, "ignoring unmapped key");
                    return vec![];
                };
                if *down {
                    self.keys_down.insert(code.clone());
                } else if !self.keys_down.remove(code) {
                    return vec![];
                }
                vec![RawInput::Key { key, down: *down }]
            }
            InputEvent::ReleaseAll => self.release_all(),
        }
    }

    /// Key-ups and button-ups for everything currently held.
    pub fn release_all(&mut self) -> Vec<RawInput> {
        let mut out: Vec<RawInput> = self
            .keys_down
            .drain()
            .filter_map(|c| keymap::lookup(&c))
            .map(|key| RawInput::Key { key, down: false })
            .collect();
        out.extend(self.buttons_down.drain().map(|b| RawInput::MouseButton { button: button_from_id(b), down: false }));
        out
    }
}

/// Translator + sink. Releases held input when dropped.
pub struct Injector<S: InputSink> {
    translator: Translator,
    sink: S,
}

impl<S: InputSink> Injector<S> {
    pub fn new(translator: Translator, sink: S) -> Self {
        Injector { translator, sink }
    }

    /// The sink, e.g. to tell it about a display change.
    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    /// Whether `event` must be dropped because it would act on one of this app's own windows
    /// (see [`aimed_at_own_window`]).
    pub fn aimed_at_own_window(&self, event: &InputEvent, probe: &impl OwnWindowProbe) -> bool {
        aimed_at_own_window(&self.translator, event, probe)
    }

    /// See [`Translator::set_target`].
    pub fn set_target(&mut self, target: Rect, virtual_desktop: Rect) {
        self.translator.set_target(target, virtual_desktop);
    }

    pub fn inject(&mut self, event: &InputEvent) {
        let raw = self.translator.translate(event);
        if !raw.is_empty() {
            self.sink.send(&raw);
        }
    }

    pub fn release_all(&mut self) {
        let raw = self.translator.release_all();
        if !raw.is_empty() {
            self.sink.send(&raw);
        }
    }
}

impl<S: InputSink> Drop for Injector<S> {
    fn drop(&mut self) {
        self.release_all();
    }
}

/// Answers "is this OpenDesk's own window?" for [`aimed_at_own_window`].
pub trait OwnWindowProbe {
    /// The top-level window at this physical screen point belongs to this process.
    fn owns_point(&self, x: i32, y: i32) -> bool;
    /// The foreground window (which receives keystrokes) belongs to this process.
    fn owns_foreground(&self) -> bool;
    /// Current cursor position (where wheel input goes).
    fn cursor(&self) -> (i32, i32);
}

/// Self-protection: remote input must never operate OpenDesk on the host. The indicator bar
/// and the main window are on screen and visible to the controller, and clicking them could
/// grant the controller permissions the host's user never gave (e.g. turn the keyboard on
/// with only mouse access), accept other requests or change settings.
///
/// Dropped: button presses and wheel turns that land on one of our windows, and key presses
/// while one of our windows has keyboard focus. Moves and releases always pass, so nothing
/// can get stuck; a release for a press that was dropped is ignored by the translator.
pub fn aimed_at_own_window(t: &Translator, event: &InputEvent, probe: &impl OwnWindowProbe) -> bool {
    match event {
        InputEvent::MouseButton { down: true, x, y, .. } => {
            let (px, py) = t.screen_point(*x, *y);
            probe.owns_point(px, py)
        }
        InputEvent::Wheel { .. } => {
            let (cx, cy) = probe.cursor();
            probe.owns_point(cx, cy)
        }
        InputEvent::Key { down: true, .. } => probe.owns_foreground(),
        _ => false,
    }
}

/// Whether this process may inject input (macOS: Accessibility granted). Never prompts.
/// Always true on Windows.
pub fn has_input_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::has_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

/// macOS: shows the Accessibility prompt. Only from an explicit user action. Elsewhere true.
pub fn request_input_permission() -> bool {
    #[cfg(target_os = "macos")]
    {
        mac::request_permission()
    }
    #[cfg(not(target_os = "macos"))]
    {
        true
    }
}

#[cfg(windows)]
pub use win::{SendInputSink, WindowsProbe, foreground_is_elevated, this_process_elevated, foreground_window, primary_monitor_rect, virtual_desktop_rect};

#[cfg(target_os = "macos")]
pub use mac::{
    MacEventSink, MacProbe, OPENDESK_EVENT_TAG, has_permission, primary_monitor_rect, request_permission,
    virtual_desktop_rect,
};

#[cfg(windows)]
mod win {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_EXTENDEDKEY,
        KEYEVENTF_KEYUP, KEYEVENTF_SCANCODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
        MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEEVENTF_XDOWN,
        MOUSEEVENTF_XUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
    };
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GetAncestor, GetCursorPos, GetForegroundWindow, GetSystemMetrics, GetWindowThreadProcessId,
        SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WindowFromPoint,
    };

    use super::{InputSink, KeyCode, MouseButton, OwnWindowProbe, RawInput, Rect};

    /// [`OwnWindowProbe`] for the real desktop.
    pub struct WindowsProbe;

    fn owned_by_us(hwnd: HWND) -> bool {
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        // SAFETY: plain Win32 queries on a window handle (a stale handle just fails).
        unsafe {
            let root = GetAncestor(hwnd, GA_ROOT);
            let w = if root.0.is_null() { hwnd } else { root };
            GetWindowThreadProcessId(w, Some(&mut pid));
        }
        pid != 0 && pid == std::process::id()
    }

    impl OwnWindowProbe for WindowsProbe {
        fn owns_point(&self, x: i32, y: i32) -> bool {
            // SAFETY: WindowFromPoint has no preconditions.
            owned_by_us(unsafe { WindowFromPoint(POINT { x, y }) })
        }

        fn owns_foreground(&self) -> bool {
            // SAFETY: GetForegroundWindow has no preconditions.
            owned_by_us(unsafe { GetForegroundWindow() })
        }

        fn cursor(&self) -> (i32, i32) {
            let mut p = POINT::default();
            // SAFETY: valid out-parameter.
            let _ = unsafe { GetCursorPos(&mut p) };
            (p.x, p.y)
        }
    }

    /// Mandatory integrity level (the token's integrity SID RID) of a process token, or of our
    /// own when `process` is `None`.
    fn integrity_of(process: Option<u32>) -> Option<u32> {
        use windows::Win32::Foundation::{CloseHandle, HANDLE};
        use windows::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TokenIntegrityLevel};
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
        // SAFETY: handles are checked and closed; the buffer is sized by the first call and
        // outlives every pointer read from it.
        unsafe {
            let (proc_handle, owned) = match process {
                Some(pid) => (OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?, true),
                None => (GetCurrentProcess(), false),
            };
            let mut token = HANDLE::default();
            let opened = OpenProcessToken(proc_handle, TOKEN_QUERY, &mut token);
            if owned {
                let _ = CloseHandle(proc_handle);
            }
            opened.ok()?;
            let mut len = 0u32;
            let _ = GetTokenInformation(token, TokenIntegrityLevel, None, 0, &mut len);
            let mut buf = vec![0u8; len as usize];
            let got = GetTokenInformation(token, TokenIntegrityLevel, Some(buf.as_mut_ptr().cast()), len, &mut len);
            let _ = CloseHandle(token);
            got.ok()?;
            let label = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let sid = label.Label.Sid;
            let count = *GetSidSubAuthorityCount(sid);
            if count == 0 {
                return None;
            }
            Some(*GetSidSubAuthority(sid, u32::from(count) - 1))
        }
    }

    #[cfg(test)]
    #[test]
    fn integrity_of_this_process_is_readable_both_ways() {
        let own = integrity_of(None).expect("own token");
        // Medium (0x2000) or above for a normal test run; both ways agree.
        assert!(own >= 0x2000, "{own:#x}");
        assert_eq!(integrity_of(Some(std::process::id())), Some(own));
        // A process that doesn't exist can't be queried.
        assert_eq!(integrity_of(Some(0xFFFF_FFF0)), None);
    }

    /// Whether this process runs as administrator (high integrity or above).
    pub fn this_process_elevated() -> bool {
        integrity_of(None).is_some_and(|i| i >= 0x3000)
    }

    /// Whether the foreground window belongs to a process running at a higher integrity level
    /// than this one (an app run as administrator), so `SendInput` can't reach it (UIPI).
    /// A process we may not even query is treated as higher. `None` if there's no foreground
    /// window or it is ours.
    pub fn foreground_is_elevated() -> Option<bool> {
        // SAFETY: plain Win32 queries on the foreground window.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.0.is_null() || owned_by_us(hwnd) {
            return None;
        }
        let mut pid = 0u32;
        // SAFETY: valid out-parameter; a stale handle yields pid 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == 0 {
            return None;
        }
        let ours = integrity_of(None)?;
        Some(integrity_of(Some(pid)).is_none_or(|theirs| theirs > ours))
    }

    /// The foreground window's handle as an integer (0 if none), for cheap comparisons.
    pub fn foreground_window() -> isize {
        // SAFETY: GetForegroundWindow has no preconditions.
        unsafe { GetForegroundWindow() }.0 as isize
    }

    /// Primary monitor bounds in physical pixels (the process must be per-monitor DPI aware,
    /// which Tauri apps are).
    pub fn primary_monitor_rect() -> Rect {
        // SAFETY: plain Win32 queries with valid out-parameters.
        unsafe {
            let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
            let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
            if GetMonitorInfoW(hmon, &mut info).as_bool() {
                let r = info.rcMonitor;
                return Rect { x: r.left, y: r.top, width: r.right - r.left, height: r.bottom - r.top };
            }
        }
        virtual_desktop_rect()
    }

    pub fn virtual_desktop_rect() -> Rect {
        // SAFETY: GetSystemMetrics has no preconditions.
        unsafe {
            Rect {
                x: GetSystemMetrics(SM_XVIRTUALSCREEN),
                y: GetSystemMetrics(SM_YVIRTUALSCREEN),
                width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
                height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
            }
        }
    }

    fn mouse(dx: i32, dy: i32, data: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT { dx, dy, mouseData: data as u32, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        }
    }

    fn keyboard(vk: u16, scan: u16, flags: KEYBD_EVENT_FLAGS) -> INPUT {
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT { wVk: VIRTUAL_KEY(vk), wScan: scan, dwFlags: flags, time: 0, dwExtraInfo: 0 },
            },
        }
    }

    fn to_win(raw: &RawInput) -> INPUT {
        match *raw {
            RawInput::MouseMoveAbs { x, y } => {
                mouse(x, y, 0, MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK)
            }
            RawInput::MouseButton { button, down } => {
                let (flags, data) = match (button, down) {
                    (MouseButton::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
                    (MouseButton::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
                    (MouseButton::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
                    (MouseButton::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
                    (MouseButton::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
                    (MouseButton::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
                    (MouseButton::Back, true) => (MOUSEEVENTF_XDOWN, 1),
                    (MouseButton::Back, false) => (MOUSEEVENTF_XUP, 1),
                    (MouseButton::Forward, true) => (MOUSEEVENTF_XDOWN, 2),
                    (MouseButton::Forward, false) => (MOUSEEVENTF_XUP, 2),
                };
                mouse(0, 0, data, flags)
            }
            RawInput::Wheel { horizontal, delta } => {
                mouse(0, 0, delta, if horizontal { MOUSEEVENTF_HWHEEL } else { MOUSEEVENTF_WHEEL })
            }
            RawInput::Key { key, down } => {
                let up = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
                match key {
                    KeyCode::Scan(scan, extended) => {
                        let ext = if extended { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) };
                        keyboard(0, scan, KEYEVENTF_SCANCODE | ext | up)
                    }
                    KeyCode::Vk(vk) => keyboard(vk, 0, up),
                }
            }
        }
    }

    /// Injects input with `SendInput`. Note: Windows blocks injection into windows of
    /// processes running at a higher integrity level (e.g. elevated apps, UAC prompts).
    pub struct SendInputSink;

    impl InputSink for SendInputSink {
        fn send(&mut self, inputs: &[RawInput]) {
            let win: Vec<INPUT> = inputs.iter().map(to_win).collect();
            // SAFETY: `win` is a valid slice of initialised INPUT structures.
            let sent = unsafe { SendInput(&win, std::mem::size_of::<INPUT>() as i32) };
            if sent as usize != win.len() {
                tracing::debug!(sent, wanted = win.len(), "SendInput was partially blocked (UIPI / secure desktop)");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder(Vec<RawInput>);
    impl InputSink for &mut Recorder {
        fn send(&mut self, inputs: &[RawInput]) {
            self.0.extend_from_slice(inputs);
        }
    }

    /// Primary 1920×1080 at the origin with a second 1920×1080 monitor on the left.
    fn translator() -> Translator {
        Translator::new(
            Rect { x: 0, y: 0, width: 1920, height: 1080 },
            Rect { x: -1920, y: 0, width: 3840, height: 1080 },
        )
    }

    #[test]
    fn coordinates_map_into_target_monitor() {
        let t = translator();
        // Top-left of the primary is the middle of the virtual desktop.
        assert_eq!(t.absolute(0.0, 0.0), RawInput::MouseMoveAbs { x: 32776, y: 0 });
        assert_eq!(t.absolute(1.0, 1.0), RawInput::MouseMoveAbs { x: 65535, y: 65535 });
        // Out-of-range and NaN are clamped, never wrap.
        assert_eq!(t.absolute(5.0, -3.0), t.absolute(1.0, 0.0));
        assert_eq!(t.absolute(f32::NAN, f32::INFINITY), t.absolute(0.0, 0.0));
    }

    #[test]
    fn switching_target_monitor_remaps_coordinates() {
        let mut t = translator();
        // Now share the left monitor: its top-left is the virtual desktop's top-left.
        t.set_target(Rect { x: -1920, y: 0, width: 1920, height: 1080 }, Rect { x: -1920, y: 0, width: 3840, height: 1080 });
        assert_eq!(t.absolute(0.0, 0.0), RawInput::MouseMoveAbs { x: 0, y: 0 });
        // The bottom-right of the left monitor is just left of the middle.
        let RawInput::MouseMoveAbs { x, y } = t.absolute(1.0, 1.0) else { unreachable!() };
        assert!((32700..32768).contains(&x), "x = {x}");
        assert_eq!(y, 65535);
    }

    /// Pretends OpenDesk owns the top 50 rows of the primary monitor and/or the focus.
    struct FakeProbe {
        focus: bool,
        cursor: (i32, i32),
    }
    impl OwnWindowProbe for FakeProbe {
        fn owns_point(&self, _x: i32, y: i32) -> bool {
            (0..50).contains(&y)
        }
        fn owns_foreground(&self) -> bool {
            self.focus
        }
        fn cursor(&self) -> (i32, i32) {
            self.cursor
        }
    }

    #[test]
    fn input_aimed_at_our_own_windows_is_dropped() {
        let t = translator();
        let probe = FakeProbe { focus: false, cursor: (500, 500) };
        let click = |y: f32, down| InputEvent::MouseButton { button: MouseButton::Left, down, x: 0.5, y };
        // A press on our window (top rows) is dropped; elsewhere it passes.
        assert!(aimed_at_own_window(&t, &click(0.0, true), &probe));
        assert!(!aimed_at_own_window(&t, &click(0.5, true), &probe));
        // Releases and moves always pass (nothing can stay held).
        assert!(!aimed_at_own_window(&t, &click(0.0, false), &probe));
        assert!(!aimed_at_own_window(&t, &InputEvent::MouseMove { x: 0.5, y: 0.0 }, &probe));
        // Wheel goes where the cursor is.
        assert!(!aimed_at_own_window(&t, &InputEvent::Wheel { dx: 0, dy: 120 }, &probe));
        let over_us = FakeProbe { focus: false, cursor: (500, 10) };
        assert!(aimed_at_own_window(&t, &InputEvent::Wheel { dx: 0, dy: 120 }, &over_us));
        // Key presses are dropped while we have focus; releases pass.
        let key = |down| InputEvent::Key { code: "KeyK".into(), down };
        assert!(!aimed_at_own_window(&t, &key(true), &probe));
        let focused = FakeProbe { focus: true, cursor: (500, 500) };
        assert!(aimed_at_own_window(&t, &key(true), &focused));
        assert!(!aimed_at_own_window(&t, &key(false), &focused));
    }

    #[test]
    fn unmatched_releases_are_ignored_and_presses_tracked() {
        let mut t = translator();
        assert!(t.translate(&InputEvent::Key { code: "KeyA".into(), down: false }).is_empty());
        assert_eq!(t.translate(&InputEvent::Key { code: "KeyA".into(), down: true }).len(), 1);
        assert!(t.translate(&InputEvent::Key { code: "Bogus".into(), down: true }).is_empty());
        let up = InputEvent::MouseButton { button: MouseButton::Left, down: false, x: 0.5, y: 0.5 };
        assert!(t.translate(&up).is_empty());
    }

    #[test]
    fn release_all_and_drop_release_held_input() {
        let mut rec = Recorder::default();
        {
            let mut inj = Injector::new(translator(), &mut rec);
            inj.inject(&InputEvent::Key { code: "ControlLeft".into(), down: true });
            inj.inject(&InputEvent::Key { code: "AltLeft".into(), down: true });
            inj.inject(&InputEvent::MouseButton { button: MouseButton::Right, down: true, x: 0.1, y: 0.1 });
        } // dropped: session ended
        let releases: Vec<_> = rec.0[4..].to_vec();
        assert_eq!(releases.len(), 3);
        assert!(releases.contains(&RawInput::Key { key: KeyCode::Scan(0x1D, false), down: false }));
        assert!(releases.contains(&RawInput::Key { key: KeyCode::Scan(0x38, false), down: false }));
        assert!(releases.contains(&RawInput::MouseButton { button: MouseButton::Right, down: false }));
    }

    #[test]
    fn wheel_is_clamped() {
        let mut t = translator();
        assert_eq!(
            t.translate(&InputEvent::Wheel { dx: 0, dy: 1_000_000 }),
            vec![RawInput::Wheel { horizontal: false, delta: MAX_WHEEL_DELTA }]
        );
        assert!(t.translate(&InputEvent::Wheel { dx: 0, dy: 0 }).is_empty());
    }

    #[test]
    fn helper_wire_format_round_trips_and_validates() {
        let mut t = translator();
        let mut all = Vec::new();
        for ev in [
            InputEvent::MouseMove { x: 0.5, y: 2.0 },
            InputEvent::MouseButton { button: MouseButton::Back, down: true, x: 0.1, y: 0.1 },
            InputEvent::Wheel { dx: -9_999_999, dy: 9_999_999 },
            InputEvent::Key { code: "KeyA".into(), down: true },
            InputEvent::Key { code: "Pause".into(), down: true },
            InputEvent::Key { code: "ArrowLeft".into(), down: true },
        ] {
            all.extend(t.translate(&ev));
        }
        all.extend(t.release_all());
        assert!(!all.is_empty());
        for raw in &all {
            assert!(raw.is_valid(), "{raw:?}");
            let json = serde_json::to_string(raw).unwrap();
            assert_eq!(&serde_json::from_str::<RawInput>(&json).unwrap(), raw);
        }
        for bad in [
            RawInput::MouseMoveAbs { x: 70_000, y: 0 },
            RawInput::MouseMoveAbs { x: 0, y: -1 },
            RawInput::Wheel { horizontal: false, delta: MAX_WHEEL_DELTA + 1 },
            RawInput::Key { key: KeyCode::Scan(0, false), down: true },
            RawInput::Key { key: KeyCode::Vk(0x1FF), down: true },
        ] {
            assert!(!bad.is_valid(), "{bad:?}");
        }
        assert!(serde_json::from_str::<RawInput>(r#"{"t":"launchProcess"}"#).is_err());
    }
}
