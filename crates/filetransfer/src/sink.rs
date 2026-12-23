//! Receiving side, file-system part: a state machine that writes chunks into
//! `<name>.connected-part` files, verifies SHA-256 and renames to the final name.
//!
//! Received files are only written and renamed: never opened by the shell or executed.

use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::io_err;
use crate::protocol::{CHUNK_SIZE, Chunk, FileDone, Offer, Resume, TransferId};
use crate::sanitize::{numbered_name, sanitize_relative_path};
use crate::source::{MAX_FILES, digest, hash_prefix};
use crate::{Progress, TransferError};

/// Suffix of a file being received: `photo.jpg` is written as
/// `photo.jpg.<key>.connected-part` (see [`part_name`]) and renamed when its checksum verifies.
pub const PART_SUFFIX: &str = ".connected-part";

/// Most `name (n)` alternatives tried when a name is taken.
const MAX_NAME_ATTEMPTS: u32 = 10_000;

/// Limits the receiver enforces on an offer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiveOptions {
    /// Most files in one offer. Default [`MAX_FILES`].
    pub max_files: usize,
    /// Largest total size in bytes. Default: no limit.
    pub max_total_bytes: u64,
    /// Mark received files as downloaded from another computer (Windows `Zone.Identifier`,
    /// macOS quarantine), so the OS checks them before they're opened or run. Default: on.
    pub mark_downloaded: bool,
    /// Who is sending: the sender's authenticated device ID. Partial files are keyed to it, so
    /// only the same sender can resume (or discard) them. Default: empty.
    pub sender: String,
}

impl Default for ReceiveOptions {
    fn default() -> Self {
        ReceiveOptions {
            max_files: MAX_FILES,
            max_total_bytes: u64::MAX,
            mark_downloaded: true,
            sender: String::new(),
        }
    }
}

/// Receives the files of one accepted [`Offer`] into a destination folder.
///
/// Feed it every [`Chunk`] and [`FileDone`] in order. Partial files are kept when the receiver
/// is dropped, so a later attempt with the same offer resumes them ([`Receiver::resume_points`]).
/// Call [`Receiver::discard_parts`] when the user cancels.
#[derive(Debug)]
pub struct Receiver {
    dest: PathBuf,
    transfer_id: TransferId,
    slots: Vec<Slot>,
    bytes_done: u64,
    files_done: u32,
    total_bytes: u64,
    mark_downloaded: bool,
}

#[derive(Debug)]
struct Slot {
    rel: PathBuf,
    /// The part file's name, `name.<key>.connected-part`.
    part_name: OsString,
    size: u64,
    resume_from: u64,
    state: SlotState,
}

#[derive(Debug)]
enum SlotState {
    Pending,
    Writing {
        file: File,
        part: PathBuf,
        written: u64,
        hasher: Sha256,
    },
    Done,
    Failed,
}

impl Receiver {
    /// Validates `offer` and prepares to receive into `dest` (which must exist).
    ///
    /// Every path is checked with [`crate::sanitize_relative_path`]; duplicates (ignoring case)
    /// and paths that are both a file and a folder are refused. Existing `.connected-part` files
    /// from an earlier attempt are found and reported by [`Receiver::resume_points`].
    ///
    /// # Errors
    ///
    /// [`TransferError::UnsafePath`], [`TransferError::BadOffer`],
    /// [`TransferError::LimitExceeded`], or [`TransferError::Io`] if `dest` is not a folder.
    pub fn new(
        dest: &Path,
        offer: &Offer,
        options: &ReceiveOptions,
    ) -> Result<Self, TransferError> {
        let dest = fs::canonicalize(dest)
            .map_err(|e| io_err(format!("open destination {}", dest.display()), e))?;
        if !dest.is_dir() {
            return Err(io_err(
                format!("open destination {}", dest.display()),
                io::Error::new(io::ErrorKind::NotADirectory, "not a folder"),
            ));
        }
        let rels = validate_offer(offer, options)?;
        let slots: Vec<Slot> = rels
            .into_iter()
            .zip(&offer.files)
            .enumerate()
            .map(|(i, (rel, f))| {
                let name = rel.file_name().expect("validated paths have a file name");
                let part_name = part_name(&options.sender, offer, i, name);
                Slot {
                    resume_from: existing_part_len(&dest, &rel, &part_name, f.size),
                    rel,
                    part_name,
                    size: f.size,
                    state: SlotState::Pending,
                }
            })
            .collect();
        let bytes_done = slots.iter().map(|s| s.resume_from).sum();
        Ok(Receiver {
            dest,
            transfer_id: offer.transfer_id,
            slots,
            bytes_done,
            files_done: 0,
            total_bytes: offer.total_size,
            mark_downloaded: options.mark_downloaded,
        })
    }

