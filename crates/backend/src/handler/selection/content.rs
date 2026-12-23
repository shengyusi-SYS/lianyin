//! Content capture follows selection admission. Queue writes retain their own
//! receipts; completion only continues the host's original playback intent.
use super::*;
use lianyin_share::structs::{
    invoke::{GetZoneQueueWindowInvoke, GetZoneQueuesInvoke, PlaybackAuthorityGuard},
    zone_control::*,
};

#[cfg(not(feature = "local-preview"))]
mod remote;

impl SelectionInput {
    pub(super) fn guard(&self) -> &PlaybackAuthorityGuard {
        match self {
            Self::Music(params) => &params.guard,
            Self::Musiclist(params) => &params.guard,
            Self::Library(params) => &params.guard,
            Self::Playlist(params) => &params.guard,
            Self::Audio(params) => &params.guard,
            Self::File(params) => &params.guard,
        }
    }
}

impl Handler {
    pub(in crate::handler) async fn submit_selection_content(
        &self,
        input: &SelectionInput,
    ) -> Result<(ZoneEntryRef, Option<ZoneSourceSharingHint>)> {
        let (name, content, selected_index, source) = match input {
            SelectionInput::Music(params) => self.collect_music_selection_content(params).await?,
            SelectionInput::Musiclist(params) => {
                self.collect_musiclist_selection_content(&params.musiclist_id, None)?
            }
            SelectionInput::Library(params) => self.collect_library_selection_content(params).await?,
            SelectionInput::Playlist(params) => self.collect_playlist_selection_content(params).await?,
            SelectionInput::Audio(params) => self.collect_audio_selection_content(params).await?,
            SelectionInput::File(params) => self.file_selection_content(params)?,
        };
        let guard = input.guard();
        let target = guard.target.clone();
        let directory = self
            .get_zone_queues(GetZoneQueuesInvoke { target: target.clone() })
            .await?
            .directory;
        let outcome = self
            .edit_zone_workspace(
                target.clone(),
                guard.remote,
                directory.revision,
                ZoneWorkspaceEdit::Create {
                    source: Some(source),
                    name,
                    content,
                    copy_state: None,
                },
            )
            .await?;
        let source_sharing = outcome.source_sharing;
        let selected = (|| -> Result<ZoneEntryRef> {
            let commit = outcome.receipt.result?;
            let created = commit.created_queue.ok_or(ZoneAccessError::InvalidRequest)?;
            let entry_id = created
                .entry_ids
                .get(selected_index)
                .cloned()
                .ok_or(ZoneAccessError::InvalidRequest)?;
            Ok(ZoneEntryRef {
                target,
                queue_id: created.queue.id,
                entry_id,
            })
        })()
        .map_err(|error| match &source_sharing {
            Some(hint) => error.context(hint.clone()),
            None => error,
        })?;
        Ok((selected, source_sharing))
    }

    /// The file the user picked is separate from the endpoint's offers.
    /// A private cache contributes its digest, never an exported instance.
    fn file_selection_content(
        &self,
        params: &PlayResourceFileInvoke,
    ) -> Result<(String, ZoneQueueSubmission, usize, ZoneQueueSource)> {
        use lianyin_share::structs::{invoke::ResourceFileTarget, music_list::SourceType, sharing::RemoteSource};
        let (id, file, purpose) = match &params.file {
            ResourceFileTarget::Cache(file) => (
                self.db.verify_cached_audio(file)?,
                ZoneSelectedFile::Content(file.content_key.clone()),
                "audio_cache",
            ),
            ResourceFileTarget::Library {
                original_id,
                observation,
            } => {
                let candidate = self
                    .db
                    .resolve_music_resources(original_id)?
                    .into_iter()
                    .find(|c| c.observation == Some(*observation))
                    .ok_or(ZoneAccessError::StaleRevision)?;
                let file = if let Some(key) = candidate.content_key {
                    ZoneSelectedFile::Content(key)
                } else {
                    let version = observation.file_version;
                    anyhow::ensure!(
                        version.modified_ns.is_some_and(|ns| ns > 0),
                        ZoneAccessError::StaleRevision
                    );
                    ZoneSelectedFile::Instance {
                        source: RemoteSource {
                            endpoint_id: self.local_endpoint_id().to_string(),
                            remote_id: original_id.clone(),
                        },
                        instance_id: observation.instance_id,
                        version,
                    }
                };
                (original_id.clone(), file, "resource_file")
            }
        };
        let source = ZoneQueueSource::from_scope(
            self.local_endpoint_id().parse()?,
            SourceType::Explicit,
            serde_json::json!({"purpose": purpose}),
            SourceQueueReusePolicy::SameBaselineSequence,
        )?;
        let member = self.selected_member(&id, params.selection.as_ref())?;
        let mut entry = ZoneQueueSubmissionEntry::track(id, member);
        entry.file = Some(file);
        Ok((
            params.queue_name.clone(),
            self.prepare_zone_queue_submission(vec![entry])?,
            0,
            source,
        ))
    }

