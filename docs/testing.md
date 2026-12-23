# Testing Connected

How to test Connected beyond `cargo test --workspace`: on real hardware, over a bad network, and for security.

## 1. Everyday checks

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets
npm run typecheck
```

These touch no real devices. They show no windows, play no sound, and leave the clipboard and keyboard alone.

## 2. Real-device tests (ignored by default)

These tests use real hardware or show something on screen, so `cargo test` skips them. Run them by hand on a machine you're sitting at. Close anything full-screen first: screen capture draws a yellow border, and toasts appear on the primary monitor.

| Area | Command | What happens |
|---|---|---|
| Screen capture | `cargo test -p opendesk-capture -- --ignored --nocapture` | Captures each monitor briefly (yellow border); checks the frame sizes match the monitor list |
| Audio capture | `cargo test -p opendesk-audio live_capture -- --ignored --nocapture` | Records the system output (loopback) for a moment |
| Audio playback | `cargo test -p opendesk-audio live_playback -- --ignored --nocapture` | Plays a 1-second tone |
| Clipboard | `cargo test -p opendesk-clipboard -- --ignored --test-threads=1` | Writes to the clipboard, then restores what was there |
| Keyboard hook | `cargo test -p opendesk-keyhook -- --ignored` | Installs and removes a system-wide keyboard hook |
| Notifications | `cargo test -p opendesk-notify real_toast -- --ignored` | Shows one Windows toast under a test app ID, then removes that ID |
| LAN discovery | `cargo test -p opendesk-transport finds_a_responder -- --ignored` | Binds the discovery port on all interfaces and broadcasts one query on the LAN. The first run of a new test build may show a Windows Firewall prompt |
| Tailscale | `cargo test -p opendesk-tailnet live_status -- --ignored --nocapture` | Prints `tailscale status` as parsed; read-only |

Benchmarks: add `--release`.

```powershell
cargo test -p opendesk-codec --release -- --ignored --nocapture bench
```

This compares encoder thread counts and backends (OpenH264 and Media Foundation) at 1080p. `bench_threads_real_screen` also captures the primary screen.

## 3. Network testing with netsim

`netsim` is a UDP proxy that makes a link worse on purpose. Run a host and a controller on one PC, or on two PCs on a good LAN, and put netsim between them.

```text
controller ──▶ netsim 127.0.0.1:31117 ──▶ host 127.0.0.1:21117
           ◀── impaired both ways ◀──
```

```powershell
# Bad Wi-Fi in both directions
cargo run -p opendesk-netsim -- --preset bad-wifi --target 127.0.0.1:21117

