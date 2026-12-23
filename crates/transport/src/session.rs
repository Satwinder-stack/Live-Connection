//! Control stream, mutual authentication and video framing over one QUIC connection.

use std::time::Duration;

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use opendesk_core::{DeviceId, DeviceIdentity};
use opendesk_proto::{
    Control, EXPORTER_LABEL, MAX_CONTROL_LEN, PROTOCOL_VERSION, Role, VideoFrameHeader, decode_control,
    encode_control, hello_transcript,
};
use quinn::{Connection, RecvStream, SendStream};

use crate::{Result, TransportError};

const HELLO_TIMEOUT: Duration = Duration::from_secs(10);

/// Writes framed control messages.
pub struct ControlWriter(SendStream);

/// Reads framed control messages.
pub struct ControlReader(RecvStream);

impl ControlWriter {
    pub async fn send(&mut self, msg: &Control) -> Result<()> {
        self.0.write_all(&encode_control(msg)?).await?;
        Ok(())
    }

    /// Sends `Bye` and finishes the stream (best effort).
    pub async fn bye(&mut self, reason: &str) {
        let _ = self.send(&Control::Bye { reason: reason.into() }).await;
        let _ = self.0.finish();
    }
}

impl ControlReader {
    /// The next message this version understands. Message types from a newer version
    /// ([`Control::Unknown`]) are skipped here, so callers never see them.
    pub async fn recv(&mut self) -> Result<Control> {
        loop {
            let mut len = [0u8; 4];
            self.0.read_exact(&mut len).await?;
            let len = u32::from_le_bytes(len) as usize;
            if len > MAX_CONTROL_LEN {
                return Err(TransportError::Protocol("control message too large".into()));
            }
            let mut body = vec![0u8; len];
            self.0.read_exact(&mut body).await?;
            match decode_control(&body)? {
                Control::Unknown => tracing::debug!("skipped a control message type this version doesn't know"),
                msg => return Ok(msg),
            }
        }
    }
}

/// Who is on the other end, as proven by the handshake.
#[derive(Clone, Debug)]
pub struct Peer {
    pub device_id: DeviceId,
    pub device_name: String,
    pub public_key: [u8; 32],
    pub app_version: String,
    /// The peer's operating system (`windows`, `macos`, …); older versions report `windows`.
    pub os: String,
    pub addr: std::net::SocketAddr,
}

impl Peer {
    /// Same format as `DeviceIdentity::fingerprint`.
    pub fn fingerprint(&self) -> String {
        fingerprint(&self.public_key)
    }
}

pub fn fingerprint(public_key: &[u8; 32]) -> String {
    public_key[..8].chunks(2).map(|c| format!("{:02X}{:02X}", c[0], c[1])).collect::<Vec<_>>().join("-")
}

/// The TLS exporter that binds proofs (handshake signatures, unattended passwords) to this
/// exact connection.
pub fn exporter(conn: &Connection) -> Result<[u8; 32]> {
    let mut out = [0u8; 32];
    conn.export_keying_material(&mut out, EXPORTER_LABEL, b"")
        .map_err(|_| TransportError::Tls("keying material export failed".into()))?;
    Ok(out)
}

/// Controller side: opens the control stream.
pub async fn open_control(conn: &Connection) -> Result<(ControlWriter, ControlReader)> {
    let (s, r) = conn.open_bi().await?;
    Ok((ControlWriter(s), ControlReader(r)))
}

/// Host side: accepts the control stream.
pub async fn accept_control(conn: &Connection) -> Result<(ControlWriter, ControlReader)> {
    let (s, r) = tokio::time::timeout(HELLO_TIMEOUT, conn.accept_bi()).await.map_err(|_| TransportError::Timeout)??;
    Ok((ControlWriter(s), ControlReader(r)))
}

