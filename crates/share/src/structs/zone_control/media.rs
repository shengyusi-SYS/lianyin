//! Zone-scoped reads retain host entry identity without importing a catalog.
use super::ZoneTarget;
use crate::structs::music_list::{SortField, SortOrder};
use crate::structs::{
    invoke::PlaylistTrackEntry, lyrics::MusicLyrics, music::MusicListEntryId, playlist_order::QueueWorkingOrderMeta,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ZoneEntryRef {
    pub target: ZoneTarget,
    pub queue_id: String,
    pub entry_id: MusicListEntryId,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ZoneQueueRef {
    pub target: ZoneTarget,
    pub queue_id: String,
}

/// This client's current views. The backend independently observes its selected
/// playback target; closing a view never stops that background observation.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneViewInterests {
    pub generation: u64,
    pub queue: Option<ZoneQueueRef>,
    /// Displayed entries and their bounded surrounding metadata window (<=256).
    /// Empty without a mounted Queue view; not the entire retained Queue.
    #[serde(default)]
    pub queue_entries: Vec<MusicListEntryId>,
    /// All displayed cards and details, keyed by the complete host + Zone identity.
    pub targets: Vec<ZoneTarget>,
}

impl ZoneViewInterests {
    /// UI observations can compare borrowed targets before taking ownership.
    pub fn normalize_targets<T: std::borrow::Borrow<ZoneTarget> + Eq>(targets: &mut Vec<T>) {
        targets.sort_unstable_by(|a, b| {
            let (a, b) = (a.borrow(), b.borrow());
            a.host_endpoint_id
                .cmp(&b.host_endpoint_id)
                .then_with(|| a.zone_id.cmp(&b.zone_id))
        });
        targets.dedup();
    }

    /// A stable representation makes equivalent UI demands reuse the same runs.
    pub fn normalize(&mut self) {
        Self::normalize_targets(&mut self.targets);
        self.queue_entries.sort();
        self.queue_entries.dedup();
        self.queue_entries.truncate(256);
        if self.queue.is_none() {
            self.queue_entries.clear();
        }
    }
}

/// Host-owned Queue directory; personal browsing is never part of this response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneQueues {
    pub target: ZoneTarget,
    pub revision: u64,
    pub queues: Vec<ZoneQueueInfo>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneQueueInfo {
    pub id: String,
    pub name: String,
}

/// Existing content/order identities, including an empty Queue with no order yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneQueueReadVersion {
    pub baseline_revision: u64,
    pub working_order: Option<QueueWorkingOrderMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneQueueWindow {
    /// Active baseline descriptor, captured with the rows and read version.
    pub sort_field: SortField,
    pub sort_order: SortOrder,
    pub target: ZoneTarget,
    pub queue_id: String,
    pub version: ZoneQueueReadVersion,
    /// Order conditions captured in the same SQLite snapshot as the rows.
    #[serde(default)]
    pub editable_authority: Option<crate::structs::playlist_order::PlaylistEditableAuthoritySnapshot>,
    #[serde(default)]
    pub metadata_revision: u64,
    #[serde(default)]
    pub metadata_epoch: uuid::Uuid,
    pub resume_entry_id: Option<MusicListEntryId>,
    pub items: Vec<PlaylistTrackEntry>,
    pub total: u64,
    pub has_more: bool,
}

/// Adopted host display data only; entry/order/source bindings stay untouched.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneEntryMetadata {
    pub entry_id: MusicListEntryId,
    pub music: crate::structs::music::MusicMeta,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneQueueMetadata {
    pub queue_id: String,
    pub epoch: uuid::Uuid,
    pub revision: u64,
    pub entries: Vec<ZoneEntryMetadata>,
}

/// Success means the exact content hash is available in the existing cover cache.
/// Errors never imply that the adopted cover has been cleared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneEntryCover {
    pub entry: ZoneEntryRef,
    pub cover_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneEntryLyrics {
    pub entry: ZoneEntryRef,
    /// IDs and upstream authentication facts remain in the host's namespace.
    pub lyrics: MusicLyrics,
}

/// Reader-only failures; control admission retains its existing error contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum ZoneMediaError {
    #[error(transparent)]
    Access(#[from] super::ZoneAccessError),
    #[error("Zone Queue entry no longer exists")]
    EntryMissing,
    #[error("adopted entry media is unavailable")]
    SourceUnavailable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multizone_observation_interests_wire_uses_complete_targets_and_window() {
        let a = super::super::test_target("a");
        let b = super::super::test_target("b");
        let remote = ZoneTarget {
            zone_id: "a".into(),
            host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                .parse()
                .unwrap(),
        };
        let entry: MusicListEntryId = uuid::Uuid::from_u128(1).into();
        let mut views = ZoneViewInterests {
            generation: 8,
            targets: vec![b.clone(), a.clone(), remote.clone(), a.clone()],
            queue: Some(ZoneQueueRef {
                target: a.clone(),
                queue_id: "queue".into(),
            }),
            queue_entries: vec![entry.clone(), entry.clone()],
        };
        views.normalize();
        assert_eq!(views.targets, vec![remote, a, b]);
        assert_eq!(views.queue_entries, vec![entry]);
        let wire = serde_json::to_value(&views).unwrap();
        assert!(wire.get("details").is_none());
        assert_eq!(serde_json::from_value::<ZoneViewInterests>(wire).unwrap(), views);
        views.queue = None;
        views.normalize();
        assert!(views.queue_entries.is_empty());
    }
}
