//! Queue mutations are facts; execution settlement stays with the playback owner.
use super::*;
use crate::music_player::types::{QueueDeletionReply, QueueExecutionError, QueueExecutionResult};
use lianyin_share::structs::music::MusicListEntryId;
use ractor::RpcReplyPort;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct QueueCandidateIdentity {
    pub(super) queue_id: String,
    pub(super) cursor: PlayCursor,
}

impl QueueCandidateIdentity {
    pub(super) fn is_valid(&self) -> bool {
        match &self.cursor {
            PlayCursor::ExplicitEntry { entry_id } => crate::db::AppDb::get()
                .get_list_entry_ids(&self.queue_id)
                .is_ok_and(|entries| entries.contains(entry_id)),
            _ => crate::db::AppDb::get()
                .get_music_list(&self.queue_id)
                .is_ok_and(|queue| queue.is_some()),
        }
    }
    pub(super) fn matches_deletion(&self, queue_id: &str, entry: Option<&MusicListEntryId>) -> bool {
        self.queue_id == queue_id
            && entry.is_none_or(|entry_id| {
                self.cursor
                    == PlayCursor::ExplicitEntry {
                        entry_id: entry_id.clone(),
                    }
            })
    }
}

impl Zone {
    pub(super) fn current_queue_candidate(state: &ZoneState) -> Option<QueueCandidateIdentity> {
        Some(QueueCandidateIdentity {
            queue_id: state.music_list.as_ref()?.id.clone(),
            cursor: Self::current_play_cursor(state)?,
        })
    }

    pub(super) fn message_queue_candidate(state: &ZoneState, message: &ZoneMessage) -> Option<QueueCandidateIdentity> {
        match message {
            ZoneMessage::LoadMusicList {
                music_list,
                start_music_id,
                start_play_cursor,
                ordered_music_ids,
                ordered_play_cursors,
            }
            | ZoneMessage::LoadMusicListAuthorized {
                music_list,
                start_music_id,
                start_play_cursor,
                ordered_music_ids,
                ordered_play_cursors,
                ..
            } => {
                let resolved_ids;
                let ids = match ordered_music_ids {
                    Some(ids) => ids,
                    None => {
                        resolved_ids = Self::resolve_music_ids_from_list(music_list).ok()?;
                        &resolved_ids
                    }
                };
                let resolved_cursors;
                let cursors = match ordered_play_cursors {
                    Some(cursors) => cursors,
                    None => {
                        resolved_cursors = Self::resolve_play_cursors_from_list(music_list).ok()??;
                        &resolved_cursors
                    }
                };
                let index = Self::source_queue_start_index(
                    ids,
                    Some(cursors),
                    start_music_id.as_ref(),
                    start_play_cursor.as_ref(),
                )
                .ok()?;
                Some(QueueCandidateIdentity {
                    queue_id: music_list.id.clone(),
                    cursor: cursors.get(index)?.clone(),
                })
            }
            _ => {
                let index = match message {
                    ZoneMessage::NavigateTo {
                        queue_id,
                        music_id,
                        cursor,
                        ..
                    } => Self::selection_navigation_index(state, queue_id, music_id, cursor.as_ref())?,
                    ZoneMessage::Next(_) | ZoneMessage::NextAuthorized { .. } => {
                        (state.current_index? + 1) % Self::active_len(state).max(1)
                    }
                    ZoneMessage::Previous(_) | ZoneMessage::PreviousAuthorized { .. } => state
                        .current_index?
                        .checked_sub(1)
                        .unwrap_or(Self::active_len(state).saturating_sub(1)),
                    ZoneMessage::AutoNext { .. } => Self::auto_next_index(state)?,
                    _ => state.current_index?,
                };
                Some(QueueCandidateIdentity {
                    queue_id: state.music_list.as_ref()?.id.clone(),
                    cursor: Self::active_play_cursor_at(state, index)?,
                })
            }
        }
    }

