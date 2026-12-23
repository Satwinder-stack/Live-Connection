//! Launching the Connected app ("the agent") in the console user's session.
//!
//! The service runs as SYSTEM in session 0, which has no desktop the user can see. To capture
//! and control the user's desktop it starts the normal Connected app *as the signed-in user*,
//! in their session, on their visible desktop (`winsta0\default`): `WTSGetActiveConsoleSessionId`
//! → `WTSQueryUserToken` → `DuplicateTokenEx` (primary) → `CreateEnvironmentBlock` →
//! `CreateProcessAsUserW`. That app is not special: it shows the same window, tray icon and
//! on-screen indicator as when the user starts it, and it refuses to share the screen if the
//! indicator cannot be shown.
//!
//! When nobody is signed in (the logon screen after boot), `WTSQueryUserToken` fails and no
//! agent runs; see [`crate::secure_desktop`] for what that would take. When the user has locked
//! the PC, the token still exists, so the agent keeps running, but the lock screen is on the
//! secure desktop, which a user-level process cannot capture or control.

use std::path::Path;

use windows::Win32::Foundation::{HANDLE, WAIT_TIMEOUT};
use windows::Win32::Security::{
    DuplicateTokenEx, SecurityImpersonation, SetTokenInformation, TOKEN_ALL_ACCESS, TokenPrimary,
    TokenSessionId,
};
use windows::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSQueryUserToken};
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess,
    OpenProcessToken, PROCESS_INFORMATION, STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use super::util::{Handle, token_user_sid, wide, win};
use crate::ServiceError;
use crate::quote::command_line;

/// The session attached to the physical console, if any.
pub fn active_console_session() -> Option<u32> {
    // SAFETY: no preconditions.
    let session = unsafe { WTSGetActiveConsoleSessionId() };
    (session != u32::MAX).then_some(session)
}

/// The signed-in user's token for `session`. Needs SYSTEM (SeTcbPrivilege).
fn user_token(session: u32) -> Result<Handle, ServiceError> {
    let mut token = HANDLE::default();
    // SAFETY: valid out-pointer.
    unsafe { WTSQueryUserToken(session, &mut token) }.map_err(|_| ServiceError::NoUserSignedIn)?;
    Ok(Handle(token))
}

/// True if a user is signed in to `session` (even if the PC is locked).
pub fn user_signed_in(session: u32) -> bool {
    user_token(session).is_ok()
}

/// The SID of the user signed in to the console session.
pub fn console_user_sid() -> Option<String> {
    let token = user_token(active_console_session()?).ok()?;
    token_user_sid(token.0)
}

/// A running agent process.
pub struct AgentProcess {
    process: Handle,
    /// Process ID.
    pub pid: u32,
    /// Session it runs in.
    pub session: u32,
}

impl AgentProcess {
    /// True while the process has not exited.
    pub fn is_running(&self) -> bool {
        // SAFETY: a process handle we own; zero timeout.
        (unsafe { WaitForSingleObject(self.process.0, 0) }) == WAIT_TIMEOUT
    }

    /// Waits up to `timeout` for the process to exit; returns its exit code if it did.
    pub fn wait(&self, timeout: std::time::Duration) -> Option<u32> {
        // SAFETY: a process handle we own.
        let _ = unsafe {
            WaitForSingleObject(
                self.process.0,
                timeout.as_millis().min(u32::MAX as u128) as u32,
            )
        };
        self.exit_code()
    }

    /// Ends the process (used for the service's own helpers, never for the user's app).
    pub fn terminate(&self) {
        if self.is_running() {
            // SAFETY: a process handle we own.
            let _ = unsafe { TerminateProcess(self.process.0, 1) };
        }
    }

    /// The exit code, once it has exited.
    pub fn exit_code(&self) -> Option<u32> {
        if self.is_running() {
            return None;
        }
        let mut code = 0u32;
        // SAFETY: a process handle we own.
        unsafe { GetExitCodeProcess(self.process.0, &mut code) }.ok()?;
        Some(code)
    }
}

