//! Member-only admission into an existing execution. Statig owns the finite
//! candidate stages; effects return the one acquired resource value to Zone.
use super::precise_admission::{PreciseAdmissionOutputs, PreciseOutputContext, PreciseOutputTermination};
use super::*;
use crate::music_player::sync::lifecycle_clock::PreciseLifecycleInstant;
use crate::music_player::types::PreciseExecutionMapping;
use crate::music_player::zone_audio_hub::PreciseSourceTerminalScope;
use lianyin_share::structs::{player_state::OutputFeedback, request::ExecutionLivenessAck};
use statig::prelude::*;
use std::sync::atomic::Ordering;

mod device_delay;

/// Private owner-issued permission. It contains no replacement grant or proof.
struct PreciseMemberAdmissionPermit {
    id: uuid::Uuid,
    device_id: DeviceId,
    actor: ActorRef<LocalDeviceMessage>,
    identity: RuntimeBindingIdentity,
    scope: ExecutionLivenessScope,
    old_scope: Option<ExecutionLivenessScope>,
    track_id: uuid::Uuid,
    queue_candidate: Option<super::queue_deletion::QueueCandidateIdentity>,
    mapping: PreciseExecutionMapping,
    context: PreciseOutputContext,
}

#[derive(Clone, Copy)]
enum Event {
    Reserved,
    Attached,
    Scheduled,
    Cancel,
    Failed,
    Returned,
}
#[derive(Default)]
struct Admission;

#[state_machine(initial = "State::reserving()")]
impl Admission {
    #[state(superstate = "active")]
    fn reserving(event: &Event) -> Outcome<State> {
        match event {
            Event::Reserved => Transition(State::preparing()),
            _ => Super,
        }
    }
    #[state(superstate = "active")]
    fn preparing(event: &Event) -> Outcome<State> {
        match event {
            Event::Attached => Transition(State::scheduling()),
            _ => Super,
        }
    }
    #[state(superstate = "active")]
    fn scheduling(event: &Event) -> Outcome<State> {
        match event {
            Event::Scheduled => Transition(State::finished()),
            _ => Super,
        }
    }
    #[superstate]
    fn active(event: &Event) -> Outcome<State> {
        match event {
            Event::Cancel => Transition(State::cancelling()),
            Event::Failed => Transition(State::finished()),
            _ => Handled,
        }
    }
    #[state]
    fn cancelling(event: &Event) -> Outcome<State> {
        match event {
            Event::Returned | Event::Failed => Transition(State::finished()),
            _ => Handled,
        }
    }
    #[state]
    fn finished() -> Outcome<State> {
        Handled
    }
}

pub(super) struct PreciseMemberAdmission {
    permit: PreciseMemberAdmissionPermit,
    machine: StateMachine<Admission>,
    result: tokio::sync::oneshot::Receiver<MemberResult>,
    binding: PreciseOutputBinding,
    terminated: Vec<PreciseOutputTermination>,
    binding_recovered: bool,
    previous_preparation: Option<PreciseAdmissionOutputs>,
    worker: tokio::task::JoinHandle<()>,
}

impl Drop for PreciseMemberAdmission {
    fn drop(&mut self) {
        self.permit.context.cancelled.cancel();
        self.worker.abort();
    }
}

enum Progress {
    Reserved,
    Attached,
    Scheduled(ExecutionLivenessAck, PreciseLifecycleInstant),
}
struct MemberResult {
    outputs: Option<PreciseAdmissionOutputs>,
    progress: Result<Progress, PreciseCommitError>,
}
// Installed before spawn. Aborting an effect drops its borrow, then returns
// these same outputs; the original cleanup ledger receives them at the owner.
struct MemberReturn {
    value: Option<MemberResult>,
    sender: Option<tokio::sync::oneshot::Sender<MemberResult>>,
    zone: ActorRef<ZoneMessage>,
    id: uuid::Uuid,
}
impl Drop for MemberReturn {
    fn drop(&mut self) {
        if let (Some(sender), Some(value)) = (self.sender.take(), self.value.take()) {
            let _ = sender.send(value);
        }
        let _ = self.zone.cast(ZoneMessage::DrivePreciseMemberAdmission { id: self.id });
    }
}

impl PreciseMemberAdmission {
    fn cancel(&mut self) {
        self.permit.context.cancelled.cancel();
        self.machine.handle(&Event::Cancel);
        self.worker.abort();
    }

