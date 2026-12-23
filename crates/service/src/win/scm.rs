//! Install, uninstall, status and the unattended switch, through the Service Control Manager.
//!
//! Every changing operation needs an elevated prompt and is only ever run by an explicit CLI
//! command. Nothing here elevates itself or installs itself.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use opendesk_machinekey::{DEFAULT_SDDL, MachineSecretStore};
use windows::Win32::Foundation::{
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DOES_NOT_EXIST, ERROR_SERVICE_NOT_ACTIVE,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, ControlService, CreateServiceW, DeleteService,
    ENUM_SERVICE_TYPE, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW,
    QueryServiceStatusEx, SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO,
    SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DESCRIPTION, SERVICE_CONTROL_STOP,
    SERVICE_DEMAND_START, SERVICE_DESCRIPTIONW, SERVICE_DISABLED, SERVICE_ERROR,
    SERVICE_ERROR_NORMAL, SERVICE_NO_CHANGE, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS,
    SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_START_TYPE, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_PROCESS, SERVICE_STOP_PENDING, SERVICE_STOPPED,
    SERVICE_WIN32_OWN_PROCESS, StartServiceW,
};
use windows::core::{PCWSTR, PWSTR};

use super::deploy::{self, ProgramRemoval};
use super::sas;
use super::util::{Sc, is_elevated, wide, win};
use crate::ServiceError;
use crate::config::{
    DESCRIPTION, DISPLAY_NAME, SERVICE_NAME, SasPolicyChange, ServiceConfig, data_dir,
    sas_policy_to_set,
};
use crate::protocol::{Request, Response, ServiceStatus};
use crate::quote::command_line;

/// What `install` should do.
#[derive(Debug, Clone)]
pub struct InstallOptions {
    /// The Connected app to launch in the user's session.
    pub app: PathBuf,
    /// Allow unattended access now (start type Automatic, and start the service).
    pub unattended: bool,
    /// Let the service send Ctrl+Alt+Del (sets the `SoftwareSASGeneration` policy).
    pub allow_software_sas: bool,
    /// Allow the elevated-input helper ([`crate::input_helper`]).
    pub allow_elevated_input: bool,
}

/// The installed service, as `status` reports it.
#[derive(Debug, Clone, Default)]
pub struct InstallStatus {
    /// The service is registered.
    pub installed: bool,
    /// "running", "stopped", ...
    pub state: Option<&'static str>,
    /// "automatic", "manual" or "disabled".
    pub start_type: Option<&'static str>,
    /// The registered command line.
    pub command_line: Option<String>,
    /// The config file (readable only by administrators and SYSTEM).
    pub config: Option<ServiceConfig>,
    /// The `SoftwareSASGeneration` value.
    pub sas_policy: Option<u32>,
    /// The running service's own report over the pipe (only from the console session).
    pub live: Option<ServiceStatus>,
}

fn require_elevated() -> Result<(), ServiceError> {
    if is_elevated() {
        Ok(())
    } else {
        Err(ServiceError::NotElevated)
    }
}

fn open_scm(access: u32) -> Result<Sc, ServiceError> {
    // SAFETY: local machine, default database.
    let scm = unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }
        .map_err(win("open the Service Control Manager"))?;
    Ok(Sc(scm))
}

/// Opens our service, or `None` if it is not installed.
fn open_service(scm: &Sc, access: u32) -> Result<Option<Sc>, ServiceError> {
    let name = wide(SERVICE_NAME);
    // SAFETY: valid SCM handle and name.
    match unsafe { OpenServiceW(scm.0, PCWSTR(name.as_ptr()), access) } {
        Ok(h) => Ok(Some(Sc(h))),
        Err(e) if e.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(e) => Err(win("open the Connected service")(e)),
    }
}

fn query_state(service: &Sc) -> Result<SERVICE_STATUS_CURRENT_STATE, ServiceError> {
    let mut status = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0u32;
    // SAFETY: the byte view covers exactly `status`.
    let buf = unsafe {
        std::slice::from_raw_parts_mut(
            (&mut status as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
            std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
        )
    };
    // SAFETY: valid handle and buffer.
    unsafe { QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, Some(buf), &mut needed) }
        .map_err(win("query the service state"))?;
    Ok(status.dwCurrentState)
}

fn state_name(state: SERVICE_STATUS_CURRENT_STATE) -> &'static str {
    match state {
        SERVICE_RUNNING => "running",
        SERVICE_STOPPED => "stopped",
        SERVICE_START_PENDING => "starting",
        SERVICE_STOP_PENDING => "stopping",
        _ => "other",
    }
}

