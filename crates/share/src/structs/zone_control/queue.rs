//! Queue editing shares the input session, but commits through the Queue's
//! transaction rather than the playback acceptance cache.

use serde::{Deserialize, Serialize};

use super::{ZoneEditError, ZoneEditInputFailure, ZoneEditOperationId, ZoneQueueReadVersion, ZoneQueueRef};
use crate::structs::{
    audio_input::QueueAudioSource,
    invoke::{QueueInsertPosition, QueueMutationIssue},
    music::{CoverHash, MusicId, MusicListEntryId},
    music_list::{SortField, SortOrder},
    player_state::PlaybackOrderMode,
    playlist_order::{PlaylistMoveAuthorityGuard, PlaylistMoveTarget, WorkingBaseKind, WorkingOrderOrigin},
    request::SharedMusicSummary,
    resource::{CatalogEntryOrigin, FileContentKey, ResourceFileVersion, ResourceInstanceId, ResourceReadConstraint},
    sharing::RemoteSource,
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ZoneQueueEdit {
    /// Import an ordered snapshot into one existing Queue in a single edit.
    Receive {
        expected_version: ZoneQueueReadVersion,
        content: ZoneQueueSubmission,
        state: Box<ZoneQueueCopyState>,
        append: bool,
    },
    Append {
        content: ZoneQueueSubmission,
        position: QueueInsertPosition,
    },
    Sort {
        expected_version: ZoneQueueReadVersion,
        sort_field: SortField,
        sort_order: SortOrder,
    },
    SetPlaybackOrder {
        expected_version: ZoneQueueReadVersion,
        mode: PlaybackOrderMode,
    },
    Remove {
        entry_id: MusicListEntryId,
    },
    Rename {
        expected_name: String,
        name: String,
    },
    Move {
        entry_id: MusicListEntryId,
        target: PlaylistMoveTarget,
        context: PlaylistMoveAuthorityGuard,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueEditRequest {
    pub queue: ZoneQueueRef,
    pub operation_id: ZoneEditOperationId,
    pub edit: ZoneQueueEdit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueEditResultRequest {
    pub queue: ZoneQueueRef,
    pub operation_id: ZoneEditOperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneQueueEditCommit {
    /// None only when this edit deleted the Queue.
    pub version: Option<ZoneQueueReadVersion>,
    pub changed: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inserted_entries: Vec<MusicListEntryId>,
}

/// A retained terminal result describes the database commit, including a
/// semantic rejection. It does not claim that projection or playback succeeded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneQueueEditReceipt {
    pub queue: ZoneQueueRef,
    pub operation_id: ZoneEditOperationId,
    pub result: Result<ZoneQueueEditCommit, ZoneEditError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneQueueEditOutcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sharing: Option<super::ZoneSourceSharingHint>,
    pub receipt: ZoneQueueEditReceipt,
    pub issues: Vec<QueueMutationIssue>,
    pub superseded_zones: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
pub struct ZoneQueueEditAttemptError {
    pub queue: ZoneQueueRef,
    pub operation_id: Option<ZoneEditOperationId>,
    pub failure: ZoneEditInputFailure,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueSourceReference {
    pub source: RemoteSource,
    pub resource: ResourceReadConstraint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneQueueDirectCandidateKind {
    File,
    External,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueDirectCandidate {
    pub kind: ZoneQueueDirectCandidateKind,
    /// A direct candidate must identify a resource instance at submission.
    pub resource: ResourceReadConstraint,
}

/// A user-selected file. Resource offers alone are never a file lock.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum ZoneSelectedFile {
    Content(FileContentKey),
    Instance {
        source: RemoteSource,
        instance_id: ResourceInstanceId,
        version: ResourceFileVersion,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueEntrySources {
    pub submitter: RemoteSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ZoneSelectedFile>,
    pub direct_candidates: Vec<ZoneQueueDirectCandidate>,
    pub original_sources: Vec<ZoneQueueSourceReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_source: Option<QueueAudioSource>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueSubmissionEntry {
    /// Read in the local catalog. Peers can only submit the original evidence.
    #[serde(skip)]
    pub local_member_id: Option<i64>,
    /// Only the selected original from the permitted summary, never a local group.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<CatalogEntryOrigin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<ZoneSelectedFile>,
    pub music_id: MusicId,
    pub direct_candidates: Vec<ZoneQueueDirectCandidate>,
    pub original_sources: Vec<ZoneQueueSourceReference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_source: Option<QueueAudioSource>,
}

impl ZoneQueueSubmissionEntry {
    pub fn track(music_id: MusicId, local_member_id: Option<i64>) -> Self {
        Self {
            music_id,
            local_member_id,
            origin: None,
            file: None,
            direct_candidates: Vec::new(),
            original_sources: Vec::new(),
            audio_source: None,
        }
    }

    pub fn source_binding(&self, submitter: &str) -> ZoneQueueEntrySources {
        ZoneQueueEntrySources {
            file: self.file.clone(),
            submitter: RemoteSource {
                endpoint_id: submitter.to_owned(),
                remote_id: self.music_id.clone(),
            },
            direct_candidates: self.direct_candidates.clone(),
            original_sources: self.original_sources.clone(),
            audio_source: self.audio_source.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueSubmission {
    pub summaries: Vec<SharedMusicSummary>,
    pub entries: Vec<ZoneQueueSubmissionEntry>,
}

/// Read selected occurrences for an explicit copy, save or new submission.
/// This is scoped to a shared Queue, not a provider's private catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneQueueContentRequest {
    pub queue: ZoneQueueRef,
    pub read: ZoneQueueContentRead,
    pub expected_version: Option<ZoneQueueReadVersion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneQueueContent {
    pub queue: ZoneQueueRef,
    pub entry_ids: Vec<MusicListEntryId>,
    pub version: ZoneQueueReadVersion,
    pub submission: ZoneQueueSubmission,
    pub copy_state: Option<ZoneQueueCopyState>,
}

/// Copy reads the default baseline and all order/recovery state in one snapshot.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ZoneQueueContentRead {
    Entries { entry_ids: Vec<MusicListEntryId> },
    CopySnapshot,
}

/// IDs refer to the submission's default-baseline occurrences, never MusicIds.
/// Source epochs and revisions are deliberately not transferred to the target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueCopyState {
    pub name: String,
    /// Immutable cache key, not a path or a promise that bytes were transferred.
    pub cover: CoverHash,
    pub entry_ids: Vec<MusicListEntryId>,
    pub working_entry_ids: Vec<MusicListEntryId>,
    pub origin: WorkingOrderOrigin,
    pub base_kind: WorkingBaseKind,
    pub sorted: Option<ZoneQueueCopySorted>,
    pub order_mode: PlaybackOrderMode,
    pub current_entry_id: Option<MusicListEntryId>,
    pub last_entry_id: Option<MusicListEntryId>,
    pub shuffle_seed: Option<u64>,
    pub shuffle_base_kind: Option<WorkingBaseKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueCopySorted {
    pub entry_ids: Vec<MusicListEntryId>,
    pub sort_field: SortField,
    pub sort_order: SortOrder,
}

/// Local submitting-client advisory, independent of the committed edit and playback.
/// Missing facts are unknown; this describes only positively observed missing conditions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[error("Submitted local sources may not be readable by {host_name}")]
pub struct ZoneSourceSharingHint {
    pub target: super::ZoneTarget,
    pub host_name: String,
    pub missing_permissions: bool,
    pub unshared_music_count: usize,
}
