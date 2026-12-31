//! Export selected fields from the existing background samples.

#[cfg(not(feature = "local-preview"))]
use super::{HISTORY, Observation};
use super::{QualityEvent, RangeQuality, mixing::MixSite, source_buffer::SourceBufferIdentity};
use parking_lot::Mutex;
#[cfg(not(feature = "local-preview"))]
use std::sync::Arc;
use std::{
    collections::VecDeque,
    sync::LazyLock,
    time::{Duration, Instant},
};

const TARGET: &str = "lianyin::sync_diagnostics::pipeline";
const READER_LIMIT: usize = 64;
type ReaderWindows = VecDeque<((u64, bool), Instant)>;
static RANGE_WINDOWS: LazyLock<Mutex<ReaderWindows>> =
    LazyLock::new(|| Mutex::new(VecDeque::with_capacity(READER_LIMIT)));

fn take_reader_window(windows: &mut ReaderWindows, key: (u64, bool), now: Instant) -> bool {
    if let Some(index) = windows.iter().position(|(reader, _)| *reader == key) {
        if now.saturating_duration_since(windows[index].1) < Duration::from_secs(1) {
            return false;
        }
        windows.remove(index);
    } else if windows.len() == READER_LIMIT {
        windows.pop_front();
    }
    windows.push_back((key, now));
    true
}

#[cfg(not(feature = "local-preview"))]
fn range_connection(range: &RangeQuality, recent: &VecDeque<Arc<Observation>>) -> Option<u64> {
    recent.iter().rev().find_map(|observation| {
        match &observation.event {
            QualityEvent::RequestBound(binding) if binding.id == range.request_id => binding.observed,
            QualityEvent::Transfer(transfer)
                if transfer.transfer_id == range.request_id
                    || range.response_id.as_ref() == Some(&transfer.transfer_id)
                    || transfer.upstream_transfer_id.as_ref() == Some(&range.request_id) =>
            {
                transfer.connection
            }
            _ => None,
        }
        .map(|connection| connection.observation_id)
    })
}

fn range_sample(range: &RangeQuality) {
    let Some(mut windows) = RANGE_WINDOWS.try_lock() else {
        return;
    };
    if !take_reader_window(&mut windows, (range.reader_id, range.cause.is_some()), Instant::now()) {
        return;
    }
    drop(windows);
    #[cfg(feature = "local-preview")]
    let connection: Option<u64> = None;
    #[cfg(not(feature = "local-preview"))]
    let connection = HISTORY
        .try_lock()
        .and_then(|history| range_connection(range, &history.recent));
    tracing::trace!(
        target: TARGET,
        event = "audio_file_range",
        range.reader_id,
        range.generation,
        request = %range.request_id,
        response = ?range.response_id,
        ?connection,
        range.received,
        range.published,
        range.queued_ms,
        ?range.headers_ms,
        ?range.first_byte_ms,
        ?range.longest_poll,
        range.outcome,
        ?range.cause,
    );
}

#[cfg(not(feature = "local-preview"))]
#[derive(Default)]
struct ConnectionSpan {
    last_path: Option<&'static str>,
    last_age: Option<Duration>,
    max_rtt: Option<Duration>,
    lost_packets: Option<u64>,
    observed: Duration,
}

#[cfg(not(feature = "local-preview"))]
fn connection_span(
    connection: Option<crate::audio_transfer::ConnectionKey>,
    started: Instant,
    finished: Instant,
) -> ConnectionSpan {
    let mut span = ConnectionSpan::default();
    if let Some(key) = connection
        && let Some(history) = HISTORY.try_lock()
    {
        for row in history.recent.iter().rev() {
            let QualityEvent::Connection(window) = &row.event else {
                continue;
            };
            if window.connection != key || row.at > finished {
                continue;
            }
            // A short incident may fit between two samples. Report the age of
            // the previous path, but only count fully covered traffic deltas.
            if span.last_age.is_none() {
                span.last_age = Some(finished.duration_since(row.at));
                span.last_path = window.selected_path.map(|path| path.kind);
            }
            if row.at < started {
                break;
            }
            span.max_rtt = span.max_rtt.max(window.selected_path.and_then(|path| path.rtt));
            if let Some(start) = window.since.filter(|start| *start >= started)
                && let Some(traffic) = window.traffic
            {
                span.observed += row.at.saturating_duration_since(start);
                *span.lost_packets.get_or_insert(0) += traffic.lost_packets;
            }
        }
    }
    span
}

