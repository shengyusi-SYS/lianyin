//! Audio resources and requests are independent of catalog songs and queues.

use serde::{Deserialize, Serialize};
use std::num::NonZeroU32;
use uuid::Uuid;

use super::{player_state::ZoneId, request::PlaybackSourceFailure};

/// Saved configuration, independent of catalog music and runtime request identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioSource {
    pub id: Uuid,
    pub name: String,
    pub location: AudioSourceLocation,
    pub default_zone_id: Option<ZoneId>,
    #[serde(default)]
    pub published: bool,
}

/// The authenticated peer supplies the endpoint identity. Keep the local address and zone on the owner.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedAudioSource {
    pub id: Uuid,
    pub name: String,
    pub kind: AudioSourceKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioSourceKind {
    File,
    Network,
    SystemAudio,
}

impl AudioSourceKind {
    /// Desktop system routing is opt-in while its product rollout is deferred.
    pub const fn is_available(self) -> bool {
        match self {
            Self::SystemAudio => cfg!(feature = "desktop-audio-routing"),
            Self::File | Self::Network => true,
        }
    }
}

impl AudioSource {
    pub fn publication(&self) -> Option<PublishedAudioSource> {
        let kind = self.location.kind();
        (self.published && kind.is_available()).then(|| PublishedAudioSource {
            id: self.id,
            name: self.name.clone(),
            kind,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AudioSourceLocation {
    File { path: String },
    Url { url: String },
    LocalCapture { enabled: bool },
}

/// An audio source in a Queue keeps its owner and saved ID. An opened link is
/// stored on the Queue so it can be played again without saving it to the library.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum QueueAudioSource {
    Saved {
        owner: crate::EndpointId,
        id: Uuid,
        #[serde(rename = "source_kind")]
        kind: AudioSourceKind,
    },
    Link {
        url: String,
    },
}

impl AudioSourceLocation {
    pub fn kind(&self) -> AudioSourceKind {
        match self {
            Self::File { .. } => AudioSourceKind::File,
            Self::Url { .. } => AudioSourceKind::Network,
            Self::LocalCapture { .. } => AudioSourceKind::SystemAudio,
        }
    }

    pub fn is_enabled(&self) -> bool {
        !matches!(self, Self::LocalCapture { enabled: false })
    }
}

/// Each backend owns one system input. A remote reference also includes the endpoint ID.
pub const LOCAL_CAPTURE_SOURCE_ID: Uuid = Uuid::from_u128(0x9da394e4_1f99_4a44_a8fc_31e69ccc5ade);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalCaptureStatus {
    Off,
    Ready,
    WaitingForZone,
    Unavailable,
    NeedsAudioSession,
    #[serde(alias = "needs_steam_output")]
    NeedsVirtualOutput,
    NeedsPermission,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalAudioCapture {
    pub source: Option<AudioSource>,
    pub status: LocalCaptureStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioInputPurpose {
    Background,
    #[default]
    Overlay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilePlaybackBehavior {
    #[default]
    Overlay,
    Replace,
}

impl FilePlaybackBehavior {
    pub fn purpose(self) -> AudioInputPurpose {
        match self {
            Self::Overlay => AudioInputPurpose::Overlay,
            Self::Replace => AudioInputPurpose::Background,
        }
    }
}

/// Source-to-output budget for a synchronized Zone.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneLatencyLimit {
    #[default]
    Auto,
    Milliseconds(NonZeroU32),
}

impl ZoneLatencyLimit {
    pub fn for_outputs(self, configured_outputs: usize) -> Option<NonZeroU32> {
        match self {
            Self::Milliseconds(ms) if configured_outputs > 1 => Some(ms),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ZoneMixingSettings {
    /// Background level during overlays, relative to its normal level.
    pub background_percent: u8,
    pub latency_limit: ZoneLatencyLimit,
}

impl Default for ZoneMixingSettings {
    fn default() -> Self {
        Self {
            background_percent: 25,
            latency_limit: ZoneLatencyLimit::Auto,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AudioInputResult {
    Normal,
    Replaced,
    Stopped,
    Failed { failure: PlaybackSourceFailure },
    ExecutionFailed { message: String },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AudioInputRequestStatus {
    Preparing,
    Running,
    Ended { result: AudioInputResult },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioInputRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<super::zone_control::ZoneTarget>,
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_endpoint_id: Option<crate::EndpointId>,
    pub zone_id: ZoneId,
    pub title: String,
    pub purpose: AudioInputPurpose,
    pub status: AudioInputRequestStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PcmSampleFormat {
    #[default]
    F32le,
    S16le,
}

/// Interleaved samples in the sender's channel order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PcmInputFormat {
    #[serde(default)]
    pub sample_format: PcmSampleFormat,
    #[serde(default)]
    pub layout: Option<super::audio_format::ChannelLayout>,
    pub sample_rate: u32,
    pub channels: u16,
}

/// A complete projection; absence of a background explicitly clears its UI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneAudioInputs {
    pub zone_id: ZoneId,
    pub instance_id: Uuid,
    pub revision: u64,
    pub background: Option<AudioInputRequest>,
    pub overlay: Option<AudioInputRequest>,
    pub last_changed: Option<AudioInputRequest>,
    pub mixing: ZoneMixingSettings,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub latency_muted_outputs: Vec<String>,
}
