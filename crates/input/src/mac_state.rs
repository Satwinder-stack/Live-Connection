//! The state the macOS sink keeps between events, as plain logic so it is tested on every
//! platform. `mac.rs` turns its answers into `CGEvent`s.
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::time::{Duration, Instant};

use crate::Rect;
use crate::keymap_mac::MODIFIERS;

/// macOS's default double-click interval (System Settings can change it; reading the user's
/// value needs AppKit on the main thread).
pub const DOUBLE_CLICK: Duration = Duration::from_millis(500);
/// How far apart, in points, two presses may be and still count as one multi-click.
pub const DOUBLE_CLICK_SLOP: f64 = 4.0;
/// Pixels to scroll per Windows wheel notch (120 units): 40 px, about 3 lines.
pub const PIXELS_PER_NOTCH: i64 = 40;
/// Windows wheel units per notch.
const WHEEL_DELTA: i64 = 120;

/// A normalized `MouseMoveAbs` (0..=65535 over `desktop`) as a point in global display
/// coordinates. On macOS `desktop` is in points.
pub fn abs_to_point(ax: i32, ay: i32, desktop: Rect) -> (f64, f64) {
    let fx = f64::from(ax.clamp(0, 65535)) / 65535.0;
    let fy = f64::from(ay.clamp(0, 65535)) / 65535.0;
    (
        f64::from(desktop.x) + fx * f64::from((desktop.width - 1).max(0)),
        f64::from(desktop.y) + fy * f64::from((desktop.height - 1).max(0)),
    )
}

/// `kCGMouseEventClickState` for presses and releases. macOS apps tell a double-click from two
/// single clicks only by this field, which synthesized events leave at 1.
#[derive(Debug, Default)]
pub struct ClickCounter {
    /// (button, where, when, count) of the last press.
    last: Option<(u8, (f64, f64), Instant, i64)>,
}

impl ClickCounter {
    /// The click count for a press of `button` at `at`.
    pub fn press(&mut self, button: u8, at: (f64, f64), now: Instant) -> i64 {
        let count = match self.last {
            Some((b, (x, y), when, n))
                if b == button
                    && now.saturating_duration_since(when) <= DOUBLE_CLICK
                    && (x - at.0).abs() <= DOUBLE_CLICK_SLOP
                    && (y - at.1).abs() <= DOUBLE_CLICK_SLOP =>
            {
                n + 1
            }
            _ => 1,
        };
        self.last = Some((button, at, now, count));
        count
    }

    /// The click count for releasing `button`: the same as its press.
    pub fn release(&self, button: u8) -> i64 {
        match self.last {
            Some((b, _, _, n)) if b == button => n,
            _ => 1,
        }
    }
}

/// Turns Windows wheel units (120 per notch, fractions from touchpads) into whole pixels,
/// carrying the remainder so slow scrolling still moves.
#[derive(Debug, Default)]
pub struct WheelAccumulator {
    /// Leftover, in units of 1/120 pixel (exact: no float drift).
    remainder: [i64; 2],
}

impl WheelAccumulator {
    /// Whole pixels to scroll now. `axis` 0 is vertical, 1 horizontal.
    pub fn pixels(&mut self, axis: usize, delta: i32) -> i32 {
        let total = self.remainder[axis] + i64::from(delta) * PIXELS_PER_NOTCH;
        // Truncating division keeps the remainder's sign with the motion.
        let whole = total / WHEEL_DELTA;
        self.remainder[axis] = total % WHEEL_DELTA;
        whole.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
    }
}

/// Modifier keys held down by injected input, as `CGEventFlags` bits. Set on every injected
/// event, so Shift-click, Cmd-click and Cmd+C work in apps that read the event's flags rather
/// than the global keyboard state.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ModifierFlags {
    device_bits: u64,
}

impl ModifierFlags {
    /// Records a key press or release. Returns true if `kvk` is a modifier (the caller then
    /// posts it as a `flagsChanged` event rather than a key event).
    pub fn update(&mut self, kvk: u16, down: bool) -> bool {
        let Some(&(_, bit, _)) = MODIFIERS.iter().find(|&&(k, _, _)| k == kvk) else {
            return false;
        };
        if down {
            self.device_bits |= bit;
        } else {
            self.device_bits &= !bit;
        }
        true
    }