fn start(service: &Sc) -> Result<(), ServiceError> {
    // SAFETY: valid handle, no arguments.
    match unsafe { StartServiceW(service.0, None) } {
        Ok(()) => Ok(()),
        Err(e) if e.code() == ERROR_SERVICE_ALREADY_RUNNING.to_hresult() => Ok(()),
        Err(e) => Err(win("start the Connected service")(e)),
    }
}

/// Asks the service to stop and waits up to 30 s for it.
fn stop_and_wait(service: &Sc) -> Result<(), ServiceError> {
    let mut status = SERVICE_STATUS::default();
    // SAFETY: valid handle and out-pointer.
    match unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } {
        Ok(()) => {}
        Err(e) if e.code() == ERROR_SERVICE_NOT_ACTIVE.to_hresult() => return Ok(()),
        Err(e) => return Err(win("stop the Connected service")(e)),
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if query_state(service)? == SERVICE_STOPPED {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(ServiceError::Refused(
        "the Connected service did not stop within 30 seconds".into(),
    ))
}

fn set_start_type(service: &Sc, start_type: SERVICE_START_TYPE) -> Result<(), ServiceError> {
    // SAFETY: valid handle; only the start type changes.
    unsafe {
        ChangeServiceConfigW(
            service.0,
            ENUM_SERVICE_TYPE(SERVICE_NO_CHANGE),
            start_type,
            SERVICE_ERROR(SERVICE_NO_CHANGE),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
            PCWSTR::null(),
        )
    }
    .map_err(win("change the service start type"))
}

/// Checks that `app` is an absolute path to an existing .exe.
pub fn validate_app(app: &Path) -> Result<PathBuf, ServiceError> {
    if !app.is_absolute() {
        return Err(ServiceError::InvalidApp(format!(
            "{} is not an absolute path",
            app.display()
        )));
    }
    if !app
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("exe"))
    {
        return Err(ServiceError::InvalidApp(format!(
            "{} is not an .exe",
            app.display()
        )));
    }
    if !app.is_file() {
        return Err(ServiceError::InvalidApp(format!(
            "{} does not exist",
            app.display()
        )));
    }
    Ok(app.to_path_buf())
}

/// Registers the service. Needs an elevated prompt.
///
/// Creates `%ProgramData%\Connected\service` (SYSTEM + Administrators only) with the config and
/// the machine secret store; optionally sets the SAS policy (remembering the old value);
/// registers "Connected Unattended Access" as LocalSystem with start type Manual, or Automatic
/// and started now if `unattended`. If any step fails, the earlier steps are undone.
///
/// # Errors
///
/// [`ServiceError::NotElevated`], [`ServiceError::AlreadyInstalled`],
/// [`ServiceError::InvalidApp`], or the failing step's error.
pub fn install(options: &InstallOptions) -> Result<(), ServiceError> {
    require_elevated()?;
    let app = validate_app(&options.app)?;
    let scm = open_scm(SC_MANAGER_ALL_ACCESS)?;
    if open_service(&scm, SERVICE_QUERY_STATUS)?.is_some() {
        return Err(ServiceError::AlreadyInstalled);
    }
    let dir = data_dir();
    let undo_dir = !dir.exists();
    let mut sas_change = SasPolicyChange::Untouched;
    let mut deployed = false;
    let result = (|| -> Result<Sc, ServiceError> {
        // Never register a user-writable exe for LocalSystem: run from the locked-down copy.
        let exe = deploy::deploy_self()?;
        deployed = true;
        MachineSecretStore::open(&dir, Some(DEFAULT_SDDL))
            .map_err(|e| ServiceError::Secret(e.to_string()))?;
        std::fs::create_dir_all(dir.join("logs"))?;
        if options.allow_software_sas {
            let previous = sas::policy_value();
            if let Some(value) = sas_policy_to_set(previous) {
                sas::set_policy_value(Some(value))?;
                sas_change = SasPolicyChange::Set { previous };
            }
        }
        let config = ServiceConfig {
            app_path: app.clone(),
            unattended_allowed: options.unattended,
            unattended_active: options.unattended,
            sas_policy: sas_change,
            allow_elevated_input: options.allow_elevated_input,
        };
        config.save(&dir)?;

        let name = wide(SERVICE_NAME);
        let display = wide(DISPLAY_NAME);
        let binary = wide(&command_line(&exe, &["--service"]));
        let start_type = if config.should_run() {
            SERVICE_AUTO_START
        } else {
            SERVICE_DEMAND_START
        };
        // SAFETY: valid SCM handle and NUL-terminated strings; a null account means LocalSystem.
        let service = unsafe {
            CreateServiceW(
                scm.0,
                PCWSTR(name.as_ptr()),
                PCWSTR(display.as_ptr()),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                start_type,
                SERVICE_ERROR_NORMAL,
                PCWSTR(binary.as_ptr()),
                PCWSTR::null(),
                None,
                PCWSTR::null(),
                PCWSTR::null(),
                PCWSTR::null(),
            )
        }
        .map_err(win("register the Connected service"))?;
        let service = Sc(service);
        let mut description = wide(DESCRIPTION);
        let info = SERVICE_DESCRIPTIONW {
            lpDescription: PWSTR(description.as_mut_ptr()),
        };
        // SAFETY: `info` and its string outlive the call.
        let described = unsafe {
            ChangeServiceConfig2W(
                service.0,
                SERVICE_CONFIG_DESCRIPTION,
                Some((&info as *const SERVICE_DESCRIPTIONW).cast()),
            )
        };
        if let Err(e) = described {
            // SAFETY: we just created it.
            let _ = unsafe { DeleteService(service.0) };
            return Err(win("set the service description")(e));
        }
        Ok(service)
    })();

    match result {
        Ok(service) => {
            if options.unattended || options.allow_elevated_input {
                start(&service)?;
            }
            Ok(())
        }
        Err(e) => {
            if let SasPolicyChange::Set { previous } = sas_change {
                let _ = sas::set_policy_value(previous);
            }
            if undo_dir {
                let _ = std::fs::remove_dir_all(&dir);
            }
            if deployed {
                let _ = deploy::remove_deployed();
            }
            Err(e)
        }
    }
}

