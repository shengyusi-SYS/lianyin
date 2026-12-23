//! Shared membership is SQLite-owned; JSON retains playback restore choices.

use super::*;
use lianyin_share::structs::playlist_order::PersistedZoneWorkspaceState;
use lianyin_share::structs::zone_control::*;

#[derive(Debug)]
pub(crate) struct WorkspaceEditSubmission {
    pub receipt: ZoneWorkspaceEditReceipt,
    pub newly_processed: bool,
    pub localization: Option<RemoteMusicLocalizationResult>,
}

impl AppDb {
    pub(crate) fn find_zone_source_queue(
        &self,
        target: &ZoneTarget,
        source: &ZoneQueueSource,
    ) -> Result<Option<String>> {
        Ok(self
            .sqlite
            .find_zone_source_queue(target, source)?
            .map(|queue| queue.id))
    }

    pub(crate) fn commit_zone_workspace_edit(
        &self,
        caller: lianyin_share::EndpointId,
        request: &ZoneWorkspaceEditRequest,
    ) -> Result<WorkspaceEditSubmission> {
        self.json.with_hosted_zone(&request.target, caller, |member| {
            if let Some(member) = member {
                anyhow::ensure!(
                    member.membership_id == request.operation_id.session.membership_id,
                    ZoneEditError::SessionInvalid
                );
            }
            let denied = member.is_some_and(|member| {
                !member
                    .capabilities
                    .allows(lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT)
            });
            self.sqlite.commit_zone_workspace_edit(
                caller,
                request,
                denied.then(|| ZoneAccessError::CapabilityDenied.into()),
            )
        })
    }

    pub(crate) fn workspace_edit_result(
        &self,
        caller: lianyin_share::EndpointId,
        target: &ZoneTarget,
        operation: ZoneEditOperationId,
    ) -> Result<ZoneWorkspaceEditReceipt> {
        self.json.with_hosted_zone(target, caller, |_| {
            self.sqlite.workspace_edit_result(caller, target, operation)
        })
    }

    pub(crate) fn read_zone_queue_directory(&self, target: ZoneTarget) -> Result<ZoneQueues> {
        let (revision, queues) = self.sqlite.read_zone_queue_directory(&target.zone_id)?;
        Ok(ZoneQueues {
            target,
            revision,
            queues,
        })
    }

    /// Run before any Zone restores its Queue. An existing SQLite workspace,
    /// including an empty one, is never reimported from legacy JSON.
    pub(crate) fn initialize_zone_workspaces(&self) -> Result<()> {
        let workspaces = self
            .json
            .get_all_zone_configs()?
            .into_iter()
            .map(|zone| {
                let mut workspace = zone.workspace_state.unwrap_or_default();
                workspace.zone_id = zone.id;
                workspace
            })
            .collect::<Vec<_>>();
        self.sqlite.import_legacy_zone_workspaces(&workspaces)
    }

    pub(super) fn hydrate_zone_workspace(&self, mut config: ZoneConfig) -> Result<ZoneConfig> {
        let mut workspace = self.sqlite.read_zone_workspace(&config.id)?;
        if let Some(restore) = config.workspace_state.take() {
            let retained = |id: &String| workspace.items.iter().any(|item| item.queue_id == *id);
            workspace.current_queue_id = restore.current_queue_id.filter(retained);
            workspace.last_active_queue_id = restore.last_active_queue_id.filter(retained);
        }
        config.workspace_state = (workspace.revision != 0
            || !workspace.items.is_empty()
            || workspace.current_queue_id.is_some()
            || workspace.last_active_queue_id.is_some())
        .then_some(workspace);
        Ok(config)
    }

    #[cfg(test)]
    pub(crate) fn zone_workspace_contains_queue(&self, zone_id: &str, queue_id: &str) -> Result<bool> {
        self.sqlite.zone_workspace_contains_queue(zone_id, queue_id)
    }

    /// Playback is independent of the host's current browsing selection.
    pub(crate) fn find_zone_queue_for_entry(&self, zone_id: &str, entry_id: &str) -> Result<Option<String>> {
        self.sqlite.find_zone_queue_for_entry(zone_id, entry_id)
    }

    pub(crate) fn remove_zone_workspace(&self, zone_id: &str) -> Result<()> {
        self.sqlite.remove_zone_workspace(zone_id)
    }

    /// Compatibility for existing workspace producers while their entry points
    /// join the same operation transaction. Stale runtime lists cannot overwrite
    /// a newer shared membership. Playback choices never advance its revision.
    pub(crate) fn commit_zone_workspace_state(
        &self,
        desired: &PersistedZoneWorkspaceState,
    ) -> Result<PersistedZoneWorkspaceState> {
        self.json.update_zone_workspace_selection(&desired.zone_id, || {
            let queue_ids = desired
                .items
                .iter()
                .map(|item| item.queue_id.clone())
                .collect::<Vec<_>>();
            let current = self.sqlite.read_zone_workspace(&desired.zone_id)?;
            let mut committed = if current.items == desired.items {
                current
            } else {
                self.sqlite
                    .replace_zone_workspace_items(&desired.zone_id, desired.revision, &queue_ids)?
            };
            let retained = |id: &String| committed.items.iter().any(|item| item.queue_id == *id);
            committed.current_queue_id = desired.current_queue_id.clone().filter(retained);
            committed.last_active_queue_id = desired.last_active_queue_id.clone().filter(retained);
            Ok(committed)
        })
    }
}