    /// Re-evaluate only after the old worker and its reservation have returned.
    pub(super) fn supersede(&mut self, reassess: &mut HashSet<DeviceId>) {
        self.cancel();
        reassess.insert(self.permit.device_id.clone());
    }
}

impl MemberReturn {
    /// Construct the return path before spawning. Even an unpolled worker
    /// returns the original reservation if the Zone cancels it.
    fn spawn(
        permit: &PreciseMemberAdmissionPermit,
        stage: &State,
        outputs: Option<PreciseAdmissionOutputs>,
    ) -> (
        tokio::task::JoinHandle<()>,
        tokio::sync::oneshot::Receiver<MemberResult>,
    ) {
        let (sender, result) = tokio::sync::oneshot::channel();
        let ticket = Self {
            value: Some(MemberResult {
                outputs,
                progress: Err(PreciseCommitError::StaleExecution),
            }),
            sender: Some(sender),
            zone: permit.context.zone.clone(),
            id: permit.id,
        };
        let worker = match stage {
            State::Reserving {} => tokio::spawn(ticket.reserve(permit.context.clone())),
            State::Preparing {} => tokio::spawn(ticket.attach()),
            State::Scheduling {} => tokio::spawn(ticket.schedule(permit.scope, permit.mapping.clone())),
            State::Cancelling {} | State::Finished {} => unreachable!("no work after member admission ends"),
        };
        (worker, result)
    }

    async fn reserve(mut self, context: PreciseOutputContext) {
        let value = self.value.as_mut().expect("worker owns its result");
        value.progress = context.reserve().await.outputs.map(|outputs| {
            value.outputs = Some(outputs);
            Progress::Reserved
        });
    }

    async fn attach(mut self) {
        let value = self.value.as_mut().expect("worker owns its result");
        let outputs = value.outputs.as_mut().expect("reserved member resources");
        value.progress = outputs.prepare_member().await.map(|()| Progress::Attached);
    }

    async fn schedule(mut self, scope: ExecutionLivenessScope, mapping: PreciseExecutionMapping) {
        let value = self.value.as_mut().expect("worker owns its result");
        let outputs = value.outputs.as_ref().expect("attached member resources");
        value.progress = outputs
            .schedule_member(scope, &mapping)
            .await
            .map(|(ack, at)| Progress::Scheduled(ack, at));
    }
}

impl Zone {
    pub(super) fn file_recovery_window(
        state: &ZoneState,
    ) -> Option<crate::music_player::types::PreciseRecoveryDeadline> {
        let deadline = state.zone_audio_hub.recovery_deadline()?;
        (state.source_preparation.file.is_some()
            && state.playback_intent == PlaybackState::Playing
            && state.source_preparation.replacement.is_none()
            && state.zone_audio_hub.has_pending_continuation())
        .then_some(deadline)
    }

    /// Last-reader retries enter normal output admission directly. The same
    /// validated file, frozen position and original deadline survive attempts.
    pub(super) async fn restart_file_outputs(state: &mut ZoneState) -> Result<(), PreciseCommitError> {
        if state.precise_playback_admission.is_some() {
            return Ok(());
        }
        let grant = state.zone_audio_hub.recovery_grant(&state.zone_id)?;
        if state.source_preparation.file.is_none() {
            return Err(PreciseCommitError::MissingProducer);
        }
        let metadata = Self::producer_transport_metadata(state).ok_or(PreciseCommitError::MissingProducer)?;
        Self::rebuild_zone_audio_timeline(state, metadata, Self::monotonic_ms());
        Self::begin_precise_playback_admission(
            state,
            grant,
            PreciseOperationKind::TrackReplacement,
            state.position.current_ms,
            Default::default(),
        )
        .await
    }

    pub(super) fn settle_file_recovery_attempt(state: &mut ZoneState, error: &PreciseCommitError) -> bool {
        let Some(deadline) = Self::file_recovery_window(state) else {
            return false;
        };
        if state.zone_audio_hub.lifecycle_clock().now() >= deadline.expires_at {
            let _ = state.myself.cast(ZoneMessage::PreciseRecoveryDeadlineExpired(deadline));
            return true;
        }
        match error {
            PreciseCommitError::SourceFailure(source) if !PreciseParticipantFailure::Source(*source).recoverable() => {
                state.zone_audio_hub.cancel_source_continuation();
                Self::record_source_failure(state, None, *source);
                state.playback_intent = PlaybackState::Paused;
                state.playback_state = PlaybackState::Paused;
                state.pause_reason = Some(PauseReason::SourceFailure);
                return true;
            }
            PreciseCommitError::SourceFailure(_)
            | PreciseCommitError::NoReadyParticipants
            | PreciseCommitError::LivenessExpired(_)
            | PreciseCommitError::CommitIncomplete(_) => {}
            _ => return false,
        }
        state.playback_state = PlaybackState::Buffering;
        true
    }

