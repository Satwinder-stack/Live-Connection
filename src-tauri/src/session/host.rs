//! Host side: this computer is being viewed and controlled.
//!
//! Nothing is shared until the local user approves the request. Input is injected only while
//! the matching permission is on, and is released the moment it is revoked or the session ends.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use opendesk_capture::{CapturedFrame, DEFAULT_MAX_SIDE, ScreenCapture};
use opendesk_codec::{EncodedFrame, H264Encoder, MIN_BITRATE, bgra_to_i420, default_bitrate};
use opendesk_core::history::{self, Direction};
use opendesk_core::known_keys::{self, KeyStatus};
use opendesk_core::devices;
use opendesk_input::{Injector, Translator};

use super::platform::{self, primary_monitor_rect, virtual_desktop_rect};
use opendesk_proto::{Control, InputEvent, Permissions, Quality, Role, VideoFrameHeader};
use opendesk_transport::pacing::{FramePacer, RateController};
use opendesk_transport::session::{self, ControlWriter, Peer};
use quinn::{Connection, Endpoint, Incoming};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot, watch};

use super::audio::HostAudio;
use super::clipboard::{self, ClipboardSync};
use super::{Decision, RequestInfo, SessionControl, SessionEnded, SessionInfo, Shutdown, close_reason, monitors, now_ms, spawn_reader};
use crate::state::AppState;
use crate::windows;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PENDING: usize = 3;
pub const FPS: u32 = 30;


/// Connections not yet approved (handshaking or waiting in the dialog) are limited, so nobody
/// on the network can make the host hold many of them open.
const MAX_UNAPPROVED: usize = 8;
const MAX_UNAPPROVED_PER_IP: usize = 2;
/// A peer must finish connecting and prove its key within this time.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const SCREEN_NOT_ALLOWED: &str =
    "The other computer hasn't allowed Connected to record its screen yet (macOS: Settings → Allow Screen Recording).";

#[derive(Default)]
struct Admission(std::sync::Mutex<HashMap<IpAddr, usize>>);

/// One admitted unapproved connection; frees its slot when dropped.
struct Admitted<'a>(&'a Admission, IpAddr);

impl Admission {
    fn try_admit(&self, ip: IpAddr) -> Option<Admitted<'_>> {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        let total: usize = m.values().sum();
        let from_ip = m.get(&ip).copied().unwrap_or(0);
        if total >= MAX_UNAPPROVED || from_ip >= MAX_UNAPPROVED_PER_IP {
            return None;
        }
        *m.entry(ip).or_default() += 1;
        Some(Admitted(self, ip))
    }
}

impl Drop for Admitted<'_> {
    fn drop(&mut self) {
        let mut m = self.0.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(n) = m.get_mut(&self.1) {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.1);
            }
        }
    }
}

static ADMISSION: std::sync::LazyLock<Admission> = std::sync::LazyLock::new(Admission::default);

/// After a session's connection is lost (network failure, never a deliberate disconnect), the
/// same controller (same device ID and key, proven by the handshake) may resume it within this
/// window without a new approval, with the permissions it had. The indicator appears again
/// as for any session.
const RESUME_WINDOW: Duration = Duration::from_secs(60);
/// How often the host checks whether the window in front runs as administrator.
const ELEVATED_CHECK_EVERY: Duration = Duration::from_secs(1);
/// The controller can press Ctrl+Alt+Del at most this often.
const SAS_INTERVAL: Duration = Duration::from_secs(2);

struct ResumeGrant {
    public_key: [u8; 32],
    permissions: Permissions,
    unattended: bool,
    /// For unattended sessions: the withdrawal generation the session was authorised in.
    epoch: u64,
    expires: Instant,
}

/// Bumped whenever the owner withdraws unattended access (turns it off, changes or removes the
/// password, or revokes a device). Unattended sessions and resume grants from an older
/// generation are void, even if they were created concurrently with the withdrawal.
static UNATTENDED_EPOCH: AtomicU64 = AtomicU64::new(0);

pub fn unattended_epoch() -> u64 {
    UNATTENDED_EPOCH.load(Ordering::SeqCst)
}

/// Voids every unattended resume grant, now and any stored later by a session that was
/// authorised before this call. Running sessions are ended by the caller.
pub fn forget_unattended_resumes() {
    UNATTENDED_EPOCH.fetch_add(1, Ordering::SeqCst);
    RESUME.lock().unwrap_or_else(|p| p.into_inner()).retain(|_, v| !v.unattended);
}

static RESUME: std::sync::LazyLock<std::sync::Mutex<HashMap<opendesk_core::DeviceId, ResumeGrant>>> =
    std::sync::LazyLock::new(Default::default);

