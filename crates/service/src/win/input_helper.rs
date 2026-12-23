//! `--input-helper <session> <service-pid> <client-pid>`: injects the Connected app's remote
//! input with SYSTEM rights, so it also reaches administrator windows. See
//! [`crate::input_helper`] for the design and the rules.
//!
//! Started only by the service, as SYSTEM in the console session, on `winsta0\default`, after
//! it checked the client ([`crate::input_helper::start_check`]). This file also holds the
//! app's side of the pipe ([`ClientPipe`]) and the service's stop event.

use std::fs::File;
use std::io::{self, Read};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opendesk_input::{InputSink, RawInput, SendInputSink};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, LocalFree, WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo, SE_KERNEL_OBJECT,
};
use windows::Win32::Security::{
    IsWellKnownSid, OWNER_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows::Win32::System::RemoteDesktop::{ProcessIdToSessionId, WTSGetActiveConsoleSessionId};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, OpenEventW, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW,
    SYNCHRONIZATION_SYNCHRONIZE, SetEvent, WaitForSingleObject,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
};
use windows::core::{PCWSTR, PWSTR};

use super::agent::console_user_sid;
use super::desktop::input_desktop;
use super::pipe::{DeadlineIo, Instance, client_process_id, client_session, create_instance};
use super::util::{Handle, wide, win};
use crate::ServiceError;
use crate::input_helper::{
    ClientMessage, ExitReason, HELLO_TIMEOUT, HelperMessage, HelperState, PROTOCOL_VERSION,
    Pressed, RateLimiter, START_WAIT, STOP_EVENT_SDDL, check_batch, exit_reason, hello_answer,
    pipe_path, stop_event_name,
};
use crate::protocol::{MAX_MESSAGE, Request, Response, decode, read_message, write_message};
use crate::secure_desktop::InputDesktop;

const TICK: Duration = Duration::from_millis(250);

/// Injection state, shared by the pipe thread and the exit path.
struct Injector {
    limiter: RateLimiter,
    pressed: Pressed,
    sink: SendInputSink,
    injected: u64,
    dropped: u64,
}

impl Injector {
    /// Injects into the input desktop if it is the user's normal desktop (this process's
    /// desktop); otherwise drops. Returns false if dropped.
    fn inject(&mut self, inputs: &[RawInput]) -> bool {
        let admitted = self.limiter.admit(inputs, Instant::now());
        self.dropped += (inputs.len() - admitted.len()) as u64;
        if admitted.is_empty() {
            return true;
        }
        if input_desktop() != Some(InputDesktop::Default) {
            // The secure desktop (UAC, lock screen) belongs to the secure-desktop helper.
            self.dropped += admitted.len() as u64;
            return false;
        }
        self.sink.send(&admitted);
        self.pressed.record(&admitted);
        self.injected += admitted.len() as u64;
        true
    }

    fn release_all(&mut self) {
        let releases = self.pressed.release_all();
        if !releases.is_empty() && input_desktop() == Some(InputDesktop::Default) {
            self.sink.send(&releases);
        }
    }
}

struct Shared {
    injector: Mutex<Injector>,
    connected: AtomicBool,
    connected_once: AtomicBool,
    dropped_batches: AtomicU64,
}

fn lock(shared: &Shared) -> std::sync::MutexGuard<'_, Injector> {
    shared.injector.lock().unwrap_or_else(|p| p.into_inner())
}

