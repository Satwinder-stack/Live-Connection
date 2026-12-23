//! Listing monitors: position, size, scale and name, in physical pixels.
//!
//! Windows (GDI) and macOS (Core Graphics) enumerate monitors; elsewhere [`monitors`] returns
//! an empty list.

#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod win;

#[cfg(target_os = "macos")]
pub(crate) use mac::monitor_handle;
#[cfg(windows)]
pub(crate) use win::monitor_handle;

/// One monitor of the virtual desktop.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorInfo {
    /// Position in [`monitors`]'s list, which is what [`ScreenCapture::monitor`] takes.
    /// Valid until monitors are added, removed or rearranged.
    ///
    /// [`ScreenCapture::monitor`]: crate::ScreenCapture::monitor
    pub index: usize,
    /// The monitor's friendly name (e.g. "DELL U2720Q") if Windows knows it, else
    /// [`device_name`](Self::device_name).
    pub name: String,
    /// The GDI device name, e.g. `\\.\DISPLAY2`; on macOS the `CGDirectDisplayID` in decimal.
    /// Stable while the monitor stays connected, so a better key than `index` for remembering
    /// a choice.
    pub device_name: String,
    /// `(x, y, width, height)`. The primary monitor's top-left is 0,0, and monitors to its left
    /// have negative x. Width and height are physical pixels, the size of captured frames.
    ///
    /// On Windows, x and y are physical pixels in virtual-desktop coordinates. On macOS they
    /// are the top-left in global display **points** (Core Graphics' coordinate space, the one
    /// input events use), because displays with different scales have no common pixel grid.
    /// There, the size in points is `width / scale` × `height / scale`.
    pub rect: (i32, i32, u32, u32),
    /// Whether this is the primary monitor.
    pub primary: bool,
    /// Display scaling: 1.0 = 100 %, 1.25 = 125 %, … On macOS, pixels per point (2.0 on
    /// Retina).
    pub scale: f32,
}

/// All monitors: the primary first, then left to right (top to bottom where x ties).
///
/// Coordinates are physical pixels whatever this process's DPI awareness, so they match the
/// size of captured frames. Empty only if Windows reports no monitors (e.g. a service session).
pub fn monitors() -> Vec<MonitorInfo> {
    #[cfg(windows)]
    let mut list: Vec<MonitorInfo> = win::enumerate().into_iter().map(|(_, info)| info).collect();
    #[cfg(target_os = "macos")]
    let mut list: Vec<MonitorInfo> = mac::enumerate().into_iter().map(|(_, info)| info).collect();
    #[cfg(not(any(windows, target_os = "macos")))]
    let mut list: Vec<MonitorInfo> = Vec::new();
    order(&mut list);
    list
}

/// Sorts into [`monitors`]'s order and renumbers `index`.
fn order(list: &mut [MonitorInfo]) {
    list.sort_by_key(order_key);
    for (i, m) in list.iter_mut().enumerate() {
        m.index = i;
    }
}

fn order_key(m: &MonitorInfo) -> (bool, i32, i32, String) {
    (!m.primary, m.rect.0, m.rect.1, m.device_name.clone())
}

/// macOS: the pixel size and pixels-per-point of a display whose bounds are `points` and whose
/// current mode is `mode_pixels` (`None` or zero if unknown, then 1:1).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn pixels_and_scale(points: (f64, f64), mode_pixels: Option<(usize, usize)>) -> (u32, u32, f32) {
    let (pw, ph) = (points.0.max(0.0), points.1.max(0.0));
    match mode_pixels.filter(|&(w, h)| w > 0 && h > 0) {
        Some((w, h)) if pw >= 1.0 => (w as u32, h as u32, (w as f64 / pw) as f32),
        _ => (pw.round() as u32, ph.round() as u32, 1.0),
    }
}

