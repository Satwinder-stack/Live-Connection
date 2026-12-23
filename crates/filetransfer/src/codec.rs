//! Framing: how [`Frame`]s become bytes on a stream.
//!
//! Every frame is `u32 little-endian body length` followed by the body. The body's first byte
//! is the kind:
//! - `0`: control message, JSON ([`Control`]);
//! - `1`: chunk, binary: `transfer_id u64 LE`, `file_index u32 LE`, `offset u64 LE`, then the
//!   data (≤ [`CHUNK_SIZE`] bytes). Binary so that file data is not inflated by JSON.
//!
//! Any other kind decodes as [`Frame::Unknown`] (a newer version's frame; the length prefix
//! lets it be skipped safely), and an unknown control `type` as [`Control::Unknown`].

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::TransferError;
use crate::error::io_err;
use crate::protocol::{CHUNK_SIZE, Chunk, Control, Frame};

/// Largest frame body accepted (16 MiB), which bounds memory for a hostile peer. An offer of
/// 100 000 files fits comfortably.
pub const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;

const KIND_CONTROL: u8 = 0;
const KIND_CHUNK: u8 = 1;
const CHUNK_HEADER: usize = 8 + 4 + 8;

/// Encodes a frame, including its length prefix.
///
/// # Errors
///
/// [`TransferError::Protocol`] for a chunk over [`CHUNK_SIZE`];
/// [`TransferError::LimitExceeded`] for a frame over [`MAX_FRAME_BYTES`].
pub fn encode_frame(frame: &Frame) -> Result<Vec<u8>, TransferError> {
    if frame.is_unknown() {
        return Err(TransferError::Protocol(
            "an unknown message can't be sent".into(),
        ));
    }
    let mut out = vec![0u8; 4];
    match frame {
        Frame::Unknown { .. } => unreachable!("refused above"),
        Frame::Control(c) => {
            out.push(KIND_CONTROL);
            serde_json::to_writer(&mut out, c)
                .map_err(|e| TransferError::Protocol(e.to_string()))?;
        }
        Frame::Chunk(c) => {
            if c.data.len() > CHUNK_SIZE {
                return Err(TransferError::Protocol(format!(
                    "chunk of {} bytes exceeds {CHUNK_SIZE}",
                    c.data.len()
                )));
            }
            out.reserve(1 + CHUNK_HEADER + c.data.len());
            out.push(KIND_CHUNK);
            out.extend_from_slice(&c.transfer_id.to_le_bytes());
            out.extend_from_slice(&c.file_index.to_le_bytes());
            out.extend_from_slice(&c.offset.to_le_bytes());
            out.extend_from_slice(&c.data);
        }
    }
    let body = out.len() - 4;
    if body > MAX_FRAME_BYTES {
        return Err(TransferError::LimitExceeded(format!(
            "frame of {body} bytes"
        )));
    }
    out[..4].copy_from_slice(&(body as u32).to_le_bytes());
    Ok(out)
}

/// Decodes a frame body (without the length prefix).
///
/// # Errors
///
/// [`TransferError::Protocol`] for anything malformed.
pub fn decode_frame(body: &[u8]) -> Result<Frame, TransferError> {
    let (&kind, rest) = body
        .split_first()
        .ok_or_else(|| TransferError::Protocol("empty frame".into()))?;
    match kind {
        KIND_CONTROL => serde_json::from_slice::<Control>(rest)
            .map(Frame::Control)
            .map_err(|e| TransferError::Protocol(format!("bad control message: {e}"))),
        KIND_CHUNK => {
            if rest.len() < CHUNK_HEADER {
                return Err(TransferError::Protocol("truncated chunk header".into()));
            }
            let data = &rest[CHUNK_HEADER..];
            if data.len() > CHUNK_SIZE {
                return Err(TransferError::Protocol(format!(
                    "chunk of {} bytes exceeds {CHUNK_SIZE}",
                    data.len()
                )));
            }
            let u64_at = |i: usize| u64::from_le_bytes(rest[i..i + 8].try_into().expect("8 bytes"));
            Ok(Frame::Chunk(Chunk {
                transfer_id: u64_at(0),
                file_index: u32::from_le_bytes(rest[8..12].try_into().expect("4 bytes")),
                offset: u64_at(12),
                data: data.to_vec(),
            }))
        }
        other => Ok(Frame::Unknown { kind: other }),
    }
}

/// Writes one frame and flushes.
///
/// # Errors
///
/// Encoding errors (see [`encode_frame`]) or [`TransferError::Io`].
pub async fn write_frame<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    frame: &Frame,
) -> Result<(), TransferError> {
    let bytes = encode_frame(frame)?;
    writer
        .write_all(&bytes)
        .await
        .map_err(|e| io_err("send", e))?;
    writer.flush().await.map_err(|e| io_err("send", e))
}