    pub(super) fn filter_queue_message_membership(message: &mut ZoneMessage) -> Result<(), PreciseCommitError> {
        let (queue, start_cursor, start_music, ids, cursors) = match message {
            ZoneMessage::LoadMusicList {
                music_list,
                start_music_id,
                start_play_cursor,
                ordered_music_ids,
                ordered_play_cursors,
            }
            | ZoneMessage::LoadMusicListAuthorized {
                music_list,
                start_music_id,
                start_play_cursor,
                ordered_music_ids,
                ordered_play_cursors,
                ..
            } => (
                music_list,
                start_play_cursor,
                start_music_id,
                ordered_music_ids,
                ordered_play_cursors,
            ),
            _ => return Ok(()),
        };
        let Some(ordered_ids) = ids.as_mut() else {
            return Ok(());
        };
        let Some(ordered_cursors) = cursors.as_mut() else {
            return Ok(());
        };
        if ordered_ids.len() != ordered_cursors.len() {
            return Err(PreciseCommitError::MissingProducer);
        }
        let index = Self::source_queue_start_index(
            ordered_ids,
            Some(ordered_cursors),
            start_music.as_ref(),
            start_cursor.as_ref(),
        )?;
        let target = ordered_cursors
            .get(index)
            .cloned()
            .ok_or(PreciseCommitError::MissingProducer)?;
        let members = crate::db::AppDb::get()
            .get_list_entry_ids(&queue.id)
            .map_err(|_| PreciseCommitError::MissingProducer)?;
        let valid = |cursor: &PlayCursor| match cursor {
            PlayCursor::ExplicitEntry { entry_id } => members.contains(entry_id),
            _ => true,
        };
        if !valid(&target) {
            return Err(PreciseCommitError::StaleExecution);
        }
        let filtered = ordered_ids
            .drain(..)
            .zip(ordered_cursors.drain(..))
            .filter(|(_, cursor)| valid(cursor))
            .collect::<Vec<_>>();
        for (music, cursor) in filtered {
            ordered_ids.push(music);
            ordered_cursors.push(cursor);
        }
        *start_cursor = Some(target);
        Ok(())
    }

    pub(super) fn queue_candidate_is_valid(candidate: Option<&QueueCandidateIdentity>) -> bool {
        candidate.is_none_or(QueueCandidateIdentity::is_valid)
    }

    pub(super) fn capture_queue_deletion_reply(
        state: &ZoneState,
        reply: RpcReplyPort<QueueExecutionResult>,
        _candidate_operation: Option<(uuid::Uuid, DeviceId)>,
    ) -> QueueDeletionReply {
        QueueDeletionReply {
            reply,
            superseded: false,

            execution_id: state
                .zone_audio_hub
                .owned_execution()
                .map(|execution| execution.execution_id),
            output_scopes: state
                .precise_outputs
                .values()
                .map(|output| output.scope.clone())
                .chain(
                    Self::preparing_precise_output_bindings(state)
                        .into_iter()
                        .map(|binding| binding.scope),
                )
                .collect(),
            successor_output_scopes: Vec::new(),
        }
    }

    pub(super) fn settle_queue_deletion(
        state: &ZoneState,
        obligation: QueueDeletionReply,
        error: Option<PreciseCommitError>,
    ) {
        let superseded = obligation.superseded
            || error.as_ref().is_some_and(|error| {
                matches!(
                    error,
                    PreciseCommitError::StaleExecution | PreciseCommitError::PlaybackCancelled(_)
                )
            });
        let successor_cleanup_required = superseded || error.is_some();
        let pending_cleanup = false
            || obligation.execution_id.is_some_and(|id| {
                state
                    .zone_audio_hub
                    .owned_execution()
                    .is_some_and(|execution| execution.execution_id == id)
                    || state
                        .retiring_executions
                        .values()
                        .any(|retired| retired.transaction.execution.execution_id == id)
            })
            || obligation
                .output_scopes
                .iter()
                .chain(
                    obligation
                        .successor_output_scopes
                        .iter()
                        .filter(|_| successor_cleanup_required),
                )
                .any(|scope| {
                    state.precise_outputs.values().any(|output| &output.scope == scope)
                        || Self::precise_admission_cleanup_bindings(state).any(|binding| &binding.scope == scope)
                });
        let failure = if superseded && !pending_cleanup {
            None
        } else {
            error
                .or_else(|| {
                    pending_cleanup.then(|| {
                        PreciseCommitError::CleanupUnproven(
                            obligation
                                .output_scopes
                                .iter()
                                .chain(
                                    obligation
                                        .successor_output_scopes
                                        .iter()
                                        .filter(|_| successor_cleanup_required),
                                )
                                .map(|scope| scope.participant_id.clone())
                                .collect(),
                        )
                    })
                })
                .map(QueueExecutionError::Handoff)
        };
        let _ = obligation.reply.send(QueueExecutionResult { superseded, failure });
    }

    pub(super) fn supersede_precise_queue_operation(state: &mut ZoneState, message: ZoneMessage) {
        match message {
            ZoneMessage::CompleteQueueDeletion { mut reply, .. } => {
                reply.superseded = true;
                if let Some(transaction) = state.zone_audio_hub.teardown_transaction_mut() {
                    transaction.superseded_queue_deletions.push(reply);
                } else {
                    Self::settle_queue_deletion(state, reply, Some(PreciseCommitError::StaleExecution));
                }
            }
            message => Self::reply_precise_replacement_failure(state, message, PreciseCommitError::StaleExecution),
        }
    }

