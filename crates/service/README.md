# opendesk-service

**Connected Unattended Access**: an opt-in Windows service. It keeps the normal Connected app,
with its tray icon and on-screen indicator, running in the signed-in user's session, so that
people you have authorised can connect when nobody is at the PC. Nothing is installed, enabled
or elevated automatically.

## Install

Run this from an **elevated** Command Prompt or PowerShell:

```powershell
connected-service install --app "C:\Users\<you>\AppData\Local\Connected\Connected.exe" [--unattended] [--allow-software-sas] [--allow-elevated-input]
```

- Install **copies itself to `%ProgramFiles%\Connected\Service\connected-service.exe`**. Only
  SYSTEM and Administrators can write to that folder; Users can read and run it. It then
  registers that copy, never the per-user exe, because the service runs as LocalSystem.
- It registers "Connected Unattended Access" in services.msc. The start type is Manual, or
  Automatic with `--unattended` or `--allow-elevated-input`.
- It creates `%ProgramData%\Connected\service\` (SYSTEM and Administrators only), which holds
  `config.json` (no secrets), the machine secret store, and `logs\service.log`.
- `--allow-software-sas` lets the service send Ctrl+Alt+Del by setting the
  `SoftwareSASGeneration` policy. The previous value is recorded so uninstall can restore it.
- `--allow-elevated-input` lets remote input reach administrator windows (see below). The
  service then starts with Windows, also without `--unattended`, so the app can ask for it.

## Other commands

| Command | Elevated | What it does |
|---|---|---|
| `connected-service unattended on` / `off` | yes | Allows or withdraws unattended access (start type Automatic or Manual; starts or stops the service) |
| `connected-service elevated-input on` / `off` | yes | Allows or forbids remote input into administrator windows (restarts the service; start type Automatic while either this or unattended access is on) |
| `connected-service status` | no | Shows the service state, start type, command line and policy |
| `connected-service uninstall` | yes | Stops and removes the service. Deletes the Program Files copy, `%ProgramData%\Connected\service`, and the `%ProgramFiles%\Connected` / `%ProgramData%\Connected` folders if they are left empty. Restores the SAS policy if install changed it. If the copy is in use (e.g. you ran uninstall from it), Windows deletes it at the next restart. |

## For the app

`opendesk_service::request(&Request)` talks to `\\.\pipe\opendesk-service`. The messages are
`Status`, `SendSas`, `EnableUnattended { enabled }`, `RemoteSession { active }` and
`StartInputHelper` (sent for you by `input_helper::Client::connect`). Only SYSTEM and the user at the
console can connect, requests must come from the active console session, and each connection
has 5 seconds in total. The service starts the app as
`opendesk.exe --minimized --unattended-agent`.

## Secure desktop (lock screen, Ctrl+Alt+Del screen, UAC)

While the app holds a remote-session lease (`Request::RemoteSession { active: true }`, sent at
least every 15 s), unattended access is on, and the console's input desktop is Winlogon, the
service starts `connected-service --secure-desktop-helper <session> <service-pid> <agent-pid>` as SYSTEM on
`winsta0\Winlogon`. The helper:

- always shows a red, topmost banner, "Connected: remote session in progress", and exits
  without capturing anything if it can't;
- serves `\\.\pipe\opendesk-secure-<session>` to **the agent process only** (its PID is checked
  on every connection; the DACL also limits it to SYSTEM and the console user, from that session). `get_frame` returns raw BGRA frames at no more than
  10 fps (`u32` LE length, then `{width, height, stride, format}`, then pixels); `input`
  injects mouse and keyboard input;
- exits when the desktop goes back to Default, the service stops, or after 30 s without a
  request.

Ctrl+Alt+Del is still `Request::SendSas` on the service pipe. Not covered: the sign-in screen
after boot or sign-out (nobody is signed in, so no app runs). See `src/secure_desktop.rs`.

## Administrator windows (elevated input)

The app runs at medium integrity, so Windows (UIPI) blocks its injected input over windows of
elevated processes: Device Manager, an administrator's command prompt, installers. With
`install … --allow-elevated-input` or `elevated-input on` (off by default; config field
`allow_elevated_input`), the service can pass that input on with SYSTEM rights:

1. The app calls `input_helper::Client::connect()` while a session allows mouse or keyboard.
   It sends `StartInputHelper` to the service.
2. The service refuses unless all of these hold:
   - the setting is on;
   - the caller's image (`QueryFullProcessImageNameW`) is `config.app_path`;
   - the caller is in the console session.

   It also refuses while another client holds a helper, and limits starts to a few a minute.
   Otherwise it starts `connected-service --input-helper <session> <service-pid> <client-pid>`
   as SYSTEM on `winsta0\default`. The arguments are fixed: nothing from the request reaches
   the command line but the caller's verified PID.
3. The helper serves `\\.\pipe\opendesk-input-<session>`. The DACL is SYSTEM plus the console
   user, remote clients are rejected, and only that PID from that session may connect, once.
   The client checks the pipe is owned by SYSTEM (or Administrators), so a squatter on the name
   cannot collect keystrokes.
4. Messages are length-prefixed JSON, at most 64 KiB:
   - `hello {v: 1}` is answered with `ready` or `refused {reason}`;
   - then `input {inputs}`, at most 64 `opendesk_input::RawInput`, all valid or the batch is
     dropped, with no answer;
   - and `releaseAll`.
   Injection is capped at 2000 inputs/s; key and button releases always pass.
5. It injects only while the input desktop is `Default`. On the secure desktop (UAC prompt,
   lock screen) input is dropped: that is the secure-desktop helper's job, under unattended
   access only.
6. It releases every key and button it pressed on `releaseAll`, on disconnect, and before it
   exits. It exits when any of these happens:
   - the client disconnects or ends;
   - nobody connects within 10 s;
   - the service process ends, or sets its SYSTEM-only stop event;
   - the console session changes.
   It logs counts only, never keys.

Residual risk, accepted with the opt-in: while a helper runs, code running as the signed-in
user that can take over the Connected process could drive administrator windows. See
`src/input_helper.rs` and ADR-006.

## macOS is different

This crate is Windows-only. On a Mac, unattended access is a per-user LaunchAgent
(`crates/macagent`, described in [docs/macos.md](../../docs/macos.md#mac-step-3-unattended)), and it does
less:

- There is **no system service and no secure-desktop equivalent**. macOS gives no app access
  to the lock screen, the login window or authorization prompts, so nothing like the
  secure-desktop helper or `SendSas` exists there. The Mac is reachable only while a user is
  logged in and the screen is unlocked.
- It needs **no elevation**: the agent runs as the user, from `~/Library/LaunchAgents`.
- Screen Recording and Accessibility must have been granted to the app beforehand, by
  someone at the Mac.

## Who may ask for what

Both pipes let any process of the console user *connect*. Requests that raise access are
accepted only from **the agent**, the Connected app the service itself started, identified by
`GetNamedPipeClientProcessId`. The service keeps the agent's process handle open, so the PID
cannot be reused while it is trusted.

| Request | Who |
|---|---|
| `Status`, `RemoteSession { active: false }`, `EnableUnattended { enabled: false }` | the console user (any process) |
| `RemoteSession { active: true }`, `SendSas`, `EnableUnattended { enabled: true }` | the agent only |
| anything on the secure-desktop helper's pipe (frames, input) | the agent only |
| `StartInputHelper` | the installed app (`config.app_path`) in the console session, if elevated input is allowed |
| anything on the input helper's pipe | the process the helper was started for |

The lease ends when the agent exits or is replaced. A helper bound to an old agent is stopped,
and restarted for the new one if a session is still active. The helper also exits by itself
when the agent process ends.

**Remaining risk (out of scope):** code running as the same user that injects itself *into* the
agent process can act as the agent. The same holds for any user-mode remote-access tool. It
needs a process the user already runs to be compromised.