# Custom: 80 ms each way, ±10 ms, 1% loss, video direction capped at 3 Mbit/s
cargo run -p opendesk-netsim -- --target 127.0.0.1:21117 --latency 80ms --jitter 20ms --loss 1% --down-rate 3mbit
```

Then connect the controller to `127.0.0.1:31117` by IP address. Netsim forwards datagrams unchanged, so QUIC and TLS work as normal. It prints packet and drop counts every 5 seconds.

| Option | Meaning |
|---|---|
| `--latency 80ms` | One-way delay |
| `--jitter 20ms` | Delay varies within latency ± 10 ms, like a queue; packets keep their order |
| `--loss 1%` | Random loss |
| `--duplicate 0.5%` | Packets sent twice |
| `--reorder 1%` | Packets held back so later ones overtake them |
| `--rate 5mbit` | Bandwidth cap |
| `--queue 200ms` | Longest a packet waits behind the cap before it is dropped. This models a router buffer |
| `--seed N` | Same seed with the same traffic gives the same run |
| `up-` / `down-` prefix | One direction only. `down` is host → controller, which carries video and audio |

Presets (put `--preset` first; later options override it):

| Preset | Latency | Jitter | Loss | Other |
|---|---|---|---|---|
| `long-haul` | 80 ms | 4 ms | 0.1% | — |
| `mobile` | 60 ms | 30 ms | 1% | 4 Mbit/s |
| `bad-wifi` | 25 ms | 40 ms | 2% | 1% reorder, 8 Mbit/s |
| `terrible` | 150 ms | 100 ms | 8% | 3% reorder, 1 Mbit/s |

In tests, start it with an ephemeral port: `opendesk_netsim::proxy::Proxy::start(ProxyConfig { listen: "127.0.0.1:0".parse()?, .. })`, then call `local_addr()` and `stats()`.

### What to check under each preset

- The session connects. The handshake and approval complete within a few seconds even on `terrible`.
- Video keeps playing: quality and frame rate drop, and the picture doesn't freeze for good. Keyframe requests recover it after loss.
- Mouse and keyboard stay responsive. No key stays held down after loss; release events must arrive.
- Audio has short gaps at worst and doesn't drift out of sync.
- File transfer finishes, slower but intact (its hash check passes).
- Clipboard sync still works.
- Pulling the link (stop netsim) gives a clear "connection lost". With auto-reconnect on, starting netsim again resumes the session.

## 4. Security checklist

Run these before each release.

- **Approval:** an incoming session waits for the host's Accept. Deny and timeout both end it, and nothing reaches the controller before Accept.
- **Permissions:** with input, clipboard, files or audio turned off, the controller can't use that feature, even by sending the message by hand.
- **Indicator:** while any session is active, the indicator bar is visible on the shared monitor and can end the session. It can't be hidden, and nothing ever runs silently.
- **Device keys:** connecting to a device whose key changed shows a clear warning, not a silent reconnect (TOFU). Two devices answering with the same ID are refused (discovery conflict).
- **Unattended access:**
  - It is off by default and needs a strong password (12+ characters).
  - Five wrong passwords lock out that device or IP for 15 minutes.
  - Revoking a trusted device takes effect on its next connection.
  - The owner can turn unattended access off.
  - The host still gets the notification and the indicator.
- **Secrets at rest:** passwords and keys are stored with DPAPI (user scope for the app; machine scope with an ACL of SYSTEM + Administrators for the service). There is no plain text in `%APPDATA%\app.connected.desktop` or `%ProgramData%\Connected`.
- **Window rights (Tauri ACL):** each window can call only its own commands (`src-tauri/permissions/windows.toml`). The session and indicator windows can't change settings or start connections.
- **Service:** install needs elevation and is never on by default. The pipe `\\.\pipe\opendesk-service` refuses other users' sessions. Uninstall removes the service, its files and its secrets.
- **Uninstall:** the installer removes the app and its notification registration (`HKCU\Software\Classes\AppUserModelId\app.connected.desktop`).

## 5. Windows compatibility matrix

| | Windows 10 22H2 | Windows 11 23H2+ |
|---|---|---|
| Install / uninstall (current user) | ☐ | ☐ |
| WebView2 fetched if missing | ☐ | n/a (built in) |
| Screen capture (WGC), border shown | ☐ | ☐ |
| Hardware H.264 (Media Foundation), software fallback | ☐ | ☐ |
| Mixed-DPI multi-monitor (100% + 125/150%) | ☐ | ☐ |
| Audio loopback | ☐ | ☐ |
| Toasts | ☐ | ☐ |
| Unattended service: lock screen and UAC (secure desktop) | ☐ | ☐ |

## 6. Performance

`opendesk-bench` measures the video pipeline with synthetic frames. It uses no screen capture,
no audio devices and no windows, and every socket is on 127.0.0.1. Host and controller run in
one process: frames are generated, converted (`bgra_to_i420`), encoded (`H264Encoder`) and sent
over a real QUIC stream (`opendesk-transport`), optionally through netsim. Each frame's capture
time travels in its header, so end-to-end latency is measured on one clock.

```powershell
cargo run --release -p opendesk-bench -- --resolution 1080p,1440p --content busy,static
cargo run --release -p opendesk-bench -- --preset bad-wifi --seconds 20
cargo run --release -p opendesk-bench -- --backend openh264 --json > bench.json   # for CI
```

| Flag | Default | Meaning |
|---|---|---|
| `--resolution` | `1080p` | `720p`, `1080p`, `1440p`, `2160p` or `WxH`; a comma list runs each |
| `--content` | `busy` | `busy` (the whole screen scrolls) or `static` (an idle desktop with a blinking cursor) |
| `--fps` / `--seconds` | 30 / 10 | target rate and length of each run |
| `--backend` | `auto` | `auto`, `openh264`, `mf`, `mf-hw`, `mf-sw` |
| `--preset` | none | a netsim preset, or `passthrough` (netsim with no impairment) |
| `--late-ms` | 150 | frames arriving later than this after capture count as late |
| `--no-network` / `--json` | | encode only / JSON output |
| `--bitrate-steps` | | kbit/s list, e.g. `4000,1000,2500`: changes the encoder's bitrate at run time over equal parts of the run, and prints each part's encoded rate and keyframes |
| `--no-adapt` | | keep the bitrate fixed (the run is labelled `fixed-rate`); by default, with pacing, `RateController` lowers it as the app does. `--bitrate-steps` turns adaptation off. |
| `--no-pacing` | | turn off `FramePacer` (on by default when there's a network); the run is labelled `unpaced` |

Columns:
- **encode ms**: per-frame encoder time, p50/p95/p99.
- **frame KB**: average/maximum (the maximum is the keyframe).
- **fps**: frames delivered per second / target.
- **e2e ms**: capture → received, p50/p95/p99.
- **Mbit/s**: delivered bitrate.
- **dropped**: frames skipped because the pipeline was busy, frames the encoder skipped, and frames lost.
- **paced**: frame slots the pacer held back (never captured or encoded) because the viewer's
  acks lagged. This is not counted in **dropped**, because skipping them is how the picture
  stays live. `-` when unpaced.
- **rate kbit/s end/min**: with adaptation, the encoder's target at the end of the run and the lowest
  it went (`-` when fixed). The JSON also has `rate_changes`.
- **late**: frames over `--late-ms`.

The JSON also has the conversion time, the encoder start-up time (creation plus 3 warm-up
frames, which aren't counted in the run), and the pacer's acked count and minimum RTT.

Pacing works as in the app: before capturing a frame the host asks `FramePacer::may_send`,
and if refused it retries every 4 ms. The viewer acks each received frame's timestamp, coalesced
to the newest, as u64 LE on a stream it opens. It has to be bidirectional, because hosts
accept no incoming unidirectional streams. The app uses `Control::VideoAck` on its control
stream instead.

Always use `--release`. Close heavy GPU work first, because the hardware encoder shares the GPU.

### Baseline (2026-12-22, Intel Quick Sync, 4 s runs, loopback)

| Run | Encoder | encode p50/p95 ms | e2e p50/p95 ms | Mbit/s |
|---|---|---|---|---|
| 1080p busy | Quick Sync | 6.9 / 10.4 | 12.1 / 16.5 | 4.1 |
| 1080p static | Quick Sync (CBR, before VBR) | 6.4 / 8.6 | 11.5 / 15.4 | 3.7 |
| 1080p static | Quick Sync (peak-constrained VBR, 6 s) | 5.2 / 6.7 | 8.9 / 11.8 | 1.35 |
| 1440p busy | Quick Sync | 9.5 / 11.6 | 17.3 / 21.2 | 7.3 |
| 1080p busy | openh264 | 18.1 / 28.6 | 23.6 / 34.0 | 3.5 |
| 1080p static | openh264 | 8.1 / 13.2 | 12.8 / 18.5 | 0.9 |

### Network presets (2026-12-22, after the netsim jitter fix, 1080p, 4 s, Quick Sync)

| Preset | Content | fps | e2e p50/p95/p99 ms | Mbit/s | dropped | late (>150 ms) |
|---|---|---|---|---|---|---|
| long-haul | busy | 29.5 | 109 / 698 / 806 | 4.01 | 0 | 36 |
| long-haul | static | 29.4 | 111 / 730 / 800 | 3.65 | 0 | 40 |
| long-haul | static, VBR (6 s) | 29.7 | 99 / 668 / 764 | 1.33 | 0 | 37 |
| mobile | busy | 8.1 | 7315 / 10416 / 10699 | 1.11 | 0 | 120 |
| mobile | static | 8.6 | 7849 / 9447 / 9872 | 1.07 | 0 | 120 |
| bad-wifi | busy | 9.9 | 2864 / 7434 / 8054 | 1.35 | 0 | 120 |
| bad-wifi | static | 11.0 | 3548 / 6277 / 6807 | 1.36 | 0 | 120 |

### Frame pacing (2026-12-22, 1080p, Quick Sync, peak-constrained VBR, BBR)

10 s runs, busy content:

| Preset | Pacing | fps | e2e p50/p95/p99 ms | Mbit/s | paced | late (>150 ms) |
|---|---|---|---|---|---|---|
| mobile | on | 21.9 | 168 / 750 / 1050 | 3.07 | 78 | 134 |
| mobile | off | 27.0 | 1196 / 2783 / 2984 | 3.86 | - | 300 |
| bad-wifi | on | 26.4 | 78 / 173 / 272 | 3.71 | 34 | 30 |
| bad-wifi | off | 29.9 | 93 / 230 / 378 | 4.27 | - | 48 |

4 s runs. The first keyframe (165 KB) takes up most of the p95/p99 in runs this short.

| Preset | Content | Pacing | fps | e2e p50/p95/p99 ms | Mbit/s | paced |
|---|---|---|---|---|---|---|
| loopback | busy | on / off | 30.2 / 30.1 | 10 / 14 / 15 vs 12 / 16 / 20 | 4.10 | 0 |
| loopback | static | on / off | 30.2 / 30.2 | 11 / 18 / 21 vs 11 / 16 / 18 | 2.00 | 0 |
| long-haul | busy | on | 27.5 | 104 / 379 / 462 | 3.74 | 8 |
| long-haul | busy | off | 29.5 | 103 / 192 / 342 | 4.01 | - |
| long-haul | static | on | 28.3 | 103 / 439 / 475 | 1.95 | 5 |
| long-haul | static | off | 29.5 | 104 / 443 / 528 | 1.96 | - |
| mobile | busy | on | 25.1 | 163 / 1164 / 1297 | 3.38 | 20 |
| mobile | busy | off | 26.7 | 1059 / 1583 / 1676 | 3.62 | - |
| mobile | static | on | 22.5 | 104 / 767 / 853 | 1.96 | 29 |
| mobile | static | off | 29.7 | 140 / 1109 / 1233 | 1.97 | - |
| bad-wifi | busy | on | 24.9 | 111 / 306 / 391 | 3.35 | 19 |
| bad-wifi | busy | off | 29.7 | 100 / 213 / 314 | 4.03 | - |
| bad-wifi | static | on | 25.3 | 72 / 319 / 351 | 1.96 | 18 |
| bad-wifi | static | off | 30.1 | 63 / 324 / 377 | 2.00 | - |

What changed against the earlier preset table (CBR, no BBR, no pacing): mobile busy p50 went
from 7.3 s to 0.17 s and bad-wifi busy from 2.9 s to 0.08–0.11 s. Most of that is BBR plus
VBR. Even unpaced, the link now carries close to 4 Mbit/s on bad-wifi. Pacing removes what's
left of the backlog on mobile (p50 1.2 s → 0.17 s over 10 s). It costs a few fps there, which
is the intended trade. On links that already keep up (loopback, long-haul, and bad-wifi over
short runs), it changes little. The remaining p95 on long-haul comes from the start-up
keyframe, not from queueing.

Run-to-run variation on the lossy presets is large. Mobile busy unpaced measured anywhere from
0.3 s to 1.2 s p50 over 4 s runs. Use `--seconds 10` or more when comparing.

### Rate adaptation (2026-12-22, 1080p busy, 10 s, Quick Sync, paced, keyframe cap)

The encoder starts at the 1080p default (4.35 Mbit/s). `RateController::new(that, MIN_BITRATE)`
is updated every frame slot with the pacer's stats, and its decisions go to `set_bitrate`, as in
the app's host loop.

| Preset | Rate | fps | e2e p50/p95/p99 ms | Mbit/s | paced | rate kbit/s end/min | late (>150 ms) |
|---|---|---|---|---|---|---|---|
| mobile | adaptive | 26.3 | 113 / 269 / 369 | 2.54 | 35 | 1664 / 1664 | 61 |
| mobile | adaptive | 26.4 | 106 / 252 / 317 | 1.97 | 34 | 1739 / 1739 | 46 |
| mobile | adaptive | 26.3 | 107 / 285 / 361 | 2.02 | 33 | 1987 / 1987 | 54 |
| mobile | fixed | 21.8 | 168 / 342 / 408 | 2.98 | 79 | - | 126 |
| mobile | fixed | 21.7 | 151 / 337 / 377 | 2.98 | 79 | - | 111 |
| mobile | fixed | 21.3 | 157 / 471 / 705 | 2.91 | 86 | - | 113 |
| bad-wifi | adaptive | 26.8 | 86 / 170 / 187 | 3.82 | 29 | 3919 / 3919 | 33 |
| bad-wifi | fixed | 25.2 | 87 / 171 / 197 | 3.53 | 46 | - | 37 |
| long-haul | adaptive | 29.2 | 102 / 126 / 265 | 4.16 | 6 | 4354 / 4354 | 12 |
| long-haul | fixed | 29.2 | 101 / 118 / 251 | 4.16 | 6 | - | 11 |

On mobile, adaptation meets the p95 < 300 ms target in all three runs (252–285 ms, against
337–471 ms fixed). It also cuts late frames by more than half and raises fps from about 21.5 to
26, because fewer frames are held back. bad-wifi takes one 10 % step down, and long-haul never
adapts, so both match the fixed rate. In 10 s the controller only ever steps down (end = min):
probing back up needs a full second with less than 5 % of the time held.

### Bitrate changes at run time (2026-12-22, 1080p busy, 9 s, 3 s per step, no network)

`H264Encoder::set_bitrate` changes the rate without recreating the encoder or forcing a keyframe.

| Backend | 4000 → 1000 → 2500 kbit/s: encoded Mbit/s | keyframes per step |
|---|---|---|
| Quick Sync | 3.82 → 1.05 → 2.34 | 1, 0, 0 |
| openh264 | 2.91 → 1.48 → 1.38 (30 s run: 3.67 → 1.67 → 1.45; 1000 → 2500 → 4000 gives 1.49 → 1.57 → 3.68) | 1, 0, 0 |
| MF software | 2.44 → 4.39 → 4.49 (ignores the change at 1080p) | 1, 0, 0 |

Static content on Quick Sync: 2.74 → 0.04 → 0.04 Mbit/s, so an idle screen stays far under any
target. Going above the creation rate (`--bitrate-steps 2000,8000` with a 4.35 Mbit/s creation
rate) raises the MF peak and costs one keyframe. Changing the peak at all makes Media Foundation
encoders insert an IDR, so only the mean is changed below the creation rate.

Keyframe size cap: **enabled** on Media Foundation encoders. The rate-control (VBV) buffer is
set to 100 ms of the creation bitrate, at creation only, and `set_bitrate` leaves it alone.
Quick Sync honours it for keyframes requested mid-stream (on loss, or every 10 s). In the unit
test at 720p, a requested keyframe went from 64 to 48 KB. The encoder's very first IDR came out
the same size with or without the cap, and the Microsoft software MFT ignores the setting.
`CODECAPI_AVEncCommonBufferInLevel` (initial fullness) is refused by Quick Sync.

With the cap, 1080p Quick Sync, paced, keyframe max 72.9 KB busy / 85.8 KB static:

| Preset | Content | Run | fps | e2e p50/p95/p99 ms | Mbit/s | late (>150 ms) |
|---|---|---|---|---|---|---|
| loopback | busy | 4 s | 30.2 | 10 / 13 / 15 | 3.88 | 0 |
| loopback | static | 4 s | 30.2 | 10 / 13 / 14 | 2.62 | 0 |
| loopback | busy | 10 s | 30.1 | 10 / 13 / 15 | 4.28 | 0 |
| loopback | static | 10 s | 30.1 | 10 / 13 / 14 | 1.20 | 0 |
| long-haul | busy | 4 s | 28.5 | 103 / 177 / 210 | 3.62 | 9 |
| long-haul | static | 4 s | 29.1 | 101 / 262 / 329 | 2.56 | 11 |
| long-haul | busy | 10 s | 28.9 | 101 / 133 / 259 | 4.12 | 14 |
| long-haul | static | 10 s | 29.8 | 100 / 127 / 202 | 1.19 | 6 |

Compared with the same 4 s long-haul rows before the cap (paced): p95 went from 379 to 177 ms
(busy) and from 439 to 262 ms (static). Static bitrate is higher in short runs because the
frames after the softer keyframe refine it (2.0 → 2.6 Mbit/s over 4 s). Over 10 s it settles at
1.2 Mbit/s.

Measurements that led to it:
- `CODECAPI_AVEncVideoMinQP` (22/26/30) leaves the 165 KB keyframe unchanged. It only shrinks
  static P-frames (2.0 → 1.15 Mbit/s at 30).
- `CODECAPI_AVEncCommonBufferSize` (VBV) does cap it. At 440 kbit (about 100 ms at 4.4
  Mbit/s) the keyframe goes from 165 to 86 KB (static) and from 179 to 73 KB (busy). Long-haul
  e2e p95 drops from 379 to 150 ms (busy) and from 439 to 160 ms (static). The cost is static
  bitrate rising from 2.0 to 2.7 Mbit/s, because the following frames repair the softer
  keyframe. 1.1 Mbit and above changes nothing; 660 kbit gives 151/131 KB.

### Known findings

- **Fixed: hardware CBR padded static screens.** Under CBR, Quick Sync sent ~3.7 Mbit/s for
  an idle desktop. Media Foundation encoders now use peak-constrained VBR (mean = peak = the
  target bitrate, so busy content costs the same as before), and fall back to CBR if an
  encoder refuses it. 1080p static, 6 s runs, loopback: Quick Sync 3.74 → 1.35 Mbit/s (−64 %),
  e2e p50 8.9 ms; busy unchanged at 4.17 Mbit/s. Long-haul static: 3.65 → 1.33 Mbit/s.
  For comparison, the MF software encoder uses 1.02 and openh264 0.60 Mbit/s.
- **Fixed (frame pacing + BBR): no latency bound on the video stream.** See *Frame pacing*
  above for the measurements after the fix. Before it: when the link couldn't carry the encoder's output,
  frames queue in QUIC's send buffer instead of being dropped (0 dropped in every run above).
  Latency then grows to seconds: p50 about 3 s on `bad-wifi` and 7–8 s on `mobile`. The link
  rate is below the 4 Mbit/s target and loss shrinks the congestion window further. The host
  should skip non-key frames when the stream backs up, or lower the bitrate, so latency stays
  near the link delay. With no loss and enough bandwidth (`long-haul`), the median is fine but
  keyframe bursts push p95 to about 0.7 s.
- **Fixed: netsim's jitter used to reorder packets.** Jitter was applied to each packet
  independently, so packets sent microseconds apart were reordered. QUIC counts that as loss,
  and throughput collapsed to ~0.45 Mbit/s with every preset that has jitter. Jitter now acts
  as queueing delay and keeps packet order; only `--reorder` reorders. Preset numbers measured
  before this fix are not valid. Re-run them.

### Recovery and long runs (`--preset-schedule`)

`--preset-schedule name:seconds,...` switches netsim's preset during one run. The results are also reported per phase: e2e by capture time, late frames, and the adaptive rate at the end of each phase and its lowest point within it.

```powershell
cargo run --release -p opendesk-bench -- --preset-schedule passthrough:10,mobile:10,passthrough:20
```

1080p busy, Quick Sync, paced + adaptive. The second set uses the jitter-aware pacer: gate budget clamp(4·rttvar, 60, 200 ms), and the rate is cut only on a standing queue or a stall.

| Phase | First version: e2e p50/95/99 ms, late, rate end/min kbit/s | Jitter-aware: e2e p50/95/99 ms, late, rate end/min kbit/s |
|---|---|---|
| passthrough 10 s | 20 / 28 / 31, 0, 4354 / 4354 | 20 / 29 / 33, 0, 4354 / 4354 |
| mobile 10 s | 106 / 244 / 443, 29, 1916 / 1741 | 99 / 221 / 423, 26, 2146 / 1045 |
| passthrough 20 s after | 20 / 29 / 33, 0, **4354** (recovered) | 20 / 29 / 35, 0, **4354** (recovered) |
| bad-wifi 0–20 s | 65 / 143 / 197, 27, 1709 / 1493 | 80 / 177 / 247, 71, **3470** / 2743 |
| bad-wifi 20–40 s | 61 / 135 / 172, 11, 650 / 591 | 76 / 168 / 263, 53, **3178** / 2516 |
| bad-wifi 40–60 s | 62 / 133 / 166, 10, 921 / 583 | 74 / 168 / 260, 45, 1479 / 1345 |

- **Recovery works.** After a bad patch, the rate returns to the top rate.
- **Jitter is no longer read as congestion.** bad-wifi now holds about 3.2–3.5 Mbit/s for 40 s, up from 0.6–0.9, with p95 under 180 ms. The mobile target (p95 < 300 ms) is still met.
- **Fixed: the slide in the third bad-wifi phase.** A standing queue must now show in 2 consecutive 500 ms windows before the rate is cut; a stall still cuts at once. Over 60 s of bad-wifi the rate stays at the top rate (end 4354 kbit/s in every phase, lowest 3048), with e2e p95 at 178–180 ms. Mobile: p95 242 ms, and it recovers to 4354 afterwards.
- **Accepted trade-off:** more frames arrive later than 150 ms (74–87 per 20 s on bad-wifi, compared with 10–27 before the jitter-aware changes), while p95 stays under 200 ms.
