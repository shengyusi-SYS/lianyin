use serde::{Deserialize, Serialize};

use crate::structs::{
    music::{MusicId, MusicListEntryId},
    music_list::{MusicList, MusicListId, SortField, SortOrder},
    player_state::{PlaybackOrderMode, QueuePlaybackState, ZoneId},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextSortTieBreaker {
    EntryId,
    BaselineOrder,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextSortDescriptor {
    pub field: SortField,
    pub order: SortOrder,
    pub stable_tie_breaker: TextSortTieBreaker,
    pub rule_key: String,
    pub rule_version: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script_rule: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShuffleBuildDescriptor {
    pub seed: u64,
    pub baseline_revision: u64,
    pub baseline_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkingOrderBuildTarget {
    BaselineMirrored,
    TextSorted(TextSortDescriptor),
    ShuffleGenerated(ShuffleBuildDescriptor),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkingBaseKind {
    #[default]
    DefaultBaseline,
    SortedBaseline,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkingOrderOrigin {
    #[default]
    BaselineMirrored,
    Custom,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WorkingOrderAuthorityState {
    #[default]
    Ready,
    ShufflePending,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueWorkingOrderMeta {
    pub queue_id: MusicListId,
    pub current_epoch: u64,
    pub authority_revision: u64,
    pub origin: WorkingOrderOrigin,
    #[serde(default)]
    pub current_base_kind: WorkingBaseKind,
    pub baseline_revision: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueWorkingOrderSummary {
    pub queue_id: MusicListId,
    pub state: WorkingOrderAuthorityState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<WorkingOrderOrigin>,
    pub baseline_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_build_target: Option<WorkingOrderBuildTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_base_epoch: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum PlaylistMoveTarget {
    Head,
    Tail,
    Before(MusicListEntryId),
    After(MusicListEntryId),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistMoveAuthorityGuard {
    pub queue_id: MusicListId,
    pub working_order_epoch: u64,
    pub authority_revision: u64,
    pub order_mode: PlaybackOrderMode,
    pub working_state: WorkingOrderAuthorityState,
    pub current_base_kind: WorkingBaseKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shuffle_base_kind: Option<WorkingBaseKind>,
}

impl PlaylistMoveAuthorityGuard {
    /// Stable-entry edits may advance the content revision without replacing
    /// the order in which a gesture was started. Receipts still use full identity.
    pub fn has_same_move_context(&self, current: &Self) -> bool {
        self.is_ready_move_authority_binding_valid()
            && current.is_ready_move_authority_binding_valid()
            && self.queue_id == current.queue_id
            && self.working_order_epoch == current.working_order_epoch
            && self.order_mode == current.order_mode
            && self.current_base_kind == current.current_base_kind
            && self.shuffle_base_kind == current.shuffle_base_kind
    }

    pub fn is_ready_move_authority_binding_valid(&self) -> bool {
        if self.working_state != WorkingOrderAuthorityState::Ready {
            return false;
        }

        match self.order_mode {
            PlaybackOrderMode::Sequential => self.shuffle_base_kind.is_none(),
            PlaybackOrderMode::Shuffle => self.shuffle_base_kind.is_some(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaylistEditableAuthoritySnapshot {
    pub guard: PlaylistMoveAuthorityGuard,
}

impl PlaylistEditableAuthoritySnapshot {
    pub fn authority_guard(&self) -> PlaylistMoveAuthorityGuard {
        self.guard.clone()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedZoneWorkspaceItem {
    pub queue_id: MusicListId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedZoneWorkspaceState {
    pub zone_id: ZoneId,
    /// Shared membership/order version; playback restore choices do not advance it.
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub items: Vec<PersistedZoneWorkspaceItem>,
    #[serde(default)]
    pub current_queue_id: Option<MusicListId>,
    #[serde(default)]
    pub last_active_queue_id: Option<MusicListId>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResolvedPlaylistTrackOrderView {
    #[default]
    QueueWorkingOrder,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VisibleOrderSnapshotSource {
    #[default]
    QueueWorkingOrderReady,
    PlaylistQueueWorkingOrder,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPlaylistWindow {
    pub queue_id: MusicListId,
    pub authority: QueueWorkingOrderSummary,
    #[serde(default)]
    pub tracks: Vec<ResolvedPlaylistWindowEntry>,
    pub total_len: u64,
    #[serde(default)]
    pub current_entry_id: Option<MusicListEntryId>,
    #[serde(default)]
    pub current_index: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedPlaylistWindowEntry {
    pub entry_id: MusicListEntryId,
    pub rank: i64,
    pub music_id: MusicId,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneWorkspaceSnapshot {
    pub zone_id: ZoneId,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub queues: Vec<MusicList>,
    #[serde(default)]
    pub current_queue_id: Option<MusicListId>,
    #[serde(default)]
    pub working_order: Option<QueueWorkingOrderSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queue_playback_state: Option<QueuePlaybackState>,
    #[serde(default)]
    pub resolved_view: ResolvedPlaylistTrackOrderView,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        PersistedZoneWorkspaceItem, PersistedZoneWorkspaceState, QueueWorkingOrderMeta, QueueWorkingOrderSummary,
        ResolvedPlaylistTrackOrderView, ShuffleBuildDescriptor, TextSortDescriptor, TextSortTieBreaker,
        WorkingOrderAuthorityState, WorkingOrderBuildTarget, WorkingOrderOrigin,
    };
    use crate::structs::music_list::{SortField, SortOrder};

    #[test]
    fn zone_shared_queue_move_context_survives_content_changes_only() {
        use super::{PlaylistMoveAuthorityGuard, WorkingBaseKind};
        use crate::structs::player_state::PlaybackOrderMode;
        let original = PlaylistMoveAuthorityGuard {
            queue_id: "queue".into(),
            working_order_epoch: 3,
            authority_revision: 5,
            order_mode: PlaybackOrderMode::Sequential,
            working_state: WorkingOrderAuthorityState::Ready,
            current_base_kind: WorkingBaseKind::DefaultBaseline,
            shuffle_base_kind: None,
        };
        let mut appended = original.clone();
        appended.authority_revision = 7;
        assert!(original.has_same_move_context(&appended));
        let mut replaced = appended.clone();
        replaced.working_order_epoch = 4;
        let mut sorted = appended.clone();
        sorted.current_base_kind = WorkingBaseKind::SortedBaseline;
        let mut pending = appended;
        pending.working_state = WorkingOrderAuthorityState::ShufflePending;
        for changed in [replaced, sorted, pending] {
            assert!(!original.has_same_move_context(&changed));
        }
    }

    #[test]
    fn queue_working_order_meta_roundtrips_ready_origin() {
        let meta = QueueWorkingOrderMeta {
            queue_id: "queue-a".to_string(),
            current_epoch: 7,
            authority_revision: 11,
            origin: WorkingOrderOrigin::Custom,
            current_base_kind: super::WorkingBaseKind::SortedBaseline,
            baseline_revision: 3,
        };

        let value = serde_json::to_value(&meta).unwrap();
        let roundtrip: QueueWorkingOrderMeta = serde_json::from_value(value).unwrap();

        assert_eq!(roundtrip, meta);
    }

    #[test]
    fn shuffle_pending_descriptor_roundtrips_seed_and_baseline_binding() {
        let summary = QueueWorkingOrderSummary {
            queue_id: "queue-a".to_string(),
            state: WorkingOrderAuthorityState::ShufflePending,
            current_epoch: Some(2),
            origin: Some(WorkingOrderOrigin::Custom),
            baseline_revision: 9,
            build_generation: Some(11),
            pending_build_target: Some(WorkingOrderBuildTarget::ShuffleGenerated(ShuffleBuildDescriptor {
                seed: 42,
                baseline_revision: 9,
                baseline_len: 128,
            })),
            pending_base_epoch: Some(2),
        };

        let value = serde_json::to_value(&summary).unwrap();
        let roundtrip: QueueWorkingOrderSummary = serde_json::from_value(value).unwrap();

        assert_eq!(roundtrip, summary);
    }

    #[test]
    fn text_sort_descriptor_rule_identity_is_part_of_target() {
        let first = TextSortDescriptor {
            field: SortField::Title,
            order: SortOrder::Asc,
            stable_tie_breaker: TextSortTieBreaker::EntryId,
            rule_key: "multilang-v1".to_string(),
            rule_version: 1,
            locale: Some("zh-CN".to_string()),
            script_rule: Some("bucket-local-key".to_string()),
        };
        let mut second = first.clone();
        second.rule_version = 2;

        assert_ne!(first, second);
    }

    #[test]
    fn resolved_playlist_window_view_does_not_encode_session_id() {
        let value = serde_json::to_value(ResolvedPlaylistTrackOrderView::QueueWorkingOrder).unwrap();

        assert!(!value.to_string().contains("Session"));
        assert!(!value.to_string().contains("session_id"));
    }

    #[test]
    fn persisted_workspace_item_serializes_only_queue_id() {
        let item = PersistedZoneWorkspaceItem {
            queue_id: "queue-a".to_string(),
        };

        let value = serde_json::to_value(&item).unwrap();
        let removed_key = format!("{}_{}", "restorable", "order");

        assert_eq!(value.get("queue_id").and_then(|v| v.as_str()), Some("queue-a"));
        assert!(value.get(removed_key).is_none());
    }

    #[test]
    fn persisted_zone_workspace_state_roundtrips_items_and_current_queue() {
        let state = PersistedZoneWorkspaceState {
            revision: 0,
            zone_id: "zone-a".to_string(),
            items: vec![PersistedZoneWorkspaceItem {
                queue_id: "queue-a".to_string(),
            }],
            current_queue_id: Some("queue-a".to_string()),
            last_active_queue_id: None,
        };

        let value = serde_json::to_value(&state).unwrap();
        let roundtrip: PersistedZoneWorkspaceState = serde_json::from_value(value).unwrap();

        assert_eq!(roundtrip, state);
    }

    #[test]
    fn persisted_zone_workspace_state_missing_last_active_queue_defaults_to_none() {
        let payload = json!({
            "zone_id": "zone-a",
            "items": [],
            "current_queue_id": "queue-a"
        });

        let state: PersistedZoneWorkspaceState = serde_json::from_value(payload).unwrap();

        assert_eq!(state.last_active_queue_id, None);
    }
}
