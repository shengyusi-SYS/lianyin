//! Device PCM adaptation on the renderer's non-realtime ingress.

use cpal::{Device, SupportedStreamConfig, traits::DeviceTrait};
use lianyin_playback_audio::format::DevicePcmAdapter;
use lianyin_share::structs::audio_format::{ChannelLayout, OutputChannelMap};
use sendspin::audio::{
    AudioFormat, NegotiatedOutput, OpenError, OutputBackendError, PcmFormatAdapter, SyncedPlayerConfig,
};

use crate::music_player::quality::{DeviceChannelConversion, DeviceStreamFormat};

pub(super) struct DeviceFormats {
    pub primary: NegotiatedOutput,
    pub fallback: Option<NegotiatedOutput>,
    pub layout: Option<ChannelLayout>,
}

pub(super) fn prepare_device_format(
    device: &Device,
    source: &AudioFormat,
    custom: bool,
) -> Result<DeviceFormats, OpenError> {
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
    // Custom wiring addresses the device ports, including those beyond the source width.
    if custom || (pulse && source.channels > 2 && u16::from(source.channels) > preferred.channels()) {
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
    mapping: Option<&OutputChannelMap>,
) -> Result<(Option<Box<dyn PcmFormatAdapter>>, DeviceStreamFormat), OpenError> {
    let rate = selected.sample_rate();
    let channels = selected.channels();
    let mut stream = DeviceStreamFormat::selected(selected, source, layout);
    let same_rate = rate == source.sample_rate;
    let source_channels = u16::from(source.channels);
    // Preserve Sendspin's existing in-place mono expansion.
    if mapping.is_none() && same_rate && (channels == source_channels || (source_channels, channels) == (1, 2)) {
        return Ok((None, stream));
    }
    let device_format = AudioFormat {
        sample_rate: rate,
        channels: u8::try_from(channels).map_err(|_| OpenError::UnsupportedFormat)?,
        ..source.clone()
    };
    let adapter = DevicePcmAdapter::new(source, device_format, source_layout, layout, mapping)
        .map_err(|_| OpenError::UnsupportedFormat)?;
    if mapping.is_some() {
        if adapter.maps_channels() {
            stream.channel_conversion = Some(DeviceChannelConversion::ChannelMapping);
        } else if same_rate {
            return Ok((None, stream));
        }
    }
    Ok((Some(Box::new(adapter)), stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sendspin::audio::{AudioBuffer, Codec, SourceFrameTime};

    #[test]
    fn channel_mapping_selects_an_adapter_even_for_equal_width_or_mono_expansion() {
        use lianyin_share::structs::audio_format::ChannelSource::{L, R};
        let stereo = Some(ChannelLayout::Stereo);
        let source = AudioFormat {
            codec: Codec::Pcm,
            sample_rate: 48_000,
            channels: 2,
            bit_depth: 32,
            codec_header: None,
        };
        let output = SupportedStreamConfig::new(2, 48_000, cpal::SupportedBufferSize::Unknown, cpal::SampleFormat::F32);
        let mut patch = OutputChannelMap::from([
            (std::num::NonZeroU16::new(1).unwrap(), [L].into()),
            (std::num::NonZeroU16::new(2).unwrap(), [R].into()),
        ]);
        for mapping in [None, Some(&patch)] {
            let (adapter, format) = adapt_output_pcm(&source, stereo, &output, stereo, mapping).unwrap();
            assert!(adapter.is_none());
            assert_eq!(format.channel_conversion, None);
        }
        patch.remove(&std::num::NonZeroU16::new(2).unwrap());
        for channels in [2, 1] {
            let input = AudioFormat {
                channels,
                ..source.clone()
            };
            let (adapter, format) = adapt_output_pcm(
                &input,
                ChannelLayout::from_mono_or_stereo(channels.into()),
                &output,
                stereo,
                Some(&patch),
            )
            .unwrap();
            assert_eq!(format.channel_conversion, Some(DeviceChannelConversion::ChannelMapping));
            let buffer = AudioBuffer {
                timestamp: 0,
                samples: vec![0.5; channels.into()].into(),
                format: input,
            };
            let block = adapter
                .unwrap()
                .push(buffer, SourceFrameTime::Unknown)
                .unwrap()
                .unwrap();
            assert_eq!(&*block.buffer.samples, &[0.5, 0.]);
        }
    }

    #[test]
    fn channel_mapping_keeps_the_resampled_interval_after_rewind_and_forward_wait() {
        use lianyin_share::structs::audio_format::ChannelSource::{L, R};
        use std::num::NonZeroU16;

        let source = AudioFormat {
            codec: Codec::Pcm,
            sample_rate: 44_100,
            channels: 2,
            bit_depth: 32,
            codec_header: None,
        };
        let output = SupportedStreamConfig::new(2, 48_000, cpal::SupportedBufferSize::Unknown, cpal::SampleFormat::F32);
        let stereo = Some(ChannelLayout::Stereo);
        let swap = OutputChannelMap::from([
            (NonZeroU16::new(1).unwrap(), [R].into()),
            (NonZeroU16::new(2).unwrap(), [L].into()),
        ]);
        let (adapter, _) = adapt_output_pcm(&source, stereo, &output, stereo, Some(&swap)).unwrap();
        let mut adapter = adapter.unwrap();
        let buffer = |timestamp, frames| AudioBuffer {
            timestamp,
            samples: [0.25, -0.5].repeat(frames).into(),
            format: source.clone(),
        };

        // Rewind discards the first fragment. A subsequent 250 ms wait must
        // move the presentation of the buffered 10 ms without losing it.
        assert!(
            adapter
                .push(buffer(3_000_000, 440), SourceFrameTime::Unknown)
                .unwrap()
                .is_none()
        );
        let origin = SourceFrameTime::Known {
            linear_start_us: Some(1_900_000),
            fixed_oldest_us: None,
        };
        assert!(adapter.push(buffer(2_000_000, 441), origin).unwrap().is_none());
        let bound = adapter.output_frame_bound(883);
        let first = adapter
            .push(
                buffer(2_260_000, 883),
                SourceFrameTime::Known {
                    linear_start_us: Some(2_160_000),
                    fixed_oldest_us: None,
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(first.buffer.timestamp, 2_250_000);
        assert_eq!(first.source_time, origin);
        assert!(first.buffer.samples.len() / 2 <= bound);
        let bound = adapter.output_frame_bound(0);
        let tail = adapter.finish().unwrap().unwrap();
        assert!(tail.buffer.samples.len() / 2 <= bound);
        // 1,324 source frames last 30,022 µs and span 1,442 whole device frames.
        assert_eq!(tail.media_end_us, Some(2_280_022));
        let rendered = [&*first.buffer.samples, &*tail.buffer.samples].concat();
        assert_eq!(rendered.len(), 1_442 * 2);
        for frame in [240, 1_200] {
            assert!((rendered[frame * 2] + 0.5).abs() < 0.01);
            assert!((rendered[frame * 2 + 1] - 0.25).abs() < 0.01);
        }
    }

    #[test]
    fn device_adapter_keeps_surround_positions_and_the_effective_resampled_tail() {
        let source = AudioFormat {
            codec: Codec::Pcm,
            sample_rate: 96_000,
            channels: 8,
            bit_depth: 32,
            codec_header: None,
        };
        let output = SupportedStreamConfig::new(6, 48_000, cpal::SupportedBufferSize::Unknown, cpal::SampleFormat::F32);
        let (adapter, _) = adapt_output_pcm(
            &source,
            Some(ChannelLayout::Surround71),
            &output,
            Some(ChannelLayout::Surround51Side),
            None,
        )
        .unwrap();
        let mut adapter = adapter.unwrap();
        let values = [-1.2_f32, 0.15, 0.3, 0.1, 0.42, -0.6, 0.2, -0.2];
        let first_us = 2_000_000;
        let gap_us = 750_000;
        let mut rendered = Vec::new();
        for (offset_us, frames) in [(0, 970), (10_104, 967), (20_177 + gap_us, 960)] {
            let timestamp = first_us + offset_us;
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
        let resumed_origin = first_us + gap_us;
        assert_eq!(
            tail.buffer.timestamp,
            resumed_origin + (rendered.len() / 6) as i64 * 1_000_000 / 48_000,
            "the converter keeps unpublished filter output across the gap"
        );
        assert_eq!(tail.media_end_us, Some(resumed_origin + 30_177));
        assert!(matches!(
            tail.source_time,
            SourceFrameTime::Known {
                fixed_oldest_us: Some(1_900_000),
                ..
            }
        ));
        rendered.extend_from_slice(&tail.buffer.samples);
        assert_eq!(rendered.len(), 1_449 * 6);
        let expected = [-1.2_f32, 0.15, 0.3, 0.1, 0.31, -0.4];
        for (actual, expected) in rendered[600 * 6..601 * 6].iter().zip(expected) {
            assert!((*actual - expected).abs() < 0.01);
        }
    }
}
