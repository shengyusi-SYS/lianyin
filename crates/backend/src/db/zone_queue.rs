//! Atomic Queue edit facade. Runtime session admission remains owned by the Zone Actor.

use anyhow::Result;
use lianyin_share::structs::{
    music::{MusicId, MusicListEntryId, MusicMeta},
    resource::ResourceReadCandidate,
    zone_control::ZoneQueueEntrySources,
};
use lianyin_share::{
    EndpointId,
    structs::zone_control::{
        ZoneEditError, ZoneEditOperationId, ZoneQueueCopyState, ZoneQueueEditReceipt, ZoneQueueEditRequest,
        ZoneQueueReadVersion, ZoneQueueRef, ZoneQueueSubmissionEntry,
    },
};
use std::collections::HashMap;

use super::AppDb;

#[derive(Debug)]
pub(crate) struct QueueEditSubmission {
    pub receipt: ZoneQueueEditReceipt,
    pub newly_processed: bool,
    /// Newly committed adoption/identity changes; never replayed with a receipt.
    pub localization: Option<super::RemoteMusicLocalizationResult>,
}

pub(crate) struct QueueContentSnapshot {
    pub version: ZoneQueueReadVersion,
    pub entry_ids: Vec<MusicListEntryId>,
    pub entries: Vec<ZoneQueueSubmissionEntry>,
    pub copy_state: Option<ZoneQueueCopyState>,
}

pub(crate) struct ZoneQueueSourceMusic {
    pub requested_music_id: MusicId,
    pub meta: MusicMeta,
    pub candidates: Vec<ResourceReadCandidate>,
    pub origins: HashMap<i64, lianyin_share::structs::resource::CatalogEntryOrigin>,
}

impl AppDb {
    pub(crate) fn read_zone_queue_source_music(&self, ids: &[MusicId]) -> Result<Vec<ZoneQueueSourceMusic>> {
        self.sqlite.read_zone_queue_source_music(ids)
    }

    pub(crate) fn replace_list_submission_tx(
        &self,
        list: &lianyin_share::structs::music_list::MusicList,
        content: &lianyin_share::structs::zone_control::ZoneQueueSubmission,
        local_endpoint: EndpointId,
    ) -> Result<()> {
        self.sqlite.replace_list_submission_tx(list, content, local_endpoint)
    }

    pub(crate) fn reuse_or_replace_queue_tx(
        &self,
        list: &lianyin_share::structs::music_list::MusicList,
        content: &lianyin_share::structs::zone_control::ZoneQueueSubmission,
        local_endpoint: EndpointId,
        policy: lianyin_share::structs::zone_control::SourceQueueReusePolicy,
    ) -> Result<()> {
        self.sqlite
            .store_submission_tx(list, content, local_endpoint, Some(policy))
    }

    pub(crate) fn browsed_track_occurrence(
        &self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
        music: &MusicId,
        member: Option<i64>,
    ) -> Result<Option<(ZoneQueueRef, MusicListEntryId)>> {
        let Some(queue_id) = self.get_zone_browse_queue(target)? else {
            return Ok(None);
        };
        let source = ZoneQueueRef {
            target: target.clone(),
            queue_id,
        };
        Ok(self
            .sqlite
            .ordinary_queue_occurrence(&source, music, member)?
            .map(|id| (source, id)))
    }

    pub(crate) fn read_list_submission_entries(
        &self,
        list_id: &str,
    ) -> Result<
        Vec<(
            MusicListEntryId,
            lianyin_share::structs::zone_control::ZoneQueueSubmissionEntry,
        )>,
    > {
        self.sqlite.read_list_submission_entries(list_id)
    }

    pub(crate) fn localize_queue_submission_summaries(
        &self,
        endpoint_id: &str,
        inputs: &[super::RemoteMusicLocalizationInput],
        entries: &mut [ZoneQueueSubmissionEntry],
    ) -> Result<super::RemoteMusicLocalizationResult> {
        self.sqlite
            .localize_queue_submission_summaries(endpoint_id, inputs, entries)
    }

    pub(crate) fn read_queue_submission_entries(
        &self,
        request: &lianyin_share::structs::zone_control::ZoneQueueContentRequest,
    ) -> Result<QueueContentSnapshot> {
        self.sqlite.read_queue_submission_entries(request)
    }

    pub(crate) fn get_queue_entry_sources(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
    ) -> Result<HashMap<MusicListEntryId, ZoneQueueEntrySources>> {
        self.sqlite.get_queue_entry_sources(queue_id, entry_ids)
    }

    pub(crate) fn commit_zone_queue_edit(
        &self,
        caller: EndpointId,
        request: &ZoneQueueEditRequest,
        admission_error: Option<ZoneEditError>,
    ) -> Result<QueueEditSubmission> {
        self.json.with_hosted_zone(&request.queue.target, caller, |member| {
            if let Some(member) = member {
                anyhow::ensure!(
                    member.membership_id == request.operation_id.session.membership_id,
                    ZoneEditError::SessionInvalid
                );
            }
            let admission_error = if member.is_some_and(|member| {
                !member.capabilities.allows(match request.edit {
                    lianyin_share::structs::zone_control::ZoneQueueEdit::SetPlaybackOrder { .. } => {
                        lianyin_share::structs::permission::Permissions::ZONE_TRANSPORT
                    }
                    _ => lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT,
                })
            }) {
                Some(lianyin_share::structs::zone_control::ZoneAccessError::CapabilityDenied.into())
            } else {
                admission_error
            };
            self.sqlite.commit_zone_queue_edit(caller, request, admission_error)
        })
    }

    pub(crate) fn queue_edit_result(
        &self,
        caller: EndpointId,
        queue: &ZoneQueueRef,
        operation: ZoneEditOperationId,
    ) -> Result<ZoneQueueEditReceipt> {
        // Historical receipts remain readable after a host restart, under the
        // caller's current read membership. Never use this query to admit writes.
        self.json.with_hosted_zone(&queue.target, caller, |_| {
            self.sqlite.queue_edit_result(caller, queue, operation)
        })
    }
}
