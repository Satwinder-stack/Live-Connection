//! Windows monitor enumeration (GDI + per-monitor DPI).

use windows::Win32::Foundation::{LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetThreadDpiAwarenessContext,
};
use windows::core::BOOL;
use windows_capture::monitor::Monitor;

use super::{MonitorInfo, order_key};

/// `MONITORINFOF_PRIMARY`, defined here to avoid the `Win32_UI_WindowsAndMessaging` feature.
const MONITORINFOF_PRIMARY: u32 = 1;

/// The handle of the monitor at `index` in [`super::monitors`]'s order.
pub(crate) fn monitor_handle(index: usize) -> Option<Monitor> {
    let mut all = enumerate();
    all.sort_by_key(|(_, info)| order_key(info));
    all.get(index).map(|(h, _)| Monitor::from_raw_hmonitor(h.0))
}

/// Enumerates monitors with this thread temporarily per-monitor DPI aware, so rectangles and
/// DPI are physical (a DPI-unaware process would otherwise see scaled-down rectangles and
/// 96 DPI everywhere).
pub(super) fn enumerate() -> Vec<(HMONITOR, MonitorInfo)> {
    struct RestoreDpi(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT);
    impl Drop for RestoreDpi {
        fn drop(&mut self) {
            if !self.0.0.is_null() {
                // SAFETY: restores the context this thread had before.
                unsafe { SetThreadDpiAwarenessContext(self.0) };
            }
        }
    }
    // SAFETY: affects only this thread, and is restored on scope exit. Returns null (and
    // changes nothing) on Windows older than 10 1607.
    let _restore = RestoreDpi(unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    });

    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the `&mut Vec<HMONITOR>` passed below, alive for the call.
        unsafe { (*(data.0 as *mut Vec<HMONITOR>)).push(h) };
        true.into()
    }
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut handles as *mut _ as isize),
        )
    };
    if !ok.as_bool() {
        tracing::warn!("EnumDisplayMonitors failed");
    }
    handles
        .into_iter()
        .filter_map(|h| describe(h).map(|info| (h, info)))
        .collect()
}

fn describe(h: HMONITOR) -> Option<MonitorInfo> {
    let mut mi = MONITORINFOEXW::default();
    mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: `mi` is a correctly sized MONITORINFOEXW, as cbSize declares.
    if !unsafe { GetMonitorInfoW(h, &mut mi as *mut MONITORINFOEXW as *mut MONITORINFO) }.as_bool()
    {
        return None;
    }
    let r = mi.monitorInfo.rcMonitor;
    let len = mi
        .szDevice
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(mi.szDevice.len());
    let device_name = String::from_utf16_lossy(&mi.szDevice[..len]);

    let (mut dpi_x, mut dpi_y) = (96u32, 96u32);
    // SAFETY: out-pointers are live locals.
    if unsafe { GetDpiForMonitor(h, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) }.is_err() {
        dpi_x = 96;
    }
    let name = Monitor::from_raw_hmonitor(h.0)
        .name()
        .ok()
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| device_name.clone());

    Some(MonitorInfo {
        index: 0,
        name,
        device_name,
        rect: (
            r.left,
            r.top,
            (r.right - r.left).max(0) as u32,
            (r.bottom - r.top).max(0) as u32,
        ),
        primary: mi.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        scale: dpi_x as f32 / 96.0,
    })
}
