//! HttpRangeReader - 通过 HTTP Range 请求实现 Read + Seek
//!
//! 按文件版本从授权的远端来源读取字节，供曲库探测和格式兼容路径使用。
//!
//! # 架构
//!
//! ```text
//! prefetch_task (tokio)
//!   ├── streaming_fill: bytes_stream() 逐 chunk 写入 Segment
//!   └── PrefetchCommand channel 接收 Load 命令
//!
//! SegmentManager (Mutex + Condvar)
//!   ├── Segment[0]: [file_offset, data, valid, state]
//!   └── Segment[1]: [file_offset, data, valid, state]
//!
//! HttpRangeReader::read() (解码读取端)
//!   └── 查找命中段 → 复制数据 → 触发预读下一段
//! ```
//!
//! - **流式填充**：bytes_stream() 每个 QUIC chunk (~4-8KB) 到达即写入段并 notify
//! - **双段轮替**：段 A 消费过半时异步预读段 B，无缝衔接
//! - **Seek 取消**：generation 代次机制，旧 streaming_fill 在下一个 chunk 处退出

mod prefetch;
mod segment;

#[cfg(test)]
pub(super) mod cache_writer_tests;

use super::file_range::RangeTarget;
use std::collections::HashMap;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

use tokio_util::sync::CancellationToken;

use crate::db::AppDb;
#[cfg(test)]
use crate::endpoint_server::CommittedPeerProductClient;
use crate::music_player::sync::monotonic_clock::monotonic_usec;
#[cfg(test)]
use crate::music_player::types::RemoteAudioTarget;
use lianyin_share::structs::music::MusicId;

use self::prefetch::prefetch_task;
pub use self::segment::DirectReadReaderCancelReason;
pub(super) use self::segment::SEGMENT_SIZE;
use self::segment::{
    PREFETCH_TRIGGER_RATIO, PrefetchCommand, READ_TIMEOUT, SegmentErrorKind, SegmentManager, SegmentState, SharedState,
};

const SEEK_START_SLACK_BYTES: u64 = 8 * 1024;

#[derive(Clone)]
struct EndpointReaderRegistration {
    shared: Weak<SharedState>,
    #[allow(dead_code)]
    registered_generation: u64,
}

struct EndpointReaderRegistry {
    readers: HashMap<String, Vec<EndpointReaderRegistration>>,
    next_generation: u64,
}

impl Default for EndpointReaderRegistry {
    fn default() -> Self {
        Self {
            readers: HashMap::new(),
            next_generation: 1,
        }
    }
}

static ENDPOINT_READER_REGISTRY: LazyLock<Mutex<EndpointReaderRegistry>> =
    LazyLock::new(|| Mutex::new(EndpointReaderRegistry::default()));

pub(crate) fn current_reader_registration_generation() -> u64 {
    ENDPOINT_READER_REGISTRY
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .next_generation
        .saturating_sub(1)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReaderErrorKind {
    Timeout,
    BrokenPipe,
    Segment,
}

#[derive(Clone, Debug, Default)]
pub struct ReaderStatsSnapshot {
    pub reader_generation: u64,
    pub position: u64,
    pub buffered_start: Option<u64>,
    pub buffered_end: Option<u64>,
    pub buffered_bytes_ahead: u64,
    pub buffer_fill: f32,
    pub waiting: bool,
    pub read_wait_count: u64,
    pub read_wait_total_ms: u64,
    pub read_wait_max_ms: u64,
    pub waiting_since_ms: Option<u64>,
    pub last_read_ok_ms: Option<u64>,
    pub last_seek_ms: Option<u64>,
    pub last_error_kind: Option<ReaderErrorKind>,
    pub seek_target_byte: Option<u64>,
    pub seek_target_ready: bool,
}

#[derive(Clone, Debug)]
pub struct ReaderStatsHandle {
    reader_id: u64,
    inner: Arc<Mutex<ReaderStatsWindow>>,
}

#[derive(Debug, Default)]
struct ReaderStatsWindow {
    sample: ReaderStatsSnapshot,
    published: Option<Instant>,
}

impl Default for ReaderStatsHandle {
    fn default() -> Self {
        Self {
            reader_id: super::quality::new_reader_id(),
            inner: Arc::default(),
        }
    }
}

impl ReaderStatsHandle {
    pub(crate) fn reader_id(&self) -> u64 {
        self.reader_id
    }

    pub fn snapshot(&self) -> ReaderStatsSnapshot {
        self.inner.lock().unwrap_or_else(|e| e.into_inner()).sample.clone()
    }

    fn update(&self, update: impl FnOnce(&mut ReaderStatsSnapshot)) {
        let mut window = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        update(&mut window.sample);
        let now = Instant::now();
        if window
            .published
            .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(1))
        {
            window.published = Some(now);
            let sample = window.sample.clone();
            drop(window);
            super::quality::record(
                super::quality::QualityEvent::Reader {
                    reader_id: self.reader_id,
                    sample,
                    ended: false,
                },
                false,
            );
        }
    }
}

#[derive(Clone)]
pub struct ReaderCancelHandle {
    shared: Arc<SharedState>,
}

impl ReaderCancelHandle {
    pub(crate) fn reader_id(&self) -> u64 {
        self.shared.stats.reader_id()
    }
    pub fn cancel(&self, reason: DirectReadReaderCancelReason) {
        let mut manager = self.shared.manager.lock().unwrap_or_else(|e| e.into_inner());
        if manager.cancel_reason.is_none() {
            tracing::debug!(
                ?reason,
                generation = manager.generation,
                "HttpRangeReader: reader cancelled"
            );
            manager.cancel_reason = Some(reason);
        }
        manager.cancel_range();
        drop(manager);
        self.shared.cancel_token.cancel();
        self.shared.data_ready.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.shared
            .manager
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .cancel_reason
            .is_some()
    }

    fn cancellation_token(&self) -> CancellationToken {
        self.shared.cancel_token.clone()
    }
}

