//! The existing Zone turn fences session replacement during the synchronous
//! Queue commit. Playback preparation and publication remain with their owners.

use super::{Zone, ZoneState};
use crate::{
    db::{AppDb, QueueEditSubmission},
    music_player::types::ZoneQueueEditInput,
};
use lianyin_share::structs::zone_control::{ZoneAccessError, ZoneQueueEditRequest};

impl Zone {
    pub(super) fn commit_workspace_edit(
        state: &mut ZoneState,
        input: crate::music_player::types::ZoneWorkspaceEditInput,
    ) -> anyhow::Result<crate::db::WorkspaceEditSubmission> {
        use crate::music_player::types::ZoneWorkspaceEditInput;
        use lianyin_share::structs::zone_control::ZoneWorkspaceEditRequest;
        anyhow::ensure!(input.target().zone_id == state.zone_id, ZoneAccessError::InvalidRequest);
        let (caller, request) = match input {
            ZoneWorkspaceEditInput::Local {
                target,
                expected_revision,
                edit,
            } => (
                target.host_endpoint_id,
                ZoneWorkspaceEditRequest {
                    target,
                    operation_id: state.control_requests.next_local_edit_operation()?,
                    expected_revision,
                    edit,
                },
            ),
            ZoneWorkspaceEditInput::Remote { caller, request } => {
                state
                    .control_requests
                    .validate_edit_session(caller, request.operation_id)?;
                (caller, request)
            }
        };
        AppDb::get().commit_zone_workspace_edit(caller, &request)
    }

    pub(super) fn commit_queue_edit(
        state: &mut ZoneState,
        input: ZoneQueueEditInput,
        admission_error: Option<lianyin_share::structs::zone_control::ZoneEditError>,
    ) -> anyhow::Result<QueueEditSubmission> {
        anyhow::ensure!(
            input.queue().target.zone_id == state.zone_id,
            ZoneAccessError::InvalidRequest
        );
        let (caller, request) = match input {
            ZoneQueueEditInput::Local { queue, edit } => {
                let operation_id = state.control_requests.next_local_edit_operation()?;
                (
                    queue.target.host_endpoint_id,
                    ZoneQueueEditRequest {
                        queue,
                        operation_id,
                        edit,
                    },
                )
            }
            ZoneQueueEditInput::Remote { caller, request } => {
                state
                    .control_requests
                    .validate_edit_session(caller, request.operation_id)?;
                (caller, request)
            }
        };
        let admission_error = if matches!(
            request.edit,
            lianyin_share::structs::zone_control::ZoneQueueEdit::SetPlaybackOrder { .. }
        ) && state.music_list.as_ref().map(|list| list.id.as_str())
            != Some(request.queue.queue_id.as_str())
        {
            Some(ZoneAccessError::StaleRevision.into())
        } else {
            admission_error
        };
        // AppDb holds the original JSON lock through current membership/ACL
        // checks and the SQLite transaction. This turn cannot open a successor
        // input session in the middle. Neither critical section contains IO waits.
        let submitted = AppDb::get().commit_zone_queue_edit(caller, &request, admission_error)?;
        if submitted.newly_processed
            && submitted.receipt.result.is_ok()
            && let lianyin_share::structs::zone_control::ZoneQueueEdit::SetPlaybackOrder { mode, .. } = request.edit
        {
            // Adopt the committed mode before another Actor turn can persist
            // a loop/cursor update. Retained receipts must not replay it.
            state.playback_order_mode = mode;
        }
        Ok(submitted)
    }
}
