//! One writer per file. An in-flight gap lives only as long as one of its readers.
//! Slow readers replay from disk. The advancing reader gets the origin bytes directly.

use std::{
    fs::File,
    io::{Read, Seek, SeekFrom},
    ops::Range,
    sync::{
        Arc, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use crate::resource_publication::PlaybackEligibility;
use bytes::Bytes;
use futures_util::StreamExt;
use parking_lot::Mutex;
use tokio::task::JoinHandle;
use tokio_util::task::TaskTracker;

use super::{CacheWriter, Cause, PlaybackFileDownload, PlaybackSourceFailure, RangeStream, failure, range_error};

/// A playback owns its reads. The final queued flush keeps just the shared
/// state alive, so an immediate reopen can reuse it without taking a second
/// exclusive lock or waiting for unrelated publications.
pub(super) struct Acquisition {
    pub(super) shared: Arc<SharedFile>,
    // Consent belongs to this execution, not to the co-readers of the file.
    retaining: AtomicBool,
}

pub(super) struct SharedFile {
    pub(super) id: uuid::Uuid,
    writes: TaskTracker,
    pub(super) received: AtomicU64,
    pub(super) eligibility: PlaybackEligibility,
    storage: Mutex<Storage>,
}

pub(super) enum Demand {
    Playback,
    ReadAhead,
}

#[derive(Default)]
struct Storage {
    writer: Option<CacheWriter>,
    reader: Option<File>,
    fetching: Vec<Weak<Flight>>,
    single: Weak<()>,
    reused: u64,
    written: u64,
}

enum ReadAt {
    Ready(Bytes),
    Pending(Arc<Flight>),
    Bypass,
}

impl Storage {
    fn append(&mut self, start: u64, bytes: &[u8], eligibility: &PlaybackEligibility) {
        if let Some(writer) = &mut self.writer {
            if !writer.write_chunk(start, bytes) {
                writer.checkpoint();
                self.reader = None;
                self.writer = None;
                return;
            }
            self.written += bytes.len() as u64;
            eligibility.seal(&mut self.writer);
        }
    }

    fn at(&mut self, range: Range<u64>) -> ReadAt {
        let Some(reader) = self.reader.as_mut() else {
            return ReadAt::Bypass;
        };
        let start = range.start;
        let written = self.writer.as_ref().map(CacheWriter::written);
        let ready = match written {
            Some(written) => written.get(&start).map(|r| r.end),
            None => Some(range.end), // sealed and handed off, same open file
        };
        if let Some(end) = ready {
            let end = end.min(range.end).min(start.saturating_add(64 * 1024));
            let mut bytes = vec![0; (end - start) as usize];
            if reader
                .seek(SeekFrom::Start(start))
                .and_then(|_| reader.read_exact(&mut bytes))
                .is_ok()
            {
                self.reused += bytes.len() as u64;
                return ReadAt::Ready(bytes.into());
            }
            if let Some(writer) = &mut self.writer {
                writer.invalidate(start..end);
            } else {
                self.reader = None;
            }
            return ReadAt::Bypass;
        }
        let mut end = written
            .and_then(|set| set.gaps(&range).next())
            .map_or(range.end, |gap| gap.end);
        self.fetching.retain(|flight| flight.strong_count() != 0);
        for flight in self.fetching.iter().filter_map(Weak::upgrade) {
            if flight.range.contains(&start) {
                return ReadAt::Pending(flight);
            }
            if flight.range.start > start {
                end = end.min(flight.range.start);
            }
        }
        // A distant seek need not drain an entire earlier stream to get to its offset.
        end = end.min(start.saturating_add(crate::music_player::http_range_reader::SEGMENT_SIZE as u64));
        let flight = Arc::new(Flight {
            range: start..end,
            fill: tokio::sync::Mutex::new(Fill {
                next: start,
                stream: None,
                pending: None,
                failed: None,
            }),
        });
        self.fetching.push(Arc::downgrade(&flight));
        ReadAt::Pending(flight)
    }
}

impl Acquisition {
    pub(super) fn retaining(&self) -> bool {
        self.retaining.load(Ordering::Acquire)
    }
    pub(super) fn stop_retaining(&self) {
        self.retaining.store(false, Ordering::Release);
    }

    /// A local grant retains its open handle across cache-to-library moves.
    /// If cache setup fails, an empty storage simply passes through the origin.
    pub(super) fn new(reader: Option<File>, writes: TaskTracker) -> Arc<Self> {
        Arc::new(Self {
            retaining: AtomicBool::new(false),
            shared: Arc::new(SharedFile {
                id: uuid::Uuid::now_v7(),
                writes,
                received: AtomicU64::new(0),
                storage: Mutex::new(Storage {
                    reader,
                    ..Default::default()
                }),
                eligibility: PlaybackEligibility::default(),
            }),
        })
    }

    pub(super) fn open(
        db: &crate::db::AppDb,
        version: Option<blake3::Hash>,
        open: impl FnOnce() -> Option<CacheWriter>,
    ) -> Option<Arc<Self>> {
        let mut files = db.playback_files.0.lock();
        files.retain(|_, file| file.strong_count() != 0);
        if let Some(file) = version.and_then(|key| files.get(&key).and_then(Weak::upgrade))
            && !file.eligibility.mismatched()
        {
            return Some(Arc::new(Self {
                shared: file,
                retaining: AtomicBool::new(true),
            }));
        }
        let file = Self::new(None, db.complete_copy_sender().pending_writes());
        file.retaining.store(true, Ordering::Release);
        let mut storage = file.shared.storage.lock();
        if let Some(key) = version {
            files.insert(key, Arc::downgrade(&file.shared));
        }
        // Only readers of this version wait while restoring its on-disk index.
        drop(files);
        let mut writer = open()?;
        storage.reader = Some(writer.open_read_handle().ok()?);
        writer.acquisition_id = Some(file.shared.id);
        storage.writer = Some(writer);
        // A complete checkpoint needs no future append to trigger handoff.
        file.shared.eligibility.seal(&mut storage.writer);
        drop(storage);
        Some(file)
    }

    /// Once received, a chunk belongs to the writer even if the range stream
    /// disappears. The response lease prevents an unversioned restart mid-write.
    fn write(self: &Arc<Self>, offset: u64, bytes: Bytes, response: Option<Arc<()>>) -> JoinHandle<Bytes> {
        let file = self.clone();
        self.shared.eligibility.receiving();
        self.shared.writes.spawn_blocking(move || {
            let _response = response;
            file.shared
                .storage
                .lock()
                .append(offset, &bytes, &file.shared.eligibility);
            bytes
        })
    }

    async fn plan(self: &Arc<Self>, download: &PlaybackFileDownload, range: Range<u64>) -> Result<ReadAt, Cause> {
        if !self.retaining() && !matches!(download.origin, super::Origin::Retained) {
            return Ok(ReadAt::Bypass);
        }
        if self.shared.eligibility.mismatched() {
            return Err(Cause::SourceResolutionUnavailable);
        }
        let file = self.clone();
        let step = tokio::task::spawn_blocking(move || file.shared.storage.lock().at(range))
            .await
            .unwrap_or(ReadAt::Bypass);
        if let ReadAt::Pending(flight) = &step {
            flight.open(download).await?;
        }
        Ok(step)
    }

    pub(super) async fn read(
        self: &Arc<Self>,
        download: Arc<PlaybackFileDownload>,
        range: Range<u64>,
        demand: Demand,
    ) -> Result<RangeStream, PlaybackSourceFailure> {
        let mut step = self.plan(&download, range.clone()).await.map_err(failure)?;
        if matches!(step, ReadAt::Bypass) && matches!(demand, Demand::Playback) {
            return download.upstream(range.start..=range.end - 1).await.map_err(failure);
        }
        let file = self.clone();
        let body = async_stream::try_stream! {
            let mut offset = range.start;
            while offset < range.end {
                match step {
                    ReadAt::Ready(bytes) => {
                        offset += bytes.len() as u64;
                        yield bytes;
                    }
                    ReadAt::Pending(flight) => {
                        let end = flight.range.end.min(range.end);
                        while offset < end {
                            let Some(bytes) = flight.next(&file, offset).await.map_err(range_error)? else { break };
                            let len = bytes.len().min((end - offset) as usize);
                            offset += len as u64;
                            yield bytes.slice(..len);
                        }
                    }
                    ReadAt::Bypass if matches!(demand, Demand::ReadAhead) => break,
                    ReadAt::Bypass => {
                        let mut stream = download.upstream(offset..=range.end-1).await.map_err(range_error)?;
                        while let Some(bytes) = stream.next().await {
                            yield bytes?;
                        }
                        break;
                    }
                }
                if offset < range.end {
                    step = file.plan(&download, offset..range.end).await.map_err(range_error)?;
                } else {
                    break;
                }
            }
        };
        Ok(Box::pin(body))
    }

    /// No reusable validator. Only one uninterrupted response can supply a full copy.
    pub(super) fn single_response(self: &Arc<Self>, mut stream: RangeStream, length: u64) -> RangeStream {
        let lease = Arc::new(());
        {
            let mut state = self.shared.storage.lock();
            if state.single.strong_count() != 0 || state.writer.as_ref().is_none_or(CacheWriter::is_complete) {
                return stream;
            }
            state.single = Arc::downgrade(&lease);
            state.writer.as_mut().unwrap().restart_response();
        }
        let file = self.clone();
        Box::pin(async_stream::try_stream! {
            let mut offset = 0_u64;
            while let Some(chunk) = stream.next().await {
                let bytes = chunk?;
                if bytes.len() as u64 > length - offset { Err(range_error(Cause::Transport))?; }
                if file.retaining() {
                    let _ = file.write(offset, bytes.clone(), Some(lease.clone())).await;
                }
                offset += bytes.len() as u64;
                yield bytes;
            }
            if offset != length { Err(range_error(Cause::Transport))?; }
        })
    }
}

impl Drop for Acquisition {
    fn drop(&mut self) {
        // A concurrent reader/flush holding storage is itself a live owner.
        let sender = self
            .shared
            .storage
            .try_lock()
            .and_then(|storage| storage.writer.as_ref().and_then(CacheWriter::checkpoint_sender));
        if let Some(sender) = sender {
            let file = Arc::clone(&self.shared);
            sender.checkpoint(move || {
                if let Some(writer) = &mut file.storage.lock().writer {
                    writer.checkpoint();
                }
            });
        }
    }
}

impl Drop for SharedFile {
    fn drop(&mut self) {
        let storage = self.storage.get_mut();
        let received = self.received.load(Ordering::Relaxed);
        if received == 0 && storage.reused == 0 {
            return;
        }
        let outcome = if storage.reader.is_none() {
            "bypass"
        } else if storage.writer.is_some() {
            "incomplete"
        } else {
            self.eligibility.outcome()
        };
        tracing::debug!(
            acquisition_id = %self.id,
            origin_bytes = received,
            cache_hits_bytes = storage.reused,
            written_bytes = storage.written,
            outcome,
            "playback file acquisition settled"
        );
    }
}

struct Flight {
    range: Range<u64>,
    fill: tokio::sync::Mutex<Fill>,
}

struct Fill {
    next: u64,
    stream: Option<futures_util::stream::Peekable<RangeStream>>,
    pending: Option<JoinHandle<Bytes>>,
    failed: Option<Cause>,
}

impl Flight {
    async fn open(&self, download: &PlaybackFileDownload) -> Result<(), Cause> {
        let mut fill = self.fill.lock().await;
        if let Some(cause) = fill.failed {
            return Err(cause);
        }
        if fill.stream.is_none() {
            match download.upstream(self.range.start..=self.range.end - 1).await {
                Ok(stream) => fill.stream = Some(stream.peekable()),
                Err(cause) => return fill.fail(cause),
            }
        }
        Ok(())
    }

    async fn next(&self, file: &Arc<Acquisition>, offset: u64) -> Result<Option<Bytes>, Cause> {
        let mut fill = self.fill.lock().await;
        while offset >= fill.next {
            if let Some(cause) = fill.failed {
                return Err(cause);
            }
            let start = fill.next;
            if fill.pending.is_none() {
                let Some(stream) = &mut fill.stream else {
                    return fill.fail(Cause::Transport);
                };
                // Policy can change while waiting for the upstream chunk.
                // A direct reader may borrow it but only a writer can advance
                // the shared cursor. Beyond it, replan this reader as bypass.
                if let Some(Ok(chunk)) = std::pin::Pin::new(&mut *stream).peek().await
                    && !file.retaining()
                    && chunk.len() as u64 <= self.range.end - start
                {
                    let skip = offset - start;
                    return Ok((skip < chunk.len() as u64).then(|| chunk.slice(skip as usize..)));
                }
                let chunk = match stream.next().await {
                    Some(Ok(chunk)) if chunk.is_empty() => continue,
                    Some(Ok(chunk)) if chunk.len() as u64 <= self.range.end - start => chunk,
                    Some(Err(error)) => return fill.fail(error.cause),
                    _ => return fill.fail(Cause::Transport),
                };
                fill.pending = Some(file.write(start, chunk, None));
            }
            let result = fill.pending.as_mut().unwrap().await;
            fill.pending = None;
            let Ok(chunk) = result else {
                return fill.fail(Cause::Transport);
            };
            fill.next += chunk.len() as u64;
            if offset < fill.next {
                return Ok(Some(chunk.slice((offset - start) as usize..)));
            }
        }
        Ok(None)
    }
}

impl Fill {
    fn fail<T>(&mut self, cause: Cause) -> Result<T, Cause> {
        self.stream = None;
        self.failed = Some(cause);
        Err(cause)
    }
}

#[cfg(test)]
#[tokio::test]
async fn cache_publish_shutdown_waits_for_the_last_received_write() {
    use crate::{db::AppDb, external_source::tests::ProtocolFixture, resource_publication::PublicationWork};
    use futures_util::FutureExt;
    use lianyin_share::structs::{
        external_source::ExternalSourceKind,
        resource::{ResourceLocator, ResourceRetention},
    };

    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let fixture = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
    let entry = fixture.admit(&db, "final-write").await;
    let mut owner = PublicationWork::new(&db);
    let bytes = Bytes::copy_from_slice(&fixture.bytes);
    let len = bytes.len() as u64;
    let file = Acquisition::open(&db, None, || {
        CacheWriter::new(db.clone(), Some(entry.music_id.clone()), None, len, None)
    })
    .unwrap();
    let playback = Arc::new(());
    file.shared
        .eligibility
        .presented(&playback, &db.complete_copy_sender().retention());
    let stream = Box::pin(futures_util::stream::iter([Ok(bytes.clone())]));
    let mut body = file.single_response(stream, len);
    let mut shutdown = std::pin::pin!(owner.shutdown());
    let waiting = {
        // The reader has received the entire response but cannot finish its
        // blocking write. Cancelling the reader must not relinquish that work.
        let _held = file.shared.storage.lock();
        assert!(body.next().now_or_never().is_none());
        drop(body);
        drop(playback);
        shutdown.as_mut().now_or_never().is_none()
    };
    assert!(waiting, "publication closed while a received write was queued");
    shutdown.await;
    drop(file);
    drop(db);
    let reopened = AppDb::new_for_test(directory.path()).unwrap();
    let copies: Vec<_> = reopened
        .resolve_music_resources(&entry.music_id)
        .unwrap()
        .into_iter()
        .filter_map(|item| match item.locator {
            ResourceLocator::LocalFile { path } if item.retention == Some(ResourceRetention::Cache) => Some(path),
            _ => None,
        })
        .collect();
    assert_eq!(copies.len(), 1);
    assert_eq!(std::fs::read(&copies[0]).unwrap(), bytes);
}
