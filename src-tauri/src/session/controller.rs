//! Controller side: this computer views and controls another one.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opendesk_core::DeviceId;
use opendesk_core::devices;
use opendesk_core::history::{self, Direction};
use opendesk_core::known_keys::{self, KeyStatus};
use opendesk_proto::{Control, DEFAULT_SESSION_PORT, InputEvent, Role, VideoFrameHeader};
use opendesk_transport::session::{self, ControlWriter, Peer};
use opendesk_transport::{discovery, endpoint};
use quinn::Connection;
use serde::Serialize;
use tauri::ipc::InvokeResponseBody;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Mutex as AsyncMutex, Notify, mpsc};
use zeroize::Zeroizing;

use super::clipboard::ClipboardSync;
use super::syskeys::{self, SystemKeys};
use super::SessionEnded;
use super::{SessionControl, SessionInfo, Shutdown, VideoSink, close_reason, now_ms, spawn_reader};
use crate::state::AppState;
use crate::windows;

const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(3);
const TAILNET_LOOKUP_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(6);
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(75);

/// Prefix of the error returned when a device's key changed, so the UI can offer to trust it.
pub const KEY_CHANGED: &str = "KEY_CHANGED:";

pub enum Target {
    Device(DeviceId),
    Address(SocketAddr),
}

/// Accepts a 9-digit device ID, an IPv4/IPv6 address, or `address:port`.
pub fn parse_target(input: &str, own: DeviceId) -> Result<Target, String> {
    let s = input.trim();
    if s.contains('.') || s.contains(':') {
        if let Ok(a) = s.parse::<SocketAddr>() {
            return Ok(Target::Address(a));
        }
        if let Ok(ip) = s.trim_matches(['[', ']']).parse::<IpAddr>() {
            return Ok(Target::Address(SocketAddr::new(ip, DEFAULT_SESSION_PORT)));
        }
        return Err("Enter a 9-digit device ID or an IP address.".into());
    }
    let id = DeviceId::parse(s).map_err(|e| e.to_string())?;
    if id == own {
        return Err("That is this device's own ID.".into());
    }
    Ok(Target::Device(id))
}

const UNATTENDED_REFUSED: &str = "Unattended access was refused. Check the password, and that the other computer \
     has unattended access turned on and trusts this device. After several wrong passwords it blocks attempts for a while.";