    /// The canonical destination folder.
    pub fn destination(&self) -> &Path {
        &self.dest
    }

    /// Files already partly on disk, to send back in [`crate::protocol::Accept`].
    pub fn resume_points(&self) -> Vec<Resume> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, s)| s.resume_from > 0)
            .map(|(i, s)| Resume {
                file_index: i as u32,
                offset: s.resume_from,
            })
            .collect()
    }

    /// Bytes and files received so far, counting resumed bytes as received.
    pub fn progress(&self) -> Progress {
        Progress {
            bytes_done: self.bytes_done,
            total_bytes: self.total_bytes,
            files_done: self.files_done,
            total_files: self.slots.len() as u32,
        }
    }

    /// True once every file has been verified and renamed.
    pub fn is_complete(&self) -> bool {
        self.files_done as usize == self.slots.len()
    }

    /// Writes one chunk.
    ///
    /// # Errors
    ///
    /// [`TransferError::OutOfOrder`] unless the chunk continues exactly where the file stands;
    /// [`TransferError::SizeExceeded`] for data past the declared size;
    /// [`TransferError::Protocol`] for a wrong transfer, unknown file, empty or oversized
    /// chunk, or a finished file; [`TransferError::Io`];
    /// [`TransferError::OutsideDestination`] if the target folder escapes `dest`.
    pub fn write_chunk(&mut self, chunk: &Chunk) -> Result<(), TransferError> {
        let i = self.index(chunk.transfer_id, chunk.file_index)?;
        if chunk.data.is_empty() || chunk.data.len() > CHUNK_SIZE {
            return Err(TransferError::Protocol(format!(
                "chunk of {} bytes",
                chunk.data.len()
            )));
        }
        if matches!(self.slots[i].state, SlotState::Pending) {
            self.open_slot(i)?;
        }
        let slot = &mut self.slots[i];
        let SlotState::Writing {
            file,
            written,
            hasher,
            ..
        } = &mut slot.state
        else {
            return Err(TransferError::Protocol(format!(
                "chunk for finished file {}",
                chunk.file_index
            )));
        };
        if chunk.offset != *written {
            return Err(TransferError::OutOfOrder {
                file_index: chunk.file_index,
                expected: *written,
                got: chunk.offset,
            });
        }
        let len = chunk.data.len() as u64;
        if written.checked_add(len).is_none_or(|end| end > slot.size) {
            return Err(TransferError::SizeExceeded {
                file_index: chunk.file_index,
                declared: slot.size,
            });
        }
        file.write_all(&chunk.data)
            .map_err(|e| io_err("write", e))?;
        hasher.update(&chunk.data);
        *written += len;
        self.bytes_done += len;
        Ok(())
    }

    /// Completes one file: checks its size and SHA-256, then renames the part file to the final
    /// name, or to `name (1).ext` (and so on) if that is taken. Returns the final path.
    ///
    /// # Errors
    ///
    /// [`TransferError::Incomplete`] if bytes are missing (the part file is kept);
    /// [`TransferError::ChecksumMismatch`] (the part file is deleted);
    /// [`TransferError::Protocol`]; [`TransferError::Io`].
    pub fn finish_file(&mut self, done: &FileDone) -> Result<PathBuf, TransferError> {
        let i = self.index(done.transfer_id, done.file_index)?;
        if matches!(self.slots[i].state, SlotState::Pending) {
            // Empty file, or one fully received in an earlier attempt.
            self.open_slot(i)?;
        }
        let slot = &mut self.slots[i];
        let state = std::mem::replace(&mut slot.state, SlotState::Failed);
        let SlotState::Writing {
            file,
            part,
            written,
            hasher,
        } = state
        else {
            slot.state = state;
            return Err(TransferError::Protocol(format!(
                "file {} is already finished",
                done.file_index
            )));
        };
        if written != slot.size {
            // Keep the part file for a resume.
            return Err(TransferError::Incomplete {
                file_index: done.file_index,
                expected: slot.size,
                received: written,
            });
        }
        if digest(hasher) != done.sha256 {
            drop(file);
            if let Err(e) = fs::remove_file(&part) {
                tracing::warn!(part = %part.display(), "could not delete part file: {e}");
            }
            self.bytes_done -= written;
            return Err(TransferError::ChecksumMismatch {
                file_index: done.file_index,
            });
        }
        file.sync_all()
            .map_err(|e| io_err(format!("write {}", part.display()), e))?;
        drop(file);
        let name = slot
            .rel
            .file_name()
            .expect("validated paths have a file name");
        let final_path = place(&part, name)?;
        slot.state = SlotState::Done;
        self.files_done += 1;
        Ok(final_path)
    }

    /// Deletes every unfinished `.connected-part` file of this offer (for a user cancel).
    /// Files already completed are kept.
    pub fn discard_parts(&mut self) {
        for slot in &mut self.slots {
            let part = match std::mem::replace(&mut slot.state, SlotState::Failed) {
                SlotState::Writing { file, part, .. } => {
                    drop(file);
                    Some(part)
                }
                SlotState::Pending if slot.resume_from > 0 => {
                    Some(self.dest.join(&slot.rel).with_file_name(&slot.part_name))
                }
                SlotState::Done => {
                    slot.state = SlotState::Done;
                    None
                }
                _ => None,
            };
            if let Some(part) = part
                && let Err(e) = fs::remove_file(&part)
                && e.kind() != io::ErrorKind::NotFound
            {
                tracing::warn!(part = %part.display(), "could not delete part file: {e}");
            }
        }
        self.bytes_done = self
            .slots
            .iter()
            .filter(|s| matches!(s.state, SlotState::Done))
            .map(|s| s.size)
            .sum();
    }

    fn index(&self, transfer_id: TransferId, file_index: u32) -> Result<usize, TransferError> {
        if transfer_id != self.transfer_id {
            return Err(TransferError::Protocol(format!(
                "message for transfer {transfer_id}, expected {}",
                self.transfer_id
            )));
        }
        let i = file_index as usize;
        if i >= self.slots.len() {
            return Err(TransferError::Protocol(format!(
                "no file {file_index} in the offer"
            )));
        }
        Ok(i)
    }

    /// Creates the folders, then creates or reopens the part file.
    fn open_slot(&mut self, i: usize) -> Result<(), TransferError> {
        let slot = &mut self.slots[i];
        let parent = ensure_parent_inside(&self.dest, &slot.rel)?;
        let part = parent.join(&slot.part_name);
        let ctx = |what: &str| format!("{what} {}", part.display());
        if let Ok(meta) = fs::symlink_metadata(&part)
            && !meta.file_type().is_file()
        {
            return Err(TransferError::OutsideDestination(part));
        }
        let mut hasher = Sha256::new();
        let file = if slot.resume_from > 0 {
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .open(&part)
                .map_err(|e| io_err(ctx("open"), e))?;
            let len = file.metadata().map_err(|e| io_err(ctx("read"), e))?.len();
            if len < slot.resume_from {
                return Err(io_err(
                    ctx("resume"),
                    io::Error::other("partial file shrank"),
                ));
            }
            // Drop anything past what we reported, then hash the kept prefix (leaves the
            // cursor at the end, where the next chunk goes).
            file.set_len(slot.resume_from)
                .map_err(|e| io_err(ctx("truncate"), e))?;
            hash_prefix(&mut file, slot.resume_from, &mut hasher)
                .map_err(|e| io_err(ctx("read"), e))?;
            file
        } else {
            OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&part)
                .map_err(|e| io_err(ctx("create"), e))?
        };
        // Marked from the first byte; the rename to the final name keeps the mark.
        if self.mark_downloaded {
            crate::mark::mark_downloaded(&part);
        }
        slot.state = SlotState::Writing {
            file,
            part,
            written: slot.resume_from,
            hasher,
        };
        Ok(())
    }
}