    /// The ordinary liveness tick retries only proven file failures. The Hub
    /// proof is the sole retry record; a successful new epoch removes it.
    pub(super) fn retry_file_reader_recovery(state: &mut ZoneState) {
        if state.source_preparation.file.is_none() || !Self::precise_member_execution_available(state) {
            return;
        }
        let execution = state.zone_audio_hub.committed_execution().expect("available execution");
        let retry = state
            .zone_audio_hub
            .proven_fenced_participants()
            .iter()
            .filter(|(device, proof)| {
                proof.retry_file
                    && proof.scope.execution_id == execution.execution_id
                    && proof.scope.authority_revision == execution.authority_revision
                    && proof.scope.stream_id == execution.stream_id
                    && proof.scope.generation == execution.generation
                    && state.device_ids.contains(device)
                    && !state.precise_member_admissions.contains_key(*device)
                    && !state.precise_outputs.contains_key(*device)
            })
            .map(|(device, _)| device.clone())
            .collect::<Vec<_>>();
        for device in retry {
            if Self::precise_cleanup_conflicts(state, std::slice::from_ref(&device)).is_empty() {
                // Normal Reserve/Attach revalidates the binding and opens/seeks
                // at the output; no retry fact grants source availability.
                let _ = Self::start_precise_member_admission(state, device);
            }
        }
    }

    /// This is execution validity only, independent of a changed target roster.
    pub(super) fn precise_member_execution_available(state: &ZoneState) -> bool {
        let hub = &state.zone_audio_hub;
        let Some(execution) = hub.committed_execution() else {
            return false;
        };
        let Some(producer_id) = Self::current_producer_id(state) else {
            return false;
        };
        state.playback_state == PlaybackState::Playing
            && state.playback_intent == PlaybackState::Playing
            && state.source_preparation.replacement.is_none()
            && state.precise_playback_admission.is_none()
            && !Self::has_pending_precise_control(state)
            && !state.is_transitioning
            && hub.teardown_transaction().is_none()
            && !hub.has_pending_continuation()
            && hub.sync_failure().is_none()
            && !hub.source_terminal_recorded(PreciseSourceTerminalScope {
                execution_id: execution.execution_id,
                track_id: producer_id,
                authority_revision: execution.authority_revision,
            })
            && hub.current_timeline().is_some_and(|timeline| {
                timeline.stream_id == execution.stream_id && timeline.generation == execution.generation
            })
            && Self::has_producer_source(state)
            && (state.source_preparation.file.is_some()
                || state.producer_handle.as_ref().is_some_and(|task| !task.is_finished()))
            && state.pending_precise_source_candidate.is_none()
            && state.producer_push_gate.load(Ordering::Acquire)
            && hub.unfenced_participant_count() > 0
    }

    pub(super) fn member_admission_feedback(state: &ZoneState, id: &DeviceId) -> Option<OutputFeedback> {
        // Presentation observes the running operation. Revalidating its queue
        // candidate here would read the database on every snapshot.
        let permit = &state.precise_member_admissions.get(id)?.permit;
        if permit.context.cancelled.is_cancelled()
            || state.zone_audio_hub.committed_execution()?.execution_id != permit.scope.execution_id
        {
            return None;
        }
        Some(if permit.old_scope.is_some() {
            OutputFeedback::Recovering
        } else {
            OutputFeedback::Preparing
        })
    }

    // Saving a device delay and delivering SetDeviceDelay to the Zone are
    // separate operations. A worker can return between the two.
    fn member_settings_current(
        state: &ZoneState,
        permit: &PreciseMemberAdmissionPermit,
    ) -> Result<bool, PreciseCommitError> {
        Ok(permit
            .context
            .settings
            .current_for(state, std::slice::from_ref(&permit.device_id))
            && (permit.device_id.starts_with("remote:")
                || permit.context.delays.get(&permit.device_id)
                    == Some(&Self::carried_device_delay(&permit.device_id)?)))
    }