/// Answers the host's unattended challenge. On success the host's `Accepted` follows.
async fn unattended_login(
    conn: &Connection,
    writer: &mut ControlWriter,
    messages: &mut mpsc::Receiver<Result<Control, String>>,
    st: &AppState,
    password: Zeroizing<String>,
) -> Result<(), String> {
    writer.send(&Control::UnattendedHello).await.map_err(|e| e.to_string())?;
    // The host may hold the challenge back (up to a minute) after recent failures.
    let challenge = match tokio::time::timeout(Duration::from_secs(75), messages.recv()).await {
        Ok(Some(Ok(Control::UnattendedChallenge { salt, m_kib, t, p }))) => {
            let salt = hex::decode(salt).ok().and_then(|v| v.try_into().ok()).ok_or("The other computer sent an invalid challenge.")?;
            opendesk_access::Challenge { salt, params: opendesk_access::KdfParams { m_kib, t, p } }
        }
        Ok(Some(Ok(Control::Rejected { .. }))) | Ok(None) | Ok(Some(Err(_))) => return Err(UNATTENDED_REFUSED.into()),
        Ok(Some(Ok(_))) => return Err("The other computer sent an unexpected reply.".into()),
        Err(_) => return Err("The other computer did not answer.".into()),
    };
    let exporter = session::exporter(conn).map_err(|e| e.to_string())?;
    let own_key = *st.identity.public_key().as_bytes();
    let proof = tauri::async_runtime::spawn_blocking(move || {
        crate::unattended::respond(&password, &challenge, &exporter, &own_key)
    })
    .await
    .map_err(|e| e.to_string())??;
    writer.send(&Control::UnattendedProof { proof: hex::encode(proof) }).await.map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Progress {
    stage: &'static str,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct SessionStats {
    pub id: u64,
    pub fps: u32,
    pub kbps: u32,
    pub rtt_ms: u32,
}

/// Connects, waits for the host's approval, then starts the session in the background and
/// opens its window. Returns when the session starts or the attempt fails.
/// `password`: the other computer's unattended access password, if the user entered one.
pub async fn connect(app: AppHandle, target: Target, password: Option<Zeroizing<String>>) -> Result<SessionInfo, String> {
    let st = app.state::<AppState>();
    let cancel = Shutdown::new();
    if !st.sessions.begin_outgoing(cancel.clone()) {
        return Err("A connection attempt is already in progress.".into());
    }
    let result = tokio::select! {
        r = attempt(&app, target, password) => r,
        _ = cancel.wait() => Err("Connection cancelled.".into()),
    };
    st.sessions.end_outgoing();
    let _ = app.emit("connect-progress", Progress { stage: "idle" });
    result
}

async fn attempt(app: &AppHandle, target: Target, password: Option<Zeroizing<String>>) -> Result<SessionInfo, String> {
    let st = app.state::<AppState>();
    let lan = st.lan().ok_or("Networking is still starting. Try again in a moment.")?;
    let progress = |stage| {
        let _ = app.emit("connect-progress", Progress { stage });
    };

    let (addr, discovered_key, expected_id) = match target {
        Target::Device(id) => {
            progress("searching");
            // Broadcasts don't cross Tailscale, so online tailnet peers are also asked directly.
            let peers = crate::tailnet::reachable_peer_ips(TAILNET_LOOKUP_TIMEOUT).await;
            let found = discovery::resolve_with(id, &peers, DISCOVERY_TIMEOUT)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| {
                    let where_ = if peers.is_empty() {
                        "on your local network"
                    } else {
                        "on your local network or your Tailscale network"
                    };
                    format!(
                        "Device {} was not found {where_}. Check that Connected is running on it, and that both computers \
                         are on the same network or logged in to the same Tailscale account.",
                        id.formatted()
                    )
                })?;
            (found.addr, Some(found.public_key), Some(id))
        }
        Target::Address(a) => (a, None, None),
    };

    progress("connecting");
    let conn = endpoint::connect(&lan.endpoint, addr, CONNECT_TIMEOUT).await.map_err(|e| {
        format!("{e}. If the other computer is running Connected, its firewall may be blocking UDP port {}.", addr.port())
    })?;
    let (mut writer, mut reader) = session::open_control(&conn).await.map_err(|e| e.to_string())?;
    let peer = session::handshake(&conn, Role::Controller, &st.identity, &st.device_name, &st.version, &mut writer, &mut reader)
        .await
        .map_err(|e| e.to_string())?;

    if expected_id.is_some_and(|id| id != peer.device_id) {
        return Err("The device that answered has a different ID than the one you entered.".into());
    }
    if discovered_key.is_some_and(|k| k != peer.public_key) {
        return Err("Security check failed: the device that answered is not the one that was found on the network.".into());
    }
    let key_status = known_keys::check(&st.db(), peer.device_id, &peer.public_key).map_err(|e| e.to_string())?;
    if key_status == KeyStatus::Changed {
        return Err(format!(
            "{KEY_CHANGED}{}|Security warning: {} ({}) has a different identity key than in your last session \
             (new fingerprint {}). This happens if Connected was reinstalled there, but it can also mean another computer \
             is pretending to be it.",
            peer.device_id,
            peer.device_name,
            peer.device_id.formatted(),
            peer.fingerprint()
        ));
    }

    let mut messages = spawn_reader(reader);
    let used_password = password.is_some();
    if let Some(password) = password {
        // The proof only goes to a host whose key we pinned in an approved session: answering
        // an impostor would let it guess the password offline.
        if key_status != KeyStatus::Match {
            return Err("Unattended access only works with a computer you have connected to before with approval, \
                        so Connected can recognise it. Connect once without a password first."
                .into());
        }
        progress("authenticating");
        unattended_login(&conn, &mut writer, &mut messages, &st, password).await?;
    }

    progress("waiting");
    let reply = tokio::time::timeout(APPROVAL_TIMEOUT, messages.recv())
        .await
        .map_err(|_| "The other computer did not answer the request.".to_string())?;
    let permissions = match reply {
        Some(Ok(Control::Accepted { permissions })) => permissions,
        Some(Ok(Control::Rejected { reason })) => {
            let db = st.db();
            if let Ok(h) = history::record_start(&db, peer.device_id, Some(&peer.device_name), Direction::Outgoing) {
                let _ = history::record_end(&db, h, "rejected", 0);
            }
            // The reason is text from the other computer: logged, never shown (it could be used
            // to display a convincing fake message).
            tracing::info!(reason = %reason.chars().take(200).collect::<String>(), "request declined");
            if used_password {
                return Err(UNATTENDED_REFUSED.into());
            }
            return Err("The other computer declined the request, or no one answered it in time.".into());
        }
        Some(Ok(_)) => return Err("The other computer sent an unexpected reply.".into()),
        Some(Err(e)) => return Err(super::reader_error(&e)),
        None => return Err("The connection was lost.".into()),
    };

    let history_id = {
        let db = st.db();
        known_keys::pin(&db, peer.device_id, &peer.public_key).map_err(|e| e.to_string())?;
        let _ = devices::touch_connected(&db, peer.device_id);
        history::record_start(&db, peer.device_id, Some(&peer.device_name), Direction::Outgoing).ok()
    };

    let id = st.sessions.next_id();
    // Connected to ourselves (a self-test): playing the sound we capture would feed it back
    // into the capture, so start muted.
    let connected_to_self = peer.public_key == *st.identity.public_key().as_bytes();
    let info = SessionInfo {
        id,
        role: Role::Controller,
        peer_device_id: peer.device_id.to_string(),
        peer_device_id_formatted: peer.device_id.formatted(),
        peer_name: peer.device_name.clone(),
        peer_fingerprint: peer.fingerprint(),
        address: peer.addr.ip().to_string(),
        started_at: now_ms(),
        permissions,
        // Filled in when the host's `Monitors` message (sent right after `Accepted`) is read.
        monitors: vec![],
        monitor: None,
        audio_muted: connected_to_self,
        system_keys: true,
        cmd_as_ctrl: syskeys::cmd_as_ctrl_applies(&peer.os).then_some(true),
        system_keys_permission: opendesk_keyhook::has_permission(),
        // Connected with the unattended password (the toolbar then offers Ctrl+Alt+Del).
        unattended: used_password,
        quality: opendesk_proto::Quality::default(),
    };
    let shutdown = Shutdown::new();
    let (input_tx, input_rx) = mpsc::channel::<Control>(512);
    let video: VideoSink = Arc::new(Mutex::new(None));
    let keyframe = Arc::new(Notify::new());
    let muted = Arc::new(AtomicBool::new(connected_to_self));
    let keys = SystemKeys::new(info.permissions.keyboard);
    keys.set_cmd_as_ctrl(info.cmd_as_ctrl == Some(true));
    st.sessions.insert(
        info.clone(),
        shutdown.clone(),
        SessionControl::Controller { outbound: input_tx.clone(), video: video.clone(), keyframe: keyframe.clone(), muted: muted.clone(), keys: keys.clone(), conn: conn.clone() },
    );
    windows::open_session_window(app, &info);
    let _ = app.emit("sessions-changed", ());
    tracing::info!(session = id, peer = %peer.device_id, "controller session started");

    tauri::async_runtime::spawn(run(
        app.clone(),
        conn,
        writer,
        messages,
        Channels { input_rx, outbound: input_tx, clipboard: info.permissions.clipboard, muted, keys, video, keyframe, shutdown },
        peer,
        id,
        history_id,
    ));
    Ok(info)
}

