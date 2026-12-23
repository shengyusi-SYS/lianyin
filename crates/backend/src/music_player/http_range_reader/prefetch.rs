use super::{
    ReaderCancelHandle,
    segment::{PrefetchCommand, SEGMENT_SIZE, SegmentError, SegmentState, SharedState},
};
use crate::music_player::{
    file_range::{RangeCancel, RangeStream, RangeTarget, open_range},
    source_outcome::{external_failure_cause, failure_from_error},
};
use futures_util::StreamExt;
use lianyin_share::structs::request::{PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceStage};
use std::{
    fmt::{Display, Formatter, Result as FmtResult},
    sync::Arc,
    time::{Duration, Instant},
};
const RANGE_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const RANGE_BODY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Default)]
struct PhaseTime {
    total: Duration,
    longest: Duration,
}

impl PhaseTime {
    fn record(&mut self, elapsed: Duration) {
        self.total += elapsed;
        self.longest = self.longest.max(elapsed);
    }
}

#[derive(Default)]
struct RangeProgress {
    response_id: Option<String>,
    status: Option<u16>,
    headers_ms: Option<u64>,
    received: usize,
    published: usize,
    chunks: u64,
    first_byte_ms: Option<u64>,
    last_byte: Option<Instant>,
    body_poll: PhaseTime,
    buffer_lock: PhaseTime,
}

impl RangeProgress {
    fn slow(&self, elapsed: Duration) -> bool {
        elapsed >= Duration::from_secs(2)
            || self.headers_ms.is_some_and(|ms| ms >= 250)
            || self.body_poll.longest >= Duration::from_millis(120)
            || self.buffer_lock.total >= Duration::from_millis(120)
    }
}

struct ObservedRange {
    reader_id: u64,
    generation: u64,
    request_id: String,
    started_at: Instant,
    bytes: std::ops::RangeInclusive<u64>,
    queued_ms: u64,
    progress: RangeProgress,
    outcome: &'static str,
    cause: Option<PlaybackSourceCause>,
}

impl Drop for ObservedRange {
    fn drop(&mut self) {
        // Dropping a replaced reader can abort its worker during a body poll.
        // Keep the bytes already accepted by that worker in the same ledger.
        use crate::music_player::quality::{self, QualityEvent, RangeQuality};
        quality::record(
            QualityEvent::Range(RangeQuality {
                reader_id: self.reader_id,
                generation: self.generation,
                request_id: std::mem::take(&mut self.request_id),
                response_id: self.progress.response_id.take(),
                started_at: self.started_at,
                bytes: self.bytes.clone(),
                received: self.progress.received,
                published: self.progress.published,
                queued_ms: self.queued_ms,
                headers_ms: self.progress.headers_ms,
                first_byte_ms: self.progress.first_byte_ms,
                longest_poll: self.progress.body_poll.longest,
                outcome: self.outcome,
                cause: self.cause,
            }),
            false,
        );
    }
}

enum RangeCompletion {
    Complete,
    Cancelled,
}

