//! Command-line parsing (pure).

use crate::frames::Content;

pub const USAGE: &str = "\
opendesk-bench: streaming pipeline benchmark with synthetic frames (no devices, no windows)

Usage: opendesk-bench [options]
  --resolution <list>   1080p, 1440p, 720p, 2160p or WxH; comma-separated runs (default 1080p)
  --content <list>      busy (moving content) or static (a still desktop); comma-separated (default busy)
  --fps <n>             target frame rate, 1-240 (default 30)
  --seconds <n>         length of each run, 1-3600 (default 10)
  --backend <b>         auto, openh264, mf (hardware then software MF), mf-hw or mf-sw (default auto)
  --preset <name>       put netsim between host and controller: bad-wifi, mobile, long-haul, terrible,
                        or passthrough (netsim without impairment)
  --preset-schedule <name:seconds list>
                        change the netsim preset during the run, e.g. passthrough:10,mobile:10,passthrough:20
                        (the run lasts the total; results are also reported per phase)
  --late-ms <n>         a frame received later than this after capture counts as late (default 150)
  --no-network          generate, convert and encode only (no sockets)
  --capture-scale <n>   shrink frames whose width or height exceeds n pixels before encoding, as
                        the app's Windows capture does (opendesk_capture::Scaler; e.g. 2560 for
                        4K → 1440p); reports the time it takes
  --bitrate-steps <kbps list>
                        change the encoder's bitrate at run time: the run is split into equal
                        parts, one per value (e.g. 4000,1000,2500); without it the default rate
                        for the resolution is used throughout
  --no-adapt            keep the bitrate fixed: don't let the app's RateController lower it
                        when the pacer holds frames back (on by default with pacing)
  --no-pacing           don't hold frames back while the viewer's acknowledgements lag
                        (the app's FramePacer; on by default with the network)
  --json                print JSON instead of a table
  -h, --help            this text

Build with --release for meaningful numbers: cargo run --release -p opendesk-bench -- ...";

/// Which encoder backends to allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendChoice {
    /// Hardware MF, then software MF, then openh264.
    Auto,
    /// openh264 only.
    OpenH264,
    /// Hardware MF, then software MF.
    MediaFoundation,
    /// Hardware MF only.
    MediaFoundationHardware,
    /// Software MF only.
    MediaFoundationSoftware,
}

impl BackendChoice {
    fn parse(s: &str) -> Result<Self, String> {
        Ok(match s {
            "auto" => Self::Auto,
            "openh264" => Self::OpenH264,
            "mf" => Self::MediaFoundation,
            "mf-hw" => Self::MediaFoundationHardware,
            "mf-sw" => Self::MediaFoundationSoftware,
            _ => {
                return Err(format!(
                    "unknown backend `{s}` (auto, openh264, mf, mf-hw, mf-sw)"
                ));
            }
        })
    }

    /// The name used on the command line.
    pub fn name(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::OpenH264 => "openh264",
            Self::MediaFoundation => "mf",
            Self::MediaFoundationHardware => "mf-hw",
            Self::MediaFoundationSoftware => "mf-sw",
        }
    }
}

/// Everything the command line asked for.
#[derive(Debug, Clone, PartialEq)]
pub struct Options {
    pub resolutions: Vec<(u32, u32)>,
    pub contents: Vec<Content>,
    pub fps: u32,
    pub seconds: u64,
    pub backend: BackendChoice,
    pub preset: Option<String>,
    pub late_ms: u64,
    pub network: bool,
    pub pacing: bool,
    /// Adapt the bitrate with `RateController` (needs pacing).
    pub adapt: bool,
    /// Target bitrates in bit/s, applied in turn over equal parts of the run.
    pub bitrate_steps: Vec<u32>,
    /// netsim presets with their durations in seconds, applied in turn (`--preset-schedule`).
    pub schedule: Vec<(String, u64)>,
    /// `--capture-scale`: the longest side frames may have before encoding.
    pub capture_scale: Option<u32>,
    pub json: bool,
}

/// One run: a single resolution and content.
#[derive(Debug, Clone, PartialEq)]
pub struct Run {
    pub width: u32,
    pub height: u32,
    pub content: Content,
    pub fps: u32,
    pub seconds: u64,
    pub backend: BackendChoice,
    pub preset: Option<String>,
    pub late_ms: u64,
    pub network: bool,
    /// Hold frames back with `FramePacer` (network runs only).
    pub pacing: bool,
    /// See [`Options::adapt`].
    pub adapt: bool,
    /// See [`Options::bitrate_steps`]; empty for the default bitrate.
    pub bitrate_steps: Vec<u32>,
    /// See [`Options::schedule`]; empty for a fixed preset.
    pub schedule: Vec<(String, u64)>,
    /// See [`Options::capture_scale`].
    pub capture_scale: Option<u32>,
}