    fn member_binding_current(state: &ZoneState, permit: &PreciseMemberAdmissionPermit) -> bool {
        !permit.context.cancelled.is_cancelled()
            && Self::precise_member_execution_available(state)
            && state.zone_id == permit.context.zone_id
            && state.zone_lifetime_id == permit.context.lifetime
            && state.device_ids.contains(&permit.device_id)
            && Self::current_producer_id(state) == Some(permit.track_id)
            && Self::producer_queue_candidate(state) == permit.queue_candidate
            && Self::queue_candidate_is_valid(permit.queue_candidate.as_ref())
            && state.participant_runtime_binding_identities.get(&permit.device_id) == Some(&permit.identity)
            && state
                .active_devices
                .get(&permit.device_id)
                .is_some_and(|actor| actor.get_id() == permit.actor.get_id())
            && permit.context.supply.is_current(state)
            && state.zone_audio_hub.committed_execution().is_some_and(|execution| {
                execution.execution_id == permit.scope.execution_id
                    && execution.authority_revision == permit.scope.authority_revision
                    && execution.stream_id == permit.scope.stream_id
                    && execution.generation == permit.scope.generation
                    && execution.mapping == permit.mapping
            })
            && !state.precise_outputs.contains_key(&permit.device_id)
            && Self::precise_cleanup_conflicts(state, std::slice::from_ref(&permit.device_id)).is_empty()
            && Self::carried_target_queue_depth_ms(state, "") == permit.context.queue_depth_ms
            && state
                .zone_audio_hub
                .proven_fenced_participants()
                .get(&permit.device_id)
                .map(|proof| proof.scope)
                == permit.old_scope
    }

    /// True starts one candidate; false means the exact binding is already owned.
    pub(super) fn start_precise_member_admission(
        state: &mut ZoneState,
        device_id: DeviceId,
    ) -> Result<bool, PreciseCommitError> {
        Self::begin_precise_member_admission(state, device_id, None)
    }

    /// Take ownership before validating. A rejected handoff must still clear
    /// the original reservation, even when the binding is already occupied.
    pub(super) fn begin_precise_member_admission(
        state: &mut ZoneState,
        device_id: DeviceId,
        mut deferred: Option<PreciseAdmissionOutputs>,
    ) -> Result<bool, PreciseCommitError> {
        let mut reserved = deferred.take_if(PreciseAdmissionOutputs::resume_file_opening);
        let permit = match Self::member_admission_permit(state, device_id.clone(), reserved.as_ref()) {
            Ok(Some(permit)) => permit,
            not_started => {
                if let Some(outputs) = reserved.or(deferred) {
                    Self::retain_precise_admission_cleanup(state, outputs);
                }
                return not_started.map(|_| false);
            }
        };
        let mut machine = Admission.state_machine();
        let binding = if let Some(outputs) = &reserved {
            machine.handle(&Event::Reserved);
            outputs.bindings().next().expect("validated single member")
        } else {
            let scope = permit.scope;
            let execution = StreamExecutionTuple::new(scope.stream_id, scope.generation, scope.participant_epoch);
            PreciseOutputBinding {
                device_delay: permit.context.delays.get(&device_id).copied(),
                device_format: None,
                observation: None,
                facts: None,
                defers_start: false,
                actor: permit.actor.clone(),
                execution,
                scope: Self::precise_output_scope_for(
                    &permit.context.zone_id,
                    permit.context.lifetime,
                    &device_id,
                    &permit.identity,
                    execution,
                ),
            }
        };
        if !binding.scope.is_local() {
            state.zone_audio_hub.consume_remote_session_reuse(&device_id);
        }
        // A resumed read still belongs to the original Attach. A new attempt
        // has already consumed the notification which authorized it.
        let binding_recovered = reserved
            .as_mut()
            .is_some_and(PreciseAdmissionOutputs::take_binding_recovery);
        let (worker, result) = MemberReturn::spawn(&permit, machine.state(), reserved);
        let pending = PreciseMemberAdmission {
            permit,
            machine,
            result,
            binding,
            terminated: Vec::new(),
            binding_recovered,
            previous_preparation: deferred,
            worker,
        };
        state.precise_member_admissions.insert(device_id, pending);
        Ok(true)
    }

