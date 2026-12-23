//! `\\.\pipe\opendesk-service`: the server (in the service) and the client (for the app).
//!
//! Security:
//! - The DACL ([`crate::sddl::pipe_sddl`]) admits only SYSTEM and the user signed in to the
//!   console; it is rebuilt when that user changes. Network clients are rejected
//!   (`PIPE_REJECT_REMOTE_CLIENTS` plus a deny ACE).
//! - The first instance is created with `FILE_FLAG_FIRST_PIPE_INSTANCE`, and a spare instance
//!   always exists while a client is served, so another process cannot take over the name.
//! - Each request is answered only if the client is in the active console session
//!   (`GetNamedPipeClientSessionId`).
//! - Each connection gets [`CONNECTION_TIMEOUT`] in total. The server uses overlapped I/O and
//!   cancels (`CancelIoEx`) whatever is still pending at the deadline, so a client that connects
//!   and stays silent cannot hold up the others.

use std::io::{self, Read, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, HLOCAL, INVALID_HANDLE_VALUE,
    LocalFree, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_FLAGS_AND_ATTRIBUTES,
    PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, GetNamedPipeClientProcessId,
    GetNamedPipeClientSessionId, NAMED_PIPE_MODE, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::PCWSTR;

use super::agent::console_user_sid;
use super::util::{Handle, wide, win};
use crate::ServiceError;
use crate::protocol::{ProtocolError, Request, Response, read_message, write_message};
use crate::sddl::pipe_sddl;

/// The pipe's path.
pub use crate::PIPE_PATH;

/// Time a client gets, in total, to send its request and read the answer.
pub const CONNECTION_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the idle server checks whether it should stop.
const STOP_POLL: Duration = Duration::from_millis(500);

/// Handles one request; the second argument is the client's process ID, if known (see
/// [`crate::auth`]).
pub type RequestHandler = Arc<dyn Fn(Request, Option<u32>) -> Response + Send + Sync>;

/// Sends one request to the service and returns its answer. Used by the Connected app.
///
/// # Errors
///
/// [`ServiceError::Refused`] if the service is not running; protocol errors.
pub fn request(req: &Request) -> Result<Response, ServiceError> {
    let mut pipe = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(PIPE_PATH)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                ServiceError::Refused("the Connected service is not running".into())
            } else {
                ServiceError::Io(e)
            }
        })?;
    write_message(&mut pipe, req)?;
    Ok(read_message(&mut pipe)?)
}

/// One pipe instance opened for overlapped I/O, with its event.
pub(crate) struct Instance {
    pub(crate) pipe: Handle,
    event: Handle,
}

/// Outcome of waiting for an overlapped operation.
enum Wait {
    Done(u32),
    TimedOut,
    Failed(windows::core::Error),
}

impl Instance {
    fn overlapped(&self) -> OVERLAPPED {
        OVERLAPPED {
            hEvent: self.event.0,
            ..Default::default()
        }
    }

    /// Waits for `ov` until `deadline` (or forever for `None`, polling `stop`); cancels it on
    /// timeout or stop and waits for the cancellation, so `ov` and its buffer are free again.
    fn finish(
        &self,
        ov: &OVERLAPPED,
        deadline: Option<Instant>,
        stop: Option<&AtomicBool>,
    ) -> Wait {
        loop {
            let slice = match deadline {
                Some(d) => d.saturating_duration_since(Instant::now()),
                None => STOP_POLL,
            };
            // SAFETY: an event handle we own.
            let waited = unsafe { WaitForSingleObject(self.event.0, slice.as_millis() as u32) };
            if waited == WAIT_OBJECT_0 {
                break;
            }
            let expired = deadline.is_some_and(|d| Instant::now() >= d);
            let stopping = stop.is_some_and(|s| s.load(Ordering::SeqCst));
            if expired || stopping {
                // SAFETY: cancels only this operation; then wait for it to complete.
                let _ = unsafe { CancelIoEx(self.pipe.0, Some(ov)) };
                let mut n = 0;
                // SAFETY: as above; bWait = true blocks until the cancellation lands.
                let _ = unsafe { GetOverlappedResult(self.pipe.0, ov, &mut n, true) };
                return Wait::TimedOut;
            }
        }
        let mut n = 0u32;
        // SAFETY: the operation has completed.
        match unsafe { GetOverlappedResult(self.pipe.0, ov, &mut n, false) } {
            Ok(()) => Wait::Done(n),
            Err(e) => Wait::Failed(e),
        }
    }