/// What `uninstall` did.
#[derive(Debug, Clone, Default)]
pub struct UninstallReport {
    /// The service was registered and has been removed.
    pub removed_service: bool,
    /// The SAS policy was restored to its value before install.
    pub restored_sas_policy: bool,
    /// The data folder was deleted.
    pub removed_data: bool,
    /// What happened to `%ProgramFiles%\Connected\Service`.
    pub program: ProgramRemoval,
}

/// Stops and removes the service, restores the SAS policy if install changed it, and deletes
/// `%ProgramData%\Connected\service`. Needs an elevated prompt. Safe to run again after a
/// partial uninstall.
///
/// # Errors
///
/// [`ServiceError::NotElevated`] or the failing step's error.
pub fn uninstall() -> Result<UninstallReport, ServiceError> {
    require_elevated()?;
    let mut report = UninstallReport::default();
    let scm = open_scm(SC_MANAGER_ALL_ACCESS)?;
    if let Some(service) = open_service(&scm, SERVICE_ALL_ACCESS)? {
        stop_and_wait(&service)?;
        // SAFETY: valid handle with DELETE access.
        unsafe { DeleteService(service.0) }.map_err(win("remove the Connected service"))?;
        report.removed_service = true;
    }
    // The service is stopped, so its exe is no longer in use (remove_deployed retries briefly).
    report.program = deploy::remove_deployed()?;
    let dir = data_dir();
    if let Ok(config) = ServiceConfig::load(&dir)
        && let SasPolicyChange::Set { previous } = config.sas_policy
    {
        sas::set_policy_value(previous)?;
        report.restored_sas_policy = true;
    }
    match std::fs::remove_dir_all(&dir) {
        Ok(()) => report.removed_data = true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    // Remove %ProgramData%\Connected too if nothing else is in it.
    if let Some(parent) = dir.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    Ok(report)
}

/// Reports the installation. Works without elevation (then `config` is `None`).
///
/// # Errors
///
/// If the SCM cannot be reached.
pub fn status() -> Result<InstallStatus, ServiceError> {
    let scm = open_scm(SC_MANAGER_CONNECT)?;
    let mut out = InstallStatus {
        sas_policy: sas::policy_value(),
        ..Default::default()
    };
    let Some(service) = open_service(&scm, SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG)? else {
        return Ok(out);
    };
    out.installed = true;
    out.state = query_state(&service).ok().map(state_name);

    let mut needed = 0u32;
    // SAFETY: size query.
    let _ = unsafe { QueryServiceConfigW(service.0, None, 0, &mut needed) };
    if needed > 0 {
        let mut buf = vec![0u64; (needed as usize).div_ceil(8)];
        let cfg = buf.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        // SAFETY: the buffer holds `needed` bytes, suitably aligned.
        if unsafe { QueryServiceConfigW(service.0, Some(cfg), needed, &mut needed) }.is_ok() {
            // SAFETY: filled by QueryServiceConfigW; strings point into `buf`.
            let cfg = unsafe { &*cfg };
            out.start_type = Some(match cfg.dwStartType {
                SERVICE_AUTO_START => "automatic",
                SERVICE_DEMAND_START => "manual",
                SERVICE_DISABLED => "disabled",
                _ => "other",
            });
            // SAFETY: a NUL-terminated string inside `buf`.
            out.command_line = unsafe { cfg.lpBinaryPathName.to_string() }.ok();
        }
    }
    out.config = ServiceConfig::load(&data_dir()).ok();
    if out.state == Some("running")
        && let Ok(Response::Status(live)) = super::pipe::request(&Request::Status)
    {
        out.live = Some(live);
    }
    Ok(out)
}

/// Allows (`true`) or withdraws (`false`) unattended access. Needs an elevated prompt.
///
/// On: start type Automatic, and the service is (re)started so it picks up the change. Off:
/// start type Manual, and the service is stopped, unless elevated input still needs it. The Connected app that is already open keeps
/// running (it is the user's app), but the service no longer relaunches it.
///
/// # Errors
///
/// [`ServiceError::NotElevated`], [`ServiceError::NotInstalled`], or the failing step's error.
pub fn set_unattended(enabled: bool) -> Result<(), ServiceError> {
    require_elevated()?;
    let scm = open_scm(SC_MANAGER_CONNECT)?;
    let service = open_service(&scm, SERVICE_ALL_ACCESS)?.ok_or(ServiceError::NotInstalled)?;
    let dir = data_dir();
    let mut config = ServiceConfig::load(&dir).map_err(|_| ServiceError::NotInstalled)?;
    config.unattended_allowed = enabled;
    config.unattended_active = enabled;
    config.save(&dir)?;
    restart_for(&service, &config)
}

/// Allows (`true`) or forbids (`false`) remote input into administrator windows (the
/// elevated-input helper). Needs an elevated prompt.
///
/// The service is restarted so it reads the change; a running helper ends with it. On: start
/// type Automatic. Off: Manual and stopped, unless unattended access still needs it.
///
/// # Errors
///
/// [`ServiceError::NotElevated`], [`ServiceError::NotInstalled`], or the failing step's error.
pub fn set_elevated_input(enabled: bool) -> Result<(), ServiceError> {
    require_elevated()?;
    let scm = open_scm(SC_MANAGER_CONNECT)?;
    let service = open_service(&scm, SERVICE_ALL_ACCESS)?.ok_or(ServiceError::NotInstalled)?;
    let dir = data_dir();
    let mut config = ServiceConfig::load(&dir).map_err(|_| ServiceError::NotInstalled)?;
    config.allow_elevated_input = enabled;
    config.save(&dir)?;
    restart_for(&service, &config)
}

/// Stops the service, then sets its start type and starts it again if `config` needs it.
fn restart_for(service: &Sc, config: &ServiceConfig) -> Result<(), ServiceError> {
    stop_and_wait(service)?;
    if config.should_run() {
        set_start_type(service, SERVICE_AUTO_START)?;
        start(service)
    } else {
        set_start_type(service, SERVICE_DEMAND_START)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_must_be_an_absolute_existing_exe() {
        assert!(matches!(
            validate_app(Path::new("opendesk.exe")),
            Err(ServiceError::InvalidApp(_))
        ));
        assert!(matches!(
            validate_app(Path::new(r"C:\Windows\win.ini")),
            Err(ServiceError::InvalidApp(_))
        ));
        assert!(matches!(
            validate_app(Path::new(r"C:\no such folder\opendesk.exe")),
            Err(ServiceError::InvalidApp(_))
        ));
        let exe = std::env::current_exe().unwrap();
        assert_eq!(validate_app(&exe).unwrap(), exe);
    }

    #[test]
    fn state_names() {
        assert_eq!(state_name(SERVICE_RUNNING), "running");
        assert_eq!(state_name(SERVICE_STOPPED), "stopped");
    }

    // The tests below change the system (they register a real service and may write the
    // SAS policy) and need an elevated prompt. They are never run automatically.

    #[test]
    #[ignore = "installs a real Windows service; needs admin"]
    fn install_status_uninstall_round_trip() {
        let app = std::env::current_exe().unwrap();
        install(&InstallOptions {
            app,
            unattended: false,
            allow_software_sas: false,
            allow_elevated_input: false,
        })
        .unwrap();
        let s = status().unwrap();
        assert!(s.installed);
        assert_eq!(s.start_type, Some("manual"));
        let report = uninstall().unwrap();
        assert!(report.removed_service && report.removed_data);
        assert!(!status().unwrap().installed);
        assert!(!data_dir().exists());
    }

    #[test]
    #[ignore = "writes the SoftwareSASGeneration policy; needs admin"]
    fn uninstall_restores_the_sas_policy() {
        let before = sas::policy_value();
        let app = std::env::current_exe().unwrap();
        install(&InstallOptions {
            app,
            unattended: false,
            allow_software_sas: true,
            allow_elevated_input: false,
        })
        .unwrap();
        assert!(crate::config::sas_allowed(sas::policy_value()));
        uninstall().unwrap();
        assert_eq!(sas::policy_value(), before);
    }
}