    /// The `CGEventFlags` value: the held keys' device bits plus the matching
    /// device-independent masks.
    pub fn bits(self) -> u64 {
        MODIFIERS
            .iter()
            .filter(|&&(_, bit, _)| self.device_bits & bit != 0)
            .fold(self.device_bits, |acc, &(_, _, mask)| acc | mask)
    }
}

/// One entry of the window server's on-screen window list. Points, top-left origin.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowInfo {
    pub pid: i64,
    pub layer: i64,
    /// `kCGWindowAlpha`; `None` if the window server didn't say (treated as visible).
    pub alpha: Option<f64>,
    /// x, y, width, height.
    pub bounds: (f64, f64, f64, f64),
}

impl WindowInfo {
    fn contains(&self, x: f64, y: f64) -> bool {
        let (wx, wy, ww, wh) = self.bounds;
        x >= wx && y >= wy && x < wx + ww && y < wy + wh
    }
}

/// Whether a remote press at (`x`, `y`) could reach one of our windows, for
/// `OwnWindowProbe::owns_point`. **Fails closed**:
///
/// - true if *any* of our visible windows (layer ≥ 0, alpha > 0 or unknown) contains the
///   point, wherever it is in the stacking order. Checking only the front-most window would
///   fail open: a transparent click-through overlay from another app (screenshot or
///   annotation tools, HUDs) can sit above ours while the click still goes through to it.
///   Blocking a click on a part of our window that really is covered is the accepted cost.
/// - true if the window list couldn't be read (`None`).
pub fn own_window_at(windows: Option<&[WindowInfo]>, own_pid: i64, x: f64, y: f64) -> bool {
    let Some(windows) = windows else {
        return true;
    };
    windows.iter().any(|w| {
        w.pid == own_pid && w.layer >= 0 && w.alpha.is_none_or(|a| a > 0.0) && w.contains(x, y)
    })
}

