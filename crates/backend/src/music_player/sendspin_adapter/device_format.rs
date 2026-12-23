//! Device PCM adaptation on the renderer's non-realtime ingress.

use std::collections::VecDeque;

use cpal::{Device, SupportedStreamConfig, traits::DeviceTrait};
use lianyin_share::structs::{audio_format::ChannelLayout, sync_types::SyncSampleFormat};
use sendspin::{
    audio::{
        AdaptedPcm, AudioBuffer, AudioFormat, NegotiatedOutput, OpenError, OutputBackendError, PcmFormatAdapter,
        SourceFrameTime, SyncedPlayerConfig,
    },
    error::Error,
};

use crate::music_player::audio_input::format::PcmConverter;
use crate::music_player::quality::DeviceStreamFormat;

pub(super) struct DeviceFormats {
    pub primary: NegotiatedOutput,
    pub fallback: Option<NegotiatedOutput>,
    pub layout: Option<ChannelLayout>,
}

pub(super) fn prepare_device_format(device: &Device, source: &AudioFormat) -> Result<DeviceFormats, OpenError> {
    let config = SyncedPlayerConfig::new(device.clone());
    let preferred = device
        .default_output_config()
        .map_err(|failure| OpenError::Backend(OutputBackendError::new(failure.to_string())))?;
    #[cfg(target_os = "linux")]
    let pulse = matches!(device.as_inner(), cpal::platform::DeviceInner::PulseAudio(_));
    #[cfg(not(target_os = "linux"))]
    let pulse = false;
    let mut requested = source.clone();
    // PulseAudio advertises server conversion to every channel count. The sink
    // format describes how many speakers are actually available on this route.
    if pulse && source.channels > 2 && u16::from(source.channels) > preferred.channels() {
        requested.channels = u8::try_from(preferred.channels()).map_err(|_| OpenError::UnsupportedFormat)?;
    }
    let (primary, fallback) = config.negotiate_high_precision_output(&requested, preferred)?;
    let channels = primary.config().channels();
    let layout = ChannelLayout::from_mono_or_stereo(channels).or_else(|| {
        if pulse {
            // These positioned layouts match CPAL's PulseAudio stream map.
            match channels {
                4 => Some(ChannelLayout::Quadraphonic),
                6 => Some(ChannelLayout::Surround51),
                8 => Some(ChannelLayout::Surround71),
                _ => None,
            }
        } else {
            None
        }
    });
    Ok(DeviceFormats {
        primary,
        fallback,
        layout,
    })
}

pub(super) fn adapt_output_pcm(
    source: &AudioFormat,
    source_layout: Option<ChannelLayout>,
    selected: &SupportedStreamConfig,
    layout: Option<ChannelLayout>,
) -> Result<(Option<Box<dyn PcmFormatAdapter>>, DeviceStreamFormat), OpenError> {
    let rate = selected.sample_rate();
    let channels = selected.channels();
    let stream = DeviceStreamFormat::selected(selected, source, layout);
    let same_rate = rate == source.sample_rate;
    let source_channels = u16::from(source.channels);
    // Preserve Sendspin's existing in-place mono expansion.
    if same_rate && (channels == source_channels || (source_channels, channels) == (1, 2)) {
        return Ok((None, stream));
    }
    let device_format = AudioFormat {
        sample_rate: rate,
        channels: u8::try_from(channels).map_err(|_| OpenError::UnsupportedFormat)?,
        ..source.clone()
    };
    let adapter = DevicePcmAdapter::new(source, device_format, source_layout, layout)
        .map_err(|_| OpenError::UnsupportedFormat)?;
    Ok((Some(Box::new(adapter)), stream))
}

pub(in crate::music_player) struct DevicePcmAdapter {
    input_rate: u32,
    output: AudioFormat,
    converter: PcmConverter,
    timeline: Option<Timeline>,
}

