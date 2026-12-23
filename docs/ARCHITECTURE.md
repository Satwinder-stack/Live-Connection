# Connected architecture

## Components

```
 Controller PC                                          Host PC
┌──────────────────────────┐                   ┌──────────────────────────┐
│ Vue UI (WebView2)        │                   │ Vue UI: approve / revoke │
│  └ WebCodecs → <canvas>  │                   │                          │
│ Rust core                │  QUIC + TLS 1.3,  │ Rust core                │
│  ├ session / permissions │  device-key auth  │  ├ capture (WGC)         │
│  ├ transport             │◄═════════════════►│  ├ encoder (H.264)       │
│  └ SQLite, credentials   │                   │  ├ SendInput, WASAPI     │
└──────────────────────────┘                   └──────────────────────────┘
   Same Wi-Fi/LAN: direct, found by UDP broadcast.
   Over the internet: through Tailscale (100.x addresses; WireGuard; Tailscale's
   own relays if no direct path). Connected runs no servers.
```

| Component | Where | Phase |
|---|---|---|
| Desktop app | `src-tauri/`, `src/` | 1 |
| Core library | `crates/core` | 1 |
| Protocol, capture, codec, input, transport | `crates/{proto,capture,codec,input,transport}` | 2 |
| Tailscale integration (find devices, online status) | `crates/tailnet`, `src-tauri/src/tailnet.rs` | 3 |
| *(optional, future)* own signaling and relay servers | `servers/{signal,relay}` | — |
| Audio, file transfer, clipboard | `crates/{audio,transfer,clipboard}` | 4 |
| Windows service (UAC/lock screen, unattended) | `service/` | 5–6 |

Crates are added in the phase that needs them; there are no empty placeholders.

### Requirement: free, no servers
Internet connections go through Tailscale (free); Connected runs no servers of its own. Two devices connect directly whenever both are on and online; an offline device can't be reached. See [ADR-004](decisions/ADR-004-internet-via-tailscale.md). The signaling/relay rows below are kept only as a possible future option.

## Phase 1: what exists

- **Identity** (`crates/core/src/identity.rs`): 9-digit device ID, a UUID, and an Ed25519 key pair, all created once. The public key is in SQLite; the private key is only in Windows Credential Manager. If the key is lost, the ID is kept and a new key pair is generated. See [ADR-003](decisions/ADR-003-device-identity.md).
- **Database** (`crates/core/src/db.rs`): SQLite with numbered migrations (`PRAGMA user_version`). An app that finds a database from a newer version refuses to open it rather than corrupting it.
- **Settings**: one JSON document with per-field defaults, so new settings need no migration. A setting is only added when the feature it controls works.
- **Saved devices / history**: CRUD; history stores metadata only, never passwords or content.
- **App shell**: single instance, system tray, close-to-tray, start with Windows (`--minimized`), per-user NSIS installer.

## Phase 2: what exists (local network sessions)

- **Protocol** (`crates/proto`): length-prefixed JSON control messages on a bidirectional QUIC stream, and a 17-byte video frame header plus H.264 data on a unidirectional stream. Sessions use UDP port 21117 and discovery uses UDP port 21118.
- **Transport** (`crates/transport`): QUIC (quinn + rustls, TLS 1.3, ALPN `opendesk/1`) with throwaway certificates. Each side then proves its device key: it signs a transcript containing the TLS exporter value, so a Hello can't be replayed on another connection. Keepalive is 4 s and the idle timeout 20 s; there is no session time limit. Discovery broadcasts "who has ID X?" on the LAN, and only the device with that ID answers.
- **Trust on first use** (`known_keys` table): the first key seen for a device ID is pinned. If the key changes later, the request dialog warns the host (with control unticked by default), and the controller must explicitly choose to trust the new key.
- **Approval:** every incoming request opens a dialog showing the device name, ID and key fingerprint. The host picks whether mouse and keyboard are allowed, and the request expires after 60 s. At most 3 requests can be pending, one per address.
- **Capture → encode** (`crates/capture`, `crates/codec`): Windows Graphics Capture of the primary monitor, with the cursor included. BGRA→I420 is BT.709 limited range, downscaled to at most 1920 wide, then encoded with openh264 at up to 30 fps. When the screen doesn't change, no frames are sent; the viewer can request a keyframe at any time. See [ADR-002](decisions/ADR-002-video-webcodecs.md).
- **Input** (`crates/input`): `SendInput` with scan codes, and absolute coordinates mapped onto the primary monitor. Input is injected only while the matching permission is on, and every held key and button is released when a permission is revoked or the session ends.
- **Viewer:** a separate window per session. A WebCodecs decoder draws to a canvas, and the window shows fps, bitrate and round-trip time, plus the permission badges.
- **Host indicator:** an always-on-top bar shown for as long as anyone is connected. It has the peer's name, the elapsed time, mouse and keyboard toggles, and Disconnect. It can't be closed while a session is running.

Known limits:
- The primary monitor is shared first. Since Phase 4, the controller can switch screens with the Screen picker (`SelectMonitor`), which moves capture and input together.
- Self-protection: remote clicks, wheel turns and key presses aimed at Connected's own windows on the host are dropped, so a controller can't operate the indicator's permission toggles, request dialogs or settings (`opendesk_input::aimed_at_own_window`).
- UAC prompts and the lock screen can't be controlled, because they run on the secure desktop (Phase 5 service).
- Win key and Alt+Tab are handled by the controller's own Windows (Phase 4).