fn grant_resume(peer: &Peer, permissions: Permissions, unattended: bool, epoch: u64) {
    let mut g = RESUME.lock().unwrap_or_else(|p| p.into_inner());
    g.retain(|_, v| v.expires > Instant::now());
    if unattended && epoch != unattended_epoch() {
        return;
    }
    g.insert(peer.device_id, ResumeGrant { public_key: peer.public_key, permissions, unattended, epoch, expires: Instant::now() + RESUME_WINDOW });
}

/// Consumes the grant for this peer, if it is still valid and for the same key.
fn take_resume(peer: &Peer) -> Option<(Permissions, bool)> {
    let g = RESUME.lock().unwrap_or_else(|p| p.into_inner()).remove(&peer.device_id)?;
    let current = !g.unattended || g.epoch == unattended_epoch();
    (g.public_key == peer.public_key && g.expires > Instant::now() && current).then_some((g.permissions, g.unattended))
}

pub async fn accept_loop(app: AppHandle, endpoint: Endpoint) {
    while let Some(incoming) = endpoint.accept().await {
        let ip = incoming.remote_address().ip();
        let Some(slot) = ADMISSION.try_admit(ip) else {
            tracing::warn!(%ip, "refused connection: too many unapproved connections");
            incoming.refuse();
            continue;
        };
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            if let Err(e) = handle_incoming(app, incoming, slot).await {
                tracing::info!("incoming connection closed: {e}");
            }
        });
    }
}

