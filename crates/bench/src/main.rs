//! `opendesk-bench`: measures the streaming pipeline with synthetic frames. No screen capture,
//! no audio devices, no windows.
//!
//! ```text
//! synthetic BGRA ─▶ bgra_to_i420 ─▶ H264Encoder ─▶ QUIC uni stream ─▶ (netsim) ─▶ receiver
//!     (host side, one blocking thread)              (loopback, one process, one clock)
//! ```
//!
//! Each frame's capture time travels in `VideoFrameHeader::timestamp_us`, so end-to-end
//! latency is measured on a single clock.

mod args;
mod frames;
mod net;
mod pipeline;
mod report;
mod stats;

use std::process::ExitCode;

fn main() -> ExitCode {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let opts = match args::parse(&argv) {
        Ok(args::Parsed::Run(o)) => o,
        Ok(args::Parsed::Help) => {
            println!("{}", args::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("error: {e}\n\n{}", args::USAGE);
            return ExitCode::from(2);
        }
    };
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: could not start the runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut results = Vec::new();
    for run in opts.runs() {
        if !opts.json {
            eprintln!("running {} for {} s...", run.label(), run.seconds);
        }
        match runtime.block_on(pipeline::run(&run)) {
            Ok(r) => results.push(r),
            Err(e) => {
                eprintln!("error: {}: {e}", run.label());
                return ExitCode::FAILURE;
            }
        }
    }
    if opts.json {
        match serde_json::to_string_pretty(&results) {
            Ok(s) => println!("{s}"),
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::FAILURE;
            }
        }
    } else {
        print!("{}", report::table(&results));
        print!("{}", report::segments(&results));
        print!("{}", report::scaling(&results));
        print!("{}", report::phases(&results));
    }
    ExitCode::SUCCESS
}
