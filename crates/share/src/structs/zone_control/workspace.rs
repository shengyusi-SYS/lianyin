//! Shared Queue membership/order, separate from editing a Queue's entries.
use serde::{Deserialize, Serialize};

use super::{
    ZoneEditError, ZoneEditInputFailure, ZoneEditOperationId, ZoneQueueCopyState, ZoneQueueInfo, ZoneQueueReadVersion,
    ZoneQueueSubmission, ZoneTarget,
};
use crate::structs::{invoke::QueueMutationIssue, music::MusicListEntryId};

/// The browsing scope that produced a playback Queue, independent of the
/// selected song and of the provider chosen for its audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneQueueSource {
    pub endpoint_id: crate::EndpointId,
    pub source_type: crate::structs::music_list::SourceType,
    pub source_filter: serde_json::Value,
    pub reuse_policy: SourceQueueReusePolicy,
}

impl ZoneQueueSource {
    /// Normalize a browsing client's remote scope to its actual source endpoint.
    pub fn from_scope(
        mut endpoint_id: crate::EndpointId,
        mut source_type: crate::structs::music_list::SourceType,
        mut source_filter: serde_json::Value,
        reuse_policy: SourceQueueReusePolicy,
    ) -> Result<Self, super::ZoneAccessError> {
        use crate::structs::music_list::SourceType;
        if !source_filter.is_object() {
            return Err(super::ZoneAccessError::InvalidRequest);
        }
        let remote_library = source_type.is_remote_library_family();
        let pointer = match source_type {
            SourceType::RemoteLibraryBrowseMirror | SourceType::RemoteLibraryWorkspaceSnapshot => Some("/endpoint_id"),
            SourceType::Album | SourceType::Artist => Some("/catalog/scope/endpoint_id"),
            SourceType::Explicit
                if source_filter.get("purpose").and_then(|value| value.as_str()) == Some("PlaybackContext") =>
            {
                Some("/endpoint_id")
            }
            _ => None,
        };
        if let Some(pointer) = pointer {
            let remote = source_filter
                .pointer(pointer)
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
                .map(str::to_owned);
            if let Some(remote) = remote {
                endpoint_id = remote.parse().map_err(|_| super::ZoneAccessError::InvalidRequest)?;
                if remote_library {
                    source_filter
                        .as_object_mut()
                        .expect("checked source object")
                        .remove("endpoint_id");
                    source_type = SourceType::Library;
                } else if pointer == "/endpoint_id" {
                    source_filter["endpoint_id"] = serde_json::Value::String(String::new());
                } else if let Some(value) = source_filter.pointer_mut(pointer) {
                    *value = serde_json::Value::Null;
                }
            } else if remote_library {
                return Err(super::ZoneAccessError::InvalidRequest);
            }
        }
        Ok(Self {
            endpoint_id,
            source_type,
            source_filter,
            reuse_policy,
        })
    }

    /// Preserve native local scopes; foreign scopes describe materialized
    /// snapshots and must never query a same-named library on the Queue host.
    pub fn queue_scope(
        &self,
        host: crate::EndpointId,
    ) -> Result<(crate::structs::music_list::SourceType, serde_json::Value), super::ZoneAccessError> {
        use crate::structs::music_list::SourceType;
        if !self.source_filter.is_object() {
            return Err(super::ZoneAccessError::InvalidRequest);
        }
        if self.endpoint_id == host {
            return Ok((self.source_type.clone(), self.source_filter.clone()));
        }
        if self.source_type == SourceType::Library {
            let mut filter = self.source_filter.clone();
            filter["endpoint_id"] = self.endpoint_id.to_string().into();
            return Ok((SourceType::RemoteLibraryWorkspaceSnapshot, filter));
        }
        Ok((
            SourceType::Explicit,
            serde_json::json!({
                "zone_source": {
                    "endpoint_id": self.endpoint_id,
                    "source_type": self.source_type,
                    "source_filter": self.source_filter,
                }
            }),
        ))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceQueueReusePolicy {
    SameMembers,
    SameBaselineSequence,
    /// Keep existing occurrence IDs and append newly opened audio links.
    AppendMissing,
}

impl SourceQueueReusePolicy {
    /// Map the incoming sequence to the existing baseline. Repeated
    /// occurrences consume old entries in order, independently of shuffle.
    pub fn matched_indices<T: Eq + std::hash::Hash>(self, snapshot: &[T], source: &[T]) -> Option<Vec<usize>> {
        if snapshot.len() != source.len() {
            return None;
        }
        if snapshot == source {
            return Some((0..source.len()).collect());
        }
        if self != Self::SameMembers {
            return None;
        }
        let mut available = std::collections::HashMap::new();
        for (index, key) in snapshot.iter().enumerate().rev() {
            available.entry(key).or_insert_with(Vec::new).push(index);
        }
        source.iter().map(|key| available.get_mut(key)?.pop()).collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum ZoneWorkspaceEdit {
    Create {
        name: String,
        content: ZoneQueueSubmission,
        #[serde(default)]
        copy_state: Option<ZoneQueueCopyState>,
        /// None creates an independent Queue, including explicit copies.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<ZoneQueueSource>,
    },
    Move {
        queue_id: String,
        /// None appends to the shared workspace.
        before_queue_id: Option<String>,
    },
    Delete {
        queue_id: String,
    },
    DeleteOthers {
        keep_queue_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneWorkspaceEditRequest {
    pub target: ZoneTarget,
    pub operation_id: ZoneEditOperationId,
    pub expected_revision: u64,
    pub edit: ZoneWorkspaceEdit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ZoneWorkspaceEditResultRequest {
    pub target: ZoneTarget,
    pub operation_id: ZoneEditOperationId,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneWorkspaceEditCommit {
    pub revision: u64,
    pub changed: bool,
    /// Actual committed deletions, retained even after the Queues are gone.
    pub deleted_queue_ids: Vec<String>,
    /// The actual prepared Queue: created, or reused when Create has a source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_queue: Option<ZoneCreatedQueue>,
}

/// The committed identities, also returned when a creation receipt is replayed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneCreatedQueue {
    pub queue: ZoneQueueInfo,
    pub version: ZoneQueueReadVersion,
    pub entry_ids: Vec<MusicListEntryId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ZoneWorkspaceEditReceipt {
    pub target: ZoneTarget,
    pub operation_id: ZoneEditOperationId,
    pub result: Result<ZoneWorkspaceEditCommit, ZoneEditError>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ZoneWorkspaceEditOutcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_sharing: Option<super::ZoneSourceSharingHint>,
    pub receipt: ZoneWorkspaceEditReceipt,
    pub issues: Vec<QueueMutationIssue>,
    pub superseded_zones: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
#[error("{failure}")]
pub struct ZoneWorkspaceEditAttemptError {
    pub target: ZoneTarget,
    pub operation_id: Option<ZoneEditOperationId>,
    pub failure: ZoneEditInputFailure,
}