struct Channels {
    input_rx: mpsc::Receiver<Control>,
    /// Same queue as `input_rx`, used to send clipboard text to the host.
    outbound: mpsc::Sender<Control>,
    /// Whether the host allows clipboard sync (as of the last `Accepted`).
    clipboard: bool,
    /// Local mute switch for the host's sound.
    muted: Arc<AtomicBool>,
    keys: Arc<SystemKeys>,
    video: VideoSink,
    keyframe: Arc<Notify>,
    shutdown: Shutdown,
}

/// How long to keep trying after the connection drops. The host keeps the session resumable
/// for a minute after it notices the loss (which takes up to its 20 s idle timeout).
const RECONNECT_FOR: Duration = Duration::from_secs(90);
const RECONNECT_PAUSE: Duration = Duration::from_secs(2);

/// True when the connection died on its own (network gone, peer vanished) rather than being
/// closed by either side on purpose.
fn connection_lost(conn: &Connection) -> bool {
    matches!(conn.close_reason(), Some(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset))
}

#[allow(clippy::too_many_arguments)]
async fn run(
    app: AppHandle,
    mut conn: Connection,
    mut writer: ControlWriter,
    mut messages: mpsc::Receiver<Result<Control, String>>,
    mut ch: Channels,
    peer: Peer,
    id: u64,
    history_id: Option<i64>,
) {
    // Lives as long as the session; dropping it releases any shortcut key still held.
    let _hook = syskeys::install(ch.keys.clone(), ch.outbound.clone());
    let started = std::time::Instant::now();
    let total_bytes = Arc::new(AtomicU64::new(0));
    let reason = loop {
        let (reason, lost) = run_connection(&app, conn.clone(), writer, messages, &mut ch, id, &total_bytes).await;
        if !lost {
            break reason;
        }
        tracing::info!(session = id, %reason, "connection lost; reconnecting");
        let _ = app.emit("session-reconnecting", SessionEnded { id, reason: reason.clone() });
        match reconnect(&app, &peer, &ch.shutdown).await {
            Ok((c, w, m, permissions)) => {
                tracing::info!(session = id, "reconnected");
                // Input typed while disconnected is stale: don't replay it.
                while ch.input_rx.try_recv().is_ok() {}
                ch.clipboard = permissions.clipboard;
                ch.keys.set_allowed(permissions.keyboard);
                let st = app.state::<AppState>();
                st.sessions.set_controller_connection(id, c.clone());
                if let Some(info) = st.sessions.note_permissions(id, permissions) {
                    let _ = app.emit("session-updated", info);
                }
                (conn, writer, messages) = (c, w, m);
            }
            Err(r) => break r,
        }
    };

    let reason = super::with_version_hint(reason, &peer.app_version, started.elapsed());
    let st = app.state::<AppState>();
    if let Some(h) = history_id {
        let _ = history::record_end(&st.db(), h, "ended", total_bytes.load(Ordering::Relaxed) as i64);
    }
    st.sessions.note_ended(id, &reason);
    st.sessions.remove(id);
    let _ = app.emit("sessions-changed", ());
    let _ = app.emit("session-ended", SessionEnded { id, reason: reason.clone() });
    tracing::info!(session = id, peer = %peer.device_id, %reason, "controller session ended");
}

