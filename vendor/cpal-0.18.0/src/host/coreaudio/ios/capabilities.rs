// Modified by 涟音LianYin (see LIANYIN-PATCH.md).
//! RemoteIO client formats are distinct from the session's hardware format.

use coreaudio::audio_unit::{Element, Scope};
use objc2_audio_toolbox::kAudioUnitProperty_StreamFormat;
use objc2_core_audio_types::AudioStreamBasicDescription;

use super::{get_hardware_stream_configs, setup_stream_audio_unit, SUPPORTED_SAMPLE_FORMAT};
use crate::{BufferSize, StreamConfig, SupportedBufferSize, SupportedStreamConfigRange};

pub(super) fn supported_output_configs() -> std::vec::IntoIter<SupportedStreamConfigRange> {
    let hardware: Vec<_> = get_hardware_stream_configs(false).collect();
    let mut configs = hardware.clone();
    // Probe ordinary PCM rates, not the DSD-equivalent multi-MHz entries in the
    // shared table. Keep the actual hardware rate even if it is outside this set.
    // Each advertised client format is accepted, initialized and read back by the
    // native unit; do not invent a continuous supported range from two endpoints.
    for native in hardware {
        for &rate in crate::COMMON_SAMPLE_RATES
            .iter()
            .take_while(|&&rate| rate <= 192_000)
        {
            if rate == native.min_sample_rate {
                continue;
            }
            let config = StreamConfig {
                channels: native.channels,
                sample_rate: rate,
                buffer_size: BufferSize::Default,
            };
            let Ok(unit) = setup_stream_audio_unit(config, SUPPORTED_SAMPLE_FORMAT, false) else {
                continue;
            };
            let Ok(actual) = unit.get_property::<AudioStreamBasicDescription>(
                kAudioUnitProperty_StreamFormat,
                Scope::Input,
                Element::Output,
            ) else {
                continue;
            };
            if actual.mSampleRate != f64::from(rate)
                || actual.mChannelsPerFrame != u32::from(native.channels)
            {
                continue;
            }
            configs.push(SupportedStreamConfigRange {
                channels: native.channels,
                min_sample_rate: rate,
                max_sample_rate: rate,
                // Hardware-frame limits do not bound converted client callbacks.
                buffer_size: SupportedBufferSize::Unknown,
                sample_format: SUPPORTED_SAMPLE_FORMAT,
            });
        }
    }
    configs.into_iter()
}