fn validate_offer(offer: &Offer, options: &ReceiveOptions) -> Result<Vec<PathBuf>, TransferError> {
    if offer.files.is_empty() {
        return Err(TransferError::BadOffer("no files".into()));
    }
    if offer.files.len() > options.max_files.min(u32::MAX as usize) {
        return Err(TransferError::LimitExceeded(format!(
            "{} files (limit {})",
            offer.files.len(),
            options.max_files
        )));
    }
    let sum = offer
        .files
        .iter()
        .try_fold(0u64, |acc, f| acc.checked_add(f.size))
        .ok_or_else(|| TransferError::BadOffer("sizes overflow".into()))?;
    if sum != offer.total_size {
        return Err(TransferError::BadOffer(format!(
            "total_size {} but files add up to {sum}",
            offer.total_size
        )));
    }
    if sum > options.max_total_bytes {
        return Err(TransferError::LimitExceeded(format!(
            "{sum} bytes (limit {})",
            options.max_total_bytes
        )));
    }

    // NTFS is case-insensitive: "A.txt" and "a.txt" would share one part file.
    let mut files = HashSet::new();
    let mut dirs = HashSet::new();
    let mut rels = Vec::with_capacity(offer.files.len());
    for f in &offer.files {
        let rel = sanitize_relative_path(&f.relative_path).map_err(|reason| {
            TransferError::UnsafePath {
                path: f.relative_path.clone(),
                reason,
            }
        })?;
        let key = f.relative_path.replace('\\', "/").to_lowercase();
        let conflict = || {
            TransferError::BadOffer(format!(
                "{:?} appears twice, or as both file and folder",
                f.relative_path
            ))
        };
        if dirs.contains(&key) || !files.insert(key.clone()) {
            return Err(conflict());
        }
        for (i, _) in key.match_indices('/') {
            let prefix = &key[..i];
            if files.contains(prefix) {
                return Err(conflict());
            }
            dirs.insert(prefix.to_owned());
        }
        rels.push(rel);
    }
    Ok(rels)
}