#[cfg(not(feature = "local-preview"))]
fn delivery_window(transfer: &crate::audio_transfer::TransferObservation) {
    let Some(block) = transfer.handoff else { return };
    let lead_us = block.zone_us.map(|now| block.media_us.saturating_sub(now));
    // Reporting threshold only. The callback owns every playout decision.
    let interval = block.interval();
    let delayed = lead_us.is_some_and(|lead| lead < 0) || interval >= Duration::from_millis(100);
    if !delayed && !tracing::enabled!(target: TARGET, tracing::Level::TRACE) {
        return;
    }
    let span = connection_span(transfer.connection, block.at - interval, block.at);
    macro_rules! report {
        ($level:ident) => {
            tracing::$level!(
                target: TARGET,
                event = "audio_delivery_window",
                request = %transfer.transfer_id,
                ?transfer.side,
                connection = transfer.connection.map(|key| key.observation_id),
                path = span.last_path,
                path_age = ?span.last_age,
                connection_rtt = ?span.max_rtt,
                connection_lost_packets = span.lost_packets,
                connection_observed = ?span.observed,
                block.media_us,
                ?lead_us,
                ?block.since_previous,
                ?block.submit,
                transfer.max_source_wait_ms,
                transfer.max_consumer_gap_ms,
                transfer.body_bytes,
                transfer.outcome,
            )
        };
    }
    if delayed {
        report!(debug);
    } else {
        report!(trace);
    }
}

#[cfg(not(feature = "local-preview"))]
pub(crate) fn overlay_reply(
    input: uuid::Uuid,
    started: Instant,
    binding: &crate::audio_transfer::RequestBinding,
    success: bool,
) {
    if !tracing::enabled!(target: TARGET, tracing::Level::DEBUG) {
        return;
    }
    // H3 can accept the entire clip before it crosses the network. Observe
    // the sender's connection through the reply, including that final wait.
    let finished = Instant::now();
    let connection = binding.connection();
    let span = connection_span(connection, started, finished);
    tracing::debug!(
        target: TARGET,
        event = "audio_overlay_reply",
        %input,
        success,
        elapsed_ms = finished.duration_since(started).as_millis() as u64,
        connection = connection.map(|key| key.observation_id),
        last_path = span.last_path,
        path_sample_age_ms = span.last_age.map(|age| age.as_millis() as u64),
        max_rtt = ?span.max_rtt,
        connection_observed_ms = span.observed.as_millis() as u64,
        connection_lost_packets = span.lost_packets,
    );
}

