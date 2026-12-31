//! One shared network input keeps its subscribers and output format across reconnections.
mod hls;
mod pipeline;
mod playlist;
#[cfg(test)]
mod radio_test;

use std::sync::Arc;
use std::time::{Duration, Instant};

use lianyin_share::structs::request::{
    PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceOutcome, PlaybackSourceScope, PlaybackSourceStage,
};
use tokio::runtime::Handle;

use super::{
    buffered::{InputCancellation, InputFeedError},
    live::{LiveFeed, LiveFormat, LiveInput},
};
use crate::music_player::http_range_reader::SourceWorkerTasks;
use crate::music_player::quality::{self, NetworkInputQuality, QualityEvent};

const REOPEN_DELAYS: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];

// An unknown duration alone doesn't mean it's safe to skip to the live edge.
#[derive(PartialEq, Eq)]
enum Recovery {
    Disabled,
    OnError,
    Continuous,
}

pub(crate) fn open(source_id: uuid::Uuid, url: &str, tasks: &SourceWorkerTasks) -> LiveInput {
    let (feed, input) = LiveInput::pending();
    let cancellation = input.cancellation();
    let url = url.to_owned();
    tasks.register(tokio::task::spawn_blocking(move || {
        let stats = NetworkInputQuality::new(source_id);
        let live_stats = Arc::new(parking_lot::Mutex::new(stats.clone()));
        quality::track(&live_stats);
        let mut reader = NetworkReader {
            feed,
            cancellation,
            format: None,
            attempt: 0,
            recovery: Recovery::Disabled,
            stats,
            live_stats,
            reported_at: Instant::now(),
        };
        let outcome = match reader.run(&url) {
            _ if reader.cancellation.is_cancelled() => PlaybackSourceOutcome::Cancelled,
            Ok(()) => PlaybackSourceOutcome::Completed,
            Err(failure) => {
                tracing::debug!(?failure, "network audio input ended with an error");
                PlaybackSourceOutcome::Failed(failure)
            }
        };
        reader.stats.outcome = Some(outcome);
        quality::record(QualityEvent::NetworkInput(reader.stats), true);
        reader.feed.finish(outcome);
    }));
    input
}

struct NetworkReader {
    feed: LiveFeed,
    cancellation: InputCancellation,
    format: Option<LiveFormat>,
    recovery: Recovery,
    attempt: usize,
    stats: NetworkInputQuality,
    live_stats: Arc<parking_lot::Mutex<NetworkInputQuality>>,
    reported_at: Instant,
}

impl NetworkReader {
    fn run(&mut self, url: &str) -> Result<(), PlaybackSourceFailure> {
        let urls = Handle::current().block_on(async {
            tokio::select! {
                _ = self.cancellation.cancelled() => Ok(Vec::new()),
                urls = playlist::resolve(url) => urls,
            }
        })?;
        let mut urls = urls.into_iter();
        let Some(mut url) = urls.next() else { return Ok(()) };
        while !self.cancellation.is_cancelled() {
            let result = pipeline::read(url.as_str(), self).map_err(|error| {
                error
                    .downcast::<PlaybackSourceFailure>()
                    .unwrap_or_else(|_| preparation_failure(PlaybackSourceCause::Unsupported))
            });
            // Try the next playlist entry only until the first one starts playing.
            if self.format.is_none() {
                let Some(next) = urls.next() else { return result };
                self.recovery = Recovery::Disabled;
                self.feed.set_program(None);
                url = next;
                continue;
            }
            let Err(failure) = result else { return Ok(()) };
            let Some(delay) = self.reopen_delay(failure.cause) else {
                return Err(failure);
            };
            self.feed.set_program(None);
            self.attempt += 1;
            tracing::debug!(acquisition = %self.stats.acquisition, attempt = self.attempt, ?failure, "reopening live audio input");
            self.stats.reopen_attempts += 1;
            self.report(Instant::now());
            Handle::current().block_on(async {
                tokio::select! {
                    _ = self.cancellation.cancelled() => {},
                    _ = tokio::time::sleep(delay) => {},
                }
            });
        }
        Ok(())
    }