    fn member_admission_permit(
        state: &mut ZoneState,
        device_id: DeviceId,
        reserved: Option<&PreciseAdmissionOutputs>,
    ) -> Result<Option<PreciseMemberAdmissionPermit>, PreciseCommitError> {
        let actor = state
            .active_devices
            .get(&device_id)
            .cloned()
            .ok_or(PreciseCommitError::NoReadyParticipants)?;
        let identity = state
            .participant_runtime_binding_identities
            .get(&device_id)
            .cloned()
            .ok_or(PreciseCommitError::NoReadyParticipants)?;
        if let Some(pending) = state.precise_member_admissions.get_mut(&device_id) {
            if pending.permit.actor.get_id() == actor.get_id()
                && pending.permit.identity == identity
                && !pending.permit.context.cancelled.is_cancelled()
            {
                return Ok(None);
            }
            pending.supersede(&mut state.precise_cleanup_reassessment);
            // The original value must return before another candidate occupies
            // this DeviceId. A subsequent explicit/new-fact assessment can retry.
            return Err(PreciseCommitError::StaleExecution);
        }
        if let Some(binding) = state.precise_outputs.get(&device_id) {
            if binding.actor.get_id() == actor.get_id()
                && state.participant_epochs.get(&device_id) == Some(&binding.execution.participant_epoch)
                && binding.scope
                    == Self::precise_output_scope_for(
                        &state.zone_id,
                        state.zone_lifetime_id,
                        &device_id,
                        &identity,
                        binding.execution,
                    )
                && state
                    .zone_audio_hub
                    .participant_liveness(&device_id)
                    .is_some_and(|fact| {
                        fact.scope.participant_epoch == binding.execution.participant_epoch
                            && fact.scope.stream_id == binding.execution.stream_id
                            && fact.scope.generation == binding.execution.generation
                    })
            {
                return Ok(None);
            }
            return Err(PreciseCommitError::StaleExecution);
        }
        if !Self::precise_member_execution_available(state)
            || !state.device_ids.contains(&device_id)
            || !Self::precise_cleanup_conflicts(state, std::slice::from_ref(&device_id)).is_empty()
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        let old_scope = state
            .zone_audio_hub
            .proven_fenced_participants()
            .get(&device_id)
            .map(|proof| proof.scope);
        let epoch = if let Some(outputs) = reserved {
            outputs
                .member_epoch(&device_id, actor.get_id(), &identity)
                .ok_or(PreciseCommitError::StaleExecution)?
        } else {
            let minimum_epoch = state.participant_epochs.get(&device_id).copied().unwrap_or(0);
            state.zone_audio_hub.allocate_member_admission_epoch(minimum_epoch)?
        };
        let execution = state.zone_audio_hub.committed_execution().expect("available execution");
        let scope = ExecutionLivenessScope {
            execution_id: execution.execution_id,
            authority_revision: execution.authority_revision,
            stream_id: execution.stream_id,
            generation: execution.generation,
            participant_epoch: epoch,
        };
        let mapping = execution.mapping.clone();
        let context = if let Some(outputs) = reserved {
            if outputs.context.timeline.stream_id != scope.stream_id
                || outputs.context.timeline.generation != scope.generation
            {
                return Err(PreciseCommitError::StaleExecution);
            }
            outputs.context.clone()
        } else {
            PreciseOutputContext::for_member(state, &device_id, scope, &mapping, None)?
        };
        let permit = PreciseMemberAdmissionPermit {
            id: uuid::Uuid::now_v7(),
            device_id,
            actor,
            identity,
            scope,
            old_scope,
            track_id: Self::current_producer_id(state).expect("available producer"),
            queue_candidate: Self::producer_queue_candidate(state),
            mapping,
            context,
        };
        if permit.context.remaining().is_err()
            || !Self::member_binding_current(state, &permit)
            || !Self::member_settings_current(state, &permit)?
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        Ok(Some(permit))
    }

    pub(super) fn member_recovery_is_current(
        state: &ZoneState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
    ) -> bool {
        state.playback_intent == PlaybackState::Playing
            && state.device_ids.contains(device_id)
            && !state.precise_outputs.contains_key(device_id)
            && state
                .active_devices
                .get(device_id)
                .is_some_and(|actor| actor.get_id() == actor_id)
    }

    fn renderer_clock_reassessment_blocked(state: &ZoneState, device_id: &DeviceId) -> bool {
        state.precise_playback_admission.is_some()
            || state.precise_member_admissions.contains_key(device_id)
            || !Self::precise_cleanup_conflicts(state, std::slice::from_ref(device_id)).is_empty()
    }

    pub(super) fn accept_ready_renderer_clock(
        state: &mut ZoneState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
    ) -> bool {
        if !Self::member_recovery_is_current(state, device_id, actor_id) {
            return false;
        }
        if Self::renderer_clock_reassessment_blocked(state, device_id) {
            if !Self::retry_retained_precise_admission_cleanup(state, device_id, actor_id) {
                state.ready_renderer_reassessment.insert(device_id.clone(), actor_id);
            }
            return false;
        }
        true
    }