    pub(super) fn clear_deleted_queue_selection(state: &mut ZoneState, whole_queue: bool) {
        if whole_queue {
            state.music_list = None;
        }
        state.music_ids.clear();
        state.play_cursors = None;
        state.current_index = None;
        state.audio_inputs.retained_queue_position = None;
        if !state.audio_inputs.is_queue_background() {
            return;
        }
        state
            .source_preparation
            .select_entry(crate::music_player::selection::next_selection_id());
        state.current_track = None;
        state.position.total_ms = 0;
        Self::set_position_snapshot(state, 0);
        state.position_anchor_started_at = None;
        state.playback_loop.stop();
        state.is_transitioning = false;
    }

    pub(super) async fn delete_queue_fact(
        state: &mut ZoneState,
        playlist_id: String,
        entry_id: Option<MusicListEntryId>,
        reply: RpcReplyPort<QueueExecutionResult>,
    ) {
        // Queue edits do not own an independent input's execution. Real queue
        // backgrounds, including rebuilt mixers, use the ordinary retirement.
        if !state.audio_inputs.is_queue_background() {
            let current_queue = state.music_list.as_ref().is_some_and(|queue| queue.id == playlist_id);
            Self::cancel_deleted_selection(state, &playlist_id, entry_id.as_ref());
            if current_queue {
                if let Some(entry_id) = &entry_id {
                    Self::remove_queue_entry_from_runtime(state, &playlist_id, entry_id);
                } else {
                    Self::clear_deleted_queue_selection(state, true);
                }
            }
            Self::save_playback_state(state, None).await;
            Self::emit_player_state_snapshot(state, None).await;
            let _ = reply.send(QueueExecutionResult {
                superseded: false,
                failure: None,
            });
            return;
        }
        let selected_removed = Self::cancel_deleted_selection(state, &playlist_id, entry_id.as_ref());
        let matches = |candidate: &QueueCandidateIdentity| candidate.matches_deletion(&playlist_id, entry_id.as_ref());

        let current_removed = Self::current_queue_candidate(state).as_ref().is_some_and(matches)
            || (entry_id.is_none() && state.music_list.as_ref().is_some_and(|queue| queue.id == playlist_id));

        let source_removed = state
            .source_preparation
            .current
            .as_ref()
            .and_then(|pending| pending.queue_candidate.as_ref())
            .is_some_and(matches);
        let ready_removed = state
            .ready_precise_operation
            .as_ref()
            .and_then(|ready| Self::message_queue_candidate(state, &ready.operation.successor))
            .as_ref()
            .is_some_and(matches);
        let retiring_removed = state
            .zone_audio_hub
            .teardown_transaction()
            .and_then(|transaction| transaction.pending_operation.as_ref())
            .and_then(|operation| Self::message_queue_candidate(state, &operation.successor))
            .as_ref()
            .is_some_and(matches);
        if selected_removed || source_removed || current_removed || ready_removed || retiring_removed {
            Self::cancel_source_preparation(state);
            Self::discard_pending_precise_source_candidate(state);
            if ready_removed {
                Self::discard_ready_precise_operation(state);
            }
            Self::cancel_precise_playback_admission(state);
            Self::cancel_precise_member_admissions(state);
        }
        let current_queue = state.music_list.as_ref().is_some_and(|queue| queue.id == playlist_id);
        let current_removed = current_queue
            && entry_id.as_ref().is_none_or(|entry_id| {
                Self::current_play_cursor(state)
                    == Some(PlayCursor::ExplicitEntry {
                        entry_id: entry_id.clone(),
                    })
            });
        let execution_removed = current_removed;
        if !execution_removed && !retiring_removed {
            if selected_removed {
                Self::emit_player_state_snapshot(state, None).await;
            }
            if current_queue && let Some(entry_id) = &entry_id {
                Self::remove_queue_entry_from_runtime(state, &playlist_id, entry_id);
                Self::emit_player_state_snapshot(state, None).await;
            }
            if (selected_removed || source_removed || ready_removed) && state.zone_audio_hub.owned_execution().is_none()
            {
                state.playback_state = PlaybackState::Stopped;
                state.playback_intent = PlaybackState::Stopped;
                Self::emit_player_state_snapshot(state, None).await;
            }
            if selected_removed {
                Self::emit_zone_sync_snapshot(state).await;
            }
            // The candidate's original completion/cleanup still owns progress;
            // cancellation alone cannot prove its independent output retired.
            let failure = None;
            let _ = reply.send(QueueExecutionResult {
                superseded: false,
                failure,
            });
            return;
        }
        let reply = Self::capture_queue_deletion_reply(state, reply, None);
        let has_precise_execution = state.zone_audio_hub.owned_execution().is_some();
        let intent = state.playback_intent;
        // Playing alone may be the projection of a cancelled first candidate.
        // Decide continuation before retiring the actual execution; completion
        // then consumes this decision through the playback owner.
        let can_continue = has_precise_execution;
        let reload = !retiring_removed
            && entry_id.is_some()
            && (Self::active_len(state) > 1 || !current_removed)
            && (intent != PlaybackState::Playing || can_continue);
        // Capture the original cursor/output identity in teardown before removing selection.
        let deferred = if has_precise_execution {
            let reason = if (reload || state.audio_inputs.overlay.is_some()) && intent == PlaybackState::Playing {
                PreciseTeardownReason::Replacement
            } else {
                PreciseTeardownReason::Stop
            };
            match Self::begin_precise_teardown_with_successor(
                state,
                reason,
                ZoneMessage::CompleteQueueDeletion { reload, reply },
            ) {
                Ok(_) => None,
                Err((error, message)) => Some((message, Some(Self::precise_commit_error_from_teardown(error)))),
            }
        } else {
            Some((ZoneMessage::CompleteQueueDeletion { reload, reply }, None))
        };
        if let Some(entry_id) = &entry_id {
            Self::remove_queue_entry_from_runtime(state, &playlist_id, entry_id);
            state
                .source_preparation
                .select_entry(crate::music_player::selection::next_selection_id());
        } else {
            Self::clear_deleted_queue_selection(state, true);
        }
        state.current_track = None;
        state.position.total_ms = 0;
        Self::set_position_snapshot(state, 0);
        if !reload && state.audio_inputs.overlay.is_none() {
            state.playback_intent = PlaybackState::Stopped;
        }
        if let Some((ZoneMessage::CompleteQueueDeletion { reload, reply }, error)) = deferred {
            if let Some(error) = error {
                Self::settle_queue_deletion(state, reply, Some(error));
            } else if state.precise_playback_admission.is_some() {
                Self::replace_playback_admission_successor(
                    state,
                    Some(ZoneMessage::CompleteQueueDeletion { reload: false, reply }),
                );
            } else {
                // No committed execution means no continuation grant. Preserve terminal intent.
                state.playback_state = if reload { intent } else { PlaybackState::Stopped };
                Self::emit_player_state_snapshot(state, None).await;
                Self::settle_queue_deletion(state, reply, None);
            }
        }
        if selected_removed {
            Self::emit_zone_sync_snapshot(state).await;
        }
        Self::emit_player_state_snapshot(state, None).await;
    }

