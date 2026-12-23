// Typed wrappers around the Rust commands in src-tauri/src/commands.rs.
// Keep these interfaces in sync with the Rust structs (serde camelCase).
import { Channel, invoke } from "@tauri-apps/api/core";

export interface IdentityInfo {
  deviceId: string;
  deviceIdFormatted: string;
  uuid: string;
  publicKeyFingerprint: string;
  createdAt: number;
}

export interface LanStatus {
  port: number;
  acceptingRequests: boolean;
  discoverable: boolean;
}

export interface NetworkStatus {
  lan: LanStatus | null;
}

export type TailnetState =
  | "running"
  | "stopped"
  | "needsLogin"
  | "needsApproval"
  | "starting"
  | "notInstalled"
  | "serviceDown"
  | "error";

export interface TailnetPeer {
  name: string;
  dnsName: string;
  ip: string | null;
  online: boolean;
  os: string;
}

export interface TailnetStatus {
  state: TailnetState;
  message: string | null;
  selfIp: string | null;
  peers: TailnetPeer[];
}

export interface AppInfo {
  version: string;
  dataDir: string;
  deviceName: string;
  /** "windows", "macos", … */
  platform: string;
  /** Whether this computer can be controlled on this OS. */
  canHost: boolean;
  /** Whether unattended access exists on this OS (Windows only so far). */
  canUnattended: boolean;
  /** Windows: this copy runs as administrator. */
  elevated: boolean;
}

export interface RemoteTargetCheck {
  kind: "device" | "address";
  value: string;
  formatted: string;
}

export interface SavedDevice {
  id: number;
  deviceId: string;
  deviceIdFormatted: string;
  name: string;
  favorite: boolean;
  trusted: boolean;
  createdAt: number;
  lastConnectedAt: number | null;
}

export interface HistoryEntry {
  id: number;
  deviceId: string;
  deviceIdFormatted: string;
  deviceName: string | null;
  direction: "outgoing" | "incoming";
  startedAt: number;
  endedAt: number | null;
  durationSecs: number | null;
  status: "active" | "ended" | "rejected" | "failed";
  bytesTransferred: number;
}

export type Theme = "dark" | "light" | "system";

export interface Settings {
  theme: Theme;
  startWithWindows: boolean;
  minimizeToTray: boolean;
  allowIncoming: boolean;
}

export interface Permissions {
  view: boolean;
  mouse: boolean;
  keyboard: boolean;
  /** Text copied on either computer is put on the other's clipboard. */
  clipboard: boolean;
  /** The host's sound (speakers, never the microphone) is streamed to the controller. */
  audio: boolean;
  /** The controller may send files; the host saves them in Downloads\\Connected, never opened. */
  files: boolean;
}

export type TransferState = "running" | "done" | "failed" | "cancelled";

/** A file transfer's progress (event "transfer-progress"). */
export interface TransferView {
  sessionId: number;
  transferId: number;
  direction: "outgoing" | "incoming";
  label: string;
  bytesDone: number;
  totalBytes: number;
  filesDone: number;
  totalFiles: number;
  state: TransferState;
  message: string | null;
  /** Incoming: where the files are saved. */
  folder: string | null;
}

/** Picture quality: speed (lower resolution and bitrate), balanced, or sharp (2× bitrate). */
export type Quality = "speed" | "balanced" | "sharp";

export interface SessionInfo {
  id: number;
  /** This device's role. */
  role: "host" | "controller";
  peerDeviceId: string;
  peerDeviceIdFormatted: string;
  peerName: string;
  peerFingerprint: string;
  address: string;
  startedAt: number;
  permissions: Permissions;
  /** The host's monitors (empty until the host has listed them). */
  monitors: MonitorDesc[];
  /** `MonitorDesc.id` of the monitor being shared. */
  monitor: string | null;
  /** Host side: started through unattended access (no one pressed Accept). */
  unattended: boolean;
  /** Controller side: the host's sound is muted on this computer. */
  audioMuted: boolean;
  /** Controller side: Win, Alt+Tab and similar shortcuts go to the other computer while the
   * session window is focused. */
  systemKeys: boolean;
  quality: Quality;
  /** Mac controlling a non-Mac: whether Cmd is sent as Ctrl. null when it doesn't apply. */
  cmdAsCtrl: boolean | null;
  /** macOS: Input Monitoring granted, so system shortcuts can be taken. Always true on Windows. */
  systemKeysPermission: boolean;
}