    async fn collect_playlist_selection_content(
        &self,
        params: &PlayPlaylistInvoke,
    ) -> Result<(String, ZoneQueueSubmission, usize, ZoneQueueSource)> {
        let window = self
            .get_zone_queue_window(GetZoneQueueWindowInvoke {
                after_entry_id: None,
                target: params.source.target.clone(),
                queue_id: params.source.queue_id.clone(),
                offset: 0,
                limit: 1,
                expected_version: params.expected_version.clone(),
            })
            .await?;
        let selected = params
            .entry_id
            .clone()
            .or(window.resume_entry_id)
            .ok_or(ZoneCommandError::StaleEntry)?;
        let name = self
            .get_zone_queues(GetZoneQueuesInvoke {
                target: params.source.target.clone(),
            })
            .await?
            .directory
            .queues
            .into_iter()
            .find(|queue| queue.id == params.source.queue_id)
            .ok_or(ZoneAccessError::InvalidRequest)?
            .name;
        let source = ZoneQueueSource::from_scope(
            params.source.target.host_endpoint_id,
            lianyin_share::structs::music_list::SourceType::Explicit,
            serde_json::json!({"zone_id": params.source.target.zone_id, "queue_id": params.source.queue_id}),
            SourceQueueReusePolicy::SameBaselineSequence,
        )?;
        let (name, content, selected_index) = self
            .collect_queue_selection_content(name, params.source.clone(), Some(window.version), Some(selected))
            .await?;
        Ok((name, content, selected_index, source))
    }

    pub(super) async fn accept_local_queue_content_selection(
        &self,
        input: SelectionInput,
        input_id: u64,
    ) -> Result<PlaybackReceipt> {
        use crate::music_player::selection::{SelectionContent, SelectionContentId};
        let captured = input.guard();
        let target = captured.target.clone();
        self.require_control_authority_for_playback_action(&target.zone_id, "play")
            .await?;
        let id = SelectionContentId::Local(input_id);
        let request = SelectionContent::into_request(
            id,
            crate::music_player::input_authority::InputAuthority::LocalSelection {
                revision: captured.control_authority_revision,
            },
            None,
        );
        self.music_player_controller
            .select_track(target.zone_id.clone(), request)
            .await?;
        self.music_player_controller.finish_dispatch_admission();
        // The same workspace transaction atomically creates and registers the
        // Queue. Cancellation affects playback, never repeats or undoes this edit.
        let selected = self.submit_selection_content(&input).await;
        let prepared = match &selected {
            Ok((entry, _)) => self
                .existing_entry_selection(target.zone_id.clone(), entry.queue_id.clone(), entry.entry_id.clone())
                .map_err(|error| selection_content_error(&error)),
            Err(error) => Err(selection_content_error(error)),
        };
        let completed = self
            .music_player_controller
            .complete_zone_content(target.zone_id.clone(), id, prepared)
            .await;
        selected?;
        completed?;
        Ok(PlaybackReceipt::Prepared {
            zone_id: target.zone_id,
        })
    }
}

fn selection_content_error(error: &anyhow::Error) -> ZoneCommandError {
    if let Some(error) = error.downcast_ref::<ZoneCommandError>() {
        return *error;
    }
    if let Some(error) = error.downcast_ref::<ZoneAccessError>() {
        return (*error).into();
    }
    match error.downcast_ref::<ZoneEditError>() {
        Some(ZoneEditError::Access(error)) => (*error).into(),
        Some(ZoneEditError::SessionInvalid) => ZoneCommandError::SessionInvalid,
        _ => ZoneAccessError::InvalidRequest.into(),
    }
}
