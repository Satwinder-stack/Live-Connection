//! Service configuration, data folder, SAS-policy arithmetic and the agent relaunch policy.

use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// Internal service name (`sc query OpenDeskService`).
pub const SERVICE_NAME: &str = "OpenDeskService";
/// Name shown in services.msc.
pub const DISPLAY_NAME: &str = "Connected Unattended Access";
/// Description shown in services.msc.
pub const DESCRIPTION: &str = "Lets people you have authorised connect to this PC with Connected when no one is at it. \
It starts the Connected app in the signed-in user's session; the app always shows its on-screen indicator during a \
session. Installed, enabled and removed only by an administrator (connected-service install / unattended / uninstall).";
/// Arguments the agent (the Connected app) is started with.
pub const AGENT_ARGS: &[&str] = &["--minimized", "--unattended-agent"];

/// `%ProgramData%\Connected\service`: config, logs and the machine secret store. Its ACL admits
/// only SYSTEM and Administrators.
pub fn data_dir() -> PathBuf {
    let program_data = std::env::var_os("ProgramData")
        .map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
    program_data.join("Connected").join("service")
}

/// Log file inside [`data_dir`].
pub fn log_path(dir: &Path) -> PathBuf {
    dir.join("logs").join("service.log")
}

/// What `install` changed in the `SoftwareSASGeneration` policy, so `uninstall` can undo
/// exactly that.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SasPolicyChange {
    /// We did not touch it.
    #[default]
    Untouched,
    /// We set it; `previous` is the value before (`None`: the value did not exist).
    Set {
        /// Previous value.
        previous: Option<u32>,
    },
}

/// Persistent service settings (`config.json` in [`data_dir`]). Contains no secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceConfig {
    /// The Connected app to launch as the agent.
    pub app_path: PathBuf,
    /// An administrator allowed unattended access.
    pub unattended_allowed: bool,
    /// Unattended access is currently on (can be turned off from the app).
    pub unattended_active: bool,
    /// What install did to the SAS policy.
    #[serde(default)]
    pub sas_policy: SasPolicyChange,
    /// An administrator allowed the elevated-input helper ([`crate::input_helper`]), so remote
    /// input also reaches administrator windows. Off unless set by `install
    /// --allow-elevated-input` or `elevated-input on`.
    #[serde(default)]
    pub allow_elevated_input: bool,
}

impl ServiceConfig {
    const FILE: &'static str = "config.json";

    /// Reads the config from `dir`.
    ///
    /// # Errors
    ///
    /// I/O errors (including not found) or invalid JSON.
    pub fn load(dir: &Path) -> io::Result<Self> {
        let bytes = fs::read(dir.join(Self::FILE))?;
        serde_json::from_slice(&bytes).map_err(io::Error::other)
    }

    /// Writes the config to `dir` atomically (temporary file, then rename).
    ///
    /// # Errors
    ///
    /// I/O errors.
    pub fn save(&self, dir: &Path) -> io::Result<()> {
        let tmp = dir.join("config.json.tmp");
        fs::write(
            &tmp,
            serde_json::to_vec_pretty(self).map_err(io::Error::other)?,
        )?;
        fs::rename(&tmp, dir.join(Self::FILE))
    }
}

impl ServiceConfig {
    /// True if the service should start with Windows and keep running: unattended access is
    /// on, or elevated input is allowed (the app needs the service to start the input helper,
    /// also in attended sessions).
    pub fn should_run(&self) -> bool {
        (self.unattended_allowed && self.unattended_active) || self.allow_elevated_input
    }
}

/// `SoftwareSASGeneration` bit that lets services call `SendSAS`.
pub const SAS_SERVICES_BIT: u32 = 1;

/// The value to write so services may generate the SAS, or `None` if `current` already
/// allows it. Other bits (e.g. 2, Ease of Access) are kept.
pub fn sas_policy_to_set(current: Option<u32>) -> Option<u32> {
    let current = current.unwrap_or(0);
    (current & SAS_SERVICES_BIT == 0).then_some(current | SAS_SERVICES_BIT)
}

/// True if the policy value lets services send Ctrl+Alt+Del.
pub fn sas_allowed(value: Option<u32>) -> bool {
    value.is_some_and(|v| v & SAS_SERVICES_BIT != 0)
}

/// A change in whether the agent's app exists, worth one log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppChange {
    /// It was there (or not yet checked) and is gone now.
    Missing,
    /// It was missing and is back.
    Reappeared,
}

/// Remembers whether `config.app_path` exists, so a missing app (Connected uninstalled while
/// the service stayed) is logged once and not relaunched until it reappears. The service
/// checks on its regular tick; nothing is uninstalled automatically.
#[derive(Debug, Default)]
pub struct AppWatch {
    missing: bool,
}

impl AppWatch {
    /// Records whether the app exists now; returns the change, if any. Launch only if `exists`.
    pub fn observe(&mut self, exists: bool) -> Option<AppChange> {
        match (self.missing, exists) {
            (false, false) => {
                self.missing = true;
                Some(AppChange::Missing)
            }
            (true, true) => {
                self.missing = false;
                Some(AppChange::Reappeared)
            }
            _ => None,
        }
    }

