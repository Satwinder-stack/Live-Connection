# ADR-003: Device identity

**Status:** accepted (2026-12-21)

## Decision
On first run each installation creates:
- a **9-digit device ID**: random from the OS CSPRNG, first digit 1–9, uniform by rejection sampling.
- a **UUID**: internal, and it names the credential.
- an **Ed25519 key pair**:
  - The public key is stored in SQLite.
  - The 32-byte private seed goes to Windows Credential Manager as a generic credential, `Connected/device-key/<uuid>`, persisted for this user on this machine only (`CRED_PERSIST_LOCAL_MACHINE`, never roamed).

The secret is written before the database row. A row without a key can be recovered (keep the ID, new key pair); a key without a row cannot.

## Uniqueness
There are 900 million possible IDs. In Phase 3 the signaling server binds an ID to its public key the first time it sees it. If the ID is already bound to a different key, the client picks a new ID during that first registration, before the ID has been shared with anyone.

## Consequences
- The ID survives restarts, updates and reinstalls (the NSIS uninstaller keeps app data by default).
- Credential Manager is per-user. The Phase 5 SYSTEM service will need its own key storage (DPAPI machine scope), and an ADR will cover how it relates to the user identity.