    pub(super) fn wake_ready_renderer_clocks(state: &mut ZoneState) {
        let deferred = std::mem::take(&mut state.ready_renderer_reassessment);
        for (device_id, actor_id) in deferred {
            if Self::accept_ready_renderer_clock(state, &device_id, actor_id) {
                let _ = state
                    .myself
                    .cast(ZoneMessage::RemoteRendererClockReady { device_id, actor_id });
            }
        }
    }

    /// A recovery observation does not cancel a valid candidate. Its original
    /// owner consumes it only if the acquired output must be retired.
    pub(super) fn remember_member_binding_recovery(
        state: &mut ZoneState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
    ) -> bool {
        if let Some(pending) = state.precise_member_admissions.get_mut(device_id)
            && pending.permit.actor.get_id() == actor_id
        {
            pending.binding_recovered = true;
            return !pending.permit.context.cancelled.is_cancelled();
        }
        false
    }

    /// Consume refreshed binding facts while the original execution remains
    /// owned. Changed outputs retire through the existing member fence owner;
    /// a single deferred fact is replayed only after its exact cleanup settles.
    pub(super) fn reconcile_precise_member_admissions(
        state: &mut ZoneState,
        previous: &HashMap<DeviceId, u64>,
        reassessed: impl IntoIterator<Item = DeviceId>,
    ) {
        // Terminal source truth is not a request to recover the old track.
        // Existing outputs keep their drain/failure owners; configuration and
        // refreshed bindings are sampled by the next legal track operation.
        if state
            .zone_audio_hub
            .committed_execution()
            .zip(Self::current_producer_id(state))
            .is_some_and(|(execution, producer_id)| {
                state
                    .zone_audio_hub
                    .source_terminal_recorded(PreciseSourceTerminalScope {
                        execution_id: execution.execution_id,
                        authority_revision: execution.authority_revision,
                        track_id: producer_id,
                    })
            })
        {
            return;
        }
        // The fingerprint covers every eligible device, including a newly
        // available one. Only a targeted recovery or explicit new relation
        // may reopen an unchanged binding after cleanup.
        let current = &state.participant_binding_fingerprints;
        let mut targets: Vec<_> = previous
            .keys()
            .chain(current.keys())
            .filter(|id| previous.get(*id) != current.get(*id))
            .cloned()
            .chain(reassessed)
            .collect();
        targets.sort();
        targets.dedup();
        Self::remember_precise_cleanup_reassessment(state, &targets);
        for device_id in &targets {
            if !state.device_ids.contains(device_id) {
                continue;
            }
            if let Some(pending) = state.precise_member_admissions.get_mut(device_id) {
                let same = !pending.permit.context.cancelled.is_cancelled()
                    && state
                        .zone_audio_hub
                        .committed_execution()
                        .is_some_and(|execution| execution.execution_id == pending.permit.scope.execution_id)
                    && state
                        .active_devices
                        .get(device_id)
                        .is_some_and(|actor| actor.get_id() == pending.permit.actor.get_id())
                    && state.participant_runtime_binding_identities.get(device_id) == Some(&pending.permit.identity);
                if same {
                    continue;
                }
                pending.supersede(&mut state.precise_cleanup_reassessment);
                continue;
            }
            if let Some(binding) = state.precise_outputs.get(device_id) {
                let changed = previous.get(device_id) != state.participant_binding_fingerprints.get(device_id)
                    || state
                        .active_devices
                        .get(device_id)
                        .is_none_or(|actor| actor.get_id() != binding.actor.get_id())
                    || state
                        .participant_runtime_binding_identities
                        .get(device_id)
                        .is_none_or(|identity| {
                            binding.scope
                                != Self::precise_output_scope_for(
                                    &state.zone_id,
                                    state.zone_lifetime_id,
                                    device_id,
                                    identity,
                                    binding.execution,
                                )
                        });
                if changed {
                    state.precise_cleanup_reassessment.insert(device_id.clone());
                    if let Some(scope) = state
                        .zone_audio_hub
                        .participant_liveness(device_id)
                        .map(|fact| fact.scope)
                        && let Some(cleanup_id) = state.zone_audio_hub.begin_failed_participant_cleanup(
                            device_id.clone(),
                            scope,
                            PreciseParticipantFailure::RouteInvalidated,
                            true,
                        )
                    {
                        if !Self::retire_failed_precise_execution(state, scope) {
                            Self::dispatch_precise_member_cleanup(state, cleanup_id, device_id.clone(), scope);
                        }
                    }
                }
                continue;
            }
            if !Self::precise_cleanup_conflicts(state, std::slice::from_ref(device_id)).is_empty() {
                state.precise_cleanup_reassessment.insert(device_id.clone());
                continue;
            }
            if Self::precise_member_execution_available(state) && state.participants.contains(device_id) {
                if let Err(error) = Self::start_precise_member_admission(state, device_id.clone()) {
                    tracing::warn!(
                        event = "precise_member_admission_rejected",
                        ?error,
                        participant_key = Self::cleanup_diagnostic_key(device_id),
                        "Member relationship retained without admission"
                    );
                }
            }
        }
    }

