//! The service process (`connected-service.exe --service`, started by the SCM as LocalSystem).
//!
//! It keeps the Connected app running in the console user's session while unattended access is
//! on, relaunching it (rate-limited) when it exits or when the console session changes, and
//! serves the pipe. It logs to `%ProgramData%\Connected\service\logs\service.log`, never secrets.

use std::ffi::c_void;
use std::fs::OpenOptions;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{ERROR_CALL_NOT_IMPLEMENTED, NO_ERROR};
use windows::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SESSIONCHANGE, SERVICE_ACCEPT_SHUTDOWN,
    SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SESSIONCHANGE,
    SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_START_PENDING,
    SERVICE_STATUS, SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW,
};
use windows::core::{PCWSTR, PWSTR};

use super::agent::{
    AgentProcess, active_console_session, launch_as_console_user, launch_system_in_session,
    user_signed_in,
};
use super::desktop::probe_console_desktop;
use super::input_helper::{create_stop_event, process_image_and_session, signal_stop};
use super::pipe::{PipeServer, RequestHandler};
use super::sas;
use super::util::{Handle, wide, win};
use crate::ServiceError;
use crate::auth::{caller, request_allowed};
use crate::config::{
    AGENT_ARGS, AppChange, AppWatch, RelaunchPolicy, SERVICE_NAME, ServiceConfig, check_app_path,
    data_dir, log_path, sas_allowed,
};
use crate::input_helper::{StartDecision, start_check, start_decision};
use crate::protocol::{Request, Response, ServiceStatus};
use crate::secure_desktop::{
    HelperAction, ProbeResult, RemoteSessionLease, helper_action, should_probe,
};

// WTS_* session-change event codes (wParam of SERVICE_CONTROL_SESSIONCHANGE).
const WTS_CONSOLE_CONNECT: u32 = 1;
const WTS_SESSION_LOGON: u32 = 5;
const WTS_SESSION_LOGOFF: u32 = 6;
const WTS_SESSION_UNLOCK: u32 = 8;

#[repr(C)]
struct WtsSessionNotification {
    size: u32,
    session_id: u32,
}

enum Event {
    Stop,
    SessionChange { event: u32, session: u32 },
}

static EVENTS: OnceLock<Sender<Event>> = OnceLock::new();

/// Runs the service: hands this process to the SCM. Returns when the service has stopped.
///
/// # Errors
///
/// If the process was not started by the SCM (run `connected-service install` instead).
pub fn run_dispatcher() -> Result<(), ServiceError> {
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    // SAFETY: a NULL-terminated table whose strings outlive the call (it blocks until stop).
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.map_err(win(
        "connect to the Service Control Manager (`--service` is only for the SCM)",
    ))
}

unsafe extern "system" fn handler(
    control: u32,
    event_type: u32,
    event_data: *mut c_void,
    _ctx: *mut c_void,
) -> u32 {
    let Some(events) = EVENTS.get() else {
        return NO_ERROR.0;
    };
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            let _ = events.send(Event::Stop);
        }
        SERVICE_CONTROL_SESSIONCHANGE => {
            let session = if event_data.is_null() {
                u32::MAX
            } else {
                // SAFETY: for SESSIONCHANGE, event_data is a WTSSESSION_NOTIFICATION.
                unsafe { (*(event_data as *const WtsSessionNotification)).session_id }
            };
            let _ = events.send(Event::SessionChange {
                event: event_type,
                session,
            });
        }
        SERVICE_CONTROL_INTERROGATE => {}
        _ => return ERROR_CALL_NOT_IMPLEMENTED.0,
    }
    NO_ERROR.0
}

struct Reporter {
    handle: SERVICE_STATUS_HANDLE,
    checkpoint: u32,
}

