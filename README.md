# Connected

A remote desktop application for Windows 10/11 (and, in progress, macOS): view and control your other computers, with permission. Built with Tauri 2 (Rust) and Vue 3.

**For users:** see the [user guide](docs/user-guide.md). What changed in each version is in [CHANGELOG.md](CHANGELOG.md).

> **Status: Phase 4 done, Phase 5 nearly done, Phase 6 under way. macOS in progress.** Two-PC checks are still pending.
> - **Works:**
>   - remote sessions: screen view, mouse, keyboard;
>   - approval and per-feature permissions, the host indicator bar, connection history;
>   - local network, and internet through [Tailscale](https://tailscale.com) (free; no Connected servers).
> - **Phase 4:**
>   - pick which host monitor to view;
>   - clipboard text sync;
>   - the host's sound;
>   - Win / Alt+Tab sent to the host;
>   - file sending (saved in Downloads\Connected, never opened);
>   - Speed/Balanced/Sharp quality and automatic reconnection;
>   - hardware H.264 (Intel Quick Sync, NVIDIA or AMD via Media Foundation; openh264 fallback).
> - **Phase 5:** unattended access. It's off by default and needs a password plus a device you trusted. Also: trusted-device revocation, preset permissions, and Windows notifications for every unattended start, failure and lockout. Turning access off, changing the password or revoking a device ends running unattended sessions at once. See [ADR-005](docs/decisions/ADR-005-unattended-access.md). Still to come: starting through the Windows service, for access after sign-out.
> - **Phase 6 so far:**
>   - security review fixes: received files are marked as downloaded (Windows SmartScreen / macOS Gatekeeper warn before opening them), permission revokes stop file transfers mid-way, and each session window can act only on its own session;
>   - video stays live on slow or lossy links (frame pacing + BBR);
>   - benchmarks and a network simulator ([docs/testing.md](docs/testing.md));
>   - signed automatic updates from GitHub Releases, installed only when you click ([docs/releasing.md](docs/releasing.md)).
> - **macOS:** code for controlling other computers (step 1) and for being controlled (step 2) is written, but untested on a real Mac. Being controlled needs Screen Recording and Accessibility, which you allow in Settings. Unattended access stays Windows-only. Releases are ad-hoc signed for free, so each Mac shows a one-time warning. See [docs/macos.md](docs/macos.md).
>
> See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) and [docs/testing.md](docs/testing.md).

## Prerequisites

| Tool | Version | Notes |
|---|---|---|
| Rust | 1.88+ (edition 2024) | `rustup` with the MSVC toolchain |
| Visual Studio Build Tools | 2022+ | "Desktop development with C++" workload |
| Node.js | 20+ | npm included |
| WebView2 Runtime | any | Built into Windows 11. The installer fetches it on Windows 10 if missing |

## Commands

```powershell
npm install                 # frontend dependencies (first time)
npm run tauri dev           # run the app with hot reload
cargo test --workspace      # Rust unit tests
npm run typecheck           # TypeScript / Vue type-check
cargo clippy --workspace --all-targets
npm run installer           # release installer with the service → target\release\bundle\nsis\Connected_<ver>_x64-setup.exe

# timing benchmarks (convert + encoder settings, including one on your real screen)
cargo test -p opendesk-codec --release -- --ignored --nocapture
```

- **Logs:** `%LOCALAPPDATA%\app.connected.desktop\logs\connected.log` (release builds). Set `RUST_LOG=info,opendesk_lib=debug` to also log encoder timings every 5 s.
- **Data:** `%APPDATA%\app.connected.desktop\opendesk.db`.
- **Device key:** the private key is in Windows Credential Manager under `Connected/device-key/<uuid>`.

## Connecting

1. Open Connected on both PCs.
2. On the controlling PC, type the other PC's **device ID** or its **IP address**, then press Connect. A device ID is searched for on the local network and on your Tailscale devices. Over the internet you can also press "Use" next to a device under "Over the internet (Tailscale)".
   - For internet use, install Tailscale on both PCs and log in with the same account. Connected shows what's missing if it isn't set up.
3. The other PC shows a request with the device name, ID and key fingerprint. Its user chooses whether mouse and keyboard are allowed, then accepts. Nothing is shared before that.
4. While connected, the host sees a bar at the top of the screen. From it they can turn mouse and keyboard on or off, or disconnect.

**Firewall:** the first time, Windows asks whether Connected may use the network. Allow it on **private** networks. Connected uses UDP 21117 for sessions and UDP 21118 for finding devices by ID. If you clicked "Cancel", re-allow `Connected.exe` under Windows Security → Firewall → "Allow an app through firewall".

To stop accepting requests entirely, turn off Settings → Connections → "Allow incoming connection requests".

## Layout

```
crates/core/       identity, SQLite + migrations, settings, saved devices, history, known keys, OS secret storage
crates/proto/      wire protocol: control messages, video frame header, discovery packets
crates/transport/  QUIC endpoint, device-key handshake, LAN discovery
crates/capture/    Windows Graphics Capture, per monitor
crates/codec/      BGRA→I420/NV12 conversion, H.264 encoding (Media Foundation hardware, openh264 fallback)
crates/clipboard/  clipboard text read/write/watch with echo suppression
crates/audio/      WASAPI loopback capture, Opus, jitter buffer, playback
crates/keyhook/    low-level keyboard hook for system shortcuts
crates/tailnet/    reads `tailscale status --json`: state, this PC's 100.x address, peers
crates/input/      key mapping, SendInput injection with permission-safe release
crates/filetransfer/ file transfer protocol, path safety, resumable send/receive
crates/access/     unattended access: password verifier, session-bound proof, lockout, trusted devices
crates/notify/     Windows toast / macOS notifications (plain text)
crates/service/    opt-in Windows service that starts Connected for unattended access
crates/machinekey/ machine-scope secret storage for the service (DPAPI)
crates/keychain/   macOS Keychain secret storage
crates/netsim/     UDP proxy adding latency, jitter, loss and bandwidth caps (testing)
crates/bench/      encoder + QUIC pipeline benchmarks (testing)
src-tauri/         desktop shell: session orchestration, Tauri commands, tray, windows, packaging
src/               Vue 3 UI (views/, components/, lib/ipc.ts = typed command wrappers, lib/videoPlayer.ts = WebCodecs)
docs/              architecture and decision records (ADRs)
```

