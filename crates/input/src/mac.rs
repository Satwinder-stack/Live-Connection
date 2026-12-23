//! macOS input injection with `CGEvent`s posted at the HID level. All macOS `unsafe` in the
//! crate is here; the decisions (click counts, wheel steps, modifier flags, coordinates) are
//! in `mac_state` and tested on every platform.
//!
//! # Coordinates
//!
//! On macOS the [`Translator`](crate::Translator)'s rectangles are in global display
//! **points** (Core Graphics' space, origin at the main display's top-left), the convention
//! of `opendesk_capture::MonitorInfo` there: the target is `(x, y, width / scale,
//! height / scale)` of the shared monitor, and the virtual desktop is
//! [`virtual_desktop_rect`]. The sink must be given the same virtual desktop
//! ([`MacEventSink::set_desktop`]) to turn `MouseMoveAbs` back into points.
//!
//! # Permission
//!
//! Posting events needs Accessibility (System Settings → Privacy & Security → Accessibility).
//! Without it macOS silently drops them. [`has_permission`] checks, and [`request_permission`]
//! prompts, but only when called: nothing here asks by itself.

use std::time::Instant;

use objc2_core_foundation::{CFArray, CFDictionary, CFNumber, CFRetained, CGPoint, CGRect};
use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGError, CGEvent, CGEventField, CGEventFlags,
    CGEventSource, CGEventSourceStateID, CGEventTapLocation, CGEventType, CGGetActiveDisplayList,
    CGMainDisplayID, CGMouseButton, CGRectMakeWithDictionaryRepresentation,
    CGRequestPostEventAccess, CGScrollEventUnit, CGWindowListCopyWindowInfo, CGWindowListOption,
    kCGNullWindowID, kCGWindowAlpha, kCGWindowBounds, kCGWindowLayer, kCGWindowOwnerPID,
};
use opendesk_proto::MouseButton;

use crate::keymap_mac::kvk_for;
use crate::mac_state::{
    ClickCounter, ModifierFlags, WheelAccumulator, WindowInfo, abs_to_point, own_app_frontmost,
    own_window_at,
};
use crate::{InputSink, OwnWindowProbe, RawInput, Rect};
use objc2_app_kit::NSWorkspace;

/// Written into every injected event's `kCGEventSourceUserData`, so our own tools can tell
/// injected input apart ("OD").
pub const OPENDESK_EVENT_TAG: i64 = 0x4F44;

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> u8;
}

/// Whether this process may post input events (Accessibility granted). Never prompts.
pub fn has_permission() -> bool {
    // SAFETY: no arguments, no preconditions.
    unsafe { AXIsProcessTrusted() != 0 }
}

/// Shows the system's Accessibility prompt if the user hasn't decided yet, and returns whether
/// access is granted now. Call it only from an explicit user action. If the user already
/// refused, macOS shows nothing, and they must change it in System Settings.
pub fn request_permission() -> bool {
    CGRequestPostEventAccess()
}

fn cg_rect(r: CGRect) -> Rect {
    Rect {
        x: r.origin.x.round() as i32,
        y: r.origin.y.round() as i32,
        width: r.size.width.round() as i32,
        height: r.size.height.round() as i32,
    }
}

/// The main display's bounds, in points.
pub fn primary_monitor_rect() -> Rect {
    cg_rect(CGDisplayBounds(CGMainDisplayID()))
}

/// The bounding box of all active displays, in points (what `MouseMoveAbs` is relative to).
pub fn virtual_desktop_rect() -> Rect {
    let mut ids = [0 as CGDirectDisplayID; 32];
    let mut count = 0u32;
    // SAFETY: `ids` holds 32 entries, as declared; `count` is a live local.
    let err = unsafe { CGGetActiveDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) };
    if err != CGError::Success || count == 0 {
        return primary_monitor_rect();
    }
    let rects: Vec<Rect> = ids[..count as usize]
        .iter()
        .map(|&id| cg_rect(CGDisplayBounds(id)))
        .collect();
    let left = rects.iter().map(|r| r.x).min().unwrap_or(0);
    let top = rects.iter().map(|r| r.y).min().unwrap_or(0);
    let right = rects.iter().map(|r| r.x + r.width).max().unwrap_or(0);
    let bottom = rects.iter().map(|r| r.y + r.height).max().unwrap_or(0);
    Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    }
}

/// Bit for `button` in the held-buttons mask, and its Core Graphics number.
fn button_info(button: MouseButton) -> (u8, u32) {
    match button {
        MouseButton::Left => (0, 0),
        MouseButton::Right => (1, 1),
        MouseButton::Middle => (2, 2),
        MouseButton::Back => (3, 3),
        MouseButton::Forward => (4, 4),
    }
}

