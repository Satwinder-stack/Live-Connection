//! Results: a plain-text table, or JSON via serde.

use serde::Serialize;

use crate::frames::Content;
use crate::stats::Summary;

/// One part of a `--bitrate-steps` run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Segment {
    pub target_kbps: u32,
    /// Encoded output over the segment.
    pub encoded_mbps: f64,
    pub frames: u64,
    pub keyframes: u64,
    /// Whether the encoder accepted the change (always true for the first segment).
    pub accepted: bool,
}

/// One phase of a `--preset-schedule` run.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Phase {
    pub preset: String,
    pub seconds: u64,
    /// Frames captured during the phase that reached the viewer.
    pub frames: u64,
    pub late: u64,
    /// Capture → received, for frames captured during the phase.
    pub latency_ms: Option<Summary>,
    /// With adaptation: the encoder's target at the end of the phase and its lowest point.
    pub rate_end_kbps: Option<u32>,
    pub rate_min_kbps: Option<u32>,
}

/// Everything measured in one run. Times in milliseconds, sizes in KiB.
#[derive(Debug, Clone, Serialize)]
pub struct RunResult {
    pub resolution: String,
    pub content: Content,
    pub target_fps: u32,
    pub seconds: u64,
    /// Requested backend (`--backend`).
    pub backend: String,
    /// The encoder actually used.
    pub encoder: String,
    pub hardware: bool,
    /// "none" (`--no-network`), "loopback" or the netsim preset.
    pub network: String,
    /// Frames generated and encoded.
    pub generated: u64,
    /// Frames the encoder produced.
    pub encoded: u64,
    pub keyframes: u64,
    /// Frames skipped because the pipeline was still busy with an earlier one.
    pub missed: u64,
    /// Frames never captured because the pacer held them back (not counted as dropped:
    /// skipping them is how the picture stays live on a slow link).
    pub paced_skips: u64,
    /// The pacer's smallest round trip, if it ran and saw an ack.
    pub pacer_min_rtt_ms: Option<f64>,
    /// Frames the viewer acknowledged (`None` without pacing).
    pub pacer_acked: Option<u64>,
    /// Frames the encoder dropped (rate control).
    pub encoder_skipped: u64,
    /// Creating the encoder plus warm-up frames (not part of the measured run).
    pub encoder_startup_ms: f64,
    /// Frames the controller received (`None` without network).
    pub received: Option<u64>,
    /// Encoded but never received.
    pub lost: u64,
    /// Received later than `late_threshold_ms` after capture.
    pub late: Option<u64>,
    pub late_threshold_ms: u64,
    /// Frames per second delivered (received, or encoded without network).
    pub achieved_fps: f64,
    pub bitrate_mbps: f64,
    /// `--capture-scale`: shrinking each frame (`None` when no frame needed it).
    pub scale_ms: Option<Summary>,
    pub convert_ms: Option<Summary>,
    pub encode_ms: Option<Summary>,
    pub frame_kb: Option<Summary>,
    /// Capture → received.
    pub latency_ms: Option<Summary>,
    /// Per-part results of `--bitrate-steps` (empty without it).
    pub bitrate_segments: Vec<Segment>,
    /// With rate adaptation: the encoder's target at the end of the run and the lowest it went.
    pub rate_final_kbps: Option<u32>,
    pub rate_min_kbps: Option<u32>,
    /// How many times adaptation changed the encoder's rate.
    pub rate_changes: u64,
    /// Per-phase results of `--preset-schedule` (empty without it).
    pub phases: Vec<Phase>,
}

impl RunResult {
    /// Frames that never reached the viewer: missed + skipped by the encoder + lost.
    pub fn dropped(&self) -> u64 {
        self.missed + self.encoder_skipped + self.lost
    }
}