async fn handle_incoming(app: AppHandle, incoming: Incoming, slot: Admitted<'static>) -> Result<(), String> {
    let st = app.state::<AppState>();
    let connect_and_prove = async {
        let conn = incoming.await.map_err(|e| e.to_string())?;
        let (mut writer, mut reader) = session::accept_control(&conn).await.map_err(|e| e.to_string())?;
        let peer =
            session::handshake(&conn, Role::Host, &st.identity, &st.device_name, &st.version, &mut writer, &mut reader)
                .await
                .map_err(|e| e.to_string())?;
        Ok::<_, String>((conn, writer, reader, peer))
    };
    let (conn, writer, reader, peer) = tokio::time::timeout(HANDSHAKE_TIMEOUT, connect_and_prove)
        .await
        .map_err(|_| "the peer did not complete the handshake in time".to_string())??;
    let mut writer = writer;
    let mut messages = spawn_reader(reader);

    let (key_status, saved_name) = {
        let db = st.db();
        let status = known_keys::check(&db, peer.device_id, &peer.public_key).map_err(|e| e.to_string())?;
        // Device IDs are only claims: a saved name is shown only when the key matches the one
        // pinned for that ID, or anyone could claim a saved ID and appear as "Dad's PC".
        let saved = (status == KeyStatus::Match)
            .then(|| devices::find_by_device_id(&db, peer.device_id).ok().flatten().map(|d| d.name))
            .flatten();
        (status, saved)
    };

    // macOS: without Screen Recording there is nothing to show. Say so to both sides instead
    // of asking the owner to approve a session that can't work.
    if !platform::permissions().screen {
        tracing::warn!(peer = %peer.device_id, "declined: screen recording is not allowed for Connected");
        crate::notify::show(
            "Connected can't share this screen",
            format!("{} tried to connect. Allow Screen Recording in Connected's Settings first.", peer.device_name),
        );
        let _ = writer.send(&Control::Rejected { reason: SCREEN_NOT_ALLOWED.into() }).await;
        writer.bye("rejected").await;
        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        conn.close(0u32.into(), b"rejected");
        return Ok(());
    }

    let id = st.sessions.next_id();
    let epoch = unattended_epoch();
    if key_status == KeyStatus::Match
        && let Some((permissions, was_unattended)) = take_resume(&peer)
    {
        // An unattended session resumes only while it could start afresh: unattended access
        // still on, a password still set, and this device and key still trusted. Otherwise
        // the connection is treated as a new request below.
        if was_unattended && !crate::unattended::may_resume(&st, &peer.device_id.to_string(), &peer.public_key) {
            tracing::warn!(peer = %peer.device_id, "not resuming the unattended session: access was withdrawn since");
        } else {
            tracing::info!(peer = %peer.device_id, "resuming a session whose connection was lost");
            drop(slot);
            run_session(app.clone(), conn, writer, messages, peer, permissions, id, was_unattended, epoch).await;
            return Ok(());
        }
    }

    // A controller whose user entered the unattended password says so at once. Wait briefly
    // for that before showing anyone a request (it also requires a pinned key on both sides).
    if key_status == KeyStatus::Match {
        match tokio::time::timeout(UNATTENDED_HELLO_WAIT, messages.recv()).await {
            Ok(Some(Ok(Control::UnattendedHello))) => {
                return unattended_flow(app.clone(), conn, writer, messages, peer, id, slot).await;
            }
            Ok(Some(Ok(_))) => {
                conn.close(0u32.into(), b"protocol");
                return Err("unexpected message before the request was decided".into());
            }
            Ok(_) => return Ok(()), // gone
            Err(_) => {}            // no password: an ordinary request
        }
    }

    let info = RequestInfo {
        id,
        device_id: peer.device_id.to_string(),
        device_id_formatted: peer.device_id.formatted(),
        device_name: peer.device_name.clone(),
        saved_name,
        fingerprint: peer.fingerprint(),
        address: peer.addr.ip().to_string(),
        key_status: match key_status {
            KeyStatus::New => "new",
            KeyStatus::Match => "known",
            KeyStatus::Changed => "changed",
        },
        expires_at: now_ms() + REQUEST_TIMEOUT.as_millis() as i64,
        can_trust: st.settings().unattended_enabled && key_status != KeyStatus::Changed,
        trusted: crate::unattended::is_trusted(&st, &peer.device_id.to_string(), &peer.public_key),
    };
    let (tx, rx) = oneshot::channel();
    if !st.sessions.add_pending(info.clone(), peer.addr.ip(), tx, MAX_PENDING) {
        tracing::warn!(addr = %peer.addr, "refused request: too many waiting for approval");
        conn.close(0u32.into(), b"busy");
        return Ok(());
    }
    tracing::info!(peer = %peer.device_id, addr = %peer.addr, key = info.key_status, "incoming connection request");
    let _ = app.emit_to("main", "incoming-request", &info);
    windows::show_main(&app);
    windows::request_attention(&app);

    enum Outcome {
        Decided(Decision),
        Withdrawn,
    }
    let outcome = tokio::select! {
        d = rx => Outcome::Decided(d.unwrap_or(Decision::Reject("The request was not answered".into()))),
        _ = tokio::time::sleep(REQUEST_TIMEOUT) => Outcome::Decided(Decision::Reject("No one answered the request in time".into())),
        _ = conn.closed() => Outcome::Withdrawn,
        _ = messages.recv() => Outcome::Withdrawn, // the controller cancelled (Bye) or misbehaved
    };
    st.sessions.remove_pending(id);
    let _ = app.emit_to("main", "request-closed", id);
    drop(slot); // decided: no longer counts as unapproved

    match outcome {
        Outcome::Withdrawn => {
            tracing::info!(peer = %peer.device_id, "request withdrawn");
            conn.close(0u32.into(), b"withdrawn");
            Ok(())
        }
        Outcome::Decided(Decision::Reject(reason)) => {
            {
                let db = st.db();
                if let Ok(h) = history::record_start(&db, peer.device_id, Some(&peer.device_name), Direction::Incoming) {
                    let _ = history::record_end(&db, h, "rejected", 0);
                }
            }
            let _ = writer.send(&Control::Rejected { reason }).await;
            writer.bye("rejected").await;
            // Give the message time to arrive before closing.
            let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
            conn.close(0u32.into(), b"rejected");
            Ok(())
        }
        Outcome::Decided(Decision::Accept { permissions, trust }) => {
            {
                let db = st.db();
                known_keys::pin(&db, peer.device_id, &peer.public_key).map_err(|e| e.to_string())?;
                let _ = devices::touch_connected(&db, peer.device_id);
            }
            if trust && key_status != KeyStatus::Changed {
                let label = info.saved_name.clone().unwrap_or_else(|| peer.device_name.clone());
                if let Err(e) = crate::unattended::trust(&st, &peer.device_id.to_string(), peer.public_key, &label) {
                    tracing::warn!("could not trust the device: {e}");
                }
            }
            run_session(app.clone(), conn, writer, messages, peer, permissions, id, false, 0).await;
            Ok(())
        }
    }
}

/// How long the host waits for an `UnattendedHello` before showing an ordinary request.
const UNATTENDED_HELLO_WAIT: Duration = Duration::from_millis(400);
/// The controller derives the key (Argon2id) before answering: allow for a slow machine.
const UNATTENDED_PROOF_TIMEOUT: Duration = Duration::from_secs(30);
/// What the controller is told on any refusal (it never learns which check failed).
const UNATTENDED_REFUSED: &str = "unattended access refused";