    pub(super) fn cancel_precise_member_admissions(state: &mut ZoneState) {
        for pending in state.precise_member_admissions.values_mut() {
            pending.cancel();
        }
    }
    pub(super) fn cancel_precise_member_admission(state: &mut ZoneState, device_id: &DeviceId) {
        if let Some(pending) = state.precise_member_admissions.get_mut(device_id) {
            pending.cancel();
        }
    }
    pub(super) fn precise_member_admission_bindings(state: &ZoneState) -> Vec<PreciseOutputBinding> {
        state
            .precise_member_admissions
            .values()
            .map(|pending| pending.binding.clone())
            .collect()
    }
    pub(super) fn record_precise_member_termination(state: &mut ZoneState, fact: &PreciseOutputTermination) {
        for pending in state.precise_member_admissions.values_mut() {
            if fact.matches(pending.binding.actor.get_id(), &pending.binding.scope) {
                if !pending.terminated.contains(fact) {
                    pending.terminated.push(fact.clone());
                }
                pending.cancel();
            }
        }
    }

    /// The hub has committed the member's lease. Transfer this one prepared
    /// binding to the running execution before allowing the renderer to start.
    fn publish_member_output(
        state: &mut ZoneState,
        mut outputs: PreciseAdmissionOutputs,
        scope: ExecutionLivenessScope,
        track_id: uuid::Uuid,
        mapping: &PreciseExecutionMapping,
    ) {
        let target = outputs.targets.first().expect("scheduled member");
        let id = &target.id;
        let mut binding = outputs.bindings().next().expect("scheduled member binding");
        outputs.context.supply.record_binding(
            &mut binding,
            scope.execution_id,
            track_id,
            &outputs.context.timeline.transport_metadata,
            mapping,
        );
        if !target.receipt.defers_start() && outputs.context.initial_gains.get(id) != Some(&state.output_gain(id)) {
            Self::send_output_gain(state, id, &binding);
        }
        state.participant_epochs.insert(id.clone(), scope.participant_epoch);
        state.precise_outputs.insert(id.clone(), binding);
        outputs.transferred = true;
        Self::release_output_start(state, &state.precise_outputs[id], &target.receipt, scope, mapping);
        Self::renew_committed_precise_execution_liveness(state, scope.execution_id, scope.authority_revision);
    }