    /// True while the app is known to be missing.
    pub fn is_missing(&self) -> bool {
        self.missing
    }
}

/// Limits how often the agent is relaunched, so a crashing app cannot spin.
///
/// A relaunch waits at least [`RelaunchPolicy::MIN_GAP`] after the last launch; after
/// [`RelaunchPolicy::MAX_BURST`] launches within [`RelaunchPolicy::WINDOW`], it waits until the
/// oldest of them leaves the window.
#[derive(Debug, Default)]
pub struct RelaunchPolicy {
    launches: VecDeque<Instant>,
}

impl RelaunchPolicy {
    /// Minimum time between launches.
    pub const MIN_GAP: Duration = Duration::from_secs(3);
    /// Window for the burst limit.
    pub const WINDOW: Duration = Duration::from_secs(60);
    /// Launches allowed per window.
    pub const MAX_BURST: usize = 5;

    /// A policy with no launches yet.
    pub fn new() -> Self {
        Self::default()
    }

    /// True if a launch is allowed at `now`; if so, records it.
    pub fn try_launch(&mut self, now: Instant) -> bool {
        while self
            .launches
            .front()
            .is_some_and(|&t| now.duration_since(t) >= Self::WINDOW)
        {
            self.launches.pop_front();
        }
        if self
            .launches
            .back()
            .is_some_and(|&t| now.duration_since(t) < Self::MIN_GAP)
            || self.launches.len() >= Self::MAX_BURST
        {
            return false;
        }
        self.launches.push_back(now);
        true
    }
}

/// SDDL for `%ProgramFiles%\Connected\Service`, where the service's exe lives: protected (no
/// inherited entries); SYSTEM and Administrators full control; Users read and execute only.
/// A LocalSystem service must never run from a folder its users can write to.
pub const PROGRAM_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;GRGX;;;BU)";

/// File name of the installed copy.
pub const INSTALLED_EXE_NAME: &str = "connected-service.exe";

/// `<Program Files>\Connected\Service`.
pub fn program_dir(program_files: &Path) -> PathBuf {
    program_files.join("Connected").join("Service")
}

/// The path install copies the exe to, and registers with the SCM.
pub fn installed_exe(program_files: &Path) -> PathBuf {
    program_dir(program_files).join(INSTALLED_EXE_NAME)
}

/// True if `path` is `dir` or inside it, comparing components case-insensitively (as Windows
/// does). Both paths should be absolute; `..` components are not resolved, so a path that
/// contains them is never considered inside.
pub fn is_within(path: &Path, dir: &Path) -> bool {
    use std::path::Component;
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return false;
    }
    let lower = |c: Component<'_>| c.as_os_str().to_string_lossy().to_lowercase();
    let mut p = path.components();
    dir.components()
        .all(|d| p.next().is_some_and(|c| lower(c) == lower(d)))
}

