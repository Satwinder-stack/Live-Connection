// Every app command is declared here so Tauri generates an `allow-<command>` permission for
// it. Declared commands are DENIED to any window whose capability does not grant them, so a
// compromised session or indicator webview cannot call, say, `respond_request`.
//
// Adding a command:
//   1. add it to `generate_handler!` in src/lib.rs,
//   2. add its name to COMMANDS below,
//   3. add `allow-<name-with-dashes>` to the window set(s) in permissions/windows.toml
//      that need it (usually only `main-window`).
// The build fails if a capability names a permission that does not exist, and a command
// missing from a set fails at runtime with "not allowed", so mistakes show up immediately.

const COMMANDS: &[&str] = &[
    "get_identity",
    "get_network_status",
    "get_tailnet_status",
    "get_app_info",
    "validate_remote_id",
    "list_devices",
    "add_device",
    "rename_device",
    "set_device_favorite",
    "remove_device",
    "list_history",
    "remove_history_entry",
    "clear_history",
    "get_settings",
    "update_settings",
    "connect_remote",
    "cancel_connect",
    "forget_device_key",
    "list_sessions",
    "get_session",
    "get_session_end_reason",
    "end_session",
    "focus_session",
    "attach_video",
    "request_keyframe",
    "send_input",
    "select_monitor",
    "set_audio_muted",
    "set_system_keys",
    "set_cmd_as_ctrl",
    "send_ctrl_alt_del",
    "get_host_permissions",
    "request_host_permission",
    "request_system_keys_permission",
    "send_files",
    "cancel_transfer",
    "set_quality",
    "get_unattended_status",
    "set_unattended_password",
    "clear_unattended_password",
    "set_unattended_enabled",
    "set_unattended_permissions",
    "revoke_trusted_device",
    "get_update_status",
    "check_for_update",
    "install_update",
    "get_service_status",
    "install_service",
    "restart_as_admin",
    "set_elevated_input",
    "uninstall_service",
    "list_requests",
    "respond_request",
    "set_session_permissions",
];

fn main() {
    let manifest = tauri_build::AppManifest::new().commands(COMMANDS);
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(manifest)).expect("failed to run tauri-build");
}
