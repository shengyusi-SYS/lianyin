//! Workspace commits reuse the Zone admission turn and existing deletion owner.
use super::*;
use crate::music_player::types::ZoneWorkspaceEditInput;
#[cfg(not(feature = "local-preview"))]
use lianyin_share::EndpointId;
use lianyin_share::structs::zone_control::*;

impl Handler {
    pub(crate) async fn edit_zone_workspace(
        &self,
        target: ZoneTarget,
        remote: Option<lianyin_share::structs::invoke::RemoteZonePlaybackAuthority>,
        expected_revision: u64,
        edit: ZoneWorkspaceEdit,
    ) -> Result<ZoneWorkspaceEditOutcome> {
        let local = target.host_endpoint_id.to_string() == self.local_endpoint_id();
        Self::check_zone_input_target(local, remote)?;
        #[cfg(not(feature = "local-preview"))]
        if let Some(remote) = remote {
            let direct_music_ids = match &edit {
                ZoneWorkspaceEdit::Create { content, .. } => Self::direct_submission_music_ids(content),
                _ => Vec::new(),
            };
            let api = self.endpoint_or_err()?.request_api();
            let ticket = self
                .db
                .with_zone_playback_membership(&target, remote.membership_id, || {
                    api.register_zone_workspace_edit(
                        target.clone(),
                        remote.host_runtime_epoch,
                        remote.membership_id,
                        expected_revision,
                        edit,
                    )
                })?;
            self.music_player_controller.finish_dispatch_admission();
            let mut outcome = api.send_zone_workspace_edit(ticket, &self.db).await?;
            outcome.source_sharing = outcome
                .receipt
                .result
                .is_ok()
                .then(|| self.zone_source_sharing_hint(&target, &direct_music_ids))
                .flatten();
            if let Some(hint) = &outcome.source_sharing {
                self.emit_sender.source_sharing_hint(hint.clone()).await;
            }
            return Ok(outcome);
        }
        self.music_player_controller.finish_dispatch_admission();
        self.commit_hosted_workspace_edit(ZoneWorkspaceEditInput::Local {
            target,
            expected_revision,
            edit,
        })
        .await
    }

    pub(crate) async fn commit_hosted_workspace_edit(
        &self,
        input: ZoneWorkspaceEditInput,
    ) -> Result<ZoneWorkspaceEditOutcome> {
        let target = input.target().clone();
        anyhow::ensure!(
            target.host_endpoint_id.to_string() == self.local_endpoint_id(),
            ZoneAccessError::InvalidRequest
        );
        let reused_source_queue = match input.edit() {
            ZoneWorkspaceEdit::Create {
                source: Some(source), ..
            } => self.db.find_zone_source_queue(&target, source)?,
            _ => None,
        };
        let mut affected = match input.edit() {
            ZoneWorkspaceEdit::Create { .. } => reused_source_queue.iter().cloned().collect(),
            ZoneWorkspaceEdit::Move { .. } => Vec::new(),
            ZoneWorkspaceEdit::Delete { queue_id } => vec![queue_id.clone()],
            ZoneWorkspaceEdit::DeleteOthers { keep_queue_id } => self
                .db
                .read_zone_queue_directory(target.clone())?
                .queues
                .into_iter()
                .map(|queue| queue.id)
                .filter(|id| id != keep_queue_id)
                .collect(),
        };
        affected.sort();
        affected.dedup();
        let mut permits = Vec::with_capacity(affected.len());
        for queue_id in affected {
            permits.push(
                self.queue_working_order_runtime
                    .acquire_publication_permit(&queue_id)
                    .await,
            );
        }
        // The transaction rechecks the captured workspace version after permits;
        // no read above grants membership or admits a stale edit.
        let submitted = self.music_player_controller.commit_zone_workspace_edit(input).await?;
        let mut issues = Vec::new();
        let mut superseded_zones = Vec::new();
        if let Ok(commit) = &submitted.receipt.result {
            if submitted.newly_processed {
                for id in &commit.deleted_queue_ids {
                    self.queue_working_order_runtime.remove_queue(id).await;
                }
            }
            if let Err(error) = self
                .queue_working_order_runtime
                .reload_workspace(&self.db, &target.zone_id)
                .await
            {
                issues.push(workspace_issue(&target, error.to_string()));
            }
        }
        drop(permits);
        if let Ok(commit) = &submitted.receipt.result {
            if submitted.newly_processed {
                for id in &commit.deleted_queue_ids {
                    let outcome = self.finish_queue_deletion(id.clone(), None, false).await;
                    issues.extend(outcome.issues);
                    superseded_zones.extend(outcome.superseded_zones);
                }
            }
            // Repeated receipts may refresh publication, never replay playback.
            if commit.changed {
                if let Some(queue) = &commit.created_queue
                    && reused_source_queue.as_ref() == Some(&queue.queue.id)
                    && let Err(error) = self
                        .music_player_controller
                        .invalidate_zone_shared_queue(target.zone_id.clone(), queue.queue.id.clone())
                        .await
                {
                    issues.push(workspace_issue(&target, error.to_string()));
                }
                // Queue invalidation only publishes to interested consumers;
                // workspace publication also updates other observers' directory.
                if let Err(error) = self
                    .music_player_controller
                    .publish_zone_shared_state(target.zone_id.clone())
                    .await
                {
                    issues.push(workspace_issue(&target, error.to_string()));
                }
                if let Err(error) = self.emit_playlists_changed_snapshot().await {
                    issues.push(workspace_issue(&target, error.to_string()));
                }
            }
        }
        superseded_zones.sort();
        superseded_zones.dedup();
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
        Ok(ZoneWorkspaceEditOutcome {
            source_sharing: None,
            receipt: submitted.receipt,
            issues,
            superseded_zones,
        })
    }
}

#[cfg(not(feature = "local-preview"))]
impl Handler {
    pub(crate) async fn receive_zone_workspace_edit(
        &self,
        zone_id: String,
        caller: EndpointId,
        request: ZoneWorkspaceEditRequest,
    ) -> Result<ZoneWorkspaceEditOutcome> {
        anyhow::ensure!(request.target.zone_id == zone_id, ZoneAccessError::InvalidRequest);
        self.commit_hosted_workspace_edit(ZoneWorkspaceEditInput::Remote { caller, request })
            .await
    }

    pub(crate) fn read_zone_workspace_edit_result(
        &self,
        zone_id: &str,
        caller: EndpointId,
        request: ZoneWorkspaceEditResultRequest,
    ) -> Result<ZoneWorkspaceEditReceipt> {
        anyhow::ensure!(request.target.zone_id == zone_id, ZoneAccessError::InvalidRequest);
        self.db
            .workspace_edit_result(caller, &request.target, request.operation_id)
    }
}

fn workspace_issue(target: &ZoneTarget, reason: String) -> QueueMutationIssue {
    QueueMutationIssue {
        kind: QueueMutationIssueKind::ProjectionRefresh,
        zone_id: Some(target.zone_id.clone()),
        reason,
    }
}
