//! Remote desktop sessions: registry shared by the host and controller sides.
//!
//! * [`lan`]        – the QUIC endpoint and LAN discovery responder.
//! * [`host`]       – incoming requests, approval, screen streaming, input injection.
//! * [`controller`] – outgoing connections, video forwarding to the session window, input.

pub mod audio;
pub mod clipboard;
pub mod controller;
pub mod files;
#[cfg(any(windows, target_os = "macos"))]
pub mod host;
/// Hosting (being controlled) needs screen capture and input injection, which exist on
/// Windows and macOS. Elsewhere the listener answers politely and refuses.
#[cfg(not(any(windows, target_os = "macos")))]
#[path = "host_unsupported.rs"]
pub mod host;
#[cfg(any(windows, target_os = "macos"))]
pub mod platform;
pub mod lan;
pub mod monitors;
pub mod syskeys;

use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use opendesk_proto::{Control, InputEvent, MonitorDesc, Permissions, Quality, Role};
use opendesk_transport::session::ControlReader;
use serde::Serialize;
use tauri::ipc::{Channel, InvokeResponseBody};
use tokio::sync::{Notify, mpsc, oneshot, watch};

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// An incoming request waiting for the local user's decision.
/// Payload of `session-ended` and `session-reconnecting`.
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SessionEnded {
    pub id: u64,
    pub reason: String,
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct RequestInfo {
    pub id: u64,
    pub device_id: String,
    pub device_id_formatted: String,
    pub device_name: String,
    /// Name the user gave this device in Devices, if saved.
    pub saved_name: Option<String>,
    pub fingerprint: String,
    pub address: String,
    /// `new` (never connected before), `known`, or `changed` (different key than last time!).
    pub key_status: &'static str,
    pub expires_at: i64,
    /// Unattended access is on, so the dialog may offer to trust this device.
    pub can_trust: bool,
    /// Already trusted for unattended access (with this key).
    pub trusted: bool,
}

pub enum Decision {
    /// `trust`: also trust this device for unattended access (owner's choice in the dialog).
    Accept { permissions: Permissions, trust: bool },
    Reject(String),
}

#[derive(Serialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    pub id: u64,
    /// This device's role: `host` (being controlled) or `controller`.
    pub role: Role,
    pub peer_device_id: String,
    pub peer_device_id_formatted: String,
    pub peer_name: String,
    pub peer_fingerprint: String,
    pub address: String,
    pub started_at: i64,
    pub permissions: Permissions,
    /// The host's monitors (empty until the host has listed them).
    pub monitors: Vec<MonitorDesc>,
    /// [`MonitorDesc::id`] of the monitor being shared.
    pub monitor: Option<String>,
    /// Controller side: the local user muted the host's sound.
    pub audio_muted: bool,
    /// Controller side: system shortcuts (Win, Alt+Tab…) go to the host while the session
    /// window is focused.
    pub system_keys: bool,
    /// Host side: started through unattended access (no one pressed Accept).
    pub unattended: bool,
    /// Picture quality asked of the host (controller side; the host shows the default).
    pub quality: Quality,
    /// Controller on a Mac, other computer not a Mac: whether Cmd is sent as Ctrl.
    /// `None` when it doesn't apply (the toolbar hides the switch).
    pub cmd_as_ctrl: Option<bool>,
    /// Whether system shortcuts can be taken at all (macOS: Input Monitoring granted;
    /// always true on Windows). When false the toolbar offers to ask, on click.
    pub system_keys_permission: bool,
}

/// One-shot "stop now, because …" signal, cheap to clone and await from many tasks.
#[derive(Clone)]
pub struct Shutdown(Arc<watch::Sender<Option<String>>>);

impl Shutdown {
    pub fn new() -> Self {
        Shutdown(Arc::new(watch::channel(None).0))
    }

    pub fn trigger(&self, reason: impl Into<String>) {
        let reason = reason.into();
        self.0.send_if_modified(|v| {
            if v.is_none() {
                *v = Some(reason);
                true
            } else {
                false
            }
        });
    }

    pub async fn wait(&self) -> String {
        let mut rx = self.0.subscribe();
        loop {
            if let Some(r) = rx.borrow_and_update().clone() {
                return r;
            }
            if rx.changed().await.is_err() {
                return String::new();
            }
        }
    }
}

pub type VideoSink = Arc<Mutex<Option<Channel<InvokeResponseBody>>>>;