/// Connects to the same host again and waits for it to accept. The host resumes at once if it
/// still holds this session's resume grant; otherwise its user sees a normal request.
async fn reconnect(
    app: &AppHandle,
    peer: &Peer,
    shutdown: &Shutdown,
) -> Result<(Connection, ControlWriter, mpsc::Receiver<Result<Control, String>>, opendesk_proto::Permissions), String> {
    let deadline = tokio::time::Instant::now() + RECONNECT_FOR;
    let st = app.state::<AppState>();
    loop {
        tokio::select! {
            r = shutdown.wait() => return Err(r),
            () = tokio::time::sleep(RECONNECT_PAUSE) => {}
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("The connection was lost and could not be restored".into());
        }
        let lan = st.lan().ok_or("Networking stopped")?;
        let attempt = async {
            let conn = endpoint::connect(&lan.endpoint, peer.addr, CONNECT_TIMEOUT).await.map_err(|e| (false, e.to_string()))?;
            let (mut writer, mut reader) = session::open_control(&conn).await.map_err(|e| (false, e.to_string()))?;
            let again = session::handshake(&conn, Role::Controller, &st.identity, &st.device_name, &st.version, &mut writer, &mut reader)
                .await
                .map_err(|e| (false, e.to_string()))?;
            // Fatal: the computer at that address is no longer the one we were controlling.
            if again.device_id != peer.device_id || again.public_key != peer.public_key {
                return Err((true, "Security check failed: a different computer answered at the same address.".to_string()));
            }
            let mut messages = spawn_reader(reader);
            match tokio::time::timeout(APPROVAL_TIMEOUT, messages.recv()).await {
                Ok(Some(Ok(Control::Accepted { permissions }))) => Ok((conn, writer, messages, permissions)),
                Ok(Some(Ok(Control::Rejected { .. }))) => {
                    Err((true, "The other computer declined to resume the session.".to_string()))
                }
                Ok(_) => Err((false, "no answer".to_string())),
                Err(_) => Err((true, "The other computer did not answer the request.".to_string())),
            }
        };
        tokio::select! {
            r = shutdown.wait() => return Err(r),
            r = attempt => match r {
                Ok(x) => return Ok(x),
                Err((true, e)) => return Err(e),
                Err((false, e)) => tracing::debug!("reconnect attempt failed: {e}"),
            },
        }
    }
}

