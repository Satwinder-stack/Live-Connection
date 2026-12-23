//! Host monitors as the session sees them: what is offered to the controller, and where input
//! for the shared monitor lands. Monitors are identified by their Windows device name, which
//! stays the same while the monitor is connected (list positions change when screens are
//! added or rearranged).

use opendesk_capture::MonitorInfo;
use opendesk_input::Rect;
use opendesk_proto::{MAX_MONITORS, MonitorDesc};

/// The current monitors (primary first).
pub fn list() -> Vec<MonitorInfo> {
    opendesk_capture::monitors()
}

/// The monitor shared when a session starts: the primary.
pub fn initial(list: &[MonitorInfo]) -> Option<&MonitorInfo> {
    list.iter().find(|m| m.primary).or_else(|| list.first())
}

pub fn find<'a>(list: &'a [MonitorInfo], id: &str) -> Option<&'a MonitorInfo> {
    list.iter().find(|m| m.device_name == id)
}

pub fn describe(list: &[MonitorInfo]) -> Vec<MonitorDesc> {
    list.iter()
        .take(MAX_MONITORS)
        .map(|m| MonitorDesc {
            id: m.device_name.clone(),
            name: m.name.clone(),
            width: m.rect.2,
            height: m.rect.3,
            primary: m.primary,
        })
        .collect()
}

/// Where input for this monitor lands, in the coordinates the input sink uses: physical
/// pixels on Windows, points on macOS (where the capture size is in pixels: divide by scale).
pub fn rect(m: &MonitorInfo) -> Rect {
    let scale = if cfg!(target_os = "macos") && m.scale > 0.0 { f64::from(m.scale) } else { 1.0 };
    Rect {
        x: m.rect.0,
        y: m.rect.1,
        width: (f64::from(m.rect.2) / scale).round() as i32,
        height: (f64::from(m.rect.3) / scale).round() as i32,
    }
}

/// Controller side: the host's list, cleaned up before it reaches the UI (the host is a
/// remote peer, so names are length-limited and stripped of control characters).
pub fn sanitize(list: Vec<MonitorDesc>) -> Vec<MonitorDesc> {
    // The id is only echoed back to the host, which matches it exactly; the name is displayed.
    list.into_iter()
        .take(MAX_MONITORS)
        .filter(|m| m.id.len() <= 256)
        .map(|m| MonitorDesc { name: opendesk_proto::sanitize_display_name(&m.name), ..m })
        .collect()
}
