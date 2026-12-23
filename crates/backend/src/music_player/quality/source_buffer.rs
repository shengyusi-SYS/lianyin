//! Observed PCM delivery at one source consumer, before the renderer queue.

use std::sync::Arc;
use std::time::{Duration, Instant};

use lianyin_share::structs::request::PlaybackSourceOutcome;
use parking_lot::Mutex;
use uuid::Uuid;

use super::{LiveObservation, Observation, QualityEvent};
use crate::music_player::types::RendererOutputScope;

#[derive(Clone, Copy, Debug)]
pub(crate) enum SourceBufferIdentity {
    File { file_id: Uuid, reader_id: Option<u64> },
    Input { request_id: Uuid },
    Published { source_id: Uuid },
}

#[derive(Clone, Debug)]
pub(crate) struct SourceBufferSample {
    pub source: SourceBufferIdentity,
    /// A Zone input can consume a file which already has a reader observation.
    pub input_id: Option<Uuid>,
    pub acquisition: Uuid,
    pub output: Option<RendererOutputScope>,
    pub opened_at: Instant,
    pub first_block_at: Option<Instant>,
    pub last_block_at: Option<Instant>,
    pub rate_hz: u32,
    pub delivered_frames: u64,
    /// Confirmed playable frames at the last block delivery or empty read.
    /// The receiver may contain more blocks, including a discontinuity.
    pub ready_frames: usize,
    pub pending_since: Option<Instant>,
    pub stalls_after_first_block: u64,
    pub last_resumed_at: Option<Instant>,
    /// Time between a steady-state empty read and the next ready block.
    pub resumed_wait: Duration,
    pub longest_resumed_wait: Duration,
    pub outcome: Option<PlaybackSourceOutcome>,
    pub ended: bool,
}

impl LiveObservation for Mutex<SourceBufferSample> {
    fn at(&self, now: Instant) -> Arc<Observation> {
        Arc::new(Observation {
            at: now,
            event: QualityEvent::SourceBuffer(self.lock().clone()),
        })
    }
}

pub(crate) struct SourceBufferObservation {
    sample: Arc<Mutex<SourceBufferSample>>,
    last_recorded: Instant,
    pending: bool,
}

impl SourceBufferObservation {
    pub(crate) fn new(source: SourceBufferIdentity, rate_hz: u32) -> Self {
        let now = Instant::now();
        let sample = Arc::new(Mutex::new(SourceBufferSample {
            source,
            input_id: match source {
                SourceBufferIdentity::Input { request_id } => Some(request_id),
                _ => None,
            },
            acquisition: Uuid::now_v7(),
            output: None,
            opened_at: now,
            first_block_at: None,
            last_block_at: None,
            rate_hz,
            delivered_frames: 0,
            ready_frames: 0,
            pending_since: None,
            stalls_after_first_block: 0,
            last_resumed_at: None,
            resumed_wait: Duration::ZERO,
            longest_resumed_wait: Duration::ZERO,
            outcome: None,
            ended: false,
        }));
        super::track(&sample);
        Self {
            sample,
            last_recorded: now,
            pending: false,
        }
    }

    pub(crate) fn bind_output(&self, output: RendererOutputScope) {
        self.sample.lock().output = Some(output);
    }

    pub(crate) fn bind_input(&self, request_id: Uuid) {
        self.sample.lock().input_id = Some(request_id);
    }

    pub(crate) fn block(&mut self, frames: usize) {
        let now = Instant::now();
        let mut sample = self.sample.lock();
        let first = sample.first_block_at.is_none();
        sample.first_block_at.get_or_insert(now);
        sample.last_block_at = Some(now);
        sample.delivered_frames += frames as u64;
        sample.ready_frames = frames;
        if let Some(since) = sample.pending_since.take()
            && !first
        {
            sample.last_resumed_at = Some(now);
            let wait = now.saturating_duration_since(since);
            sample.resumed_wait += wait;
            sample.longest_resumed_wait = sample.longest_resumed_wait.max(wait);
        }
        if first || now.duration_since(self.last_recorded) >= Duration::from_secs(1) {
            let window = sample.clone();
            drop(sample);
            self.last_recorded = now;
            super::record(QualityEvent::SourceBuffer(window), false);
        }
        self.pending = false;
    }

    pub(crate) fn wait(&mut self) {
        if self.pending {
            return;
        }
        self.pending = true;
        let now = Instant::now();
        let mut sample = self.sample.lock();
        sample.pending_since = Some(now);
        sample.ready_frames = 0;
        if sample.first_block_at.is_some() {
            sample.stalls_after_first_block += 1;
        }
    }

    pub(crate) fn finish(&mut self, outcome: Option<PlaybackSourceOutcome>) {
        let mut sample = self.sample.lock();
        if sample.ended {
            return;
        }
        sample.pending_since = None;
        sample.ready_frames = 0;
        sample.outcome = outcome;
        sample.ended = true;
        let window = sample.clone();
        drop(sample);
        super::record(QualityEvent::SourceBuffer(window), true);
    }

    pub(crate) fn suspend(&mut self) {
        if self.pending {
            self.pending = false;
            self.sample.lock().pending_since = None;
        }
    }
}

impl Drop for SourceBufferObservation {
    fn drop(&mut self) {
        self.finish(None);
    }
}