pub enum SessionControl {
    Host { permissions: watch::Sender<Permissions> },
    /// `outbound` carries input and other controller → host messages to the sender task.
    Controller { outbound: mpsc::Sender<Control>, video: VideoSink, keyframe: Arc<Notify>, muted: Arc<AtomicBool>, keys: Arc<syskeys::SystemKeys>, conn: quinn::Connection },
}

struct Active {
    info: SessionInfo,
    shutdown: Shutdown,
    control: SessionControl,
}

#[derive(Default)]
struct Inner {
    next_id: u64,
    pending: HashMap<u64, (RequestInfo, IpAddr, oneshot::Sender<Decision>)>,
    active: HashMap<u64, Active>,
    outgoing: Option<Shutdown>,
    /// Why recent sessions ended, newest last: a session window that opens after its
    /// session already ended can still say why.
    ended: VecDeque<(u64, String)>,
}

const ENDED_KEPT: usize = 16;

#[derive(Default)]
pub struct Sessions {
    inner: Mutex<Inner>,
}

impl Sessions {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn next_id(&self) -> u64 {
        let mut i = self.lock();
        i.next_id += 1;
        i.next_id
    }

    // ---- incoming requests -------------------------------------------------

    /// Adds a request unless `max` are already waiting or one from `ip` is (checked and added
    /// under one lock, so parallel connections can't slip past the limit).
    pub fn add_pending(&self, info: RequestInfo, ip: IpAddr, respond: oneshot::Sender<Decision>, max: usize) -> bool {
        let mut i = self.lock();
        if i.pending.len() >= max || i.pending.values().any(|(_, a, _)| *a == ip) {
            return false;
        }
        i.pending.insert(info.id, (info, ip, respond));
        true
    }

    pub fn remove_pending(&self, id: u64) {
        self.lock().pending.remove(&id);
    }

    pub fn respond(&self, id: u64, decision: Decision) -> Result<(), String> {
        let (_, _, tx) = self.lock().pending.remove(&id).ok_or("This request is no longer waiting.")?;
        tx.send(decision).map_err(|_| "This request is no longer waiting.".to_string())
    }

    pub fn pending(&self) -> Vec<RequestInfo> {
        let mut v: Vec<_> = self.lock().pending.values().map(|(i, _, _)| i.clone()).collect();
        v.sort_by_key(|i| i.id);
        v
    }

    // ---- active sessions ---------------------------------------------------

    pub fn insert(&self, info: SessionInfo, shutdown: Shutdown, control: SessionControl) {
        self.lock().active.insert(info.id, Active { info, shutdown, control });
    }

    pub fn remove(&self, id: u64) {
        self.lock().active.remove(&id);
    }

    /// Records why a session ended (see [`Sessions::end_reason`]).
    pub fn note_ended(&self, id: u64, reason: &str) {
        let mut i = self.lock();
        if i.ended.len() >= ENDED_KEPT {
            i.ended.pop_front();
        }
        i.ended.push_back((id, reason.to_string()));
    }

    pub fn end_reason(&self, id: u64) -> Option<String> {
        self.lock().ended.iter().rev().find(|(i, _)| *i == id).map(|(_, r)| r.clone())
    }

    pub fn list(&self) -> Vec<SessionInfo> {
        let mut v: Vec<_> = self.lock().active.values().map(|a| a.info.clone()).collect();
        v.sort_by_key(|i| i.id);
        v
    }

    pub fn get(&self, id: u64) -> Option<SessionInfo> {
        self.lock().active.get(&id).map(|a| a.info.clone())
    }

    pub fn host_count(&self) -> usize {
        self.lock().active.values().filter(|a| a.info.role == Role::Host).count()
    }

    pub fn end(&self, id: u64, reason: &str) -> bool {
        match self.lock().active.get(&id) {
            Some(a) => {
                a.shutdown.trigger(reason);
                true
            }
            None => false,
        }
    }

    pub fn end_all(&self, reason: &str) {
        let i = self.lock();
        for a in i.active.values() {
            a.shutdown.trigger(reason);
        }
        if let Some(o) = &i.outgoing {
            o.trigger(reason);
        }
    }

    /// Host side: the local user changes what the controller may do. Takes effect immediately.
    pub fn set_permissions(&self, id: u64, permissions: Permissions) -> Result<SessionInfo, String> {
        let mut i = self.lock();
        let a = i.active.get_mut(&id).ok_or("That session has ended.")?;
        let SessionControl::Host { permissions: tx } = &a.control else {
            return Err("Only the computer being controlled can change permissions.".into());
        };
        tx.send_replace(permissions);
        a.info.permissions = permissions;
        Ok(a.info.clone())
    }

