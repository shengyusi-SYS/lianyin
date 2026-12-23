//! Expose one authorized finite source to GStreamer's HTTP input for this session.

use std::{
    net::Ipv4Addr,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use axum::{Router, body::Body, extract::State, response::Response, routing::get};
use futures_util::StreamExt;
use http::{HeaderMap, Method, StatusCode, header};
use lianyin_share::structs::{
    request::{PlaybackSourceCause as Cause, PlaybackSourceFailure as Failure, PlaybackSourceStage as Stage},
    resource::ResourceReadConstraint,
};
use tokio::net::TcpListener;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::{
    music_player::{
        file_range::{RangeCancel, RangeTarget, open_range},
        http_range_reader::SourceWorkerTasks,
        quality::{self, QualityEvent, RangeQuality},
        source_outcome::{external_failure_cause, failure_from_error},
    },
    resource_reader::parse_single_range,
};

const NO_PROGRESS_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct RangeOrigin {
    pub(super) uri: String,
    resource: Arc<Resource>,
    _shutdown: DropGuard,
}

struct Resource {
    target: parking_lot::Mutex<RangeTarget>,
    identity: ResourceReadConstraint,
    length: u64,
    stop: CancellationToken,
    reader_id: u64,
    generation: AtomicU64,
    sequential: parking_lot::Mutex<Sequential>,
    tasks: SourceWorkerTasks,
    runtime: tokio::runtime::Handle,
}

// Only a read continuing from the frontier, a second contiguous request or
// a full prefetch window proves progress. A disjoint tail alone is a probe,
// including on files smaller than a window.
struct Sequential {
    next: Option<u64>,
    candidate: Option<std::ops::Range<u64>>,
    cancel: CancellationToken,
}

impl Sequential {
    fn advance(&mut self, start: u64, after: u64) -> Option<std::ops::Range<u64>> {
        let next = self.next.unwrap_or(start);
        if after <= next {
            return None;
        }
        let mut resumed = start;
        if start > next {
            if let Some(previous) = &self.candidate
                && previous.end == start
            {
                resumed = previous.start;
            } else if after - start < crate::music_player::http_range_reader::SEGMENT_SIZE as u64 {
                self.candidate = Some(start..after);
                return None;
            }
        }
        self.candidate = None;
        self.next = Some(after);
        (next < resumed).then_some(next..resumed)
    }

    /// A small, single-request song may finish before a second window. Only
    /// normal decoder EOF confirms that final jump. A seek cancels the candidate.
    fn finish(&mut self) -> Option<std::ops::Range<u64>> {
        let next = self.next?;
        let last = self.candidate.take()?;
        (next < last.start).then_some(next..last.start)
    }
}

impl Resource {
    fn received(&self, target: &RangeTarget, generation: u64, start: u64, after: u64) {
        let RangeTarget::SharedPlayback(download) = target else {
            return;
        };
        if !download.reusable() {
            return;
        }
        let mut sequential = self.sequential.lock();
        if self.generation.load(Ordering::Relaxed) != generation {
            return;
        }
        let Some(gap) = sequential.advance(start, after) else {
            return;
        };
        self.fill_gap(download, sequential.cancel.clone(), gap);
    }

    fn fill_gap(
        &self,
        download: &Arc<crate::music_player::file_range::PlaybackFileDownload>,
        cancel: CancellationToken,
        gap: std::ops::Range<u64>,
    ) {
        let download = download.clone();
        self.tasks.register(self.runtime.spawn(async move {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {}
                _ = download.fill_skipped(gap, NO_PROGRESS_TIMEOUT) => {}
            }
        }));
    }
}