pub(super) async fn prefetch_task(
    target: RangeTarget,
    resource: lianyin_share::structs::resource::ResourceReadConstraint,
    file_size: u64,
    shared: Arc<SharedState>,
    mut cmd_rx: tokio::sync::mpsc::UnboundedReceiver<PrefetchCommand>,
    cancel_handle: ReaderCancelHandle,
    reader_id: u64,
) {
    let cancellation = cancel_handle.cancellation_token();
    let continuous = matches!(target, RangeTarget::SharedPlayback(_)) && !target.version_pinned(&resource, file_size);
    let mut continuation: Option<(u64, u64, RangeStream, RangeCancel)> = None;
    let mut remainder: Option<bytes::Bytes> = None;
    let mut last_slow_report: Option<Instant> = None;
    let mut additional_slow_ranges = 0_u64;
    loop {
        let command = tokio::select! { _=cancellation.cancelled()=>break,command=cmd_rx.recv()=>match command {Some(command)=>command,None=>break}};
        let PrefetchCommand::Load {
            segment_index,
            file_offset,
            generation,
            queued_at,
        } = command;
        if file_offset >= file_size {
            continue;
        }
        {
            let mut manager = shared.manager.lock().unwrap_or_else(|e| e.into_inner());
            if manager.generation != generation
                || manager.cancel_reason.is_some()
                || !manager.segments[segment_index].begin_queued_load(file_offset)
            {
                continue;
            }
        }
        let end = (file_offset + SEGMENT_SIZE as u64).min(file_size) - 1;
        let started = Instant::now();
        let queue_ms = started.duration_since(queued_at).as_millis() as u64;
        let peer = match &target {
            RangeTarget::Peer { client, .. } => Some(client),
            _ => None,
        };
        let mut observed = ObservedRange {
            reader_id,
            generation,
            request_id: crate::audio_transfer::new_id(),
            started_at: started,
            bytes: file_offset..=end,
            queued_ms: queue_ms,
            progress: RangeProgress::default(),
            outcome: "cancelled",
            cause: None,
        };
        let request_id = observed.request_id.as_str();
        let progress = &mut observed.progress;
        #[cfg(not(feature = "local-preview"))]
        let sample_h3 = || peer.and_then(|client| client.audio_transport_sample());
        #[cfg(feature = "local-preview")]
        let sample_h3 = || None::<()>;
        let before = sample_h3();
        let request_end = if continuous { file_size - 1 } else { end };
        let opening = async {
            if let Some((next, previous, stream, cancel)) = continuation.take()
                && generation == previous
                && next == file_offset
                && shared.set_inflight_range_cancel(generation, cancel.clone())
            {
                return Ok((stream, cancel));
            }
            remainder = None;
            open_range(
                &target,
                &resource,
                file_offset..=request_end,
                request_id,
                |cancel| shared.set_inflight_range_cancel(generation, cancel),
                |status, headers| {
                    progress.response_id = crate::audio_transfer::transfer_id(headers);
                    progress.status = Some(status.as_u16());
                },
            )
            .await
        };
        let result = tokio::select! {
            _ = cancellation.cancelled() => {
                shared.cancel_inflight_range();
                break;
            }
            result = tokio::time::timeout(RANGE_REQUEST_TIMEOUT, opening) => result.unwrap_or_else(|_| {
                shared.cancel_inflight_range();
                Err(PlaybackSourceFailure {
                    stage: PlaybackSourceStage::Read, scope: target.scope(), cause: PlaybackSourceCause::TransportTimeout,
                }.into())
            }),
        };
        let result = match result {
            Ok((mut stream, cancel)) => {
                progress.headers_ms = Some(started.elapsed().as_millis() as u64);
                // open_range registered this request before awaiting headers.
                // Pending and body handles share cancellation state (also for
                // H3); replacing it here would cancel the very body we consume.
                let result = streaming_fill(
                    &mut stream,
                    &cancel,
                    &mut remainder,
                    request_end,
                    &shared,
                    &cancel_handle,
                    segment_index,
                    generation,
                    file_offset,
                    end,
                    started,
                    progress,
                )
                .await;
                if continuous && end + 1 < file_size && matches!(result, Ok(RangeCompletion::Complete)) {
                    continuation = Some((end + 1, generation, stream, cancel));
                }
                result
            }
            Err(error) => Err(StreamingFillError::Chunk {
                cause: failure_from_error(&error)
                    .map(|f| f.cause)
                    .or_else(|| external_failure_cause(&error))
                    .unwrap_or(PlaybackSourceCause::Transport),
                message: error.to_string(),
            }),
        };
        shared.clear_inflight_range_cancel();
        let elapsed = started.elapsed();
        // Publish terminal reader state before logging or taking a QUIC sample.
        let (outcome, cause) = match result {
            Ok(RangeCompletion::Complete) => ("complete", None),
            Ok(RangeCompletion::Cancelled) => ("cancelled", None),
            Err(error) => {
                let mut manager = shared.manager.lock().unwrap_or_else(|e| e.into_inner());
                if manager.generation != generation || manager.cancel_reason.is_some() {
                    ("cancelled", None)
                } else {
                    let cause = error.cause();
                    manager.segments[segment_index].state =
                        SegmentState::Error(error.into_segment_error().with_source_failure(PlaybackSourceFailure {
                            stage: PlaybackSourceStage::Read,
                            scope: target.scope(),
                            cause,
                        }));
                    shared.data_ready.notify_all();
                    ("failed", Some(cause))
                }
            }
        };
        macro_rules! report {
            ($level:ident, $message:literal) => {
                tracing::$level!(
                    reader_id, generation, request_id = %request_id,
                    transfer_id = progress.response_id.as_deref(),
                    status = progress.status, outcome, ?cause,
                    phase = if progress.headers_ms.is_some() { "body" }
                        else if progress.status.is_some() { "response" } else { "headers" },
                    transport = if peer.is_some() { "h3" } else { "http" },
                    source_scope = ?target.scope(), range_start = file_offset, range_end = end,
                    file_size, queue_ms, received_bytes = progress.received, published_bytes = progress.published,
                    chunks = progress.chunks, elapsed_ms = elapsed.as_millis() as u64,
                    headers_ms = progress.headers_ms, first_byte_ms = progress.first_byte_ms,
                    last_byte_ago_ms = progress.last_byte.map(|at| at.elapsed().as_millis() as u64),
                    body_poll_us = progress.body_poll.total.as_micros() as u64,
                    max_body_poll_us = progress.body_poll.longest.as_micros() as u64,
                    buffer_lock_us = progress.buffer_lock.total.as_micros() as u64,
                    max_buffer_lock_us = progress.buffer_lock.longest.as_micros() as u64,
                    additional_slow_ranges,
                    h3_before = ?before, h3_after = ?sample_h3(),
                    $message
                );
            };
        }
        if cause.is_some() {
            report!(warn, "audio range read failed");
        } else if outcome == "complete" && (queue_ms >= 250 || progress.slow(elapsed)) {
            if last_slow_report.is_none_or(|at| at.elapsed() >= Duration::from_secs(15)) {
                report!(info, "audio range completed slowly");
                last_slow_report = Some(Instant::now());
                additional_slow_ranges = 0;
            } else {
                additional_slow_ranges += 1;
                report!(debug, "audio range completed slowly");
            }
        } else {
            report!(debug, "audio range settled");
        }
        observed.outcome = outcome;
        observed.cause = cause;
    }
    shared.cancel_inflight_range();
    let mut manager = shared.manager.lock().unwrap_or_else(|e| e.into_inner());
    manager.task_exited = true;
    shared.data_ready.notify_all();
}

