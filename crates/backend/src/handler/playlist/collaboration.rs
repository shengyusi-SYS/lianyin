//! Shared edits use the original per-Queue publication permit and refresh path.

use super::*;
use crate::music_player::types::ZoneQueueEditInput;
#[cfg(not(feature = "local-preview"))]
use lianyin_share::EndpointId;
use lianyin_share::structs::zone_control::*;

impl Handler {
    pub(super) async fn edit_zone_queue(
        &self,
        queue: ZoneQueueRef,
        remote: Option<lianyin_share::structs::invoke::RemoteZonePlaybackAuthority>,
        edit: ZoneQueueEdit,
    ) -> Result<ZoneQueueEditOutcome> {
        let local = queue.target.host_endpoint_id.to_string() == self.local_endpoint_id();
        Self::check_zone_input_target(local, remote)?;
        #[cfg(not(feature = "local-preview"))]
        if let Some(remote) = remote {
            let direct_music_ids = match &edit {
                ZoneQueueEdit::Append { content, .. } | ZoneQueueEdit::Receive { content, .. } => {
                    Self::direct_submission_music_ids(content)
                }
                _ => Vec::new(),
            };
            let api = self.endpoint_or_err()?.request_api();
            let ticket = self
                .db
                .with_zone_playback_membership(&queue.target, remote.membership_id, || {
                    api.register_zone_queue_edit(queue.clone(), remote.host_runtime_epoch, remote.membership_id, edit)
                })?;
            self.music_player_controller.finish_dispatch_admission();
            let mut outcome = api.send_zone_queue_edit(ticket, &self.db, None).await?;
            // Never trust a remote host to calculate this client's sharing facts.
            outcome.source_sharing = outcome
                .receipt
                .result
                .is_ok()
                .then(|| self.zone_source_sharing_hint(&queue.target, &direct_music_ids))
                .flatten();
            if let Some(hint) = &outcome.source_sharing {
                self.emit_sender.source_sharing_hint(hint.clone()).await;
            }
            return Ok(outcome);
        }
        self.music_player_controller.finish_dispatch_admission();
        self.commit_hosted_queue_edit(ZoneQueueEditInput::Local { queue, edit })
            .await
    }

