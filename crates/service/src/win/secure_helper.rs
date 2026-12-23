//! `--secure-desktop-helper <session> <service-pid> <agent-pid>`: capture and input on the
//! secure desktop. Only the agent process (`agent-pid`) may use its pipe ([`crate::auth`]).
//!
//! Started only by the service, as SYSTEM in the console session, on `winsta0\Winlogon`; see
//! [`crate::secure_desktop`] for the whole design. Order of operations, which matters:
//! 1. check the session and that the input desktop is Winlogon;
//! 2. create the visible, topmost banner; **if that fails, exit; nothing is ever captured**;
//! 3. only then start the pipe that serves frames and input;
//! 4. check the exit rules every 250 ms (banner gone, service gone, desktop changed, idle).

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WAIT_TIMEOUT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleDC,
    CreateDIBSection, CreateSolidBrush, DIB_RGB_COLORS, DT_CENTER, DT_SINGLELINE, DT_VCENTER,
    DeleteDC, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC, HGDIOBJ, PAINTSTRUCT, ROP_CODE,
    ReleaseDC, SRCCOPY, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS,
    MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK, MOUSEEVENTF_WHEEL, MOUSEINPUT, MapVirtualKeyW,
    SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, GetSystemMetrics, HWND_TOPMOST, IsWindowVisible, MSG, RegisterClassExW,
    SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetTimer, SetWindowPos,
    TranslateMessage, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, w};

use super::agent::console_user_sid;
use super::desktop::input_desktop;
use super::pipe::{DeadlineIo, Instance, client_process_id, client_session, create_instance};
use super::util::{Handle, wide, win};
use crate::ServiceError;
use crate::auth::helper_client_allowed;
use crate::protocol::{MAX_MESSAGE, decode};
use crate::secure_desktop::{
    BANNER_TEXT, ExitReason, FrameHeader, HelperRequest, IDLE_TIMEOUT, IO_TIMEOUT, InputDesktop,
    InputEvent, MouseButton, check_request, frame_delay, helper_exit_reason, is_extended_vk,
    pipe_path, to_absolute, write_frame,
};

const BANNER_WIDTH: i32 = 460;
const BANNER_HEIGHT: i32 = 34;
const TICK_MS: u32 = 250;

struct Shared {
    stop: AtomicBool,
    last_request: Mutex<Instant>,
}