/// The `--preset-schedule` breakdown, one line per phase; empty if no run used it.
pub fn phases(results: &[RunResult]) -> String {
    let mut out = String::new();
    for r in results.iter().filter(|r| !r.phases.is_empty()) {
        out += &format!(
            "\npreset schedule, {} {}:\n",
            r.resolution,
            r.content.name()
        );
        for (i, ph) in r.phases.iter().enumerate() {
            out += &format!(
                "  {}. {:<12} {:>4} s  {:>5} frames  e2e p50/95/99 {:<18}  late {:>4}  rate end/min {} kbit/s\n",
                i + 1,
                ph.preset,
                ph.seconds,
                ph.frames,
                triple(ph.latency_ms),
                ph.late,
                match (ph.rate_end_kbps, ph.rate_min_kbps) {
                    (Some(e), Some(m)) => format!("{e}/{m}"),
                    _ => "-".into(),
                }
            );
        }
    }
    out
}

/// The `--bitrate-steps` breakdown, one line per segment; empty if no run used it.
pub fn segments(results: &[RunResult]) -> String {
    let mut out = String::new();
    for r in results.iter().filter(|r| !r.bitrate_segments.is_empty()) {
        out += &format!(
            "\nbitrate steps, {} {} {}:\n",
            r.resolution,
            r.content.name(),
            r.network
        );
        for (i, s) in r.bitrate_segments.iter().enumerate() {
            out += &format!(
                "  {}. target {:>6} kbit/s  encoded {:>6.2} Mbit/s  {:>4} frames  {} keyframe(s){}\n",
                i + 1,
                s.target_kbps,
                s.encoded_mbps,
                s.frames,
                s.keyframes,
                if s.accepted { "" } else { "  (change refused)" }
            );
        }
    }
    out
}

/// The `--capture-scale` timings, one line per run that shrank its frames; empty otherwise.
pub fn scaling(results: &[RunResult]) -> String {
    let mut out = String::new();
    for r in results {
        if let Some(s) = r.scale_ms {
            out += &format!(
                "\ncapture scale, {} {}: downscale ms p50/95/99 {}, convert {}, encode {}\n",
                r.resolution,
                r.content.name(),
                triple(Some(s)),
                triple(r.convert_ms),
                triple(r.encode_ms)
            );
        }
    }
    out
}

fn triple(s: Option<Summary>) -> String {
    s.map_or_else(
        || "-".into(),
        |s| format!("{:.1}/{:.1}/{:.1}", s.p50, s.p95, s.p99),
    )
}