impl Reporter {
    fn set(&mut self, state: SERVICE_STATUS_CURRENT_STATE, exit_code: u32) {
        let pending = state == SERVICE_START_PENDING || state == SERVICE_STOP_PENDING;
        self.checkpoint = if pending { self.checkpoint + 1 } else { 0 };
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: if state == SERVICE_RUNNING {
                SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN | SERVICE_ACCEPT_SESSIONCHANGE
            } else {
                0
            },
            dwWin32ExitCode: exit_code,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: self.checkpoint,
            dwWaitHint: if pending { 10_000 } else { 0 },
        };
        // SAFETY: a handle from RegisterServiceCtrlHandlerExW.
        let _ = unsafe { SetServiceStatus(self.handle, &status) };
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let (tx, rx) = mpsc::channel();
    let _ = EVENTS.set(tx);
    let name = wide(SERVICE_NAME);
    // SAFETY: the handler is a 'static function; no context.
    let Ok(handle) =
        (unsafe { RegisterServiceCtrlHandlerExW(PCWSTR(name.as_ptr()), Some(handler), None) })
    else {
        return;
    };
    let mut reporter = Reporter {
        handle,
        checkpoint: 0,
    };
    reporter.set(SERVICE_START_PENDING, 0);
    init_logging();
    tracing::info!("Connected service {} starting", env!("CARGO_PKG_VERSION"));

    let dir = data_dir();
    let config = match ServiceConfig::load(&dir) {
        Ok(c) => Some(c),
        Err(e) => {
            tracing::error!("cannot read the service config ({e}); unattended access stays off");
            None
        }
    };
    let state = Arc::new(Mutex::new(State {
        config,
        agent: None,
        lease: RemoteSessionLease::default(),
        helper: None,
        helper_agent: None,
        input_helper: None,
        input_stop: match create_stop_event() {
            Ok(e) => Some(e),
            Err(e) => {
                tracing::warn!("elevated input is unavailable: {e}");
                None
            }
        },
        input_relaunch: RelaunchPolicy::new(),
        app_watch: AppWatch::default(),
    }));
    let handler_state = state.clone();
    let on_request: RequestHandler =
        Arc::new(move |req, client_pid| handle_request(&handler_state, req, client_pid));
    let pipe = match PipeServer::start(on_request) {
        Ok(p) => Some(p),
        Err(e) => {
            tracing::error!("pipe server did not start: {e}");
            None
        }
    };
    reporter.set(SERVICE_RUNNING, 0);

    let mut relaunch = RelaunchPolicy::new();
    let mut helper_relaunch = RelaunchPolicy::new();
    loop {
        supervise(&state, &mut relaunch);
        supervise_helper(&state, &mut helper_relaunch);
        reap_input_helper(&state);
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Event::Stop) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Event::SessionChange { event, session }) => {
                let interesting = matches!(
                    event,
                    WTS_CONSOLE_CONNECT
                        | WTS_SESSION_LOGON
                        | WTS_SESSION_LOGOFF
                        | WTS_SESSION_UNLOCK
                );
                if interesting {
                    tracing::info!("session change {event} in session {session}");
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
        }
    }

    tracing::info!("Connected service stopping");
    reporter.set(SERVICE_STOP_PENDING, 0);
    if let Some(pipe) = pipe {
        pipe.stop();
    }
    // The helper also exits by itself when it sees the service process end.
    let (helper, input_helper, input_stop) = {
        let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
        (
            st.helper.take(),
            st.input_helper.take(),
            st.input_stop.take(),
        )
    };
    if let Some(helper) = helper {
        helper.terminate();
    }
    // The input helper is asked to stop, so it releases what it holds; killed only if stuck.
    if let Some(stop) = &input_stop {
        signal_stop(stop);
    }
    if let Some(run) = input_helper
        && run.process.wait(Duration::from_secs(2)).is_none()
    {
        tracing::warn!("the input helper did not stop by itself; ending it");
        run.process.terminate();
    }
    reporter.set(SERVICE_STOPPED, 0);
}

fn init_logging() {
    let path = log_path(&data_dir());
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = tracing_subscriber::fmt()
            .with_writer(Mutex::new(file))
            .with_ansi(false)
            .try_init();
    }
}

