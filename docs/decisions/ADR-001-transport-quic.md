# ADR-001: QUIC with our own relay instead of WebRTC

**Status:** accepted (2026-12-21)

## Context
Both ends of a session are our own Rust code. The spec suggested WebRTC for NAT traversal and transport. In Rust that means either webrtc-rs, which is mid-rewrite with an unstable API, or Google's libwebrtc, a large C++ build that's fragile on Windows and adds tens of MB.

## Decision
Use QUIC (`quinn`, MIT/Apache-2.0) for every peer-to-peer channel:
- video as unreliable datagrams
- input, clipboard and control on reliable streams
- files on their own streams

NAT traversal:
1. The signaling server tells each peer the other's public address.
2. Both peers send UDP at the same time (hole punching).
3. If no direct path appears within a few seconds, both connect to our relay, which forwards packets.
4. The relay also listens on TCP/443 for networks that block UDP.

The QUIC/TLS 1.3 session runs end to end between the peers. Each side authenticates the other's certificate against the Ed25519 device key the signaling server vouches for. The relay therefore cannot read or alter traffic.

## Consequences
- One transport, one crypto layer and one dependency for all features.
- We write our own hole punching and relay, which is a modest amount of code.
- WebRTC's tuned congestion control isn't available, so we need our own adaptive bitrate. It will be driven by QUIC RTT and loss statistics plus decoder feedback.
- STUN/TURN are replaced by the signaling server and our relay, so coturn isn't needed.
