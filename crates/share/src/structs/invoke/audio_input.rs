//! Local file and PCM inputs target a Zone without changing the selected Zone.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::structs::{
    audio_input::{
        AudioInputRequest, AudioSource, AudioSourceLocation, FilePlaybackBehavior, ZoneAudioInputs, ZoneMixingSettings,
    },
    player_state::ZoneId,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlayAudioFileInvoke {
    #[serde(default)]
    pub host: Option<crate::EndpointId>,
    pub zone_id: ZoneId,
    pub path: String,
    /// None uses the saved default at acceptance time.
    pub behavior: Option<FilePlaybackBehavior>,
}
pub type PlayAudioFileReturn = AudioInputRequest;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocalAudioReceiverInvoke {
    pub target: crate::structs::zone_control::ZoneTarget,
    pub action: ReceiverAction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReceiverAction {
    Start,
    Status,
    Stop,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct LocalAudioReceiver {
    pub target: crate::structs::zone_control::ZoneTarget,
    pub url: String,
    pub token: String,
}

impl std::fmt::Debug for LocalAudioReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalAudioReceiver")
            .field("target", &self.target)
            .finish_non_exhaustive()
    }
}

pub type LocalAudioReceiverReturn = Option<LocalAudioReceiver>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetZoneAudioInputsInvoke {
    pub zone_id: ZoneId,
}
pub type GetZoneAudioInputsReturn = ZoneAudioInputs;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct GetAudioInputInvoke {
    #[serde(default)]
    pub host: Option<crate::EndpointId>,
    pub zone_id: ZoneId,
    pub id: Uuid,
}
pub type GetAudioInputReturn = Option<AudioInputRequest>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StopAudioInputInvoke {
    #[serde(default)]
    pub host: Option<crate::EndpointId>,
    pub zone_id: ZoneId,
    pub id: Uuid,
}
pub type StopAudioInputReturn = Option<AudioInputRequest>;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetZoneMixingInvoke {
    pub zone_id: ZoneId,
    pub settings: ZoneMixingSettings,
}
pub type SetZoneMixingReturn = ZoneAudioInputs;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetFilePlaybackBehaviorInvoke {
    pub behavior: FilePlaybackBehavior,
}
pub type SetFilePlaybackBehaviorReturn = FilePlaybackBehavior;

/// Lists local saved configurations; no remote lookup or playback side effect.
pub type ListAudioSourcesReturn = Vec<AudioSource>;

pub type GetLocalAudioCaptureReturn = crate::structs::audio_input::LocalAudioCapture;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SaveAudioSourceInvoke {
    pub id: Option<Uuid>,
    pub name: String,
    pub location: AudioSourceLocation,
    pub default_zone_id: Option<ZoneId>,
}
pub type SaveAudioSourceReturn = AudioSource;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeleteAudioSourceInvoke {
    pub id: Uuid,
}
pub type DeleteAudioSourceReturn = ();

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SetAudioSourcePublishedInvoke {
    pub id: Uuid,
    pub published: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ListPeerAudioSourcesInvoke {
    pub endpoint_id: String,
}
pub type ListPeerAudioSourcesReturn = Vec<crate::structs::audio_input::PublishedAudioSource>;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AudioSourceSelection {
    Saved {
        id: Uuid,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        endpoint_id: Option<crate::EndpointId>,
    },
    Location {
        location: AudioSourceLocation,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlayAudioSourceInvoke {
    #[serde(flatten)]
    pub source: AudioSourceSelection,
    pub zone_id: Option<ZoneId>,
    pub behavior: Option<FilePlaybackBehavior>,
}
pub type PlayAudioSourceReturn = AudioInputRequest;

/// Play an item from the music library in the current Zone's ordinary Queue.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PlayAudioSourceQueueInvoke {
    pub guard: super::PlaybackAuthorityGuard,
    pub source: AudioSourceSelection,
    pub queue_name: String,
}
pub type PlayAudioSourceQueueReturn = super::PlaybackReceipt;
