use super::*;
use crate::music_player::types::PreciseOperationGrant;
use lianyin_share::structs::player_state::{DEFAULT_ZONE_ID, ZoneTransportPreference};

mod source;
use source::SupplySourcePreparation;

pub(super) struct SupplyReplacement {
    id: uuid::Uuid,
    grant: Option<PreciseOperationGrant>,
    reply: Option<ractor::RpcReplyPort<Result<CommittedZoneTransportReplacement, PreciseCommitError>>>,
    previous_playback_state: PlaybackState,
    expired: bool,
    deadline: Option<SupplyDeadline>,
    retiring_precise: bool,
    needs_precise_boundary: bool,
    stage: SupplyStage,
}

// The supply operation owns source preparation and intent. Output admission
// and retirement keep their resources in the existing Zone owners.
enum SupplyStage {
    Retiring,
    AudioInput,
    Source(SupplySourcePreparation),
    Output(CancellationToken),
}

impl SupplyReplacement {
    pub(super) fn retirement_overdue(&self) -> bool {
        self.retiring_precise && self.expired
    }

    fn cancel_preparation(&mut self) {
        match &self.stage {
            SupplyStage::Source(_) => self.stage = SupplyStage::Retiring,
            SupplyStage::Output(cancelled) => cancelled.cancel(),
            SupplyStage::AudioInput => self.stage = SupplyStage::Retiring,
            SupplyStage::Retiring => {}
        }
    }
}

struct SupplyDeadline(tokio::task::JoinHandle<()>);

impl Drop for SupplyDeadline {
    fn drop(&mut self) {
        self.0.abort();
    }
}

// A stable quiet state does not acquire an execution merely by changing the transport preference.
// Buffering belongs to the active path and must retain the actual user intent.
fn supply_resume_state(state: PlaybackState, intent: PlaybackState) -> PlaybackState {
    match state {
        PlaybackState::Playing | PlaybackState::Buffering => intent,
        quiet => quiet,
    }
}

impl Zone {
    pub(super) async fn publish_supply_replacement(
        state: &mut ZoneState,
        execution_error: Option<PreciseCommitError>,
    ) -> CommittedZoneTransportReplacement {
        let mut replacement = CommittedZoneTransportReplacement {
            committed_snapshot: Self::build_committed_sync_snapshot(state),
            playback_state: state.playback_state,
            execution_error,
            publication_error: None,
        };
        match Self::commit_and_publish_zone_sync_snapshot(state).await {
            Ok((committed, _, _, _)) => {
                replacement.committed_snapshot = committed;
                // The existing projection checks the currently selected Zone;
                // background settings only publish their scoped Zone snapshot.
                Self::emit_player_state_snapshot(state, None).await;
            }
            Err(error) => {
                tracing::warn!(zone_id = %state.zone_id, %error, "saved transport setting publication failed");
                replacement.committed_snapshot = Self::build_committed_sync_snapshot(state);
                replacement.publication_error = Some(error.to_string());
            }
        }
        replacement
    }

