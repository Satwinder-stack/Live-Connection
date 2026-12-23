//! One benchmark run: produce → encode → send → receive, then the numbers.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opendesk_capture::Scaler;
use opendesk_codec::{Backend, H264Encoder, MIN_BITRATE, bgra_to_i420, default_bitrate};
use opendesk_proto::VideoFrameHeader;
use opendesk_transport::pacing::{FramePacer, PacerStats, RateController};
use opendesk_transport::session::{read_video_frame, write_video_frame};
use tokio::sync::{mpsc, watch};

use crate::args::{BackendChoice, Run};
use crate::frames::FrameSource;
use crate::net::Link;
use crate::report::{Phase, RunResult, Segment};
use crate::stats::{bitrate_bps, ms, rate, summarize};

/// An encoded frame on its way to the network.
struct Encoded {
    data: Vec<u8>,
    keyframe: bool,
    width: u32,
    height: u32,
    /// Capture time, µs since the run started.
    ts_us: u64,
}

/// What the host-side thread measured.
#[derive(Default)]
struct Produced {
    encoder: String,
    startup_ms: f64,
    hardware: bool,
    fallbacks: u32,
    generated: u64,
    /// Frames the source produced while the pipeline was still busy (never encoded).
    missed: u64,
    /// Frames never captured because the pacer held them back (viewer acks lagging).
    paced_skips: u64,
    /// Frames the encoder chose not to output.
    encoder_skipped: u64,
    encoded: u64,
    keyframes: u64,
    /// One per `--bitrate-steps` value.
    segments: Vec<Segment>,
    /// With adaptation: the rate at the end, the lowest it went, and how many changes.
    rate_final: Option<u32>,
    rate_min: Option<u32>,
    rate_changes: u64,
    /// With adaptation: (seconds since start, new rate) for the start and every change.
    rate_trace: Vec<(f64, u32)>,
    /// `--capture-scale`: time to shrink each frame.
    scale_ms: Vec<f64>,
    convert_ms: Vec<f64>,
    encode_ms: Vec<f64>,
    sizes: Vec<f64>,
    bytes: u64,
    elapsed: Duration,
}

/// What the controller side measured.
#[derive(Default)]
struct Received {
    frames: u64,
    bytes: u64,
    latency_ms: Vec<f64>,
    /// Capture time of each received frame, seconds since start (same order as latency_ms).
    captured_s: Vec<f64>,
    last_at: Duration,
}

fn backends(choice: BackendChoice) -> &'static [Backend] {
    match choice {
        BackendChoice::Auto => &Backend::AUTO,
        BackendChoice::OpenH264 => &[Backend::OpenH264],
        BackendChoice::MediaFoundation => &[
            Backend::MediaFoundationHardware,
            Backend::MediaFoundationSoftware,
        ],
        BackendChoice::MediaFoundationHardware => &[Backend::MediaFoundationHardware],
        BackendChoice::MediaFoundationSoftware => &[Backend::MediaFoundationSoftware],
    }
}

/// How long the producer waits before asking the pacer again, as the app's host loop does.
const PACER_RETRY: Duration = Duration::from_millis(4);

/// The pacer shared by the producer (`may_send`), the sender (`on_sent`) and the ack reader
/// (`on_ack`).
type SharedPacer = Arc<Mutex<FramePacer>>;

fn lock(p: &SharedPacer) -> std::sync::MutexGuard<'_, FramePacer> {
    p.lock().unwrap_or_else(|e| e.into_inner())
}

/// Frames encoded (and discarded) before the clock starts, so one-off start-up costs
/// (hardware activation, first-frame allocation) are reported separately.
const WARMUP_FRAMES: usize = 3;

/// The encoder and frame source, created and warmed up before the measured run.
struct Prepared {
    encoder: H264Encoder,
    source: FrameSource,
    /// With `--capture-scale`, when the frames exceed it: the capture's downscaler.
    scaler: Option<Scaler>,
    startup_ms: f64,
}