/// Runs the helper until one of the exit rules fires; releases everything it pressed first.
///
/// # Errors
///
/// [`ServiceError::Refused`] if it runs in the wrong session or was not started by the service
/// (no stop event); Windows errors opening the service or client process.
pub fn run(session: u32, service_pid: u32, client_pid: u32) -> Result<ExitReason, ServiceError> {
    let mut own_session = u32::MAX;
    // SAFETY: valid out-pointer.
    unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut own_session) }
        .map_err(win("read our session"))?;
    if own_session != session {
        return Err(ServiceError::Refused(format!(
            "input helper runs in session {own_session}, expected {session}"
        )));
    }
    // Physical pixels everywhere, whatever the monitors' scaling.
    // SAFETY: no pointers; failure (already set) is harmless.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: SYNCHRONIZE access only, to notice when the service exits.
    let service = Handle(
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, service_pid) }
            .map_err(win("open the service process"))?,
    );
    // Holding a handle keeps the client's PID from being reused while we trust it.
    // SAFETY: SYNCHRONIZE access only.
    let client = Handle(
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, client_pid) }
            .map_err(win("open the client process"))?,
    );
    let name = wide(&stop_event_name(service_pid));
    // SAFETY: a NUL-terminated name; SYNCHRONIZE access only.
    let stop = Handle(
        unsafe { OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, PCWSTR(name.as_ptr())) }.map_err(
            |_| ServiceError::Refused("the input helper is started by the service only".into()),
        )?,
    );

    let shared = Arc::new(Shared {
        injector: Mutex::new(Injector {
            limiter: RateLimiter::new(Instant::now()),
            pressed: Pressed::default(),
            sink: SendInputSink,
            injected: 0,
            dropped: 0,
        }),
        connected: AtomicBool::new(false),
        connected_once: AtomicBool::new(false),
        dropped_batches: AtomicU64::new(0),
    });
    let pipe_shared = shared.clone();
    std::thread::Builder::new()
        .name("opendesk-input-pipe".into())
        .spawn(move || serve(session, client_pid, &pipe_shared))?;

    let started = Instant::now();
    // SAFETY: handles we own; zero timeout.
    let alive = |h: &Handle| unsafe { WaitForSingleObject(h.0, 0) } == WAIT_TIMEOUT;
    let reason = loop {
        std::thread::sleep(TICK);
        // SAFETY: no preconditions.
        let console = unsafe { WTSGetActiveConsoleSessionId() };
        let state = HelperState {
            service_running: alive(&service) && alive(&stop),
            client_alive: alive(&client),
            same_session: console == session,
            connected_once: shared.connected_once.load(Ordering::SeqCst),
            connected: shared.connected.load(Ordering::SeqCst),
            since_start: started.elapsed(),
        };
        if let Some(reason) = exit_reason(state) {
            break reason;
        }
    };
    let mut injector = lock(&shared);
    injector.release_all();
    tracing::info!(
        "input helper ending ({reason:?}): injected {} inputs, dropped {} inputs and {} batches",
        injector.injected,
        injector.dropped,
        shared.dropped_batches.load(Ordering::SeqCst)
    );
    // The pipe thread ends with the process; it holds nothing that needs an orderly close.
    Ok(reason)
}

// ---- Pipe (helper side) ---------------------------------------------------------------------

fn serve(session: u32, client_pid: u32, shared: &Shared) {
    let name = pipe_path(session);
    let sid = console_user_sid();
    let never = AtomicBool::new(false);
    let mut spare = match create_instance(&name, sid.as_deref(), true) {
        Ok(i) => Some(i),
        Err(e) => {
            tracing::warn!("input helper pipe: {e}");
            return;
        }
    };
    loop {
        // The name is ours only while an instance exists; without one, stop serving.
        let Some(instance) = spare.take() else {
            return;
        };
        if !instance.connect(&never) {
            continue;
        }
        spare = create_instance(&name, sid.as_deref(), false).ok();
        let pid = client_process_id(&instance);
        if client_session(&instance) != Some(session) {
            tracing::warn!("input helper: refused a client from another session");
        } else if pid != Some(client_pid) {
            tracing::warn!("input helper: refused process {pid:?}; only {client_pid} may connect");
        } else {
            shared.connected.store(true, Ordering::SeqCst);
            shared.connected_once.store(true, Ordering::SeqCst);
            serve_client(&instance, shared);
            lock(shared).release_all();
            shared.connected.store(false, Ordering::SeqCst);
            // One connection per helper: the exit rule ends the process now.
            return;
        }
        // SAFETY: a connected instance we own.
        let _ = unsafe { windows::Win32::System::Pipes::DisconnectNamedPipe(instance.pipe.0) };
    }
}

/// Reads one length-prefixed message. The length may take as long as the client likes (it can
/// be silent for a whole session); the body must follow within the I/O timeout.
fn read_body(io: &mut DeadlineIo<'_>, wait: Duration) -> Option<Vec<u8>> {
    io.deadline = Instant::now() + wait;
    let mut len = [0u8; 4];
    io.read_exact(&mut len).ok()?;
    let len = u32::from_le_bytes(len) as usize;
    if len > MAX_MESSAGE {
        return None;
    }
    io.deadline = Instant::now() + crate::secure_desktop::IO_TIMEOUT;
    let mut body = vec![0u8; len];
    io.read_exact(&mut body).ok()?;
    Some(body)
}