/// The plain-text table.
pub fn table(results: &[RunResult]) -> String {
    let header = [
        "run",
        "encoder",
        "encode ms p50/95/99",
        "frame KB avg/max",
        "fps",
        "e2e ms p50/95/99",
        "Mbit/s",
        "dropped",
        "paced",
        "rate kbit/s end/min",
        "late",
    ];
    let rows: Vec<[String; 11]> = results
        .iter()
        .map(|r| {
            [
                format!("{} {} {}", r.resolution, r.content.name(), r.network),
                format!("{}{}", r.encoder, if r.hardware { " (hw)" } else { "" }),
                triple(r.encode_ms),
                r.frame_kb
                    .map_or_else(|| "-".into(), |s| format!("{:.1}/{:.1}", s.avg, s.max)),
                format!("{:.1}/{}", r.achieved_fps, r.target_fps),
                triple(r.latency_ms),
                format!("{:.2}", r.bitrate_mbps),
                r.dropped().to_string(),
                if r.pacer_acked.is_some() {
                    r.paced_skips.to_string()
                } else {
                    "-".into()
                },
                match (r.rate_final_kbps, r.rate_min_kbps) {
                    (Some(end), Some(min)) => format!("{end}/{min}"),
                    _ => "-".into(),
                },
                r.late.map_or_else(
                    || "-".into(),
                    |l| format!("{l} (>{}ms)", r.late_threshold_ms),
                ),
            ]
        })
        .collect();
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: Vec<&str>| -> String {
        let padded: Vec<String> = cells
            .iter()
            .zip(&widths)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect();
        format!("{}\n", padded.join("  ").trim_end())
    };
    let mut out = line(header.to_vec());
    out += &line(
        widths
            .iter()
            .map(|w| "-".repeat(*w))
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect(),
    );
    for row in &rows {
        out += &line(row.iter().map(String::as_str).collect());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> RunResult {
        let s = Summary {
            count: 10,
            avg: 2.0,
            p50: 1.5,
            p95: 3.25,
            p99: 4.0,
            max: 5.0,
        };
        RunResult {
            resolution: "1920x1080".into(),
            content: Content::Busy,
            target_fps: 30,
            seconds: 10,
            backend: "auto".into(),
            encoder: "openh264".into(),
            hardware: false,
            network: "loopback".into(),
            generated: 300,
            encoded: 298,
            keyframes: 1,
            missed: 2,
            paced_skips: 7,
            pacer_min_rtt_ms: Some(1.5),
            pacer_acked: Some(290),
            encoder_skipped: 1,
            encoder_startup_ms: 120.0,
            received: Some(297),
            lost: 1,
            late: Some(3),
            late_threshold_ms: 150,
            achieved_fps: 29.7,
            bitrate_mbps: 4.4,
            scale_ms: None,
            convert_ms: Some(s),
            encode_ms: Some(s),
            frame_kb: Some(s),
            latency_ms: None,
            bitrate_segments: Vec::new(),
            rate_final_kbps: Some(2400),
            rate_min_kbps: Some(1800),
            rate_changes: 3,
            phases: Vec::new(),
        }
    }

    #[test]
    fn dropped_adds_up() {
        assert_eq!(sample().dropped(), 4);
    }

    #[test]
    fn scaling_lists_only_scaled_runs() {
        let mut r = sample();
        assert_eq!(scaling(std::slice::from_ref(&r)), "");
        r.resolution = "3840x2160→2560x1440".into();
        r.scale_ms = r.encode_ms;
        let text = scaling(&[r]);
        assert!(
            text.contains("capture scale, 3840x2160→2560x1440 busy: downscale ms p50/95/99 "),
            "{text}"
        );
    }

    #[test]
    fn table_has_header_rule_and_values() {
        let t = table(&[sample()]);
        let lines: Vec<&str> = t.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("run") && lines[0].contains("e2e ms p50/95/99"));
        assert!(lines[1].starts_with("---"));
        for v in [
            "1920x1080 busy loopback",
            "openh264",
            "1.5/3.2/4.0",
            "2.0/5.0",
            "29.7/30",
            "4.40",
            "  7  ",
            "2400/1800",
            "3 (>150ms)",
        ] {
            assert!(lines[2].contains(v), "missing {v} in {}", lines[2]);
        }
        assert!(lines[2].contains("  -  "), "no latency shows as -");
    }

    #[test]
    fn phases_listing() {
        assert_eq!(phases(&[sample()]), "");
        let mut r = sample();
        r.phases = vec![Phase {
            preset: "mobile".into(),
            seconds: 10,
            frames: 250,
            late: 3,
            latency_ms: None,
            rate_end_kbps: Some(1500),
            rate_min_kbps: Some(900),
        }];
        let text = phases(&[r]);
        assert!(
            text.contains("mobile") && text.contains("1500/900"),
            "{text}"
        );
    }

    #[test]
    fn segments_listing() {
        assert_eq!(segments(&[sample()]), "");
        let mut r = sample();
        r.bitrate_segments = vec![
            Segment {
                target_kbps: 4000,
                encoded_mbps: 4.1,
                frames: 150,
                keyframes: 1,
                accepted: true,
            },
            Segment {
                target_kbps: 1000,
                encoded_mbps: 1.05,
                frames: 150,
                keyframes: 0,
                accepted: false,
            },
        ];
        let text = segments(&[r]);
        assert!(
            text.contains(
                "1. target   4000 kbit/s  encoded   4.10 Mbit/s   150 frames  1 keyframe(s)\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("2. target   1000") && text.contains("(change refused)"),
            "{text}"
        );
    }

    #[test]
    fn json_shape() {
        let v = serde_json::to_value([sample()]).unwrap();
        assert_eq!(v[0]["content"], "busy");
        assert_eq!(v[0]["encode_ms"]["p95"], 3.25);
        assert!(v[0]["latency_ms"].is_null());
    }
}