/// Unattended access: challenge, proof, then a session without anyone pressing Accept.
async fn unattended_flow(
    app: AppHandle,
    conn: Connection,
    mut writer: ControlWriter,
    mut messages: mpsc::Receiver<Result<Control, String>>,
    peer: Peer,
    id: u64,
    slot: Admitted<'static>,
) -> Result<(), String> {
    let st = app.state::<AppState>();
    // Taken before the password is checked: a withdrawal during the login voids the session.
    let epoch = unattended_epoch();
    let device = peer.device_id.to_string();
    let ip = peer.addr.ip();
    let who = format!("{} ({})", peer.device_name, peer.device_id.formatted());

    let refuse = |why: String| {
        let (app, conn, peer) = (app.clone(), conn.clone(), peer.clone());
        async move {
            tracing::warn!(peer = %peer.device_id, addr = %peer.addr, "unattended access refused: {why}");
            {
                let st = app.state::<AppState>();
                let db = st.db();
                if let Ok(h) = history::record_start(&db, peer.device_id, Some(&peer.device_name), Direction::Incoming) {
                    let _ = history::record_end(&db, h, "rejected", 0);
                }
            }
            (conn, why)
        }
    };
    let finish = |mut writer: ControlWriter, conn: Connection| async move {
        let _ = writer.send(&Control::Rejected { reason: UNATTENDED_REFUSED.into() }).await;
        writer.bye("rejected").await;
        let _ = tokio::time::timeout(Duration::from_secs(3), conn.closed()).await;
        conn.close(0u32.into(), b"rejected");
    };

    let (challenge, delay) = match crate::unattended::challenge(&st, &device, &peer.public_key, ip) {
        Ok(c) => c,
        Err(e) => {
            if matches!(e, opendesk_access::AccessError::Locked { .. } | opendesk_access::AccessError::KeyMismatch) {
                crate::notify::show("Unattended access blocked", format!("{who} was refused: {e}."));
            }
            let (conn, _) = refuse(e.to_string()).await;
            finish(writer, conn).await;
            return Ok(());
        }
    };
    // Global back-off after recent failures (slows down guessing across devices).
    tokio::time::sleep(delay).await;
    let msg = Control::UnattendedChallenge {
        salt: hex::encode(challenge.salt),
        m_kib: challenge.params.m_kib,
        t: challenge.params.t,
        p: challenge.params.p,
    };
    if writer.send(&msg).await.is_err() {
        return Ok(());
    }
    let proof = match tokio::time::timeout(UNATTENDED_PROOF_TIMEOUT, messages.recv()).await {
        Ok(Some(Ok(Control::UnattendedProof { proof }))) => hex::decode(proof).unwrap_or_default(),
        _ => {
            let (conn, _) = refuse("no proof".into()).await;
            finish(writer, conn).await;
            return Ok(());
        }
    };
    let exporter = session::exporter(&conn).map_err(|e| e.to_string())?;
    if let Err(e) = crate::unattended::verify(&st, &device, &peer.public_key, ip, &exporter, &proof) {
        crate::notify::show(
            "Wrong unattended password",
            format!("{who} tried to connect with a wrong password. Repeated attempts are blocked."),
        );
        let (conn, _) = refuse(e.to_string()).await;
        finish(writer, conn).await;
        return Ok(());
    }
    drop(slot);
    {
        let db = st.db();
        let _ = known_keys::pin(&db, peer.device_id, &peer.public_key);
        let _ = devices::touch_connected(&db, peer.device_id);
    }
    tracing::info!(peer = %peer.device_id, addr = %peer.addr, "unattended session accepted");
    crate::notify::show(
        "Unattended session started",
        format!("{who} connected with the unattended password. Use the red bar or Settings to end it."),
    );
    let permissions = crate::unattended::session_permissions(&st);
    run_session(app.clone(), conn, writer, messages, peer, permissions, id, true, epoch).await;
    Ok(())
}

/// Held keys and buttons are released after this long without any input from the controller.
const INPUT_IDLE_RELEASE: Duration = Duration::from_secs(5);

