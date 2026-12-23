//! macOS monitor enumeration (Core Graphics). Needs no permission: display geometry isn't
//! screen content.

use objc2_core_graphics::{
    CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode, CGDisplayIsBuiltin,
    CGDisplayMode, CGError, CGGetActiveDisplayList, CGMainDisplayID,
};

use super::{MonitorInfo, order_key, pixels_and_scale};

/// More displays than any Mac can drive.
const MAX_DISPLAYS: usize = 32;

/// The display at `index` in [`super::monitors`]'s order.
pub(crate) fn monitor_handle(index: usize) -> Option<CGDirectDisplayID> {
    let mut all = enumerate();
    all.sort_by_key(|(_, info)| order_key(info));
    all.get(index).map(|&(id, _)| id)
}

/// The active displays (mirrors count once), unordered.
pub(super) fn enumerate() -> Vec<(CGDirectDisplayID, MonitorInfo)> {
    let mut ids = [0 as CGDirectDisplayID; MAX_DISPLAYS];
    let mut count = 0u32;
    // SAFETY: `ids` holds MAX_DISPLAYS entries, as declared; `count` is a live local.
    let err = unsafe { CGGetActiveDisplayList(MAX_DISPLAYS as u32, ids.as_mut_ptr(), &mut count) };
    if err != CGError::Success {
        tracing::warn!("CGGetActiveDisplayList failed: {}", err.0);
        return Vec::new();
    }
    let main = CGMainDisplayID();
    ids[..(count as usize).min(MAX_DISPLAYS)]
        .iter()
        .map(|&id| (id, describe(id, main)))
        .collect()
}

fn describe(id: CGDirectDisplayID, main: CGDirectDisplayID) -> MonitorInfo {
    let bounds = CGDisplayBounds(id);
    let mode = CGDisplayCopyDisplayMode(id);
    let mode_pixels = mode.as_deref().map(|m| {
        (
            CGDisplayMode::pixel_width(Some(m)),
            CGDisplayMode::pixel_height(Some(m)),
        )
    });
    let (width, height, scale) =
        pixels_and_scale((bounds.size.width, bounds.size.height), mode_pixels);
    let name = if CGDisplayIsBuiltin(id) {
        "Built-in Display".to_owned()
    } else {
        format!("Display {id}")
    };
    MonitorInfo {
        index: 0,
        name,
        device_name: id.to_string(),
        rect: (
            bounds.origin.x.round() as i32,
            bounds.origin.y.round() as i32,
            width,
            height,
        ),
        primary: id == main,
        scale,
    }
}