    /// Controller side: record permissions the host announced.
    pub fn note_permissions(&self, id: u64, permissions: Permissions) -> Option<SessionInfo> {
        let mut i = self.lock();
        let a = i.active.get_mut(&id)?;
        a.info.permissions = permissions;
        Some(a.info.clone())
    }

    /// Records the monitor list and the shared monitor (either role).
    pub fn note_monitors(&self, id: u64, monitors: Vec<MonitorDesc>, current: String) -> Option<SessionInfo> {
        let mut i = self.lock();
        let a = i.active.get_mut(&id)?;
        a.info.monitors = monitors;
        a.info.monitor = Some(current);
        Some(a.info.clone())
    }

    pub fn send_input(&self, id: u64, event: InputEvent) -> Result<(), String> {
        self.send_to_host(id, Control::Input { event })
    }

    /// Controller side: ask the host to share another monitor.
    pub fn select_monitor(&self, id: u64, monitor: String) -> Result<(), String> {
        let known = self.get(id).is_some_and(|s| s.monitors.iter().any(|m| m.id == monitor));
        if !known {
            return Err("That monitor is no longer available.".into());
        }
        self.send_to_host(id, Control::SelectMonitor { id: monitor })
    }

    /// Controller side: ask the host for another picture quality.
    pub fn set_quality(&self, id: u64, quality: Quality) -> Result<SessionInfo, String> {
        self.send_to_host(id, Control::SetQuality { quality })?;
        let mut i = self.lock();
        let a = i.active.get_mut(&id).ok_or("That session has ended.")?;
        a.info.quality = quality;
        Ok(a.info.clone())
    }