impl RangeOrigin {
    pub(super) async fn bind(
        target: RangeTarget,
        identity: ResourceReadConstraint,
        length: u64,
        tasks: &SourceWorkerTasks,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(length > 0, "empty remote audio");
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let address = listener.local_addr()?;
        let path = format!("/file/{}", uuid::Uuid::new_v4().simple());
        let stop = CancellationToken::new();
        let resource = Arc::new(Resource {
            target: parking_lot::Mutex::new(target),
            identity,
            length,
            stop: stop.clone(),
            reader_id: quality::new_reader_id(),
            generation: AtomicU64::new(1),
            sequential: parking_lot::Mutex::new(Sequential {
                next: Some(0),
                candidate: None,
                cancel: stop.child_token(),
            }),
            tasks: tasks.clone(),
            runtime: tokio::runtime::Handle::current(),
        });
        let router = Router::new().route(&path, get(serve)).with_state(resource.clone());
        let shutdown = stop.clone();
        tasks.register(tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router)
                .with_graceful_shutdown(shutdown.cancelled_owned())
                .await
            {
                tracing::debug!(%error, "file input loopback closed");
            }
        }));
        Ok(Self {
            uri: format!("http://{address}{path}"),
            resource,
            _shutdown: stop.drop_guard(),
        })
    }

    /// Clones of a selected source keep the exact same authorization. Two
    /// selections may share a cache writer without sharing that authorization.
    pub(super) fn serves_selection(&self, target: &RangeTarget) -> bool {
        matches!(
            (&*self.resource.target.lock(), target),
            (RangeTarget::SharedPlayback(current), RangeTarget::SharedPlayback(next)) if Arc::ptr_eq(current, next)
        )
    }

    pub(super) fn refresh(&self, target: &RangeTarget, identity: &ResourceReadConstraint, length: u64) -> bool {
        if self.resource.identity != *identity
            || self.resource.length != length
            || !target.version_pinned(identity, length)
        {
            return false;
        }
        *self.resource.target.lock() = target.clone();
        true
    }

    pub(super) fn reader_id(&self) -> u64 {
        self.resource.reader_id
    }

    pub(super) fn byte_len(&self) -> u64 {
        self.resource.length
    }

    pub(super) fn finish_decoding(&self) {
        let target = self.resource.target.lock();
        let RangeTarget::SharedPlayback(download) = &*target else {
            return;
        };
        let mut sequential = self.resource.sequential.lock();
        if let Some(gap) = sequential.finish() {
            self.resource.fill_gap(download, sequential.cancel.clone(), gap);
        }
    }

    pub(super) fn begin_seek(&self) {
        let mut sequential = self.resource.sequential.lock();
        self.resource.generation.fetch_add(1, Ordering::Relaxed);
        sequential.cancel.cancel();
        sequential.cancel = self.resource.stop.child_token();
        sequential.next = None;
        sequential.candidate = None;
    }
}

struct CancelRangeOnDrop(RangeCancel);

impl Drop for CancelRangeOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

struct RangeTrace(Option<RangeQuality>);

impl RangeTrace {
    fn facts(&mut self) -> &mut RangeQuality {
        self.0.as_mut().expect("range observation is active")
    }

    fn failed(&mut self, cause: Cause) {
        let facts = self.facts();
        facts.outcome = "failed";
        facts.cause = Some(cause);
    }
}

impl Drop for RangeTrace {
    fn drop(&mut self) {
        if let Some(facts) = self.0.take() {
            quality::record(QualityEvent::Range(facts), false);
        }
    }
}

