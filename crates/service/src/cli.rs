//! Command-line parsing for `connected-service.exe` (pure).

use std::path::PathBuf;

/// What the executable was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `install --app <path> [--unattended] [--allow-software-sas] [--allow-elevated-input]`
    /// (elevated).
    Install {
        /// The Connected app to launch in the user's session.
        app: PathBuf,
        /// Turn unattended access on now (start type AUTO, service started).
        unattended: bool,
        /// Set the `SoftwareSASGeneration` policy so the service can send Ctrl+Alt+Del.
        allow_software_sas: bool,
        /// Allow remote input into administrator windows ([`crate::input_helper`]).
        allow_elevated_input: bool,
    },
    /// `uninstall` (elevated): removes the service, its data folder and any policy it set.
    Uninstall,
    /// `status`: prints what is installed and running. No elevation needed.
    Status,
    /// `unattended on|off` (elevated): allows or forbids unattended access.
    SetUnattended(bool),
    /// `elevated-input on|off` (elevated): allows or forbids remote input into administrator
    /// windows.
    SetElevatedInput(bool),
    /// `--service`: run under the Service Control Manager. Only the SCM uses this.
    RunService,
    /// `--secure-desktop-helper <session> <service-pid> <agent-pid>`: the helper on the secure
    /// desktop. Only the agent (`agent-pid`) may use its pipe.
    /// Only the service starts it (as SYSTEM, in the console session, on `winsta0\Winlogon`).
    SecureDesktopHelper {
        /// Console session it serves.
        session: u32,
        /// The service's process; the helper exits when it does.
        service_pid: u32,
        /// The agent (the Connected app the service launched): the only allowed client.
        agent_pid: u32,
    },
    /// `--input-helper <session> <service-pid> <client-pid>`: injects the app's input with
    /// SYSTEM rights, so it reaches administrator windows. Only `client-pid` may use its pipe.
    /// Only the service starts it (as SYSTEM, in the console session, on `winsta0\default`).
    InputHelper {
        /// Console session it serves.
        session: u32,
        /// The service's process; the helper exits when it does.
        service_pid: u32,
        /// The verified Connected app that asked for it: the only allowed client.
        client_pid: u32,
    },
    /// `--desktop-probe`: exits with a code naming the input desktop. Only the service uses it.
    DesktopProbe,
    /// `help`, `--help`, `-h` or no arguments.
    Help,
}

/// Usage text.
pub const USAGE: &str = "\
Connected Unattended Access service

Usage (from an elevated Command Prompt or PowerShell, except `status`):
  connected-service install --app <path-to-Connected.exe> [--unattended]
                    [--allow-software-sas] [--allow-elevated-input]
      Registers the \"Connected Unattended Access\" Windows service (manual start).
      --unattended            also turn unattended access on (start with Windows)
      --allow-software-sas    let the service send Ctrl+Alt+Del (sets the
                              SoftwareSASGeneration policy; uninstall reverts it)
      --allow-elevated-input  let remote mouse and keyboard reach administrator
                              windows (e.g. Device Manager) during a session
  connected-service unattended on|off
      Allows or forbids unattended access (start type automatic or manual).
  connected-service elevated-input on|off
      Allows or forbids remote input into administrator windows.
  connected-service status
      Shows whether the service is installed and running.
  connected-service uninstall
      Stops and removes the service, %ProgramData%\\Connected\\service and any
      policy it set.

Nothing is installed, enabled or elevated automatically.";

