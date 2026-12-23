//! Sending side, file-system part: build an offer from local paths and read chunks.

use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::error::io_err;
use crate::protocol::{CHUNK_SIZE, Chunk, FileDone, FileEntry, Offer, TransferId};
use crate::sanitize::{MAX_DEPTH, sanitize_relative_path};
use crate::{PathRejection, TransferError};

/// Most files one transfer may contain (on both sides).
pub const MAX_FILES: usize = 100_000;

/// Local files to send: the [`Offer`] plus where each file lives on disk.
#[derive(Debug, Clone)]
pub struct SendPlan {
    offer: Offer,
    sources: Vec<PathBuf>,
}

impl SendPlan {
    /// Builds a plan from files and folders. A file is offered under its own name; a folder
    /// is offered as `folder/...` with everything inside it, recursively, in name order.
    ///
    /// Symlinks and junctions *inside* folders are skipped (no loops, nothing outside what the
    /// user picked); the paths given here are followed. Empty folders are not sent.
    ///
    /// # Errors
    ///
    /// [`TransferError::Io`] if a path cannot be read; [`TransferError::UnsupportedSource`] for
    /// non-Unicode names or special files; [`TransferError::UnsafePath`] for names the
    /// receiver would refuse; [`TransferError::LimitExceeded`] past [`MAX_FILES`];
    /// [`TransferError::BadOffer`] if there is nothing to send.
    pub fn new<P: AsRef<Path>>(
        transfer_id: TransferId,
        paths: &[P],
    ) -> Result<Self, TransferError> {
        let mut plan = SendPlan {
            offer: Offer::new(transfer_id, Vec::new()),
            sources: Vec::new(),
        };
        let mut files = Vec::new();
        for path in paths {
            let path = path.as_ref();
            let meta =
                fs::metadata(path).map_err(|e| io_err(format!("read {}", path.display()), e))?;
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| TransferError::UnsupportedSource(path.to_path_buf()))?;
            add(path, &meta, name.to_owned(), &mut files, &mut plan.sources)?;
        }
        if files.is_empty() {
            return Err(TransferError::BadOffer("nothing to send".into()));
        }
        plan.offer = Offer::new(transfer_id, files);
        Ok(plan)
    }

    /// The offer to send to the receiver.
    pub fn offer(&self) -> &Offer {
        &self.offer
    }

    /// Local path of file `file_index`.
    pub fn source(&self, file_index: u32) -> Option<&Path> {
        self.sources.get(file_index as usize).map(PathBuf::as_path)
    }

    /// Opens file `file_index` for sending, starting at `offset` (for a resume).
    ///
    /// # Errors
    ///
    /// See [`FileReader::open`]; [`TransferError::Protocol`] for an unknown index.
    pub fn open_file(&self, file_index: u32, offset: u64) -> Result<FileReader, TransferError> {
        let (Some(path), Some(entry)) = (
            self.source(file_index),
            self.offer.files.get(file_index as usize),
        ) else {
            return Err(TransferError::Protocol(format!(
                "no file {file_index} in the offer"
            )));
        };
        FileReader::open(path, self.offer.transfer_id, file_index, entry.size, offset)
    }
}