/// The frame as the encoder gets it: shrunk into `buf` with a scaler, else as generated.
fn scaled<'a>(
    scaler: Option<&Scaler>,
    frame: &'a [u8],
    width: u32,
    buf: &'a mut Vec<u8>,
) -> &'a [u8] {
    match scaler {
        Some(s) => {
            s.scale(frame, width as usize * 4, buf);
            buf
        }
        None => frame,
    }
}

fn prepare(run: &Run) -> Result<Prepared, String> {
    let t = Instant::now();
    let mut source = FrameSource::new(run.width, run.height, run.content, 1);
    let (w, h) = run.encoded_size();
    let scaler =
        ((w, h) != (run.width, run.height)).then(|| Scaler::new(run.width, run.height, w, h));
    // The app creates the encoder at its full rate and adapts downwards; steps above this
    // raise the Media Foundation peak, which costs a keyframe there.
    let bitrate = default_bitrate(w, h, run.fps);
    let mut encoder = H264Encoder::with_backends(w, h, run.fps, bitrate, backends(run.backend))
        .map_err(|e| e.to_string())?;
    let mut buf = Vec::new();
    for _ in 0..WARMUP_FRAMES {
        let frame = scaled(scaler.as_ref(), source.next_frame(), run.width, &mut buf);
        let (i420, _, _) = bgra_to_i420(frame, w, h, w);
        encoder.encode(i420).map_err(|e| e.to_string())?;
    }
    // The measured stream starts with a keyframe, as a real session does.
    encoder.request_keyframe();
    Ok(Prepared {
        encoder,
        source,
        scaler,
        startup_ms: ms(t.elapsed()),
    })
}