struct State {
    config: Option<ServiceConfig>,
    agent: Option<AgentProcess>,
    /// The app's "remote session in progress" lease.
    lease: RemoteSessionLease,
    /// The secure-desktop helper, while it runs.
    helper: Option<AgentProcess>,
    /// The agent PID the running helper admits.
    helper_agent: Option<u32>,
    /// The elevated-input helper, while it runs.
    input_helper: Option<InputHelperRun>,
    /// Set at stop so input helpers release their keys and exit ([`create_stop_event`]).
    input_stop: Option<Handle>,
    /// Limits how often an input helper may be started.
    input_relaunch: RelaunchPolicy,
    /// Whether the agent's app exists (logged once when it goes missing).
    app_watch: AppWatch,
}

/// A running elevated-input helper and the client it serves.
struct InputHelperRun {
    process: AgentProcess,
    client_pid: u32,
    /// SYNCHRONIZE handle on the client, so its PID cannot be reused while we trust it.
    client: Handle,
}

impl InputHelperRun {
    fn is_running(&self) -> bool {
        // SAFETY: a process handle we own; zero timeout.
        let client_alive =
            unsafe { windows::Win32::System::Threading::WaitForSingleObject(self.client.0, 0) }
                == windows::Win32::Foundation::WAIT_TIMEOUT;
        self.process.is_running() && client_alive
    }
}

impl State {
    fn wants_agent(&self) -> bool {
        self.config
            .as_ref()
            .is_some_and(|c| c.unattended_allowed && c.unattended_active)
    }

    /// The PID of the running agent. The service holds its process handle, so the PID cannot
    /// be reused while this returns it.
    fn agent_pid(&self) -> Option<u32> {
        self.agent
            .as_ref()
            .filter(|a| a.is_running())
            .map(|a| a.pid)
    }

    fn agent_running(&self) -> bool {
        self.agent.as_ref().is_some_and(AgentProcess::is_running)
    }
}

/// Keeps one agent running in the console session while unattended access is on.
fn supervise(state: &Mutex<State>, relaunch: &mut RelaunchPolicy) {
    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(agent) = &st.agent
        && let Some(code) = agent.exit_code()
    {
        tracing::info!("agent (pid {}) exited with code {code}", agent.pid);
        st.agent = None;
        // The lease belonged to that agent.
        st.lease = RemoteSessionLease::default();
    }
    if !st.wants_agent() {
        return;
    }
    let Some(session) = active_console_session() else {
        return;
    };
    if st
        .agent
        .as_ref()
        .is_some_and(|a| a.session == session && a.is_running())
    {
        return;
    }
    if !user_signed_in(session) {
        return;
    }
    let Some(app) = st.config.as_ref().map(|c| c.app_path.clone()) else {
        return;
    };
    // Checked on every tick (one file lookup every 2 s), before the relaunch policy, so a
    // missing app is logged once and does not use up relaunches. Nothing is uninstalled.
    let exists = app.is_file();
    match st.app_watch.observe(exists) {
        Some(AppChange::Missing) => tracing::warn!(
            "not starting the agent: {} does not exist (was Connected uninstalled?). \
             Waiting for it to come back; remove the service with `connected-service uninstall`.",
            app.display()
        ),
        Some(AppChange::Reappeared) => {
            tracing::info!("{} is back; starting the agent again", app.display())
        }
        None => {}
    }
    if !exists || !relaunch.try_launch(Instant::now()) {
        return;
    }
    // Checked after try_launch, so a bad path is logged at most a few times a minute.
    if let Err(message) = check_app_path(&app) {
        tracing::warn!("not starting the agent: {message}");
        return;
    }
    match launch_as_console_user(&app, AGENT_ARGS) {
        Ok(agent) => {
            tracing::info!("started the agent in session {session} (pid {})", agent.pid);
            st.agent = Some(agent);
            // A new agent starts without a lease; a helper bound to the old one is stopped
            // by supervise_helper.
            st.lease = RemoteSessionLease::default();
        }
        Err(e) => tracing::warn!("could not start the agent in session {session}: {e}"),
    }
}