/// Starts `app args...` as the user signed in to the console session, on their desktop.
///
/// # Errors
///
/// [`ServiceError::NoConsoleSession`], [`ServiceError::NoUserSignedIn`], or
/// [`ServiceError::Windows`] if the process cannot be created.
pub fn launch_as_console_user(app: &Path, args: &[&str]) -> Result<AgentProcess, ServiceError> {
    let session = active_console_session().ok_or(ServiceError::NoConsoleSession)?;
    let user = user_token(session)?;
    let primary = duplicate_primary(user.0)?;
    spawn(&primary, app, args, session, r"winsta0\default", true)
}

/// Starts `exe args...` as SYSTEM in `session` (the service's own token with its session ID
/// changed), on `desktop` (e.g. `winsta0\Winlogon`). Only the service can do this: it needs
/// SeTcbPrivilege.
///
/// # Errors
///
/// [`ServiceError::Windows`] if the token or process cannot be created.
pub fn launch_system_in_session(
    exe: &Path,
    args: &[&str],
    session: u32,
    desktop: &str,
) -> Result<AgentProcess, ServiceError> {
    let mut own = HANDLE::default();
    // SAFETY: our own process pseudo-handle; valid out-pointer.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut own) }
        .map_err(win("open the service token"))?;
    let own = Handle(own);
    let primary = duplicate_primary(own.0)?;
    // SAFETY: a primary token we own; a u32 session ID as TokenSessionId expects.
    unsafe {
        SetTokenInformation(
            primary.0,
            TokenSessionId,
            (&session as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        )
    }
    .map_err(win("set the token's session"))?;
    spawn(&primary, exe, args, session, desktop, false)
}

fn duplicate_primary(token: HANDLE) -> Result<Handle, ServiceError> {
    let mut primary = HANDLE::default();
    // SAFETY: duplicating a token we hold into a primary token for CreateProcessAsUserW.
    unsafe {
        DuplicateTokenEx(
            token,
            TOKEN_ALL_ACCESS,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut primary,
        )
    }
    .map_err(win("duplicate a token"))?;
    Ok(Handle(primary))
}

fn spawn(
    token: &Handle,
    app: &Path,
    args: &[&str],
    session: u32,
    desktop: &str,
    user_environment: bool,
) -> Result<AgentProcess, ServiceError> {
    let mut env = std::ptr::null_mut();
    if user_environment {
        // SAFETY: valid out-pointer; destroyed below.
        unsafe { CreateEnvironmentBlock(&mut env, Some(token.0), false) }
            .map_err(win("create the user environment"))?;
    }
    let app_w = wide(&app.to_string_lossy());
    let mut cmd = wide(&command_line(app, args));
    let cwd = app.parent().map(|d| wide(&d.to_string_lossy()));
    let mut desktop = wide(desktop);
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        lpDesktop: PWSTR(desktop.as_mut_ptr()),
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: every pointer refers to a live, NUL-terminated buffer above; the environment
    // block (if any) is Unicode, as the flag says.
    let created = unsafe {
        CreateProcessAsUserW(
            Some(token.0),
            PCWSTR(app_w.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_UNICODE_ENVIRONMENT,
            (!env.is_null()).then_some(env as *const _),
            cwd.as_ref().map_or(PCWSTR::null(), |c| PCWSTR(c.as_ptr())),
            &startup,
            &mut info,
        )
    };
    if !env.is_null() {
        // SAFETY: created by CreateEnvironmentBlock above.
        let _ = unsafe { DestroyEnvironmentBlock(env) };
    }
    created.map_err(win(format!("start {}", app.display())))?;
    drop(Handle(info.hThread));
    Ok(AgentProcess {
        process: Handle(info.hProcess),
        pid: info.dwProcessId,
        session,
    })
}
