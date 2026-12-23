//! File transfer for remote sessions, independent of the transport.
//!
//! The crate has three layers, each usable on its own:
//! - [`protocol`] and [`codec`]: the messages and their framing on a byte stream.
//! - [`SendPlan`] / [`FileReader`] (sender) and [`Receiver`] (receiver): synchronous state
//!   machines over `std::fs`. They build offers, chunk files, write `.connected-part` files,
//!   verify SHA-256, and rename without overwriting.
//! - [`send`] / [`read_offer`] + [`receive`] / [`reject`]: async drivers over any tokio
//!   `AsyncRead` + `AsyncWrite` pair. The session maps these onto one QUIC bidirectional stream.
//!
//! # Safety of received files
//!
//! Every offered path passes [`sanitize_relative_path`]. Before writing, each folder is created
//! one level at a time, symlinks and junctions are refused, and the canonical parent must lie
//! inside the destination. Data past a file's declared size is refused. A file is renamed to its
//! final name only after its SHA-256 matches. Received files are never opened or executed.
//!
//! # Resume
//!
//! A dropped connection leaves `<name>.connected-part` files behind. When the same files are
//! offered again into the same folder, the receiver reports how many bytes it already has
//! ([`protocol::Accept::resume`]). The sender re-reads that prefix only to hash it and sends
//! the rest. A user cancel deletes the partial files instead.

pub mod codec;
mod error;
mod mark;
pub mod protocol;
mod sanitize;
mod sink;
mod source;
mod transfer;

pub use codec::{MAX_FRAME_BYTES, decode_frame, encode_frame, read_frame, write_frame};
pub use error::{PathRejection, TransferError, VERSION_MISMATCH};
pub use protocol::{
    Accept, CHUNK_SIZE, Chunk, Control, FileDone, FileEntry, Frame, Offer, Resume, TransferId,
};
pub use sanitize::{
    MAX_COMPONENT_CHARS, MAX_DEPTH, MAX_PATH_CHARS, is_reserved_name, numbered_name,
    sanitize_relative_path,
};
pub use sink::{PART_SUFFIX, ReceiveOptions, Receiver};
pub use source::{FileReader, MAX_FILES, SendPlan};
pub use transfer::{CancelToken, read_offer, receive, reject, send};

/// How far a transfer has got. Resumed bytes count as done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Progress {
    /// Bytes sent or received so far.
    pub bytes_done: u64,
    /// Total bytes in the offer.
    pub total_bytes: u64,
    /// Files completed (sent, or received and verified).
    pub files_done: u32,
    /// Files in the offer.
    pub total_files: u32,
}

#[cfg(test)]
pub(crate) mod testutil {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    /// A unique folder under the system temp folder, deleted on drop.
    pub struct TempDir(PathBuf);

    impl TempDir {
        pub fn new() -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos();
            let dir = std::env::temp_dir().join(format!(
                "opendesk-ft-test-{}-{}-{nanos}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}