fn register_endpoint_reader(endpoint_id: &str, shared: &Arc<SharedState>) {
    let mut registry = ENDPOINT_READER_REGISTRY
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let generation = registry.next_generation;
    registry.next_generation = registry.next_generation.saturating_add(1);
    register_endpoint_reader_locked(&mut registry, endpoint_id, shared, generation);
}

#[cfg(test)]
fn register_endpoint_reader_with_generation(endpoint_id: &str, shared: &Arc<SharedState>, registered_generation: u64) {
    let mut registry = ENDPOINT_READER_REGISTRY
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if registry.next_generation <= registered_generation {
        registry.next_generation = registered_generation.saturating_add(1);
    }
    register_endpoint_reader_locked(&mut registry, endpoint_id, shared, registered_generation);
}

fn register_endpoint_reader_locked(
    registry: &mut EndpointReaderRegistry,
    endpoint_id: &str,
    shared: &Arc<SharedState>,
    registered_generation: u64,
) {
    let readers = registry.readers.entry(endpoint_id.to_string()).or_default();
    readers.retain(|reader| reader.shared.strong_count() > 0);
    readers.push(EndpointReaderRegistration {
        shared: Arc::downgrade(shared),
        registered_generation,
    });
}

#[allow(dead_code)]
pub(crate) fn cancel_readers_for_endpoint(endpoint_id: &str, reason: DirectReadReaderCancelReason) -> usize {
    cancel_readers_for_endpoint_if(endpoint_id, reason, |_| true)
}

#[allow(dead_code)]
pub(crate) fn cancel_readers_for_endpoint_registered_no_later(
    endpoint_id: &str,
    registered_generation_cutoff: u64,
    reason: DirectReadReaderCancelReason,
) -> usize {
    cancel_readers_for_endpoint_if(endpoint_id, reason, |reader| {
        reader.registered_generation <= registered_generation_cutoff
    })
}

fn cancel_readers_for_endpoint_if(
    endpoint_id: &str,
    reason: DirectReadReaderCancelReason,
    should_cancel: impl Fn(&EndpointReaderRegistration) -> bool,
) -> usize {
    let mut registry = ENDPOINT_READER_REGISTRY
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let Some(readers) = registry.readers.get_mut(endpoint_id) else {
        return 0;
    };
    let mut cancelled = 0;
    readers.retain(|reader| {
        let Some(shared) = reader.shared.upgrade() else {
            return false;
        };
        let handle = ReaderCancelHandle { shared };
        if handle.is_cancelled() {
            return false;
        }
        if !should_cancel(reader) {
            return true;
        }
        handle.cancel(reason.clone());
        cancelled += 1;
        false
    });
    if readers.is_empty() {
        registry.readers.remove(endpoint_id);
    }
    cancelled
}

fn monotonic_ms() -> u64 {
    (monotonic_usec() / 1000) as u64
}

#[cfg(test)]
pub(crate) fn register_test_reader_for_endpoint(endpoint_id: &str) -> ReaderCancelHandle {
    let shared = Arc::new(SharedState::new(SegmentManager::new(
        SEGMENT_SIZE as u64,
        lianyin_share::structs::request::PlaybackSourceScope::RemoteContentRange,
    )));
    register_endpoint_reader(endpoint_id, &shared);
    ReaderCancelHandle { shared }
}

/// 通过 HTTP Range 请求实现 Read + Seek
///
/// Double-buffered Range reader for library metadata and auxiliary reads.
pub struct HttpRangeReader {
    /// 文件总大小（字节）
    file_size: u64,
    /// 当前逻辑读取位置
    position: u64,
    /// 共享缓冲区状态
    shared: Arc<SharedState>,
    /// 预读命令发送端
    cmd_tx: tokio::sync::mpsc::UnboundedSender<PrefetchCommand>,
    /// 预读任务 handle（Drop 时 abort）
    prefetch_handle: Option<tokio::task::JoinHandle<()>>,
    prefetch_abort: Option<tokio::task::AbortHandle>,
}

fn cancelled_read_error(manager: &SegmentManager) -> Option<io::Error> {
    manager.cancel_reason.as_ref().map(|reason| {
        // Cancellation is permanent for this reader. Interrupted is retryable:
        // Read::read_exact and Symphonia's probe can otherwise retry forever.
        io::Error::new(
            io::ErrorKind::BrokenPipe,
            format!("HttpRangeReader read cancelled: {reason:?}"),
        )
    })
}

struct RangeMedia {
    target: RangeTarget,
    resource: lianyin_share::structs::resource::ResourceReadConstraint,
    file_size: u64,
    endpoint_scope: Option<String>,
}

impl HttpRangeReader {
    /// 创建 HttpRangeReader
    ///
    /// 在 tokio 运行时中初始化预读任务并等待初始数据加载。
    #[cfg(test)]
    pub async fn new(
        db: AppDb,
        client: Arc<CommittedPeerProductClient>,
        current_music_id: Option<MusicId>,
        endpoint_scope: Option<String>,
        target: RemoteAudioTarget,
        file_size: u64,
        resource: lianyin_share::structs::resource::ResourceReadConstraint,
        format_hint: Option<String>,
    ) -> io::Result<Self> {
        Self::new_cancellable(
            db,
            client,
            current_music_id,
            endpoint_scope,
            target,
            file_size,
            resource,
            format_hint,
            tokio_util::sync::CancellationToken::new(),
        )
        .await
    }

    #[cfg(test)]
    pub(crate) async fn new_cancellable(
        db: AppDb,
        client: Arc<CommittedPeerProductClient>,
        current_music_id: Option<MusicId>,
        endpoint_scope: Option<String>,
        target: RemoteAudioTarget,
        file_size: u64,
        resource: lianyin_share::structs::resource::ResourceReadConstraint,
        format_hint: Option<String>,
        cancellation: tokio_util::sync::CancellationToken,
    ) -> io::Result<Self> {
        Self::new_range_target(
            db,
            RangeTarget::Peer { client, target },
            current_music_id,
            endpoint_scope,
            file_size,
            resource,
            format_hint,
            cancellation,
            None,
            true,
        )
        .await
    }