    pub(crate) async fn commit_hosted_queue_edit(&self, input: ZoneQueueEditInput) -> Result<ZoneQueueEditOutcome> {
        let queue = input.queue().clone();
        anyhow::ensure!(
            queue.target.host_endpoint_id.to_string() == self.local_endpoint_id(),
            ZoneAccessError::InvalidRequest
        );
        let edit = match &input {
            ZoneQueueEditInput::Local { edit, .. } => edit,
            ZoneQueueEditInput::Remote { request, .. } => &request.edit,
        };
        let removed_entry = match edit {
            ZoneQueueEdit::Remove { entry_id } => Some(entry_id.clone()),
            _ => None,
        };
        let writes_content = matches!(edit, ZoneQueueEdit::Append { .. } | ZoneQueueEdit::Receive { .. });
        // A replacement removes the old cursor. ResumeEntry will load the new
        // order. RefreshQueue can only preserve an existing occurrence.
        let replaces_queue = matches!(edit, ZoneQueueEdit::Receive { append: false, .. });
        #[cfg(test)]
        let playback_order = matches!(edit, ZoneQueueEdit::SetPlaybackOrder { .. });
        let changes_order = writes_content
            || matches!(
                edit,
                ZoneQueueEdit::Move { .. } | ZoneQueueEdit::Sort { .. } | ZoneQueueEdit::SetPlaybackOrder { .. }
            );
        let mut permit = self
            .queue_working_order_runtime
            .acquire_publication_permit(&queue.queue_id)
            .await;
        // Session replacement is fenced by the existing Zone turn; current
        // membership, capability and Queue ownership are checked inside AppDb.
        let admission_error = if changes_order
            && self
                .queue_working_order_runtime
                .pending_summary(&queue.queue_id)
                .await
                .is_some()
        {
            Some(ZoneEditError::OrderContextChanged)
        } else {
            None
        };
        let submitted = self
            .music_player_controller
            .commit_zone_queue_edit(input, admission_error)
            .await?;
        let mut issues = Vec::new();
        if let Some(entry_id) = removed_entry {
            let mut superseded_zones = Vec::new();
            let commit = submitted.receipt.result.as_ref().ok().filter(|commit| commit.changed);
            if submitted.newly_processed && commit.is_some_and(|commit| commit.version.is_none()) {
                self.queue_working_order_runtime.remove_queue(&queue.queue_id).await;
                if let Err(error) = self
                    .queue_working_order_runtime
                    .reload_workspace(&self.db, &queue.target.zone_id)
                    .await
                {
                    issues.push(queue_projection_issue(&queue, error.to_string()));
                }
            }
            // Audio handoff may wait for the original deletion owner. Release
            // the publication permit first, as the original Remove path did.
            drop(permit);
            if submitted.newly_processed
                && let Some(commit) = commit
            {
                let deleted_entry = commit.version.is_some().then_some(entry_id);
                let outcome = self
                    .finish_queue_deletion(queue.queue_id.clone(), deleted_entry, false)
                    .await;
                issues.extend(outcome.issues);
                superseded_zones = outcome.superseded_zones;
            }
            if let Some(commit) = commit {
                let publication = if commit.version.is_some() {
                    self.music_player_controller
                        .invalidate_zone_shared_queue(queue.target.zone_id.clone(), queue.queue_id.clone())
                        .await
                } else {
                    self.music_player_controller
                        .publish_zone_shared_state(queue.target.zone_id.clone())
                        .await
                };
                if let Err(error) = publication {
                    issues.push(queue_projection_issue(&queue, error.to_string()));
                }
                if let Err(error) = self.emit_playlists_changed_snapshot().await {
                    issues.push(queue_projection_issue(&queue, error.to_string()));
                }
            }
            return Ok(ZoneQueueEditOutcome {
                source_sharing: None,
                receipt: submitted.receipt,
                issues,
                superseded_zones,
            });
        }
        if submitted.receipt.result.as_ref().is_ok_and(|commit| commit.changed) {
            let refresh_holders = submitted.newly_processed && !replaces_queue;
            if refresh_holders && writes_content {
                let refreshed = async {
                    let list = self
                        .db
                        .get_music_list(&queue.queue_id)?
                        .ok_or_else(|| anyhow!("committed Queue no longer exists"))?;
                    let entries = self
                        .ordered_entries_for_view(&queue.queue_id, ResolvedPlaylistTrackOrderView::QueueWorkingOrder)
                        .await?;
                    let zones = self
                        .music_player_controller
                        .get_all_zones()
                        .await?
                        .into_iter()
                        .map(|zone| zone.id)
                        .collect();
                    Ok::<_, anyhow::Error>(
                        self.refresh_committed_queue_holders(zones, list, &entries, &mut permit)
                            .await,
                    )
                }
                .await;
                match refreshed {
                    Ok(handoff_issues) => issues.extend(handoff_issues),
                    Err(error) => issues.push(queue_projection_issue(&queue, error.to_string())),
                }
            } else if refresh_holders && changes_order {
                #[cfg(test)]
                if playback_order {
                    crate::handler::playback::wait_on_handler_projection_test_gate().await;
                }
                match self
                    .music_player_controller
                    .get_player_state_snapshot(queue.target.zone_id.clone())
                    .await
                {
                    Ok(state) if state.music_list_id.as_deref() == Some(queue.queue_id.as_str()) => {
                        match self.db.get_music_list(&queue.queue_id) {
                            Ok(Some(list)) => issues.extend(
                                self.refresh_committed_queue_order(&queue.target.zone_id, list, &mut permit)
                                    .await,
                            ),
                            Ok(None) => issues.push(queue_projection_issue(
                                &queue,
                                "committed Queue no longer exists".into(),
                            )),
                            Err(error) => issues.push(queue_projection_issue(&queue, error.to_string())),
                        }
                    }
                    Ok(_) => {}
                    Err(error) => issues.push(queue_projection_issue(&queue, error.to_string())),
                }
            }
            // Retrying a retained receipt may repair publication, but never
            // repeats an audio/order handoff. A publication error is not rollback.
            if let Err(error) = self
                .music_player_controller
                .invalidate_zone_shared_queue(queue.target.zone_id.clone(), queue.queue_id.clone())
                .await
            {
                issues.push(queue_projection_issue(&queue, error.to_string()));
            }
            if let Err(error) = self.emit_playlists_changed_snapshot().await {
                issues.push(queue_projection_issue(&queue, error.to_string()));
            }
        }
        drop(permit);
        if let Some(localization) = submitted.localization
            && (!localization.updated_metas.is_empty() || !localization.identity_redirects.is_empty())
        {
            self.scrape_scheduler
                .publish_metadata_updated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                    metas: localization.updated_metas,
                    redirects: localization.identity_redirects,
                    ..Default::default()
                })
                .await;
        }
        Ok(ZoneQueueEditOutcome {
            source_sharing: None,
            receipt: submitted.receipt,
            issues,
            superseded_zones: Vec::new(),
        })
    }
}

#[cfg(not(feature = "local-preview"))]
impl Handler {
    pub(crate) async fn receive_zone_queue_edit(
        &self,
        zone_id: String,
        caller: EndpointId,
        request: ZoneQueueEditRequest,
    ) -> Result<ZoneQueueEditOutcome> {
        anyhow::ensure!(request.queue.target.zone_id == zone_id, ZoneAccessError::InvalidRequest);
        self.commit_hosted_queue_edit(ZoneQueueEditInput::Remote { caller, request })
            .await
    }

    pub(crate) fn read_zone_queue_edit_result(
        &self,
        zone_id: &str,
        caller: EndpointId,
        request: ZoneQueueEditResultRequest,
    ) -> Result<ZoneQueueEditReceipt> {
        anyhow::ensure!(request.queue.target.zone_id == zone_id, ZoneAccessError::InvalidRequest);
        self.db.queue_edit_result(caller, &request.queue, request.operation_id)
    }
}

fn queue_projection_issue(queue: &ZoneQueueRef, reason: String) -> QueueMutationIssue {
    QueueMutationIssue {
        kind: QueueMutationIssueKind::ProjectionRefresh,
        zone_id: Some(queue.target.zone_id.clone()),
        reason,
    }
}
