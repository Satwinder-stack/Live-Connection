//! Protocol messages. One transfer runs over one bidirectional byte stream:
//!
//! ```text
//! sender                                    receiver
//!   Offer            ─────────────────────▶
//!                    ◀─────────────────────  Accept { resume } | Reject
//!   Chunk* FileDone  ─────────────────────▶  (per file, in offer order)
//!   ...                                      verify SHA-256, rename .connected-part
//!                    ◀─────────────────────  Complete | Failed
//! Either side may send Cancel at any time; Failed reports a fatal error.
//! ```
//!
//! See [`crate::codec`] for the byte encoding.
//!
//! # Newer peers
//!
//! A peer on a newer Connected version may send message types this version doesn't know.
//! They decode as [`Control::Unknown`] (or [`Frame::Unknown`] for a new frame kind) instead of
//! failing, and fields this version doesn't know are ignored. What happens next depends on
//! where the message arrives, because a transfer is stateful (see [`crate::receive`] and
//! [`crate::send`]):
//! - where a specific message is required (the offer, the accept, the receiver's next chunk
//!   or file-done), the transfer fails with [`crate::TransferError::VersionMismatch`],
//!   telling the user to update both computers. Nothing is guessed and no data is written
//!   for it;
//! - where messages are only informational (from the receiver while the sender is sending),
//!   it is skipped and logged.

use serde::{Deserialize, Serialize};

/// Size of a full chunk: 64 KiB. The last chunk of a file may be shorter.
pub const CHUNK_SIZE: usize = 64 * 1024;

/// Identifies one transfer. Chosen by the sender; echoed in every message.
pub type TransferId = u64;

/// One file in an offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Path relative to the destination folder, `/`-separated. Checked by
    /// [`crate::sanitize_relative_path`] on the receiving side.
    pub relative_path: String,
    /// Exact size in bytes. The receiver refuses data past it.
    pub size: u64,
}

/// The list of files the sender proposes to send.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offer {
    /// The transfer's ID.
    pub transfer_id: TransferId,
    /// Files, in the order they will be sent.
    pub files: Vec<FileEntry>,
    /// Sum of all file sizes.
    pub total_size: u64,
}

impl Offer {
    /// Builds an offer, computing `total_size`.
    pub fn new(transfer_id: TransferId, files: Vec<FileEntry>) -> Self {
        let total_size = files.iter().map(|f| f.size).fold(0u64, u64::saturating_add);
        Offer {
            transfer_id,
            files,
            total_size,
        }
    }
}

/// Where to restart one file: the receiver already holds `offset` bytes of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Resume {
    /// Index into [`Offer::files`].
    pub file_index: u32,
    /// Bytes the receiver already has. The sender starts at this offset.
    pub offset: u64,
}

/// The receiver accepts the offer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Accept {
    /// The transfer's ID.
    pub transfer_id: TransferId,
    /// Files that are partly received already (from an earlier, interrupted attempt). Files not
    /// listed start at offset 0.
    pub resume: Vec<Resume>,
}

/// A piece of one file.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chunk {
    /// The transfer's ID.
    pub transfer_id: TransferId,
    /// Index into [`Offer::files`].
    pub file_index: u32,
    /// Byte offset of `data` within the file. Must continue exactly where the last chunk ended.
    pub offset: u64,
    /// At most [`CHUNK_SIZE`] bytes.
    pub data: Vec<u8>,
}

impl std::fmt::Debug for Chunk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Chunk")
            .field("transfer_id", &self.transfer_id)
            .field("file_index", &self.file_index)
            .field("offset", &self.offset)
            .field("len", &self.data.len())
            .finish()
    }
}

/// All bytes of one file have been sent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDone {
    /// The transfer's ID.
    pub transfer_id: TransferId,
    /// Index into [`Offer::files`].
    pub file_index: u32,
    /// SHA-256 of the whole file (all bytes, including any resumed prefix).
    pub sha256: [u8; 32],
}

/// Control messages, encoded as JSON frames.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Control {
    /// Sender → receiver: the files on offer.
    Offer(Offer),
    /// Receiver → sender: go ahead.
    Accept(Accept),
    /// Receiver → sender: declined.
    Reject {
        /// The transfer's ID.
        transfer_id: TransferId,
        /// Shown to the sending user.
        reason: String,
    },
    /// Sender → receiver: a file is complete.
    FileDone(FileDone),
    /// Receiver → sender: every file was received and verified.
    Complete {
        /// The transfer's ID.
        transfer_id: TransferId,
    },
    /// Either way: the user cancelled. The receiver deletes its partial files.
    Cancel {
        /// The transfer's ID.
        transfer_id: TransferId,
    },
    /// Either way: a fatal error; the transfer stops. Partial files are kept for a later resume
    /// (except one that failed its checksum).
    Failed {
        /// The transfer's ID.
        transfer_id: TransferId,
        /// Human-readable error.
        reason: String,
    },
    /// A message type from a newer version. Never sent; see the module docs.
    #[serde(other)]
    Unknown,
}

/// One frame on the wire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// A control message.
    Control(Control),
    /// File data.
    Chunk(Chunk),
    /// A frame kind from a newer version (its body is ignored). Never sent.
    Unknown {
        /// The frame's kind byte.
        kind: u8,
    },
}

impl Frame {
    /// A message or frame kind from a newer version.
    pub fn is_unknown(&self) -> bool {
        matches!(
            self,
            Frame::Unknown { .. } | Frame::Control(Control::Unknown)
        )
    }

    /// Short name for logs and errors.
    pub fn name(&self) -> &'static str {
        match self {
            Frame::Chunk(_) => "chunk",
            Frame::Unknown { .. } => "unknown frame",
            Frame::Control(c) => match c {
                Control::Offer(_) => "offer",
                Control::Accept(_) => "accept",
                Control::Reject { .. } => "reject",
                Control::FileDone(_) => "file_done",
                Control::Complete { .. } => "complete",
                Control::Cancel { .. } => "cancel",
                Control::Failed { .. } => "failed",
                Control::Unknown => "unknown message",
            },
        }
    }
}