/// Starts the secure-desktop helper while a remote session is active, unattended access is on
/// and the console's input desktop is Winlogon; stops it when any of that ends.
fn supervise_helper(state: &Mutex<State>, relaunch: &mut RelaunchPolicy) {
    let now = Instant::now();
    let session = active_console_session();
    let (remote, unattended, running, agent_pid) = {
        let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(helper) = &st.helper
            && let Some(code) = helper.exit_code()
        {
            tracing::info!(
                "secure-desktop helper (pid {}) exited with code {code}",
                helper.pid
            );
            st.helper = None;
        }
        // A helper in a session that is no longer the console's, or bound to an agent that is
        // no longer the current one, is stopped (and restarted for the new agent if needed).
        let agent_pid = st.agent_pid();
        if let Some(helper) = &st.helper
            && (Some(helper.session) != session || st.helper_agent != agent_pid)
        {
            tracing::info!("stopping the secure-desktop helper: the session or agent changed");
            helper.terminate();
            st.helper = None;
            st.helper_agent = None;
        }
        (
            st.lease.is_active(now) && agent_pid.is_some(),
            st.wants_agent(),
            st.helper.is_some(),
            agent_pid,
        )
    };
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    // Probing starts a short-lived process, so it runs without holding the state lock.
    let desktop = match session {
        Some(s) if should_probe(remote, unattended, running) => {
            match probe_console_desktop(&exe, s) {
                ProbeResult::Desktop(d) => Some(d),
                ProbeResult::Failed => None,
            }
        }
        _ => None,
    };
    match helper_action(remote, unattended, desktop, running) {
        HelperAction::Keep => {}
        HelperAction::Stop => {
            if let Some(helper) = state
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .helper
                .take()
            {
                tracing::info!("stopping the secure-desktop helper");
                helper.terminate();
                state.lock().unwrap_or_else(|p| p.into_inner()).helper_agent = None;
            }
        }
        HelperAction::Start => {
            let (Some(session), Some(agent_pid)) = (session, agent_pid) else {
                return;
            };
            if !relaunch.try_launch(now) {
                return;
            }
            let (s, pid, agent) = (
                session.to_string(),
                std::process::id().to_string(),
                agent_pid.to_string(),
            );
            match launch_system_in_session(
                &exe,
                &["--secure-desktop-helper", &s, &pid, &agent],
                session,
                r"winsta0\Winlogon",
            ) {
                Ok(helper) => {
                    tracing::info!(
                        "started the secure-desktop helper in session {session} (pid {})",
                        helper.pid
                    );
                    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
                    st.helper = Some(helper);
                    st.helper_agent = Some(agent_pid);
                }
                Err(e) => tracing::warn!("could not start the secure-desktop helper: {e}"),
            }
        }
    }
}

/// Forgets an input helper that has exited (it ends itself; see `input_helper::exit_reason`).
fn reap_input_helper(state: &Mutex<State>) {
    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(run) = &st.input_helper
        && let Some(code) = run.process.exit_code()
    {
        tracing::info!(
            "input helper (pid {}) exited with code {code}",
            run.process.pid
        );
        st.input_helper = None;
    }
}

