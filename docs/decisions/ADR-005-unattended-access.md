# ADR-005: Unattended access (password + trusted device, opt-in)

**Status:** accepted (2026-12-22). Phase 5.

## Context
The owner wants to reach their own PCs when nobody is sitting at them. The spec requires that unattended access is:
- explicitly turned on, and never turned on automatically;
- protected by a strong password, with credentials kept in the OS credential store;
- limited to trusted devices, which can be revoked;
- always visible to the person at the PC (notifications), and easy to turn off.

There must be no hidden access and no way around the owner's consent.

## Decision
**Off by default, two factors.** A connection skips the Accept dialog only when all of these hold:
1. The owner turned on "Allow unattended access" in Settings → Security. This needs a password first, and removing the password turns the feature off.
2. The connecting device is on the trusted list, **with the same device key** it had when trusted. A device is trusted only by the owner ticking "Trust this device for unattended access" in an attended request dialog. The box is never pre-ticked.
3. The controller proves it knows the password.

**Password proof (`crates/access`):**
- The host stores only an Argon2id verifier, in Windows Credential Manager (`Connected/unattended-verifier`). The password itself is never stored or sent.
- After the device-key handshake, the host sends a salt and Argon2id costs.
- The controller answers `HMAC-SHA256(K, label ‖ TLS exporter ‖ controller key)`. The TLS exporter binds the proof to this one connection, so it can't be replayed or relayed.
- Password policy: at least 12 characters, at least 5 distinct characters, and not on a list of common passwords.
- Lockout: 5 failures in 15 minutes lock that device and that address. Every attempt also gets a growing global delay.

**Permissions.** Unattended sessions get the owner's preset permissions (Settings → Security; file receiving is off by default). The owner can change them, or revoke them live, from the indicator bar.

**Visibility.**
- Every unattended start, wrong password and lockout raises a Windows notification.
- The red indicator bar is shown for the whole session.
- The session appears in history like any other.

**Controller side.** The controller answers a challenge only from a host whose key it has pinned (`known_keys` Match). It refuses weak Argon2 parameters (`KdfParams::MIN`) and clears the typed password from memory after each attempt.

**Service.**
- An opt-in Windows service (`crates/service`) can start the app in the signed-in user's session, flagged `--unattended-agent`, so access survives sign-out and restarts.
- Installing it needs administrator approval, and only happens on the owner's click.
- The agent instance never self-updates.
- Status: the service crate exists. The app's install button and the agent mode are still being wired. Until then, unattended access works while Connected is running and a user is signed in.

**macOS.** A Mac can't be controlled yet (it only controls others), so unattended access is Windows-only. The Mac UI hides it, and the backend refuses to turn it on.

## Known limit: not a PAKE
- A party that receives a proof can try to guess the password offline, at Argon2id cost per guess.
- Mitigations:
  - the controller only answers a pinned host key, so an impostor host must first steal the host's device key;
  - minimum KDF costs, enforced by the controller;
  - the password policy.
- A PAKE (OPAQUE or SPAKE2+) would remove the limit. Consider it if unattended access is ever offered beyond the owner's own devices.

## Consequences
- Getting in unattended needs both something trusted on purpose (the device key) and something known (the password). Either alone is refused.
- Revoking a device, removing the password or switching the feature off stops future unattended connections at once. Running sessions can be ended from the bar.
- Changing a device's key (reinstall, key reset) drops its trust. The owner must re-approve it attended.

## Withdrawing access takes effect at once

Turning unattended access off, changing or removing its password, or revoking a device ends the
matching unattended sessions immediately. Every such withdrawal also bumps a counter that voids
older sessions and resume grants, including ones whose login was in progress at that moment. A
dropped unattended session may resume within 60 s only if it could start afresh: access still
on, a password still set, and the device and key still trusted. Otherwise the connection is
handled as a new request. Ctrl+Alt+Del is accepted at most once every 2 s.
