# Connected on macOS

**Status: code for steps 1 and 2 is written and type-checked, but none of it has run on a real Mac yet.** Expect fixes after the first build there (see [First test on the Mac](#first-test-on-the-mac-what-to-check)).

| Step | What works | State |
|---|---|---|
| 1. Controller | A Mac connects to and controls Windows PCs and other Macs: video, mouse, keyboard, sound, clipboard, file transfer | Written, untested on a Mac |
| 2. Host | A Mac can be controlled: screen capture (ScreenCaptureKit, Retina scaled to at most 2560 px), mouse and keyboard (CGEvent), system sound (macOS 13+) | Written, untested on a Mac |
| 3. Unattended | Connecting to a Mac with nobody there | **Windows only for now.** The LaunchAgent building block (`crates/macagent`) exists, but the app doesn't offer unattended access on the Mac |

### Letting others control this Mac (step 2)

1. Open **Settings → macOS permissions** in Connected.
2. Click **Allow Screen Recording**, then **Allow Accessibility**. macOS shows its own prompt for each, and may send you to System Settings → Privacy & Security to switch Connected on. Connected asks only when you click; it never prompts by itself.
3. Restart Connected if macOS asks you to.

- Without Screen Recording, the Mac declines incoming sessions with a clear message.
- Without Accessibility, the remote side can watch but not control; the Mac shows a notification when a session starts with mouse or keyboard allowed.
- As on Windows, every session needs your approval, and the session bar stays visible while someone is connected.

## Build on the Mac

You need macOS 12.3 or later, on Apple Silicon or Intel.

1. Install the tools:

   ```sh
   xcode-select --install                                          # Apple's compilers and SDK
   curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh  # Rust
   brew install node                                               # or Node 20+ from nodejs.org
   ```

2. Get the code onto the Mac. Clone it from your GitHub repository, or copy the project folder over. Leave out `target/` and `node_modules/`; they're large and platform-specific.

3. Build and test:

   ```sh
   npm install
   cargo test --workspace
   cargo clippy --workspace --all-targets
   npm run tauri dev        # run the app
   npm run tauri build      # → target/release/bundle/dmg/Connected_<ver>_aarch64.dmg
   ```

The Windows PC can only *type-check* the Mac code (`cargo check --target aarch64-apple-darwin`). The crates with C code (SQLite, OpenH264) can't even be checked there. The real build and every test on real devices happen on the Mac.

## macOS permissions

macOS asks for these the first time they're needed. You can change them later in **System Settings → Privacy & Security**.

| Permission | Needed for | When |
|---|---|---|
| Local Network | Finding and connecting to computers on your network (macOS 15+) | Step 1 |
| Notifications | Session started, ended or refused | Step 1 |
| Screen Recording | Letting others see this Mac | Step 2 |
| Accessibility | Letting others control this Mac's mouse and keyboard | Step 2 |
| Input Monitoring | Sending system shortcuts (Cmd+Tab, Cmd+Space) to the remote computer | Step 1, optional |

These permissions are tied to the app's signature. With an unsigned build, or one signed ad hoc, macOS may ask again after every rebuild. That's normal while developing.

Notifications only work from the bundled app (`npm run tauri build`, or the `.app` in `target/`), not from `npm run tauri dev`.

## First test on the Mac: what to check

None of the Mac code has run yet, only type-checked. These need a person at the Mac:

```sh
cargo test --workspace -- --ignored --nocapture --test-threads=1   # after granting the permissions below to Terminal
```

- [ ] **Keychain:** the round-trip test passes. Expect an "allow access" prompt for unsigned builds.
- [ ] **Clipboard:** copy on one side, paste on the other, in both directions, including non-ASCII text.
- [ ] **Sound:** a Windows host's audio plays on the Mac. On a Mac host (step 2), system audio reaches the controller, and the Mac doesn't hear itself back.
- [ ] **Notifications:** session started and ended appear, from the bundled `.app` only.
- [ ] **Keyboard capture:** with Input Monitoring granted, Cmd+Tab, Cmd+Space and Ctrl+arrows reach the remote computer while the session window has focus, and stay local when it doesn't. If keys never reach the remote, the event-source check is wrong. It fails safe: the keys stay local.
- [ ] **Cmd→Ctrl:** Cmd+C and Cmd+V copy and paste on a Windows remote, and the toolbar switch turns it off.
- [ ] **Screen capture (step 2):** each display has the right size on Retina and non-Retina screens, and the cursor shows.
- [ ] **Mouse (step 2):** clicks land where expected on multi-display setups, including a display left of or above the main one. Double-click, drag and right-click work.
- [ ] **Scrolling (step 2):** the horizontal direction is right and the speed feels natural (40 px per wheel notch).
- [ ] **Modifiers (step 2):** Shift-click and Cmd-click work, and keyboard shortcuts work in Terminal and Safari.

## Mac step 3: unattended

> **Not offered in the app yet.** This section describes the `crates/macagent` building block for a later release. Today unattended access is Windows only.

Unattended access on a Mac means Connected starts in the background when you log in, so you can connect without anyone at the Mac to open it. This is done with a **per-user LaunchAgent** (`crates/macagent`). The groundwork is done, but the app doesn't offer it yet. It will be an explicit setting, never turned on by itself.

**What it installs:** one file, `~/Library/LaunchAgents/app.connected.agent.plist`, loaded into your login session with `launchctl bootstrap gui/<your uid>`. It tells macOS to:

- run `Connected --minimized --unattended-agent` when you log in;
- restart Connected if it crashes, but not after you quit it normally;
- run it only in your logged-in desktop session.

It runs as you, not as root. There is no LaunchDaemon, no helper tool and no admin password, and nothing else on the system changes.

**How to remove it:** turn the setting off in Connected, which unloads the agent and deletes the file. To remove it by hand:

```sh
launchctl bootout gui/$(id -u)/app.connected.agent
rm ~/Library/LaunchAgents/app.connected.agent.plist
```

On macOS 13 and later it also shows up in **System Settings → General → Login Items** under "Allow in the Background", where you can switch it off.

**Limits:**

- **Only after login.** macOS doesn't let apps see or control the login window, the lock screen, or FileVault's start-up unlock. After a restart, someone has to log in before you can connect. If you turn on automatic login in System Settings, the Mac logs in by itself, but that's your choice (and it's unavailable with FileVault). Windows goes further: while a session is running, its service can show and control the lock screen, the Ctrl+Alt+Del screen and UAC prompts. It can't control the sign-in screen after a restart either.
- **Permissions must already be granted.** The agent is the same app, so it needs **Screen Recording** and **Accessibility** (and Input Monitoring for system shortcuts), granted in System Settings → Privacy & Security while someone is at the Mac. An agent can't grant them, and macOS never lets software grant them by itself. Without them, nobody can see or control the Mac remotely.

To check it on a Mac (it installs and removes a real agent for the current user):

```sh
OPENDESK_TEST_APP=/Applications/Connected.app/Contents/MacOS/Connected \
  cargo test -p opendesk-macagent -- --ignored
```

## Keyboard when controlling a Windows PC from a Mac

- **Cmd** acts as **Ctrl** on the Windows PC, so Cmd+C, Cmd+V and Cmd+Z work as you'd expect. Turn this off in the session toolbar if you want a real Windows key instead.
- **Option** is **Alt**.
- Keys are sent by position, not by the letter printed on them, so the remote computer's own keyboard layout decides which character appears.

## Distributing to other Macs

### Free (the default)

Without an Apple Developer account the release workflow **ad-hoc signs** the app. This costs nothing, and the app works fully, including remote control, sound and updates. The only cost is a one-time warning per Mac:

1. Open the `.dmg` and drag **Connected** to Applications.
2. Open it. macOS says it "cannot verify" the app → click **Done** (not Move to Trash).
3. Go to **System Settings → Privacy & Security**, scroll down, and click **Open Anyway** next to Connected. Confirm with your password.

On macOS 14 and earlier, right-click the app → **Open** → **Open** also works. If someone finds that hard, this Terminal command does the same thing:

```
xattr -dr com.apple.quarantine /Applications/Connected.app
```

An app you **build yourself** on your own Mac (see [Build on the Mac](#build-on-the-mac)) never shows this warning.

**Limits of the free route:**

- After each update, macOS may ask again for **Screen Recording** and **Accessibility**, because an ad-hoc signature changes with every build. Turn Connected off and on again in **System Settings → Privacy & Security**.
- Each new download from GitHub triggers the "Open Anyway" step once. In-app updates do not.

### Paid ($99 a year): no warnings

An Apple Developer ID lets you **sign and notarize** the app. It then opens without any warning, and permissions survive updates. To sign in CI, add these repository secrets, which [.github/workflows/release.yml](../.github/workflows/release.yml) already passes to the build:

- `APPLE_CERTIFICATE` (base64 .p12) and `APPLE_CERTIFICATE_PASSWORD`
- `APPLE_SIGNING_IDENTITY`, for example `Developer ID Application: Your Name (TEAMID)`
- `APPLE_ID`, `APPLE_PASSWORD` (an app-specific password) and `APPLE_TEAM_ID`, for notarization

You can add them later. Nothing else changes.

## What's platform-specific

| Area | Windows | macOS |
|---|---|---|
| Sound playback | WASAPI | Core Audio default output unit (`crates/audio/src/coreaudio.rs`) |
| Notifications | WinRT toasts | UserNotifications (`crates/notify`) |
| Stored secrets | Credential Manager / DPAPI | Keychain (`crates/keychain`) |
| Clipboard | Win32 | NSPasteboard (`crates/clipboard`) |
| Tailscale CLI | `C:\Program Files\Tailscale\tailscale.exe` | `/Applications/Tailscale.app/Contents/MacOS/Tailscale`, Homebrew paths |
| Screen capture (step 2) | Windows Graphics Capture | ScreenCaptureKit |
| Input injection (step 2) | SendInput | CGEvent |
| Unattended service (step 3) | Windows service + secure-desktop helper | launchd agent; no login-screen control |