/// The host side, on a blocking thread: paced like a capturer at `run.fps`. When the
/// pipeline falls behind, frames that came due meanwhile are skipped (counted as missed),
/// as screen capture would only hand over the newest picture. With a pacer, a frame is only
/// captured once `may_send` allows it; slots that pass while waiting count as paced skips.
fn produce(
    run: Run,
    prepared: Prepared,
    start: Instant,
    pacer: Option<SharedPacer>,
    tx: mpsc::Sender<Encoded>,
) -> Result<Produced, String> {
    let (w, h) = run.encoded_size();
    let Prepared {
        mut encoder,
        mut source,
        scaler,
        startup_ms,
    } = prepared;
    let mut buf = Vec::new();
    let mut p = Produced {
        encoder: encoder.backend().to_owned(),
        hardware: encoder.is_hardware(),
        startup_ms,
        ..Default::default()
    };
    let interval = Duration::from_secs(1) / run.fps;
    let total = u64::from(run.fps) * run.seconds;
    let end = start + Duration::from_secs(run.seconds);
    let steps = &run.bitrate_steps;
    let mut segment = None;
    // As the app does: the encoder starts at its top rate and the controller only moves it
    // below that.
    let mut rate = pacer
        .as_ref()
        .filter(|_| run.adapt)
        .map(|_| RateController::new(encoder.bitrate(), MIN_BITRATE));
    if let Some(r) = &rate {
        p.rate_final = Some(r.target());
        p.rate_min = Some(r.target());
        p.rate_trace.push((0.0, r.target()));
    }
    let mut next = 0u64;
    while next < total {
        // Equal parts of the run, one per step, switched at frame-slot boundaries.
        let wanted = (!steps.is_empty()).then(|| (next * steps.len() as u64 / total) as usize);
        if wanted != segment
            && let Some(i) = wanted
        {
            let accepted = encoder.set_bitrate(steps[i]).is_ok();
            p.segments.push(Segment {
                target_kbps: steps[i] / 1000,
                encoded_mbps: 0.0,
                frames: 0,
                keyframes: 0,
                accepted,
            });
            segment = wanted;
        }
        let due = start + interval * next as u32;
        let now = Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
        let mut held = false;
        if let Some(pacer) = &pacer {
            while !lock(pacer).may_send(Instant::now()) {
                held = true;
                if Instant::now() >= end {
                    break;
                }
                std::thread::sleep(PACER_RETRY);
            }
        }
        if let (Some(rate), Some(pacer)) = (&mut rate, &pacer) {
            let stats = lock(pacer).stats();
            if let Some(bps) = rate.update(Instant::now(), stats) {
                if encoder.set_bitrate(bps).is_ok() {
                    p.rate_changes += 1;
                }
                p.rate_trace.push((start.elapsed().as_secs_f64(), bps));
                p.rate_final = Some(bps);
                p.rate_min = p.rate_min.map(|m| m.min(bps));
            }
        }
        let current = (start.elapsed().as_secs_f64() * f64::from(run.fps)) as u64;
        if current > next {
            let passed = current.min(total) - next;
            if held {
                p.paced_skips += passed;
            } else {
                p.missed += passed;
            }
            next = current;
            if next >= total {
                break;
            }
        }
        let bgra = source.next_frame();
        let captured = Instant::now();
        // In the app the downscale runs on the capture thread before the frame is handed
        // over; here it is timed on its own and counts towards end-to-end latency.
        let bgra = scaled(scaler.as_ref(), bgra, run.width, &mut buf);
        let shrunk = Instant::now();
        if scaler.is_some() {
            p.scale_ms.push(ms(shrunk - captured));
        }
        let (i420, ow, oh) = bgra_to_i420(bgra, w, h, w);
        let converted = Instant::now();
        let out = encoder.encode(i420).map_err(|e| e.to_string())?;
        let encoded = Instant::now();
        p.generated += 1;
        p.convert_ms.push(ms(converted - shrunk));
        p.encode_ms.push(ms(encoded - converted));
        match out {
            Some(f) => {
                p.encoded += 1;
                p.keyframes += u64::from(f.keyframe);
                if let Some(s) = p.segments.last_mut() {
                    s.frames += 1;
                    s.keyframes += u64::from(f.keyframe);
                    // Bytes for now; turned into Mbit/s at the end.
                    s.encoded_mbps += f.data.len() as f64;
                }
                p.bytes += f.data.len() as u64;
                p.sizes.push(f.data.len() as f64 / 1024.0);
                let frame = Encoded {
                    data: f.data,
                    keyframe: f.keyframe,
                    width: ow,
                    height: oh,
                    ts_us: (captured - start).as_micros() as u64,
                };
                if tx.blocking_send(frame).is_err() {
                    break;
                }
            }
            None => p.encoder_skipped += 1,
        }
        next += 1;
    }
    p.elapsed = start.elapsed();
    if !p.segments.is_empty() {
        let part = run.seconds as f64 / p.segments.len() as f64;
        for s in &mut p.segments {
            s.encoded_mbps = s.encoded_mbps * 8.0 / part / 1e6;
        }
    }
    p.fallbacks = encoder.fallbacks();
    if p.fallbacks > 0 {
        p.encoder = format!("{} (after {} fallback(s))", encoder.backend(), p.fallbacks);
    }
    Ok(p)
}

/// The controller side: reads frames and, with `acks`, acknowledges each one's timestamp.
async fn receive(
    conn: quinn::Connection,
    start: Instant,
    acks: Option<watch::Sender<u64>>,
) -> Result<Received, String> {
    let mut stream = conn.accept_uni().await.map_err(|e| e.to_string())?;
    let mut r = Received::default();
    while let Some((header, data)) = read_video_frame(&mut stream)
        .await
        .map_err(|e| e.to_string())?
    {
        if let Some(acks) = &acks {
            acks.send_replace(header.timestamp_us);
        }
        let now = start.elapsed();
        r.frames += 1;
        r.bytes += data.len() as u64;
        r.latency_ms.push(ms(
            now.saturating_sub(Duration::from_micros(header.timestamp_us))
        ));
        r.captured_s.push(header.timestamp_us as f64 / 1e6);
        r.last_at = now;
    }
    Ok(r)
}

/// Controller → host: the newest fully received timestamp, as u64 LE on a stream the
/// controller opens (bidirectional, like the app's control stream: hosts accept no incoming
/// unidirectional streams). A watch channel coalesces: if the stream backs up, only the newest
/// value is written next.
async fn send_acks(conn: quinn::Connection, mut acks: watch::Receiver<u64>) -> Result<(), String> {
    let (mut stream, _unused) = conn.open_bi().await.map_err(|e| e.to_string())?;
    while acks.changed().await.is_ok() {
        let ts = *acks.borrow_and_update();
        if stream.write_all(&ts.to_le_bytes()).await.is_err() {
            break; // the host has gone; the run is over
        }
    }
    let _ = stream.finish();
    Ok(())
}

