//! Async drivers: run a whole transfer over any `AsyncRead` + `AsyncWrite` pair (a QUIC
//! bidirectional stream, a TCP socket, `tokio::io::duplex` in tests).
//!
//! File I/O runs on tokio's blocking pool (`spawn_blocking`), one chunk at a time, so the
//! drivers never block the runtime.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;

use crate::codec::{read_frame, write_frame};
use crate::protocol::{Accept, Control, Frame, Offer, TransferId};
use crate::sink::{ReceiveOptions, Receiver};
use crate::source::{FileReader, SendPlan};
use crate::{Progress, TransferError};

/// Cancels a running [`send`] or [`receive`] from another task (for example a Cancel button).
///
/// Clones share the same state. On cancel the driver tells the other side, the receiver
/// deletes its partial files, and both return [`TransferError::CancelledLocally`] /
/// [`TransferError::CancelledByPeer`].
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<CancelInner>);

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancelToken {
    /// A token that is not cancelled.
    pub fn new() -> Self {
        Self::default()
    }

    /// Requests cancellation. Idempotent.
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        self.0.notify.notify_waiters();
    }

    /// True once [`CancelToken::cancel`] has been called.
    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::SeqCst)
    }

    /// Completes when the token is cancelled.
    pub async fn cancelled(&self) {
        loop {
            let notified = self.0.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.is_cancelled() {
                return;
            }
            notified.await;
        }
    }
}

type FrameResult = Result<Option<Frame>, TransferError>;

/// Sends the files of `plan`: offer, wait for accept, chunks with resume, wait for completion.
///
/// `on_progress` is called after each chunk and each finished file. It runs on the driving
/// task, so keep it quick (send to a channel, throttle UI updates).
///
/// # Errors
///
/// [`TransferError::Rejected`] if declined; [`TransferError::CancelledLocally`] /
/// [`TransferError::CancelledByPeer`]; [`TransferError::PeerFailed`] if the receiver reports
/// an error (such as a checksum mismatch); I/O and protocol errors.
pub async fn send<R, W, P>(
    reader: &mut R,
    writer: &mut W,
    plan: SendPlan,
    cancel: &CancelToken,
    mut on_progress: P,
) -> Result<(), TransferError>
where
    R: AsyncRead + Unpin + Send + ?Sized,
    W: AsyncWrite + Unpin + Send + ?Sized,
    P: FnMut(Progress) + Send,
{
    let offer = plan.offer().clone();
    let id = offer.transfer_id;
    write_frame(writer, &Frame::Control(Control::Offer(offer.clone()))).await?;

    let accept = tokio::select! {
        res = read_frame(reader) => match res? {
            Some(Frame::Control(Control::Accept(a))) if a.transfer_id == id => a,
            Some(Frame::Control(Control::Reject { reason, .. })) => return Err(TransferError::Rejected(reason)),
            // The accept is required here: a newer receiver's message can't stand in for it.
            Some(f) if f.is_unknown() => return Err(version_mismatch(writer, id).await),
            other => return Err(peer_ended(Ok(other))),
        },
        () = cancel.cancelled() => return Err(cancel_locally(writer, id).await),
    };
    let offsets = resume_offsets(&offer, &accept)?;

    let mut progress = Progress {
        bytes_done: offsets.iter().sum(),
        total_bytes: offer.total_size,
        files_done: 0,
        total_files: offer.files.len() as u32,
    };
    on_progress(progress);

    // One read stays pending for the whole transfer, so a Cancel or Failed from the receiver is
    // noticed between chunks without ever abandoning a half-read frame. Messages from a newer
    // receiver are skipped here: the receiver sends no file data, so there is nothing they
    // could corrupt, and the Complete at the end is still required.
    let incoming = read_known_frame(reader);
    tokio::pin!(incoming);

    for (i, &offset) in offsets.iter().enumerate() {
        let file_index = i as u32;
        let path = plan
            .source(file_index)
            .expect("one source per file")
            .to_path_buf();
        let size = offer.files[i].size;
        let mut file =
            run_blocking(move || FileReader::open(&path, id, file_index, size, offset)).await??;
        loop {
            if cancel.is_cancelled() {
                return Err(cancel_locally(writer, id).await);
            }
            check_peer(incoming.as_mut()).await?;
            let (back, chunk) = run_blocking(move || {
                let chunk = file.next_chunk();
                (file, chunk)
            })
            .await?;
            file = back;
            let Some(chunk) = chunk? else { break };
            let len = chunk.data.len() as u64;
            write_frame(writer, &Frame::Chunk(chunk)).await?;
            progress.bytes_done += len;
            on_progress(progress);
        }
        write_frame(writer, &Frame::Control(Control::FileDone(file.finish()?))).await?;
        progress.files_done += 1;
        on_progress(progress);
    }

    tokio::select! {
        res = incoming.as_mut() => match res? {
            Some(Frame::Control(Control::Complete { transfer_id })) if transfer_id == id => Ok(()),
            other => Err(peer_ended(Ok(other))),
        },
        () = cancel.cancelled() => Err(cancel_locally(writer, id).await),
    }
}

