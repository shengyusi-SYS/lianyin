use futures_util::FutureExt;
use lianyin_share::structs::zone_control::{ZoneAccessError, ZoneCommandError};
use lianyin_share::structs::{
    invoke::PlaybackActionCancelled,
    player_state::{PlaybackControlAction, PlaybackControlProjection, PlaybackPosition, PlaybackState, PlayerState},
};
use ractor::RpcReplyPort;

use super::{PauseReason, Zone, ZoneState};
use crate::music_player::{
    input_authority::InputAuthority,
    selection::{SelectionGuard, SelectionRequest},
    types::{PreciseCommitError, PreciseTeardownReason, ZoneMessage},
};

pub(super) struct SelectedTrackRequest {
    request: SelectionRequest,
    guard: SelectionGuard,
    reply: Option<SelectionReply>,
    stage: SelectionStage,
    committed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SelectionStage {
    WaitingForMode,
    Preparing,
    Settled,
}

impl SelectedTrackRequest {
    fn busy(&self) -> bool {
        self.stage != SelectionStage::Settled
    }
}

pub(super) enum SelectionReply {
    Invoke(RpcReplyPort<anyhow::Result<()>>),
    Control(RpcReplyPort<Result<(), PreciseCommitError>>),
    Track(
        RpcReplyPort<Result<Option<lianyin_share::structs::music::MusicId>, PreciseCommitError>>,
        lianyin_share::structs::music::MusicId,
    ),
}

impl SelectionReply {
    fn is_closed(&self) -> bool {
        match self {
            Self::Invoke(reply) => reply.is_closed(),
            Self::Control(reply) => reply.is_closed(),
            Self::Track(reply, _) => reply.is_closed(),
        }
    }

    fn send(self, result: anyhow::Result<()>) {
        match self {
            Self::Invoke(reply) => {
                let _ = reply.send(result);
            }
            Self::Control(reply) => {
                let result = result.map_err(selection_error);
                let _ = reply.send(result);
            }
            Self::Track(reply, music) => {
                let _ = reply.send(result.map(|()| Some(music)).map_err(selection_error));
            }
        }
    }
}

fn selection_error(error: anyhow::Error) -> PreciseCommitError {
    if let Some(error) = error.downcast_ref::<PreciseCommitError>() {
        return error.clone();
    }
    if error.downcast_ref::<PlaybackActionCancelled>().is_some() {
        return PreciseCommitError::PlaybackCancelled(PlaybackActionCancelled);
    }
    PreciseCommitError::SelectionPreparation(error.to_string())
}

impl Zone {
    pub(super) fn complete_selection_content(
        state: &ZoneState,
        id: crate::music_player::selection::SelectionContentId,
        result: Result<crate::music_player::selection::PreparedEntrySelection, ZoneCommandError>,
    ) -> Result<(), ZoneCommandError> {
        use crate::music_player::selection::SelectionContentId;
        if let SelectionContentId::Remote { client, receipt } = id {
            let member = Self::command_member(state, client)?;
            if receipt.operation_id.session.membership_id != member.membership_id
                || !state
                    .control_requests
                    .session_is_current(client, receipt.operation_id.session)
            {
                return Err(ZoneCommandError::SessionInvalid);
            }
            if !member
                .capabilities
                .allows(lianyin_share::structs::permission::Permissions::ZONE_TRANSPORT)
            {
                return Err(ZoneAccessError::CapabilityDenied.into());
            }
        }
        let selected = state
            .source_preparation
            .selection
            .as_ref()
            .ok_or(ZoneCommandError::StaleEntry)?;
        let content = selected.request.content.as_ref().ok_or(ZoneCommandError::StaleEntry)?;
        let authorized = match id {
            SelectionContentId::Remote { client, receipt } => selected
                .request
                .authority
                .accepted_command()
                .is_some_and(|origin| origin.belongs_to(client, receipt.operation_id.session.membership_id)),
            SelectionContentId::Local(_) => matches!(selected.request.authority, InputAuthority::LocalSelection { .. }),
        };
        if selected.request.id != id.input_id()
            || content.id != id
            || !Self::selection_command_is_current(state, &selected.guard)
            || (!selected.busy() && !content.has_result())
            || !authorized
        {
            return Err(ZoneCommandError::StaleEntry);
        }
        let result = result.and_then(|prepared| {
            Self::validate_prepared_entry(state, &prepared)?;
            Ok(prepared)
        });
        content.complete(result)
    }