/// Host side of the acks: feeds each one to the pacer.
async fn read_acks(conn: quinn::Connection, pacer: SharedPacer) {
    let Ok((_unused, mut stream)) = conn.accept_bi().await else {
        return;
    };
    let mut buf = [0u8; 8];
    while stream.read_exact(&mut buf).await.is_ok() {
        lock(&pacer).on_ack(u64::from_le_bytes(buf), Instant::now());
    }
}

/// Runs one configuration.
pub async fn run(run: &Run) -> Result<RunResult, String> {
    let link = if run.network {
        Some(Link::open(run.preset.as_deref()).await?)
    } else {
        None
    };
    let prepared = {
        let run = run.clone();
        tokio::task::spawn_blocking(move || prepare(&run))
            .await
            .map_err(|e| e.to_string())??
    };
    let pacer = (run.network && run.pacing).then(|| Arc::new(Mutex::new(FramePacer::new())));
    let (tx, mut rx) = mpsc::channel::<Encoded>(2);
    let start = Instant::now();
    // --preset-schedule: switch netsim's preset at each phase boundary.
    let scheduler = match (link.as_ref().and_then(Link::proxy), run.schedule.len() > 1) {
        (Some(proxy), true) => {
            let schedule = run.schedule.clone();
            Some(tokio::spawn(async move {
                let mut at = Duration::ZERO;
                for (i, (name, secs)) in schedule.iter().enumerate() {
                    if i > 0 {
                        tokio::time::sleep_until((start + at).into()).await;
                        if let Some((up, down)) = crate::net::impairments(name) {
                            proxy.set_impairment(up, down);
                        }
                    }
                    at += Duration::from_secs(*secs);
                }
            }))
        }
        _ => None,
    };
    let producer = {
        let run = run.clone();
        let pacer = pacer.clone();
        tokio::task::spawn_blocking(move || produce(run, prepared, start, pacer, tx))
    };

    let received = match &link {
        Some(link) => {
            let ack_tx = pacer.as_ref().map(|pacer| {
                let (ack_tx, ack_rx) = watch::channel(0u64);
                tokio::spawn(send_acks(link.controller.clone(), ack_rx));
                tokio::spawn(read_acks(link.host.clone(), pacer.clone()));
                ack_tx
            });
            let receiver = tokio::spawn(receive(link.controller.clone(), start, ack_tx));
            let mut send = link.host.open_uni().await.map_err(|e| e.to_string())?;
            while let Some(f) = rx.recv().await {
                let header = VideoFrameHeader {
                    len: f.data.len() as u32,
                    keyframe: f.keyframe,
                    width: f.width as u16,
                    height: f.height as u16,
                    timestamp_us: f.ts_us,
                };
                write_video_frame(&mut send, header, &f.data)
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(pacer) = &pacer {
                    lock(pacer).on_sent(f.ts_us, f.data.len(), Instant::now());
                }
            }
            send.finish().map_err(|e| e.to_string())?;
            // QUIC is reliable, so everything sent arrives; a bad link only makes it late.
            let drained = tokio::time::timeout(Duration::from_secs(60), receiver)
                .await
                .map_err(|_| "the receiver did not finish within 60 s after the run".to_string())?;
            Some(drained.map_err(|e| e.to_string())??)
        }
        None => {
            while rx.recv().await.is_some() {}
            None
        }
    };
    let p = producer.await.map_err(|e| e.to_string())??;
    if let Some(s) = scheduler {
        s.abort();
    }
    let pacer_stats = pacer.as_ref().map(|pacer| lock(pacer).stats());
    Ok(result(run, &p, received.as_ref(), pacer_stats))
}