/// Mutual authentication. Each side signs `hello_transcript(own_role, exporter, own_key)` with
/// its device key and verifies the other side's signature. Because the exporter is unique to
/// this TLS session, a man-in-the-middle (or relay) cannot forward a signature into a different
/// connection. The caller still decides whether the proven key is the *expected* one.
pub async fn handshake(
    conn: &Connection,
    role: Role,
    identity: &DeviceIdentity,
    device_name: &str,
    app_version: &str,
    writer: &mut ControlWriter,
    reader: &mut ControlReader,
) -> Result<Peer> {
    let exporter = exporter(conn)?;
    let own_key = identity.public_key().to_bytes();
    let signature = identity.sign(&hello_transcript(role, &exporter, &own_key));

    // QUIC streams are only announced to the peer once data is sent, so the controller (which
    // opened the stream) must speak first; the host replies after receiving.
    let hello = Control::Hello {
        protocol: PROTOCOL_VERSION,
        device_id: identity.id.to_string(),
        device_name: device_name.into(),
        public_key: hex::encode(own_key),
        signature: hex::encode(signature.to_bytes()),
        app_version: app_version.into(),
        os: std::env::consts::OS.into(),
    };
    if role == Role::Controller {
        writer.send(&hello).await?;
    }
    let msg = tokio::time::timeout(HELLO_TIMEOUT, reader.recv()).await.map_err(|_| TransportError::Timeout)??;
    if role == Role::Host {
        writer.send(&hello).await?;
    }

    let Control::Hello { protocol, device_id, device_name, public_key, signature, app_version, os } = msg else {
        return Err(TransportError::Protocol("expected Hello".into()));
    };
    if protocol != PROTOCOL_VERSION {
        return Err(TransportError::Protocol(format!(
            "the other device runs an incompatible Connected version (protocol {protocol}, ours {PROTOCOL_VERSION})"
        )));
    }
    let device_id = DeviceId::parse(&device_id).map_err(|_| TransportError::Auth("invalid device ID".into()))?;
    let key_bytes: [u8; 32] = hex::decode(&public_key)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| TransportError::Auth("invalid public key".into()))?;
    let sig_bytes: [u8; 64] = hex::decode(&signature)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| TransportError::Auth("invalid signature".into()))?;
    let key = VerifyingKey::from_bytes(&key_bytes).map_err(|_| TransportError::Auth("invalid public key".into()))?;
    let peer_role = match role {
        Role::Host => Role::Controller,
        Role::Controller => Role::Host,
    };
    key.verify(&hello_transcript(peer_role, &exporter, &key_bytes), &Signature::from_bytes(&sig_bytes))
        .map_err(|_| TransportError::Auth("the other device's signature is not valid for this connection".into()))?;

    let device_name = match opendesk_proto::sanitize_display_name(&device_name) {
        n if n.is_empty() => "Unnamed device".to_string(),
        n => n,
    };
    let app_version: String = opendesk_proto::sanitize_display_name(&app_version).chars().take(32).collect();
    let os = if os.is_empty() { "windows".to_string() } else { os };
    Ok(Peer { device_id, device_name, public_key: key_bytes, app_version, os, addr: conn.remote_address() })
}

/// Writes one video frame (header + payload).
pub async fn write_video_frame(stream: &mut SendStream, header: VideoFrameHeader, data: &[u8]) -> Result<()> {
    stream.write_all(&header.encode()).await?;
    stream.write_all(data).await?;
    Ok(())
}