/// Reads the sender's [`Offer`], the first message of a transfer. Show it to the user, then
/// call [`receive`] or [`reject`].
///
/// # Errors
///
/// [`TransferError::Protocol`] if the first message is not an offer; I/O errors.
pub async fn read_offer<R: AsyncRead + Unpin + ?Sized>(
    reader: &mut R,
) -> Result<Offer, TransferError> {
    match read_frame(reader).await? {
        Some(Frame::Control(Control::Offer(offer))) => Ok(offer),
        // A newer sender's kind of offer: refuse it rather than guess.
        other => Err(peer_ended(Ok(other))),
    }
}

/// Declines an offer.
///
/// # Errors
///
/// I/O errors.
pub async fn reject<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    transfer_id: TransferId,
    reason: &str,
) -> Result<(), TransferError> {
    write_frame(
        writer,
        &Frame::Control(Control::Reject {
            transfer_id,
            reason: reason.to_owned(),
        }),
    )
    .await
}

/// Accepts `offer` and receives its files into `dest`. Returns the final path of each file, in
/// offer order.
///
/// If the offer fails validation (unsafe path, limits), it is rejected with the reason and the
/// error is returned. Partial files from an earlier attempt are resumed. On a local or remote
/// cancel, partial files are deleted. On a dropped connection they are kept for a resume.
///
/// # Errors
///
/// Validation errors (see [`Receiver::new`]), chunk and checksum errors (see
/// [`Receiver::write_chunk`], [`Receiver::finish_file`]), which are also reported to the
/// sender; [`TransferError::CancelledLocally`] / [`TransferError::CancelledByPeer`];
/// [`TransferError::PeerFailed`]; I/O and protocol errors.
pub async fn receive<R, W, P>(
    reader: &mut R,
    writer: &mut W,
    offer: &Offer,
    dest: &Path,
    options: &ReceiveOptions,
    cancel: &CancelToken,
    mut on_progress: P,
) -> Result<Vec<PathBuf>, TransferError>
where
    R: AsyncRead + Unpin + Send + ?Sized,
    W: AsyncWrite + Unpin + Send + ?Sized,
    P: FnMut(Progress) + Send,
{
    let id = offer.transfer_id;
    let (o, d, opts) = (offer.clone(), dest.to_path_buf(), options.clone());
    let mut rx = match run_blocking(move || Receiver::new(&d, &o, &opts)).await? {
        Ok(rx) => rx,
        Err(e) => {
            let _ = reject(writer, id, &e.to_string()).await;
            return Err(e);
        }
    };
    write_frame(
        writer,
        &Frame::Control(Control::Accept(Accept {
            transfer_id: id,
            resume: rx.resume_points(),
        })),
    )
    .await?;
    on_progress(rx.progress());

    let mut saved = Vec::with_capacity(offer.files.len());
    loop {
        let frame = tokio::select! {
            res = read_frame(reader) => res?,
            () = cancel.cancelled() => {
                let err = cancel_locally(writer, id).await;
                let _ = run_blocking(move || rx.discard_parts()).await;
                return Err(err);
            }
        };
        let step = match frame {
            None => {
                return Err(TransferError::Protocol(
                    "connection closed before the transfer finished".into(),
                ));
            }
            Some(Frame::Chunk(chunk)) => {
                let (back, res) = run_blocking(move || {
                    let res = rx.write_chunk(&chunk);
                    (rx, res)
                })
                .await?;
                rx = back;
                res.map(|()| None)
            }
            Some(Frame::Control(Control::FileDone(done))) => {
                let (back, res) = run_blocking(move || {
                    let res = rx.finish_file(&done);
                    (rx, res)
                })
                .await?;
                rx = back;
                res.map(Some)
            }
            Some(Frame::Control(Control::Cancel { .. })) => {
                let _ = run_blocking(move || rx.discard_parts()).await;
                return Err(TransferError::CancelledByPeer);
            }
            Some(Frame::Control(Control::Failed { reason, .. })) => {
                return Err(TransferError::PeerFailed(reason));
            }
            // A chunk or file-done is required next. A newer sender's message can't be
            // skipped safely (it may carry or describe file data), so the transfer stops: the
            // sender is told why below, the partial file is kept, and nothing of the unknown
            // message is written.
            Some(f) if f.is_unknown() => {
                tracing::debug!(transfer = id, "unknown {} while receiving", f.name());
                Err(TransferError::VersionMismatch)
            }
            Some(other) => Err(TransferError::Protocol(format!(
                "unexpected {} message",
                other.name()
            ))),
        };
        match step {
            Ok(path) => {
                saved.extend(path);
                on_progress(rx.progress());
                if rx.is_complete() {
                    write_frame(
                        writer,
                        &Frame::Control(Control::Complete { transfer_id: id }),
                    )
                    .await?;
                    return Ok(saved);
                }
            }
            Err(e) => {
                let failed = Control::Failed {
                    transfer_id: id,
                    reason: e.to_string(),
                };
                let _ = write_frame(writer, &Frame::Control(failed)).await;
                return Err(e);
            }
        }
    }
}

