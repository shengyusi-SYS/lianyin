//! Replaceable host-owned state, scoped to one Zone incarnation and viewer.
use super::{ZoneCapabilities, ZoneClientMembership, ZoneTarget};
use crate::structs::{
    music_list::MusicListId,
    player_state::{DeviceId, PlaybackState, PlayerState, ZoneSyncSnapshot},
    playlist_order::QueueWorkingOrderMeta,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneSharedSnapshot {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overlay: Option<ZoneOverlay>,
    pub target: ZoneTarget,
    /// Same incarnation as the input session; actor replacement invalidates it.
    pub host_runtime_epoch: Uuid,
    pub snapshot_revision: u64,
    pub input_id: u64,
    pub playback_intent: PlaybackState,
    pub name: String,
    pub player: PlayerState,
    pub sync: ZoneSyncSnapshot,
    pub devices: Vec<DeviceId>,
    /// Last known names of current outputs, keyed by the host's complete device ID.
    #[serde(default)]
    pub output_device_names: HashMap<DeviceId, String>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub output_levels: HashMap<DeviceId, u8>,
    pub members: Vec<ZoneClientMembership>,
    pub caller_capabilities: ZoneCapabilities,
    /// Lightweight directory facts, including names of non-playing Queues.
    /// Queue contents remain windowed; personal browsing is never published.
    pub workspace: super::ZoneQueues,
    /// Complete union of the playing Queue and this observer's browse Queue.
    pub queues: Vec<ZoneQueueVersion>,
    #[serde(default)]
    pub queue_metadata: Option<super::ZoneQueueMetadata>,
    pub cleanup: Vec<ZoneOutputCleanup>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneQueueVersion {
    pub queue_id: MusicListId,
    pub state: ZoneQueueVersionState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ZoneQueueVersionState {
    Available {
        baseline_revision: u64,
        working_order: Option<QueueWorkingOrderMeta>,
    },
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneOutputCleanup {
    pub device_id: DeviceId,
    pub state: ZoneOutputCleanupState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneOutputCleanupState {
    InProgress,
    Unconfirmed,
}

/// NDJSON frames use the same typed result as the owner observation.
pub type ZoneSharedUpdate = Result<ZoneSharedSnapshot, super::ZoneAccessError>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneOverlay {
    pub id: Uuid,
    pub title: String,
    pub can_stop: bool,
}
