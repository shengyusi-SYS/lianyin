//! Resample continuous PCM and carry each source observation through filter buffering.
use std::collections::VecDeque;

use anyhow::{Context, Result};
use lianyin_share::structs::{audio_format::ChannelLayout, sync_types::SyncSampleFormat};

use super::format::PcmConverter;
use crate::music_player::sync::queue_depth::precise_producer_chunk_frames;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum InputTime {
    /// Finite files acquire their source time when paced into the Zone.
    Paced,
    /// First frame's local monotonic ingress time, retained through buffering.
    Received { first_frame_us: i64 },
    /// These encoded bytes arrived as a burst; every decoded frame shares the observed window.
    Network { earliest_us: i64, latest_us: i64 },
    /// This media interval has no observation at the source.
    Unobserved,
}

/// Domain of the source observations. A peer's first blocks can arrive before its clock settles.
#[derive(Clone, Debug, Default)]
pub(crate) enum SourceClock {
    #[default]
    Local,
    Peer(Option<crate::music_player::actors::AudioSourceClock>),
}

impl SourceClock {
    /// Oldest possible origin of this media frame, in the consuming Zone's clock.
    pub(crate) fn earliest_us(&self, time: InputTime, paced_us: i64) -> Option<i64> {
        let (start, end) = match time {
            InputTime::Received { first_frame_us } => (first_frame_us, first_frame_us),
            InputTime::Network { earliest_us, latest_us } => (earliest_us, latest_us),
            InputTime::Paced => return matches!(self, Self::Local).then_some(paced_us),
            InputTime::Unobserved => return None,
        };
        match self {
            Self::Local => Some(start),
            Self::Peer(clock) => clock
                .as_ref()?
                .borrow()
                .as_ref()?
                .clock_capability()
                .peer_interval_in_local_zone(start, end)
                .map(|(first, _)| first),
        }
    }
}

impl InputTime {
    pub(crate) fn advanced(self, frames: usize, rate: u32) -> Self {
        match self {
            Self::Paced | Self::Network { .. } | Self::Unobserved => self,
            Self::Received { first_frame_us } => Self::Received {
                first_frame_us: first_frame_us
                    .saturating_add((frames as i64).saturating_mul(1_000_000) / i64::from(rate)),
            },
        }
    }
}

struct Span {
    start: u64,
    end: u64,
    time: InputTime,
}

pub(crate) struct TimedPcm {
    input: SyncSampleFormat,
    output: SyncSampleFormat,
    pcm: PcmConverter,
    source_frames: u64,
    mapped_end: u64,
    delivered: u64,
    spans: VecDeque<Span>,
    max_frames: usize,
}

impl TimedPcm {
    #[cfg(any(test, target_os = "linux", target_os = "macos", target_os = "windows"))]
    pub(super) fn new(input: SyncSampleFormat, output: SyncSampleFormat) -> Result<Self> {
        Self::with_layouts(input, output, None, None)
    }

    pub(super) fn with_layouts(
        input: SyncSampleFormat,
        output: SyncSampleFormat,
        source: Option<ChannelLayout>,
        target: Option<ChannelLayout>,
    ) -> Result<Self> {
        Ok(Self {
            input,
            output,
            pcm: PcmConverter::for_mixing(input, output, source, target)?,
            source_frames: 0,
            mapped_end: 0,
            delivered: 0,
            spans: VecDeque::new(),
            max_frames: precise_producer_chunk_frames(output.rate_hz()).context("output sample rate")?,
        })
    }

    pub(crate) fn convert(
        &mut self,
        samples: &[f32],
        time: InputTime,
        end: bool,
    ) -> Result<Vec<(Vec<f32>, InputTime)>> {
        let converted = self.pcm.process(samples, end)?;
        self.source_frames += (samples.len() / usize::from(self.input.channels)) as u64;
        let next = (u128::from(self.source_frames) * u128::from(self.output.rate_hz()))
            .div_ceil(u128::from(self.input.rate_hz())) as u64;
        if next > self.mapped_end {
            if let Some(previous) = self.spans.back_mut()
                && previous
                    .time
                    .advanced((self.mapped_end - previous.start) as usize, self.output.rate_hz())
                    == time
            {
                previous.end = next;
            } else {
                self.spans.push_back(Span {
                    start: self.mapped_end,
                    end: next,
                    time,
                });
            }
            self.mapped_end = next;
        }

        let mut remaining = converted.as_slice();
        let channels = usize::from(self.output.channels);
        let mut blocks = Vec::new();
        while !remaining.is_empty() {
            let span = self.spans.front().context("PCM frames without a source interval")?;
            let frames = ((span.end - self.delivered) as usize)
                .min(self.max_frames)
                .min(remaining.len() / channels);
            let at = span
                .time
                .advanced((self.delivered - span.start) as usize, self.output.rate_hz());
            let (block, rest) = remaining.split_at(frames * channels);
            blocks.push((block.to_vec(), at));
            self.delivered += frames as u64;
            if self.delivered == span.end {
                self.spans.pop_front();
            }
            remaining = rest;
        }
        Ok(blocks)
    }
}