fn add(
    path: &Path,
    meta: &Metadata,
    rel: String,
    files: &mut Vec<FileEntry>,
    sources: &mut Vec<PathBuf>,
) -> Result<(), TransferError> {
    if meta.is_file() {
        sanitize_relative_path(&rel).map_err(|reason| TransferError::UnsafePath {
            path: rel.clone(),
            reason,
        })?;
        if files.len() >= MAX_FILES {
            return Err(TransferError::LimitExceeded(format!(
                "more than {MAX_FILES} files"
            )));
        }
        files.push(FileEntry {
            relative_path: rel,
            size: meta.len(),
        });
        sources.push(path.to_path_buf());
    } else if meta.is_dir() {
        if rel.matches('/').count() >= MAX_DEPTH {
            return Err(TransferError::UnsafePath {
                path: rel,
                reason: PathRejection::TooDeep,
            });
        }
        let read_err = |e| io_err(format!("list {}", path.display()), e);
        let mut entries = fs::read_dir(path)
            .map_err(read_err)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(read_err)?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let child = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|e| io_err(format!("read {}", child.display()), e))?;
            if file_type.is_symlink() {
                tracing::debug!(path = %child.display(), "skipping symlink");
                continue;
            }
            let name = entry.file_name();
            let name = name
                .to_str()
                .ok_or_else(|| TransferError::UnsupportedSource(child.clone()))?;
            let child_meta = entry
                .metadata()
                .map_err(|e| io_err(format!("read {}", child.display()), e))?;
            add(&child, &child_meta, format!("{rel}/{name}"), files, sources)?;
        }
    } else {
        return Err(TransferError::UnsupportedSource(path.to_path_buf()));
    }
    Ok(())
}

/// Reads one file as chunks, hashing everything for [`FileDone`].
#[derive(Debug)]
pub struct FileReader {
    file: File,
    path: PathBuf,
    transfer_id: TransferId,
    file_index: u32,
    size: u64,
    pos: u64,
    hasher: Sha256,
}

impl FileReader {
    /// Opens `path`, which the offer declared as `size` bytes, and positions it at `offset`.
    ///
    /// The bytes before `offset` are read and hashed (not sent), because [`FileDone`] carries
    /// the SHA-256 of the whole file.
    ///
    /// # Errors
    ///
    /// [`TransferError::SourceChanged`] if the file's size is no longer `size`;
    /// [`TransferError::Protocol`] if `offset > size`; [`TransferError::Io`].
    pub fn open(
        path: &Path,
        transfer_id: TransferId,
        file_index: u32,
        size: u64,
        offset: u64,
    ) -> Result<Self, TransferError> {
        if offset > size {
            return Err(TransferError::Protocol(format!(
                "resume offset {offset} is past the end of file {file_index}"
            )));
        }
        let mut file =
            File::open(path).map_err(|e| io_err(format!("open {}", path.display()), e))?;
        let len = file
            .metadata()
            .map_err(|e| io_err(format!("read {}", path.display()), e))?
            .len();
        if len != size {
            return Err(TransferError::SourceChanged(path.to_path_buf()));
        }
        let mut hasher = Sha256::new();
        hash_prefix(&mut file, offset, &mut hasher).map_err(|e| read_error(path, e))?;
        Ok(FileReader {
            file,
            path: path.to_path_buf(),
            transfer_id,
            file_index,
            size,
            pos: offset,
            hasher,
        })
    }

    /// Bytes read so far (the next chunk's offset).
    pub fn position(&self) -> u64 {
        self.pos
    }

    /// The next chunk, or `None` once `size` bytes have been read.
    ///
    /// # Errors
    ///
    /// [`TransferError::SourceChanged`] if the file got shorter; [`TransferError::Io`].
    pub fn next_chunk(&mut self) -> Result<Option<Chunk>, TransferError> {
        if self.pos >= self.size {
            return Ok(None);
        }
        let n = (self.size - self.pos).min(CHUNK_SIZE as u64) as usize;
        let mut data = vec![0u8; n];
        self.file
            .read_exact(&mut data)
            .map_err(|e| read_error(&self.path, e))?;
        self.hasher.update(&data);
        let chunk = Chunk {
            transfer_id: self.transfer_id,
            file_index: self.file_index,
            offset: self.pos,
            data,
        };
        self.pos += n as u64;
        Ok(Some(chunk))
    }

    /// The [`FileDone`] message, once every chunk has been read.
    ///
    /// # Errors
    ///
    /// [`TransferError::Protocol`] if chunks remain.
    pub fn finish(self) -> Result<FileDone, TransferError> {
        if self.pos != self.size {
            return Err(TransferError::Protocol(format!(
                "file {} finished early",
                self.file_index
            )));
        }
        Ok(FileDone {
            transfer_id: self.transfer_id,
            file_index: self.file_index,
            sha256: digest(self.hasher),
        })
    }
}