    pub(super) async fn revoke_member_selection(
        state: &mut ZoneState,
        client: lianyin_share::EndpointId,
        membership_id: uuid::Uuid,
    ) -> bool {
        let guard = state
            .source_preparation
            .selection
            .as_ref()
            .filter(|selected| !selected.committed)
            .filter(|selected| {
                selected
                    .guard
                    .authority
                    .accepted_command()
                    .is_some_and(|command| command.belongs_to(client, membership_id))
            })
            .map(|selected| selected.guard.clone());
        let Some(guard) = guard else {
            return false;
        };
        Self::finish_selected_track_request(state, &guard, Err(PlaybackActionCancelled.into())).await;
        guard.authority.revoke_member(client, membership_id);
        guard.cancel();
        true
    }
    pub(super) fn selected_request_position(state: &ZoneState) -> Option<u64> {
        state
            .source_preparation
            .selection
            .as_ref()
            .filter(|s| !s.committed)
            .map(|s| s.request.position_ms)
    }

    pub(super) async fn seek_selected_request(
        state: &mut ZoneState,
        position_ms: u64,
        input_id: Option<u64>,
        authority: InputAuthority,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
    ) {
        let selected = state.source_preparation.selection.as_mut().expect("pending selection");
        let Some(duration) = selected
            .request
            .music
            .as_ref()
            .map(|music| u64::from(music.duration_ms))
            .filter(|duration| *duration > 0)
        else {
            let _ = reply.send(Err(PreciseCommitError::ControlPhaseBlocked));
            return;
        };
        if !selected.busy() {
            selected.request.position_ms = position_ms.min(duration);
            Self::emit_player_state_snapshot(state, None).await;
            let _ = reply.send(Ok(()));
            return;
        }
        let mut request = selected.request.clone();
        request.position_ms = position_ms.min(duration);
        request.authority = authority;
        request.id = input_id.unwrap_or_else(crate::music_player::selection::next_selection_id);
        Self::start_selected_track_request(state, request, SelectionReply::Control(reply), false).await;
    }

    pub(super) fn cancel_deleted_selection(
        state: &mut ZoneState,
        queue_id: &str,
        entry: Option<&lianyin_share::structs::music::MusicListEntryId>,
    ) -> bool {
        let matches = state.source_preparation.selection.as_ref().is_some_and(|selection| {
            !selection.committed
                && selection.request.queue_id.as_deref() == Some(queue_id)
                && entry.is_none_or(|entry| {
                    matches!(&selection.request.cursor,
                    Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry { entry_id }) if entry_id == entry)
                })
        });
        if !matches {
            return false;
        }
        Self::cancel_selected_track_request(state);
        state.source_preparation.selection.take();
        if state.music_list.as_ref().is_none_or(|queue| queue.id != queue_id) {
            Self::clear_deleted_queue_selection(state, true);
            state.playback_intent = PlaybackState::Stopped;
            state.playback_state = PlaybackState::Stopped;
        }
        true
    }