fn resume_offsets(offer: &Offer, accept: &Accept) -> Result<Vec<u64>, TransferError> {
    let mut offsets = vec![0u64; offer.files.len()];
    for r in &accept.resume {
        let i = r.file_index as usize;
        match offer.files.get(i) {
            Some(f) if r.offset <= f.size => offsets[i] = r.offset,
            _ => {
                return Err(TransferError::Protocol(format!(
                    "invalid resume point {r:?}"
                )));
            }
        }
    }
    Ok(offsets)
}

/// Polls the pending read once: any message from the receiver mid-transfer ends it.
async fn check_peer<F: Future<Output = FrameResult>>(
    incoming: Pin<&mut F>,
) -> Result<(), TransferError> {
    tokio::select! {
        biased;
        res = incoming => Err(peer_ended(res)),
        () = std::future::ready(()) => Ok(()),
    }
}

/// Reads the next frame, skipping (and logging) messages from a newer version. Only for places
/// where every message is optional or informational.
async fn read_known_frame<R: AsyncRead + Unpin + ?Sized>(reader: &mut R) -> FrameResult {
    loop {
        match read_frame(reader).await? {
            Some(f) if f.is_unknown() => {
                tracing::debug!("skipped an {} from a newer Connected", f.name());
            }
            other => return Ok(other),
        }
    }
}

/// Tells the peer its message isn't understood (best effort) and returns the error.
async fn version_mismatch<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    transfer_id: TransferId,
) -> TransferError {
    let failed = Control::Failed {
        transfer_id,
        reason: crate::VERSION_MISMATCH.into(),
    };
    let _ = write_frame(writer, &Frame::Control(failed)).await;
    TransferError::VersionMismatch
}