    fn send_to_host(&self, id: u64, msg: Control) -> Result<(), String> {
        let i = self.lock();
        let a = i.active.get(&id).ok_or("That session has ended.")?;
        let SessionControl::Controller { outbound, .. } = &a.control else {
            return Err("Not a controlling session.".into());
        };
        outbound.try_send(msg).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => "Input is arriving faster than the network can send it.".to_string(),
            mpsc::error::TrySendError::Closed(_) => "That session has ended.".to_string(),
        })
    }

    /// `hwnd` is the session window's handle, used to tell when it has keyboard focus.
    pub fn attach_video(&self, id: u64, channel: Channel<InvokeResponseBody>, hwnd: Option<isize>) -> Result<(), String> {
        let i = self.lock();
        let a = i.active.get(&id).ok_or("That session has ended.")?;
        let SessionControl::Controller { video, keyframe, keys, .. } = &a.control else {
            return Err("Not a controlling session.".into());
        };
        if let Some(h) = hwnd {
            keys.set_window(h);
        }
        *video.lock().unwrap_or_else(|p| p.into_inner()) = Some(channel);
        keyframe.notify_one();
        Ok(())
    }

    /// Controller side: the session window gained or lost keyboard focus.
    pub fn set_window_focused(&self, id: u64, focused: bool) {
        let i = self.lock();
        if let Some(Active { control: SessionControl::Controller { keys, .. }, .. }) = i.active.get(&id) {
            keys.set_focused(focused);
        }
    }

    /// Controller side: mute or unmute the host's sound on this computer.
    pub fn set_audio_muted(&self, id: u64, on: bool) -> Result<SessionInfo, String> {
        let mut i = self.lock();
        let a = i.active.get_mut(&id).ok_or("That session has ended.")?;
        let SessionControl::Controller { muted, .. } = &a.control else {
            return Err("Not a controlling session.".into());
        };
        muted.store(on, Ordering::Relaxed);
        a.info.audio_muted = on;
        Ok(a.info.clone())
    }

    /// Controller side: the connection, to open file transfer streams on.
    pub fn controller_connection(&self, id: u64) -> Result<quinn::Connection, String> {
        let i = self.lock();
        let a = i.active.get(&id).ok_or("That session has ended.")?;
        let SessionControl::Controller { conn, .. } = &a.control else {
            return Err("Not a controlling session.".into());
        };
        if !a.info.permissions.files {
            return Err("The other person has not allowed file transfer.".into());
        }
        Ok(conn.clone())
    }

    /// Controller side: the session reconnected over a new connection.
    pub fn set_controller_connection(&self, id: u64, new: quinn::Connection) {
        if let Some(a) = self.lock().active.get_mut(&id)
            && let SessionControl::Controller { conn, .. } = &mut a.control
        {
            *conn = new;
        }
    }

    /// Controller side: send system shortcuts to the host (or keep them local).
    pub fn set_system_keys(&self, id: u64, on: bool) -> Result<SessionInfo, String> {
        let mut i = self.lock();
        let a = i.active.get_mut(&id).ok_or("That session has ended.")?;
        let SessionControl::Controller { keys, .. } = &a.control else {
            return Err("Not a controlling session.".into());
        };
        keys.set_enabled(on);
        a.info.system_keys = on;
        Ok(a.info.clone())
    }

    /// Controller side: ask the host to press Ctrl+Alt+Del (unattended sessions only).
    pub fn send_ctrl_alt_del(&self, id: u64) -> Result<(), String> {
        {
            let i = self.lock();
            let a = i.active.get(&id).ok_or("That session has ended.")?;
            if !a.info.unattended || !a.info.permissions.keyboard {
                return Err("Ctrl+Alt+Del needs an unattended session with keyboard control.".into());
            }
        }
        self.send_to_host(id, Control::SendSas)
    }

    /// Controller side: asks the OS for permission to take system shortcuts (macOS Input
    /// Monitoring prompt). Only ever called from a click in the session toolbar.
    pub fn request_system_keys_permission(&self, id: u64) -> Result<SessionInfo, String> {
        let granted = opendesk_keyhook::request_permission();
        tracing::info!(granted, "asked for permission to take system shortcuts");
        let mut i = self.lock();
        let a = i.active.get_mut(&id).ok_or("That session has ended.")?;
        a.info.system_keys_permission = granted;
        Ok(a.info.clone())
    }

    /// Controller side: send Cmd as Ctrl (Mac → Windows), or as the Windows key.
    pub fn set_cmd_as_ctrl(&self, id: u64, on: bool) -> Result<SessionInfo, String> {
        let info = {
            let mut i = self.lock();
            let a = i.active.get_mut(&id).ok_or("That session has ended.")?;
            let SessionControl::Controller { keys, .. } = &a.control else {
                return Err("Not a controlling session.".into());
            };
            if a.info.cmd_as_ctrl.is_none() {
                return Err("Only for a Mac controlling a Windows PC.".into());
            }
            keys.set_cmd_as_ctrl(on);
            a.info.cmd_as_ctrl = Some(on);
            a.info.clone()
        };
        // A key held while switching would be released under its other name: let go of all.
        let _ = self.send_to_host(id, Control::Input { event: InputEvent::ReleaseAll });
        Ok(info)
    }

    pub fn request_keyframe(&self, id: u64) -> Result<(), String> {
        let i = self.lock();
        let a = i.active.get(&id).ok_or("That session has ended.")?;
        if let SessionControl::Controller { keyframe, .. } = &a.control {
            keyframe.notify_one();
        }
        Ok(())
    }

    // ---- outgoing connection attempt --------------------------------------

    pub fn begin_outgoing(&self, s: Shutdown) -> bool {
        let mut i = self.lock();
        if i.outgoing.is_some() {
            return false;
        }
        i.outgoing = Some(s);
        true
    }

    pub fn end_outgoing(&self) {
        self.lock().outgoing = None;
    }

    pub fn cancel_outgoing(&self) {
        if let Some(s) = &self.lock().outgoing {
            s.trigger("Cancelled");
        }
    }
}

/// Reads control messages on a dedicated task. Reading directly inside `select!` is not
/// cancel-safe (a partially read message would be lost), so other loops select on this channel.
pub fn spawn_reader(mut reader: ControlReader) -> mpsc::Receiver<Result<Control, String>> {
    let (tx, rx) = mpsc::channel(256);
    tauri::async_runtime::spawn(async move {
        loop {
            let msg = reader.recv().await.map_err(|e| e.to_string());
            let stop = msg.is_err();
            if tx.send(msg).await.is_err() || stop {
                break;
            }
        }
    });
    rx
}

/// Ends a session cleanly: sends `Bye`, then gives the peer up to a second to close the
/// connection so the message is delivered rather than cut off by our own close. A peer that
/// receives `Bye` closes at once (see `peer_said_bye`), so this normally returns immediately.
pub async fn say_goodbye(conn: &quinn::Connection, writer: &tokio::sync::Mutex<opendesk_transport::session::ControlWriter>, reason: &str) {
    // The peer never shows our text, but it does recognise this one code.
    let wire = if reason == UNREADABLE { BYE_UNREADABLE } else { reason };
    writer.lock().await.bye(wire).await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), conn.closed()).await;
    conn.close(0u32.into(), b"bye");
}