    pub(crate) async fn new_external(
        db: AppDb,
        target: crate::external_source::http::ExternalReadTarget,
        cancellation: CancellationToken,
        source_tasks: Option<&SourceWorkerTasks>,
        cache: bool,
    ) -> io::Result<Self> {
        let size = target.file_size;
        let resource = target.resource.clone();
        let music_id = Some(target.music_id.clone());
        Self::new_range_target(
            db.clone(),
            RangeTarget::External { db, target },
            music_id,
            None,
            size,
            resource,
            None,
            cancellation,
            source_tasks,
            cache,
        )
        .await
    }

    /// Decoder journeys provide the output decision directly. The paired Zone
    /// fixture covers delivery through both the player and its remote speaker.
    #[cfg(test)]
    pub(crate) async fn played_external(
        db: AppDb,
        target: crate::external_source::http::ExternalReadTarget,
        tasks: &SourceWorkerTasks,
    ) -> (Self, Arc<()>) {
        let resource = target.resource.clone();
        let file_size = target.file_size;
        let policy = db.complete_copy_sender().retention();
        let grant = Arc::new(());
        let file = super::file_range::PlaybackFileDownload::prepare(
            db.clone(),
            RangeTarget::External {
                db,
                target: target.clone(),
            },
            target.music_id,
            None,
            resource.clone(),
            file_size,
            None,
            Default::default(),
        )
        .await
        .unwrap();
        file.presented(&grant, &policy);
        let reader = Self::open_range_session(
            RangeMedia {
                target: RangeTarget::SharedPlayback(file),
                resource,
                file_size,
                endpoint_scope: None,
            },
            Default::default(),
            Some(tasks),
        )
        .await
        .unwrap();
        (reader, grant)
    }

    pub(crate) async fn new_external_discovery(
        db: AppDb,
        target: crate::external_source::http::ExternalSourceRead,
        cancellation: CancellationToken,
        source_tasks: &SourceWorkerTasks,
    ) -> io::Result<Self> {
        let size = target.file_size;
        Self::new_range_target(
            db.clone(),
            RangeTarget::ExternalDiscovery { db, target },
            None,
            None,
            size,
            Default::default(),
            None,
            cancellation,
            Some(source_tasks),
            false,
        )
        .await
    }

    pub(super) async fn new_range_target(
        db: AppDb,
        target: RangeTarget,
        current_music_id: Option<MusicId>,
        endpoint_scope: Option<String>,
        file_size: u64,
        resource: lianyin_share::structs::resource::ResourceReadConstraint,
        format_hint: Option<String>,
        cancellation: CancellationToken,
        source_tasks: Option<&SourceWorkerTasks>,
        cache: bool,
    ) -> io::Result<Self> {
        let target = if cache
            && !matches!(target, RangeTarget::SharedPlayback(_))
            && let Some(id) = current_music_id
            && let Some(download) = super::file_range::PlaybackFileDownload::prepare(
                db,
                target.clone(),
                id,
                endpoint_scope.as_deref(),
                resource.clone(),
                file_size,
                format_hint,
                Default::default(),
            )
            .await
        {
            RangeTarget::SharedPlayback(download)
        } else {
            target
        };
        let media = RangeMedia {
            target,
            resource,
            file_size,
            endpoint_scope,
        };
        Self::open_range_session(media, cancellation, source_tasks).await
    }