    pub(super) async fn set_preference(
        state: &mut ZoneState,
        mut preference: lianyin_share::structs::player_state::ZonePreference,
        grant: PreciseOperationGrant,
        reply: ractor::RpcReplyPort<Result<CommittedZoneTransportReplacement, PreciseCommitError>>,
    ) {
        if reply.is_closed() {
            return;
        }
        let validation = if !grant.uses_current_selection_revision() {
            Err(PreciseCommitError::StaleExecution)
        } else {
            Self::validate_precise_operation_grant(state, Some(&grant), PreciseOperationKind::ModeReplacement)
        };
        if let Err(error) = validation {
            let _ = reply.send(Err(error));
            return;
        }
        use lianyin_share::structs::player_state::ZonePreference;
        if state.zone_id == DEFAULT_ZONE_ID
            && matches!(preference,ZonePreference::Transport(mode) if mode!=ZoneTransportPreference::Raw)
        {
            let _ = reply.send(Err(PreciseCommitError::FixedDefaultTransport));
            return;
        }
        if let ZonePreference::Channels(changes) = &mut preference {
            for map in changes.values_mut().flatten() {
                // An unconnected port is implicit, but an empty device map is still manual.
                map.retain(|_, sources| !sources.is_empty());
            }
            if let Err(error) = Self::check_channel_ports(state, changes).await {
                let _ = reply.send(Err(error));
                return;
            }
        }
        match crate::db::AppDb::get().set_zone_preference(&state.zone_id, grant.authority_revision(), &preference) {
            Ok(true) => {}
            Ok(false) => {
                let _ = reply.send(Err(PreciseCommitError::StaleExecution));
                return;
            }
            Err(error) => {
                tracing::warn!(%error, "zone preference was not saved");
                let _ = reply.send(Err(PreciseCommitError::OwnerCommitFailed));
                return;
            }
        }
        let reply = match preference {
            ZonePreference::Channels(changes) => {
                // Only an audible binding needs a new execution. Source preparation
                // reads the live map, and an in-flight Attach rechecks it at commit.
                let restart = state.playback_intent == PlaybackState::Playing
                    && state.zone_audio_hub.committed_execution().is_some()
                    && state.zone_audio_hub.teardown_transaction().is_none()
                    && changes.iter().any(|(id, map)| {
                        state.output_channels.get(id) != map.as_ref() && state.precise_outputs.contains_key(id)
                    });
                lianyin_share::structs::player_state::apply_channel_changes(&mut state.output_channels, &changes);
                // Wiring lives on the host's member details. Do not wait for a
                // remote release or publish it on every sync snapshot.
                let _ = reply.send(Ok(CommittedZoneTransportReplacement::accepted(
                    Self::build_committed_sync_snapshot(state),
                    state.playback_state,
                )));
                if !restart {
                    return;
                }
                None
            }
            ZonePreference::Source(value) if state.source_preference != value => {
                state.source_preference = value;
                let _ = reply.send(Ok(Self::publish_supply_replacement(state, None).await));
                return;
            }
            ZonePreference::Transport(value) if state.transport_preference != value => {
                state.transport_preference = value;
                let quiet = matches!(state.playback_state, PlaybackState::Paused | PlaybackState::Stopped);
                if (quiet || state.playback_intent != PlaybackState::Playing)
                    && state.source_preparation.replacement.is_none()
                {
                    let _ = reply.send(Ok(Self::publish_supply_replacement(state, None).await));
                    return;
                }
                Some(reply)
            }
            _ => {
                let _ = reply.send(Ok(CommittedZoneTransportReplacement::accepted(
                    Self::build_committed_sync_snapshot(state),
                    state.playback_state,
                )));
                return;
            }
        };
        state.zone_audio_hub.cancel_source_continuation();
        Self::defer_selected_track_for_supply(state);
        Self::cancel_source_preparation(state);
        Self::cancel_precise_member_admissions(state);
        Self::replace_playback_admission_successor(state, None);
        Self::begin_or_replace_supply_replacement(state, Some(grant), reply, true).await;
        Self::emit_zone_sync_snapshot(state).await;
        Self::emit_player_state_snapshot(state, None).await;
    }

    pub(super) fn cancel_audio_supply_candidate(state: &mut ZoneState) {
        if let Some((intent, position)) = state.audio_inputs.release_quiet_background() {
            state.playback_intent = intent;
            Self::set_position_snapshot(state, position);
        }
        if let Some(pending) = state.source_preparation.replacement.as_mut() {
            pending.cancel_preparation();
        }
        Self::wake_supply_replacement(state);
    }