impl Run {
    /// The size frames are encoded at: the generated size, or with `--capture-scale` the size
    /// the capture would shrink it to (only if a side exceeds the bound).
    pub fn encoded_size(&self) -> (u32, u32) {
        match self.capture_scale {
            Some(m) if self.width > m || self.height > m => {
                opendesk_capture::scaled_size(self.width, self.height, m, m)
            }
            _ => (self.width, self.height),
        }
    }

    pub fn label(&self) -> String {
        format!(
            "{}x{} {} @{} fps, backend {}, {}",
            self.width,
            self.height,
            self.content.name(),
            self.fps,
            self.backend.name(),
            if !self.network {
                "no network"
            } else {
                self.preset.as_deref().unwrap_or("loopback")
            }
        )
    }
}

impl Options {
    /// Every resolution × content combination, in order.
    pub fn runs(&self) -> Vec<Run> {
        let mut out = Vec::new();
        for &(width, height) in &self.resolutions {
            for &content in &self.contents {
                out.push(Run {
                    width,
                    height,
                    content,
                    fps: self.fps,
                    seconds: self.seconds,
                    backend: self.backend,
                    preset: self.preset.clone(),
                    late_ms: self.late_ms,
                    network: self.network,
                    pacing: self.pacing,
                    adapt: self.adapt,
                    bitrate_steps: self.bitrate_steps.clone(),
                    schedule: self.schedule.clone(),
                    capture_scale: self.capture_scale,
                });
            }
        }
        out
    }
}

/// Result of parsing.
#[derive(Debug, PartialEq)]
pub enum Parsed {
    Run(Options),
    Help,
}

/// Parses `1080p`-style names or `WxH` (even, 16..=8192).
pub fn parse_resolution(s: &str) -> Result<(u32, u32), String> {
    let named = match s.to_ascii_lowercase().as_str() {
        "720p" => Some((1280, 720)),
        "1080p" => Some((1920, 1080)),
        "1440p" => Some((2560, 1440)),
        "2160p" | "4k" => Some((3840, 2160)),
        _ => None,
    };
    if let Some(r) = named {
        return Ok(r);
    }
    let (w, h) = s
        .split_once(['x', 'X'])
        .ok_or_else(|| format!("invalid resolution `{s}`"))?;
    let w: u32 = w.parse().map_err(|_| format!("invalid width in `{s}`"))?;
    let h: u32 = h.parse().map_err(|_| format!("invalid height in `{s}`"))?;
    if !(16..=8192).contains(&w)
        || !(16..=8192).contains(&h)
        || !w.is_multiple_of(2)
        || !h.is_multiple_of(2)
    {
        return Err(format!(
            "resolution `{s}` must be even and between 16 and 8192"
        ));
    }
    Ok((w, h))
}

fn number<T: std::str::FromStr + PartialOrd + Copy + std::fmt::Display>(
    flag: &str,
    s: &str,
    min: T,
    max: T,
) -> Result<T, String> {
    let v: T = s
        .parse()
        .map_err(|_| format!("{flag} needs a number, not `{s}`"))?;
    if v < min || v > max {
        return Err(format!("{flag} must be between {min} and {max}"));
    }
    Ok(v)
}

fn list<T>(s: &str, f: impl Fn(&str) -> Result<T, String>) -> Result<Vec<T>, String> {
    let items: Vec<T> = s
        .split(',')
        .map(str::trim)
        .filter(|x| !x.is_empty())
        .map(f)
        .collect::<Result<_, _>>()?;
    if items.is_empty() {
        Err("empty list".into())
    } else {
        Ok(items)
    }
}