#[allow(clippy::too_many_arguments)]
async fn run_session(
    app: AppHandle,
    conn: Connection,
    mut writer: ControlWriter,
    mut messages: mpsc::Receiver<Result<Control, String>>,
    peer: Peer,
    permissions: Permissions,
    id: u64,
    unattended: bool,
    epoch: u64,
) {
    let st = app.state::<AppState>();
    let session_start = Instant::now();
    if let Err(e) = writer.send(&Control::Accepted { permissions }).await {
        tracing::info!("controller left before the session started: {e}");
        return;
    }
    let history_id =
        history::record_start(&st.db(), peer.device_id, Some(&peer.device_name), Direction::Incoming).ok();

    // Share the primary monitor first; the controller can switch (SelectMonitor).
    let mons = monitors::list();
    let initial = monitors::initial(&mons);
    let initial_id = initial.map(|m| m.device_name.clone()).unwrap_or_default();
    let initial_rect = initial.map(monitors::rect).unwrap_or_else(primary_monitor_rect);
    let described = monitors::describe(&mons);
    if !initial_id.is_empty() {
        let _ = writer.send(&Control::Monitors { monitors: described.clone(), current: initial_id.clone() }).await;
    }
    let (monitor_tx, monitor_rx) = watch::channel(initial_id.clone());
    let (quality_tx, quality_rx) = watch::channel(Quality::default());

    let shutdown = Shutdown::new();
    let (perm_tx, mut perm_rx) = watch::channel(permissions);
    let info = SessionInfo {
        id,
        role: Role::Host,
        peer_device_id: peer.device_id.to_string(),
        peer_device_id_formatted: peer.device_id.formatted(),
        peer_name: peer.device_name.clone(),
        peer_fingerprint: peer.fingerprint(),
        address: peer.addr.ip().to_string(),
        started_at: now_ms(),
        permissions,
        monitors: described,
        monitor: (!initial_id.is_empty()).then(|| initial_id.clone()),
        audio_muted: false,
        system_keys: false,
        unattended,
        quality: Quality::default(),
        cmd_as_ctrl: None,
        system_keys_permission: true,
    };
    st.sessions.insert(info, shutdown.clone(), SessionControl::Host { permissions: perm_tx });
    // Unattended access withdrawn between the login and now: the withdrawal's sweep may have
    // missed this session, so end it here.
    if unattended && epoch != unattended_epoch() {
        shutdown.trigger("Unattended access was withdrawn");
    }
    if !windows::refresh_indicator(&app) {
        // Fail closed: no visible "being controlled" notice means no session (and nothing
        // has been captured yet).
        let reason = "This computer could not show its 'being controlled' notice, so the session was ended";
        st.sessions.remove(id);
        if let Some(h) = history_id {
            let _ = history::record_end(&st.db(), h, "failed", 0);
        }
        let writer = AsyncMutex::new(writer);
        super::say_goodbye(&conn, &writer, reason).await;
        let _ = app.emit("sessions-changed", ());
        tracing::error!(session = id, "{reason}");
        return;
    }
    let _ = app.emit("sessions-changed", ());
    tracing::info!(session = id, peer = %peer.device_id, "host session started");
    if (permissions.mouse || permissions.keyboard) && !platform::permissions().input {
        // macOS drops injected input without Accessibility: say why control won't work.
        crate::notify::show(
            "Mouse and keyboard control is blocked",
            "Allow Accessibility for Connected in Settings so the other computer can control this one.".to_string(),
        );
    }

    let writer = Arc::new(AsyncMutex::new(writer));
    let stop = Arc::new(AtomicBool::new(false));
    let keyframe = Arc::new(AtomicBool::new(false));
    let (frame_tx, mut frame_rx) = mpsc::channel::<(EncodedFrame, u64)>(2);
    let started = Instant::now();
    let pacer = Arc::new(std::sync::Mutex::new(FramePacer::new()));
    let encoder = {
        let (stop, keyframe, pacer) = (stop.clone(), keyframe.clone(), pacer.clone());
        tokio::task::spawn_blocking(move || encode_loop(stop, keyframe, frame_tx, started, monitor_rx, quality_rx, pacer))
    };

    let video = async {
        let mut stream = conn.open_uni().await.map_err(|e| e.to_string())?;
        while let Some((f, ts)) = frame_rx.recv().await {
            let header = VideoFrameHeader {
                len: f.data.len() as u32,
                keyframe: f.keyframe,
                width: f.width as u16,
                height: f.height as u16,
                timestamp_us: ts,
            };
            session::write_video_frame(&mut stream, header, &f.data).await.map_err(|e| e.to_string())?;
            lock_pacer(&pacer).on_sent(ts, f.data.len(), Instant::now());
        }
        let _ = stream.finish();
        Ok::<(), String>(())
    };
    // Polled by reference so it outlives the select below: dropping it would finish the video
    // stream before `Bye` is sent, and the controller would report "stopped sharing" instead.
    tokio::pin!(video);

    let files = super::files::receive_loop(app.clone(), conn.clone(), id, perm_rx.clone());

    let control = async {
        let mut injector = Injector::new(Translator::new(initial_rect, virtual_desktop_rect()), platform::sink());
        let (mut clip, mut copied) = ClipboardSync::new();
        clip.set_enabled(perm_rx.borrow().clipboard);
        let mut sound = HostAudio::new(conn.clone());
        sound.set_enabled(perm_rx.borrow().audio);
        // Ctrl+Alt+Del is honoured at most once per SAS_INTERVAL; extra requests are dropped.
        let mut last_sas: Option<Instant> = None;
        // Held keys repeat while held, so silence from the controller means it stalled (or
        // its window lost a key-up): release everything rather than leave a key stuck down.
        let idle = tokio::time::sleep(INPUT_IDLE_RELEASE);
        tokio::pin!(idle);
        // Windows blocks input into apps run as administrator (UIPI). Tell the controller once
        // per such window, so a frozen mouse has an explanation.
        let mut elevated_check = tokio::time::interval(ELEVATED_CHECK_EVERY);
        elevated_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last_elevated: Option<isize> = None;
        loop {
            tokio::select! {
                () = &mut idle => {
                    injector.release_all();
                    idle.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(3600));
                }
                _ = elevated_check.tick() => {
                    let p = *perm_rx.borrow();
                    platform::want_helper(injector.sink_mut(), p.mouse || p.keyboard);
                    let now = if (p.mouse || p.keyboard) && !platform::reaches_elevated(injector.sink_mut()) {
                        platform::elevated_foreground()
                    } else {
                        None
                    };
                    if now.is_some() && now != last_elevated {
                        tracing::info!(session = id, "the window in front runs as administrator; remote input can't reach it");
                        let notice = Control::HostNotice { notice: opendesk_proto::NOTICE_ELEVATED_WINDOW.into() };
                        if writer.lock().await.send(&notice).await.is_err() {
                            return "The connection was lost".to_string();
                        }
                    }
                    last_elevated = now;
                }
                Some(text) = copied.recv() => {
                    if perm_rx.borrow().clipboard
                        && writer.lock().await.send(&Control::Clipboard { text }).await.is_err()
                    {
                        return "The connection was lost".to_string();
                    }
                }
                msg = messages.recv() => match msg {
                    Some(Ok(Control::Clipboard { text })) => {
                        if perm_rx.borrow().clipboard {
                            clipboard::apply_remote(text);
                        }
                    }
                    Some(Ok(Control::Input { event })) => {
                        idle.as_mut().reset(tokio::time::Instant::now() + INPUT_IDLE_RELEASE);
                        let p = *perm_rx.borrow();
                        let allowed = match &event {
                            InputEvent::Key { .. } => p.keyboard,
                            InputEvent::ReleaseAll => true,
                            _ => p.mouse,
                        };
                        // Remote input may never operate Connected itself (the indicator's
                        // permission toggles, request dialogs, settings): see aimed_at_own_window.
                        if allowed {
                            if injector.aimed_at_own_window(&event, &platform::PROBE) {
                                tracing::debug!(session = id, "dropped remote input aimed at a Connected window");
                            } else {
                                injector.inject(&event);
                            }
                        }
                    }
                    Some(Ok(Control::RequestKeyframe)) => keyframe.store(true, Ordering::Relaxed),
                    Some(Ok(Control::SendSas)) => {
                        // Checked now, not at session start: a revoke or switch-off since then blocks it.
                        let keyboard = perm_rx.borrow().keyboard;
                        let still_on = app.state::<AppState>().settings().unattended_enabled;
                        let too_soon = last_sas.is_some_and(|t| t.elapsed() < SAS_INTERVAL);
                        if too_soon {
                            tracing::info!(session = id, "ignored Ctrl+Alt+Del: requested again too soon");
                        } else if unattended && keyboard && still_on {
                            last_sas = Some(Instant::now());
                            tracing::info!(session = id, "Ctrl+Alt+Del requested by the controller");
                            let name = peer.device_name.clone();
                            tauri::async_runtime::spawn_blocking(move || match crate::service::send_sas() {
                                Ok(()) => crate::notify::show("Ctrl+Alt+Del", format!("{name} pressed Ctrl+Alt+Del on this PC.")),
                                Err(e) => tracing::warn!("Ctrl+Alt+Del not sent: {e}"),
                            });
                        } else {
                            tracing::warn!(session = id, unattended, keyboard, still_on, "refused Ctrl+Alt+Del");
                        }
                    }
                    Some(Ok(Control::VideoAck { timestamp_us })) => lock_pacer(&pacer).on_ack(timestamp_us, Instant::now()),
                    Some(Ok(Control::SetQuality { quality })) => {
                        quality_tx.send_if_modified(|q| std::mem::replace(q, quality) != quality);
                    }
                    Some(Ok(Control::SelectMonitor { id: wanted })) => {
                        let list = monitors::list();
                        let Some(m) = monitors::find(&list, &wanted) else {
                            tracing::info!(monitor = %wanted, "controller asked for a monitor that no longer exists");
                            continue;
                        };
                        // Nothing stays held across the switch, and input lands on the new screen.
                        injector.release_all();
                        let desktop = virtual_desktop_rect();
                        injector.set_target(monitors::rect(m), desktop);
                        platform::retarget(injector.sink_mut(), desktop);
                        monitor_tx.send_replace(wanted.clone());
                        let described = monitors::describe(&list);
                        if let Some(info) = app.state::<AppState>().sessions.note_monitors(id, described.clone(), wanted.clone()) {
                            let _ = app.emit("session-updated", info);
                        }
                        // The indicator follows the shared screen.
                        if !windows::refresh_indicator(&app) {
                            return "This computer could not show its 'being controlled' notice".to_string();
                        }
                        let msg = Control::Monitors { monitors: described, current: wanted };
                        if writer.lock().await.send(&msg).await.is_err() {
                            return "The connection was lost".to_string();
                        }
                    }
                    Some(Ok(Control::Bye { reason })) => return super::peer_said_bye(&conn, &reason),
                    Some(Ok(other)) => {
                        tracing::warn!(?other, "unexpected control message");
                        return "The other computer sent an invalid message".to_string();
                    }
                    Some(Err(e)) => return super::reader_error(&e),
                    None => return "The connection was lost".to_string(),
                },
                changed = perm_rx.changed() => {
                    if changed.is_err() {
                        return "Session ended".to_string();
                    }
                    let p = *perm_rx.borrow_and_update();
                    // Revocation takes effect before the controller is even told.
                    injector.release_all();
                    clip.set_enabled(p.clipboard);
                    sound.set_enabled(p.audio);
                    if writer.lock().await.send(&Control::PermissionsChanged { permissions: p }).await.is_err() {
                        return "The connection was lost".to_string();
                    }
                }
            }
        }
        // The injector is dropped here, releasing anything still held.
    };

    let mut by_user = false;
    let reason = tokio::select! {
        r = shutdown.wait() => { by_user = true; r }
        e = conn.closed() => close_reason(&e),
        () = files => unreachable!("the file receiver runs until dropped"),
        r = &mut video => match r { Ok(()) => "Screen sharing stopped".into(), Err(e) => format!("Video stream failed: {e}") },
        r = control => r,
        r = encoder => match r {
            Ok(Ok(())) => "Screen sharing stopped".into(),
            Ok(Err(e)) => e,
            Err(e) => format!("Screen sharing crashed: {e}"),
        },
    };

    stop.store(true, Ordering::Relaxed);
    super::files::cancel_session(id);
    let lost = !by_user
        && matches!(conn.close_reason(), Some(quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset));
    if lost {
        grant_resume(&peer, *perm_rx.borrow(), unattended, epoch);
        tracing::info!(session = id, "connection lost; the controller may resume within {}s", RESUME_WINDOW.as_secs());
    }
    super::say_goodbye(&conn, &writer, &reason).await;
    let reason = super::with_version_hint(reason, &peer.app_version, session_start.elapsed());
    st.sessions.note_ended(id, &reason);
    if let Some(h) = history_id {
        let _ = history::record_end(&st.db(), h, "ended", 0);
    }
    st.sessions.remove(id);
    let _ = windows::refresh_indicator(&app);
    let _ = app.emit("sessions-changed", ());
    let _ = app.emit("session-ended", SessionEnded { id, reason: reason.clone() });
    tracing::info!(session = id, %reason, "host session ended");
    if unattended && !lost {
        crate::notify::show("Unattended session ended", format!("{} is no longer connected.", peer.device_name));
    }
}