## Testing by hand

### Phase 1 basics
1. `npm run tauri dev`. The Home page shows a 9-digit device ID. Restart the app: the ID must be the same.
2. Devices → Add device:
   - Enter an ID and a name, then try the same ID again (rejected).
   - Rename it, star it, remove it.
   - Starred devices appear under Favorites on Home.
3. Settings:
   - Theme switches instantly.
   - "Start with Windows" adds or removes `HKCU\...\Run\Connected` (with `--minimized`).
   - "Keep running in the system tray" makes closing the window hide it to the tray.
4. Launching a second copy focuses the running window instead.

### Phase 2 sessions on one PC (no second computer needed)
1. On Home, connect to `127.0.0.1`. The request dialog appears in the same app.
2. Untick "Control the mouse" and "Use the keyboard" (on one PC, injected input would feed back into itself), then press Accept.
3. A session window opens, showing your own screen with fps, bitrate and latency, plus "Mouse off" and "Keyboard off" badges.
4. The red bar at the top of the screen is the host indicator. Turning Mouse on or off there updates the badge in the session window within a second.
5. Disconnect from either window. The session window shows "Session ended", and History lists one Outgoing and one Incoming entry.

### Phase 3 Tailscale
1. With Tailscale not installed, logged out or turned off, Home's Tailscale card says so and gives the next step.
2. Logged in on both PCs: the card shows "Connected", this PC's 100.x address, and the other PC as online. "Use" fills in its address.
3. Connect to the other PC by **device ID** while it's on a different network: it's found through Tailscale.
4. An unknown ID fails after about 5 s with a "not found on your local network…" message.

### Phase 4 on one PC
1. Connect to `127.0.0.1` as in Phase 2. Keep mouse, keyboard and sound unticked.
2. Screens: the session toolbar lists the host's monitors. Picking one switches the picture within a second.
3. Clipboard (on by default for a known device): copy some text; the log shows `clipboard text received`. Turning Clipboard off in the red bar stops it.
4. Sound: "Share sound" in the red bar starts the capture. A connection to yourself starts muted, so nothing feeds back.
5. Files: "Send files" in the session toolbar opens a picker. The file arrives in `Downloads\Connected` with an identical SHA-256, and the red bar shows "Receiving files N%". Turning Files off in the red bar cancels a transfer in progress.
6. Quality: Speed makes the picture visibly softer; Balanced restores it.
7. Reconnect: run `cargo run -p opendesk-netsim -- --target 127.0.0.1:21117` and connect to `127.0.0.1:31117`. Stop netsim for about 25 s, then start it again. The session window shows "Reconnecting…" and then continues, with no new approval. A Disconnect is never resumed.
8. Automated version of the above: see [docs/testing.md](docs/testing.md).

### Phase 4 between two PCs
- Sound: play something on the host with "Hear this computer's sound" ticked. The controller hears it about 60 ms behind. Mute works locally.
- Win keys: with keyboard allowed and the session window focused, pressing Win opens the host's Start menu, not yours. Alt+Tab switches the host's windows. Ctrl+Alt+Del and Win+L always act on your own PC. Clicking "Win keys" in the toolbar keeps them local.

### Phase 5 unattended access (one PC)
1. Settings → Security: set a password (12+ characters), then turn on "Allow unattended access". Without a password it refuses to turn on.
2. Connect to `127.0.0.1` normally. In the request dialog, tick "Trust this device for unattended access" (never pre-ticked) and accept. Disconnect.
3. On Home, click "Connect with an unattended access password", then enter a wrong password. It is refused, no dialog appears, and a "Wrong unattended password" notification is shown. Five failures lock the device out for a while.
4. Enter the right password. The session starts without a dialog, and the red bar says "Unattended".
5. Revoke the device, remove the password, or switch the feature off: the next password attempt is refused.
6. Afterwards: remove the password, which also switches the feature off.

### Phase 6 slow networks
Run `netsim --target 127.0.0.1:21117 --preset bad-wifi` (also `mobile`, `long-haul`) and connect to `127.0.0.1:31117`. The picture should stay within a fraction of a second of the host. The frame rate drops instead of the delay growing.

### Phase 2 between two PCs
1. Put both PCs on the same network (or the same Tailscale network) and open Connected on both.
2. Connect by device ID (same LAN) or by IP address.
3. Accept with mouse and keyboard allowed. Moving and clicking in the session window controls the other PC, and typing works, including shortcuts like Ctrl+C.
4. Revoking the mouse in the host's bar stops control immediately. Any held button or key is released.
5. Key change:
   - On the controlling PC, delete the `Connected/device-key/…` entry in Credential Manager and restart Connected. It keeps its ID but gets a new key.
   - Connecting again makes the host's request dialog show a "key changed" warning.
   - Reset the host's key the same way instead, and the controller refuses to continue until you press the button to trust the new key.