    pub(super) async fn revoke_member_supply_preparation(
        state: &mut ZoneState,
        client: lianyin_share::EndpointId,
        membership_id: uuid::Uuid,
    ) -> bool {
        let revoked = state
            .source_preparation
            .replacement
            .as_ref()
            .and_then(|pending| pending.grant.as_ref())
            .is_some_and(|grant| grant.revoke_member(client, membership_id));
        if !revoked {
            return false;
        }
        // Retain renderer reservations and retirement in their original owners.
        Self::cancel_audio_supply_candidate(state);
        Self::fail_audio_input_candidate(state, PreciseCommitError::StaleExecution).await;
        Self::finish_audio_mixer_commit(state, Err(PreciseCommitError::StaleExecution)).await;
        if let Some(reply) = state
            .source_preparation
            .replacement
            .as_mut()
            .and_then(|pending| pending.reply.take())
        {
            let _ = reply.send(Err(PreciseCommitError::StaleExecution));
        }
        if state.playback_intent == PlaybackState::Playing {
            state.playback_intent = PlaybackState::Paused;
        }
        true
    }

    pub(super) async fn fail_audio_supply_preparation(state: &mut ZoneState, error: PreciseCommitError) {
        if let Some(pending) = state.source_preparation.replacement.take() {
            Self::finish_failed_supply_request(state, error, pending.reply).await;
        }
    }

    pub(super) async fn begin_audio_supply_replacement(state: &mut ZoneState, grant: PreciseOperationGrant) {
        Self::begin_or_replace_supply_replacement(state, Some(grant), None, false).await;
    }

    pub(super) fn start_audio_supply_renderer(
        state: &mut ZoneState,
        grant: PreciseOperationGrant,
    ) -> Result<(), PreciseCommitError> {
        let operation = Self::audio_input_operation(state, &grant).ok_or(PreciseCommitError::StaleExecution)?;
        let resume_position_ms = state.position.current_ms;
        Self::start_supply_output_admission(state, grant, operation, resume_position_ms)
    }

    fn start_supply_output_admission(
        state: &mut ZoneState,
        grant: PreciseOperationGrant,
        operation: PreciseOperationKind,
        resume_position_ms: u64,
    ) -> Result<(), PreciseCommitError> {
        let id = state
            .source_preparation
            .replacement
            .as_ref()
            .ok_or(PreciseCommitError::StaleExecution)?
            .id;
        let cancelled = CancellationToken::new();
        let input = Self::precise_admission_input(
            state,
            grant,
            operation,
            resume_position_ms,
            state.participants.clone(),
            cancelled.clone(),
        )?;
        Self::begin_supply_output_admission(state, id, input)?;
        state
            .source_preparation
            .replacement
            .as_mut()
            .expect("pending supply replacement owns the output continuation")
            .stage = SupplyStage::Output(cancelled);
        Ok(())
    }