fn serve_client(instance: &Instance, shared: &Shared) {
    let mut io = DeadlineIo {
        instance,
        deadline: Instant::now(),
    };
    let Some(body) = read_body(&mut io, HELLO_TIMEOUT) else {
        return;
    };
    let answer = match decode::<ClientMessage>(&body) {
        Ok(ClientMessage::Hello { v }) => hello_answer(v),
        _ => return,
    };
    io.deadline = Instant::now() + HELLO_TIMEOUT;
    if write_message(&mut io, &answer).is_err() || answer != HelperMessage::Ready {
        return;
    }
    // A session can be idle for hours; the exit rules, not a read timeout, end the helper.
    const IDLE_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
    while let Some(body) = read_body(&mut io, IDLE_WAIT) {
        match decode::<ClientMessage>(&body) {
            Ok(ClientMessage::Input { inputs }) => {
                if check_batch(&inputs).is_err() {
                    shared.dropped_batches.fetch_add(1, Ordering::Relaxed);
                    continue;
                }
                lock(shared).inject(&inputs);
            }
            Ok(ClientMessage::ReleaseAll) => lock(shared).release_all(),
            // A second hello or anything unknown: the client is confused; end the connection.
            Ok(ClientMessage::Hello { .. }) | Err(_) => return,
        }
    }
}

// ---- Stop event (service side) --------------------------------------------------------------

/// The service's stop event for its input helpers ([`stop_event_name`], SYSTEM-only DACL).
/// Refuses an event that already exists, so nobody else can hold it.
///
/// # Errors
///
/// Windows errors, or [`ServiceError::Refused`] if the name is taken.
pub(crate) fn create_stop_event() -> Result<Handle, ServiceError> {
    let sddl = wide(STOP_EVENT_SDDL);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: a NUL-terminated SDDL string; the descriptor is LocalFree'd below.
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            PCWSTR(sddl.as_ptr()),
            1,
            &mut sd,
            None,
        )
    }
    .map_err(win("build the stop event's security descriptor"))?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let name = wide(&stop_event_name(std::process::id()));
    // SAFETY: valid attributes and name; manual reset, initially not set.
    let created = unsafe { CreateEventW(Some(&attrs), true, false, PCWSTR(name.as_ptr())) };
    // SAFETY: no preconditions; read right after the call.
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
    unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    let event = Handle(created.map_err(win("create the input helper's stop event"))?);
    if existed {
        return Err(ServiceError::Refused(
            "the input helper's stop event already exists".into(),
        ));
    }
    Ok(event)
}

/// Sets the stop event: running helpers release their keys and exit.
pub(crate) fn signal_stop(event: &Handle) {
    // SAFETY: an event handle we own.
    let _ = unsafe { SetEvent(event.0) };
}

/// The full Win32 path of a process's image, and its session.
pub(crate) fn process_image_and_session(pid: u32) -> (Option<String>, Option<u32>) {
    let mut session = u32::MAX;
    // SAFETY: valid out-pointer.
    let session = unsafe { ProcessIdToSessionId(pid, &mut session) }
        .ok()
        .map(|()| session);
    // SAFETY: query access only; closed by Handle.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
    else {
        return (None, session);
    };
    let process = Handle(process);
    let mut buf = vec![0u16; 32_768];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer holds `len` UTF-16 units.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    let image = ok
        .ok()
        .map(|()| String::from_utf16_lossy(&buf[..len as usize]));
    (image, session)
}

// ---- Pipe (app side) ------------------------------------------------------------------------

/// The app's open connection to the helper.
pub struct ClientPipe {
    pipe: File,
}

fn denied(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message.into())
}

