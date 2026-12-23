use lianyin_share::EndpointId;
use lianyin_share::structs::{
    audio_input::{AudioInputPurpose, FilePlaybackBehavior, PcmInputFormat},
    invoke::PlaybackAuthorityGuard,
    music::{MusicId, MusicListEntryId},
    player_state::{PlaybackLoopMode, PlaybackOrderMode},
    zone_control::{ZoneQueueReadVersion, ZoneTarget},
};
use serde::{Deserialize, Serialize};

use super::CollectionPage;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackCommand {
    Status {
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Collections(CollectionPage),
    CollectionTracks {
        collection_id: String,
        offset: u32,
        limit: u32,
    },
    Play {
        source: PlaybackSource,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selection: Option<lianyin_share::structs::music::TrackSelection>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        guard: Option<PlaybackAuthorityGuard>,
    },
    Resume {
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Pause {
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Stop {
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    PlayFile {
        #[serde(default)]
        host: Option<EndpointId>,
        zone: String,
        path: String,
        behavior: Option<FilePlaybackBehavior>,
    },
    PlayResource {
        zone: Option<String>,
        from: Option<EndpointId>,
        resource: String,
        behavior: Option<FilePlaybackBehavior>,
    },
    PlayUrl {
        zone: String,
        url: String,
    },
    Receiver {
        #[serde(default)]
        host: Option<EndpointId>,
        zone: String,
        action: lianyin_share::structs::invoke::ReceiverAction,
    },
    OpenPcm {
        #[serde(default)]
        host: Option<EndpointId>,
        zone: String,
        format: PcmInputFormat,
        purpose: AudioInputPurpose,
    },
    Inputs {
        zone: String,
    },
    Input {
        #[serde(default)]
        host: Option<EndpointId>,
        zone: String,
        id: uuid::Uuid,
    },
    StopInput {
        #[serde(default)]
        host: Option<EndpointId>,
        zone: String,
        id: uuid::Uuid,
    },
    Toggle {
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Next {
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Previous {
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Seek {
        position_ms: u64,
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Volume {
        volume: f32,
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Loop {
        mode: PlaybackLoopMode,
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Order {
        mode: PlaybackOrderMode,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlaybackSource {
    Music {
        music_id: MusicId,
    },
    Library {
        library_id: String,
        include_children: bool,
        music_id: Option<MusicId>,
    },
    Collection {
        collection_id: String,
        track: Option<CollectionTrack>,
    },
    Queue {
        queue_id: String,
        /// None resolves a non-interactive queue ID in the selected playback target.
        source_target: Option<ZoneTarget>,
        expected_version: Option<ZoneQueueReadVersion>,
        entry_id: Option<MusicListEntryId>,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CollectionTrack {
    Music(MusicId),
    Entry(MusicListEntryId),
}