/// Runs the helper until one of the exit rules fires. Returns why it ended.
///
/// # Errors
///
/// [`ServiceError::Refused`] if it is in the wrong session, the desktop is not Winlogon, or
/// the banner cannot be shown (in which case nothing was captured).
pub fn run(session: u32, service_pid: u32, agent_pid: u32) -> Result<ExitReason, ServiceError> {
    let mut own_session = u32::MAX;
    // SAFETY: valid out-pointer.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut own_session) }
        .map_err(win("read our session"))?;
    if own_session != session {
        return Err(ServiceError::Refused(format!(
            "helper runs in session {own_session}, expected {session}"
        )));
    }
    if input_desktop() != Some(InputDesktop::Winlogon) {
        return Err(ServiceError::Refused(
            "the input desktop is not the secure desktop".into(),
        ));
    }
    // SAFETY: SYNCHRONIZE access only, to notice when the service exits.
    let service = Handle(
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, service_pid) }
            .map_err(win("open the service process"))?,
    );
    // Holding a handle to the agent keeps its PID from being reused while we trust it, and
    // tells us when it exits.
    // SAFETY: SYNCHRONIZE access only.
    let agent = Handle(
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, agent_pid) }
            .map_err(win("open the agent process"))?,
    );

    // The banner comes first. Without it, nothing else happens.
    let banner = create_banner()?;
    // SAFETY: a window we just created.
    if !unsafe { IsWindowVisible(banner) }.as_bool() {
        // SAFETY: as above.
        let _ = unsafe { DestroyWindow(banner) };
        return Err(ServiceError::Refused("the banner is not visible".into()));
    }

    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        last_request: Mutex::new(Instant::now()),
    });
    let pipe_shared = shared.clone();
    std::thread::Builder::new()
        .name("opendesk-secure-pipe".into())
        .spawn(move || serve(session, agent_pid, &pipe_shared))?;

    // A thread timer (not tied to the banner), so the exit checks keep running even if the
    // banner is closed or destroyed; WM_TIMER then arrives with a null window.
    // SAFETY: no window; messages arrive in the loop below.
    unsafe { SetTimer(None, 0, TICK_MS, None) };
    let mut msg = MSG::default();
    let reason = loop {
        // SAFETY: valid MSG out-pointer; messages for this thread.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 <= 0 {
            break ExitReason::BannerUnavailable;
        }
        if msg.message == WM_TIMER {
            // SAFETY: a process handle we own; zero timeout.
            let service_alive = unsafe { WaitForSingleObject(service.0, 0) } == WAIT_TIMEOUT;
            // SAFETY: as above.
            let agent_alive = unsafe { WaitForSingleObject(agent.0, 0) } == WAIT_TIMEOUT;
            // SAFETY: IsWindowVisible tolerates a destroyed window.
            let visible = unsafe { IsWindowVisible(banner) }.as_bool();
            let idle = shared
                .last_request
                .lock()
                .map(|t| t.elapsed())
                .unwrap_or(IDLE_TIMEOUT);
            if let Some(reason) =
                helper_exit_reason(input_desktop(), service_alive, agent_alive, visible, idle)
            {
                break reason;
            }
            // Keep the banner above anything else that appears on the secure desktop.
            // SAFETY: our window.
            let _ = unsafe {
                SetWindowPos(
                    banner,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                )
            };
        }
        // SAFETY: a message from GetMessageW.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    };
    shared.stop.store(true, Ordering::SeqCst);
    // SAFETY: our window (may already be gone).
    let _ = unsafe { DestroyWindow(banner) };
    // The pipe thread ends with the process; it holds nothing that needs an orderly close.
    Ok(reason)
}

// ---- Banner ---------------------------------------------------------------------------------

unsafe extern "system" fn banner_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_PAINT {
        let mut ps = PAINTSTRUCT::default();
        // SAFETY: standard WM_PAINT handling on our own window.
        unsafe {
            let dc = BeginPaint(hwnd, &mut ps);
            let brush = CreateSolidBrush(COLORREF(0x0020_20C0)); // red (0x00BBGGRR)
            let rect = RECT {
                left: 0,
                top: 0,
                right: BANNER_WIDTH,
                bottom: BANNER_HEIGHT,
            };
            FillRect(dc, &rect, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00FF_FFFF));
            let mut text = BANNER_TEXT.encode_utf16().collect::<Vec<_>>();
            let mut r = rect;
            DrawTextW(
                dc,
                &mut text,
                &mut r,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            let _ = EndPaint(hwnd, &ps);
        }
        return LRESULT(0);
    }
    // SAFETY: default handling for everything else (including WM_CLOSE, which destroys the
    // banner; the helper then exits because the banner is no longer visible).
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn create_banner() -> Result<HWND, ServiceError> {
    // SAFETY: our own module handle.
    let instance =
        unsafe { GetModuleHandleW(PCWSTR::null()) }.map_err(win("get the module handle"))?;
    let class = w!("OpenDeskSecureDesktopBanner");
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(banner_proc),
        hInstance: instance.into(),
        lpszClassName: class,
        ..Default::default()
    };
    // SAFETY: a fully initialised class description with a 'static name.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        return Err(win("register the banner class")(
            windows::core::Error::from_thread(),
        ));
    }
    // SAFETY: no preconditions.
    let screen_width = unsafe { GetSystemMetrics(SM_CXSCREEN) };
    let title = wide(BANNER_TEXT);
    // SAFETY: a registered class and NUL-terminated title; top centre of the primary monitor.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            PCWSTR(title.as_ptr()),
            WS_POPUP | WS_VISIBLE,
            (screen_width - BANNER_WIDTH) / 2,
            0,
            BANNER_WIDTH,
            BANNER_HEIGHT,
            None,
            None,
            Some(instance.into()),
            None,
        )
    }
    .map_err(win("create the banner"))?;
    // SAFETY: our window.
    let _ = unsafe {
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_NOACTIVATE,
        )
    };
    Ok(hwnd)
}