/// Reads one video frame. Returns `Ok(None)` when the host closed the stream cleanly.
pub async fn read_video_frame(stream: &mut RecvStream) -> Result<Option<(VideoFrameHeader, Vec<u8>)>> {
    let mut h = [0u8; VideoFrameHeader::SIZE];
    match stream.read_exact(&mut h).await {
        Ok(()) => {}
        Err(quinn::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let header = VideoFrameHeader::decode(&h)?;
    let mut data = vec![0u8; header.len as usize];
    stream.read_exact(&mut data).await?;
    Ok(Some((header, data)))
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, SocketAddr};

    use opendesk_core::Database;
    use opendesk_core::secrets::MemorySecretStore;
    use opendesk_proto::Permissions;

    use super::*;
    use crate::endpoint;

    fn identity() -> DeviceIdentity {
        DeviceIdentity::load_or_create(&Database::open_in_memory().unwrap(), &MemorySecretStore::default()).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn handshake_authenticates_both_sides_and_streams_video() {
        let host_id = identity();
        let ctl_id = identity();
        let host_ep = endpoint::bind_exact("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = host_ep.local_addr().unwrap().port();
        let host_pub = host_id.public_key().to_bytes();
        let ctl_pub = ctl_id.public_key().to_bytes();

        let host = tokio::spawn(async move {
            let conn = host_ep.accept().await.unwrap().await.unwrap();
            let (mut w, mut r) = accept_control(&conn).await.unwrap();
            let peer = handshake(&conn, Role::Host, &host_id, "host-pc", "0.1.0", &mut w, &mut r).await.unwrap();
            w.send(&Control::Accepted { permissions: Permissions::default() }).await.unwrap();
            let mut video = conn.open_uni().await.unwrap();
            let h = VideoFrameHeader { len: 3, keyframe: true, width: 2, height: 2, timestamp_us: 5 };
            write_video_frame(&mut video, h, &[1, 2, 3]).await.unwrap();
            video.finish().unwrap();
            assert!(matches!(r.recv().await.unwrap(), Control::Bye { .. }));
            peer
        });

        let ctl_ep = endpoint::client_on("127.0.0.1:0".parse().unwrap()).unwrap();
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let conn = endpoint::connect(&ctl_ep, addr, Duration::from_secs(5)).await.unwrap();
        let (mut w, mut r) = open_control(&conn).await.unwrap();
        let peer = handshake(&conn, Role::Controller, &ctl_id, "ctl-pc", "0.1.0", &mut w, &mut r).await.unwrap();
        assert_eq!(peer.public_key, host_pub);
        assert_eq!(peer.device_name, "host-pc");
        assert!(matches!(r.recv().await.unwrap(), Control::Accepted { .. }));

        let mut video = conn.accept_uni().await.unwrap();
        let (h, data) = read_video_frame(&mut video).await.unwrap().unwrap();
        assert!(h.keyframe && h.width == 2);
        assert_eq!(data, vec![1, 2, 3]);
        assert!(read_video_frame(&mut video).await.unwrap().is_none());
        // A message type from a "newer version": the host's reader skips it and sees Bye next.
        let body = br#"{"type":"fromTheFuture","x":1}"#;
        let mut raw = (body.len() as u32).to_le_bytes().to_vec();
        raw.extend_from_slice(body);
        w.0.write_all(&raw).await.unwrap();
        w.bye("done").await;

        let host_saw = host.await.unwrap();
        assert_eq!(host_saw.public_key, ctl_pub);
        assert_eq!(host_saw.device_name, "ctl-pc");
    }

    /// A peer that replays someone else's Hello (valid signature, but for another connection)
    /// must be rejected.
    #[tokio::test(flavor = "multi_thread")]
    async fn replayed_hello_is_rejected() {
        let victim = identity();
        let host_id = identity();
        let host_ep = endpoint::bind_exact("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = host_ep.local_addr().unwrap().port();

        let host = tokio::spawn(async move {
            let conn = host_ep.accept().await.unwrap().await.unwrap();
            let (mut w, mut r) = accept_control(&conn).await.unwrap();
            handshake(&conn, Role::Host, &host_id, "host", "0", &mut w, &mut r).await
        });

        // Victim's genuine signature, but over a made-up exporter (as if captured elsewhere).
        let key = victim.public_key().to_bytes();
        let forged = Control::Hello {
            protocol: PROTOCOL_VERSION,
            device_id: victim.id.to_string(),
            device_name: "victim".into(),
            public_key: hex::encode(key),
            signature: hex::encode(victim.sign(&hello_transcript(Role::Controller, &[0u8; 32], &key)).to_bytes()),
            app_version: "0".into(),
            os: String::new(),
        };
        let ctl_ep = endpoint::client_on("127.0.0.1:0".parse().unwrap()).unwrap();
        let conn = endpoint::connect(&ctl_ep, SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_secs(5))
            .await
            .unwrap();
        let (mut w, _r) = open_control(&conn).await.unwrap();
        w.send(&forged).await.unwrap();

        let res = host.await.unwrap();
        assert!(matches!(res, Err(TransportError::Auth(_))), "{res:?}");
    }
}