/// Whether our app has keyboard focus, for `OwnWindowProbe::owns_foreground`, from the
/// frontmost application's pid. **Fails closed**: unknown (`None`, or -1 for an app without a
/// pid) counts as ours, so keystrokes are dropped rather than possibly reaching our UI.
pub fn own_app_frontmost(frontmost_pid: Option<i64>, own_pid: i64) -> bool {
    match frontmost_pid {
        Some(pid) if pid >= 0 => pid == own_pid,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const US: i64 = 100;

    fn win(pid: i64, layer: i64, alpha: Option<f64>, bounds: (f64, f64, f64, f64)) -> WindowInfo {
        WindowInfo {
            pid,
            layer,
            alpha,
            bounds,
        }
    }

    #[test]
    fn own_window_under_a_click_through_overlay_still_blocks() {
        let ours = win(US, 0, Some(1.0), (100.0, 100.0, 400.0, 300.0));
        // A full-screen transparent overlay from another app, front-most.
        let overlay = win(7, 25, Some(1.0), (0.0, 0.0, 1920.0, 1080.0));
        let list = [overlay, ours];
        assert!(own_window_at(Some(&list), US, 200.0, 200.0));
        // Outside our window: allowed.
        assert!(!own_window_at(Some(&list), US, 50.0, 50.0));
        // Genuinely covered by an opaque window of another app: still blocked (over-blocking
        // is accepted).
        let opaque = win(8, 0, Some(1.0), (150.0, 150.0, 100.0, 100.0));
        assert!(own_window_at(Some(&[opaque, ours]), US, 200.0, 200.0));
    }

    #[test]
    fn own_window_edges_layers_and_alpha() {
        let ours = win(US, 0, Some(1.0), (100.0, 100.0, 400.0, 300.0));
        let l = [ours];
        assert!(own_window_at(Some(&l), US, 100.0, 100.0)); // top-left inclusive
        assert!(own_window_at(Some(&l), US, 499.9, 399.9));
        assert!(!own_window_at(Some(&l), US, 500.0, 200.0)); // right edge exclusive
        assert!(!own_window_at(Some(&l), US, 200.0, 400.0)); // bottom edge exclusive
        // Our status-bar or floating windows (layer > 0) count too.
        assert!(own_window_at(
            Some(&[win(US, 25, Some(1.0), (0.0, 0.0, 10.0, 10.0))]),
            US,
            5.0,
            5.0
        ));
        // Fully transparent or negative-layer windows of ours don't.
        assert!(!own_window_at(
            Some(&[win(US, 0, Some(0.0), (0.0, 0.0, 10.0, 10.0))]),
            US,
            5.0,
            5.0
        ));
        assert!(!own_window_at(
            Some(&[win(US, -1, Some(1.0), (0.0, 0.0, 10.0, 10.0))]),
            US,
            5.0,
            5.0
        ));
        // Unknown alpha counts as visible.
        assert!(own_window_at(
            Some(&[win(US, 0, None, (0.0, 0.0, 10.0, 10.0))]),
            US,
            5.0,
            5.0
        ));
        // Other apps' windows never do, and an empty list allows the click.
        assert!(!own_window_at(
            Some(&[win(7, 0, Some(1.0), (0.0, 0.0, 10.0, 10.0))]),
            US,
            5.0,
            5.0
        ));
        assert!(!own_window_at(Some(&[]), US, 5.0, 5.0));
    }

    #[test]
    fn unreadable_window_list_fails_closed() {
        assert!(own_window_at(None, US, 5.0, 5.0));
    }

    #[test]
    fn frontmost_app_fails_closed() {
        assert!(own_app_frontmost(Some(US), US));
        assert!(!own_app_frontmost(Some(7), US));
        assert!(own_app_frontmost(None, US));
        assert!(own_app_frontmost(Some(-1), US));
    }

    #[test]
    fn normalized_positions_become_points() {
        // A 1512×982-point main display with a 1920×1080 display to its left.
        let desktop = Rect {
            x: -1920,
            y: 0,
            width: 3432,
            height: 1080,
        };
        assert_eq!(abs_to_point(0, 0, desktop), (-1920.0, 0.0));
        assert_eq!(abs_to_point(65535, 65535, desktop), (1511.0, 1079.0));
        let (x, _) = abs_to_point(32768, 0, desktop);
        assert!((x - -204.0).abs() < 1.0, "{x}");
        assert_eq!(
            abs_to_point(-5, 70000, desktop),
            (-1920.0, 1079.0),
            "clamped"
        );
    }

    #[test]
    fn double_and_triple_clicks() {
        let mut c = ClickCounter::default();
        let t = Instant::now();
        assert_eq!(c.press(0, (100.0, 100.0), t), 1);
        assert_eq!(c.release(0), 1);
        assert_eq!(c.press(0, (101.0, 99.0), t + Duration::from_millis(200)), 2);
        assert_eq!(c.release(0), 2);
        assert_eq!(c.press(0, (101.0, 99.0), t + Duration::from_millis(400)), 3);
        // Too slow, too far, or another button: a new single click.
        assert_eq!(
            c.press(0, (101.0, 99.0), t + Duration::from_millis(1000)),
            1
        );
        assert_eq!(
            c.press(0, (120.0, 99.0), t + Duration::from_millis(1100)),
            1
        );
        assert_eq!(
            c.press(1, (120.0, 99.0), t + Duration::from_millis(1200)),
            1
        );
        assert_eq!(
            c.release(0),
            1,
            "release of a button that wasn't the last press"
        );
    }

    #[test]
    fn wheel_notches_and_fractions() {
        let mut w = WheelAccumulator::default();
        assert_eq!(w.pixels(0, 120), 40);
        assert_eq!(w.pixels(0, -120), -40);
        // Touchpad-sized steps accumulate instead of being lost.
        let total: i32 = (0..12).map(|_| w.pixels(1, 10)).sum();
        assert_eq!(total, 40);
        assert_eq!(w.pixels(0, 1), 0);
        assert_eq!(w.pixels(0, 1), 0);
        assert_eq!(w.pixels(0, 1), 1, "three small steps make a pixel");
    }

    #[test]
    fn modifier_flags() {
        let mut m = ModifierFlags::default();
        assert!(!m.update(0x00, true), "KeyA is not a modifier");
        assert!(m.update(0x37, true));
        assert_eq!(m.bits(), 0x0010_0008, "left Command");
        assert!(m.update(0x36, true));
        assert!(m.update(0x37, false));
        assert_eq!(m.bits(), 0x0010_0010, "right Command still held");
        assert!(m.update(0x38, true));
        assert_eq!(m.bits(), 0x0010_0010 | 0x0002_0002);
        m.update(0x36, false);
        m.update(0x38, false);
        assert_eq!(m.bits(), 0);
    }
}