    async fn open_range_session(
        media: RangeMedia,
        cancellation: CancellationToken,
        source_tasks: Option<&SourceWorkerTasks>,
    ) -> io::Result<Self> {
        if cancellation.is_cancelled() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "source preparation cancelled",
            ));
        }
        let RangeMedia {
            target,
            resource,
            file_size,
            endpoint_scope,
        } = media;
        let mut manager = SegmentManager::new(file_size, target.scope());
        manager.version_pinned = target.version_pinned(&resource, file_size);
        let shared = Arc::new(SharedState::new(manager));
        if let Some(endpoint_scope) = endpoint_scope.as_deref() {
            register_endpoint_reader(endpoint_scope, &shared);
        }

        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();

        // 启动异步预读任务
        let shared_clone = Arc::clone(&shared);
        use tracing::Instrument;
        let reader_id = shared.stats.reader_id();
        let prefetch_handle = tokio::spawn(
            prefetch_task(
                target,
                resource,
                file_size,
                shared_clone,
                cmd_rx,
                ReaderCancelHandle {
                    shared: Arc::clone(&shared),
                },
                reader_id,
            )
            .in_current_span(),
        );

        // Own the reader before awaiting initialization, so cancellation also owns prefetch.
        let mut reader = Self {
            file_size,
            position: 0,
            shared: Arc::clone(&shared),
            cmd_tx,
            prefetch_abort: Some(prefetch_handle.abort_handle()),
            prefetch_handle: Some(prefetch_handle),
        };
        {
            let mut manager = reader.shared.manager.lock().unwrap_or_else(|e| e.into_inner());
            reader.request_load(&mut manager, 0, false);
        }
        // 等待初始数据到达（至少一个 chunk）
        let wait_shared = Arc::clone(&shared);
        if let Some(tasks) = source_tasks {
            tasks.register(reader.prefetch_handle.take().expect("new reader owns prefetch"));
        }
        let (initial_done, initial_result) = tokio::sync::oneshot::channel();
        let span = tracing::Span::current();
        let initial_read = tokio::task::spawn_blocking(move || {
            let _entered = span.enter();
            let mut guard = wait_shared.manager.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if guard.has_byte(0)
                    || guard
                        .segments
                        .iter()
                        .any(|seg| seg.covers(0) && matches!(seg.state, SegmentState::Error(_)))
                    || guard.task_exited
                    || guard.cancel_reason.is_some()
                {
                    break;
                }
                let result = wait_shared
                    .data_ready
                    .wait_timeout(guard, Duration::from_secs(10))
                    .unwrap_or_else(|e| e.into_inner());
                guard = result.0;
                if result.1.timed_out() {
                    tracing::warn!("HttpRangeReader: 初始预读等待超时 (10s)");
                    break;
                }
            }
            let _ = initial_done.send(());
        });
        let mut initial_result = initial_result;
        // The Zone retains the actual blocking worker even if this constructor is dropped.
        let local_initial = if let Some(tasks) = source_tasks {
            tasks.register(initial_read);
            None
        } else {
            Some(initial_read)
        };
        let joined = tokio::select! {
            result = &mut initial_result => result,
            _ = cancellation.cancelled() => {
                reader.cancel_handle().cancel(DirectReadReaderCancelReason::Stop);
                initial_result.await
            }
        };
        if let Some(worker) = local_initial {
            let _ = worker.await;
        }
        if let Err(error) = joined {
            reader.shutdown().await;
            return Err(io::Error::other(format!("initial prefetch worker failed: {error}")));
        }
        if cancellation.is_cancelled() {
            reader.shutdown().await;
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "source preparation cancelled",
            ));
        }

        let initial_error = {
            let mgr = shared.manager.lock().unwrap_or_else(|e| e.into_inner());
            mgr.segments.iter().find_map(|segment| {
                let SegmentState::Error(error) = &segment.state else {
                    return None;
                };
                if !segment.covers(0) || segment.valid > 0 {
                    return None;
                }
                let kind = match error.kind {
                    SegmentErrorKind::Timeout => io::ErrorKind::TimedOut,
                    SegmentErrorKind::Other => io::ErrorKind::Other,
                };
                Some(io::Error::new(
                    kind,
                    error.source_failure.unwrap_or_else(|| {
                        crate::music_player::source_outcome::io_failure(
                            kind,
                            lianyin_share::structs::request::PlaybackSourceStage::Preparation,
                            mgr.source_scope,
                        )
                    }),
                ))
            })
        };
        if let Some(error) = initial_error {
            reader.shutdown().await;
            return Err(error);
        }

        Ok(reader)
    }

    pub(crate) async fn shutdown(mut self) {
        self.cancel_handle().cancel(DirectReadReaderCancelReason::Stop);
        if let Some(handle) = self.prefetch_handle.take() {
            handle.abort();
            let _ = handle.await;
        }
    }

    #[cfg(test)]
    pub fn stats_handle(&self) -> ReaderStatsHandle {
        self.shared.stats.clone()
    }

    pub fn cancel_handle(&self) -> ReaderCancelHandle {
        ReaderCancelHandle {
            shared: Arc::clone(&self.shared),
        }
    }

    fn should_keep_seek_miss_request(&self, file_offset: u64) -> bool {
        let stats = self.shared.stats.snapshot();
        !stats.seek_target_ready && stats.seek_target_byte.is_some_and(|target| file_offset == target)
    }

    fn request_load(&self, manager: &mut SegmentManager, position: u64, seek_miss: bool) {
        let seek_miss = seek_miss || self.should_keep_seek_miss_request(position);
        let offset = if seek_miss {
            position.saturating_sub(SEEK_START_SLACK_BYTES)
        } else if manager.header.len() as u64 == position
            || manager
                .segments
                .iter()
                .any(|segment| segment.valid > 0 && segment.file_offset + segment.valid as u64 == position)
        {
            position
        } else {
            position / SEGMENT_SIZE as u64 * SEGMENT_SIZE as u64
        };
        self.queue_load(manager, position, offset, None);
    }

    fn queue_load(&self, manager: &mut SegmentManager, position: u64, offset: u64, protect: Option<u64>) {
        if position >= manager.file_size
            || manager.has_byte(position)
            || manager.segments.iter().any(|seg| {
                seg.awaiting(position) || (matches!(seg.state, SegmentState::Error(_)) && seg.covers(position))
            })
        {
            return;
        }

        let Some(idx) = manager.reusable_segment(protect) else {
            return;
        };
        let generation = manager.generation;
        manager.segments[idx].queue(offset);
        if self
            .cmd_tx
            .send(PrefetchCommand::Load {
                segment_index: idx,
                file_offset: offset,
                generation,
                queued_at: Instant::now(),
            })
            .is_err()
        {
            manager.task_exited = true;
        }
        tracing::debug!(
            position,
            range_offset = offset,
            segment_index = idx,
            generation,
            "HttpRangeReader: queued range"
        );
    }

    fn maybe_prefetch_next(&self, manager: &mut SegmentManager, segment_index: usize) {
        let segment = &manager.segments[segment_index];
        let bytes_ahead = match segment.state {
            SegmentState::Loading => SEGMENT_SIZE,
            SegmentState::Ready => segment.valid,
            _ => return,
        };
        let start = segment.file_offset;
        let next = start + bytes_ahead as u64;
        self.queue_load(manager, next, next, Some(start));
    }
}

/// 最大等待轮次（每轮 READ_TIMEOUT），防止无限等待
const READ_WAIT_BUDGET: Duration = READ_TIMEOUT.saturating_mul(3);

