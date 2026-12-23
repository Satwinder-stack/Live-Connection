//! `connected-service.exe`: the CLI (install, uninstall, status, unattended) and, with
//! `--service`, the service itself.

use std::process::ExitCode;

use opendesk_service::cli::{self, Command, USAGE};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match cli::parse(&args) {
        Ok(c) => c,
        Err(message) => {
            eprintln!("error: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    if command == Command::Help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    match run(command) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(not(windows))]
fn run(_command: Command) -> Result<(), opendesk_service::ServiceError> {
    Err(opendesk_service::ServiceError::Unsupported)
}

#[cfg(windows)]
fn run(command: Command) -> Result<(), opendesk_service::ServiceError> {
    use opendesk_service::config::{DISPLAY_NAME, data_dir};
    use opendesk_service::win::{scm, service};

    match command {
        Command::Install {
            app,
            unattended,
            allow_software_sas,
            allow_elevated_input,
        } => {
            scm::install(&scm::InstallOptions {
                app,
                unattended,
                allow_software_sas,
                allow_elevated_input,
            })?;
            println!("Installed \"{DISPLAY_NAME}\".");
            println!(
                "Program: {}",
                opendesk_service::win::deploy::service_exe()?.display()
            );
            println!("Data folder: {}", data_dir().display());
            if unattended {
                println!(
                    "Unattended access is ON: the service starts with Windows and is running now."
                );
            } else {
                println!(
                    "Unattended access is off. Turn it on with: connected-service unattended on"
                );
            }
            if allow_software_sas {
                println!("The service may send Ctrl+Alt+Del (SoftwareSASGeneration policy).");
            }
            if allow_elevated_input {
                println!(
                    "Remote input may reach administrator windows (the service starts with Windows)."
                );
            }
        }
        Command::Uninstall => {
            let report = scm::uninstall()?;
            println!(
                "{}",
                if report.removed_service {
                    "Removed the service."
                } else {
                    "The service was not installed."
                }
            );
            if report.restored_sas_policy {
                println!("Restored the SoftwareSASGeneration policy.");
            }
            match report.program {
                opendesk_service::win::deploy::ProgramRemoval::Removed => {
                    println!("Deleted the service program from Program Files.")
                }
                opendesk_service::win::deploy::ProgramRemoval::AtReboot => {
                    println!(
                        "The service program in Program Files is in use; Windows deletes it at the next restart."
                    )
                }
                opendesk_service::win::deploy::ProgramRemoval::NotPresent => {}
            }
            if report.removed_data {
                println!("Deleted {}.", data_dir().display());
            }
        }
        Command::Status => {
            let s = scm::status()?;
            if !s.installed {
                println!("{DISPLAY_NAME}: not installed");
                return Ok(());
            }
            println!("{DISPLAY_NAME}: installed");
            println!("  state:        {}", s.state.unwrap_or("unknown"));
            println!("  start type:   {}", s.start_type.unwrap_or("unknown"));
            if let Some(cmd) = &s.command_line {
                println!("  command line: {cmd}");
            }
            match &s.config {
                Some(c) => {
                    println!("  app:          {}", c.app_path.display());
                    println!(
                        "  unattended:   allowed={} active={}",
                        c.unattended_allowed, c.unattended_active
                    );
                    println!(
                        "  admin input:  {}",
                        if c.allow_elevated_input {
                            "allowed"
                        } else {
                            "off"
                        }
                    );
                }
                None => println!("  config:       (readable only from an elevated prompt)"),
            }
            println!(
                "  Ctrl+Alt+Del: {}",
                if opendesk_service::config::sas_allowed(s.sas_policy) {
                    "allowed"
                } else {
                    "not allowed"
                }
            );
            if let Some(live) = &s.live {
                println!(
                    "  live:         agent_running={} console_session={:?}",
                    live.agent_running, live.console_session
                );
            }
        }
        Command::SetUnattended(on) => {
            scm::set_unattended(on)?;
            println!(
                "Unattended access is {}.",
                if on {
                    "ON (service starts with Windows)"
                } else {
                    "off"
                }
            );
        }
        Command::SetElevatedInput(on) => {
            scm::set_elevated_input(on)?;
            println!(
                "Remote input into administrator windows is {}.",
                if on { "allowed" } else { "off" }
            );
        }
        Command::RunService => service::run_dispatcher()?,
        Command::SecureDesktopHelper {
            session,
            service_pid,
            agent_pid,
        } => {
            let reason =
                opendesk_service::win::secure_helper::run(session, service_pid, agent_pid)?;
            eprintln!("secure-desktop helper ended: {reason:?}");
        }
        Command::InputHelper {
            session,
            service_pid,
            client_pid,
        } => {
            let reason =
                opendesk_service::win::input_helper::run(session, service_pid, client_pid)?;
            eprintln!("input helper ended: {reason:?}");
        }
        Command::DesktopProbe => {
            std::process::exit(opendesk_service::win::desktop::run_probe().into())
        }
        Command::Help => println!("{USAGE}"),
    }
    Ok(())
}