    pub(super) fn stage_selected_queue(state: &mut ZoneState, command: &ZoneMessage) -> Result<(), PreciseCommitError> {
        let ZoneMessage::LoadMusicListAuthorized {
            music_list,
            start_music_id,
            start_play_cursor,
            ordered_music_ids,
            ordered_play_cursors,
            grant,
            ..
        } = command
        else {
            return Ok(());
        };
        {
            Self::validate_precise_operation_grant(
                state,
                grant.as_ref(),
                crate::music_player::types::PreciseOperationKind::TrackReplacement,
            )?;
        }
        let ids = ordered_music_ids
            .clone()
            .map(Ok)
            .unwrap_or_else(|| Self::resolve_music_ids_from_list(music_list))
            .map_err(|_| PreciseCommitError::MissingProducer)?;
        let cursors = match ordered_play_cursors {
            Some(cursors) => Some(cursors.clone()),
            None => {
                Self::resolve_play_cursors_from_list(music_list).map_err(|_| PreciseCommitError::MissingProducer)?
            }
        };
        if cursors.as_ref().is_some_and(|cursors| cursors.len() != ids.len()) {
            return Err(PreciseCommitError::MissingProducer);
        }
        let index = Self::source_queue_start_index(
            &ids,
            cursors.as_deref(),
            start_music_id.as_ref(),
            start_play_cursor.as_ref(),
        )?;
        let music_id = ids.get(index).cloned();
        let cursor = cursors.as_ref().and_then(|cursors| cursors.get(index)).cloned();
        let preserve = Self::should_preserve_loaded_track_on_music_list_reload(
            state,
            &music_list.id,
            music_id.as_ref(),
            cursor.as_ref(),
        );
        let order_mode = crate::db::AppDb::get()
            .get_queue_playback_state(&music_list.id)
            .map_err(|_| PreciseCommitError::MissingProducer)?
            .map(|queue| queue.order_mode)
            .unwrap_or_default();
        if let Some(selected) = &mut state.source_preparation.selection {
            selected.request.queue_id = Some(music_list.id.clone());
            selected.request.music_id = music_id.clone();
            selected.request.cursor = cursor;
            selected.request.music = music_id
                .as_ref()
                .and_then(|id| {
                    crate::db::AppDb::get()
                        .playback_music(id, selected.request.cursor.as_ref(), None, None)
                        .ok()
                        .flatten()
                })
                .map(|m| m.meta);
        }
        state.music_list = Some(music_list.clone());
        state.music_ids = ids;
        state.play_cursors = cursors;
        state.current_index = music_id.map(|_| index);
        state.playback_order_mode = order_mode;
        if !preserve {
            state.current_track = None;
            state.position = PlaybackPosition::default();
        }
        Ok(())
    }

    /// Selection stages its queue before source I/O. A later source result owns
    /// audio preparation, not a second installation of the captured queue order.
    pub(super) fn reconcile_selected_queue_load(
        state: &ZoneState,
        command: &mut ZoneMessage,
    ) -> Result<(), PreciseCommitError> {
        let ZoneMessage::LoadMusicListAuthorized {
            music_list,
            start_music_id,
            start_play_cursor,
            ordered_music_ids,
            ordered_play_cursors,
            grant: Some(grant),
            ..
        } = command
        else {
            return Ok(());
        };
        let Some(guard) = grant.selection_guard() else {
            return Ok(());
        };
        if !Self::selection_command_is_current(state, guard)
            || state.music_list.as_ref().map(|list| &list.id) != Some(&music_list.id)
        {
            return Err(PreciseCommitError::PlaybackCancelled(PlaybackActionCancelled));
        }
        let selected = state.source_preparation.selection.as_ref().expect("current selection");
        *music_list = state.music_list.clone().expect("staged selection queue");
        *ordered_music_ids = Some(state.music_ids.clone());
        *ordered_play_cursors = state.play_cursors.clone();
        *start_music_id = selected.request.music_id.clone();
        *start_play_cursor = selected.request.cursor.clone();
        Ok(())
    }

    pub(super) fn selection_navigation_index(
        state: &ZoneState,
        queue_id: &str,
        music_id: &lianyin_share::structs::music::MusicId,
        cursor: Option<&lianyin_share::structs::query::PlayCursor>,
    ) -> Option<usize> {
        if state.music_list.as_ref()?.id != queue_id {
            return None;
        }
        (0..Self::active_len(state)).find(|&index| match cursor {
            Some(cursor) => Self::active_play_cursor_at(state, index).as_ref() == Some(cursor),
            None => Self::active_music_id_at(state, index).as_ref() == Some(music_id),
        })
    }