// ---- Pipe -----------------------------------------------------------------------------------

fn serve(session: u32, agent_pid: u32, shared: &Shared) {
    let name = pipe_path(session);
    let sid = console_user_sid();
    let mut spare = match create_instance(&name, sid.as_deref(), true) {
        Ok(i) => Some(i),
        Err(e) => {
            tracing::warn!("secure helper pipe: {e}");
            return;
        }
    };
    while !shared.stop.load(Ordering::SeqCst) {
        let Some(instance) = spare.take() else {
            // The name is still ours only while an instance exists; if one could not be
            // created, stop serving rather than leave the name for someone else.
            return;
        };
        if !instance.connect(&shared.stop) {
            continue;
        }
        spare = create_instance(&name, sid.as_deref(), false).ok();
        let pid = client_process_id(&instance);
        if client_session(&instance) != Some(session) {
            tracing::warn!("secure helper: refused a client from another session");
        } else if !helper_client_allowed(pid, agent_pid) {
            tracing::warn!(
                "secure helper: refused process {pid:?}; only the agent (pid {agent_pid}) may connect"
            );
        } else {
            serve_client(&instance, shared);
        }
        // SAFETY: a connected instance we own.
        let _ = unsafe { windows::Win32::System::Pipes::DisconnectNamedPipe(instance.pipe.0) };
    }
}

fn serve_client(instance: &Instance, shared: &Shared) {
    let mut io = DeadlineIo {
        instance,
        deadline: Instant::now(),
    };
    let mut last_frame = None;
    while !shared.stop.load(Ordering::SeqCst) {
        // Waiting for the next request is bounded by the idle limit; the rest by IO_TIMEOUT.
        let since = shared
            .last_request
            .lock()
            .map(|t| *t)
            .unwrap_or_else(|_| Instant::now());
        io.deadline = since + IDLE_TIMEOUT;
        let mut len = [0u8; 4];
        if io.read_exact(&mut len).is_err() {
            return;
        }
        io.deadline = Instant::now() + IO_TIMEOUT;
        let len = u32::from_le_bytes(len) as usize;
        if len > MAX_MESSAGE {
            return;
        }
        let mut body = vec![0u8; len];
        if io.read_exact(&mut body).is_err() {
            return;
        }
        let request: HelperRequest = match decode(&body) {
            Ok(r) => r,
            Err(_) => return,
        };
        if let Err(reason) = check_request(&request) {
            tracing::warn!("secure helper: {reason}");
            return;
        }
        if let Ok(mut t) = shared.last_request.lock() {
            *t = Instant::now();
        }
        match request {
            HelperRequest::GetFrame => {
                std::thread::sleep(frame_delay(last_frame, Instant::now()));
                last_frame = Some(Instant::now());
                let Ok((header, pixels)) = capture() else {
                    return;
                };
                io.deadline = Instant::now() + IO_TIMEOUT;
                if write_frame(&mut io, &header, &pixels).is_err() {
                    return;
                }
            }
            HelperRequest::Input { events } => inject(&events),
        }
    }
}

// ---- Capture and input ----------------------------------------------------------------------

struct VirtualScreen {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
}