/// Parses the arguments after the program name.
///
/// # Errors
///
/// A message suitable for printing above [`USAGE`].
pub fn parse<S: AsRef<str>>(args: &[S]) -> Result<Command, String> {
    let args: Vec<&str> = args.iter().map(AsRef::as_ref).collect();
    let Some((&first, rest)) = args.split_first() else {
        return Ok(Command::Help);
    };
    match first {
        "help" | "--help" | "-h" | "/?" => no_more(rest, Command::Help),
        "--service" => no_more(rest, Command::RunService),
        "--desktop-probe" => no_more(rest, Command::DesktopProbe),
        "--secure-desktop-helper" => match rest {
            [session, pid, agent] => Ok(Command::SecureDesktopHelper {
                session: session
                    .parse()
                    .map_err(|_| format!("invalid session `{session}`"))?,
                service_pid: pid
                    .parse()
                    .map_err(|_| format!("invalid process id `{pid}`"))?,
                agent_pid: agent
                    .parse()
                    .map_err(|_| format!("invalid process id `{agent}`"))?,
            }),
            _ => {
                Err("expected `--secure-desktop-helper <session> <service-pid> <agent-pid>`".into())
            }
        },
        "--input-helper" => match rest {
            [session, pid, client] => Ok(Command::InputHelper {
                session: session
                    .parse()
                    .map_err(|_| format!("invalid session `{session}`"))?,
                service_pid: pid
                    .parse()
                    .map_err(|_| format!("invalid process id `{pid}`"))?,
                client_pid: client
                    .parse()
                    .map_err(|_| format!("invalid process id `{client}`"))?,
            }),
            _ => Err("expected `--input-helper <session> <service-pid> <client-pid>`".into()),
        },
        "status" => no_more(rest, Command::Status),
        "uninstall" => no_more(rest, Command::Uninstall),
        "unattended" => match rest {
            ["on"] => Ok(Command::SetUnattended(true)),
            ["off"] => Ok(Command::SetUnattended(false)),
            _ => Err("expected `unattended on` or `unattended off`".into()),
        },
        "elevated-input" => match rest {
            ["on"] => Ok(Command::SetElevatedInput(true)),
            ["off"] => Ok(Command::SetElevatedInput(false)),
            _ => Err("expected `elevated-input on` or `elevated-input off`".into()),
        },
        "install" => parse_install(rest),
        other => Err(format!("unknown command `{other}`")),
    }
}

fn no_more(rest: &[&str], cmd: Command) -> Result<Command, String> {
    match rest.first() {
        None => Ok(cmd),
        Some(extra) => Err(format!("unexpected argument `{extra}`")),
    }
}

fn parse_install(rest: &[&str]) -> Result<Command, String> {
    let (mut app, mut unattended, mut sas, mut elevated) = (None, false, false, false);
    let mut it = rest.iter();
    while let Some(&arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (arg, None),
        };
        match flag {
            "--app" => {
                if app.is_some() {
                    return Err("`--app` given twice".into());
                }
                let value = match inline {
                    Some(v) => v,
                    None => it.next().copied().ok_or("`--app` needs a path")?,
                };
                if value.is_empty() || value.starts_with("--") {
                    return Err("`--app` needs a path".into());
                }
                app = Some(PathBuf::from(value));
            }
            "--unattended" if inline.is_none() => set_once(&mut unattended, "--unattended")?,
            "--allow-software-sas" if inline.is_none() => {
                set_once(&mut sas, "--allow-software-sas")?
            }
            "--allow-elevated-input" if inline.is_none() => {
                set_once(&mut elevated, "--allow-elevated-input")?
            }
            _ => return Err(format!("unknown option `{arg}` for install")),
        }
    }
    let app = app.ok_or("install needs `--app <path-to-Connected.exe>`")?;
    Ok(Command::Install {
        app,
        unattended,
        allow_software_sas: sas,
        allow_elevated_input: elevated,
    })
}