/// Creates the parent folders of `rel` under `dest` one by one, refusing symlinks and junctions,
/// then confirms the canonical parent is inside `dest`. Returns the canonical parent.
fn ensure_parent_inside(dest: &Path, rel: &Path) -> Result<PathBuf, TransferError> {
    let mut dir = dest.to_path_buf();
    if let Some(parent) = rel.parent() {
        for component in parent.components() {
            let Component::Normal(name) = component else {
                return Err(TransferError::OutsideDestination(dest.join(rel)));
            };
            dir.push(name);
            match fs::symlink_metadata(&dir) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(TransferError::OutsideDestination(dir));
                }
                Ok(m) if m.is_dir() => {}
                Ok(_) => {
                    return Err(io_err(
                        format!("create folder {}", dir.display()),
                        io::Error::new(io::ErrorKind::AlreadyExists, "a file has that name"),
                    ));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&dir)
                        .map_err(|e| io_err(format!("create folder {}", dir.display()), e))?;
                }
                Err(e) => return Err(io_err(format!("read {}", dir.display()), e)),
            }
        }
    }
    let canonical =
        fs::canonicalize(&dir).map_err(|e| io_err(format!("resolve {}", dir.display()), e))?;
    if !canonical.starts_with(dest) {
        return Err(TransferError::OutsideDestination(dir));
    }
    Ok(canonical)
}

/// Size of an existing part file `part_name` beside `rel`, if it is a regular file inside `dest`
/// no larger than `size`; otherwise 0 (start over).
fn existing_part_len(dest: &Path, rel: &Path, part_name: &OsStr, size: u64) -> u64 {
    let target = dest.join(rel);
    let Some(parent) = target.parent() else {
        return 0;
    };
    let Ok(parent) = fs::canonicalize(parent) else {
        return 0;
    };
    if !parent.starts_with(dest) {
        return 0;
    }
    match fs::symlink_metadata(parent.join(part_name)) {
        Ok(m) if m.file_type().is_file() && m.len() <= size => m.len(),
        _ => 0,
    }
}

/// The part file name for file `index` (named `name`) of `offer` from `sender`:
/// `name.<key>.connected-part`, where the key is 64 bits of SHA-256 over the sender, every path
/// and size in the offer, and the index.
///
/// It ties a partial file to the device that sent it and to that exact offer. Another sender
/// offering the same name writes a part of its own: it can't learn how much of someone else's
/// file has arrived, and a checksum failure on its side can't delete the other part. The
/// transfer ID is left out on purpose: each attempt gets a new one, and re-sending the same
/// files from the same device is exactly when a resume should happen.
pub(crate) fn part_name(sender: &str, offer: &Offer, index: usize, name: &OsStr) -> OsString {
    let mut h = Sha256::new();
    h.update(b"opendesk-part-v1\0");
    h.update((sender.len() as u64).to_le_bytes());
    h.update(sender.as_bytes());
    h.update((offer.files.len() as u64).to_le_bytes());
    for f in &offer.files {
        h.update((f.relative_path.len() as u64).to_le_bytes());
        h.update(f.relative_path.as_bytes());
        h.update(f.size.to_le_bytes());
    }
    h.update((index as u64).to_le_bytes());
    let key: String = h.finalize()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let mut s = name.to_os_string();
    s.push(format!(".{key}{PART_SUFFIX}"));
    s
}

