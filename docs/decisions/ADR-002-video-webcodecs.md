# ADR-002: Decode video in WebView2 with WebCodecs

**Status:** accepted (2026-12-21); confirmed in Phase 2 (see "Phase 2 results")

## Context
The viewer UI is a WebView2 page. If Rust decodes frames and sends raw pixels to the page, the cost is enormous: a 1080p frame is about 8 MB, which at 60 fps is about 500 MB/s over IPC.

## Decision
Rust receives the encoded H.264 bitstream and passes those packets to the page, which is about 1/100th of the data. The page decodes them with the WebCodecs `VideoDecoder`, which uses GPU decoding in WebView2, and draws `VideoFrame`s to a canvas.

Planned host encoders, in order of preference:
- the hardware encoder (NVENC / Quick Sync / AMF) through Media Foundation, when available (Phase 4)
- otherwise the Microsoft software H.264 encoder (Phase 4)
- otherwise openh264, which works everywhere, including Windows "N" editions (Phase 2: the only encoder so far)

## Phase 2 results
- **Transport into the page:** a Tauri `Channel` sending raw bytes (17-byte header plus Annex B data) works. A localhost WebSocket isn't needed.
- **openh264 settings:** `CameraVideoRealTime` with 4 threads and 16 KB slices. `ScreenContentRealTime` was about 3× slower on busy content (a game) for the same output size. openh264 only spreads work across threads when a frame has several slices. Benchmarks: `cargo test -p opendesk-codec --release -- --ignored --nocapture`.
- **Measured** on an i5-12500H laptop at 1920×1080, with a game running on the shared screen, in a loopback session on a debug build:
  - about 28 fps at the 30 fps cap
  - BGRA→I420 conversion takes about 7 ms per frame and encoding about 11 ms
  - round-trip time about 4 ms
- **Not yet measured:** glass-to-glass latency between two PCs.

## Phase 4 results
- **Hardware encoding:** crates/codec now tries Media Foundation hardware encoders first (NVENC, Quick Sync, AMF), then the Microsoft software MFT, then openh264. It switches backend mid-stream if one fails, always with a fresh IDR plus SPS/PPS. The viewer reconfigures WebCodecs whenever a keyframe's codec string changes.
- On the i5-12500H laptop, Intel Quick Sync encodes 1080p in about 8.3 ms per frame (constrained baseline) and keeps to the CBR target. openh264 takes about 35 ms per frame while a game loads the CPU. On this Optimus laptop the NVIDIA MFT fails to activate and is skipped automatically.
- The loopback session still runs at about 28 fps at the 30 fps cap, and the host logs which encoder it uses.

## Consequences
- Low CPU use on the viewer and small IPC payloads.
- The host's encoder costs CPU (about 1–2 cores at 1080p30). Hardware encoding in Phase 4 removes most of that.
- H.264 patent licensing: openh264 built from source isn't covered by Cisco's license. This must be reviewed before public distribution.