impl Read for HttpRangeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() || self.position >= self.file_size {
            return Ok(0);
        }

        let mut mgr = self.shared.manager.lock().unwrap_or_else(|e| e.into_inner());
        let mut wait_rounds: u32 = 0;
        let mut wait_started_at: Option<Instant> = None;

        loop {
            if let Some(error) = cancelled_read_error(&mgr) {
                tracing::debug!(
                    reason = ?mgr.cancel_reason,
                    generation = mgr.generation,
                    position = self.position,
                    "HttpRangeReader: reader wait cancelled"
                );
                self.shared.stats.update(|stats| {
                    stats.waiting = false;
                    stats.waiting_since_ms = None;
                    stats.last_error_kind = Some(ReaderErrorKind::BrokenPipe);
                });
                return Err(error);
            }

            let bytes = mgr
                .segments
                .iter()
                .enumerate()
                .find(|(_, segment)| segment.contains(self.position))
                .map(|(index, segment)| (Some(index), segment.file_offset, &segment.data[..segment.valid]))
                .or_else(|| (self.position < mgr.header.len() as u64).then_some((None, 0, mgr.header.as_slice())));
            if let Some((segment_index, seg_start, bytes)) = bytes {
                let offset = (self.position - seg_start) as usize;
                let to_copy = buf.len().min(bytes.len() - offset);
                buf[..to_copy].copy_from_slice(&bytes[offset..offset + to_copy]);
                self.position += to_copy as u64;
                let position = self.position;
                let buffered_end = seg_start + bytes.len() as u64;
                let buffer_fill = bytes.len() as f32 / SEGMENT_SIZE as f32;
                let reader_generation = mgr.generation;
                if let Some(index) = segment_index {
                    mgr.last_read_segment = Some(index);
                    let consumed_ratio = (position - seg_start) as f64 / SEGMENT_SIZE as f64;
                    if consumed_ratio >= PREFETCH_TRIGGER_RATIO {
                        self.maybe_prefetch_next(&mut mgr, index);
                    }
                }
                let waited_ms = wait_started_at
                    .take()
                    .map(|started_at| started_at.elapsed().as_millis() as u64);
                drop(mgr);

                let mut target_ready_now = false;
                let mut seek_target_byte = None;
                self.shared.stats.update(|stats| {
                    seek_target_byte = stats.seek_target_byte;
                    let target_ready = stats
                        .seek_target_byte
                        .is_some_and(|target| target >= seg_start && target < buffered_end);
                    target_ready_now = target_ready && !stats.seek_target_ready;
                    stats.position = self.position;
                    stats.buffered_start = Some(seg_start);
                    stats.buffered_end = Some(buffered_end);
                    stats.buffered_bytes_ahead = buffered_end.saturating_sub(self.position);
                    stats.buffer_fill = buffer_fill;
                    stats.waiting = false;
                    stats.waiting_since_ms = None;
                    if let Some(waited_ms) = waited_ms {
                        stats.read_wait_count += 1;
                        stats.read_wait_total_ms += waited_ms;
                        stats.read_wait_max_ms = stats.read_wait_max_ms.max(waited_ms);
                    }
                    stats.last_read_ok_ms = Some(monotonic_ms());
                    stats.seek_target_ready |= target_ready;
                });
                if target_ready_now {
                    tracing::debug!(
                        reader_generation,
                        position,
                        seek_target_byte,
                        buffered_start = seg_start,
                        buffered_end,
                        "HttpRangeReader: seek target byte ready"
                    );
                }

                return Ok(to_copy);
            }

            // 检查错误状态（只检查覆盖当前 position 范围的段）
            for i in 0..2 {
                if let SegmentState::Error(ref err) = mgr.segments[i].state {
                    let seg = &mgr.segments[i];
                    let seg_end = seg.file_offset + SEGMENT_SIZE as u64;
                    if self.position >= seg.file_offset && self.position < seg_end {
                        let (error_kind, reader_error_kind) = match err.kind {
                            SegmentErrorKind::Timeout => (io::ErrorKind::TimedOut, ReaderErrorKind::Timeout),
                            SegmentErrorKind::Other => (io::ErrorKind::Other, ReaderErrorKind::Segment),
                        };
                        self.shared.stats.update(|stats| {
                            stats.waiting = false;
                            stats.waiting_since_ms = None;
                            stats.last_error_kind = Some(reader_error_kind);
                        });
                        let failure = err.source_failure.unwrap_or_else(|| {
                            crate::music_player::source_outcome::io_failure(
                                error_kind,
                                lianyin_share::structs::request::PlaybackSourceStage::Read,
                                mgr.source_scope,
                            )
                        });
                        return Err(io::Error::new(error_kind, failure));
                    }
                }
            }

            if mgr.task_exited {
                self.shared.stats.update(|stats| {
                    stats.waiting = false;
                    stats.waiting_since_ms = None;
                    stats.last_error_kind = Some(ReaderErrorKind::BrokenPipe);
                });
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "prefetch task exited unexpectedly",
                ));
            }

            let remaining = wait_started_at.map_or(READ_WAIT_BUDGET, |start| {
                READ_WAIT_BUDGET.saturating_sub(start.elapsed())
            });
            if remaining.is_zero() {
                tracing::warn!(
                    position = self.position,
                    wait_rounds,
                    waited_ms = wait_started_at.map(|started_at| started_at.elapsed().as_millis() as u64),
                    "HttpRangeReader: data wait timeout, giving up"
                );
                self.shared.stats.update(|stats| {
                    stats.waiting = false;
                    stats.waiting_since_ms = None;
                    stats.last_error_kind = Some(ReaderErrorKind::Timeout);
                });
                let failure = crate::music_player::source_outcome::io_failure(
                    io::ErrorKind::TimedOut,
                    lianyin_share::structs::request::PlaybackSourceStage::Read,
                    mgr.source_scope,
                );
                return Err(io::Error::new(io::ErrorKind::TimedOut, failure));
            }

            if wait_started_at.is_none() {
                self.shared.stats.update(|stats| {
                    stats.waiting = true;
                    stats.waiting_since_ms = Some(monotonic_ms());
                });
                wait_started_at = Some(Instant::now());
            }
            // The worker updates the predicate under this lock. Waiting releases
            // it atomically, so a byte arriving after the load cannot be missed.
            self.request_load(&mut mgr, self.position, false);
            let (guard, wait) = self
                .shared
                .data_ready
                .wait_timeout(mgr, READ_TIMEOUT.min(remaining))
                .unwrap_or_else(|e| e.into_inner());
            mgr = guard;
            if wait.timed_out() {
                wait_rounds += 1;
            }
        }
    }
}

