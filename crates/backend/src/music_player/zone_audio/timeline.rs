//! Maps output presentation back to each input, including gaps between inputs.

use lianyin_share::structs::sync_types::PcmSourceTime;
use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use uuid::Uuid;

use super::{InputSpan, latency::ProducerTiming};
use crate::music_player::audio_input::timed::{InputTime, SourceClock};
use crate::music_player::types::ExecutionLivenessGrant;

struct OutputChunk {
    start_us: i64,
    submitted_us: i64,
    frame: u64,
    frames: u64,
}

struct PositionSpan {
    id: Uuid,
    frame: u64,
    input_frame: u64,
    frames: u64,
}

/// One presentation observation shared by all input lanes of this mix.
#[derive(Clone, Copy)]
pub(crate) struct PresentationCursor {
    frame: u64,
    buffering: bool,
}

/// Producer appends before sending PCM. Zone reads/prunes at confirmed output
/// boundaries, retaining this owner until the old execution has retired.
pub(crate) struct InputTimeline {
    rate: u32,
    pub(crate) timing: ProducerTiming,
    /// A finite mix has no ready input. Previously scheduled audio can still be playing.
    pub(crate) file_pending: bool,
    pub(crate) prepared_origins: Vec<(InputTime, SourceClock)>,
    /// Submitted overlay EOF remains recoverable until every healthy output reaches it.
    pub(crate) overlay_end: Option<(Uuid, u64)>,
    // Existing producers record absolute time (origin zero). During prefix
    // preparation timestamps are relative and have no presentation boundary.
    presentation_origin_us: Option<i64>,
    produced_frames: u64,
    chunks: VecDeque<OutputChunk>,
    spans: VecDeque<PositionSpan>,
    origins: VecDeque<InputSpan>,
    checkpoints: HashMap<Uuid, u64>,
}

