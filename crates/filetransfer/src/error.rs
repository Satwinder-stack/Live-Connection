//! Error types.

use std::io;
use std::path::PathBuf;

/// Why a relative path from an offer was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathRejection {
    /// The path is empty.
    #[error("the path is empty")]
    Empty,
    /// The path starts with a separator (absolute, UNC `\\server\share`, or `\\?\` prefix).
    #[error("absolute, UNC and device paths are not allowed")]
    Absolute,
    /// The path contains `:` (drive letter `C:` or an NTFS alternate data stream `a.txt:s`).
    #[error("drive letters and alternate data streams (':') are not allowed")]
    DriveOrStream,
    /// Two separators in a row, or a trailing separator.
    #[error("the path has an empty component")]
    EmptyComponent,
    /// A `.` component.
    #[error("'.' components are not allowed")]
    CurrentDir,
    /// A `..` component.
    #[error("'..' components are not allowed")]
    ParentDir,
    /// A character Windows does not allow in file names (`<>"|?*` or a control character).
    #[error("character {0:?} is not allowed in file names")]
    InvalidChar(char),
    /// A component ending in `.` or space, which Windows silently strips.
    #[error("names ending in a dot or space are not allowed")]
    TrailingDotOrSpace,
    /// A Windows reserved device name such as `CON`, `NUL`, `COM1` (with or without extension).
    #[error("reserved device names (CON, NUL, COM1, ...) are not allowed")]
    ReservedName,
    /// A component or the whole path is too long.
    #[error("the path is too long")]
    TooLong,
    /// Too many nested folders.
    #[error("the path is nested too deeply")]
    TooDeep,
}

/// Errors from building, sending or receiving a transfer.
#[derive(Debug, thiserror::Error)]
pub enum TransferError {
    /// A path in the offer (or a local file to send) failed the safety checks.
    #[error("unsafe path {path:?}: {reason}")]
    UnsafePath {
        /// The path as offered.
        path: String,
        /// Which rule it broke.
        reason: PathRejection,
    },
    /// A file would land outside the destination folder (for example through a symlink or
    /// junction inside it).
    #[error("refusing to write outside the destination folder: {0}")]
    OutsideDestination(PathBuf),
    /// A file system operation failed.
    #[error("{context}: {source}")]
    Io {
        /// What was being done.
        context: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// The offer is malformed (no files, sizes don't add up, duplicate paths...).
    #[error("invalid offer: {0}")]
    BadOffer(String),
    /// The offer exceeds the receiver's limits ([`crate::ReceiveOptions`]).
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// The peer sent something the protocol does not allow at this point.
    #[error("protocol error: {0}")]
    Protocol(String),
    /// A chunk would write past the size declared in the offer.
    #[error("file {file_index}: data past the declared size of {declared} bytes")]
    SizeExceeded {
        /// Index of the file in the offer.
        file_index: u32,
        /// Size declared in the offer.
        declared: u64,
    },
    /// A chunk did not continue where the previous one ended.
    #[error("file {file_index}: chunk at offset {got}, expected {expected}")]
    OutOfOrder {
        /// Index of the file in the offer.
        file_index: u32,
        /// Offset the receiver expected.
        expected: u64,
        /// Offset in the chunk.
        got: u64,
    },
    /// A file was declared finished before all its bytes arrived.
    #[error("file {file_index}: expected {expected} bytes, received {received}")]
    Incomplete {
        /// Index of the file in the offer.
        file_index: u32,
        /// Size declared in the offer.
        expected: u64,
        /// Bytes received.
        received: u64,
    },
    /// The SHA-256 of the received bytes does not match the sender's. The `.connected-part` file
    /// has been deleted.
    #[error("file {file_index}: checksum mismatch, the partial file was deleted")]
    ChecksumMismatch {
        /// Index of the file in the offer.
        file_index: u32,
    },
    /// A local file changed size while it was being sent.
    #[error("file changed while being sent: {0}")]
    SourceChanged(PathBuf),
    /// A local path cannot be sent (not a regular file or folder, or its name is not Unicode).
    #[error("cannot send {0}")]
    UnsupportedSource(PathBuf),
    /// The receiver declined the offer.
    #[error("the transfer was declined: {0}")]
    Rejected(String),
    /// Cancelled on this side through [`crate::CancelToken`].
    #[error("the transfer was cancelled")]
    CancelledLocally,
    /// The other side cancelled.
    #[error("the other side cancelled the transfer")]
    CancelledByPeer,
    /// The other side hit an error and stopped.
    #[error("the other side stopped the transfer: {0}")]
    PeerFailed(String),
    /// The other side sent a message this version doesn't know where a specific one was
    /// required: it runs a different (newer) Connected.
    #[error("{VERSION_MISMATCH}")]
    VersionMismatch,
}

/// What the user is told when the other computer's Connected speaks a newer protocol.
pub const VERSION_MISMATCH: &str =
    "The other computer runs a different Connected version. Install the latest on both.";

pub(crate) fn io_err(context: impl std::fmt::Display, source: io::Error) -> TransferError {
    TransferError::Io {
        context: context.to_string(),
        source,
    }
}