/// Capture → convert → encode, on a blocking thread. Sends at most `FPS` frames per second
/// and waits for the network (backpressure) instead of queueing stale frames.
fn encode_loop(
    stop: Arc<AtomicBool>,
    keyframe: Arc<AtomicBool>,
    tx: mpsc::Sender<(EncodedFrame, u64)>,
    started: Instant,
    mut monitor: watch::Receiver<String>,
    mut quality: watch::Receiver<Quality>,
    pacer: Arc<std::sync::Mutex<FramePacer>>,
) -> Result<(), String> {
    // Opens the monitor with this device name, or the primary if it is gone (or unknown).
    let open = |id: &str| {
        let list = monitors::list();
        match monitors::find(&list, id) {
            // Retina/5K screens are captured scaled down on the GPU (macOS); Windows: native.
            Some(m) => ScreenCapture::monitor_scaled(m.index, FPS, DEFAULT_MAX_SIDE, DEFAULT_MAX_SIDE),
            None => ScreenCapture::primary(FPS),
        }
        .map_err(|e| e.to_string())
    };
    let mut capture = open(&monitor.borrow_and_update().clone())?;
    let mut encoder: Option<H264Encoder> = None;
    let mut fallbacks = 0;
    let mut last: Option<CapturedFrame> = None;
    let mut stats = EncodeStats::new();
    let mut q = *quality.borrow_and_update();
    let mut last_ts = 0u64;
    // Replaced whenever the encoder is (re)created, at that encoder's rate.
    let mut rate = RateController::new(0, 0);
    while !stop.load(Ordering::Relaxed) {
        stats.maybe_log(&pacer, encoder.as_ref().map(|e| e.bitrate() / 1000));
        if quality.has_changed().unwrap_or(false) {
            q = *quality.borrow_and_update();
            tracing::info!(?q, "picture quality changed");
            // A new encoder (bitrate, maybe size) starts with a keyframe.
            encoder = None;
            keyframe.store(true, Ordering::Relaxed);
        }
        if monitor.has_changed().unwrap_or(false) {
            let id = monitor.borrow_and_update().clone();
            tracing::info!(monitor = %id, "switching shared monitor");
            drop(capture);
            capture = open(&id)?;
            last = None;
            // A new size makes a new encoder (which starts with a keyframe); same size needs one too.
            keyframe.store(true, Ordering::Relaxed);
        }
        // The link hasn't caught up with what was already sent: capture nothing yet rather
        // than queue a stale frame. Nothing is encoded, so no keyframe is needed afterwards.
        if !lock_pacer(&pacer).may_send(Instant::now()) {
            std::thread::sleep(Duration::from_millis(4));
            continue;
        }
        let fresh = capture.frames().take(Duration::from_millis(100)).map_err(|e| e.to_string())?;
        let force = keyframe.swap(false, Ordering::Relaxed);
        let frame = match (fresh, force) {
            (Some(f), _) => f,
            // The screen is static but the viewer needs a keyframe: re-encode the last frame.
            (None, true) => match last.take() {
                Some(f) => f,
                None => {
                    keyframe.store(true, Ordering::Relaxed);
                    continue;
                }
            },
            (None, false) => continue,
        };
        let t0 = Instant::now();
        let (i420, w, h) = bgra_to_i420(&frame.data, frame.width, frame.height, q.max_width());
        let t1 = Instant::now();
        if encoder.as_ref().map(|e| e.dimensions()) != Some((w, h)) {
            tracing::info!(w, h, "starting H.264 encoder");
            let bitrate = (u64::from(default_bitrate(w, h, FPS)) * u64::from(q.bitrate_percent()) / 100) as u32;
            let e = H264Encoder::new(w, h, FPS, bitrate).map_err(|e| e.to_string())?;
            tracing::info!(backend = e.backend(), hardware = e.is_hardware(), "H.264 encoder ready");
            fallbacks = e.fallbacks();
            // Created at the quality's top rate; the link only ever moves it below that.
            rate = RateController::new(bitrate, MIN_BITRATE);
            encoder = Some(e);
        }
        let enc = encoder.as_mut().expect("encoder just created");
        if enc.fallbacks() != fallbacks {
            fallbacks = enc.fallbacks();
            tracing::warn!(backend = enc.backend(), fallbacks, "H.264 encoder fell back to another backend");
        }
        if force {
            enc.request_keyframe();
        }
        let stats_now = lock_pacer(&pacer).stats();
        if let Some(bps) = rate.update(Instant::now(), stats_now) {
            match enc.set_bitrate(bps) {
                Ok(()) => tracing::debug!(kbps = bps / 1000, "video bitrate adapted to the link"),
                Err(e) => tracing::warn!("could not change the video bitrate: {e}"),
            }
        }
        let encoded = enc.encode(i420).map_err(|e| e.to_string())?;
        stats.record(t1 - t0, t1.elapsed(), encoded.is_some());
        if let Some(out) = encoded {
            // Strictly increasing (a re-encoded old frame keeps the order): the viewer's
            // acknowledgements are by timestamp.
            let ts = (frame.captured_at.saturating_duration_since(started).as_micros() as u64).max(last_ts + 1);
            last_ts = ts;
            if tx.blocking_send((out, ts)).is_err() {
                break;
            }
        }
        last = Some(frame);
    }
    Ok(())
}