/// [`Request::StartInputHelper`]: checks the caller, then starts a helper bound to it.
fn start_input_helper(st: &mut State, client_pid: Option<u32>) -> Response {
    let refuse = |message: String| {
        tracing::warn!("refused to start the input helper for {client_pid:?}: {message}");
        Response::Error { message }
    };
    let Some(pid) = client_pid else {
        return refuse("the caller's process is unknown".into());
    };
    let Some(config) = st.config.as_ref() else {
        return refuse("the service is not configured; reinstall it".into());
    };
    let console = active_console_session();
    let (image, session) = process_image_and_session(pid);
    if let Err(message) = start_check(
        config.allow_elevated_input,
        &config.app_path.to_string_lossy(),
        image.as_deref(),
        session,
        console,
    ) {
        return refuse(message);
    }
    // A helper whose client is gone ends by itself shortly; do not wait for that.
    if st.input_helper.as_ref().is_some_and(|r| !r.is_running())
        && let Some(run) = st.input_helper.take()
    {
        run.process.terminate();
    }
    match start_decision(st.input_helper.as_ref().map(|r| r.client_pid), pid) {
        StartDecision::AlreadyRunning => return Response::Ok,
        StartDecision::Busy => {
            return refuse("another Connected window is already using it".into());
        }
        StartDecision::Start => {}
    }
    if st.input_stop.is_none() {
        return refuse("elevated input is unavailable (see the service log)".into());
    }
    if !st.input_relaunch.try_launch(Instant::now()) {
        return refuse("started too often; try again in a few seconds".into());
    }
    // SAFETY: SYNCHRONIZE access only; checked above to be the installed app.
    let client = match unsafe {
        windows::Win32::System::Threading::OpenProcess(
            windows::Win32::System::Threading::PROCESS_SYNCHRONIZE,
            false,
            pid,
        )
    } {
        Ok(h) => Handle(h),
        Err(e) => return refuse(format!("cannot open the caller: {e}")),
    };
    let (Some(session), Ok(exe)) = (console, std::env::current_exe()) else {
        return refuse("no console session".into());
    };
    // Fixed arguments: nothing from the request reaches the command line but the caller's PID,
    // which the pipe reported and we just verified.
    let (s, service, client_arg) = (
        session.to_string(),
        std::process::id().to_string(),
        pid.to_string(),
    );
    match launch_system_in_session(
        &exe,
        &["--input-helper", &s, &service, &client_arg],
        session,
        r"winsta0\default",
    ) {
        Ok(process) => {
            tracing::info!(
                "started the input helper in session {session} (pid {}) for process {pid}",
                process.pid
            );
            st.input_helper = Some(InputHelperRun {
                process,
                client_pid: pid,
                client,
            });
            Response::Ok
        }
        Err(e) => refuse(format!("could not start the input helper: {e}")),
    }
}

fn handle_request(state: &Mutex<State>, req: Request, client_pid: Option<u32>) -> Response {
    let mut st = state.lock().unwrap_or_else(|p| p.into_inner());
    if !request_allowed(&req, caller(client_pid, st.agent_pid())) {
        tracing::warn!(
            "refused {req:?} from process {client_pid:?}: only the Connected app the service started may ask for this"
        );
        return Response::Error {
            message: "only the Connected app started by the service may make this request".into(),
        };
    }
    match req {
        Request::Status => Response::Status(ServiceStatus {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            unattended_allowed: st.config.as_ref().is_some_and(|c| c.unattended_allowed),
            unattended_active: st.wants_agent(),
            agent_running: st.agent_running(),
            console_session: active_console_session(),
            software_sas_allowed: sas_allowed(sas::policy_value()),
            secure_desktop_helper_running: st.helper.as_ref().is_some_and(AgentProcess::is_running),
            elevated_input_allowed: st.config.as_ref().is_some_and(|c| c.allow_elevated_input),
            input_helper_running: st
                .input_helper
                .as_ref()
                .is_some_and(InputHelperRun::is_running),
        }),
        Request::StartInputHelper => start_input_helper(&mut st, client_pid),
        Request::RemoteSession { active } => {
            let now = Instant::now();
            if st.lease.is_active(now) != active {
                tracing::info!(
                    "remote session {}",
                    if active { "started" } else { "ended" }
                );
            }
            st.lease.set(active, now);
            Response::Ok
        }
        Request::SendSas => match sas::send_sas() {
            Ok(()) => {
                tracing::info!("sent Ctrl+Alt+Del");
                Response::Ok
            }
            Err(e) => Response::Error {
                message: e.to_string(),
            },
        },
        Request::EnableUnattended { enabled } => {
            let Some(config) = st.config.as_mut() else {
                return Response::Error {
                    message: "the service is not configured; reinstall it".into(),
                };
            };
            if enabled && !config.unattended_allowed {
                return Response::Error {
                    message: "an administrator must allow unattended access first (`connected-service unattended on`)"
                        .into(),
                };
            }
            config.unattended_active = enabled;
            if let Err(e) = config.save(&data_dir()) {
                tracing::warn!("could not save the config: {e}");
            }
            tracing::info!(
                "unattended access turned {} from the app",
                if enabled { "on" } else { "off" }
            );
            Response::Ok
        }
    }
}