/// Moves `part` to `name` in the same folder without overwriting anything: the final name is
/// reserved with `create_new` first, then the part file replaces that empty placeholder.
fn place(part: &Path, name: &OsStr) -> Result<PathBuf, TransferError> {
    let dir = part.parent().expect("part files live in a folder");
    let name = name.to_str().expect("validated paths are Unicode");
    for n in 0..MAX_NAME_ATTEMPTS {
        let candidate = dir.join(if n == 0 {
            name.to_owned()
        } else {
            numbered_name(name, n)
        });
        if fs::symlink_metadata(&candidate).is_ok() {
            continue;
        }
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(placeholder) => {
                drop(placeholder);
                return match fs::rename(part, &candidate) {
                    Ok(()) => Ok(candidate),
                    Err(e) => {
                        let _ = fs::remove_file(&candidate);
                        Err(io_err(format!("rename to {}", candidate.display()), e))
                    }
                };
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(io_err(format!("create {}", candidate.display()), e)),
        }
    }
    Err(io_err(
        format!("name {name}"),
        io::Error::new(io::ErrorKind::AlreadyExists, "no free name"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PathRejection;
    use crate::protocol::FileEntry;
    use crate::source::FileReader;
    use crate::testutil::TempDir;

    fn offer(files: &[(&str, u64)]) -> Offer {
        Offer::new(
            9,
            files
                .iter()
                .map(|&(p, s)| FileEntry {
                    relative_path: p.into(),
                    size: s,
                })
                .collect(),
        )
    }

    fn sha(data: &[u8]) -> [u8; 32] {
        let mut h = Sha256::new();
        h.update(data);
        digest(h)
    }

    fn chunk(file_index: u32, offset: u64, data: &[u8]) -> Chunk {
        Chunk {
            transfer_id: 9,
            file_index,
            offset,
            data: data.to_vec(),
        }
    }

    fn done(file_index: u32, data: &[u8]) -> FileDone {
        FileDone {
            transfer_id: 9,
            file_index,
            sha256: sha(data),
        }
    }

    fn new_rx(dest: &Path, o: &Offer) -> Receiver {
        Receiver::new(dest, o, &ReceiveOptions::default()).unwrap()
    }

    /// Where file `i` of `o` is written while partial, for the default (empty) sender.
    fn part_at(dest: &Path, o: &Offer, i: usize) -> PathBuf {
        let target = dest.join(&o.files[i].relative_path);
        let name = target.file_name().unwrap().to_owned();
        target.with_file_name(part_name("", o, i, &name))
    }

    #[test]
    fn writes_verifies_and_renames() {
        let tmp = TempDir::new();
        let o = offer(&[("dir/a.txt", 5), ("empty", 0)]);
        let mut rx = new_rx(tmp.path(), &o);
        rx.write_chunk(&chunk(0, 0, b"hel")).unwrap();
        assert!(part_at(tmp.path(), &o, 0).exists());
        rx.write_chunk(&chunk(0, 3, b"lo")).unwrap();
        let p = rx.finish_file(&done(0, b"hello")).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"hello");
        assert!(!part_at(tmp.path(), &o, 0).exists());
        let p = rx.finish_file(&done(1, b"")).unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"");
        assert!(rx.is_complete());
        assert_eq!(
            rx.progress(),
            Progress {
                bytes_done: 5,
                total_bytes: 5,
                files_done: 2,
                total_files: 2
            }
        );
    }

    #[cfg(windows)]
    #[test]
    fn received_files_are_marked_as_downloaded() {
        let zone = |p: &Path| {
            let mut s = p.as_os_str().to_owned();
            s.push(":Zone.Identifier");
            fs::read_to_string(s).ok()
        };
        let tmp = TempDir::new();
        // Also over an existing name, where the part file replaces a placeholder.
        fs::write(tmp.path().join("b.exe"), b"mine").unwrap();
        let o = offer(&[("a.exe", 2), ("b.exe", 2)]);
        let mut rx = new_rx(tmp.path(), &o);
        rx.write_chunk(&chunk(0, 0, b"MZ")).unwrap();
        assert_eq!(
            zone(&part_at(tmp.path(), &o, 0)).as_deref(),
            Some(crate::mark::ZONE_IDENTIFIER),
            "marked while still partial"
        );
        let a = rx.finish_file(&done(0, b"MZ")).unwrap();
        rx.write_chunk(&chunk(1, 0, b"MZ")).unwrap();
        let b = rx.finish_file(&done(1, b"MZ")).unwrap();
        assert_eq!(b.file_name().unwrap(), "b (1).exe");
        for p in [&a, &b] {
            assert_eq!(
                zone(p).as_deref(),
                Some(crate::mark::ZONE_IDENTIFIER),
                "{}",
                p.display()
            );
        }
        assert_eq!(
            zone(&tmp.path().join("b.exe")),
            None,
            "existing file untouched"
        );

        // Off when asked.
        let tmp = TempDir::new();
        let o = offer(&[("c.exe", 2)]);
        let options = ReceiveOptions {
            mark_downloaded: false,
            ..ReceiveOptions::default()
        };
        let mut rx = Receiver::new(tmp.path(), &o, &options).unwrap();
        rx.write_chunk(&chunk(0, 0, b"MZ")).unwrap();
        let c = rx.finish_file(&done(0, b"MZ")).unwrap();
        assert_eq!(zone(&c), None);
    }

    #[test]
    fn existing_names_get_numbered_and_are_not_overwritten() {
        let tmp = TempDir::new();
        fs::write(tmp.path().join("a.txt"), b"original").unwrap();
        fs::write(tmp.path().join("a (1).txt"), b"original 1").unwrap();
        let o = offer(&[("a.txt", 3)]);
        let mut rx = new_rx(tmp.path(), &o);
        rx.write_chunk(&chunk(0, 0, b"new")).unwrap();
        let p = rx.finish_file(&done(0, b"new")).unwrap();
        assert_eq!(p.file_name().unwrap(), "a (2).txt");
        assert_eq!(fs::read(tmp.path().join("a.txt")).unwrap(), b"original");
        assert_eq!(
            fs::read(tmp.path().join("a (1).txt")).unwrap(),
            b"original 1"
        );
    }

    #[test]
    fn checksum_mismatch_deletes_part_and_errors() {
        let tmp = TempDir::new();
        let o = offer(&[("a.bin", 4)]);
        let mut rx = new_rx(tmp.path(), &o);
        rx.write_chunk(&chunk(0, 0, b"abcd")).unwrap();
        let err = rx.finish_file(&done(0, b"abcX")).unwrap_err();
        assert!(matches!(
            err,
            TransferError::ChecksumMismatch { file_index: 0 }
        ));
        assert!(!part_at(tmp.path(), &o, 0).exists());
        assert!(!tmp.path().join("a.bin").exists());
    }

    #[test]
    fn resume_after_partial_write() {
        let tmp = TempDir::new();
        let src_dir = TempDir::new();
        let data: Vec<u8> = (0..CHUNK_SIZE * 3 + 10)
            .map(|i| (i * 7 % 256) as u8)
            .collect();
        let src = src_dir.path().join("big.bin");
        fs::write(&src, &data).unwrap();
        let o = offer(&[("big.bin", data.len() as u64)]);

        // First attempt: one and a half chunks arrive, then the connection drops.
        {
            let mut rx = new_rx(tmp.path(), &o);
            let mut reader = FileReader::open(&src, 9, 0, data.len() as u64, 0).unwrap();
            rx.write_chunk(&reader.next_chunk().unwrap().unwrap())
                .unwrap();
            let mut half = reader.next_chunk().unwrap().unwrap();
            half.data.truncate(CHUNK_SIZE / 2);
            rx.write_chunk(&half).unwrap();
        }
        let have = (CHUNK_SIZE + CHUNK_SIZE / 2) as u64;
        assert_eq!(
            fs::metadata(part_at(tmp.path(), &o, 0)).unwrap().len(),
            have
        );

        // Second attempt: the receiver reports what it has; the sender starts there.
        let mut rx = new_rx(tmp.path(), &o);
        assert_eq!(
            rx.resume_points(),
            vec![Resume {
                file_index: 0,
                offset: have
            }]
        );
        assert_eq!(rx.progress().bytes_done, have);
        let mut reader = FileReader::open(&src, 9, 0, data.len() as u64, have).unwrap();
        while let Some(c) = reader.next_chunk().unwrap() {
            rx.write_chunk(&c).unwrap();
        }
        let p = rx.finish_file(&reader.finish().unwrap()).unwrap();
        assert_eq!(fs::read(p).unwrap(), data);
    }

    fn rx_from(dest: &Path, o: &Offer, sender: &str) -> Receiver {
        let options = ReceiveOptions {
            sender: sender.into(),
            ..ReceiveOptions::default()
        };
        Receiver::new(dest, o, &options).unwrap()
    }

    #[test]
    fn parts_resume_only_for_the_same_sender_and_offer() {
        let tmp = TempDir::new();
        let o = offer(&[("report.pdf", 6), ("notes.txt", 2)]);
        // Sender A gets half of report.pdf across, then drops.
        {
            let mut rx = rx_from(tmp.path(), &o, "111222333");
            rx.write_chunk(&chunk(0, 0, b"abc")).unwrap();
        }
        let a_part = {
            let name = OsStr::new("report.pdf");
            tmp.path().join(part_name("111222333", &o, 0, name))
        };
        assert_eq!(fs::metadata(&a_part).unwrap().len(), 3);

        // Sender B offering the same names sees nothing of A's part, and a checksum failure
        // on its side leaves A's part alone.
        let mut rx = rx_from(tmp.path(), &o, "444555666");
        assert!(rx.resume_points().is_empty());
        rx.write_chunk(&chunk(0, 0, b"zzzzzz")).unwrap();
        assert!(rx.finish_file(&done(0, b"abcdef")).is_err());
        rx.discard_parts();
        assert_eq!(fs::metadata(&a_part).unwrap().len(), 3);

        // A different offer from A (one more file) doesn't pick it up either.
        let bigger = offer(&[("report.pdf", 6), ("notes.txt", 2), ("x", 1)]);
        assert!(
            rx_from(tmp.path(), &bigger, "111222333")
                .resume_points()
                .is_empty()
        );

        // The same files from A again, under a new transfer ID, resume.
        let mut again = o.clone();
        again.transfer_id += 1;
        let mut rx = rx_from(tmp.path(), &again, "111222333");
        assert_eq!(
            rx.resume_points(),
            vec![Resume {
                file_index: 0,
                offset: 3
            }]
        );
        let mut c = chunk(0, 3, b"def");
        c.transfer_id = again.transfer_id;
        rx.write_chunk(&c).unwrap();
        let mut d = done(0, b"abcdef");
        d.transfer_id = again.transfer_id;
        let p = rx.finish_file(&d).unwrap();
        assert_eq!(fs::read(p).unwrap(), b"abcdef");
        assert!(!a_part.exists());
    }

    #[test]
    fn part_names_differ_by_sender_offer_and_index() {
        let o = offer(&[("a", 1), ("b", 1)]);
        let n = |s: &str, o: &Offer, i: usize| part_name(s, o, i, OsStr::new("a"));
        let base = n("1", &o, 0);
        assert!(
            base.to_str().unwrap().starts_with("a.")
                && base.to_str().unwrap().ends_with(PART_SUFFIX)
        );
        assert_eq!(base.len(), "a.".len() + 16 + PART_SUFFIX.len());
        assert_eq!(base, n("1", &o, 0), "stable");
        assert_ne!(base, n("2", &o, 0));
        assert_ne!(base, n("1", &o, 1));
        assert_ne!(base, n("1", &offer(&[("a", 2), ("b", 1)]), 0));
        let mut other_id = o.clone();
        other_id.transfer_id += 7;
        assert_eq!(
            base,
            n("1", &other_id, 0),
            "transfer ID is not part of the key"
        );
    }

    #[test]
    fn oversized_part_is_not_resumed() {
        let tmp = TempDir::new();
        let o = offer(&[("a.txt", 3)]);
        fs::write(part_at(tmp.path(), &o, 0), b"too long").unwrap();
        let mut rx = new_rx(tmp.path(), &o);
        assert!(rx.resume_points().is_empty());
        rx.write_chunk(&chunk(0, 0, b"abc")).unwrap();
        let p = rx.finish_file(&done(0, b"abc")).unwrap();
        assert_eq!(fs::read(p).unwrap(), b"abc");
    }

    #[test]
    fn enforces_declared_size_and_order() {
        let tmp = TempDir::new();
        let o = offer(&[("a", 4)]);
        let mut rx = new_rx(tmp.path(), &o);
        rx.write_chunk(&chunk(0, 0, b"ab")).unwrap();
        assert!(matches!(
            rx.write_chunk(&chunk(0, 0, b"ab")),
            Err(TransferError::OutOfOrder {
                expected: 2,
                got: 0,
                ..
            })
        ));
        assert!(matches!(
            rx.write_chunk(&chunk(0, 2, b"cde")),
            Err(TransferError::SizeExceeded { declared: 4, .. })
        ));
        assert!(matches!(
            rx.finish_file(&done(0, b"ab")),
            Err(TransferError::Incomplete { received: 2, .. })
        ));
    }

    #[test]
    fn rejects_bad_chunks() {
        let tmp = TempDir::new();
        let o = offer(&[("a", 4)]);
        let mut rx = new_rx(tmp.path(), &o);
        let mut wrong_id = chunk(0, 0, b"a");
        wrong_id.transfer_id = 1;
        assert!(matches!(
            rx.write_chunk(&wrong_id),
            Err(TransferError::Protocol(_))
        ));
        assert!(matches!(
            rx.write_chunk(&chunk(1, 0, b"a")),
            Err(TransferError::Protocol(_))
        ));
        assert!(matches!(
            rx.write_chunk(&chunk(0, 0, b"")),
            Err(TransferError::Protocol(_))
        ));
    }

    #[test]
    fn rejects_bad_offers() {
        let tmp = TempDir::new();
        let check =
            |o: Offer| Receiver::new(tmp.path(), &o, &ReceiveOptions::default()).unwrap_err();
        assert!(matches!(check(offer(&[])), TransferError::BadOffer(_)));
        assert!(matches!(
            check(offer(&[("../evil", 1)])),
            TransferError::UnsafePath {
                reason: PathRejection::ParentDir,
                ..
            }
        ));
        assert!(matches!(
            check(offer(&[("ok", 1), ("C:\\Windows\\evil.dll", 1)])),
            TransferError::UnsafePath {
                reason: PathRejection::DriveOrStream,
                ..
            }
        ));
        assert!(matches!(
            check(offer(&[("a.txt", 1), ("A.TXT", 1)])),
            TransferError::BadOffer(_)
        ));
        assert!(matches!(
            check(offer(&[("a", 1), ("a/b", 1)])),
            TransferError::BadOffer(_)
        ));
        assert!(matches!(
            check(offer(&[("a/b", 1), ("A", 1)])),
            TransferError::BadOffer(_)
        ));
        let mut lying = offer(&[("a", 1)]);
        lying.total_size = 0;
        assert!(matches!(check(lying), TransferError::BadOffer(_)));
        let small = ReceiveOptions {
            max_files: 1,
            max_total_bytes: 10,
            ..ReceiveOptions::default()
        };
        assert!(matches!(
            Receiver::new(tmp.path(), &offer(&[("a", 1), ("b", 1)]), &small),
            Err(TransferError::LimitExceeded(_))
        ));
        assert!(matches!(
            Receiver::new(tmp.path(), &offer(&[("a", 11)]), &small),
            Err(TransferError::LimitExceeded(_))
        ));
    }

    #[test]
    fn discard_removes_parts_but_keeps_finished_files() {
        let tmp = TempDir::new();
        let o = offer(&[("done.txt", 1), ("partial.txt", 4)]);
        let mut rx = new_rx(tmp.path(), &o);
        rx.write_chunk(&chunk(0, 0, b"x")).unwrap();
        rx.finish_file(&done(0, b"x")).unwrap();
        rx.write_chunk(&chunk(1, 0, b"ab")).unwrap();
        rx.discard_parts();
        assert!(tmp.path().join("done.txt").exists());
        assert!(!part_at(tmp.path(), &o, 1).exists());
    }

    /// A symlink (or junction) inside the destination must not let files escape it.
    #[test]
    fn symlinked_folder_cannot_escape_destination() {
        let tmp = TempDir::new();
        let outside = TempDir::new();
        let link = tmp.path().join("link");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(outside.path(), &link);
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(outside.path(), &link);
        if let Err(e) = made {
            // Creating symlinks on Windows needs Developer Mode or admin rights.
            eprintln!("skipping: cannot create a symlink here ({e})");
            return;
        }
        let o = offer(&[("link/evil.txt", 1)]);
        let mut rx = new_rx(tmp.path(), &o);
        assert!(matches!(
            rx.write_chunk(&chunk(0, 0, b"x")),
            Err(TransferError::OutsideDestination(_))
        ));
        assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 0);
    }
}