fn result(run: &Run, p: &Produced, r: Option<&Received>, pacer: Option<PacerStats>) -> RunResult {
    let late_ms = run.late_ms as f64;
    let (received, delivered_fps, bitrate, latency, late, lost) = match r {
        Some(r) => (
            Some(r.frames),
            rate(r.frames, r.last_at.max(Duration::from_millis(1))),
            bitrate_bps(r.bytes, r.last_at.max(Duration::from_millis(1))),
            summarize(&r.latency_ms),
            Some(r.latency_ms.iter().filter(|&&l| l > late_ms).count() as u64),
            p.encoded.saturating_sub(r.frames),
        ),
        None => (
            None,
            rate(p.encoded, p.elapsed),
            bitrate_bps(p.bytes, p.elapsed),
            None,
            None,
            0,
        ),
    };
    RunResult {
        resolution: match run.encoded_size() {
            (w, h) if (w, h) != (run.width, run.height) => {
                format!("{}x{}→{w}x{h}", run.width, run.height)
            }
            _ => format!("{}x{}", run.width, run.height),
        },
        content: run.content,
        target_fps: run.fps,
        seconds: run.seconds,
        backend: run.backend.name().to_owned(),
        encoder: p.encoder.clone(),
        hardware: p.hardware,
        network: if !run.network {
            "none".into()
        } else {
            let net = run.preset.clone().unwrap_or_else(|| "loopback".into());
            match (run.pacing, run.adapt) {
                (false, _) => format!("{net} unpaced"),
                (true, false) => format!("{net} fixed-rate"),
                (true, true) => net,
            }
        },
        paced_skips: p.paced_skips,
        pacer_min_rtt_ms: pacer.and_then(|s| s.min_rtt).map(ms),
        pacer_acked: pacer.map(|s| s.acked),
        generated: p.generated,
        encoded: p.encoded,
        keyframes: p.keyframes,
        missed: p.missed,
        encoder_skipped: p.encoder_skipped,
        encoder_startup_ms: p.startup_ms,
        received,
        lost,
        late,
        late_threshold_ms: run.late_ms,
        achieved_fps: delivered_fps,
        bitrate_mbps: bitrate / 1e6,
        scale_ms: summarize(&p.scale_ms),
        convert_ms: summarize(&p.convert_ms),
        encode_ms: summarize(&p.encode_ms),
        frame_kb: summarize(&p.sizes),
        latency_ms: latency,
        bitrate_segments: p.segments.clone(),
        rate_final_kbps: p.rate_final.map(|b| b / 1000),
        rate_min_kbps: p.rate_min.map(|b| b / 1000),
        rate_changes: p.rate_changes,
        phases: phases(run, p, r),
    }
}

/// Per-phase results for `--preset-schedule`: frames by capture time, the rate at each
/// phase's end and its lowest point within the phase.
fn phases(run: &Run, p: &Produced, r: Option<&Received>) -> Vec<Phase> {
    let mut out = Vec::new();
    let mut from = 0.0;
    for (preset, secs) in &run.schedule {
        let to = from + *secs as f64;
        let latency: Vec<f64> = r.map_or_else(Vec::new, |r| {
            r.captured_s
                .iter()
                .zip(&r.latency_ms)
                .filter(|(c, _)| (from..to).contains(*c))
                .map(|(_, l)| *l)
                .collect()
        });
        let rate_at = |t: f64| {
            p.rate_trace
                .iter()
                .take_while(|(at, _)| *at <= t)
                .last()
                .map(|(_, b)| *b)
        };
        let rate_min = rate_at(from)
            .into_iter()
            .chain(
                p.rate_trace
                    .iter()
                    .filter(|(at, _)| (from..to).contains(at))
                    .map(|(_, b)| *b),
            )
            .min();
        out.push(Phase {
            preset: preset.clone(),
            seconds: *secs,
            frames: latency.len() as u64,
            late: latency.iter().filter(|&&l| l > run.late_ms as f64).count() as u64,
            latency_ms: summarize(&latency),
            rate_end_kbps: rate_at(to).map(|b| b / 1000),
            rate_min_kbps: rate_min.map(|b| b / 1000),
        });
        from = to;
    }
    out
}