    pub(super) async fn complete_queue_deletion(state: &mut ZoneState, reload: bool, reply: QueueDeletionReply) {
        let overlay_remains = !reload && state.audio_inputs.overlay.is_some();
        if overlay_remains {
            state.audio_inputs.background = super::audio_inputs::BackgroundBinding::Empty;
            state.audio_inputs.queue_input = None;
        }
        if overlay_remains && state.playback_intent == PlaybackState::Playing {
            match state
                .zone_audio_hub
                .take_internal_replacement_grant(&state.zone_id, PreciseOperationKind::TrackReplacement)
            {
                Ok(grant) => Self::start_bound_audio_rebuild(
                    state,
                    grant,
                    Some(super::audio_inputs::AudioInputCompletion::Queue(reply)),
                    None,
                ),
                Err(error) => Self::settle_queue_deletion(state, reply, Some(error)),
            }
            return;
        }
        let result = if reload && state.playback_intent == PlaybackState::Playing {
            Self::commit_internal_precise_replacement(state, PreciseOperationKind::TrackReplacement).await
        } else {
            state.playback_state = if reload || overlay_remains {
                state.playback_intent
            } else {
                PlaybackState::Stopped
            };
            state.playback_loop.stop();
            Ok(())
        };
        if result.is_ok() && state.precise_playback_admission.is_some() {
            Self::complete_precise_queue_deletion_reply(state, reply);
            return;
        }
        let error = result.err();
        Self::emit_player_state_snapshot(state, None).await;
        let current_music = state
            .current_index
            .and_then(|index| Self::active_music_id_at(state, index));
        Self::save_playback_state(state, current_music).await;
        Self::settle_queue_deletion(state, reply, error);
    }
}