impl Seek for HttpRangeReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let old_position = self.position;
        let new_pos = match pos {
            SeekFrom::Start(offset) => offset,
            SeekFrom::End(offset) => {
                if offset >= 0 {
                    self.file_size.saturating_add(offset as u64)
                } else {
                    self.file_size.saturating_sub(offset.unsigned_abs())
                }
            }
            SeekFrom::Current(offset) => {
                if offset >= 0 {
                    self.position.saturating_add(offset as u64)
                } else {
                    self.position.saturating_sub(offset.unsigned_abs())
                }
            }
        };

        self.position = new_pos.min(self.file_size);

        let mut mgr = self.shared.manager.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(error) = cancelled_read_error(&mgr) {
            return Err(error);
        }
        let cached_end = mgr.cached_end(self.position);
        let in_any_segment = cached_end.is_some();
        let already_requested = mgr.segments.iter().any(|segment| segment.awaiting(self.position));
        let useful = |segment: &segment::Segment| {
            segment.awaiting(self.position) || cached_end.is_some_and(|end| segment.awaiting(end))
        };
        // A queued target may be blocked behind an unrelated active transfer.
        let obsolete_request = mgr
            .segments
            .iter()
            .any(|segment| matches!(segment.state, SegmentState::Loading) && !useful(segment));
        let old_generation = mgr.generation;

        tracing::debug!(
            old_position,
            new_position = self.position,
            file_size = self.file_size,
            in_any_segment,
            generation = old_generation,
            "HttpRangeReader: seek"
        );

        self.shared.stats.update(|stats| {
            stats.reader_generation = old_generation;
            stats.position = self.position;
            stats.last_seek_ms = Some(monotonic_ms());
            stats.waiting = false;
            stats.waiting_since_ms = None;
            stats.last_error_kind = None;
            stats.seek_target_byte = (self.position < self.file_size).then_some(self.position);
            stats.seek_target_ready = in_any_segment;
        });

        if (obsolete_request || (!in_any_segment && !already_requested)) && self.position < self.file_size {
            // 递增 generation，使正在进行的 streaming_fill 在下一个 chunk 检查时退出
            mgr.generation += 1;
            let new_generation = mgr.generation;
            self.shared.stats.update(|stats| {
                stats.reader_generation = new_generation;
                stats.buffered_start = None;
                stats.buffered_end = None;
                stats.buffered_bytes_ahead = 0;
                stats.buffer_fill = 0.0;
                stats.seek_target_ready = in_any_segment && mgr.version_pinned;
            });
            // A version-pinned file can reuse received bytes after a
            // discontinuity. An unversioned source must refill after a miss.
            let version_pinned = mgr.version_pinned;
            for segment in &mut mgr.segments {
                if !version_pinned {
                    segment.valid = 0;
                }
                segment.keep_received_bytes();
            }
            mgr.cancel_range();

            tracing::debug!(
                old_generation,
                new_generation,
                requested_offset = self.position,
                "HttpRangeReader: seek reset segments and requested target range"
            );
            self.request_load(&mut mgr, self.position, true);
        } else {
            for segment in &mut mgr.segments {
                if matches!(segment.state, SegmentState::Queued) && !useful(segment) {
                    segment.keep_received_bytes();
                }
            }
        }

        Ok(self.position)
    }
}