fn set_once(flag: &mut bool, name: &str) -> Result<(), String> {
    if *flag {
        return Err(format!("`{name}` given twice"));
    }
    *flag = true;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simple_commands() {
        assert_eq!(parse::<&str>(&[]), Ok(Command::Help));
        assert_eq!(parse(&["--help"]), Ok(Command::Help));
        assert_eq!(parse(&["status"]), Ok(Command::Status));
        assert_eq!(parse(&["uninstall"]), Ok(Command::Uninstall));
        assert_eq!(parse(&["--service"]), Ok(Command::RunService));
        assert_eq!(
            parse(&["--secure-desktop-helper", "1", "4242", "77"]),
            Ok(Command::SecureDesktopHelper {
                session: 1,
                service_pid: 4242,
                agent_pid: 77
            })
        );
        assert_eq!(parse(&["--desktop-probe"]), Ok(Command::DesktopProbe));
        assert_eq!(
            parse(&["unattended", "on"]),
            Ok(Command::SetUnattended(true))
        );
        assert_eq!(
            parse(&["unattended", "off"]),
            Ok(Command::SetUnattended(false))
        );
    }

    #[test]
    fn install_with_spaces_and_flags() {
        let app = r"C:\Users\srjee\Downloads\anydesk alternative\target\release\opendesk.exe";
        assert_eq!(
            parse(&["install", "--app", app]),
            Ok(Command::Install {
                app: app.into(),
                unattended: false,
                allow_software_sas: false,
                allow_elevated_input: false
            })
        );
        assert_eq!(
            parse(&[
                "install",
                "--unattended",
                &format!("--app={app}"),
                "--allow-software-sas"
            ]),
            Ok(Command::Install {
                app: app.into(),
                unattended: true,
                allow_software_sas: true,
                allow_elevated_input: false
            })
        );
        assert_eq!(
            parse(&["install", "--app", app, "--allow-elevated-input"]),
            Ok(Command::Install {
                app: app.into(),
                unattended: false,
                allow_software_sas: false,
                allow_elevated_input: true
            })
        );
    }

    #[test]
    fn elevated_input_commands() {
        assert_eq!(
            parse(&["elevated-input", "on"]),
            Ok(Command::SetElevatedInput(true))
        );
        assert_eq!(
            parse(&["elevated-input", "off"]),
            Ok(Command::SetElevatedInput(false))
        );
        assert_eq!(
            parse(&["--input-helper", "1", "4242", "77"]),
            Ok(Command::InputHelper {
                session: 1,
                service_pid: 4242,
                client_pid: 77
            })
        );
        assert!(parse(&["elevated-input"]).is_err());
        assert!(parse(&["elevated-input", "yes"]).is_err());
        assert!(parse(&["elevated-input", "on", "now"]).is_err());
        assert!(parse(&["--input-helper", "1", "2"]).is_err());
        assert!(parse(&["--input-helper", "1", "2", "x"]).is_err());
        assert!(parse(&["--input-helper", "1", "2", "3", "4"]).is_err());
        assert!(parse(&["--input-helper", "1", "2", "C:\\x.exe"]).is_err());
        assert!(
            parse(&[
                "install",
                "--app",
                "a",
                "--allow-elevated-input",
                "--allow-elevated-input"
            ])
            .is_err()
        );
        assert!(parse(&["install", "--app", "a", "--allow-elevated-input=1"]).is_err());
    }

    #[test]
    fn rejects_bad_input() {
        assert!(parse(&["install"]).is_err(), "missing --app");
        assert!(parse(&["install", "--app"]).is_err());
        assert!(parse(&["install", "--app", "--unattended"]).is_err());
        assert!(parse(&["install", "--app", "a", "--app", "b"]).is_err());
        assert!(parse(&["install", "--app", "a", "--unattended", "--unattended"]).is_err());
        assert!(parse(&["install", "--app", "a", "--silent"]).is_err());
        assert!(parse(&["install", "--app", "a", "--unattended=yes"]).is_err());
        assert!(parse(&["unattended"]).is_err());
        assert!(parse(&["unattended", "maybe"]).is_err());
        assert!(parse(&["status", "now"]).is_err());
        assert!(parse(&["start"]).is_err());
        assert!(parse(&["--secure-desktop-helper"]).is_err());
        assert!(
            parse(&["--secure-desktop-helper", "1", "2"]).is_err(),
            "agent pid missing"
        );
        assert!(parse(&["--secure-desktop-helper", "x", "1", "2"]).is_err());
        assert!(parse(&["--secure-desktop-helper", "1", "-5", "2"]).is_err());
        assert!(parse(&["--secure-desktop-helper", "1", "2", "y"]).is_err());
        assert!(parse(&["--secure-desktop-helper", "1", "2", "3", "4"]).is_err());
        assert!(parse(&["--desktop-probe", "extra"]).is_err());
    }
}
