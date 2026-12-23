# ADR-004: Internet connectivity through Tailscale (no Connected servers)

**Status:** accepted (2026-12-21). Replaces the signaling/relay server plan for Phase 3.

## Context
The owner wants internet access to cost nothing and not depend on any always-on machine of theirs. Running our own signaling and relay servers needs hosting, and free hosting tiers can change or be withdrawn.

## Decision
Connected uses **Tailscale** (free personal plan) as its internet transport:
- Each PC runs Tailscale, signed in to the owner's tailnet, and gets a stable private address (100.x.y.z or fd7a:…).
- Connected connects to that address exactly as on a LAN: same QUIC session, the same device-key handshake, and the same approval prompt.
- Tailscale handles NAT traversal and falls back to its own DERP relays. Traffic is encrypted by WireGuard *and* by Connected's TLS 1.3.
- Phase 3 integrates with the local Tailscale client (`tailscale status --json`):
  - discover the owner's devices, and resolve a 9-digit Connected ID by asking each online tailnet peer;
  - show which saved devices are online.

## Consequences
- $0 and no servers to run. Connected itself stays server-free.
- Both PCs must be powered on, online, and running Tailscale and Connected. An offline device can't be reached (by design).
- Every PC needs Tailscale and access to the same tailnet (owner's devices, or nodes shared with them). This doesn't suit ad-hoc support for strangers' PCs.
- Depends on a third-party service and its free-plan terms. Nothing in Connected's protocol is Tailscale-specific, so a self-hosted server (the original plan) or another overlay network (ZeroTier, Headscale) can be added later without changing sessions.
- The "server address" setting from Phase 1 was removed in Phase 3.