/// Injects input as `CGEvent`s posted to `kCGHIDEventTap`, so it behaves like the user's own
/// mouse and keyboard (it moves the real cursor and goes to the focused app).
///
/// Events are created from a `CombinedSessionState` source. They carry
/// [`OPENDESK_EVENT_TAG`], and are not marked as coming from the HID system, so OpenDesk's own
/// keyboard hook ignores them.
pub struct MacEventSink {
    source: Option<CFRetained<CGEventSource>>,
    desktop: Rect,
    position: (f64, f64),
    /// Bit per button (see `button_info`) currently held down.
    held: u8,
    clicks: ClickCounter,
    wheel: WheelAccumulator,
    modifiers: ModifierFlags,
}

// SAFETY: CGEventSource is a Core Foundation object that may be used from any thread; the sink
// is only ever used by one thread at a time (`&mut self`).
unsafe impl Send for MacEventSink {}

impl MacEventSink {
    /// A sink for a desktop whose bounding box, in points, is `desktop` (normally
    /// [`virtual_desktop_rect`], the same rectangle the `Translator` was given).
    pub fn new(desktop: Rect) -> Self {
        MacEventSink {
            source: CGEventSource::new(CGEventSourceStateID::CombinedSessionState),
            desktop,
            position: (f64::from(desktop.x), f64::from(desktop.y)),
            held: 0,
            clicks: ClickCounter::default(),
            wheel: WheelAccumulator::default(),
            modifiers: ModifierFlags::default(),
        }
    }

    /// Call when displays are added, removed or rearranged, with the rectangle also given to
    /// [`Translator::set_target`](crate::Translator::set_target).
    pub fn set_desktop(&mut self, desktop: Rect) {
        self.desktop = desktop;
    }

    fn post(&self, event: Option<CFRetained<CGEvent>>) {
        let Some(event) = event else {
            tracing::debug!("could not create an input event");
            return;
        };
        CGEvent::set_flags(Some(&event), CGEventFlags(self.modifiers.bits()));
        CGEvent::set_integer_value_field(
            Some(&event),
            CGEventField::EventSourceUserData,
            OPENDESK_EVENT_TAG,
        );
        CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&event));
    }

    fn point(&self) -> CGPoint {
        CGPoint {
            x: self.position.0,
            y: self.position.1,
        }
    }

    fn mouse_move(&mut self, ax: i32, ay: i32) {
        self.position = abs_to_point(ax, ay, self.desktop);
        // While a button is held the move must be a drag, or apps see no drag at all.
        let (kind, button) = if self.held & 1 != 0 {
            (CGEventType::LeftMouseDragged, CGMouseButton::Left)
        } else if self.held & 2 != 0 {
            (CGEventType::RightMouseDragged, CGMouseButton::Right)
        } else if self.held != 0 {
            let n = self.held.trailing_zeros();
            (CGEventType::OtherMouseDragged, CGMouseButton(n))
        } else {
            (CGEventType::MouseMoved, CGMouseButton::Left)
        };
        self.post(CGEvent::new_mouse_event(
            self.source.as_deref(),
            kind,
            self.point(),
            button,
        ));
    }

    fn mouse_button(&mut self, button: MouseButton, down: bool) {
        let (bit, number) = button_info(button);
        let kind = match (number, down) {
            (0, true) => CGEventType::LeftMouseDown,
            (0, false) => CGEventType::LeftMouseUp,
            (1, true) => CGEventType::RightMouseDown,
            (1, false) => CGEventType::RightMouseUp,
            (_, true) => CGEventType::OtherMouseDown,
            (_, false) => CGEventType::OtherMouseUp,
        };
        let clicks = if down {
            self.held |= 1 << bit;
            self.clicks.press(bit, self.position, Instant::now())
        } else {
            self.held &= !(1 << bit);
            self.clicks.release(bit)
        };
        let event = CGEvent::new_mouse_event(
            self.source.as_deref(),
            kind,
            self.point(),
            CGMouseButton(number),
        );
        if let Some(e) = &event {
            CGEvent::set_integer_value_field(Some(e), CGEventField::MouseEventClickState, clicks);
        }
        self.post(event);
    }

    /// `delta` is in Windows units (120 per notch; vertical positive = away from the user,
    /// horizontal positive = right). Core Graphics' wheel 1 is vertical with the same sign;
    /// wheel 2 is horizontal with positive = left.
    fn wheel(&mut self, horizontal: bool, delta: i32) {
        let px = self.wheel.pixels(usize::from(horizontal), delta);
        if px == 0 {
            return;
        }
        let (vertical, sideways) = if horizontal { (0, -px) } else { (px, 0) };
        self.post(CGEvent::new_scroll_wheel_event2(
            self.source.as_deref(),
            CGScrollEventUnit::Pixel,
            2,
            vertical,
            sideways,
            0,
        ));
    }

    fn key(&mut self, key: crate::keymap::KeyCode, down: bool) {
        let Some(kvk) = kvk_for(key) else {
            tracing::debug!(?key, "no macOS key for this code; ignored");
            return;
        };
        let is_modifier = self.modifiers.update(kvk, down);
        let event = CGEvent::new_keyboard_event(self.source.as_deref(), kvk, down);
        if is_modifier && let Some(e) = &event {
            // A modifier is a flags change, not a key press, for every app that watches it.
            CGEvent::set_type(Some(e), CGEventType::FlagsChanged);
        }
        self.post(event);
    }
}