    /// The driver performs no I/O in the mailbox. Its caller may project the
    /// returned member failure through the existing per-member presentation.
    pub(super) fn drive_precise_member_admission(
        state: &mut ZoneState,
        id: uuid::Uuid,
    ) -> Option<(DeviceId, Result<(), PreciseCommitError>)> {
        let device_id = state
            .precise_member_admissions
            .iter()
            .find(|(_, pending)| pending.permit.id == id)
            .map(|(id, _)| id.clone())?;
        let mut pending = state
            .precise_member_admissions
            .remove(&device_id)
            .expect("matching candidate");
        let mut returned = match pending.result.try_recv() {
            Ok(value) => value,
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                state.precise_member_admissions.insert(device_id, pending);
                return None;
            }
            Err(_) => MemberResult {
                outputs: None,
                progress: Err(PreciseCommitError::StaleExecution),
            },
        };
        if let Some(outputs) = returned.outputs.as_mut() {
            for fact in pending.terminated.drain(..) {
                outputs.consume_output_termination(&fact);
            }
        }
        if matches!(returned.progress, Ok(Progress::Attached))
            && let Some(mut previous) = pending.previous_preparation.take()
        {
            // The receiver has now proved the old output exited. The proxy
            // already released that attempt's local reservation.
            previous.transferred = true;
        }
        let output_matches = returned.outputs.as_ref().is_some_and(|outputs| {
            outputs.member_epoch(&device_id, pending.permit.actor.get_id(), &pending.permit.identity)
                == Some(pending.permit.scope.participant_epoch)
        });
        if output_matches && let Some(outputs) = &returned.outputs {
            if matches!(returned.progress, Ok(Progress::Reserved))
                && pending.permit.context.delays.is_empty()
                && let Some(delay) = outputs.context.delays.get(&device_id)
            {
                pending.permit.context.delays.insert(device_id.clone(), *delay);
            }
        }
        let settings = Self::member_binding_current(state, &pending.permit)
            .then(|| Self::member_settings_current(state, &pending.permit));
        let binding_current = output_matches
            && matches!(settings, Some(Ok(true)))
            && returned.outputs.as_ref().is_some_and(|outputs| {
                outputs
                    .context
                    .delays
                    .get(&device_id)
                    .is_some_and(|delay| pending.permit.context.delays.get(&device_id) == Some(delay))
            });
        let current = binding_current
            && returned
                .outputs
                .as_ref()
                .is_some_and(|outputs| outputs.context.remaining().is_ok());
        if !current {
            if matches!(settings, Some(Ok(false))) {
                pending.supersede(&mut state.precise_cleanup_reassessment);
            } else {
                pending.cancel();
            }
        }
        let outcome = match returned.progress {
            Ok(progress) if current => {
                let event = match &progress {
                    Progress::Reserved => Event::Reserved,
                    Progress::Attached => Event::Attached,
                    Progress::Scheduled(..) => Event::Scheduled,
                };
                pending.machine.handle(&event);
                let stage = pending.machine.state();
                if matches!(stage, State::Preparing {} | State::Scheduling {}) {
                    let mut outputs = returned.outputs.take().expect("validated member output");
                    if matches!(stage, State::Scheduling {}) {
                        outputs
                            .context
                            .initial_gains
                            .insert(device_id.clone(), state.output_gain(&device_id));
                    }
                    pending.binding = outputs.bindings().next().expect("validated single member");
                    (pending.worker, pending.result) = MemberReturn::spawn(&pending.permit, stage, Some(outputs));
                    state.precise_member_admissions.insert(device_id, pending);
                    return None;
                }
                if let (State::Finished {}, Progress::Scheduled(ack, received_at)) = (stage, progress)
                    && state.zone_audio_hub.commit_member_admission(
                        device_id.clone(),
                        pending.permit.scope,
                        pending.permit.track_id,
                        &pending.permit.mapping,
                        pending.permit.old_scope,
                        ack,
                        received_at,
                    )
                {
                    state.output_routes.headphones_disconnected.remove(&device_id);
                    if !state.participants.contains(&device_id) {
                        state.participants.push(device_id.clone());
                    }
                    Self::publish_member_output(
                        state,
                        returned.outputs.take().expect("scheduled resources returned"),
                        pending.permit.scope,
                        pending.permit.track_id,
                        &pending.permit.mapping,
                    );
                    Self::wake_precise_cleanup_reassessment(state);
                    return Some((device_id, Ok(())));
                }
                PreciseCommitError::StaleExecution
            }
            Ok(_) => {
                pending.machine.handle(&Event::Returned);
                PreciseCommitError::StaleExecution
            }
            Err(error) => {
                pending.machine.handle(&Event::Failed);
                error
            }
        };
        let replacing = pending.previous_preparation.is_some();
        if let Some(mut previous) = pending.previous_preparation.take() {
            if binding_current && previous.take_binding_recovery() {
                // The old Attach may have completed as its replacement was
                // selected. Exact cleanup can now make the current member eligible.
                state.precise_cleanup_reassessment.insert(device_id.clone());
            }
            Self::retain_precise_admission_cleanup(state, previous);
        }
        if let Some(mut outputs) = returned.outputs {
            outputs.original_failure = Some(outcome.clone());
            if !replacing && binding_current && outputs.unconfirmed_remote() {
                state.precise_admission_cleanup.push(
                    super::precise_admission::cleanup::PreciseAdmissionCleanup::Retained(outputs),
                );
            } else {
                Self::retain_precise_admission_cleanup(state, outputs);
            }
            if pending.binding_recovered {
                Self::recover_precise_member_binding(state, device_id.clone(), pending.permit.actor.get_id());
            }
        }
        if matches!(&outcome, PreciseCommitError::SourceFailure(failure)
            if !PreciseParticipantFailure::Source(*failure).recoverable())
            && let Some(old_scope) = pending.permit.old_scope
        {
            state.zone_audio_hub.clear_file_reader_retry(&device_id, old_scope);
        }
        Self::wake_precise_cleanup_reassessment(state);
        Some((device_id, Err(outcome)))
    }
}