    /// Waits for a client, until `stop` is set. Returns false if stopped or failed.
    pub(crate) fn connect(&self, stop: &AtomicBool) -> bool {
        let ov = self.overlapped();
        // SAFETY: an overlapped pipe instance and an OVERLAPPED that outlives the operation
        // (finish() waits for completion or cancellation).
        match unsafe { ConnectNamedPipe(self.pipe.0, Some(&ov as *const _ as *mut _)) } {
            Ok(()) => true,
            Err(e) if e.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {
                matches!(self.finish(&ov, None, Some(stop)), Wait::Done(_))
            }
            Err(e) => {
                tracing::warn!("pipe connect failed: {e}");
                false
            }
        }
    }
}

/// Blocking `Read`/`Write` over an overlapped instance, with a shared deadline.
pub(crate) struct DeadlineIo<'a> {
    pub(crate) instance: &'a Instance,
    pub(crate) deadline: Instant,
}

impl DeadlineIo<'_> {
    fn run(
        &self,
        start: impl FnOnce(&OVERLAPPED) -> windows::core::Result<()>,
    ) -> io::Result<usize> {
        let ov = self.instance.overlapped();
        match start(&ov) {
            Ok(()) => {}
            Err(e) if e.code() == ERROR_IO_PENDING.to_hresult() => {}
            Err(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() => return Ok(0),
            Err(e) => return Err(io::Error::other(e)),
        }
        match self.instance.finish(&ov, Some(self.deadline), None) {
            Wait::Done(n) => Ok(n as usize),
            Wait::TimedOut => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "pipe client timed out",
            )),
            Wait::Failed(e) if e.code() == ERROR_BROKEN_PIPE.to_hresult() => Ok(0),
            Wait::Failed(e) => Err(io::Error::other(e)),
        }
    }
}

impl Read for DeadlineIo<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let pipe = self.instance.pipe.0;
        // SAFETY: `buf` and the OVERLAPPED outlive the operation: run() waits for it to
        // complete or be cancelled before returning.
        self.run(|ov| unsafe { ReadFile(pipe, Some(buf), None, Some(ov as *const _ as *mut _)) })
    }
}

impl Write for DeadlineIo<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let pipe = self.instance.pipe.0;
        // SAFETY: as in read().
        self.run(|ov| unsafe { WriteFile(pipe, Some(buf), None, Some(ov as *const _ as *mut _)) })
    }

    fn flush(&mut self) -> io::Result<()> {
        // FlushFileBuffers would block without a deadline; serve_client instead waits for the
        // client to close its end (see there).
        Ok(())
    }
}

/// Creates an overlapped pipe instance named `name` whose DACL admits SYSTEM and `user_sid`.
pub(crate) fn create_instance(
    name: &str,
    user_sid: Option<&str>,
    first: bool,
) -> Result<Instance, ServiceError> {
    let sddl = wide(&pipe_sddl(user_sid).map_err(ServiceError::Refused)?);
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
    .map_err(win("build the pipe security descriptor"))?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd.0,
        bInheritHandle: false.into(),
    };
    let mut open_mode = PIPE_ACCESS_DUPLEX.0 | FILE_FLAG_OVERLAPPED.0;
    if first {
        open_mode |= FILE_FLAG_FIRST_PIPE_INSTANCE.0;
    }
    let name = wide(name);
    // SAFETY: valid name and security attributes.
    let pipe = unsafe {
        CreateNamedPipeW(
            PCWSTR(name.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(open_mode),
            NAMED_PIPE_MODE(
                PIPE_TYPE_BYTE.0
                    | PIPE_READMODE_BYTE.0
                    | PIPE_WAIT.0
                    | PIPE_REJECT_REMOTE_CLIENTS.0,
            ),
            PIPE_UNLIMITED_INSTANCES,
            4096,
            4096,
            0,
            Some(&attrs),
        )
    };
    let error = windows::core::Error::from_thread();
    // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
    unsafe { LocalFree(Some(HLOCAL(sd.0))) };
    if pipe == INVALID_HANDLE_VALUE {
        return Err(win(
            "create the service pipe (is another process using its name?)",
        )(error));
    }
    let pipe = Handle(pipe);
    // SAFETY: an unnamed manual-reset event.
    let event = unsafe { CreateEventW(None, true, false, PCWSTR::null()) }
        .map_err(win("create a pipe event"))?;
    Ok(Instance {
        pipe,
        event: Handle(event),
    })
}

