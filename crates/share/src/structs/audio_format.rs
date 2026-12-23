use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use super::player_state::DeviceId;
pub use lianyin_audio_types::{Channel, ChannelLayout};

/// 采样率
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SampleRate {
    Hz44100 = 44100,
    Hz48000 = 48000,
    Hz88200 = 88200,
    Hz96000 = 96000,
    Hz176400 = 176400,
    Hz192000 = 192000,
    Hz352800 = 352800,
    Hz384000 = 384000,
}

impl SampleRate {
    pub fn as_u32(&self) -> u32 {
        *self as u32
    }

    pub fn from_u32(value: u32) -> Option<Self> {
        match value {
            44100 => Some(SampleRate::Hz44100),
            48000 => Some(SampleRate::Hz48000),
            88200 => Some(SampleRate::Hz88200),
            96000 => Some(SampleRate::Hz96000),
            176400 => Some(SampleRate::Hz176400),
            192000 => Some(SampleRate::Hz192000),
            352800 => Some(SampleRate::Hz352800),
            384000 => Some(SampleRate::Hz384000),
            _ => None,
        }
    }
}

impl Default for SampleRate {
    fn default() -> Self {
        SampleRate::Hz48000
    }
}

/// 位深度
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BitDepth {
    Bit16 = 16,
    Bit24 = 24,
    Bit32 = 32,
    Float32 = 0,
}

impl Default for BitDepth {
    fn default() -> Self {
        BitDepth::Float32
    }
}

/// 音频缓冲区
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AudioBuffer {
    pub samples: Vec<f32>,
    pub sample_rate: u32,
    pub channels: u8,
    pub frame_count: u32,
    pub interleaved: bool,
}

impl AudioBuffer {
    pub fn new(sample_rate: u32, channels: u8, frame_count: u32, interleaved: bool) -> Self {
        let total_samples = (channels as u32 * frame_count) as usize;
        Self {
            samples: vec![0.0; total_samples],
            sample_rate,
            channels,
            frame_count,
            interleaved,
        }
    }

    pub fn from_samples(samples: Vec<f32>, sample_rate: u32, channels: u8, interleaved: bool) -> Self {
        let frame_count = samples.len() as u32 / channels as u32;
        Self {
            samples,
            sample_rate,
            channels,
            frame_count,
            interleaved,
        }
    }

    pub fn total_samples(&self) -> usize {
        self.samples.len()
    }

    pub fn duration_ms(&self) -> u64 {
        (self.frame_count as u64 * 1000) / self.sample_rate as u64
    }
}

/// 重采样质量
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ResamplingQuality {
    Fast,
    #[default]
    Balanced,
    High,
    SincBest,
}

/// 音量类型
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VolumeType {
    Level,
    System,
}

impl Default for VolumeType {
    fn default() -> Self {
        VolumeType::Level
    }
}

/// 音量设置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VolumeSettings {
    pub level_volume: f32,
    pub system_volume: f32,
    pub muted: bool,
}

impl Default for VolumeSettings {
    fn default() -> Self {
        Self {
            level_volume: 1.0,
            system_volume: 1.0,
            muted: false,
        }
    }
}

/// 设备配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceConfig {
    pub sample_rate: u32,
    pub bit_depth: BitDepth,
    pub channel_layout: ChannelLayout,
    pub buffer_size: u32,
    #[serde(default)]
    pub direct: bool,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            sample_rate: 48000,
            bit_depth: BitDepth::Float32,
            channel_layout: ChannelLayout::Stereo,
            buffer_size: 1024,
            direct: false,
        }
    }
}

/// 输出配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputConfig {
    pub device_config: DeviceConfig,
    pub delay_ms: f32,
    pub channel_mapping: ChannelMapping,
    pub volume_settings: VolumeSettings,
}

impl Default for OutputConfig {
    fn default() -> Self {
        Self {
            device_config: DeviceConfig::default(),
            delay_ms: 0.0,
            channel_mapping: ChannelMapping::default(),
            volume_settings: VolumeSettings::default(),
        }
    }
}

/// 声道映射
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChannelMapping {
    pub mappings: Vec<(Channel, Channel)>,
}

impl ChannelMapping {
    pub fn new() -> Self {
        Self { mappings: vec![] }
    }

    pub fn add_mapping(&mut self, source: Channel, target: Channel) {
        self.mappings.push((source, target));
    }

    pub fn passthrough(layout: ChannelLayout) -> Self {
        Self {
            mappings: layout.speakers().iter().map(|&channel| (channel, channel)).collect(),
        }
    }
}

/// 声道路由配置
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChannelRouting {
    pub device_mappings: HashMap<DeviceId, ChannelMapping>,
}

/// 空间音频配置
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpatialAudioConfig {
    pub sampling_rate: u32,
    pub frame_size: u32,
    pub max_order: u32,
}

impl Default for SpatialAudioConfig {
    fn default() -> Self {
        Self {
            sampling_rate: 48000,
            frame_size: 1024,
            max_order: 1,
        }
    }
}

/// HRTF 音量规范化设置
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum VolumeNormalization {
    #[default]
    None,
    RootMeanSquared,
}

/// HRTF 设置
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HrtfSettings {
    pub volume: f32,
    pub sofa_file: Option<String>,
    pub volume_normalization: VolumeNormalization,
}

impl HrtfSettings {
    pub fn new() -> Self {
        Self {
            volume: 1.0,
            sofa_file: None,
            volume_normalization: VolumeNormalization::None,
        }
    }
}