fn lock_pacer(p: &std::sync::Mutex<FramePacer>) -> std::sync::MutexGuard<'_, FramePacer> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

/// Debug-level pipeline timings, logged every few seconds (`RUST_LOG=opendesk_lib=debug`).
struct EncodeStats {
    since: Instant,
    frames: u32,
    sent: u32,
    convert: Duration,
    encode: Duration,
}

impl EncodeStats {
    const PERIOD: Duration = Duration::from_secs(5);

    fn new() -> Self {
        Self { since: Instant::now(), frames: 0, sent: 0, convert: Duration::ZERO, encode: Duration::ZERO }
    }

    fn record(&mut self, convert: Duration, encode: Duration, sent: bool) {
        self.frames += 1;
        self.sent += u32::from(sent);
        self.convert += convert;
        self.encode += encode;
    }

    fn maybe_log(&mut self, pacer: &std::sync::Mutex<FramePacer>, bitrate_kbps: Option<u32>) {
        let elapsed = self.since.elapsed();
        if elapsed < Self::PERIOD {
            return;
        }
        if self.frames > 0 {
            let n = self.frames;
            let p = lock_pacer(pacer).stats();
            tracing::debug!(
                fps = format!("{:.1}", f64::from(n) / elapsed.as_secs_f64()),
                sent = self.sent,
                convert_ms = format!("{:.1}", self.convert.as_secs_f64() * 1000.0 / f64::from(n)),
                encode_ms = format!("{:.1}", self.encode.as_secs_f64() * 1000.0 / f64::from(n)),
                gate_waits = p.waits,
                kbps = bitrate_kbps,
                in_flight = p.in_flight,
                rtt_ms = p.last_rtt.map(|d| d.as_millis()),
                min_rtt_ms = p.min_rtt.map(|d| d.as_millis()),
                "encode pipeline"
            );
        }
        *self = Self::new();
    }
}