impl InputTimeline {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            rate,
            timing: ProducerTiming::default(),
            file_pending: false,
            prepared_origins: Vec::new(),
            overlay_end: None,
            presentation_origin_us: Some(0),
            produced_frames: 0,
            chunks: VecDeque::new(),
            spans: VecDeque::new(),
            origins: VecDeque::new(),
            checkpoints: HashMap::new(),
        }
    }

    pub(crate) fn set_presentation_origin(&mut self, origin_us: Option<i64>) {
        self.presentation_origin_us = origin_us;
    }

    /// File overlays leave real gaps in the background execution timeline.
    pub(crate) fn advance_to_frame(&mut self, frame: u64) {
        self.produced_frames = self.produced_frames.max(frame);
    }

    pub(crate) fn record_inputs(&mut self, spans: impl IntoIterator<Item = InputSpan>) {
        for span in spans {
            let previous = self.spans.iter_mut().rev().take(2).find(|previous| {
                previous.id == span.id
                    && previous.frame + previous.frames == span.frame
                    && previous.input_frame + previous.frames == span.input_frame
            });
            if let Some(previous) = previous {
                previous.frames += span.frames;
            } else {
                self.spans.push_back(PositionSpan {
                    id: span.id,
                    frame: span.frame,
                    input_frame: span.input_frame,
                    frames: span.frames,
                });
            }
            self.origins.push_back(span);
        }
    }

    pub(crate) fn record_chunk(&mut self, start_us: i64, frames: u64, submitted_us: i64) {
        self.file_pending = false;
        self.prepared_origins.clear();
        self.chunks.push_back(OutputChunk {
            start_us,
            submitted_us,
            frame: self.produced_frames,
            frames,
        });
        self.produced_frames += frames;
        let floor = self.feedback_history_floor();
        while self
            .origins
            .front()
            .is_some_and(|span| span.frame + span.frames <= floor)
        {
            self.origins.pop_front();
        }
    }

    /// End of the last background contribution in the just scheduled interval.
    /// Encoder lookahead can split an input block across two publications.
    pub(crate) fn last_chunk_input_end_us(&self, id: Uuid, end_us: i64) -> Option<i64> {
        let chunk = self.chunks.back()?;
        let end = chunk.frame + chunk.frames;
        let span = self
            .spans
            .iter()
            .rev()
            .find(|span| span.id == id && span.frame < end && span.frame + span.frames > chunk.frame)?;
        let frames = (span.frame + span.frames).min(end) - chunk.frame;
        if frames == chunk.frames {
            // The last Opus fragment has its own rounded timestamp.
            return Some(end_us);
        }
        Some(
            chunk
                .start_us
                .saturating_add((frames * 1_000_000 / u64::from(self.rate)) as i64),
        )
    }

    /// Split only where a contributing input changes. Each output can then
    /// evaluate the same source times against its own hardware callback.
    pub(crate) fn chunk_source_times(
        &self,
        first: u64,
        frames: usize,
        submitted_us: i64,
    ) -> Vec<(Range<usize>, Option<PcmSourceTime>)> {
        if !self.timing.carry_source_time {
            return Vec::new();
        }
        let end = first + frames as u64;
        let spans: Vec<_> = self
            .origins
            .iter()
            .filter(|span| span.frame < end && first < span.frame + span.frames)
            .collect();
        let mut boundaries = vec![first, end];
        for span in &spans {
            boundaries.push(span.frame.max(first));
            boundaries.push((span.frame + span.frames).min(end));
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        boundaries
            .windows(2)
            .map(|pair| {
                let offset = pair[0] - first;
                let paced_us = submitted_us.saturating_add((offset * 1_000_000 / u64::from(self.rate)) as i64);
                let time = self.source_time_at(pair[0], paced_us, spans.iter().copied());
                (offset as usize..(pair[1] - first) as usize, time)
            })
            .collect()
    }

    // A live output can report a frame until its existing execution lease expires.
    fn feedback_history_floor(&self) -> u64 {
        self.produced_frames
            .saturating_sub(ExecutionLivenessGrant::TTL_MS * u64::from(self.rate) / 1000)
    }

    pub(crate) fn prepared_age_ms(&self, now_us: i64) -> Option<u64> {
        if self.presentation_origin_us.is_none()
            && let Some(chunk) = self.chunks.front()
        {
            let (linear, fixed) = self
                .source_time_at(chunk.frame, chunk.submitted_us, self.origins.iter())?
                .origins();
            let first = linear.into_iter().chain(fixed).min()?;
            return Some(now_us.saturating_sub(first).max(0) as u64 / 1_000);
        }
        let mut first: Option<i64> = None;
        for (time, clock) in &self.prepared_origins {
            let origin = clock.earliest_us(*time, now_us)?;
            first = Some(first.map_or(origin, |previous| previous.min(origin)));
        }
        first.map(|time| now_us.saturating_sub(time).max(0) as u64 / 1_000)
    }

    pub(crate) fn presentation_at(&self, boundary_us: i64) -> PresentationCursor {
        let (frame, buffering) = self
            .presentation_origin_us
            .map_or((0, false), |origin| self.cursor_at(boundary_us, origin));
        PresentationCursor { frame, buffering }
    }

    // A mix can contain only overlay or padding. Use the submitted source
    // spans, retained across cursor pruning until output feedback arrives.
    pub(crate) fn presented_input(&self, id: Uuid, origin_us: i64, start_us: i64, end_us: i64) -> bool {
        let origin = self.presentation_origin_us.unwrap_or(origin_us);
        let start = self.frame_at(start_us, origin);
        let end = self.frame_at(end_us, origin);
        start < end
            && self
                .origins
                .iter()
                .rev()
                .any(|span| span.id == id && span.frames > 0 && span.frame < end && span.frame + span.frames > start)
    }

    fn frame_at(&self, boundary_us: i64, origin_us: i64) -> u64 {
        self.cursor_at(boundary_us, origin_us).0
    }

    fn cursor_at(&self, boundary_us: i64, origin_us: i64) -> (u64, bool) {
        let boundary_us = boundary_us.saturating_sub(origin_us);
        let Some(chunk) = self.chunks.iter().rev().find(|chunk| chunk.start_us <= boundary_us) else {
            return (0, false);
        };
        // Chunk timestamps and their durations are rounded independently by the
        // existing PCM contract. Invert that rounding, rather than flooring a
        // second time and losing the final frame at rates such as 44,117 Hz.
        let offset = self.frame_offset(chunk, boundary_us).min(chunk.frames);
        let frame = chunk.frame + offset;
        // A future interval may already be scheduled. Do not turn the
        // sub-microsecond rounding of continuous chunks into a visible wait.
        let between = frame < self.produced_frames
            && offset == chunk.frames
            && boundary_us
                > chunk
                    .start_us
                    .saturating_add((chunk.frames * 1_000_000 / u64::from(self.rate)) as i64);
        (frame, between || (self.file_pending && frame == self.produced_frames))
    }

    fn frame_offset(&self, chunk: &OutputChunk, media_us: i64) -> u64 {
        let elapsed = media_us.saturating_sub(chunk.start_us) as u128;
        ((elapsed + 1) * u128::from(self.rate))
            .div_ceil(1_000_000)
            .saturating_sub(1) as u64
    }

    /// Oldest contributing source at this presented media frame. Every active lane must have an origin.
    pub(crate) fn earliest_source_us(&self, media_us: i64) -> Option<i64> {
        let media_us = media_us.saturating_sub(self.presentation_origin_us?);
        let chunk = self.chunks.iter().rev().find(|chunk| chunk.start_us <= media_us)?;
        let offset = self.frame_offset(chunk, media_us);
        if offset >= chunk.frames {
            return None;
        }
        let frame = chunk.frame + offset;
        let paced_us = chunk
            .submitted_us
            .saturating_add((offset * 1_000_000 / u64::from(self.rate)) as i64);
        let (linear, fixed) = self.source_time_at(frame, paced_us, self.origins.iter())?.origins();
        linear.into_iter().chain(fixed).min()
    }

    fn source_time_at<'a>(
        &self,
        frame: u64,
        paced_us: i64,
        spans: impl Iterator<Item = &'a InputSpan>,
    ) -> Option<PcmSourceTime> {
        let mut linear: Option<i64> = None;
        let mut fixed: Option<i64> = None;
        for span in spans.filter(|span| span.frame <= frame && frame < span.frame + span.frames) {
            let time = span.time.advanced((frame - span.frame) as usize, self.rate);
            let origin = span.clock.earliest_us(time, paced_us)?;
            let oldest = if matches!(time, InputTime::Network { .. }) {
                &mut fixed
            } else {
                &mut linear
            };
            *oldest = Some(oldest.map_or(origin, |previous| previous.min(origin)));
        }
        PcmSourceTime::from_origins(linear, fixed)
    }

    fn input_cursor(&self, id: Uuid, at: PresentationCursor) -> (u64, bool) {
        (self.input_position_at(id, at.frame), at.buffering)
    }

    pub(crate) fn cursor_ms(&self, id: Uuid, base_ms: u64, at: PresentationCursor) -> (u64, bool) {
        let (frames, buffering) = self.input_cursor(id, at);
        (base_ms.saturating_add(frames * 1000 / u64::from(self.rate)), buffering)
    }

    pub(crate) fn overlay_presented(&self, id: Uuid, at: PresentationCursor) -> bool {
        self.overlay_end
            .is_some_and(|(ended, frames)| ended == id && self.input_position_at(id, at.frame) >= frames)
    }

    pub(crate) fn submitted_input_frames(&self, id: Uuid) -> u64 {
        // Input EOF is settled on submission to the encoder, including any
        // retained codec tail. Presentation still uses only published frames.
        self.presentation_origin_us
            .map_or(0, |_| self.input_position_at(id, u64::MAX))
    }

    /// A RAW overlay can resume later on the output timeline while its input
    /// cursor stays contiguous. Use the submitted span and the actual PCM chunk.
    pub(crate) fn scheduled_input_boundary_us(&self, event: &super::InputEvent) -> Option<i64> {
        use super::InputEvent;
        let (id, sample, end) = match event {
            InputEvent::Started { id, .. } => (*id, 0, false),
            InputEvent::Finished { id, input_frames, .. } => (*id, input_frames.checked_sub(1)?, true),
            InputEvent::Interrupted { .. } => return None,
        };
        let span = self
            .origins
            .iter()
            .rev()
            .find(|span| span.id == id && (span.input_frame..span.input_frame + span.frames).contains(&sample))?;
        let frame = span.frame + (sample - span.input_frame);
        let chunk = self
            .chunks
            .iter()
            .rev()
            .find(|chunk| (chunk.frame..chunk.frame + chunk.frames).contains(&frame))?;
        let offset = frame - chunk.frame + u64::from(end);
        let time = self.presentation_origin_us?.saturating_add(chunk.start_us);
        Some(time.saturating_add((offset * 1_000_000 / u64::from(self.rate)) as i64))
    }

    fn input_position_at(&self, id: Uuid, frame: u64) -> u64 {
        self.spans
            .iter()
            .filter(|span| span.id == id && span.frame <= frame)
            .map(|span| span.input_frame + (frame - span.frame).min(span.frames))
            .max()
            .unwrap_or_else(|| self.checkpoints.get(&id).copied().unwrap_or(0))
    }

    pub(crate) fn retain_from(&mut self, confirmed: PresentationCursor) {
        let frame = confirmed.frame;
        let checkpoints = &mut self.checkpoints;
        self.spans.retain_mut(|span| {
            let consumed = frame.saturating_sub(span.frame).min(span.frames);
            if consumed > 0 {
                checkpoints
                    .entry(span.id)
                    .and_modify(|position| *position = (*position).max(span.input_frame + consumed))
                    .or_insert(span.input_frame + consumed);
                span.frame += consumed;
                span.input_frame += consumed;
                span.frames -= consumed;
            }
            span.frames > 0
        });
        let retire_before = frame.min(self.feedback_history_floor());
        while self.chunks.len() > 1 && self.chunks.get(1).is_some_and(|chunk| chunk.frame <= retire_before) {
            self.chunks.pop_front();
        }
    }

    /// Ended/replaced lanes no longer own a resumable cursor. Their submitted
    /// PCM belongs to the output chain and does not depend on this mapping.
    pub(crate) fn retain_inputs(&mut self, active: impl Fn(Uuid) -> bool) {
        self.spans.retain(|span| active(span.id));
        self.checkpoints.retain(|id, _| active(*id));
    }

    #[cfg(test)]
    pub(crate) fn position_frames(&self, id: Uuid, boundary_us: i64) -> u64 {
        self.input_position_at(id, self.presentation_at(boundary_us).frame)
    }

    #[cfg(test)]
    pub(crate) fn forget(&mut self, id: Uuid) {
        self.spans.retain(|span| span.id != id);
        self.checkpoints.remove(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music_player::audio_input::{buffered::InputTime, timed::SourceClock};

    #[test]
    fn repeated_file_waits_keep_the_pause_cursor_on_the_last_presentable_frame() {
        let mut timeline = InputTimeline::new(48_000);
        let id = Uuid::from_u128(1);
        timeline.record_inputs([InputSpan {
            id,
            frame: 0,
            input_frame: 0,
            frames: 3 * 960,
            time: InputTime::Paced,
            clock: SourceClock::Local,
        }]);
        let mut start = 1_000_000;
        timeline.record_chunk(start, 960, 900_000);
        for consumed in [960, 1_920] {
            timeline.file_pending = true;
            let end = start + 20_000;
            assert_eq!(
                timeline.input_cursor(id, timeline.presentation_at(end - 10_000)),
                (consumed - 480, false)
            );
            let now = end + 8_000_000;
            assert_eq!(
                timeline.input_cursor(id, timeline.presentation_at(now)),
                (consumed, true)
            );
            timeline.retain_from(timeline.presentation_at(end));
            start = end + timeline.timing.file_resume_delay_us(end, now);
            timeline.record_chunk(start, 960, now);
            // The next interval is already sent. A pause still belongs to the gap.
            assert_eq!(
                timeline.input_cursor(id, timeline.presentation_at(now)),
                (consumed, true)
            );
            assert_eq!(
                timeline.input_cursor(id, timeline.presentation_at(start)),
                (consumed, false)
            );
        }
        assert_eq!(
            timeline.input_cursor(id, timeline.presentation_at(start + 20_000)),
            (2_880, false)
        );
    }

    #[test]
    fn sparse_file_overlay_positions_exclude_idle_background_frames() {
        let mut timeline = InputTimeline::new(8_000);
        let input = Uuid::from_u128(71);
        timeline.advance_to_frame(16_000);
        timeline.record_inputs([InputSpan {
            id: input,
            frame: 16_000,
            input_frame: 0,
            frames: 160,
            time: InputTime::Paced,
            clock: SourceClock::Local,
        }]);
        timeline.record_chunk(3_000_000, 160, 2_900_000);
        assert_eq!(
            timeline.cursor_ms(input, 100, timeline.presentation_at(3_010_000)),
            (110, false)
        );
        assert_eq!(timeline.position_frames(input, 2_999_999), 0);
        assert_eq!(timeline.position_frames(input, 3_010_000), 80);
        assert_eq!(timeline.position_frames(input, 3_020_000), 160);
        timeline.retain_from(timeline.presentation_at(3_020_000));
        assert_eq!(timeline.position_frames(input, 4_000_000), 160);
        assert!(!timeline.presented_input(input, 0, 2_999_750, 3_000_000));
        assert!(timeline.presented_input(input, 0, 3_000_000, 3_000_125));
        assert!(!timeline.presented_input(Uuid::nil(), 0, 3_000_000, 3_020_000));
    }

    #[test]
    fn zone_total_latency_uses_every_mixed_source_and_keeps_a_cold_peers_original_time() {
        use crate::music_player::actors::EndpointClockSessionCapability;
        use crate::music_player::sendspin_adapter::clock::CanonicalEndpointClock;

        let mut timeline = InputTimeline::new(48_000);
        let peer = iroh::SecretKey::from_bytes(&[23; 32]).public();
        let (ready, clock) = tokio::sync::watch::channel(None);
        let file = Uuid::now_v7();
        let capture = Uuid::now_v7();
        timeline.record_inputs([
            InputSpan {
                id: file,
                frame: 0,
                input_frame: 0,
                frames: 960,
                time: InputTime::Paced,
                clock: SourceClock::Local,
            },
            InputSpan {
                id: capture,
                frame: 480,
                input_frame: 0,
                frames: 480,
                time: InputTime::Received {
                    first_frame_us: 600_000,
                },
                clock: SourceClock::Peer(Some(clock)),
            },
        ]);
        timeline.record_chunk(1_100_000, 960, 900_000);
        assert_eq!(timeline.earliest_source_us(1_105_000), Some(905_000));
        assert_eq!(timeline.earliest_source_us(1_110_000), None);
        // The output can report an audible frame after the short input and its cursor retired.
        timeline.retain_from(timeline.presentation_at(1_120_000));
        timeline.forget(capture);
        let canonical = CanonicalEndpointClock::new_local_zone_session();
        ready.send_replace(Some(EndpointClockSessionCapability::for_test(
            peer,
            canonical.capability(),
        )));
        let capture_us = timeline.earliest_source_us(1_115_000).unwrap();
        assert!(capture_us.abs_diff(605_000) < 1_000);
        assert_eq!(timeline.earliest_source_us(1_120_000), None);
    }

    #[test]
    fn zone_audio_input_periodic_pruning_bounds_history_and_preserves_resume() {
        let mut timeline = InputTimeline::new(48_000);
        let background = Uuid::now_v7();
        for chunk in 0..10_000_u64 {
            let ended_overlay = Uuid::now_v7();
            timeline.record_inputs([
                InputSpan {
                    id: background,
                    frame: chunk * 960,
                    input_frame: chunk * 960,
                    frames: 960,
                    time: InputTime::Paced,
                    clock: SourceClock::Local,
                },
                InputSpan {
                    id: ended_overlay,
                    frame: chunk * 960,
                    input_frame: 0,
                    frames: 960,
                    time: InputTime::Paced,
                    clock: SourceClock::Local,
                },
            ]);
            timeline.record_chunk(1_000_000 + chunk as i64 * 20_000, 960, chunk as i64 * 20_000);
            let boundary = 1_000_000 + (chunk + 1) as i64 * 20_000;
            timeline.retain_from(timeline.presentation_at(boundary));
            timeline.retain_inputs(|id| id == background);
            assert_eq!(timeline.position_frames(background, boundary), (chunk + 1) * 960);
            assert_eq!(timeline.position_frames(ended_overlay, boundary), 0);
            let retained = ExecutionLivenessGrant::TTL_MS as usize / 20;
            assert!(timeline.chunks.len() <= retained);
            assert!(timeline.origins.len() <= 2 * retained);
            assert!(timeline.spans.is_empty());
            assert_eq!(timeline.checkpoints.len(), 1);
        }
    }
}