export interface MonitorDesc {
  id: string;
  name: string;
  width: number;
  height: number;
  primary: boolean;
}

export interface RequestInfo {
  id: number;
  deviceId: string;
  deviceIdFormatted: string;
  deviceName: string;
  savedName: string | null;
  fingerprint: string;
  address: string;
  keyStatus: "new" | "known" | "changed";
  expiresAt: number;
  /** Unattended access is on, so the device can be trusted from the dialog. */
  canTrust: boolean;
  /** Already trusted for unattended access. */
  trusted: boolean;
}

export interface UnattendedPermissions {
  mouse: boolean;
  keyboard: boolean;
  clipboard: boolean;
  audio: boolean;
  files: boolean;
}

export interface TrustedDeviceView {
  deviceId: string;
  deviceIdFormatted: string;
  label: string;
  fingerprint: string;
  addedAt: number;
}

export interface UnattendedStatus {
  enabled: boolean;
  passwordSet: boolean;
  permissions: UnattendedPermissions;
  trusted: TrustedDeviceView[];
}

export interface SessionStats {
  id: number;
  fps: number;
  kbps: number;
  rttMs: number;
}

export type MouseButtonName = "left" | "right" | "middle" | "back" | "forward";

export type InputEvent =
  | { kind: "mouseMove"; x: number; y: number }
  | { kind: "mouseButton"; button: MouseButtonName; down: boolean; x: number; y: number }
  | { kind: "wheel"; dx: number; dy: number }
  | { kind: "key"; code: string; down: boolean }
  | { kind: "releaseAll" };

export interface HostPermissions {
  /** macOS Screen Recording (always true on Windows). */
  screen: boolean;
  /** macOS Accessibility (always true on Windows). */
  input: boolean;
}

export interface ServiceView {
  /** Windows only. */
  supported: boolean;
  /** connected-service.exe is next to the app, so it can be installed from Settings. */
  installerFound: boolean;
  installed: boolean;
  state: string | null;
  startType: string | null;
  unattendedActive: boolean | null;
  thisIsAgent: boolean;
  /** "Allow control of administrator windows"; null while the service isn't running. */
  elevatedInputAllowed: boolean | null;
}

export interface UpdateStatus {
  /** False while the release key or endpoint are placeholders: hide all update UI. */
  configured: boolean;
  checking: boolean;
  available: string | null;
  notes: string | null;
  /** Download progress 0–100 while installing. */
  installing: number | null;
  lastChecked: number | null;
  error: string | null;
}