async fn serve(
    State(source): State<Arc<Resource>>,
    method: Method,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let builder = Response::builder()
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_TYPE, "application/octet-stream");
    let range = match headers.get(header::RANGE) {
        Some(range) => match range
            .to_str()
            .ok()
            .and_then(|range| parse_single_range(range, source.length).ok())
        {
            Some(range) => Some(range),
            None => {
                return builder
                    .status(StatusCode::RANGE_NOT_SATISFIABLE)
                    .header(header::CONTENT_RANGE, format!("bytes */{}", source.length))
                    .body(Body::empty())
                    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR);
            }
        },
        None => None,
    };
    let (start, end) = range.unwrap_or((0, source.length - 1));
    let extent = format!("bytes {start}-{end}/{}", source.length);
    let builder = builder.header(header::CONTENT_LENGTH, end - start + 1);
    let builder = if range.is_some() {
        builder
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_RANGE, &extent)
    } else {
        builder
    };
    if method == Method::HEAD {
        return builder
            .body(Body::empty())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR);
    }

    let mut pending_guard = None;
    let mut extent_matches = false;
    let request_id = crate::audio_transfer::new_id();
    let mut trace = RangeTrace(Some(RangeQuality {
        reader_id: source.reader_id,
        generation: source.generation.load(Ordering::Relaxed),
        request_id: request_id.clone(),
        response_id: None,
        started_at: Instant::now(),
        bytes: start..=end,
        received: 0,
        published: 0,
        queued_ms: 0,
        headers_ms: None,
        first_byte_ms: None,
        longest_poll: Duration::ZERO,
        outcome: "cancelled",
        cause: None,
    }));
    let target = source.target.lock().clone();
    let request = open_range(
        &target,
        &source.identity,
        start..=end,
        &request_id,
        |cancel| {
            pending_guard = Some(CancelRangeOnDrop(cancel));
            !source.stop.is_cancelled()
        },
        |status, headers| {
            let facts = trace.facts();
            facts.headers_ms = Some(facts.started_at.elapsed().as_millis() as u64);
            facts.response_id = crate::audio_transfer::transfer_id(headers);
            extent_matches = status == StatusCode::PARTIAL_CONTENT
                && headers
                    .get(header::CONTENT_RANGE)
                    .is_some_and(|value| value == extent.as_str());
        },
    );
    let result = tokio::select! {
        biased;
        _ = source.stop.cancelled() => return Err(StatusCode::SERVICE_UNAVAILABLE),
        result = tokio::time::timeout(NO_PROGRESS_TIMEOUT, request) => result,
    };
    let (mut bytes, cancel) = match result {
        Ok(Ok(body)) => body,
        Ok(Err(error)) => {
            let cause = failure_from_error(&error)
                .map(|failure| failure.cause)
                .or_else(|| external_failure_cause(&error))
                .unwrap_or(Cause::Transport);
            trace.failed(cause);
            return Err(status_for_cause(cause));
        }
        Err(_) => {
            trace.failed(Cause::TransportTimeout);
            return Err(StatusCode::GATEWAY_TIMEOUT);
        }
    };
    if !extent_matches {
        trace.failed(Cause::SourceResolutionUnavailable);
        return Err(StatusCode::BAD_GATEWAY);
    }
    let stop = source.stop.clone();
    let scope = target.scope();
    let reader = async_stream::try_stream! {
        let _pending = pending_guard;
        let _body = CancelRangeOnDrop(cancel);
        loop {
            let polled_at = Instant::now();
            let chunk = tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                result = tokio::time::timeout(NO_PROGRESS_TIMEOUT, bytes.next()) => result,
            };
            let facts = trace.facts();
            facts.longest_poll = facts.longest_poll.max(polled_at.elapsed());
            let chunk = match chunk {
                Ok(Some(Ok(chunk))) => Ok(chunk),
                Ok(Some(Err(error))) if error.cancelled => break,
                Ok(Some(Err(error))) => Err(error.cause),
                Err(_) => Err(Cause::TransportTimeout),
                Ok(None) if facts.outcome == "complete" => break,
                Ok(None) => Err(Cause::Transport),
            }
            .map_err(|cause| {
                facts.outcome = "failed";
                facts.cause = Some(cause);
                Failure { stage: Stage::Read, scope, cause }
            })?;
            facts.first_byte_ms.get_or_insert_with(|| facts.started_at.elapsed().as_millis() as u64);
            facts.received += chunk.len();
            source.received(&target, facts.generation, start, start + facts.received as u64);
            facts.published += chunk.len();
            if facts.received as u64 == end - start + 1 {
                facts.outcome = "complete";
            }
            yield chunk;
        }
    };
    let reader = futures_util::TryStreamExt::map_err(reader, |error: Failure| error);
    builder
        .body(Body::from_stream(reader))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

fn status_for_cause(cause: Cause) -> StatusCode {
    match cause {
        Cause::HttpStatus(code) => StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_GATEWAY),
        Cause::SourceResolutionUnavailable => StatusCode::PRECONDITION_FAILED,
        Cause::Io(lianyin_share::structs::request::PlaybackSourceIo::PermissionDenied) => StatusCode::FORBIDDEN,
        Cause::Io(lianyin_share::structs::request::PlaybackSourceIo::NotFound) => StatusCode::NOT_FOUND,
        Cause::TransportTimeout => StatusCode::GATEWAY_TIMEOUT,
        _ => StatusCode::BAD_GATEWAY,
    }
}

#[cfg(test)]
#[test]
fn cache_range_decoder_probe_does_not_advance_or_bridge_a_user_seek() {
    let mut window = Sequential {
        next: Some(0),
        candidate: None,
        cancel: CancellationToken::new(),
    };
    assert_eq!(window.advance(0, 8192), None);
    assert_eq!(window.advance(4_000_000, 4_000_256), None);
    assert_eq!(window.advance(799_984, 800_000), None);
    assert_eq!(window.advance(8192, 16_384), None);
    assert_eq!(window.advance(65_536, 81_920), None);
    assert_eq!(window.advance(81_920, 90_000), Some(16_384..65_536));
    assert_eq!(window.advance(92_000, 96_000), None);
    assert_eq!(window.finish(), Some(90_000..92_000));
    window.next = None;
    assert_eq!(window.advance(3_000_000, 3_016_384), None);
}