impl ClientPipe {
    /// See [`crate::input_helper::Client::connect`].
    pub fn connect() -> io::Result<ClientPipe> {
        match super::pipe::request(&Request::StartInputHelper) {
            Ok(Response::Ok) => {}
            Ok(Response::Error { message }) => return Err(denied(message)),
            Ok(other) => return Err(io::Error::other(format!("unexpected answer {other:?}"))),
            Err(ServiceError::Io(e)) => return Err(e),
            Err(e) => return Err(io::Error::other(e.to_string())),
        }
        let mut session = u32::MAX;
        // SAFETY: valid out-pointer.
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }
            .map_err(io::Error::other)?;
        let path = pipe_path(session);
        let deadline = Instant::now() + START_WAIT;
        let mut pipe = loop {
            match std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
            {
                Ok(p) => break p,
                Err(e) if Instant::now() >= deadline => {
                    return Err(io::Error::new(
                        e.kind(),
                        format!("the input helper did not start: {e}"),
                    ));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(50)),
            }
        };
        if !owned_by_system(&pipe) {
            return Err(denied(
                "the input helper's pipe is not owned by SYSTEM; not sending input to it",
            ));
        }
        write_message(
            &mut pipe,
            &ClientMessage::Hello {
                v: PROTOCOL_VERSION,
            },
        )
        .map_err(to_io)?;
        match read_message::<_, HelperMessage>(&mut pipe).map_err(to_io)? {
            HelperMessage::Ready => Ok(ClientPipe { pipe }),
            HelperMessage::Refused { reason } => {
                Err(denied(format!("the input helper refused: {reason}")))
            }
        }
    }

    /// Sends one message.
    pub fn write(&mut self, message: &ClientMessage) -> io::Result<()> {
        write_message(&mut self.pipe, message).map_err(to_io)
    }
}

fn to_io(e: crate::protocol::ProtocolError) -> io::Error {
    match e {
        crate::protocol::ProtocolError::Io(e) => e,
        other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
    }
}

/// True if the pipe's owner is SYSTEM or Administrators: something a medium-integrity process
/// (a squatter on the name) cannot create.
fn owned_by_system(pipe: &File) -> bool {
    use std::os::windows::io::AsRawHandle;
    let mut owner = PSID::default();
    let mut sd = PSECURITY_DESCRIPTOR::default();
    // SAFETY: an open handle with READ_CONTROL (GENERIC_READ); the descriptor is freed below
    // and `owner` points into it.
    let got = unsafe {
        GetSecurityInfo(
            HANDLE(pipe.as_raw_handle()),
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            Some(&mut owner),
            None,
            None,
            None,
            Some(&mut sd),
        )
    };
    let ok = got.is_ok()
        && !owner.0.is_null()
        // SAFETY: `owner` is a valid SID inside `sd`.
        && unsafe {
            IsWellKnownSid(owner, WinLocalSystemSid).as_bool()
                || IsWellKnownSid(owner, WinBuiltinAdministratorsSid).as_bool()
        };
    if !sd.0.is_null() {
        // SAFETY: allocated by GetSecurityInfo.
        unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    }
    ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_image_and_session_are_found() {
        let (image, session) = process_image_and_session(std::process::id());
        let image = image.unwrap();
        let exe = std::env::current_exe().unwrap();
        assert_eq!(
            crate::input_helper::normalize_path(&image),
            crate::input_helper::normalize_path(&exe.to_string_lossy())
        );
        assert!(session.is_some());
    }

    #[test]
    fn a_pipe_we_create_is_not_trusted() {
        // A medium-integrity process (this test) creating the helper's pipe name must not be
        // mistaken for the SYSTEM helper. Uses a name no real helper uses.
        let name = format!(r"\\.\pipe\opendesk-input-test-{}", std::process::id());
        let sid = own_sid();
        let _server = create_instance(&name, sid.as_deref(), true).unwrap();
        let client = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&name)
            .unwrap();
        if !super::super::is_elevated() {
            assert!(!owned_by_system(&client));
        }
    }

    fn own_sid() -> Option<String> {
        use windows::Win32::Security::TOKEN_QUERY;
        use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
        let mut token = HANDLE::default();
        // SAFETY: our own process pseudo-handle; valid out-pointer.
        unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) }.ok()?;
        let token = Handle(token);
        super::super::util::token_user_sid(token.0)
    }

    #[test]
    #[ignore = "needs SYSTEM in the console session; injects real input"]
    fn helper_runs() {
        let _ = run(0, std::process::id(), std::process::id());
    }
}
