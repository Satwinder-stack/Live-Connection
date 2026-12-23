# ADR-006: Controlling apps that run as administrator

## Status

Accepted. Written, not yet tested on two PCs.

## Context

Windows blocks input sent by a normal app into windows of apps running at a higher integrity
level, such as Device Manager, Registry Editor or an administrator terminal. This is User
Interface Privilege Isolation (UIPI). In a session, the controller sees such a window, but
the mouse freezes over it and keys do nothing. Users expect to be able to control these
apps.

## Decision

Two ways, both chosen by the host's owner on the host and both off by default.

1. **Restart Connected as administrator** (Settings → *Apps that run as administrator*).
   - Only a local click starts it. The main window can call it; session and indicator windows
     can't, and nothing the controller sends can.
   - Windows shows its UAC prompt, and the owner's approval is the consent.
   - It is refused during a session and in the service's background copy.
   - It lasts until Connected is restarted normally.
2. **Allow control of administrator windows** (Settings, service section). This turns on an
   input helper in the Connected service (`connected-service.exe`, SYSTEM):
   - Turning it on or off runs the service exe elevated (`install --allow-elevated-input`, or
     `elevated-input on|off`), so Windows asks for administrator approval each time.
   - When a session has mouse or keyboard allowed, Connected asks the service to start the
     helper and then sends input to it instead of calling `SendInput` itself.
   - If the helper is missing, refuses, or its pipe fails, Connected falls back to
     `SendInput`.
   - While the option is on, the service runs automatically, even if unattended access is
     off. Turning both off stops it.
   - Helper starts are rate-limited to about 1 every 3 s and 5 a minute. Connected retries
     every 15 s at most.

When neither is on, the host notices once a second whether the window in front belongs to a
higher-integrity process. When it does, the host tells the controller with a fixed code
(`HostNotice { notice: "elevatedWindow" }`). The controller shows its own one-line banner,
once per such window.

## Threat model of the input helper

The helper can inject input into anything on the Default desktop of the console session, so
the rules are strict.

- **Who may start it:** the service starts it only when all of these hold:
  - `allow_elevated_input` is set;
  - the caller's image path equals the configured, installed `Connected.exe`;
  - the caller runs in the console session.
- **Who may talk to it:**
  - The pipe's DACL allows only SYSTEM and the console user.
  - The helper accepts exactly one client: the process ID the service verified.
- **The lease:** the connection is the lease. The helper exits after releasing every key and
  button it pressed when any of these happens:
  - the client disconnects or ends;
  - nobody connects within 10 s;
  - the service ends;
  - the console session changes;
  - the owner turns the option off.
- **What it injects:** only `RawInput` from `crates/input`:
  - The set is closed: absolute mouse moves within 0..=65535, buttons, wheel steps up to
    ±1200, and scan codes or virtual keys.
  - `RawInput::is_valid` checks every entry, and a batch with any invalid entry is dropped
    whole.
  - Batches are at most 64 entries, with a cap of 2000 inputs/s.
  - The helper can't send unicode text, extra flags, or anything other than mouse and keyboard
    input.
- **Where it injects:**
  - Only the Default desktop. On the secure desktop (UAC prompts, the lock screen,
    Ctrl+Alt+Del) it drops input and releases held keys.
  - So UAC prompts in attended sessions stay out of reach. Only the unattended secure-desktop
    helper ([ADR-005](ADR-005-unattended-access.md)) covers those.
- **Permissions stay in Connected:**
  - The host decides what is allowed (mouse, keyboard, and never Connected's own windows)
    before anything reaches the pipe.
  - Revoking a permission in the red bar stops input at once, and dropping both mouse and
    keyboard closes the helper connection.
- **Logs** record counts, never key contents.

Residual risk: while a helper is running, code running as the same user that takes over the
real Connected.exe (by injecting into it) passes the image-path and PID checks. It could then
drive administrator windows through the helper. The checks only stop other programs from
using the helper directly. Without the option, such code could already drive everything a
normal app can reach, so the option adds administrator windows to that reach. This is why the
option exists only as an opt-in: off by default, administrator approval to turn it on, and a
one-line explanation next to the checkbox.

## Consequences

- The owner can explain a frozen mouse and fix it locally.
- The UAC prompt itself (secure desktop) still can't be controlled in attended sessions.
- Until the two-PC test, the helper path is untested end to end. The fallback to `SendInput`
  keeps sessions working if it fails.