/// Reads exactly `len` bytes from `file` into `hasher`.
pub(crate) fn hash_prefix(file: &mut File, len: u64, hasher: &mut Sha256) -> io::Result<()> {
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut left = len;
    while left > 0 {
        let n = left.min(CHUNK_SIZE as u64) as usize;
        file.read_exact(&mut buf[..n])?;
        hasher.update(&buf[..n]);
        left -= n as u64;
    }
    Ok(())
}

pub(crate) fn digest(hasher: Sha256) -> [u8; 32] {
    let mut out = [0u8; 32];
    out.copy_from_slice(&hasher.finalize());
    out
}

fn read_error(path: &Path, e: io::Error) -> TransferError {
    if e.kind() == io::ErrorKind::UnexpectedEof {
        TransferError::SourceChanged(path.to_path_buf())
    } else {
        io_err(format!("read {}", path.display()), e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::TempDir;

    #[test]
    fn plan_recurses_folders_with_relative_paths() {
        let tmp = TempDir::new();
        let root = tmp.path().join("Photos");
        fs::create_dir_all(root.join("2024/summer")).unwrap();
        fs::create_dir_all(root.join("empty")).unwrap();
        fs::write(root.join("b.jpg"), b"bb").unwrap();
        fs::write(root.join("2024/summer/a.jpg"), b"a").unwrap();
        let single = tmp.path().join("notes.txt");
        fs::write(&single, b"hello").unwrap();

        let plan = SendPlan::new(5, &[root.clone(), single.clone()]).unwrap();
        let paths: Vec<_> = plan
            .offer()
            .files
            .iter()
            .map(|f| f.relative_path.as_str())
            .collect();
        assert_eq!(
            paths,
            ["Photos/2024/summer/a.jpg", "Photos/b.jpg", "notes.txt"]
        );
        assert_eq!(plan.offer().total_size, 8);
        assert_eq!(plan.source(2), Some(single.as_path()));
    }

    #[test]
    fn empty_plan_is_refused() {
        let tmp = TempDir::new();
        fs::create_dir(tmp.path().join("empty")).unwrap();
        assert!(matches!(
            SendPlan::new(1, &[tmp.path().join("empty")]),
            Err(TransferError::BadOffer(_))
        ));
    }

    #[test]
    fn reader_chunks_and_resumes_with_whole_file_hash() {
        let tmp = TempDir::new();
        let data: Vec<u8> = (0..CHUNK_SIZE * 2 + 100).map(|i| (i % 251) as u8).collect();
        let path = tmp.path().join("f.bin");
        fs::write(&path, &data).unwrap();
        let size = data.len() as u64;

        let mut full = FileReader::open(&path, 1, 0, size, 0).unwrap();
        let mut got = Vec::new();
        while let Some(c) = full.next_chunk().unwrap() {
            assert_eq!(c.offset as usize, got.len());
            assert!(c.data.len() <= CHUNK_SIZE);
            got.extend(c.data);
        }
        assert_eq!(got, data);
        let done_full = full.finish().unwrap();

        let offset = CHUNK_SIZE as u64 + 7;
        let mut resumed = FileReader::open(&path, 1, 0, size, offset).unwrap();
        let first = resumed.next_chunk().unwrap().unwrap();
        assert_eq!(first.offset, offset);
        while resumed.next_chunk().unwrap().is_some() {}
        assert_eq!(resumed.finish().unwrap().sha256, done_full.sha256);
    }

    #[test]
    fn reader_detects_changed_source() {
        let tmp = TempDir::new();
        let path = tmp.path().join("f.bin");
        fs::write(&path, b"12345").unwrap();
        assert!(matches!(
            FileReader::open(&path, 1, 0, 6, 0),
            Err(TransferError::SourceChanged(_))
        ));
        assert!(matches!(
            FileReader::open(&path, 1, 0, 5, 6),
            Err(TransferError::Protocol(_))
        ));
    }
}