    pub(super) async fn begin_manual_navigation(state: &mut ZoneState, message: ZoneMessage, input_id: Option<u64>) {
        use crate::music_player::selection::next_selection_id;
        let (forward, direct, grant, reply) = match message {
            ZoneMessage::Next(reply) => (true, false, None, reply),
            ZoneMessage::Previous(reply) => (false, false, None, reply),
            ZoneMessage::NextDirectControl(reply) => (true, true, None, reply),
            ZoneMessage::PreviousDirectControl(reply) => (false, true, None, reply),
            ZoneMessage::NextAuthorized { grant, reply } => (true, false, grant, reply),
            ZoneMessage::PreviousAuthorized { grant, reply } => (false, false, grant, reply),
            _ => unreachable!("navigation dispatch only accepts manual track controls"),
        };
        if reply.is_closed() {
            return;
        }
        {
            if let Err(error) = Self::validate_precise_operation_grant(
                state,
                grant.as_ref(),
                crate::music_player::types::PreciseOperationKind::TrackReplacement,
            ) {
                let _ = reply.send(Err(error));
                return;
            }
        }
        let current = match state.source_preparation.selection.as_ref().filter(|s| !s.committed) {
            Some(selected) => selected
                .request
                .queue_id
                .as_deref()
                .zip(selected.request.music_id.as_ref())
                .and_then(|(queue, music)| {
                    Self::selection_navigation_index(state, queue, music, selected.request.cursor.as_ref())
                }),
            None => state.current_index,
        };
        let Some(current) = current.filter(|_| Self::active_len(state) > 0) else {
            let _ = reply.send(if Self::has_uncommitted_selection(state) {
                Err(PreciseCommitError::ControlPhaseBlocked)
            } else {
                Ok(None)
            });
            return;
        };
        let len = Self::active_len(state);
        let target = if forward {
            (current + 1) % len
        } else {
            current.checked_sub(1).unwrap_or(len - 1)
        };
        let Some(music_id) = Self::active_music_id_at(state, target) else {
            let _ = reply.send(Ok(None));
            return;
        };
        let Some(queue_id) = state.music_list.as_ref().map(|queue| queue.id.clone()) else {
            let _ = reply.send(Ok(None));
            return;
        };
        let cursor = Self::active_play_cursor_at(state, target);
        let music = crate::db::AppDb::get()
            .playback_music(&music_id, cursor.as_ref(), None, None)
            .ok()
            .flatten()
            .map(|music| music.meta);
        let owner = state.myself.clone();
        let target_queue = queue_id.clone();
        let target_music = music_id.clone();
        let target_cursor = cursor.clone();
        let request = SelectionRequest {
            id: input_id.unwrap_or_else(next_selection_id),
            authority: grant
                .as_ref()
                .and_then(|grant| grant.input_authority())
                .cloned()
                .unwrap_or_else(|| InputAuthority::LocalSelection {
                    revision: Self::current_control_authority_revision(),
                }),
            activate: direct
                || (state.playback_intent != PlaybackState::Stopped && state.pause_reason != Some(PauseReason::User)),
            position_ms: 0,
            reuse_loaded_track: false,
            key: format!("entry:{queue_id}:{cursor:?}:{music_id}"),
            music_id: Some(music_id.clone()),
            music,
            queue_id: Some(queue_id),
            cursor,
            content: None,
            effect: std::sync::Arc::new(move |guard| {
                let owner = owner.clone();
                let queue_id = target_queue.clone();
                let music_id = target_music.clone();
                let cursor = target_cursor.clone();
                let grant = Some(crate::music_player::types::PreciseOperationGrant::for_selected_track(
                    guard.clone(),
                ));
                async move {
                    ractor::call!(owner, |reply| ZoneMessage::SelectionCommand {
                        guard: guard.clone(),
                        queue_publication: None,
                        command: Box::new(ZoneMessage::NavigateTo {
                            queue_id,
                            music_id,
                            cursor,
                            grant,
                            activate: guard.activate,
                            reply,
                        })
                    })??;
                    Ok(())
                }
                .boxed()
            }),
        };
        Self::begin_selected_track_request(state, request, SelectionReply::Track(reply, music_id)).await;
    }

    pub(super) fn selection_command_is_current(state: &ZoneState, guard: &SelectionGuard) -> bool {
        state
            .source_preparation
            .selection
            .as_ref()
            .is_some_and(|selection| selection.guard == *guard && !guard.cancellation.is_cancelled())
    }

    pub(super) fn cancel_selected_track_request(state: &mut ZoneState) {
        if let Some(selection) = &mut state.source_preparation.selection {
            selection.guard.cancel();
            selection.stage = SelectionStage::Settled;
            if let Some(reply) = selection.reply.take() {
                let _ = reply.send(Err(PlaybackActionCancelled.into()));
            }
        }
    }

    pub(super) fn selected_track_is_waiting(state: &ZoneState) -> bool {
        state
            .source_preparation
            .selection
            .as_ref()
            .is_some_and(|selection| selection.busy() && selection.request.activate && !selection.committed)
    }