    pub(super) async fn finish_supply_output_admission(
        state: &mut ZoneState,
        id: uuid::Uuid,
        result: Result<u64, PreciseCommitError>,
        cancelled: bool,
    ) {
        let Some(pending) = state.source_preparation.replacement.as_ref() else {
            return;
        };
        if pending.id != id || !matches!(pending.stage, SupplyStage::Output(_)) {
            return;
        }
        match result {
            Ok(resume_position_ms) => {
                let reply = state
                    .source_preparation
                    .replacement
                    .take()
                    .and_then(|pending| pending.reply);
                Self::set_position_snapshot(state, resume_position_ms);
                state.playback_state = PlaybackState::Playing;
                Self::start_precise_playback_progress(state);
                Self::finish_audio_mixer_commit(state, Ok(())).await;
                let replacement = Self::publish_supply_replacement(state, None).await;
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(replacement));
                }
            }
            Err(error) => {
                Self::finish_audio_mixer_commit(state, Err(error.clone())).await;
                if cancelled && !matches!(error, PreciseCommitError::CleanupUnproven(_)) {
                    Self::wake_supply_replacement(state);
                    return;
                }
                let reply = state
                    .source_preparation
                    .replacement
                    .as_mut()
                    .and_then(|pending| pending.reply.take());
                Self::finish_failed_supply_request(state, error, reply).await;
                Self::wake_supply_replacement(state);
            }
        }
    }

    pub(super) fn invalidate_supply_preparation_after_selection(state: &mut ZoneState) {
        if let Some(pending) = state.source_preparation.replacement.as_mut() {
            pending.cancel_preparation();
            Self::wake_supply_replacement(state);
        }
    }

    async fn finish_supply_for_selected_track(
        state: &mut ZoneState,
        reply: Option<ractor::RpcReplyPort<Result<CommittedZoneTransportReplacement, PreciseCommitError>>>,
    ) {
        // The configuration has committed and retirement has its own proof.
        // Preparing the selected track is the selection owner's responsibility.
        state.sync_state = ZoneSyncState::Disabled;
        // Retirement has finished. The selected source may still be waiting,
        // but it must not re-enter the old Pausing/teardown-successor branch.
        state.playback_state = match state.playback_intent {
            PlaybackState::Playing => PlaybackState::Buffering,
            intent => intent,
        };
        Self::resume_selected_track_after_supply(state);
        let replacement = Self::publish_supply_replacement(state, None).await;
        if let Some(reply) = reply {
            let _ = reply.send(Ok(replacement));
        }
    }
    // An accepted transport preference request can fail after its old execution has retired or
    // its source has started. Stop software work, retain actual output cleanup
    // ownership, and return the committed configuration with its execution error.
    async fn finish_failed_supply_request(
        state: &mut ZoneState,
        error: PreciseCommitError,
        reply: Option<ractor::RpcReplyPort<Result<CommittedZoneTransportReplacement, PreciseCommitError>>>,
    ) {
        state.audio_inputs.release_quiet_background();
        Self::freeze_precise_execution(state);
        Self::fail_selected_track_waiting_for_supply(state, &error).await;
        state.playback_state = PlaybackState::Error;
        state.sync_state = ZoneSyncState::Frozen;
        let replacement = Self::publish_supply_replacement(state, Some(error)).await;
        if let Some(reply) = reply {
            let _ = reply.send(Ok(replacement));
        }
    }

    pub(super) fn invalidate_supply_preparation_after_member_removal(state: &mut ZoneState) {
        if let Some(pending) = state.source_preparation.replacement.as_mut()
            && !matches!(pending.stage, SupplyStage::Output(_))
        {
            pending.cancel_preparation();
            Self::wake_supply_replacement(state);
        }
    }

    pub(super) fn wake_supply_replacement(state: &ZoneState) {
        if let Some(pending) = &state.source_preparation.replacement {
            let _ = state.myself.cast(ZoneMessage::DriveSupplyReplacement {
                id: pending.id,
                zone_lifetime_id: state.zone_lifetime_id,
                expired: false,
            });
        }
    }

    async fn begin_or_replace_supply_replacement(
        state: &mut ZoneState,
        grant: Option<PreciseOperationGrant>,
        reply: Option<ractor::RpcReplyPort<Result<CommittedZoneTransportReplacement, PreciseCommitError>>>,
        configuration_committed: bool,
    ) {
        if let Some(pending) = state.source_preparation.replacement.as_mut() {
            let retry_output_cleanup =
                matches!(pending.stage, SupplyStage::Output(_)) && state.precise_playback_admission.is_none();
            let old_reply = std::mem::replace(&mut pending.reply, reply);
            if let Some(old_reply) = old_reply {
                let _ = old_reply.send(Err(PreciseCommitError::StaleExecution));
            }
            pending.cancel_preparation();
            pending.grant = grant;
            if retry_output_cleanup {
                Self::drive_precise_admission_cleanup(state, true);
            }
            Self::wake_supply_replacement(state);
            return;
        }
        let id = uuid::Uuid::new_v4();
        let previous_playback_state = state.playback_state;
        // Retire the current execution before preparing the new supply. An invalid
        // execution keeps its cleanup owner, even when configuration has committed.
        if state.zone_audio_hub.owned_execution().is_some()
            && let Err(error) = Self::begin_precise_teardown(state, PreciseTeardownReason::Replacement)
        {
            tracing::debug!(zone = %state.zone_id, ?error, "supply replacement could not begin synchronized retirement");
            Self::freeze_precise_execution(state);
            if configuration_committed {
                let result = Self::publish_supply_replacement(state, Some(PreciseCommitError::StaleExecution)).await;
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(result));
                }
            }
            return;
        }
        Self::stop_position_clock(state);
        state.playback_loop.stop();
        Self::discard_ready_precise_operation(state);

        Self::discard_pending_precise_source_candidate(state);

        state.source_preparation.replacement = Some(SupplyReplacement {
            id,
            grant,
            reply,
            previous_playback_state,
            expired: false,
            deadline: None,
            stage: SupplyStage::Retiring,
            retiring_precise: state.zone_audio_hub.owned_execution().is_some(),
            needs_precise_boundary: state.zone_audio_hub.owned_execution().is_some()
                && (state.playback_intent == PlaybackState::Paused || Self::supply_queue_music_id(state).is_some()),
        });
        state.playback_state = PlaybackState::Pausing;

        let zone = state.myself.clone();
        let zone_lifetime_id = state.zone_lifetime_id;
        let clock = state.zone_audio_hub.lifecycle_clock();
        let deadline = clock.now().saturating_add(std::time::Duration::from_millis(
            crate::music_player::sync::queue_depth::PRECISE_COMMIT_BUDGET_MS,
        ));
        let deadline_task = tokio::spawn(async move {
            clock.wait_until(deadline).await;
            let _ = zone.cast(ZoneMessage::DriveSupplyReplacement {
                id,
                zone_lifetime_id,
                expired: true,
            });
        });
        if let Some(pending) = state.source_preparation.replacement.as_mut() {
            pending.deadline = Some(SupplyDeadline(deadline_task));
        }
        Self::wake_supply_replacement(state);
    }

    pub(super) fn begin_quiet_supply_retirement(state: &mut ZoneState, message: &ZoneMessage) -> bool {
        if !matches!(message, ZoneMessage::Pause | ZoneMessage::Stop) {
            return false;
        }
        if state.source_preparation.replacement.is_none() {
            return false;
        }
        let intent = if matches!(message, ZoneMessage::Stop) {
            PlaybackState::Stopped
        } else {
            PlaybackState::Paused
        };
        Self::record_supply_terminal_intent(state, intent);
        true
    }

    pub(super) fn record_supply_terminal_intent(state: &mut ZoneState, intent: PlaybackState) {
        state.playback_intent = intent;
        state.pause_reason = (intent == PlaybackState::Paused).then_some(PauseReason::User);
        if let Some(pending) = state.source_preparation.replacement.as_mut() {
            pending.cancel_preparation();
        }
        if state.zone_audio_hub.owned_execution().is_some() {
            if let Some(pending) = state.source_preparation.replacement.as_mut() {
                pending.retiring_precise = true;
                pending.needs_precise_boundary = intent == PlaybackState::Paused;
            }
            let reason = if intent == PlaybackState::Stopped {
                PreciseTeardownReason::Stop
            } else {
                PreciseTeardownReason::Pause
            };
            // Existing failed retirement still owns late proofs. A failed begin
            // must not delete it or manufacture a new execution/boundary.
            if let Err(error) = Self::begin_precise_teardown(state, reason) {
                tracing::debug!(zone = %state.zone_id, ?error, "supply terminal intent awaits existing synchronized retirement");
            }
        }
        Self::wake_supply_replacement(state);
    }

    pub(super) fn accept_precise_retirement_for_supply(
        state: &mut ZoneState,
        cursor: Option<&crate::music_player::types::FrozenPreciseCursor>,
    ) -> bool {
        let Some(pending) = state.source_preparation.replacement.as_mut() else {
            return false;
        };
        if !pending.retiring_precise {
            return false;
        }
        pending.retiring_precise = false;
        if cursor.is_some() || state.playback_intent == PlaybackState::Stopped {
            pending.needs_precise_boundary = false;
        }
        if state.playback_intent == PlaybackState::Stopped {
            Self::set_position_snapshot(state, 0);
        } else if let Some(cursor) = cursor {
            Self::set_position_snapshot(state, cursor.position_ms);
        }
        state.playback_state = PlaybackState::Pausing;
        state.playback_loop.stop();
        Self::wake_supply_replacement(state);
        true
    }

    async fn finish_quiet_supply_retirement(
        state: &mut ZoneState,
        reply: Option<ractor::RpcReplyPort<Result<CommittedZoneTransportReplacement, PreciseCommitError>>>,
    ) {
        // The current request has no audio execution. Discard prepared software
        // resources as well; lightweight clock metadata remains separately owned.
        Self::discard_pending_precise_source_candidate(state);
        // Retirement has settled the actual owners; no prepared audio remains active.
        state.audio_inputs.release_quiet_background();
        Self::reset_precise_producer(state);
        state.zone_audio_hub.clear();
        // A paused queue has retired its producer, but still owns its file choice.
        if state.playback_intent != PlaybackState::Paused {
            state.precise_source = None;
            state.precise_source_candidate = None;
        }
        state.sync_state = ZoneSyncState::Disabled;
        if let Some(reply) = reply {
            let replacement = Self::publish_supply_replacement(state, None).await;
            let _ = reply.send(Ok(replacement));
            return;
        } else {
            // Pause/Stop callers have their normal Handler path. This later
            // proven terminal state uses the existing owner publication path.
            match Self::commit_zone_owner_projection(state).await {
                Ok(receipt) => {
                    if let Err(error) = Self::publish_zone_owner_commit(state, &receipt).await {
                        tracing::warn!(zone = %state.zone_id, ?error, "quiet supply retirement publication failed after commit");
                    }
                }
                Err(error) => {
                    tracing::warn!(zone = %state.zone_id, %error, "quiet supply retirement owner commit failed");
                    state.playback_state = PlaybackState::Error;
                    state.sync_state = ZoneSyncState::Frozen;
                }
            }
        }
        Self::emit_player_state_snapshot(state, None).await;
        Self::emit_zone_sync_snapshot(state).await;
    }

    pub(super) async fn drive_supply_replacement(
        state: &mut ZoneState,
        id: uuid::Uuid,
        zone_lifetime_id: crate::music_player::types::ZoneLifetimeId,
        expired: bool,
    ) -> Result<(), ActorProcessingErr> {
        let Some(pending) = state.source_preparation.replacement.as_mut() else {
            return Ok(());
        };
        if pending.id != id || state.zone_lifetime_id != zone_lifetime_id {
            return Ok(());
        }
        // This wake may precede admission cleanup or the last healthy receipt.
        // Remember it before either owner can defer the handoff.
        pending.expired |= expired;
        let retiring = pending.retiring_precise;
        // The current admission must return its acquired outputs before the
        // latest supply intent can prepare another execution.
        if state.precise_playback_admission.is_some() {
            return Ok(());
        }
        if Self::drive_supply_source_preparation(state, id, zone_lifetime_id).await {
            return Ok(());
        }
        if retiring {
            let completion = state
                .zone_audio_hub
                .teardown_transaction()
                .map(|transaction| transaction.teardown_id)
                .and_then(|teardown_id| Self::finish_precise_teardown_if_ready(state, teardown_id));
            Self::apply_precise_teardown_completion(state, completion).await;
        }
        let Some(pending) = state.source_preparation.replacement.as_ref() else {
            return Ok(());
        };
        if pending.id != id || state.zone_lifetime_id != zone_lifetime_id {
            return Ok(());
        }
        if matches!(pending.stage, SupplyStage::Output(_)) {
            // The admission has transferred its exact resources to cleanup.
            // Wait on that owner before preparing the superseding source.
            if state
                .zone_audio_hub
                .current_timeline()
                .is_some_and(|timeline| Self::precise_admission_cleanup_for_stream(state, timeline.stream_id).is_some())
            {
                return Ok(());
            }
            if state.playback_intent == PlaybackState::Playing
                && state.playback_state == PlaybackState::Error
                && pending.reply.is_none()
            {
                state.source_preparation.replacement = None;
                Self::resume_selected_track_after_supply(state);
                return Ok(());
            }
        }
        let pending = state
            .source_preparation
            .replacement
            .as_mut()
            .expect("matching supply continuation");
        if matches!(pending.stage, SupplyStage::Output(_)) {
            pending.stage = SupplyStage::Retiring;
        }
        if matches!(pending.stage, SupplyStage::AudioInput) {
            return Ok(());
        }
        if pending.retiring_precise && !pending.expired {
            return Ok(());
        }
        if pending.retiring_precise {
            // Request failure and resource retirement are separate. Keep
            // coordinating both owners until their actual facts arrive.
            let reply = pending.reply.take();
            let unproven = state.precise_outputs.keys().cloned().collect();
            let failure_changed = reply.is_some() || state.playback_state != PlaybackState::Error;
            let error = PreciseCommitError::CleanupUnproven(unproven);
            Self::fail_selected_track_waiting_for_supply(state, &error).await;
            state.playback_state = PlaybackState::Error;
            state.sync_state = ZoneSyncState::Frozen;
            if failure_changed {
                let replacement = Self::publish_supply_replacement(state, Some(error)).await;
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(replacement));
                }
            }
            return Ok(());
        }
        if state.audio_inputs.candidate.is_some() && state.playback_intent == PlaybackState::Playing {
            let grant = state
                .source_preparation
                .replacement
                .as_ref()
                .and_then(|p| p.grant.clone());
            if let Some(grant) = grant {
                state
                    .source_preparation
                    .replacement
                    .as_mut()
                    .expect("pending supply replacement owns renderer preparation")
                    .stage = SupplyStage::AudioInput;
                Self::start_audio_background_preparation(state, grant);
                return Ok(());
            }
        }
        let Some(pending) = state.source_preparation.replacement.take() else {
            return Ok(());
        };
        if Self::selection_waits_for_supply(state) {
            Self::finish_supply_for_selected_track(state, pending.reply).await;
            return Ok(());
        }
        if pending.needs_precise_boundary {
            state.playback_state = PlaybackState::Error;
            state.sync_state = ZoneSyncState::Frozen;
            let replacement = Self::publish_supply_replacement(
                state,
                Some(PreciseCommitError::PresentationBoundaryUnproven(Vec::new())),
            )
            .await;
            if let Some(reply) = pending.reply {
                let _ = reply.send(Ok(replacement));
            }
            return Ok(());
        }
        state.playback_state = match state.playback_intent {
            PlaybackState::Paused => PlaybackState::Paused,
            PlaybackState::Stopped => {
                Self::set_position_snapshot(state, 0);
                PlaybackState::Stopped
            }
            _ if pending.previous_playback_state == PlaybackState::Pausing => {
                // The adopted retirement is now proven complete. Its
                // transient state cannot replace the current intent.
                state.playback_intent
            }
            _ => supply_resume_state(pending.previous_playback_state, state.playback_intent),
        };
        if matches!(state.playback_intent, PlaybackState::Paused | PlaybackState::Stopped) {
            Self::finish_quiet_supply_retirement(state, pending.reply).await;
            return Ok(());
        }
        // Input cancellations and saved wiring may leave no waiting caller.
        // The authorized source, including a live or overlay-only lane, owns the handoff.
        if pending.reply.is_none()
            && (pending.grant.is_none()
                || (Self::supply_queue_music_id(state).is_none()
                    && state.audio_inputs.bound_lanes_for_rebuild().is_none()))
        {
            state.playback_state = PlaybackState::Paused;
            Self::emit_player_state_snapshot(state, None).await;
            return Ok(());
        }
        // Consume the latest transport preference and playback intent now. Requeueing the
        // old user command would let it overwrite a newer Pause/Stop.
        Self::start_supply_source_preparation(state, pending.grant, pending.reply, state.position.current_ms).await;
        Ok(())
    }
}