/// Whether two `(x, y, w, h)` rectangles share any pixel.
#[cfg(test)]
fn overlaps(a: (i32, i32, u32, u32), b: (i32, i32, u32, u32)) -> bool {
    let (ax2, ay2) = (
        i64::from(a.0) + i64::from(a.2),
        i64::from(a.1) + i64::from(a.3),
    );
    let (bx2, by2) = (
        i64::from(b.0) + i64::from(b.2),
        i64::from(b.1) + i64::from(b.3),
    );
    i64::from(a.0) < bx2 && i64::from(b.0) < ax2 && i64::from(a.1) < by2 && i64::from(b.1) < ay2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(dev: &str, rect: (i32, i32, u32, u32), primary: bool) -> MonitorInfo {
        MonitorInfo {
            index: 99,
            name: dev.into(),
            device_name: dev.into(),
            rect,
            primary,
            scale: 1.0,
        }
    }

    #[test]
    fn orders_primary_first_then_left_to_right() {
        // This PC's layout: primary in the middle of the list, two monitors to its left.
        let mut list = vec![
            mon(r"\\.\DISPLAY1", (-1920, 0, 1920, 1080), false),
            mon(r"\\.\DISPLAY2", (0, 0, 1920, 1080), true),
            mon(r"\\.\DISPLAY5", (-3840, 0, 1920, 1080), false),
            mon(r"\\.\DISPLAY3", (-1920, -1080, 1920, 1080), false),
        ];
        order(&mut list);
        let names: Vec<_> = list
            .iter()
            .map(|m| (m.index, m.device_name.as_str()))
            .collect();
        assert_eq!(
            names,
            [
                (0, r"\\.\DISPLAY2"),
                (1, r"\\.\DISPLAY5"),
                (2, r"\\.\DISPLAY3"),
                (3, r"\\.\DISPLAY1")
            ],
            "primary, then x ascending, then y ascending"
        );
    }

    #[test]
    fn mac_pixel_size_and_scale() {
        assert_eq!(
            pixels_and_scale((1512.0, 982.0), Some((3024, 1964))),
            (3024, 1964, 2.0),
            "Retina"
        );
        assert_eq!(
            pixels_and_scale((1920.0, 1080.0), Some((1920, 1080))),
            (1920, 1080, 1.0)
        );
        assert_eq!(
            pixels_and_scale((1920.0, 1080.0), None),
            (1920, 1080, 1.0),
            "no mode"
        );
        assert_eq!(
            pixels_and_scale((1920.0, 1080.0), Some((0, 0))),
            (1920, 1080, 1.0)
        );
        assert_eq!(pixels_and_scale((0.0, 0.0), Some((100, 100))), (0, 0, 1.0));
    }

    #[test]
    fn overlap_detection() {
        assert!(
            !overlaps((0, 0, 1920, 1080), (-1920, 0, 1920, 1080)),
            "touching edges"
        );
        assert!(
            !overlaps((0, 0, 1920, 1080), (0, 1080, 1920, 1080)),
            "stacked"
        );
        assert!(
            overlaps((0, 0, 1920, 1080), (1919, 1079, 10, 10)),
            "one shared pixel"
        );
        assert!(overlaps((0, 0, 100, 100), (10, 10, 5, 5)), "contained");
        assert!(
            !overlaps((i32::MAX - 1, 0, u32::MAX, 1), (0, 5, 1, 1)),
            "no overflow"
        );
    }

    #[cfg(target_os = "macos")]
    use super::mac::monitor_handle;
    #[cfg(windows)]
    use super::win::monitor_handle;

    /// macOS: reads display geometry only (no capture, no permission needed).
    #[test]
    #[cfg(target_os = "macos")]
    #[ignore = "needs a Mac with a display; run with --ignored"]
    fn real_mac_monitor_list_is_consistent() {
        let list = monitors();
        for m in &list {
            println!("{m:?}");
        }
        assert!(!list.is_empty(), "at least one display");
        assert_eq!(
            list.iter().filter(|m| m.primary).count(),
            1,
            "exactly one main display"
        );
        assert!(list[0].primary, "main display first");
        assert_eq!(
            (list[0].rect.0, list[0].rect.1),
            (0, 0),
            "main display at the origin"
        );
        for (i, m) in list.iter().enumerate() {
            assert_eq!(m.index, i);
            assert!(m.rect.2 > 0 && m.rect.3 > 0);
            assert!(m.scale >= 1.0 && m.scale <= 4.0, "scale {}", m.scale);
            assert_eq!(
                monitor_handle(i).map(|id| id.to_string()),
                Some(m.device_name.clone())
            );
        }
        assert!(monitor_handle(list.len()).is_none());
    }

    /// Reads monitor layout only: no capture, no windows. Runs on any desktop session.
    #[test]
    #[cfg(windows)]
    fn real_monitor_list_is_consistent() {
        let list = monitors();
        for m in &list {
            println!("{m:?}");
        }
        assert!(!list.is_empty(), "at least one monitor");
        assert_eq!(
            list.iter().filter(|m| m.primary).count(),
            1,
            "exactly one primary"
        );
        assert!(list[0].primary, "primary first");
        assert_eq!(
            (list[0].rect.0, list[0].rect.1),
            (0, 0),
            "primary at the origin"
        );
        for (i, m) in list.iter().enumerate() {
            assert_eq!(m.index, i);
            assert!(m.rect.2 > 0 && m.rect.3 > 0);
            assert!(m.scale >= 1.0 && m.scale <= 5.0, "scale {}", m.scale);
            assert!(!m.name.is_empty() && m.device_name.starts_with(r"\\.\"));
            for other in &list[i + 1..] {
                assert!(
                    !overlaps(m.rect, other.rect),
                    "{} overlaps {}",
                    m.device_name,
                    other.device_name
                );
            }
        }
        assert!(
            list[1..].windows(2).all(|w| w[0].rect.0 <= w[1].rect.0),
            "left to right"
        );
        for (i, m) in list.iter().enumerate() {
            assert!(monitor_handle(i).is_some(), "handle for {}", m.device_name);
        }
        assert!(monitor_handle(list.len()).is_none());
    }
}