/// Reads one frame. Returns `Ok(None)` if the stream ends cleanly between frames.
///
/// Not cancel-safe: if the future is dropped part-way, the stream is left mid-frame.
///
/// # Errors
///
/// [`TransferError::Io`], [`TransferError::Protocol`] (truncated or malformed frame) or
/// [`TransferError::LimitExceeded`] (frame over [`MAX_FRAME_BYTES`]).
pub async fn read_frame<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
) -> Result<Option<Frame>, TransferError> {
    let mut header = [0u8; 4];
    let mut got = 0;
    while got < header.len() {
        let n = reader
            .read(&mut header[got..])
            .await
            .map_err(|e| io_err("receive", e))?;
        if n == 0 {
            return if got == 0 {
                Ok(None)
            } else {
                Err(TransferError::Protocol("truncated frame header".into()))
            };
        }
        got += n;
    }
    let len = u32::from_le_bytes(header) as usize;
    if len == 0 {
        return Err(TransferError::Protocol("empty frame".into()));
    }
    if len > MAX_FRAME_BYTES {
        return Err(TransferError::LimitExceeded(format!(
            "frame of {len} bytes"
        )));
    }
    let mut body = vec![0u8; len];
    reader.read_exact(&mut body).await.map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            TransferError::Protocol("connection closed mid-frame".into())
        } else {
            io_err("receive", e)
        }
    })?;
    decode_frame(&body).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Accept, FileDone, FileEntry, Offer, Resume};

    fn round_trip(frame: Frame) {
        let bytes = encode_frame(&frame).unwrap();
        assert_eq!(
            u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize,
            bytes.len() - 4
        );
        assert_eq!(decode_frame(&bytes[4..]).unwrap(), frame);
    }

    #[test]
    fn frames_round_trip() {
        round_trip(Frame::Control(Control::Offer(Offer::new(
            7,
            vec![FileEntry {
                relative_path: "a/b.txt".into(),
                size: 3,
            }],
        ))));
        round_trip(Frame::Control(Control::Accept(Accept {
            transfer_id: 7,
            resume: vec![Resume {
                file_index: 0,
                offset: 2,
            }],
        })));
        round_trip(Frame::Control(Control::FileDone(FileDone {
            transfer_id: 7,
            file_index: 0,
            sha256: [9; 32],
        })));
        round_trip(Frame::Control(Control::Cancel { transfer_id: 7 }));
        round_trip(Frame::Chunk(Chunk {
            transfer_id: u64::MAX,
            file_index: 3,
            offset: 1 << 40,
            data: vec![1, 2, 3],
        }));
        round_trip(Frame::Chunk(Chunk {
            transfer_id: 1,
            file_index: 0,
            offset: 0,
            data: vec![0xAB; CHUNK_SIZE],
        }));
    }

    #[test]
    fn oversized_chunk_is_refused_both_ways() {
        let big = Frame::Chunk(Chunk {
            transfer_id: 1,
            file_index: 0,
            offset: 0,
            data: vec![0; CHUNK_SIZE + 1],
        });
        assert!(matches!(
            encode_frame(&big),
            Err(TransferError::Protocol(_))
        ));
        let mut body = vec![KIND_CHUNK];
        body.extend_from_slice(&[0; CHUNK_HEADER]);
        body.extend_from_slice(&vec![0; CHUNK_SIZE + 1]);
        assert!(matches!(
            decode_frame(&body),
            Err(TransferError::Protocol(_))
        ));
    }

    #[test]
    fn malformed_bodies_are_refused() {
        assert!(decode_frame(&[]).is_err());
        assert!(decode_frame(&[KIND_CHUNK, 1, 2]).is_err());
        assert!(decode_frame(&[KIND_CONTROL, b'{']).is_err());
        // Garbage is still an error, unknown or not.
        assert!(decode_frame(&[KIND_CONTROL, b'x', b'y']).is_err());
        assert!(decode_frame(&[KIND_CONTROL]).is_err());
        assert!(
            decode_frame(&[KIND_CONTROL, b'{', b'}']).is_err(),
            "no type"
        );
        // A known type with a wrong field type is not mistaken for an unknown one.
        assert!(control(r#"{"type":"cancel","transfer_id":"x"}"#).is_err());
    }

    fn control(json: &str) -> Result<Frame, TransferError> {
        let mut body = vec![KIND_CONTROL];
        body.extend_from_slice(json.as_bytes());
        decode_frame(&body)
    }

    #[test]
    fn newer_messages_and_fields_are_tolerated() {
        // An unknown message type, with fields of its own.
        assert_eq!(
            control(r#"{"type":"progress_ack","transfer_id":3,"bytes":99}"#).unwrap(),
            Frame::Control(Control::Unknown)
        );
        // A known message with an extra field.
        assert_eq!(
            control(r#"{"type":"cancel","transfer_id":3,"why":"new field"}"#).unwrap(),
            Frame::Control(Control::Cancel { transfer_id: 3 })
        );
        // A new frame kind.
        let f = decode_frame(&[9, 1, 2, 3]).unwrap();
        assert_eq!(f, Frame::Unknown { kind: 9 });
        assert!(f.is_unknown());
        // Never sent.
        assert!(encode_frame(&f).is_err());
        assert!(encode_frame(&Frame::Control(Control::Unknown)).is_err());
    }

    #[tokio::test]
    async fn stream_reading_handles_eof_and_limits() {
        // Clean EOF.
        let mut empty: &[u8] = &[];
        assert!(read_frame(&mut empty).await.unwrap().is_none());
        // Truncated header.
        let mut short: &[u8] = &[1, 0];
        assert!(matches!(
            read_frame(&mut short).await,
            Err(TransferError::Protocol(_))
        ));
        // Oversized length is refused before allocating.
        let huge = ((MAX_FRAME_BYTES + 1) as u32).to_le_bytes();
        let mut r: &[u8] = &huge;
        assert!(matches!(
            read_frame(&mut r).await,
            Err(TransferError::LimitExceeded(_))
        ));
        // Truncated body.
        let mut bytes =
            encode_frame(&Frame::Control(Control::Complete { transfer_id: 1 })).unwrap();
        bytes.pop();
        let mut r: &[u8] = &bytes;
        assert!(matches!(
            read_frame(&mut r).await,
            Err(TransferError::Protocol(_))
        ));
    }
}