## Phase 3: what exists (internet through Tailscale)

- **Tailnet reading** (`crates/tailnet`): runs the local `tailscale status --json` (3 s timeout, no console window) and parses the state, this PC's 100.x address, and peers (name, address, online, OS). Connected only reads Tailscale's state and never changes its configuration.
- **Finding by ID:** besides the LAN broadcast, the discovery query is sent directly to every online tailnet peer, so a device ID works across the internet as well. The handshake still proves the device key, and the key is pinned as on the LAN.
- **Home → "Over the internet (Tailscale)":** shows Tailscale's state with a plain next step (not installed, not logged in, turned off, waiting for approval) and lists tailnet devices. "Use" fills in a device's address. Refreshes every 15 s.
- The Phase 1 "server address" setting was removed; old databases still load.

Known limits:
- Tailscale must be installed and logged in to the same account (or a shared tailnet) on both PCs.
- Windows may treat the Tailscale adapter as a public network, so the firewall must allow Connected there too. Check this during the first two-PC test.

## Phase 4: what exists (session features)

Every feature that reaches into the host is a **host permission**: it's chosen in the request dialog, where it's pre-ticked only for a device whose key is already known, and it can be turned off at any time in the red bar. Peers on older versions default the new permissions to off (`#[serde(default)]`).

| Feature | How | Permission |
|---|---|---|
| Monitors | The host lists its monitors, and the controller picks one ("Screen N"). Capture, input mapping and the red bar follow the shared monitor. | view |
| Clipboard | Text only, up to 512 KB, both ways. A watcher polls the clipboard sequence number, and our own writes are never echoed back. | `clipboard` |
| Sound | WASAPI loopback (speakers, never the microphone) → Opus at 96 kbit/s → one QUIC datagram per 20 ms. The controller uses a 60 ms jitter buffer. It opens its speakers on the first packet and can mute locally. A connection to yourself starts muted (feedback). | `audio` |
| System keys | On the controller, a low-level keyboard hook takes Win, Alt+Tab and similar keys, but only while that session's window is in the foreground and keyboard is allowed. There's a toolbar switch to keep them local. Ctrl+Alt+Del and Win+L can't be taken. | keyboard |
| Files | Controller → host only. The controller picks files in a dialog opened by Rust, so the webview never names local paths. Each transfer uses its own QUIC stream, with resume, SHA-256 checks and path sanitizing. Files are saved to `Downloads\Connected` and never opened. Revoking the permission cancels transfers in progress. | `files` |
| Quality | Speed (≤1280 px wide, 60% bitrate), Balanced, or Sharp (200% bitrate). The host restarts the encoder with a keyframe. | none |
| Encoding | Media Foundation hardware H.264 (Quick Sync, NVENC or AMF), with fallback to the Microsoft MFT and then openh264. See ADR-002. | none |
| Reconnect | See below. | none |

**Automatic reconnection.** If a session's connection dies on its own (QUIC idle timeout or reset), the host keeps a resume grant for 60 s, tied to that controller's device ID and key and to the permissions in force at that moment. The controller retries the same address every 2 s for up to 90 s. When the handshake proves the same key again, the host resumes without a new approval. The red bar is shown again, and still fails closed. A deliberate end (Disconnect on either side, or a Bye) never creates a grant. A different key at the same address is a security error that stops the session. If the grant has expired, the host's user sees a normal request.

**Stuck input.** The host releases every held key and button after 5 s without any input from the controller (held keys auto-repeat, so this only fires when the controller has stalled).

Known limits:
- Files go one way only (controller to host). A transfer stays capped at 100 GB, and free disk space isn't checked up front.
- Sound, system keys and real two-PC file transfer need the two-PC test (see docs/testing.md).
- The controller forwards every video frame to its window. If the window's decoder falls behind, it resynchronises on the next keyframe rather than queueing.

## Security rules that apply from day one

- No secrets in SQLite, logs or the frontend. `DeviceIdentity`'s `Debug` output omits the key.
- No built-in or hardcoded server. Internet access goes through the user's own Tailscale network.
- Strict CSP in release builds; the frontend can call only the app's own commands plus `window.setTheme`.
- No hidden or stealth mode. Incoming sessions will always need approval unless the owner explicitly enables unattended access (Phase 5).

## Apps that run as administrator

Windows blocks input from a normal app into elevated windows (UIPI). The host detects such a window in front and tells the controller with a fixed notice code; the controller shows its own banner. The owner can restart Connected as administrator (local click, UAC prompt) or allow the service's SYSTEM input helper, which receives validated `RawInput` over a pipe only from the verified Connected.exe in the console session. Permission checks stay in the host. See [ADR-006](decisions/ADR-006-administrator-windows.md).

## Decision records

- [ADR-001: QUIC with our own relay instead of WebRTC](decisions/ADR-001-transport-quic.md)
- [ADR-002: Decode video in WebView2 with WebCodecs](decisions/ADR-002-video-webcodecs.md)
- [ADR-003: Device identity](decisions/ADR-003-device-identity.md)
- [ADR-004: Internet connectivity through Tailscale](decisions/ADR-004-internet-via-tailscale.md)
- [ADR-005: Unattended access](decisions/ADR-005-unattended-access.md)
- [ADR-006: Controlling apps that run as administrator](decisions/ADR-006-administrator-windows.md)