/// The running pipe server.
pub struct PipeServer {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl PipeServer {
    /// Starts serving requests with `handler` on a background thread.
    ///
    /// # Errors
    ///
    /// If the thread cannot start.
    pub fn start(handler: RequestHandler) -> Result<PipeServer, ServiceError> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = std::thread::Builder::new()
            .name("opendesk-service-pipe".into())
            .spawn(move || serve_forever(&flag, &handler))?;
        Ok(PipeServer {
            stop,
            thread: Some(thread),
        })
    }

    /// Stops the server and waits for its thread (at most about [`CONNECTION_TIMEOUT`]).
    pub fn stop(mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn serve_forever(stop: &AtomicBool, handler: &RequestHandler) {
    let mut sid: Option<String> = None;
    let mut spare: Option<Instance> = None;
    while !stop.load(Ordering::SeqCst) {
        let user = console_user_sid();
        if spare.is_none() || user != sid {
            spare = None; // Close the old instance so the new DACL takes effect.
            sid = user;
            match create_instance(PIPE_PATH, sid.as_deref(), true) {
                Ok(p) => spare = Some(p),
                Err(e) => {
                    tracing::warn!("{e}");
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }
            }
        }
        let instance = spare.take().expect("an instance exists");
        if !instance.connect(stop) {
            continue;
        }
        // Keep the name owned while this client is served.
        spare = create_instance(PIPE_PATH, sid.as_deref(), false).ok();
        serve_client(&instance, handler);
        // SAFETY: a connected instance we own.
        let _ = unsafe { DisconnectNamedPipe(instance.pipe.0) };
    }
}

fn serve_client(instance: &Instance, handler: &RequestHandler) {
    let mut io = DeadlineIo {
        instance,
        deadline: Instant::now() + CONNECTION_TIMEOUT,
    };
    let request: Result<Request, ProtocolError> = read_message(&mut io);
    if let Err(ProtocolError::Io(e)) = &request
        && e.kind() == io::ErrorKind::TimedOut
    {
        tracing::warn!("dropped a pipe client that sent nothing within {CONNECTION_TIMEOUT:?}");
        return;
    }
    let client_session = client_session(instance).unwrap_or(u32::MAX);
    // SAFETY: no preconditions.
    let session_ok = client_session == unsafe { WTSGetActiveConsoleSessionId() };
    let response = match request {
        Err(e) => Response::Error {
            message: format!("bad request: {e}"),
        },
        Ok(_) if !session_ok => {
            tracing::warn!(
                "refused a request from session {client_session}: not the active console session"
            );
            Response::Error {
                message: "requests are accepted only from the active console session".into(),
            }
        }
        Ok(req) => {
            tracing::info!("request: {req:?}");
            handler(req, client_process_id(instance))
        }
    };
    if let Err(e) = write_message(&mut io, &response) {
        tracing::debug!("could not answer the client: {e}");
        return;
    }
    // DisconnectNamedPipe discards unread data, so wait (within the deadline) for the client
    // to read the answer and close its end; the read then reports end of file.
    let mut byte = [0u8; 1];
    let _ = io.read(&mut byte);
}

/// The session of the client connected to `instance`.
pub(crate) fn client_session(instance: &Instance) -> Option<u32> {
    let mut session = u32::MAX;
    // SAFETY: a connected pipe; valid out-pointer.
    unsafe { GetNamedPipeClientSessionId(instance.pipe.0, &mut session) }.ok()?;
    Some(session)
}

/// The process ID of the client connected to `instance`.
pub(crate) fn client_process_id(instance: &Instance) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: a connected pipe; valid out-pointer.
    unsafe { GetNamedPipeClientProcessId(instance.pipe.0, &mut pid) }.ok()?;
    (pid != 0).then_some(pid)
}