/// Runs one connection of the session. Returns why it ended, and whether the connection was
/// lost (worth reconnecting) rather than ended on purpose.
async fn run_connection(
    app: &AppHandle,
    conn: Connection,
    writer: ControlWriter,
    mut messages: mpsc::Receiver<Result<Control, String>>,
    ch: &mut Channels,
    id: u64,
    total_bytes: &Arc<AtomicU64>,
) -> (String, bool) {
    let Channels { input_rx, outbound, clipboard, muted, keys, video, keyframe, shutdown } = ch;
    let (clipboard, outbound, keys) = (*clipboard, outbound.clone(), keys.clone());
    let writer = Arc::new(AsyncMutex::new(writer));
    let frames = Arc::new(AtomicU64::new(0));
    let bytes = Arc::new(AtomicU64::new(0));
    // Newest fully received frame; the sender passes it on as a `VideoAck` (coalesced, so
    // acks never crowd out input).
    let (ack_tx, mut ack_rx) = tokio::sync::watch::channel(0u64);

    let video_task = {
        let (frames, bytes, total_bytes) = (frames.clone(), bytes.clone(), total_bytes.clone());
        let conn = conn.clone();
        let video = video.clone();
        async move {
            let mut stream = conn.accept_uni().await.map_err(|e| close_reason(&e))?;
            while let Some((header, data)) = session::read_video_frame(&mut stream).await.map_err(|e| e.to_string())? {
                let _ = ack_tx.send(header.timestamp_us);
                frames.fetch_add(1, Ordering::Relaxed);
                bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                total_bytes.fetch_add(data.len() as u64, Ordering::Relaxed);
                let sink = video.lock().unwrap_or_else(|p| p.into_inner()).clone();
                if let Some(channel) = sink {
                    let mut buf = Vec::with_capacity(VideoFrameHeader::SIZE + data.len());
                    buf.extend_from_slice(&header.encode());
                    buf.extend_from_slice(&data);
                    if channel.send(InvokeResponseBody::Raw(buf)).is_err() {
                        // The session window went away; frames are dropped until it re-attaches.
                        *video.lock().unwrap_or_else(|p| p.into_inner()) = None;
                    }
                }
            }
            Ok::<(), String>(())
        }
    };

    let sender = {
        let writer = writer.clone();
        let keys = keys.clone();
        async move {
            loop {
                let msg = tokio::select! {
                    ev = input_rx.recv() => match ev {
                        Some(msg) => msg,
                        None => return "Session ended".to_string(),
                    },
                    _ = keyframe.notified() => Control::RequestKeyframe,
                    Ok(()) = ack_rx.changed() => Control::VideoAck { timestamp_us: *ack_rx.borrow_and_update() },
                };
                let mut msg = msg;
                if let Control::Input { event: InputEvent::Key { code, .. } } = &mut msg {
                    keys.map_code(code);
                }
                if let Err(e) = writer.lock().await.send(&msg).await {
                    return format!("The connection was lost ({e})");
                }
            }
        }
    };

    let control = {
        let app = app.clone();
        let conn = conn.clone();
        async move {
            let (mut clip, mut copied) = ClipboardSync::new();
            let mut clip_allowed = clipboard;
            clip.set_enabled(clip_allowed);
            loop {
                let msg = tokio::select! {
                    Some(text) = copied.recv() => {
                        if clip_allowed && outbound.send(Control::Clipboard { text }).await.is_err() {
                            return "Session ended".to_string();
                        }
                        continue;
                    }
                    msg = messages.recv() => msg,
                };
                match msg {
                    Some(Ok(Control::Clipboard { text })) => {
                        if clip_allowed {
                            super::clipboard::apply_remote(text);
                        }
                    }
                    Some(Ok(Control::PermissionsChanged { permissions })) => {
                        clip_allowed = permissions.clipboard;
                        keys.set_allowed(permissions.keyboard);
                        clip.set_enabled(clip_allowed);
                        if let Some(info) = app.state::<AppState>().sessions.note_permissions(id, permissions) {
                            let _ = app.emit("session-updated", info);
                        }
                    }
                    Some(Ok(Control::Monitors { monitors, current })) => {
                        let monitors = super::monitors::sanitize(monitors);
                        if let Some(info) = app.state::<AppState>().sessions.note_monitors(id, monitors, current) {
                            let _ = app.emit("session-updated", info);
                        }
                    }
                    Some(Ok(Control::HostNotice { notice })) => {
                        // Only codes this version knows; the host can't make us show its text.
                        if notice == opendesk_proto::NOTICE_ELEVATED_WINDOW {
                            let label = crate::windows::session_label(id);
                            let _ = app.emit_to(label.as_str(), "session-notice", super::SessionNotice { id, notice });
                        }
                    }
                    Some(Ok(Control::Bye { reason })) => return super::peer_said_bye(&conn, &reason),
                    Some(Ok(other)) => tracing::debug!(?other, "ignoring control message"),
                    Some(Err(e)) => return super::reader_error(&e),
                    None => return "The connection was lost".to_string(),
                }
            }
        }
    };

    let stats = {
        let app = app.clone();
        let conn = conn.clone();
        async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.tick().await;
            loop {
                tick.tick().await;
                let s = SessionStats {
                    id,
                    fps: frames.swap(0, Ordering::Relaxed) as u32,
                    kbps: (bytes.swap(0, Ordering::Relaxed) * 8 / 1000) as u32,
                    rtt_ms: conn.rtt().as_millis() as u32,
                };
                let _ = app.emit("session-stats", s);
            }
        }
    };

    let mut by_user = false;
    let reason = tokio::select! {
        r = shutdown.wait() => { by_user = true; r }
        e = conn.closed() => close_reason(&e),
        r = video_task => match r { Ok(()) => "The other computer stopped sharing its screen".into(), Err(e) => e },
        r = sender => r,
        r = control => r,
        r = super::audio::play(conn.clone(), muted.clone()) => r,
        _ = stats => unreachable!("stats loop never ends"),
    };

    super::files::cancel_session(id);
    let lost = !by_user && connection_lost(&conn);
    if !lost {
        super::say_goodbye(&conn, &writer, &reason).await;
    }
    (reason, lost)
}