struct Timeline {
    origin_us: i64,
    source_frames: u64,
    device_frames: u64,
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
            source_frames: 0,
            device_frames: 0,
            spans: VecDeque::new(),
        }
    }

    /// Keep the earliest contribution when a resampled block spans two input blocks.
    fn source_time(&mut self, end: u64, rate: u32) -> SourceFrameTime {
        let offset_us = frame_offset_us(self.device_frames, rate);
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
    pub(in crate::music_player) fn new(
        input: &AudioFormat,
        output: AudioFormat,
        source_layout: Option<ChannelLayout>,
        device_layout: Option<ChannelLayout>,
    ) -> anyhow::Result<Self> {
        let sample_format =
            |format: &AudioFormat| SyncSampleFormat::new(format.sample_rate, 32, u16::from(format.channels));
        let converter = PcmConverter::for_device(
            sample_format(input),
            sample_format(&output),
            source_layout,
            device_layout,
        )?;
        Ok(Self {
            input_rate: input.sample_rate,
            output,
            converter,
            timeline: None,
        })
    }

    fn device_frames_for(&self, source_frames: u64) -> u64 {
        (u128::from(source_frames) * u128::from(self.output.sample_rate)).div_ceil(u128::from(self.input_rate)) as u64
    }

    fn convert(&mut self, samples: &[f32], end: bool) -> Result<Option<AdaptedPcm>, Error> {
        let Some(timeline) = &mut self.timeline else {
            return Ok(None);
        };
        let converted = self
            .converter
            .process(samples, end)
            .map_err(|failure| Error::Output(failure.to_string()))?;
        if converted.is_empty() {
            return Ok(None);
        }
        let frames = converted.len() / usize::from(self.output.channels);
        let end_frame = timeline.device_frames + frames as u64;
        let device_rate = self.output.sample_rate;
        let timestamp = timeline
            .origin_us
            .saturating_add(frame_offset_us(timeline.device_frames, device_rate));
        let source_time = timeline.source_time(end_frame, device_rate);
        timeline.device_frames = end_frame;
        let media_end_us = (end && self.input_rate != device_rate).then(|| {
            timeline
                .origin_us
                .saturating_add(frame_offset_us(timeline.source_frames, self.input_rate))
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
        self.converter
            .next_output_frame_bound(input_frames)
            .max(usize::try_from(self.device_frames_for(input_frames as u64)).unwrap_or(usize::MAX))
    }

    fn push(&mut self, buffer: AudioBuffer, source_time: SourceFrameTime) -> Result<Option<AdaptedPcm>, Error> {
        let discontinuity = self.timeline.as_ref().is_none_or(|timeline| {
            let expected = timeline
                .origin_us
                .saturating_add(frame_offset_us(timeline.source_frames, self.input_rate));
            expected.abs_diff(buffer.timestamp) > 1
        });
        if discontinuity {
            self.converter.reset();
            self.timeline = Some(Timeline::new(buffer.timestamp));
        }
        let timeline = self.timeline.as_mut().expect("source timeline started");
        let offset = frame_offset_us(timeline.source_frames, self.input_rate);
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
        timeline.source_frames += (buffer.samples.len() / usize::from(buffer.format.channels)) as u64;
        let end = (u128::from(timeline.source_frames) * u128::from(self.output.sample_rate))
            .div_ceil(u128::from(self.input_rate)) as u64;
        timeline.spans.push_back(SourceSpan { end, origins });
        self.convert(&buffer.samples, false)
    }

    fn finish(&mut self) -> Result<Option<AdaptedPcm>, Error> {
        let output = self.convert(&[], true)?;
        self.timeline = None;
        Ok(output)
    }

    fn clear(&mut self) {
        self.converter.reset();
        self.timeline = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sendspin::audio::Codec;

    #[test]
    fn device_adapter_keeps_surround_positions_and_the_effective_resampled_tail() {
        let source = AudioFormat {
            codec: Codec::Pcm,
            sample_rate: 96_000,
            channels: 8,
            bit_depth: 32,
            codec_header: None,
        };
        let output = AudioFormat {
            sample_rate: 48_000,
            channels: 6,
            ..source.clone()
        };
        let mut adapter = DevicePcmAdapter::new(
            &source,
            output,
            Some(ChannelLayout::Surround71),
            Some(ChannelLayout::Surround51Side),
        )
        .unwrap();
        let values = [-1.2_f32, 0.15, 0.3, 0.1, 0.42, -0.6, 0.2, -0.2];
        let first_us = 2_000_000;
        let mut rendered = Vec::new();
        for (first, frames) in [(0, 970), (970, 967)] {
            let timestamp = first_us + frame_offset_us(first, source.sample_rate);
            let samples = values.into_iter().cycle().take(frames * 8).collect();
            let buffer = AudioBuffer {
                timestamp,
                samples,
                format: source.clone(),
            };
            let bound = adapter.output_frame_bound(frames);
            let origin = SourceFrameTime::Known {
                linear_start_us: Some(timestamp - 20_000),
                fixed_oldest_us: Some(1_900_000),
            };
            if let Some(block) = adapter.push(buffer, origin).unwrap() {
                assert!(block.buffer.samples.len() / 6 <= bound);
                rendered.extend_from_slice(&block.buffer.samples);
            }
        }
        let tail = adapter
            .finish()
            .unwrap()
            .expect("resampling retained effective tail frames");
        assert_eq!(
            tail.media_end_us,
            Some(first_us + frame_offset_us(1_937, source.sample_rate))
        );
        assert!(matches!(
            tail.source_time,
            SourceFrameTime::Known {
                fixed_oldest_us: Some(1_900_000),
                ..
            }
        ));
        rendered.extend_from_slice(&tail.buffer.samples);
        assert_eq!(rendered.len(), 969 * 6);
        let expected = [-1.2_f32, 0.15, 0.3, 0.1, 0.31, -0.4];
        for (actual, expected) in rendered[600 * 6..601 * 6].iter().zip(expected) {
            assert!((*actual - expected).abs() < 0.01);
        }
    }
}