fn virtual_screen() -> VirtualScreen {
    // SAFETY: no preconditions.
    unsafe {
        VirtualScreen {
            x: GetSystemMetrics(SM_XVIRTUALSCREEN),
            y: GetSystemMetrics(SM_YVIRTUALSCREEN),
            width: GetSystemMetrics(SM_CXVIRTUALSCREEN),
            height: GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

/// Copies the whole virtual screen of this thread's desktop with GDI.
fn capture() -> Result<(FrameHeader, Vec<u8>), ServiceError> {
    let vs = virtual_screen();
    if vs.width <= 0 || vs.height <= 0 {
        return Err(ServiceError::Refused("no screen".into()));
    }
    let header = FrameHeader::bgra(vs.width as u32, vs.height as u32);
    header
        .validate()
        .map_err(|e| ServiceError::Refused(e.to_string()))?;
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: vs.width,
            biHeight: -vs.height, // top-down rows
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: standard GDI capture; every object is released below in reverse order, and the
    // DIB's bits are read only while the bitmap exists.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return Err(ServiceError::Refused("no screen DC".into()));
        }
        let mem = CreateCompatibleDC(Some(screen));
        let mut bits = std::ptr::null_mut();
        let result = (|| {
            let bitmap = CreateDIBSection(Some(screen), &info, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(win("create the capture bitmap"))?;
            let old = SelectObject(mem, HGDIOBJ(bitmap.0));
            let copied = BitBlt(
                mem,
                0,
                0,
                vs.width,
                vs.height,
                Some(screen),
                vs.x,
                vs.y,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            );
            let mut pixels = Vec::new();
            if copied.is_ok() && !bits.is_null() {
                pixels = std::slice::from_raw_parts(bits.cast::<u8>(), header.pixel_len()).to_vec();
                for px in pixels.as_chunks_mut::<4>().0 {
                    px[3] = 255;
                }
            }
            SelectObject(mem, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            copied.map_err(win("copy the screen"))?;
            Ok((header, pixels))
        })();
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        result
    }
}

fn mouse(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: i32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Injects input into this thread's desktop (the secure desktop).
fn inject(events: &[InputEvent]) {
    let vs = virtual_screen();
    let inputs: Vec<INPUT> = events
        .iter()
        .map(|e| match *e {
            InputEvent::MouseMove { x, y } => {
                let (ax, ay) = to_absolute(x, y, vs.width.max(1) as u32, vs.height.max(1) as u32);
                mouse(
                    MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                    ax,
                    ay,
                    0,
                )
            }
            InputEvent::MouseButton { button, down } => {
                let flags = match (button, down) {
                    (MouseButton::Left, true) => MOUSEEVENTF_LEFTDOWN,
                    (MouseButton::Left, false) => MOUSEEVENTF_LEFTUP,
                    (MouseButton::Right, true) => MOUSEEVENTF_RIGHTDOWN,
                    (MouseButton::Right, false) => MOUSEEVENTF_RIGHTUP,
                    (MouseButton::Middle, true) => MOUSEEVENTF_MIDDLEDOWN,
                    (MouseButton::Middle, false) => MOUSEEVENTF_MIDDLEUP,
                };
                mouse(flags, 0, 0, 0)
            }
            InputEvent::Wheel { delta, horizontal } => mouse(
                if horizontal {
                    MOUSEEVENTF_HWHEEL
                } else {
                    MOUSEEVENTF_WHEEL
                },
                0,
                0,
                delta,
            ),
            InputEvent::Key { vk, down } => {
                let mut flags = KEYBD_EVENT_FLAGS(0);
                if !down {
                    flags |= KEYEVENTF_KEYUP;
                }
                if is_extended_vk(vk) {
                    flags |= KEYEVENTF_EXTENDEDKEY;
                }
                // SAFETY: a pure table lookup.
                let scan = unsafe { MapVirtualKeyW(vk.into(), MAPVK_VK_TO_VSC) } as u16;
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(vk),
                            wScan: scan,
                            dwFlags: flags,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                }
            }
        })
        .collect();
    if !inputs.is_empty() {
        // SAFETY: a slice of initialised INPUTs and their size.
        unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Needs SYSTEM on the secure desktop: never run automatically.
    #[test]
    #[ignore = "needs SYSTEM in the console session on winsta0\\Winlogon; shows a banner and captures"]
    fn helper_runs_on_the_secure_desktop() {
        let mut session = 0;
        // SAFETY: valid out-pointer.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }.unwrap();
        let _ = run(session, std::process::id(), std::process::id());
    }

    #[test]
    #[ignore = "captures the real screen"]
    fn capture_returns_a_valid_frame() {
        let (header, pixels) = capture().unwrap();
        header.validate().unwrap();
        assert_eq!(pixels.len(), header.pixel_len());
    }
}
