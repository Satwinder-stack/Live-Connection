//! Connected desktop application shell.

// Being controlled (host side: capture, input, unattended access, the indicator) is Windows-only
// so far. Its code still compiles elsewhere but nothing calls it, so allow that off Windows
// rather than scatter cfgs that would have to come out again when hosting is ported.
#![cfg_attr(not(windows), allow(dead_code))]

mod commands;
mod elevate;
mod session;
mod state;
mod tailnet;
mod unattended;
mod updates;
mod notify;
mod secrets;
mod service;
mod tray;
mod windows;

use std::fs::OpenOptions;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use tauri::{Manager, RunEvent, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

use session::lan::Lan;
use state::AppState;

/// Command-line flag the autostart entry passes, so login starts the app hidden in the tray.
pub const MINIMIZED_FLAG: &str = "--minimized";
/// Flag the Connected Windows service passes to the instance it starts for unattended access.
/// That instance never checks for or installs updates.
pub const UNATTENDED_AGENT_FLAG: &str = "--unattended-agent";

pub fn is_unattended_agent() -> bool {
    std::env::args().any(|a| a == UNATTENDED_AGENT_FLAG)
}

pub fn run() {
    elevate::wait_for_previous();
    let app = tauri::Builder::default()
        // Must be registered first: a second launch focuses the running window instead.
        .plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
            windows::show_main(app);
        }))
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_autostart::init(MacosLauncher::LaunchAgent, Some(vec![MINIMIZED_FLAG])))
        .setup(|app| {
            if let Ok(log_dir) = app.path().app_log_dir() {
                init_logging(&log_dir);
            }
            let data_dir = app.path().app_data_dir()?;
            let version = app.package_info().version.to_string();
            let state = AppState::init(&data_dir, version)?;
            tracing::info!(device_id = %state.identity.id, data_dir = %data_dir.display(), "Connected started");
            notify::register(&data_dir);

            // The Windows "Run" entry is the source of truth for autostart: it can be
            // changed outside the app, so reconcile the stored setting on launch.
            if let Ok(enabled) = app.autolaunch().is_enabled() {
                state.reconcile_autostart(enabled);
            }

            app.manage(state);
            tray::create(app.handle())?;
            if is_unattended_agent() {
                tracing::info!("running as the unattended agent; update checks are off");
                app.manage(updates::Updates::default());
                service::run_agent_lease(app.handle().clone());
            } else {
                updates::start(app.handle());
            }

            // Network start-up failures must not stop the app from opening.
            let handle = app.handle().clone();
            match tauri::async_runtime::block_on(async { Lan::start(&handle) }) {
                Ok(lan) => app.state::<AppState>().set_lan(lan),
                Err(e) => tracing::error!("local network unavailable: {e}"),
            }

            let start_hidden = std::env::args().any(|a| a == MINIMIZED_FLAG);
            if !start_hidden {
                windows::show_main(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            let app = window.app_handle();
            match event {
                WindowEvent::CloseRequested { api, .. } => {
                    let Some(st) = app.try_state::<AppState>() else { return };
                    if window.label() == "main" && st.settings().minimize_to_tray {
                        api.prevent_close();
                        let _ = window.hide();
                    } else if window.label() == windows::INDICATOR && st.sessions.host_count() > 0 {
                        // The indicator must stay while someone is connected; use its Disconnect button.
                        api.prevent_close();
                    }
                }
                WindowEvent::Focused(focused) => {
                    if let (Some(id), Some(st)) =
                        (windows::session_id_from_label(window.label()), app.try_state::<AppState>())
                    {
                        st.sessions.set_window_focused(id, *focused);
                    }
                }
                WindowEvent::Destroyed => {
                    if let (Some(id), Some(st)) =
                        (windows::session_id_from_label(window.label()), app.try_state::<AppState>())
                    {
                        st.sessions.end(id, "Session window closed");
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_identity,
            commands::get_network_status,
            commands::get_tailnet_status,
            commands::get_app_info,
            commands::validate_remote_id,
            commands::list_devices,
            commands::add_device,
            commands::rename_device,
            commands::set_device_favorite,
            commands::remove_device,
            commands::list_history,
            commands::remove_history_entry,
            commands::clear_history,
            commands::get_settings,
            commands::update_settings,
            commands::connect_remote,
            commands::cancel_connect,
            commands::forget_device_key,
            commands::list_sessions,
            commands::get_session,
            commands::get_session_end_reason,
            commands::end_session,
            commands::focus_session,
            commands::attach_video,
            commands::request_keyframe,
            commands::send_input,
            commands::select_monitor,
            commands::set_audio_muted,
            commands::set_system_keys,
            commands::set_cmd_as_ctrl,
            commands::send_ctrl_alt_del,
            commands::get_host_permissions,
            commands::request_host_permission,
            commands::request_system_keys_permission,
            commands::send_files,
            commands::cancel_transfer,
            commands::set_quality,
            commands::get_unattended_status,
            commands::set_unattended_password,
            commands::clear_unattended_password,
            commands::set_unattended_enabled,
            commands::set_unattended_permissions,
            commands::revoke_trusted_device,
            updates::get_update_status,
            service::get_service_status,
            service::install_service,
            elevate::restart_as_admin,
            service::set_elevated_input,
            service::uninstall_service,
            updates::check_for_update,
            updates::install_update,
            commands::list_requests,
            commands::respond_request,
            commands::set_session_permissions,
        ])
        .build(tauri::generate_context!())
        .expect("error while building Connected");

    app.run(|app, event| {
        if let RunEvent::Exit = event {
            // Tell peers we are leaving instead of letting them time out.
            if let Some(st) = app.try_state::<AppState>() {
                st.sessions.end_all("Connected was closed");
                if let Some(lan) = st.lan() {
                    lan.endpoint.close(0u32.into(), b"quit");
                    tauri::async_runtime::block_on(async {
                        let _ = tokio::time::timeout(Duration::from_millis(500), lan.endpoint.wait_idle()).await;
                    });
                }
            }
        }
    });
}

/// Logs to `%LOCALAPPDATA%\<identifier>\logs\connected.log` (and stderr in dev builds).
/// Override verbosity with `RUST_LOG`, e.g. `RUST_LOG=debug`.
fn init_logging(log_dir: &Path) {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let file = std::fs::create_dir_all(log_dir)
        .ok()
        .and_then(|_| OpenOptions::new().create(true).append(true).open(log_dir.join("connected.log")).ok());
    let builder = tracing_subscriber::fmt().with_env_filter(filter).with_ansi(false);
    let _ = match file {
        Some(f) if !cfg!(debug_assertions) => builder.with_writer(Mutex::new(f)).try_init(),
        _ => builder.try_init(),
    };
}