async fn streaming_fill(
    stream: &mut RangeStream,
    body_cancel: &RangeCancel,
    remainder: &mut Option<bytes::Bytes>,
    request_end: u64,
    shared: &SharedState,
    cancel_handle: &ReaderCancelHandle,
    segment_index: usize,
    generation: u64,
    range_start: u64,
    range_end: u64,
    request_started_at: Instant,
    progress: &mut RangeProgress,
) -> Result<RangeCompletion, StreamingFillError> {
    let mut written: usize = 0;

    let cancel_token = cancel_handle.cancellation_token();

    loop {
        let poll_started = Instant::now();
        let chunk_result = tokio::select! {
            _ = cancel_token.cancelled() => {
                body_cancel.cancel();
                shared.data_ready.notify_all();
                return Ok(RangeCompletion::Cancelled);
            }
            result = async {
                match remainder.take() {
                    Some(bytes) => Some(Ok(bytes)),
                    None => stream.next().await,
                }
            } => result,
            _ = tokio::time::sleep(RANGE_BODY_TIMEOUT) => {
                progress.body_poll.record(poll_started.elapsed());
                body_cancel.cancel();
                return Err(StreamingFillError::Timeout);
            }
        };
        progress.body_poll.record(poll_started.elapsed());
        let Some(chunk_result) = chunk_result else {
            break;
        };
        let chunk = match chunk_result {
            Ok(chunk) => chunk,
            Err(e) if e.cancelled => {
                shared.data_ready.notify_all();
                return Ok(RangeCompletion::Cancelled);
            }
            Err(e) => {
                return Err(StreamingFillError::Chunk {
                    cause: e.cause,
                    message: format!("stream chunk error: {e}"),
                });
            }
        };
        let remaining = (range_end - range_start + 1) as usize - written;
        let mut chunk = chunk;
        if range_end != request_end && chunk.len() > remaining {
            *remainder = Some(chunk.split_off(remaining));
        }
        let chunk_len = chunk.len();

        if chunk_len == 0 {
            continue;
        }

        let arrived = Instant::now();
        progress
            .first_byte_ms
            .get_or_insert_with(|| arrived.duration_since(request_started_at).as_millis() as u64);
        progress.last_byte = Some(arrived);
        progress.received += chunk_len;
        progress.chunks += 1;

        // 写入 chunk 到段缓冲区（持锁期间同时检查 generation）
        {
            let mut mgr = shared.manager.lock().unwrap_or_else(|e| e.into_inner());
            progress.buffer_lock.record(arrived.elapsed());
            if mgr.cancel_reason.is_some() || mgr.generation != generation {
                body_cancel.cancel();
                shared.data_ready.notify_all();
                return Ok(RangeCompletion::Cancelled);
            }

            let seg = &mut mgr.segments[segment_index];

            if written as u64 + chunk_len as u64 > range_end - range_start + 1 || written + chunk_len > SEGMENT_SIZE {
                body_cancel.cancel();
                return Err(StreamingFillError::Chunk {
                    cause: PlaybackSourceCause::Transport,
                    message: "Range body exceeded the selected interval".into(),
                });
            }

            seg.data[written..written + chunk_len].copy_from_slice(&chunk);
            seg.valid = written + chunk_len;
            mgr.retain_header_bytes(range_start + written as u64, &chunk);
            written += chunk_len;
            progress.published = written;
        }

        shared.data_ready.notify_one();
        if range_end != request_end && written as u64 == range_end - range_start + 1 {
            break;
        }
    }

    let mut manager = shared.manager.lock().unwrap_or_else(|e| e.into_inner());
    if manager.generation != generation || manager.cancel_reason.is_some() {
        return Ok(RangeCompletion::Cancelled);
    }
    if written as u64 != range_end - range_start + 1 {
        return Err(StreamingFillError::Chunk {
            cause: PlaybackSourceCause::Transport,
            message: "Range body ended before the selected interval".into(),
        });
    }
    manager.segments[segment_index].state = SegmentState::Ready;
    shared.data_ready.notify_one();
    Ok(RangeCompletion::Complete)
}

enum StreamingFillError {
    Timeout,
    Chunk {
        message: String,
        cause: PlaybackSourceCause,
    },
}

impl StreamingFillError {
    fn cause(&self) -> PlaybackSourceCause {
        match self {
            Self::Timeout => PlaybackSourceCause::TransportTimeout,
            Self::Chunk { cause, .. } => *cause,
        }
    }

    fn into_segment_error(self) -> SegmentError {
        match self {
            Self::Timeout => SegmentError::timeout("Range body timeout"),
            Self::Chunk {
                message,
                cause: PlaybackSourceCause::TransportTimeout,
            } => SegmentError::timeout(message),
            Self::Chunk { message, .. } => SegmentError::other(message),
        }
    }
}

impl Display for StreamingFillError {
    fn fmt(&self, f: &mut Formatter<'_>) -> FmtResult {
        match self {
            Self::Timeout => f.write_str("Range body timeout"),
            Self::Chunk { message, .. } => f.write_str(message),
        }
    }
}