export const api = {
  getIdentity: () => invoke<IdentityInfo>("get_identity"),
  getNetworkStatus: () => invoke<NetworkStatus>("get_network_status"),
  getTailnetStatus: () => invoke<TailnetStatus>("get_tailnet_status"),
  getAppInfo: () => invoke<AppInfo>("get_app_info"),
  validateRemoteId: (input: string) => invoke<RemoteTargetCheck>("validate_remote_id", { input }),

  listDevices: () => invoke<SavedDevice[]>("list_devices"),
  addDevice: (deviceId: string, name: string, favorite: boolean) =>
    invoke<SavedDevice>("add_device", { deviceId, name, favorite }),
  renameDevice: (id: number, name: string) => invoke<SavedDevice>("rename_device", { id, name }),
  setDeviceFavorite: (id: number, favorite: boolean) =>
    invoke<SavedDevice>("set_device_favorite", { id, favorite }),
  removeDevice: (id: number) => invoke<void>("remove_device", { id }),

  listHistory: (limit?: number) => invoke<HistoryEntry[]>("list_history", { limit }),
  removeHistoryEntry: (id: number) => invoke<void>("remove_history_entry", { id }),
  clearHistory: () => invoke<number>("clear_history"),

  getSettings: () => invoke<Settings>("get_settings"),
  updateSettings: (settings: Settings) => invoke<Settings>("update_settings", { settings }),

  /** `password`: the other computer's unattended access password (optional). */
  connectRemote: (target: string, password?: string) =>
    invoke<SessionInfo>("connect_remote", { target, password: password || null }),
  getUnattendedStatus: () => invoke<UnattendedStatus>("get_unattended_status"),
  setUnattendedPassword: (password: string) => invoke<UnattendedStatus>("set_unattended_password", { password }),
  clearUnattendedPassword: () => invoke<UnattendedStatus>("clear_unattended_password"),
  setUnattendedEnabled: (enabled: boolean) => invoke<UnattendedStatus>("set_unattended_enabled", { enabled }),
  setUnattendedPermissions: (permissions: UnattendedPermissions) =>
    invoke<UnattendedStatus>("set_unattended_permissions", { permissions }),
  revokeTrustedDevice: (deviceId: string) => invoke<UnattendedStatus>("revoke_trusted_device", { deviceId }),
  getHostPermissions: () => invoke<HostPermissions>("get_host_permissions"),
  /** macOS: shows the system prompt. Only from a click. */
  requestHostPermission: (kind: "screen" | "input") => invoke<HostPermissions>("request_host_permission", { kind }),
  getServiceStatus: () => invoke<ServiceView>("get_service_status"),
  /** Windows asks for administrator approval; on success this copy quits and an elevated one starts. */
  restartAsAdmin: () => invoke<void>("restart_as_admin"),
  /** Shows the Windows administrator prompt; installs the service first if needed. */
  setElevatedInput: (on: boolean) => invoke<ServiceView>("set_elevated_input", { on }),
  /** Shows the Windows administrator prompt. */
  installService: () => invoke<ServiceView>("install_service"),
  uninstallService: () => invoke<ServiceView>("uninstall_service"),
  getUpdateStatus: () => invoke<UpdateStatus>("get_update_status"),
  checkForUpdate: () => invoke<UpdateStatus>("check_for_update"),
  /** Downloads, verifies and installs; Connected restarts. Refused while a session is active. */
  installUpdate: () => invoke<void>("install_update"),
  cancelConnect: () => invoke<void>("cancel_connect"),
  forgetDeviceKey: (deviceId: string) => invoke<void>("forget_device_key", { deviceId }),
  listSessions: () => invoke<SessionInfo[]>("list_sessions"),
  getSession: (id: number) => invoke<SessionInfo | null>("get_session", { id }),
  getSessionEndReason: (id: number) => invoke<string | null>("get_session_end_reason", { id }),
  endSession: (id: number) => invoke<void>("end_session", { id }),
  focusSession: (id: number) => invoke<void>("focus_session", { id }),
  attachVideo: (sessionId: number, onFrame: Channel<ArrayBuffer>) =>
    invoke<void>("attach_video", { sessionId, onFrame }),
  requestKeyframe: (sessionId: number) => invoke<void>("request_keyframe", { sessionId }),
  sendInput: (sessionId: number, event: InputEvent) => invoke<void>("send_input", { sessionId, event }),
  selectMonitor: (sessionId: number, monitorId: string) => invoke<void>("select_monitor", { sessionId, monitorId }),
  setAudioMuted: (sessionId: number, muted: boolean) =>
    invoke<SessionInfo>("set_audio_muted", { sessionId, muted }),
  setSystemKeys: (sessionId: number, on: boolean) => invoke<SessionInfo>("set_system_keys", { sessionId, on }),
  /** Unattended sessions only; the host's service presses it. */
  sendCtrlAltDel: (sessionId: number) => invoke<void>("send_ctrl_alt_del", { sessionId }),
  requestSystemKeysPermission: (sessionId: number) =>
    invoke<SessionInfo>("request_system_keys_permission", { sessionId }),
  setCmdAsCtrl: (sessionId: number, on: boolean) => invoke<SessionInfo>("set_cmd_as_ctrl", { sessionId, on }),
  /** Opens a file picker, then sends the chosen files. Null if the picker was closed. */
  sendFiles: (sessionId: number) => invoke<number | null>("send_files", { sessionId }),
  setQuality: (sessionId: number, quality: Quality) => invoke<SessionInfo>("set_quality", { sessionId, quality }),
  cancelTransfer: (sessionId: number, transferId: number) => invoke<void>("cancel_transfer", { sessionId, transferId }),
  listRequests: () => invoke<RequestInfo[]>("list_requests"),
  respondRequest: (id: number, accept: boolean, permissions?: Permissions, trust = false) =>
    invoke<void>("respond_request", { id, accept, permissions, trust }),
  setSessionPermissions: (id: number, permissions: Permissions) =>
    invoke<SessionInfo>("set_session_permissions", { id, permissions }),
};

/** Commands reject with a plain string; normalize anything else too. */
export function errorMessage(e: unknown): string {
  if (typeof e === "string") return e;
  if (e instanceof Error) return e.message;
  return String(e);
}