impl Drop for HttpRangeReader {
    fn drop(&mut self) {
        self.cancel_handle().cancel(DirectReadReaderCancelReason::Drop);
        use super::quality::{self, QualityEvent};
        quality::record(
            QualityEvent::Reader {
                reader_id: self.shared.stats.reader_id(),
                sample: self.shared.stats.snapshot(),
                ended: true,
            },
            true,
        );
        if let Some(handle) = self.prefetch_abort.take() {
            handle.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use super::segment::SegmentError;
    use super::*;

    fn test_reader() -> (HttpRangeReader, tokio::sync::mpsc::UnboundedReceiver<PrefetchCommand>) {
        let shared = Arc::new(SharedState::new(SegmentManager::new(
            SEGMENT_SIZE as u64 * 16,
            lianyin_share::structs::request::PlaybackSourceScope::RemoteContentRange,
        )));
        let (cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let reader = HttpRangeReader {
            file_size: SEGMENT_SIZE as u64 * 16,
            position: 0,
            shared,
            cmd_tx,
            prefetch_handle: None,
            prefetch_abort: None,
        };
        (reader, cmd_rx)
    }

    fn recv_load_offset(rx: &mut tokio::sync::mpsc::UnboundedReceiver<PrefetchCommand>) -> u64 {
        match rx.try_recv().expect("expected load command") {
            PrefetchCommand::Load { file_offset, .. } => file_offset,
        }
    }

    fn seek_miss_range_offset(target: u64) -> u64 {
        target.saturating_sub(SEEK_START_SLACK_BYTES)
    }

    #[test]
    fn seek_cancels_a_range_registered_after_its_generation_was_replaced() {
        let (mut reader, _commands) = test_reader();
        let obsolete = CancellationToken::new();

        reader.seek(SeekFrom::Start(SEGMENT_SIZE as u64 * 2)).unwrap();
        reader.shared.set_inflight_range_cancel(
            0,
            crate::music_player::file_range::RangeCancel::External(obsolete.clone()),
        );

        assert!(obsolete.is_cancelled());
    }

    #[test]
    fn seek_miss_request_starts_near_target_byte_not_segment_boundary() {
        let (mut reader, mut rx) = test_reader();
        let target = SEGMENT_SIZE as u64 * 9 + 720_232;

        reader.seek(SeekFrom::Start(target)).unwrap();

        assert_eq!(recv_load_offset(&mut rx), seek_miss_range_offset(target));
    }

    #[test]
    fn read_miss_after_seek_keeps_latest_load_at_seek_target() {
        let (mut reader, mut rx) = test_reader();
        let target = SEGMENT_SIZE as u64 * 9 + 720_232;

        reader.seek(SeekFrom::Start(target)).unwrap();
        reader.request_load(&mut reader.shared.manager.lock().unwrap(), target, false);

        assert_eq!(recv_load_offset(&mut rx), seek_miss_range_offset(target));
        assert!(rx.try_recv().is_err(), "request already waiting for the worker");
    }

    #[test]
    fn seek_waits_for_bytes_in_an_existing_nonaligned_range() {
        let (mut reader, mut rx) = test_reader();
        let start = SEGMENT_SIZE as u64 * 9 + 120_000;
        let target = start + 80_000;
        let active = CancellationToken::new();
        {
            let mut mgr = reader.shared.manager.lock().unwrap();
            mgr.segments[0].start_loading(start);
            mgr.segments[0].valid = 4096;
        }
        reader.shared.set_inflight_range_cancel(
            0,
            crate::music_player::file_range::RangeCancel::External(active.clone()),
        );

        assert_eq!(reader.seek(SeekFrom::Start(target)).unwrap(), target);
        reader.request_load(&mut reader.shared.manager.lock().unwrap(), target, false);

        assert!(rx.try_recv().is_err(), "the in-flight range already covers the target");
        assert!(!active.is_cancelled());
        assert!(!reader.stats_handle().snapshot().seek_target_ready);
    }

    #[test]
    fn seek_prioritizes_a_queued_target_blocked_by_an_unrelated_transfer() {
        let (mut reader, mut rx) = test_reader();
        let active = CancellationToken::new();
        let target = SEGMENT_SIZE as u64 + 16_000;
        {
            let mut manager = reader.shared.manager.lock().unwrap();
            manager.segments[0].start_loading(0);
            manager.segments[0].valid = 600_000;
            reader.maybe_prefetch_next(&mut manager, 0);
        }
        assert_eq!(recv_load_offset(&mut rx), SEGMENT_SIZE as u64);
        reader.shared.set_inflight_range_cancel(
            0,
            crate::music_player::file_range::RangeCancel::External(active.clone()),
        );

        reader.seek(SeekFrom::Start(target)).unwrap();
        assert!(active.is_cancelled());
        assert_eq!(recv_load_offset(&mut rx), seek_miss_range_offset(target));
    }

    #[test]
    fn sequential_request_still_uses_segment_boundary() {
        let (reader, mut rx) = test_reader();
        let target = SEGMENT_SIZE as u64 * 9 + 720_232;

        reader.request_load(&mut reader.shared.manager.lock().unwrap(), target, false);

        assert_eq!(recv_load_offset(&mut rx), SEGMENT_SIZE as u64 * 9);
    }

    #[test]
    fn seek_with_target_inside_buffered_range_reuses_current_segment() {
        let (mut reader, mut rx) = test_reader();
        let target = SEGMENT_SIZE as u64 * 9 + 720_232;
        {
            let mut mgr = reader.shared.manager.lock().unwrap();
            mgr.segments[0].start_loading(SEGMENT_SIZE as u64 * 9);
            mgr.segments[0].valid = 800_000;
        }

        reader.seek(SeekFrom::Start(target)).unwrap();

        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn new_seek_miss_clears_previous_target_ready_and_requests_target_near() {
        let (mut reader, mut rx) = test_reader();
        let ready_target = SEGMENT_SIZE as u64 * 9 + 720_232;
        let miss_target = SEGMENT_SIZE as u64 * 11 + 123_456;
        {
            let mut mgr = reader.shared.manager.lock().unwrap();
            mgr.segments[0].start_loading(SEGMENT_SIZE as u64 * 9);
            mgr.segments[0].valid = 800_000;
        }

        reader.seek(SeekFrom::Start(ready_target)).unwrap();
        assert!(reader.stats_handle().snapshot().seek_target_ready);

        reader.seek(SeekFrom::Start(miss_target)).unwrap();

        let stats = reader.stats_handle().snapshot();
        assert_eq!(stats.seek_target_byte, Some(miss_target));
        assert!(!stats.seek_target_ready);
        assert_eq!(recv_load_offset(&mut rx), seek_miss_range_offset(miss_target));
    }

    #[test]
    fn last_read_ok_does_not_make_seek_target_ready_without_target_byte() {
        let (mut reader, _rx) = test_reader();
        let target = SEGMENT_SIZE as u64 * 9 + 720_232;
        reader.seek(SeekFrom::Start(target)).unwrap();
        reader.position = SEGMENT_SIZE as u64;
        {
            let mut mgr = reader.shared.manager.lock().unwrap();
            mgr.segments[0].start_loading(SEGMENT_SIZE as u64);
            mgr.segments[0].data[0] = 7;
            mgr.segments[0].valid = 1;
        }

        let mut buf = [0_u8; 1];
        assert_eq!(reader.read(&mut buf).unwrap(), 1);

        let stats = reader.stats_handle().snapshot();
        assert!(stats.last_read_ok_ms.is_some());
        assert!(!stats.seek_target_ready);
    }

    #[test]
    fn http_range_reader_read_wait_returns_broken_pipe_after_cancel() {
        let (mut reader, _rx) = test_reader();
        let cancel = reader.cancel_handle();

        let read_thread = thread::spawn(move || {
            let mut buf = [0_u8; 1];
            reader
                .read(&mut buf)
                .expect_err("cancelled read should return an error")
        });

        thread::sleep(Duration::from_millis(50));
        cancel.cancel(DirectReadReaderCancelReason::Stop);

        let err = read_thread.join().expect("read thread should not panic");
        assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
        assert!(err.to_string().contains("Stop"));
    }

    #[test]
    fn reader_cancel_handle_triggers_prefetch_token() {
        let (reader, _rx) = test_reader();
        let cancel = reader.cancel_handle();
        let token = cancel.cancellation_token();

        cancel.cancel(DirectReadReaderCancelReason::Stop);

        assert!(token.is_cancelled());
    }

    #[test]
    fn block_cancels_in_flight_range_reader_or_prefetch() {
        let (reader, _rx) = test_reader();
        let cancel = reader.cancel_handle();
        register_endpoint_reader("peer-range-cleanup", &reader.shared);

        let cancelled = cancel_readers_for_endpoint("peer-range-cleanup", DirectReadReaderCancelReason::Release);

        assert_eq!(cancelled, 1);
        assert!(cancel.is_cancelled());
    }

    #[test]
    fn cancel_readers_for_endpoint_prunes_cancelled_handles_and_empty_key() {
        let endpoint = format!("peer-range-prune-{}", uuid::Uuid::now_v7());
        let (reader, _rx) = test_reader();
        let cancel = reader.cancel_handle();
        register_endpoint_reader(&endpoint, &reader.shared);

        let first = cancel_readers_for_endpoint(&endpoint, DirectReadReaderCancelReason::Release);
        let second = cancel_readers_for_endpoint(&endpoint, DirectReadReaderCancelReason::Release);

        assert_eq!(first, 1);
        assert_eq!(second, 0);
        assert!(cancel.is_cancelled());
        let registry = ENDPOINT_READER_REGISTRY
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        assert!(!registry.readers.contains_key(&endpoint));
    }

    #[test]
    fn cancel_readers_for_endpoint_does_not_cancel_other_endpoint() {
        let endpoint_a = format!("peer-range-a-{}", uuid::Uuid::now_v7());
        let endpoint_b = format!("peer-range-b-{}", uuid::Uuid::now_v7());
        let (reader_a, _rx_a) = test_reader();
        let (reader_b, _rx_b) = test_reader();
        let cancel_a = reader_a.cancel_handle();
        let cancel_b = reader_b.cancel_handle();
        register_endpoint_reader(&endpoint_a, &reader_a.shared);
        register_endpoint_reader(&endpoint_b, &reader_b.shared);

        let cancelled = cancel_readers_for_endpoint(&endpoint_a, DirectReadReaderCancelReason::Release);

        assert_eq!(cancelled, 1);
        assert!(cancel_a.is_cancelled());
        assert!(!cancel_b.is_cancelled());
        let registry = ENDPOINT_READER_REGISTRY
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        assert!(!registry.readers.contains_key(&endpoint_a));
        assert!(registry.readers.contains_key(&endpoint_b));
    }

    #[test]
    fn http_range_reader_segment_timeout_maps_to_timed_out() {
        let (mut reader, _rx) = test_reader();
        {
            let mut mgr = reader.shared.manager.lock().unwrap();
            mgr.segments[0].file_offset = 0;
            mgr.segments[0].state = SegmentState::Error(SegmentError::timeout("Range body timeout"));
        }

        let mut buf = [0_u8; 1];
        let err = reader
            .read(&mut buf)
            .expect_err("timeout segment error should return a read error");

        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert_eq!(
            reader.stats_handle().snapshot().last_error_kind,
            Some(ReaderErrorKind::Timeout)
        );
    }

    #[test]
    fn source_outcome_reader_drains_received_bytes_before_consuming_failure() {
        use lianyin_share::structs::request::{
            PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage,
        };
        let (mut reader, _requests) = test_reader();
        let failure = PlaybackSourceFailure {
            stage: PlaybackSourceStage::Read,
            scope: PlaybackSourceScope::RelayRange,
            cause: PlaybackSourceCause::TransportTimeout,
        };
        {
            let mut manager = reader.shared.manager.lock().unwrap();
            manager.segments[0].data[..3].copy_from_slice(&[7, 8, 9]);
            manager.segments[0].valid = 3;
            manager.segments[0].state =
                SegmentState::Error(SegmentError::timeout("controlled body timeout").with_source_failure(failure));
        }
        let mut bytes = [0; 3];
        assert_eq!(reader.read(&mut bytes).unwrap(), 3);
        assert_eq!(bytes, [7, 8, 9]);
        let error = reader.read(&mut bytes).unwrap_err();
        assert_eq!(
            error
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<PlaybackSourceFailure>()),
            Some(&failure),
        );
    }

    #[test]
    fn http_range_reader_cancel_state_does_not_pollute_new_reader() {
        let (old_reader, _old_rx) = test_reader();
        let old_cancel = old_reader.cancel_handle();
        old_cancel.cancel(DirectReadReaderCancelReason::SupersededByNewSeek);

        let (new_reader, _new_rx) = test_reader();

        assert!(!new_reader.cancel_handle().is_cancelled());
    }

    #[test]
    fn range_runtime_cleanup_cancels_only_matching_snapshot_readers() {
        let endpoint = format!("peer-range-snapshot-{}", uuid::Uuid::now_v7());
        let (old_reader, _old_rx) = test_reader();
        let old_cancel = old_reader.cancel_handle();
        register_endpoint_reader_with_generation(&endpoint, &old_reader.shared, 100);
        let (new_reader, _new_rx) = test_reader();
        let new_cancel = new_reader.cancel_handle();
        register_endpoint_reader_with_generation(&endpoint, &new_reader.shared, 101);

        let cancelled =
            cancel_readers_for_endpoint_registered_no_later(&endpoint, 100, DirectReadReaderCancelReason::Release);

        assert_eq!(cancelled, 1);
        assert!(old_cancel.is_cancelled());
        assert!(!new_cancel.is_cancelled());
    }
}

/// Owner-held source work. Register actual workers before the next suspension;
/// cancellation belongs to reader guards, while this owner retains join responsibility.
#[derive(Clone, Default)]
pub(crate) struct SourceWorkerTasks(Arc<Mutex<Vec<tokio::task::JoinHandle<()>>>>);

impl SourceWorkerTasks {
    pub(crate) fn register(&self, worker: tokio::task::JoinHandle<()>) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).push(worker);
    }

    pub(crate) async fn join(&self, all: bool) {
        loop {
            let workers = {
                let mut tasks = self.0.lock().unwrap_or_else(|e| e.into_inner());
                let mut ready = Vec::new();
                let mut pending = Vec::new();
                for worker in tasks.drain(..) {
                    if all || worker.is_finished() {
                        ready.push(worker);
                    } else {
                        pending.push(worker);
                    }
                }
                *tasks = pending;
                ready
            };
            if workers.is_empty() {
                break;
            }
            for worker in workers {
                if let Err(error) = worker.await {
                    tracing::debug!(%error, "source worker joined after exit");
                }
            }
            if !all {
                break;
            }
        }
    }
}

impl symphonia::core::io::MediaSource for HttpRangeReader {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        Some(self.file_size)
    }
}