/// Called when the peer's `Bye` arrives. Its reason text is not shown, because it comes from
/// the other computer and could be used to display a misleading message. Only the fixed code
/// [`BYE_UNREADABLE`] is recognised, and answered with our own text.
pub fn peer_said_bye(conn: &quinn::Connection, reason: &str) -> String {
    conn.close(0u32.into(), b"bye");
    if reason == BYE_UNREADABLE {
        return PEER_COULD_NOT_READ.into();
    }
    "The other computer ended the session".into()
}

/// A [`Control::HostNotice`] code from the host, for the session window (event
/// `session-notice`). Only codes this version knows are passed on.
#[derive(Clone, Debug, Serialize)]
pub struct SessionNotice {
    pub id: u64,
    pub notice: String,
}

/// `Bye` reason code: "I received a message I can't read" (different Connected versions).
pub const BYE_UNREADABLE: &str = "unreadable-message";
/// We received a message we can't read.
pub const UNREADABLE: &str =
    "The other computer sent a message this version of Connected can't read. Install the latest version of Connected on both computers.";
/// The other computer couldn't read one of ours.
const PEER_COULD_NOT_READ: &str =
    "The other computer couldn't read a message from this one. Install the latest version of Connected on both computers.";

/// The session reason for an error from the control-stream reader.
pub fn reader_error(e: &str) -> String {
    if e.contains("malformed message") { UNREADABLE.into() } else { format!("The connection was lost ({e})") }
}

/// Sessions that end within this long, with a peer on another version, get a version hint.
const EARLY_END: std::time::Duration = std::time::Duration::from_secs(5);

/// Adds "it runs Connected X, this one Y" to the reason of a session that ended early against
/// a peer on a different version. The peer's version is reduced to version characters.
pub fn with_version_hint(reason: String, peer_version: &str, lasted: std::time::Duration) -> String {
    let ours = env!("CARGO_PKG_VERSION");
    let theirs: String =
        peer_version.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+')).take(32).collect();
    if lasted >= EARLY_END || theirs.is_empty() || theirs == ours {
        return reason;
    }
    format!("{} (It runs Connected {theirs}; this computer runs {ours}.)", reason.trim_end_matches('.'))
}

/// Human-readable reason for a closed connection.
pub fn close_reason(e: &quinn::ConnectionError) -> String {
    match e {
        quinn::ConnectionError::ApplicationClosed(_) => "The other computer ended the session".into(),
        quinn::ConnectionError::TimedOut => "The connection was lost (no response for 20 seconds)".into(),
        quinn::ConnectionError::LocallyClosed => "Session ended".into(),
        other => format!("The connection was lost ({other})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn version_hint_only_for_early_ends_against_another_version() {
        let ours = env!("CARGO_PKG_VERSION");
        let r = || "The other computer ended the session".to_string();
        assert_eq!(
            with_version_hint(r(), "9.9.9", Duration::from_millis(300)),
            format!("The other computer ended the session (It runs Connected 9.9.9; this computer runs {ours}.)")
        );
        assert_eq!(with_version_hint(r(), "9.9.9", Duration::from_secs(60)), r());
        assert_eq!(with_version_hint(r(), ours, Duration::from_millis(300)), r());
        assert_eq!(with_version_hint(r(), "", Duration::from_millis(300)), r());
        // The peer's text is reduced to version characters.
        assert!(with_version_hint(r(), "1.0<script>\n", Duration::ZERO).contains("Connected 1.0script;"));
    }

    #[test]
    fn unreadable_messages_get_a_clear_reason_and_a_fixed_code() {
        assert_eq!(reader_error("protocol error: malformed message: unknown variant `x`"), UNREADABLE);
        assert_eq!(reader_error("timed out"), "The connection was lost (timed out)");
        assert_ne!(BYE_UNREADABLE, UNREADABLE);
    }

    #[test]
    fn recent_end_reasons_are_kept_and_bounded() {
        let s = Sessions::default();
        for id in 0..40 {
            s.note_ended(id, &format!("r{id}"));
        }
        assert_eq!(s.end_reason(39).as_deref(), Some("r39"));
        assert_eq!(s.end_reason(39 - ENDED_KEPT as u64), None);
    }
}