impl InputSink for MacEventSink {
    fn send(&mut self, inputs: &[RawInput]) {
        for raw in inputs {
            match *raw {
                RawInput::MouseMoveAbs { x, y } => self.mouse_move(x, y),
                RawInput::MouseButton { button, down } => self.mouse_button(button, down),
                RawInput::Wheel { horizontal, delta } => self.wheel(horizontal, delta),
                RawInput::Key { key, down } => self.key(key, down),
            }
        }
    }
}

/// [`OwnWindowProbe`] for the real macOS desktop. Points throughout. Both checks **fail
/// closed** (see [`own_window_at`] and [`own_app_frontmost`]):
///
/// - a press is blocked if *any* visible window of ours contains the point, not only the
///   front-most one, so a click-through overlay from another app can't make the guard miss;
/// - keys are blocked while our app is the frontmost application (`NSWorkspace`), or when
///   that can't be determined.
pub struct MacProbe;

/// The on-screen windows, front-most first. `None` if the window server gave no list.
fn windows() -> Option<Vec<WindowInfo>> {
    let options =
        CGWindowListOption::OptionOnScreenOnly | CGWindowListOption::ExcludeDesktopElements;
    let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID)?;
    let list: &CFArray = &list;
    let mut out = Vec::new();
    for i in 0..list.count() {
        // SAFETY: the window list is an array of CFDictionary, valid while `list` lives; keys
        // are the window server's constant strings, and the values have the documented types
        // (CFNumber for pid, layer and alpha, a CGRect dictionary for bounds).
        unsafe {
            let dict = &*(list.value_at_index(i) as *const CFDictionary);
            let value = |key: &objc2_core_foundation::CFString| -> Option<&CFNumber> {
                let v = dict.value(key as *const _ as *const std::ffi::c_void) as *const CFNumber;
                v.as_ref()
            };
            let number = |key| value(key).and_then(|n| n.as_i64());
            let (Some(pid), Some(layer)) = (number(kCGWindowOwnerPID), number(kCGWindowLayer))
            else {
                continue;
            };
            let alpha = value(kCGWindowAlpha).and_then(|n| n.as_f64());
            let bounds = dict.value(kCGWindowBounds as *const _ as *const std::ffi::c_void)
                as *const CFDictionary;
            let mut rect = CGRect::default();
            if bounds.is_null()
                || !CGRectMakeWithDictionaryRepresentation(Some(&*bounds), &mut rect)
            {
                continue;
            }
            out.push(WindowInfo {
                pid,
                layer,
                alpha,
                bounds: (
                    rect.origin.x,
                    rect.origin.y,
                    rect.size.width,
                    rect.size.height,
                ),
            });
        }
    }
    Some(out)
}

/// The frontmost application's pid, as `NSWorkspace` reports it. Reading it is fine off the
/// main thread.
fn frontmost_pid() -> Option<i64> {
    objc2::rc::autoreleasepool(|_| {
        NSWorkspace::sharedWorkspace()
            .frontmostApplication()
            .map(|app| i64::from(app.processIdentifier()))
    })
}

fn own_pid() -> i64 {
    i64::from(std::process::id())
}

impl OwnWindowProbe for MacProbe {
    fn owns_point(&self, x: i32, y: i32) -> bool {
        own_window_at(windows().as_deref(), own_pid(), f64::from(x), f64::from(y))
    }

    fn owns_foreground(&self) -> bool {
        own_app_frontmost(frontmost_pid(), own_pid())
    }

    fn cursor(&self) -> (i32, i32) {
        let p = CGEvent::new(None)
            .map(|e| CGEvent::location(Some(&e)))
            .unwrap_or_default();
        (p.x.round() as i32, p.y.round() as i32)
    }
}