    pub(super) fn has_uncommitted_selection(state: &ZoneState) -> bool {
        state
            .source_preparation
            .selection
            .as_ref()
            .is_some_and(|selection| !selection.committed)
    }

    pub(super) fn selection_waits_for_supply(state: &ZoneState) -> bool {
        state
            .source_preparation
            .selection
            .as_ref()
            .is_some_and(|selection| selection.stage == SelectionStage::WaitingForMode)
    }

    pub(super) async fn begin_selected_track_request(
        state: &mut ZoneState,
        request: SelectionRequest,
        reply: SelectionReply,
    ) {
        Self::start_selected_track_request(state, request, reply, true).await;
    }

    async fn start_selected_track_request(
        state: &mut ZoneState,
        request: SelectionRequest,
        reply: SelectionReply,
        changes_entry: bool,
    ) {
        if reply.is_closed()
            || request.id <= state.source_preparation.latest_selection_id
            || request.id < state.source_preparation.latest_input_id
            || !request
                .authority
                .is_current(state.zone_lifetime_id, Self::current_control_authority_revision())
            || request
                .authority
                .accepted_command()
                .is_some_and(|command| command.input_id != request.id)
        {
            let _ = reply.send(Err(PlaybackActionCancelled.into()));
            return;
        }
        // Coalesce only within the same input authority. A newly accepted
        // member input must retain its own cancellation and selection identity.
        if state.source_preparation.selection.as_ref().is_some_and(|selected| {
            selected.busy()
                && selected.request.authority == request.authority
                && selected.request.key == request.key
                && selected.request.position_ms == request.position_ms
                && selected.request.activate == request.activate
        }) {
            let _ = reply.send(Err(PlaybackActionCancelled.into()));
            return;
        }
        let preserve = request.reuse_loaded_track
            && (request.queue_id.as_deref().is_some_and(|queue| {
                Self::should_preserve_loaded_track_on_music_list_reload(
                    state,
                    queue,
                    request.music_id.as_ref(),
                    request.cursor.as_ref(),
                )
            }) || state.source_preparation.selection.as_ref().is_some_and(|selected| {
                selected.committed
                    && selected.request.key == request.key
                    && matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Paused)
                    // A completed selection can outlive natural queue progression.
                    // Reuse it only while its resolved entry is still loaded.
                    && selected.request.queue_id.as_deref().is_some_and(|queue| {
                        Self::should_preserve_loaded_track_on_music_list_reload(
                            state,
                            queue,
                            selected.request.music_id.as_ref(),
                            selected.request.cursor.as_ref(),
                        )
                    })
            }));
        let retain_user_pause = !request.activate && state.pause_reason == Some(PauseReason::User);
        Self::cancel_selected_track_request(state);
        state.zone_audio_hub.cancel_source_continuation();
        Self::cancel_source_preparation(state);

        Self::cancel_precise_member_admissions(state);
        Self::replace_playback_admission_successor(state, None);
        Self::discard_ready_precise_operation(state);
        state.output_routes.cancel_play();
        Self::invalidate_supply_preparation_after_selection(state);
        if !preserve {
            Self::stop_position_clock(state);
        }
        state.is_transitioning = false;
        state.source_preparation.latest_selection_id = request.id;
        state.source_preparation.latest_input_id = request.id;
        if changes_entry {
            state.source_preparation.select_entry(request.id);
        }
        let guard = SelectionGuard::new(
            request.id,
            request.activate,
            request.authority.clone(),
            state.zone_id.clone(),
        );
        state.source_preparation.selection = Some(SelectedTrackRequest {
            request,
            guard: guard.clone(),
            reply: Some(reply),
            stage: SelectionStage::WaitingForMode,
            committed: preserve,
        });
        // Dispatch through the original cleanup owner without waiting for source I/O
        // or an output acknowledgement inside this mailbox turn.
        if !preserve && state.zone_audio_hub.owned_execution().is_some() {
            if let Err((error, _)) = Self::begin_precise_teardown_with_successor(
                state,
                PreciseTeardownReason::Pause,
                ZoneMessage::CompleteSelectionRetirement { guard: guard.clone() },
            ) {
                Self::finish_selected_track_request(state, &guard, Err(anyhow::anyhow!(error))).await;
                return;
            }
        }
        state.playback_intent = if guard.activate {
            PlaybackState::Playing
        } else if retain_user_pause {
            PlaybackState::Paused
        } else {
            PlaybackState::Stopped
        };
        state.pause_reason = retain_user_pause.then_some(PauseReason::User);
        state.source_failures.notices.clear();
        Self::emit_zone_sync_snapshot(state).await;
        Self::emit_player_state_snapshot(state, None).await;

