use lianyin_share::EndpointId;
use lianyin_share::structs::{
    invoke::{QueueInsertPosition, ZoneQueueAddSource},
    music::MusicListEntryId,
    playlist_order::{PlaylistMoveAuthorityGuard, PlaylistMoveTarget},
    zone_control::ZoneQueueReadVersion,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueCommand {
    List {
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
        offset: u32,
        limit: u32,
    },
    Tracks {
        queue_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_version: Option<ZoneQueueReadVersion>,
        offset: u32,
        limit: u32,
    },
    Select {
        queue_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
    },
    Add {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
        source: ZoneQueueAddSource,
        queue_id: Option<String>,
        position: QueueInsertPosition,
    },
    Remove {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
        entry_id: MusicListEntryId,
        queue_id: Option<String>,
    },
    Move {
        #[serde(default)]
        zone: Option<String>,
        #[serde(default)]
        host: Option<EndpointId>,
        #[serde(default)]
        context: Option<PlaylistMoveAuthorityGuard>,
        entry_id: MusicListEntryId,
        queue_id: Option<String>,
        target: PlaylistMoveTarget,
    },
    Rename {
        #[serde(default)]
        zone: Option<String>,
        #[serde(default)]
        host: Option<EndpointId>,
        #[serde(default)]
        expected_name: Option<String>,
        queue_id: String,
        name: String,
    },
    Delete {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<u64>,
        queue_id: String,
    },
    Reorder {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<u64>,
        queue_id: String,
        before_queue_id: Option<String>,
    },
    ClearOthers {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zone: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        host: Option<EndpointId>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expected_revision: Option<u64>,
        keep_queue_id: Option<String>,
    },
    Copy {
        queue_id: String,
        #[serde(default)]
        source_zone: Option<String>,
        #[serde(default)]
        source_host: Option<EndpointId>,
        #[serde(default)]
        expected_version: Option<ZoneQueueReadVersion>,
        zone: String,
        #[serde(default)]
        host: Option<EndpointId>,
        #[serde(default)]
        expected_revision: Option<u64>,
        name: Option<String>,
    },
    Save {
        #[serde(default)]
        zone: Option<String>,
        #[serde(default)]
        host: Option<EndpointId>,
        #[serde(default)]
        expected_version: Option<ZoneQueueReadVersion>,
        queue_id: String,
        name: String,
    },
}