/// Parses the arguments after the program name.
///
/// # Errors
///
/// A message to print above [`USAGE`].
pub fn parse<S: AsRef<str>>(argv: &[S]) -> Result<Parsed, String> {
    let mut o = Options {
        resolutions: vec![(1920, 1080)],
        contents: vec![Content::Busy],
        fps: 30,
        seconds: 10,
        backend: BackendChoice::Auto,
        preset: None,
        late_ms: 150,
        network: true,
        pacing: true,
        adapt: true,
        bitrate_steps: Vec::new(),
        schedule: Vec::new(),
        capture_scale: None,
        json: false,
    };
    let mut seen: Vec<&str> = Vec::new();
    let mut it = argv.iter().map(AsRef::as_ref);
    while let Some(arg) = it.next() {
        let (flag, inline) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (arg, None),
        };
        if matches!(flag, "-h" | "--help") {
            return Ok(Parsed::Help);
        }
        if seen.contains(&flag) {
            return Err(format!("{flag} given twice"));
        }
        seen.push(flag);
        let mut value = || -> Result<&str, String> {
            match inline {
                Some(v) => Ok(v),
                None => it
                    .next()
                    .filter(|v| !v.starts_with("--"))
                    .ok_or_else(|| format!("{flag} needs a value")),
            }
        };
        match flag {
            "--resolution" => o.resolutions = list(value()?, parse_resolution)?,
            "--content" => o.contents = list(value()?, Content::parse)?,
            "--fps" => o.fps = number(flag, value()?, 1, 240)?,
            "--seconds" => o.seconds = number(flag, value()?, 1, 3600)?,
            "--backend" => o.backend = BackendChoice::parse(value()?)?,
            "--late-ms" => o.late_ms = number(flag, value()?, 1, 60_000)?,
            "--capture-scale" => o.capture_scale = Some(number(flag, value()?, 16, 8192)?),
            "--bitrate-steps" => {
                o.bitrate_steps = list(value()?, |v| number::<u32>(flag, v, 100, 200_000))?
                    .into_iter()
                    .map(|kbps| kbps * 1000)
                    .collect();
            }
            "--preset" => {
                let p = value()?;
                if p != "none" && crate::net::impairments(p).is_none() {
                    return Err(format!(
                        "unknown preset `{p}` ({})",
                        opendesk_netsim::PRESETS.join(", ")
                    ));
                }
                o.preset = (p != "none").then(|| p.to_owned());
            }
            "--preset-schedule" => {
                o.schedule = list(value()?, |item: &str| {
                    let (name, secs) = item
                        .split_once(':')
                        .ok_or_else(|| format!("`{item}`: expected preset:seconds"))?;
                    if crate::net::impairments(name).is_none() {
                        return Err(format!(
                            "unknown preset `{name}` ({}, passthrough)",
                            opendesk_netsim::PRESETS.join(", ")
                        ));
                    }
                    Ok((
                        name.to_owned(),
                        number::<u64>("--preset-schedule", secs, 1, 3600)?,
                    ))
                })?;
            }
            "--json" if inline.is_none() => o.json = true,
            "--no-network" if inline.is_none() => o.network = false,
            "--no-pacing" if inline.is_none() => o.pacing = false,
            "--no-adapt" if inline.is_none() => o.adapt = false,
            _ => return Err(format!("unknown option `{arg}`")),
        }
    }
    if !o.bitrate_steps.is_empty() {
        // Fixed steps and adaptation would fight over the encoder's rate.
        o.adapt = false;
    }
    if !o.schedule.is_empty() {
        if seen.contains(&"--preset") || seen.contains(&"--seconds") {
            return Err(
                "--preset-schedule sets the preset and the length; drop --preset/--seconds".into(),
            );
        }
        if !o.bitrate_steps.is_empty() {
            return Err("--preset-schedule and --bitrate-steps can't be combined".into());
        }
        o.preset = Some(o.schedule[0].0.clone());
        o.seconds = o.schedule.iter().map(|(_, s)| s).sum();
    }
    if !o.network && o.preset.is_some() {
        return Err("--preset needs the network; drop --no-network".into());
    }
    Ok(Parsed::Run(o))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(args: &[&str]) -> Options {
        match parse(args).unwrap() {
            Parsed::Run(o) => o,
            Parsed::Help => panic!("help"),
        }
    }

    #[test]
    fn preset_schedule() {
        let o = run(&[
            "--preset-schedule",
            "passthrough:10,mobile:5,passthrough:20",
        ]);
        assert_eq!(o.preset.as_deref(), Some("passthrough"));
        assert_eq!(o.seconds, 35);
        assert_eq!(o.schedule[1], ("mobile".to_owned(), 5));
        assert!(o.adapt);
        for bad in [
            &["--preset-schedule", "mobile"][..],
            &["--preset-schedule", "dial-up:5"],
            &["--preset-schedule", "mobile:0"],
            &["--preset-schedule", "mobile:5", "--preset", "bad-wifi"],
            &["--preset-schedule", "mobile:5", "--seconds", "9"],
            &["--preset-schedule", "mobile:5", "--bitrate-steps", "1000"],
            &["--preset-schedule", "mobile:5", "--no-network"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn defaults() {
        let o = run(&[]);
        assert_eq!(o.resolutions, vec![(1920, 1080)]);
        assert_eq!(o.contents, vec![Content::Busy]);
        assert_eq!((o.fps, o.seconds, o.late_ms), (30, 10, 150));
        assert_eq!(o.backend, BackendChoice::Auto);
        assert!(o.preset.is_none() && o.network && o.pacing && !o.json);
        assert!(!run(&["--no-pacing"]).pacing);
        assert!(o.bitrate_steps.is_empty() && o.adapt);
        assert!(!run(&["--no-adapt"]).adapt);
        assert!(
            !run(&["--bitrate-steps", "1000"]).adapt,
            "steps turn adaptation off"
        );
        assert_eq!(
            run(&["--bitrate-steps", "4000, 1000,2500"]).runs()[0].bitrate_steps,
            vec![4_000_000, 1_000_000, 2_500_000]
        );
        assert_eq!(o.runs().len(), 1);
    }

    #[test]
    fn full_command_line() {
        let o = run(&[
            "--resolution",
            "1080p,1440p",
            "--content=busy,static",
            "--fps",
            "60",
            "--seconds",
            "3",
            "--backend",
            "openh264",
            "--preset",
            "bad-wifi",
            "--late-ms=200",
            "--json",
        ]);
        assert_eq!(o.resolutions, vec![(1920, 1080), (2560, 1440)]);
        assert_eq!(o.contents, vec![Content::Busy, Content::Static]);
        assert_eq!((o.fps, o.seconds, o.late_ms), (60, 3, 200));
        assert_eq!(o.backend, BackendChoice::OpenH264);
        assert_eq!(o.preset.as_deref(), Some("bad-wifi"));
        assert!(o.json);
        let runs = o.runs();
        assert_eq!(runs.len(), 4);
        assert_eq!((runs[1].width, runs[1].content), (1920, Content::Static));
        assert_eq!((runs[2].width, runs[2].content), (2560, Content::Busy));
    }

    #[test]
    fn resolutions() {
        assert_eq!(parse_resolution("1440P"), Ok((2560, 1440)));
        assert_eq!(parse_resolution("4k"), Ok((3840, 2160)));
        assert_eq!(parse_resolution("1366x768"), Ok((1366, 768)));
        assert!(parse_resolution("1365x768").is_err(), "odd width");
        assert!(parse_resolution("8x8").is_err());
        assert!(parse_resolution("10000x100").is_err());
        assert!(parse_resolution("big").is_err());
        assert!(parse_resolution("x768").is_err());
    }

    #[test]
    fn rejects_bad_input() {
        for bad in [
            &["--fps", "0"][..],
            &["--fps", "241"],
            &["--fps"],
            &["--fps", "--json"],
            &["--seconds", "ten"],
            &["--backend", "nvenc"],
            &["--preset", "dial-up"],
            &["--content", "video"],
            &["--resolution", ""],
            &["--json=yes"],
            &["--json", "--json"],
            &["--frobnicate"],
            &["--no-network", "--preset", "mobile"],
            &["--bitrate-steps", "4000,50"],
            &["--bitrate-steps", ""],
            &["--capture-scale", "8"],
            &["--capture-scale", "big"],
        ] {
            assert!(parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn capture_scale_sets_the_encoded_size() {
        let r = run(&["--resolution", "4k", "--capture-scale", "2560"])
            .runs()
            .remove(0);
        assert_eq!(r.capture_scale, Some(2560));
        assert_eq!(r.encoded_size(), (2560, 1440));
        // Already within the bound: unchanged.
        assert_eq!(
            run(&["--resolution", "1440p", "--capture-scale", "2560"]).runs()[0].encoded_size(),
            (2560, 1440)
        );
        assert_eq!(
            run(&["--resolution", "4k"]).runs()[0].encoded_size(),
            (3840, 2160)
        );
        assert_eq!(
            run(&["--resolution", "4k", "--capture-scale=1920"]).runs()[0].encoded_size(),
            (1920, 1080)
        );
    }

    #[test]
    fn help_and_none_preset() {
        assert_eq!(parse(&["--fps", "30", "-h"]), Ok(Parsed::Help));
        assert!(run(&["--preset", "none"]).preset.is_none());
        assert!(!run(&["--no-network"]).network);
        assert_eq!(
            run(&["--preset", "passthrough"]).preset.as_deref(),
            Some("passthrough")
        );
    }
}