        Self::resume_selected_track_after_supply(state);
        // Content is supplied only after admission. Its caller must receive this
        // acknowledgement before collecting/committing and completing the same
        // selection; waiting for the effect here would wait on that caller itself.
        if let Some(selected) = state.source_preparation.selection.as_mut()
            && selected.request.content.is_some()
            && let Some(reply) = selected.reply.take()
        {
            reply.send(Ok(()));
        }
    }

    /// Suspend the same user request while the previous supply's resources retire.
    /// A fresh guard distinguishes attempts without inventing a new user input.
    pub(super) fn defer_selected_track_for_supply(state: &mut ZoneState) {
        if let Some(selected) = state.source_preparation.selection.as_mut()
            && selected.busy()
            && !selected.committed
        {
            selected.guard.cancel();
            selected.guard = SelectionGuard::new(
                selected.request.id,
                selected.request.activate,
                selected.request.authority.clone(),
                state.zone_id.clone(),
            );
            selected.stage = SelectionStage::WaitingForMode;
        }
    }

    pub(super) async fn fail_selected_track_waiting_for_supply(state: &mut ZoneState, error: &PreciseCommitError) {
        let guard =
            state.source_preparation.selection.as_ref().and_then(|selected| {
                (selected.stage == SelectionStage::WaitingForMode).then(|| selected.guard.clone())
            });
        if let Some(guard) = guard {
            Self::finish_selected_track_request(state, &guard, Err(anyhow::anyhow!(error.clone()))).await;
        }
    }

    pub(super) fn resume_selected_track_after_supply(state: &mut ZoneState) {
        if state.source_preparation.replacement.is_some() {
            return;
        }
        let Some(selected) = state.source_preparation.selection.as_mut() else {
            return;
        };
        if selected.stage != SelectionStage::WaitingForMode {
            return;
        }
        selected.stage = SelectionStage::Preparing;
        let guard = selected.guard.clone();
        let effect = selected.request.effect.clone();
        let owner = state.myself.clone();
        let cancellation = guard.cancellation.clone();
        let worker = tokio::spawn(async move {
            let result = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return,
                result = std::panic::AssertUnwindSafe(effect(guard.clone())).catch_unwind() => {
                    result.unwrap_or_else(|_| Err(anyhow::anyhow!("playback selection preparation panicked")))
                }
            };
            let _ = owner.cast(ZoneMessage::SelectionFinished { guard, result });
        });
        state.source_preparation.tasks.register(worker);
    }

    pub(super) async fn finish_selected_track_request(
        state: &mut ZoneState,
        guard: &SelectionGuard,
        result: anyhow::Result<()>,
    ) {
        if !Self::selection_command_is_current(state, guard) {
            return;
        }
        let selected = state.source_preparation.selection.as_mut().expect("current selection");
        selected.stage = SelectionStage::Settled;
        let preserve_on_error = selected.committed;
        let activate = selected.request.activate;
        selected.committed |= result.is_ok();
        let reply = selected.reply.take();
        let source_paused =
            state.playback_state == PlaybackState::Paused && state.pause_reason == Some(PauseReason::SourceFailure);
        if result.is_err() && !preserve_on_error && !source_paused {
            if activate {
                state.playback_intent = PlaybackState::Paused;
                state.playback_state = PlaybackState::Error;
            } else {
                state.playback_state = state.playback_intent;
            }
        }
        Self::emit_zone_sync_snapshot(state).await;
        Self::emit_player_state_snapshot(state, None).await;
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
    }

    pub(super) async fn retry_selected_track_request(
        state: &mut ZoneState,
        reply: RpcReplyPort<Result<(), PreciseCommitError>>,
        input_id: Option<u64>,
        authority: InputAuthority,
    ) {
        let mut request = state
            .source_preparation
            .selection
            .as_ref()
            .expect("pending selection")
            .request
            .clone();
        request.id = input_id.unwrap_or_else(crate::music_player::selection::next_selection_id);
        request.activate = true;
        request.authority = authority;
        Self::start_selected_track_request(state, request, SelectionReply::Control(reply), false).await;
    }

    pub(super) fn project_selected_track_request(state: &ZoneState, snapshot: &mut PlayerState) {
        use lianyin_share::structs::player_state::PlaybackSelectionPhase;

        let current_can_navigate = state.current_index.is_some() && Self::active_len(state) > 0;
        let Some(selected) = state.source_preparation.selection.as_ref() else {
            if state.source_preparation.latest_selection_id != 0 {
                snapshot.selection = Some(lianyin_share::structs::player_state::PlaybackSelectionProjection {
                    request_id: state.source_preparation.latest_selection_id,
                    can_navigate: current_can_navigate,
                    phase: PlaybackSelectionPhase::Adopted,
                });
            }
            return;
        };
        snapshot.selection = Some(lianyin_share::structs::player_state::PlaybackSelectionProjection {
            request_id: selected.request.id,
            phase: if selected.committed {
                PlaybackSelectionPhase::Adopted
            } else if selected.busy() {
                PlaybackSelectionPhase::Preparing
            } else {
                PlaybackSelectionPhase::SettledUncommitted
            },
            can_navigate: (selected.committed && current_can_navigate)
                || (!selected.committed
                    && selected
                        .request
                        .queue_id
                        .as_deref()
                        .zip(selected.request.music_id.as_ref())
                        .is_some_and(|(queue, music)| {
                            Self::selection_navigation_index(state, queue, music, selected.request.cursor.as_ref())
                                .is_some()
                        })),
        });
        if selected.committed {
            return;
        }
        snapshot.music_id = selected.request.music_id.clone();
        snapshot.source_format = None;
        snapshot.track_selection = selected
            .request
            .music
            .as_ref()
            .and_then(|music| music.selection.clone());
        snapshot.music_list_id = selected.request.queue_id.clone();
        snapshot.play_cursor = selected.request.cursor.clone();
        let known_queue_entry =
            snapshot.music_id.is_some() && snapshot.music_list_id.is_some() && snapshot.play_cursor.is_some();
        let duration_ms = selected
            .request
            .music
            .as_ref()
            .map_or(0, |music| u64::from(music.duration_ms));
        snapshot.playback_source = Some(lianyin_share::structs::player_state::PlaybackSourceProjection {
            background: if known_queue_entry {
                lianyin_share::structs::player_state::PlaybackBackgroundIdentity::Queue
            } else {
                lianyin_share::structs::player_state::PlaybackBackgroundIdentity::Idle
            },
            can_seek: known_queue_entry && duration_ms > 0,
            live_program: None,
        });
        snapshot.active_working_order = None;
        snapshot.active_queue_playback_state = None;
        snapshot.title = Some(
            selected
                .request
                .music
                .as_ref()
                .map(|m| m.title.clone())
                .unwrap_or_default(),
        );
        snapshot.artist = Some(
            selected
                .request
                .music
                .as_ref()
                .map(|m| m.artist.clone())
                .unwrap_or_default(),
        );
        snapshot.alias = Some(Vec::new());
        snapshot.quality = Some(
            selected
                .request
                .music
                .as_ref()
                .map(|music| music.quality.clone())
                .unwrap_or_default(),
        );
        snapshot.album = Some(
            selected
                .request
                .music
                .as_ref()
                .map(|m| m.album.clone())
                .unwrap_or_default(),
        );
        snapshot.cover_hash = Some(
            selected
                .request
                .music
                .as_ref()
                .map(|m| m.cover_hash.clone())
                .unwrap_or_default(),
        );
        snapshot.playback_position = Some(PlaybackPosition {
            current_ms: selected.request.position_ms,
            total_ms: duration_ms,
            ..Default::default()
        });
        snapshot.precise_progress = None;
        snapshot.playback_state = Some(if selected.busy() && selected.request.activate {
            PlaybackState::Buffering
        } else {
            state.playback_state
        });
        snapshot.playback_control = Some(PlaybackControlProjection {
            next_action: if selected.busy() && selected.request.activate {
                PlaybackControlAction::Pause
            } else {
                PlaybackControlAction::Play
            },
            waiting_for_playback: selected.busy() && selected.request.activate,
        });
    }
}