/// Maps an unexpected incoming frame (or end of stream) to the error it means.
fn peer_ended(res: FrameResult) -> TransferError {
    match res {
        Err(e) => e,
        Ok(Some(f)) if f.is_unknown() => TransferError::VersionMismatch,
        Ok(None) => TransferError::Protocol("the connection closed".into()),
        Ok(Some(Frame::Control(Control::Cancel { .. }))) => TransferError::CancelledByPeer,
        Ok(Some(Frame::Control(Control::Failed { reason, .. }))) => {
            TransferError::PeerFailed(reason)
        }
        Ok(Some(other)) => TransferError::Protocol(format!("unexpected {} message", other.name())),
    }
}

/// Tells the peer we cancelled (best effort) and returns the error to report locally.
async fn cancel_locally<W: AsyncWrite + Unpin + ?Sized>(
    writer: &mut W,
    transfer_id: TransferId,
) -> TransferError {
    let _ = write_frame(writer, &Frame::Control(Control::Cancel { transfer_id })).await;
    TransferError::CancelledLocally
}

async fn run_blocking<T: Send + 'static>(
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, TransferError> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| TransferError::Io {
            context: "file worker".into(),
            source: std::io::Error::other(e),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::CHUNK_SIZE;
    use crate::sink::PART_SUFFIX;
    use crate::testutil::TempDir;
    use std::fs;

    fn make_source(root: &Path) -> Vec<(String, Vec<u8>)> {
        let files = vec![
            ("Project/readme.md".to_owned(), b"# hello\r\n".to_vec()),
            (
                "Project/data/big.bin".to_owned(),
                (0..CHUNK_SIZE * 3 + 123).map(|i| (i % 253) as u8).collect(),
            ),
            ("Project/data/exact.bin".to_owned(), vec![7u8; CHUNK_SIZE]),
            ("Project/empty.txt".to_owned(), Vec::new()),
        ];
        for (rel, data) in &files {
            let p = root.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, data).unwrap();
        }
        files
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn full_round_trip_over_duplex() {
        let src = TempDir::new();
        let dst = TempDir::new();
        let files = make_source(src.path());
        let plan = SendPlan::new(42, &[src.path().join("Project")]).unwrap();
        let total = plan.offer().total_size;

        let (a, b) = tokio::io::duplex(128 * 1024);
        let (mut a_read, mut a_write) = tokio::io::split(a);
        let (mut b_read, mut b_write) = tokio::io::split(b);
        let cancel = CancelToken::new();

        let mut sent_progress = Vec::new();
        let mut recv_progress = Vec::new();
        let sender = send(&mut a_read, &mut a_write, plan, &cancel, |p| {
            sent_progress.push(p)
        });
        let receiver = async {
            let offer = read_offer(&mut b_read).await?;
            assert_eq!(offer.transfer_id, 42);
            receive(
                &mut b_read,
                &mut b_write,
                &offer,
                dst.path(),
                &ReceiveOptions::default(),
                &cancel,
                |p| recv_progress.push(p),
            )
            .await
        };
        let (sent, received) = tokio::join!(sender, receiver);
        sent.unwrap();
        let saved = received.unwrap();
        assert_eq!(saved.len(), files.len());

        for (rel, data) in &files {
            assert_eq!(&fs::read(dst.path().join(rel)).unwrap(), data, "{rel}");
        }
        let last = *recv_progress.last().unwrap();
        assert_eq!(
            (last.bytes_done, last.total_bytes, last.files_done),
            (total, total, 4)
        );
        assert_eq!(sent_progress.last().unwrap().bytes_done, total);
        assert!(
            recv_progress
                .windows(2)
                .all(|w| w[0].bytes_done <= w[1].bytes_done)
        );
        let leftovers = walk(dst.path())
            .into_iter()
            .filter(|p| p.to_string_lossy().ends_with(PART_SUFFIX))
            .count();
        assert_eq!(leftovers, 0);
    }

    #[tokio::test]
    async fn resumes_over_duplex_from_existing_part() {
        let src = TempDir::new();
        let dst = TempDir::new();
        let data: Vec<u8> = (0..CHUNK_SIZE * 2 + 5).map(|i| (i % 199) as u8).collect();
        fs::write(src.path().join("f.bin"), &data).unwrap();
        let have = CHUNK_SIZE + 17;
        let plan = SendPlan::new(1, &[src.path().join("f.bin")]).unwrap();
        let part = crate::sink::part_name("", plan.offer(), 0, std::ffi::OsStr::new("f.bin"));
        fs::write(dst.path().join(part), &data[..have]).unwrap();
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);
        let cancel = CancelToken::new();
        let mut first = None;
        let sender = send(&mut ar, &mut aw, plan, &cancel, |p| {
            first.get_or_insert(p);
        });
        let receiver = async {
            let offer = read_offer(&mut br).await?;
            receive(
                &mut br,
                &mut bw,
                &offer,
                dst.path(),
                &ReceiveOptions::default(),
                &cancel,
                |_| {},
            )
            .await
        };
        let (s, r) = tokio::join!(sender, receiver);
        s.unwrap();
        r.unwrap();
        assert_eq!(
            first.unwrap().bytes_done,
            have as u64,
            "sender starts at the resume offset"
        );
        assert_eq!(fs::read(dst.path().join("f.bin")).unwrap(), data);
    }

    #[tokio::test]
    async fn unsafe_offer_is_rejected_with_reason() {
        let dst = TempDir::new();
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);
        let evil = Offer::new(
            3,
            vec![crate::FileEntry {
                relative_path: "../../evil.exe".into(),
                size: 1,
            }],
        );
        write_frame(&mut aw, &Frame::Control(Control::Offer(evil)))
            .await
            .unwrap();

        let offer = read_offer(&mut br).await.unwrap();
        let err = receive(
            &mut br,
            &mut bw,
            &offer,
            dst.path(),
            &ReceiveOptions::default(),
            &CancelToken::new(),
            |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, TransferError::UnsafePath { .. }));
        match read_frame(&mut ar).await.unwrap() {
            Some(Frame::Control(Control::Reject {
                transfer_id: 3,
                reason,
            })) => assert!(reason.contains("..")),
            other => panic!("expected reject, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn sender_sees_rejection() {
        let src = TempDir::new();
        fs::write(src.path().join("a.txt"), b"a").unwrap();
        let plan = SendPlan::new(4, &[src.path().join("a.txt")]).unwrap();
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);
        let cancel = CancelToken::new();
        let sender = send(&mut ar, &mut aw, plan, &cancel, |_| {});
        let receiver = async {
            let offer = read_offer(&mut br).await.unwrap();
            reject(&mut bw, offer.transfer_id, "not now").await.unwrap();
        };
        let (s, ()) = tokio::join!(sender, receiver);
        assert!(matches!(s, Err(TransferError::Rejected(r)) if r == "not now"));
    }

    #[tokio::test]
    async fn sender_cancel_deletes_receiver_parts() {
        let src = TempDir::new();
        let dst = TempDir::new();
        fs::write(src.path().join("a.bin"), vec![1u8; CHUNK_SIZE * 4]).unwrap();
        let plan = SendPlan::new(5, &[src.path().join("a.bin")]).unwrap();
        let (a, b) = tokio::io::duplex(1024 * 1024);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);
        let send_cancel = CancelToken::new();
        let recv_cancel = CancelToken::new();
        // Cancel once the first chunk has gone out.
        let trigger = send_cancel.clone();
        let sender = send(&mut ar, &mut aw, plan, &send_cancel, move |p| {
            if p.bytes_done > 0 {
                trigger.cancel();
            }
        });
        let receiver = async {
            let offer = read_offer(&mut br).await?;
            receive(
                &mut br,
                &mut bw,
                &offer,
                dst.path(),
                &ReceiveOptions::default(),
                &recv_cancel,
                |_| {},
            )
            .await
        };
        let (s, r) = tokio::join!(sender, receiver);
        assert!(matches!(s, Err(TransferError::CancelledLocally)));
        assert!(matches!(r, Err(TransferError::CancelledByPeer)));
        assert!(walk(dst.path()).is_empty(), "no files or part files remain");
    }

    /// Writes a control message of a type this version doesn't know (as a newer peer would).
    async fn write_unknown<W: AsyncWrite + Unpin>(w: &mut W) {
        use tokio::io::AsyncWriteExt;
        let json = br#"{"type":"from_the_future","transfer_id":6,"x":1}"#;
        let mut frame = ((json.len() + 1) as u32).to_le_bytes().to_vec();
        frame.push(0);
        frame.extend_from_slice(json);
        w.write_all(&frame).await.unwrap();
        w.flush().await.unwrap();
    }

    fn one_file_offer() -> Offer {
        Offer::new(
            6,
            vec![crate::FileEntry {
                relative_path: "x.txt".into(),
                size: 6,
            }],
        )
    }

    #[tokio::test]
    async fn unknown_message_instead_of_a_chunk_fails_cleanly() {
        let dst = TempDir::new();
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);
        let receiver = async {
            let offer = read_offer(&mut br).await?;
            receive(
                &mut br,
                &mut bw,
                &offer,
                dst.path(),
                &ReceiveOptions::default(),
                &CancelToken::new(),
                |_| {},
            )
            .await
        };
        let newer_sender = async {
            write_frame(&mut aw, &Frame::Control(Control::Offer(one_file_offer())))
                .await
                .unwrap();
            assert!(matches!(
                read_frame(&mut ar).await.unwrap(),
                Some(Frame::Control(Control::Accept(_)))
            ));
            let chunk = crate::Chunk {
                transfer_id: 6,
                file_index: 0,
                offset: 0,
                data: b"abc".to_vec(),
            };
            write_frame(&mut aw, &Frame::Chunk(chunk)).await.unwrap();
            write_unknown(&mut aw).await;
            read_frame(&mut ar).await.unwrap()
        };
        let (r, reply) = tokio::join!(receiver, newer_sender);
        assert!(matches!(r, Err(TransferError::VersionMismatch)), "{r:?}");
        assert_eq!(
            reply,
            Some(Frame::Control(Control::Failed {
                transfer_id: 6,
                reason: crate::VERSION_MISMATCH.into()
            }))
        );
        // Only the verified-so-far part file is left (for a resume); no finished file.
        let left = walk(dst.path());
        assert_eq!(left.len(), 1);
        assert!(left[0].to_string_lossy().ends_with(PART_SUFFIX));
        assert_eq!(fs::read(&left[0]).unwrap(), b"abc");
    }

    #[tokio::test]
    async fn unknown_message_instead_of_an_offer_or_accept_fails_cleanly() {
        // Receiver: the first message must be an offer.
        let (a, b) = tokio::io::duplex(4096);
        let (_ar, mut aw) = tokio::io::split(a);
        let (mut br, _bw) = tokio::io::split(b);
        write_unknown(&mut aw).await;
        assert!(matches!(
            read_offer(&mut br).await,
            Err(TransferError::VersionMismatch)
        ));

        // Sender: the reply to an offer must be an accept or a reject.
        let src = TempDir::new();
        fs::write(src.path().join("x.txt"), b"abcdef").unwrap();
        let plan = SendPlan::new(6, &[src.path().join("x.txt")]).unwrap();
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);
        let token = CancelToken::new();
        let sender = send(&mut ar, &mut aw, plan, &token, |_| {});
        let newer_receiver = async {
            assert!(matches!(
                read_frame(&mut br).await.unwrap(),
                Some(Frame::Control(Control::Offer(_)))
            ));
            write_unknown(&mut bw).await;
            read_frame(&mut br).await.unwrap()
        };
        let (r, reply) = tokio::join!(sender, newer_receiver);
        assert!(matches!(r, Err(TransferError::VersionMismatch)), "{r:?}");
        assert!(matches!(
            reply,
            Some(Frame::Control(Control::Failed { transfer_id: 6, .. }))
        ));
        assert_eq!(
            TransferError::VersionMismatch.to_string(),
            crate::VERSION_MISMATCH
        );
    }

    #[tokio::test]
    async fn sender_skips_informational_messages_from_a_newer_receiver() {
        let src = TempDir::new();
        let data: Vec<u8> = (0..CHUNK_SIZE * 2 + 9).map(|i| (i % 251) as u8).collect();
        fs::write(src.path().join("f.bin"), &data).unwrap();
        let plan = SendPlan::new(6, &[src.path().join("f.bin")]).unwrap();
        let (a, b) = tokio::io::duplex(1024 * 1024);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);
        let token = CancelToken::new();
        let sender = send(&mut ar, &mut aw, plan, &token, |_| {});
        let newer_receiver = async {
            let Some(Frame::Control(Control::Offer(_))) = read_frame(&mut br).await.unwrap() else {
                panic!("offer")
            };
            let accept = Accept {
                transfer_id: 6,
                resume: Vec::new(),
            };
            write_frame(&mut bw, &Frame::Control(Control::Accept(accept)))
                .await
                .unwrap();
            // Unknown messages while the data flows, and before the final Complete.
            write_unknown(&mut bw).await;
            let mut got = Vec::new();
            loop {
                match read_frame(&mut br).await.unwrap() {
                    Some(Frame::Chunk(c)) => got.extend_from_slice(&c.data),
                    Some(Frame::Control(Control::FileDone(_))) => break,
                    other => panic!("unexpected {other:?}"),
                }
            }
            write_unknown(&mut bw).await;
            write_frame(
                &mut bw,
                &Frame::Control(Control::Complete { transfer_id: 6 }),
            )
            .await
            .unwrap();
            got
        };
        let (r, got) = tokio::join!(sender, newer_receiver);
        r.unwrap();
        assert_eq!(got, data);
    }

    #[tokio::test]
    async fn checksum_failure_is_reported_to_sender() {
        // A hand-rolled sender that lies about the hash.
        let dst = TempDir::new();
        let (a, b) = tokio::io::duplex(64 * 1024);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (mut br, mut bw) = tokio::io::split(b);
        let offer = Offer::new(
            6,
            vec![crate::FileEntry {
                relative_path: "x.txt".into(),
                size: 3,
            }],
        );
        let receiver = async {
            let offer = read_offer(&mut br).await?;
            receive(
                &mut br,
                &mut bw,
                &offer,
                dst.path(),
                &ReceiveOptions::default(),
                &CancelToken::new(),
                |_| {},
            )
            .await
        };
        let fake_sender = async {
            write_frame(&mut aw, &Frame::Control(Control::Offer(offer)))
                .await
                .unwrap();
            assert!(matches!(
                read_frame(&mut ar).await.unwrap(),
                Some(Frame::Control(Control::Accept(_)))
            ));
            let chunk = crate::Chunk {
                transfer_id: 6,
                file_index: 0,
                offset: 0,
                data: b"abc".to_vec(),
            };
            write_frame(&mut aw, &Frame::Chunk(chunk)).await.unwrap();
            let done = crate::FileDone {
                transfer_id: 6,
                file_index: 0,
                sha256: [0; 32],
            };
            write_frame(&mut aw, &Frame::Control(Control::FileDone(done)))
                .await
                .unwrap();
            read_frame(&mut ar).await.unwrap()
        };
        let (r, reply) = tokio::join!(receiver, fake_sender);
        assert!(matches!(
            r,
            Err(TransferError::ChecksumMismatch { file_index: 0 })
        ));
        assert!(matches!(
            reply,
            Some(Frame::Control(Control::Failed { transfer_id: 6, .. }))
        ));
        assert!(walk(dst.path()).is_empty(), "the part file was deleted");
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }
}
