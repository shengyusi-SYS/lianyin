//! Device-rate PCM at the synchronized renderer ingress, outside its callback.
//! Only the converter counts frames. The timeline tracks presentation and source origins.

use super::PcmConverter;
use lianyin_audio_types::{ChannelLayout, OutputChannelMap, SyncSampleFormat};
use sendspin::{
    audio::{AdaptedPcm, AudioBuffer, AudioFormat, PcmFormatAdapter, SourceFrameTime},
    error::Error,
};
use std::collections::VecDeque;

pub struct DevicePcmAdapter {
    output: AudioFormat,
    converter: PcmConverter,
    timeline: Option<Timeline>,
}

struct Timeline {
    origin_us: i64,
    spans: VecDeque<SourceSpan>,
}

struct SourceSpan {
    end: u64,
    origins: SourceFrameTime,
}

fn frame_offset_us(frames: u64, rate: u32) -> i64 {
    (u128::from(frames) * 1_000_000 / u128::from(rate)) as i64
}

impl Timeline {
    fn new(origin_us: i64) -> Self {
        Self {
            origin_us,
            spans: VecDeque::new(),
        }
    }

    /// Keep the earliest contribution when a resampled block spans two input blocks.
    fn source_time(&mut self, offset_us: i64, end: u64) -> SourceFrameTime {
        let mut linear = None;
        let mut fixed = None;
        let mut unknown = self.spans.is_empty();
        for span in &self.spans {
            match span.origins {
                SourceFrameTime::Unknown => unknown = true,
                SourceFrameTime::Known {
                    linear_start_us,
                    fixed_oldest_us,
                } => {
                    if let Some(time) = linear_start_us {
                        let start = time.saturating_add(offset_us);
                        linear = Some(linear.map_or(start, |old: i64| old.min(start)));
                    }
                    if let Some(time) = fixed_oldest_us {
                        fixed = Some(fixed.map_or(time, |old: i64| old.min(time)));
                    }
                }
            }
            if span.end >= end {
                break;
            }
        }
        while self.spans.front().is_some_and(|span| span.end <= end) {
            self.spans.pop_front();
        }
        if unknown {
            SourceFrameTime::Unknown
        } else {
            SourceFrameTime::Known {
                linear_start_us: linear,
                fixed_oldest_us: fixed,
            }
        }
    }
}

impl DevicePcmAdapter {
    pub fn new(
        input: &AudioFormat,
        output: AudioFormat,
        source_layout: Option<ChannelLayout>,
        device_layout: Option<ChannelLayout>,
        mapping: Option<&OutputChannelMap>,
    ) -> anyhow::Result<Self> {
        let sample_format =
            |format: &AudioFormat| SyncSampleFormat::new(format.sample_rate, 32, u16::from(format.channels));
        let converter = PcmConverter::for_device(
            sample_format(input),
            sample_format(&output),
            source_layout,
            device_layout,
            mapping,
        )?;
        Ok(Self {
            output,
            converter,
            timeline: None,
        })
    }

    pub fn maps_channels(&self) -> bool {
        self.converter.matrix.is_some()
    }

    fn input_duration_us(&self) -> i64 {
        frame_offset_us(self.converter.input_frames, self.converter.input.rate_hz())
    }

    // Every push contributes a source span, even when the resampler retains
    // all its samples. Only finish drains without submitting another span.
    fn convert(&mut self, samples: &[f32], origins: Option<SourceFrameTime>) -> Result<Option<AdaptedPcm>, Error> {
        let Some(timeline) = &mut self.timeline else {
            return Ok(None);
        };
        let converter = &mut self.converter;
        let offset_us = frame_offset_us(converter.output_frames, self.output.sample_rate);
        let converted = converter
            .process(samples, origins.is_none())
            .map_err(|failure| Error::Output(failure.to_string()))?;
        if let Some(origins) = origins {
            timeline.spans.push_back(SourceSpan {
                end: converter.expected_frames(converter.input_frames),
                origins,
            });
        }
        if converted.is_empty() {
            return Ok(None);
        }
        let timestamp = timeline.origin_us.saturating_add(offset_us);
        let source_time = timeline.source_time(offset_us, converter.output_frames);
        let media_end_us = (origins.is_none() && converter.input.rate_hz() != self.output.sample_rate).then(|| {
            timeline
                .origin_us
                .saturating_add(frame_offset_us(converter.input_frames, converter.input.rate_hz()))
        });
        Ok(Some(AdaptedPcm {
            buffer: AudioBuffer {
                timestamp,
                samples: converted.into(),
                format: self.output.clone(),
            },
            source_time,
            media_end_us,
        }))
    }
}

impl PcmFormatAdapter for DevicePcmAdapter {
    fn output_frame_bound(&self, input_frames: usize) -> usize {
        self.converter.next_output_frame_bound(input_frames)
    }

    fn push(&mut self, buffer: AudioBuffer, source_time: SourceFrameTime) -> Result<Option<AdaptedPcm>, Error> {
        // A forward gap within one stream moves the next presentation, not the
        // source cursor. Keep the filter tail immediately before the new block.
        // Seek replaces or clears the renderer. A rewind also starts anew.
        let mut offset = self.input_duration_us();
        if let Some(timeline) = &mut self.timeline {
            let origin = buffer.timestamp.saturating_sub(offset);
            if origin > timeline.origin_us.saturating_add(1) {
                timeline.origin_us = origin;
            } else if origin < timeline.origin_us.saturating_sub(1) {
                self.timeline = None;
            }
        }
        if self.timeline.is_none() {
            self.converter.reset();
            self.timeline = Some(Timeline::new(buffer.timestamp));
            offset = 0;
        }
        let origins = match source_time {
            SourceFrameTime::Known {
                linear_start_us,
                fixed_oldest_us,
            } => SourceFrameTime::Known {
                linear_start_us: linear_start_us.map(|start| start.saturating_sub(offset)),
                fixed_oldest_us,
            },
            SourceFrameTime::Unknown => SourceFrameTime::Unknown,
        };
        self.convert(&buffer.samples, Some(origins))
    }

    fn finish(&mut self) -> Result<Option<AdaptedPcm>, Error> {
        let output = self.convert(&[], None)?;
        self.timeline = None;
        Ok(output)
    }

    fn clear(&mut self) {
        self.converter.reset();
        self.timeline = None;
    }
}