pub(super) fn event(sample: &QualityEvent) {
    if !tracing::enabled!(target: TARGET, tracing::Level::DEBUG) {
        return;
    }
    match sample {
        QualityEvent::OutputBound {
            execution_id,
            binding,
            stream,
            actual_supply,
            mapping,
            ..
        } => tracing::debug!(
            target: TARGET,
            event = "audio_binding",
            %execution_id,
            attempt = %binding.attempt_id,
            stream = %stream.stream_id,
            stream.generation,
            rate_hz = mapping.transport_sample_rate_hz,
            origin_us = mapping.timeline_origin_zone_us,
            ?actual_supply,
        ),
        QualityEvent::RemoteAttachment { binding, stream, .. } => tracing::debug!(
            target: TARGET,
            event = "audio_remote_input",
            attempt = %binding.attempt_id,
            stream = %stream.stream_id,
            stream.generation,
        ),
        #[cfg(not(feature = "local-preview"))]
        QualityEvent::RequestBound(binding) if binding.stream.is_some() => tracing::debug!(
            target: TARGET,
            event = "audio_stream_connection",
            request = %binding.id,
            stream = ?binding.stream.map(|stream| stream.stream_id),
            generation = ?binding.stream.map(|stream| stream.generation),
            epoch = ?binding.stream.map(|stream| stream.participant_epoch),
            connection = ?binding.observed.map(|connection| connection.observation_id),
            ?binding.side,
        ),
        QualityEvent::InputBoundary {
            execution,
            event,
            scheduled_zone_us,
        } => tracing::debug!(
            target: TARGET,
            event = "audio_mix_boundary",
            execution_id = %execution,
            scheduled_zone_us,
            boundary = ?event,
        ),
        QualityEvent::SourceBuffer(source) if source.ended && source.input_id.is_some() => tracing::debug!(
            target: TARGET,
            event = "audio_input_supply",
            input = ?source.input_id,
            acquisition = %source.acquisition,
            source.rate_hz,
            source.delivered_frames,
            first_block_ms = source.first_block_at.map(|first| first.duration_since(source.opened_at).as_millis() as u64),
            delivery_ms = source.first_block_at.zip(source.last_block_at).map(|(first, last)| last.duration_since(first).as_millis() as u64),
            source.stalls_after_first_block,
            ?source.resumed_wait,
            ?source.longest_resumed_wait,
            ?source.outcome,
        ),
        #[cfg(not(feature = "local-preview"))]
        QualityEvent::Transfer(transfer)
            if transfer.source == crate::audio_transfer::ZONE_OVERLAY && transfer.outcome != "active" =>
        {
            tracing::debug!(
                target: TARGET,
                event = "audio_overlay_transfer",
                input = %transfer.transfer_id,
                ?transfer.side,
                connection = transfer.connection.map(|connection| connection.observation_id),
                transfer.body_bytes,
                transfer.first_poll_ms,
                transfer.first_byte_ms,
                transfer.elapsed_ms,
                transfer.source_wait_ms,
                transfer.max_source_wait_ms,
                transfer.max_consumer_gap_ms,
                transfer.outcome,
            )
        }
        #[cfg(not(feature = "local-preview"))]
        QualityEvent::Transfer(transfer) if transfer.handoff.is_some() => delivery_window(transfer),
        _ if !tracing::enabled!(target: TARGET, tracing::Level::TRACE) => {}
        QualityEvent::FileOutput { binding, reader_id, .. } => tracing::trace!(
            target: TARGET,
            event = "audio_file_input",
            attempt = %binding.attempt_id,
            ?reader_id,
        ),
        QualityEvent::Reader {
            reader_id,
            sample,
            ended,
        } => tracing::trace!(
            target: TARGET,
            event = "audio_file_reader",
            reader_id,
            sample.reader_generation,
            sample.buffered_bytes_ahead,
            sample.waiting,
            sample.read_wait_count,
            sample.read_wait_total_ms,
            sample.read_wait_max_ms,
            error = ?sample.last_error_kind,
            ended,
        ),
        QualityEvent::Range(range) => range_sample(range),

        #[cfg(not(feature = "local-preview"))]
        QualityEvent::Transfer(transfer) if transfer.range.is_none() => tracing::trace!(
            target: TARGET,
            event = "audio_stream_transfer",
            transfer = %transfer.transfer_id,
            request = ?transfer.upstream_transfer_id,
            connection = ?transfer.connection.map(|connection| connection.observation_id),
            ?transfer.side,
            transfer.body_bytes,
            transfer.elapsed_ms,
            transfer.source_wait_ms,
            transfer.max_source_wait_ms,
            transfer.max_consumer_gap_ms,
            transfer.outcome,
        ),
        QualityEvent::SourceBuffer(sample) => {
            let (kind, reader_id) = match sample.source {
                SourceBufferIdentity::File { reader_id, .. } => ("file", reader_id),
                SourceBufferIdentity::Input { .. } => ("input", None),
                SourceBufferIdentity::Published { .. } => ("published", None),
            };
            tracing::trace!(
                target: TARGET,
                event = "audio_source_buffer",
                kind,
                ?reader_id,
                input = ?sample.input_id,
                attempt = ?sample.output.as_ref().map(|binding| binding.attempt_id),
                acquisition = %sample.acquisition,
                sample.rate_hz,
                sample.delivered_frames,
                sample.ready_frames,
                sample.stalls_after_first_block,
                ?sample.resumed_wait,
                ?sample.outcome,
                sample.ended,
            );
        }
        QualityEvent::Mix {
            site,
            processed_samples,
            attenuated_samples,
            ended,
        } => {
            let (execution, attempt) = match site {
                MixSite::Producer(scope) => (Some(scope.execution_id), None),
                MixSite::Output { binding, .. } => (None, Some(binding.attempt_id)),
            };
            tracing::trace!(
                target: TARGET,
                event = "audio_mix",
                ?execution,
                ?attempt,
                processed_samples,
                attenuated_samples,
                ended,
            );
        }
        QualityEvent::NetworkInput(input) => tracing::trace!(
            target: TARGET,
            event = "audio_live_input",
            acquisition = %input.acquisition,
            ?input.hls,
            ?input.decoded_format,
            ?input.buffering_percent,
            input.reopen_attempts,
            input.buffers,
            input.discontinuities,
            ?input.max_decoded_gap,
            ?input.outcome,
        ),
        #[cfg(not(feature = "local-preview"))]
        QualityEvent::Connection(window) => tracing::trace!(
            target: TARGET,
            event = "audio_network",
            connection = window.connection.observation_id,
            ?window.change,
            previous_path = ?window.selection_at_start.map(|path| path.kind),
            path = ?window.selected_path.map(|path| path.kind),
            rtt = ?window.selected_path.and_then(|path| path.rtt),
            ?window.traffic,
        ),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(not(feature = "local-preview"))]
    use crate::audio_transfer::{ConnectionKey, MediaBinding, MediaRequest, RequestSide, new_id};

    #[test]
    fn range_trace_budget_keeps_readers_and_failures_independent() {
        let mut windows = VecDeque::new();
        let now = Instant::now();
        let recent = now + Duration::from_millis(20);
        assert!(take_reader_window(&mut windows, (81, false), now));
        assert!(!take_reader_window(&mut windows, (81, false), recent));
        assert!(take_reader_window(&mut windows, (81, true), recent));
        assert!(take_reader_window(&mut windows, (82, false), recent));
        assert!(take_reader_window(
            &mut windows,
            (81, false),
            now + Duration::from_secs(1)
        ));
    }

    #[cfg(not(feature = "local-preview"))]
    #[test]
    fn range_samples_join_each_request_to_its_connection() {
        let now = Instant::now();
        let peer = iroh::SecretKey::from_bytes(&[77; 32]).public();
        let requests = [(new_id(), 27), (new_id(), 45)];
        let recent = requests
            .iter()
            .map(|(id, observation_id)| {
                Arc::new(Observation {
                    at: now,
                    event: QualityEvent::RequestBound(MediaBinding {
                        id: id.clone(),
                        media: MediaRequest::LibraryFile(None),
                        stream: None,
                        side: RequestSide::Client,
                        peer,
                        connection_id: 10,
                        entry_id: None,
                        observed: Some(ConnectionKey {
                            peer,
                            connection_id: 10,
                            observation_id: *observation_id,
                        }),
                    }),
                })
            })
            .collect();
        for (reader_id, (request_id, observation_id)) in requests.into_iter().enumerate() {
            let range = RangeQuality {
                reader_id: reader_id as u64,
                generation: 1,
                request_id,
                response_id: None,
                started_at: now,
                bytes: 0..=31,
                received: 32,
                published: 32,
                queued_ms: 0,
                headers_ms: Some(1),
                first_byte_ms: Some(2),
                longest_poll: Duration::from_millis(1),
                outcome: "complete",
                cause: None,
            };
            assert_eq!(range_connection(&range, &recent), Some(observation_id));
        }
    }
}