    fn reopen_delay(&self, cause: PlaybackSourceCause) -> Option<Duration> {
        if self.recovery == Recovery::Disabled {
            return None;
        }
        match cause {
            PlaybackSourceCause::HttpStatus(408 | 429 | 500..=599)
            | PlaybackSourceCause::Transport
            | PlaybackSourceCause::TransportConnection
            | PlaybackSourceCause::TransportTimeout => REOPEN_DELAYS.get(self.attempt).copied(),
            _ => None,
        }
    }

    fn start_segment(&mut self, format: LiveFormat) -> Result<LiveFormat, InputFeedError> {
        if let Some(output) = self.format {
            // A reopened connection or a format change starts a new interval on the same feed.
            Handle::current().block_on(self.feed.discontinuity())?;
            self.attempt = 0;
            return Ok(output);
        }
        self.feed.publish_format(format)?;
        self.format = Some(format);
        self.stats.delivered_format = Some(format.samples);
        Ok(format)
    }

    fn buffering(&mut self, percent: u8) {
        let previous = self.stats.buffering_percent.replace(percent);
        if previous.is_none_or(|old| (old == 100) != (percent == 100)) {
            self.report(Instant::now());
        }
    }

    fn report(&mut self, now: Instant) {
        *self.live_stats.lock() = self.stats.clone();
        quality::record(QualityEvent::NetworkInput(self.stats.clone()), false);
        self.reported_at = now;
    }
}

fn preparation_failure(cause: PlaybackSourceCause) -> PlaybackSourceFailure {
    PlaybackSourceFailure {
        stage: PlaybackSourceStage::Preparation,
        scope: PlaybackSourceScope::InputStream,
        cause,
    }
}

fn read_failure(cause: PlaybackSourceCause) -> PlaybackSourceFailure {
    PlaybackSourceFailure {
        stage: PlaybackSourceStage::Read,
        scope: PlaybackSourceScope::InputStream,
        cause,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::audio_input::{buffered::InputTime, format::MIX_FORMAT, timed::TimedPcm};
    use lianyin_share::structs::sync_types::SyncSampleFormat;

    #[test]
    fn gst_network_input_burst_keeps_reception_time_across_resampling_and_tail() {
        let mut converter = TimedPcm::new(SyncSampleFormat::new(44_100, 32, 2), MIX_FORMAT).unwrap();
        let received = InputTime::Network {
            earliest_us: 10_000,
            latest_us: 11_000,
        };
        let mut blocks = converter.convert(&vec![0.25; 4_410 * 2], received, false).unwrap();
        blocks.extend(converter.convert(&[], InputTime::Unobserved, true).unwrap());
        assert!(blocks.iter().all(|(_, time)| *time == received));
        assert_eq!(
            blocks.iter().map(|(samples, _)| samples.len() / 2).sum::<usize>(),
            4_800
        );
    }

    #[tokio::test]
    async fn t2_heavy_gst_network_input_stop_interrupts_pending_http_body() {
        use axum::{
            body::{Body, Bytes},
            http::header::CONTENT_TYPE,
            routing::get,
        };
        use std::{convert::Infallible, time::Duration};
        let address = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let url = format!("http://{}/radio", address.local_addr().unwrap());
        let requested = Arc::new(tokio::sync::Notify::new());
        let signal = requested.clone();
        let route = get(move || {
            let signal = signal.clone();
            async move {
                signal.notify_one();
                (
                    [(CONTENT_TYPE, "audio/mpeg")],
                    Body::from_stream(futures_util::stream::pending::<Result<Bytes, Infallible>>()),
                )
            }
        });
        let server = tokio::spawn(async move {
            axum::serve(address, axum::Router::new().route("/radio", route))
                .await
                .unwrap()
        });
        let tasks = SourceWorkerTasks::default();
        let source = open(uuid::Uuid::now_v7(), &url, &tasks);
        tokio::time::timeout(Duration::from_secs(3), requested.notified())
            .await
            .expect("HTTP request");
        drop(source);
        let stopped = tokio::time::timeout(Duration::from_secs(2), tasks.join(true)).await;
        server.abort();
        let _ = server.await;
        stopped.expect("stop interrupts the outstanding network read");
    }
}
