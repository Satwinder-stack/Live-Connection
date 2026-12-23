//! `netsim`: test Connected over a bad network on one PC.
//!
//! ```text
//! netsim --target 127.0.0.1:21117 --listen 127.0.0.1:31117 --latency 80ms --jitter 20ms --loss 1% --rate 5mbit
//! ```
//! Then, in Connected, connect to `127.0.0.1:31117`. Options apply to both directions unless
//! given as `--up-…` / `--down-…` (e.g. `--down-rate 2mbit` caps only host → controller,
//! which carries the video).

use std::net::SocketAddr;
use std::time::Duration;

use opendesk_netsim::proxy::{Proxy, ProxyConfig};
use opendesk_netsim::{Impairment, parse_duration, parse_probability, parse_rate};

const USAGE: &str = "\
usage: netsim --target HOST:PORT [--listen ADDR:PORT] [options]

  --listen ADDR:PORT   where clients connect            (default 127.0.0.1:31117)
  --target HOST:PORT   where traffic goes (a Connected host, e.g. 127.0.0.1:21117)
  --latency D          one-way delay, e.g. 80ms
  --jitter D           delay varies within latency ± D/2
  --loss P             random loss, e.g. 1%
  --duplicate P        duplicate packets
  --reorder P          hold packets back so later ones overtake them
  --rate R             bandwidth cap, e.g. 5mbit
  --queue D            longest wait for bandwidth before dropping (default 200ms)
  --seed N             random seed (default 1)
  --preset NAME        start from a profile: bad-wifi, mobile, long-haul, terrible
                       (put it first; later options override it)
Each client address gets its own upstream socket; datagrams are relayed unchanged.
Prefix any impairment with up- (client→host) or down- (host→client) to set one direction.
";

fn main() {
    if let Err(e) = run() {
        eprintln!("netsim: {e}\n\n{USAGE}");
        std::process::exit(2);
    }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        print!("{USAGE}");
        return Ok(());
    }
    let mut listen: SocketAddr = "127.0.0.1:31117".parse().unwrap();
    let mut target: Option<SocketAddr> = None;
    let mut seed = 1u64;
    let (mut up, mut down) = (Impairment::default(), Impairment::default());

    let mut it = args.into_iter();
    while let Some(flag) = it.next() {
        let value = it.next().ok_or_else(|| format!("{flag} needs a value"))?;
        let name = flag
            .strip_prefix("--")
            .ok_or_else(|| format!("unexpected argument {flag:?}"))?;
        match name {
            "listen" => {
                listen = value
                    .parse()
                    .map_err(|_| format!("bad --listen {value:?}"))?
            }
            "target" => {
                target = Some(
                    value
                        .parse()
                        .map_err(|_| format!("bad --target {value:?}"))?,
                )
            }
            "seed" => seed = value.parse().map_err(|_| format!("bad --seed {value:?}"))?,
            "preset" => {
                (up, down) = opendesk_netsim::preset(&value).ok_or_else(|| {
                    format!(
                        "unknown preset {value:?}; try one of {}",
                        opendesk_netsim::PRESETS.join(", ")
                    )
                })?;
            }
            _ => {
                let (dirs, key): (&mut [&mut Impairment], &str) =
                    if let Some(k) = name.strip_prefix("up-") {
                        (&mut [&mut up], k)
                    } else if let Some(k) = name.strip_prefix("down-") {
                        (&mut [&mut down], k)
                    } else {
                        (&mut [&mut up, &mut down], name)
                    };
                for d in dirs.iter_mut() {
                    apply(d, key, &value)?;
                }
            }
        }
    }
    let target = target.ok_or("--target is required")?;

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| e.to_string())?;
    rt.block_on(async move {
        let proxy = Proxy::start(ProxyConfig { listen, target, upstream: up, downstream: down, seed })
            .await
            .map_err(|e| format!("cannot listen on {listen}: {e}"))?;
        println!("netsim: {} → {target}", proxy.local_addr());
        println!("  up:   {up:?}\n  down: {down:?}");
        println!("Press Ctrl+C to stop.");
        let mut tick = tokio::time::interval(Duration::from_secs(5));
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => break,
                _ = tick.tick() => {
                    let (u, d) = proxy.stats();
                    println!(
                        "up {} pkts ({} lost, {} queue-dropped) | down {} pkts ({} lost, {} queue-dropped)",
                        u.packets, u.lost, u.queue_drops, d.packets, d.lost, d.queue_drops
                    );
                }
            }
        }
        Ok::<(), String>(())
    })
}

fn apply(d: &mut Impairment, key: &str, value: &str) -> Result<(), String> {
    match key {
        "latency" => d.latency = parse_duration(value).map_err(|e| e.to_string())?,
        "jitter" => d.jitter = parse_duration(value).map_err(|e| e.to_string())?,
        "queue" => d.max_queue = parse_duration(value).map_err(|e| e.to_string())?,
        "loss" => d.loss = parse_probability(value).map_err(|e| e.to_string())?,
        "duplicate" => d.duplicate = parse_probability(value).map_err(|e| e.to_string())?,
        "reorder" => d.reorder = parse_probability(value).map_err(|e| e.to_string())?,
        "rate" => d.rate_bps = Some(parse_rate(value).map_err(|e| e.to_string())?),
        other => return Err(format!("unknown option --{other}")),
    }
    Ok(())
}