/// Checks the configured app path before the service starts it: it must be absolute.
///
/// # Errors
///
/// A message for the log.
pub fn check_app_path(path: &Path) -> Result<(), String> {
    if path.as_os_str().is_empty() || !path.is_absolute() {
        return Err(format!(
            "the configured app path {} is not absolute",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installed_exe_is_under_program_files_not_local_app_data() {
        let program_files = Path::new(r"C:\Program Files");
        let exe = installed_exe(program_files);
        assert_eq!(
            exe,
            Path::new(r"C:\Program Files\Connected\Service\connected-service.exe")
        );
        assert!(is_within(&exe, program_files));
        let local = Path::new(r"C:\Users\Some One\AppData\Local");
        let current = local.join("Connected").join("connected-service.exe");
        assert_ne!(exe, current);
        assert!(!is_within(&exe, local));
        assert!(is_within(&current, local));
    }

    #[test]
    fn is_within_compares_components_case_insensitively() {
        let pf = Path::new(r"C:\Program Files");
        assert!(is_within(
            Path::new(r"c:\program files\Connected\x.exe"),
            pf
        ));
        assert!(!is_within(Path::new(r"C:\Program Files (x86)\x.exe"), pf));
        assert!(!is_within(
            Path::new(r"C:\Program Files\..\Users\x.exe"),
            pf
        ));
        assert!(!is_within(Path::new(r"C:\Program"), pf));
    }

    #[test]
    fn program_dir_sddl_is_protected_and_users_cannot_write() {
        assert!(PROGRAM_DIR_SDDL.starts_with("D:P"));
        assert!(PROGRAM_DIR_SDDL.contains("(A;OICI;GRGX;;;BU)"));
        assert!(!PROGRAM_DIR_SDDL.contains("WD") && !PROGRAM_DIR_SDDL.contains("AU"));
    }

    #[test]
    fn app_path_must_be_absolute() {
        assert!(check_app_path(Path::new(r"C:\Apps\opendesk.exe")).is_ok());
        assert!(check_app_path(Path::new("opendesk.exe")).is_err());
        assert!(check_app_path(Path::new("")).is_err());
    }

    #[test]
    fn data_dir_is_under_program_data() {
        let d = data_dir();
        assert!(d.ends_with(Path::new("Connected").join("service")));
        assert!(log_path(&d).starts_with(&d));
    }

    #[test]
    fn sas_policy_arithmetic() {
        assert_eq!(sas_policy_to_set(None), Some(1));
        assert_eq!(sas_policy_to_set(Some(0)), Some(1));
        assert_eq!(sas_policy_to_set(Some(2)), Some(3), "keeps Ease of Access");
        assert_eq!(
            sas_policy_to_set(Some(1)),
            None,
            "already allowed: leave alone"
        );
        assert_eq!(sas_policy_to_set(Some(3)), None);
        assert!(!sas_allowed(None));
        assert!(!sas_allowed(Some(2)));
        assert!(sas_allowed(Some(3)));
    }

    #[test]
    fn config_round_trips_and_defaults_policy() {
        let dir =
            std::env::temp_dir().join(format!("opendesk-service-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let cfg = ServiceConfig {
            app_path: r"C:\Users\srjee\Downloads\anydesk alternative\opendesk.exe".into(),
            unattended_allowed: true,
            unattended_active: false,
            sas_policy: SasPolicyChange::Set { previous: Some(2) },
            allow_elevated_input: true,
        };
        cfg.save(&dir).unwrap();
        assert_eq!(ServiceConfig::load(&dir).unwrap(), cfg);
        // Older files without the field still load.
        fs::write(
            dir.join("config.json"),
            br#"{"app_path":"a","unattended_allowed":false,"unattended_active":false}"#,
        )
        .unwrap();
        let old = ServiceConfig::load(&dir).unwrap();
        assert_eq!(old.sas_policy, SasPolicyChange::Untouched);
        assert!(!old.allow_elevated_input, "elevated input defaults to off");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn service_runs_for_unattended_access_or_elevated_input() {
        let base = ServiceConfig {
            app_path: "a".into(),
            unattended_allowed: false,
            unattended_active: false,
            sas_policy: SasPolicyChange::Untouched,
            allow_elevated_input: false,
        };
        assert!(!base.should_run());
        assert!(
            ServiceConfig {
                allow_elevated_input: true,
                ..base.clone()
            }
            .should_run()
        );
        assert!(
            ServiceConfig {
                unattended_allowed: true,
                unattended_active: true,
                ..base.clone()
            }
            .should_run()
        );
        assert!(
            !ServiceConfig {
                unattended_allowed: true,
                ..base
            }
            .should_run(),
            "allowed but turned off from the app"
        );
    }

    #[test]
    fn a_missing_app_is_reported_once_and_its_return_too() {
        let mut w = AppWatch::default();
        assert_eq!(
            w.observe(true),
            None,
            "present from the start: nothing to say"
        );
        assert_eq!(w.observe(false), Some(AppChange::Missing));
        assert!(w.is_missing());
        for _ in 0..100 {
            assert_eq!(
                w.observe(false),
                None,
                "logged once, however long it stays missing"
            );
        }
        assert_eq!(w.observe(true), Some(AppChange::Reappeared));
        assert!(!w.is_missing());
        assert_eq!(w.observe(true), None);
        assert_eq!(
            w.observe(false),
            Some(AppChange::Missing),
            "a second removal is logged again"
        );
    }

    #[test]
    fn missing_from_the_start_is_reported() {
        let mut w = AppWatch::default();
        assert_eq!(w.observe(false), Some(AppChange::Missing));
        assert_eq!(w.observe(false), None);
    }

    #[test]
    fn a_missing_app_does_not_use_up_relaunches() {
        // The service checks the app before asking the relaunch policy, so the time it was
        // missing does not count against the burst limit once it is back.
        let t0 = Instant::now();
        let mut w = AppWatch::default();
        let mut p = RelaunchPolicy::new();
        let mut launches = 0;
        for i in 0..30u64 {
            let exists = i >= 20;
            w.observe(exists);
            if exists && p.try_launch(t0 + Duration::from_secs(2 * i)) {
                launches += 1;
            }
        }
        assert_eq!(
            launches, 5,
            "the whole burst is available after the app returns"
        );
    }

    #[test]
    fn relaunch_is_rate_limited() {
        let t0 = Instant::now();
        let mut p = RelaunchPolicy::new();
        assert!(p.try_launch(t0));
        assert!(!p.try_launch(t0 + Duration::from_secs(1)), "minimum gap");
        let mut t = t0;
        for _ in 1..RelaunchPolicy::MAX_BURST {
            t += Duration::from_secs(4);
            assert!(p.try_launch(t));
        }
        t += Duration::from_secs(4);
        assert!(!p.try_launch(t), "burst limit reached");
        // Once the first launch is a minute old, one more is allowed.
        assert!(p.try_launch(t0 + RelaunchPolicy::WINDOW + Duration::from_secs(1)));
    }
}
