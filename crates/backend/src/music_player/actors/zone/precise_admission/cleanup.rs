//! Return failed ordinary admission cleanup to its original Zone owner.
use super::*;
use crate::music_player::actors::zone::seek_output::PendingSeekQuiet;
use lianyin_share::structs::{clock::StreamId, zone_control::ZoneOutputCleanupState};

pub(in crate::music_player::actors::zone) enum PreciseAdmissionCleanup {
    Retained(PreciseAdmissionOutputs),
    Running {
        // Read-only identity while the worker holds the actual acquired value.
        bindings: Vec<PreciseOutputBinding>,
        seek: Option<PendingSeekQuiet>,
        result: tokio::sync::oneshot::Receiver<PreciseAdmissionOutputs>,
        terminated: Vec<PreciseOutputTermination>,
        recovered: Vec<AdmissionCleanupRecovery>,
        _worker: tokio::task::JoinHandle<()>,
    },
}

#[derive(Clone)]
pub(in crate::music_player::actors::zone) struct AdmissionCleanupRecovery {
    device_id: DeviceId,
    actor_id: ractor::ActorId,
    retried: bool,
}

// Constructed before spawn: normal completion and task exit return the same
// acquired value. An undelivered value retains the existing Outputs Drop path.
struct CleanupReturn {
    outputs: Option<PreciseAdmissionOutputs>,
    sender: Option<tokio::sync::oneshot::Sender<PreciseAdmissionOutputs>>,
    zone: ActorRef<ZoneMessage>,
}

impl Drop for CleanupReturn {
    fn drop(&mut self) {
        if let Some(outputs) = self.outputs.take()
            && let Some(sender) = self.sender.take()
        {
            let _ = sender.send(outputs);
        }
        let _ = self.zone.cast(ZoneMessage::DrivePreciseAdmissionCleanup);
    }
}

impl PreciseAdmissionCleanup {
    fn start(outputs: PreciseAdmissionOutputs, recovery: Option<AdmissionCleanupRecovery>) -> Self {
        let bindings = outputs.bindings().collect();
        let seek = Self::seek_from_outputs(&outputs);
        let (sender, result) = tokio::sync::oneshot::channel();
        let mut task = CleanupReturn {
            zone: outputs.context.zone.clone(),
            outputs: Some(outputs),
            sender: Some(sender),
        };
        let retry_device = recovery.as_ref().map(|recovery| recovery.device_id.clone());
        let worker = tokio::spawn(async move {
            if let Some(outputs) = task.outputs.as_mut() {
                if let Some(device_id) = retry_device {
                    outputs.clear_selected(&[device_id]).await;
                } else {
                    outputs.clear_all().await;
                }
            }
        });
        Self::Running {
            bindings,
            seek,
            result,
            terminated: Vec::new(),
            recovered: recovery.into_iter().collect(),
            _worker: worker,
        }
    }

    fn seek_from_outputs(outputs: &PreciseAdmissionOutputs) -> Option<PendingSeekQuiet> {
        let previous = outputs.context.seek_outputs.values().next()?.previous_execution();
        Some(PendingSeekQuiet {
            previous: Some(previous),
            successor_stream: Some(outputs.context.timeline.stream_id),
        })
    }

    pub(in crate::music_player::actors::zone) fn seek_quiet_target(&self) -> Option<PendingSeekQuiet> {
        match self {
            Self::Retained(outputs) => Self::seek_from_outputs(outputs),
            Self::Running { seek, .. } => *seek,
        }
    }

    fn bindings(&self) -> Vec<PreciseOutputBinding> {
        match self {
            Self::Retained(outputs) => outputs.bindings().collect(),
            Self::Running { bindings, .. } => bindings.clone(),
        }
    }

    fn pending_ids(&self) -> Vec<DeviceId> {
        match self {
            Self::Retained(outputs) => outputs.pending_ids(),
            Self::Running { bindings, .. } => bindings
                .iter()
                .map(|binding| binding.scope.participant_id.clone())
                .collect(),
        }
    }
}

impl Zone {
    pub(in crate::music_player::actors::zone) fn defer_member_preparations(
        state: &mut ZoneState,
        outputs: &mut PreciseAdmissionOutputs,
    ) {
        state.precise_admission_cleanup.extend(
            outputs
                .take_deferred_preparations()
                .into_iter()
                .map(PreciseAdmissionCleanup::Retained),
        );
    }

    pub(in crate::music_player::actors::zone) fn handoff_skipped_outputs(
        state: &mut ZoneState,
        outputs: &mut PreciseAdmissionOutputs,
        join_playing_execution: bool,
    ) {
        let Some(mut skipped) = outputs.take_skipped() else {
            return;
        };
        if join_playing_execution {
            for target in &mut skipped.targets {
                // A later Attach in this generation must advance even when
                // this target never appeared in the committed roster.
                state.zone_audio_hub.observe_member_admission_epoch(target.epoch);
                let current = state
                    .active_devices
                    .get(&target.id)
                    .is_some_and(|actor| actor.get_id() == target.actor.get_id())
                    && state.participant_runtime_binding_identities.get(&target.id) == Some(&target.identity)
                    && state.device_ids.contains(&target.id);
                if current {
                    if target.wake.is_some() && !target.deferred() {
                        state.precise_cleanup_reassessment.insert(target.id.clone());
                    }
                } else {
                    target.abandon_preparation();
                }
            }
            Self::defer_member_preparations(state, &mut skipped);
        }
        Self::retain_precise_admission_cleanup(state, skipped);
    }

    pub(in crate::music_player::actors::zone) fn clear_deferred_member_preparations(state: &mut ZoneState) {
        state.precise_admission_cleanup = std::mem::take(&mut state.precise_admission_cleanup)
            .into_iter()
            .map(|batch| match batch {
                PreciseAdmissionCleanup::Retained(outputs)
                    if outputs.targets.iter().any(|target| target.deferred()) =>
                {
                    PreciseAdmissionCleanup::start(outputs, None)
                }
                other => other,
            })
            .collect();
    }

    pub(in crate::music_player::actors::zone) fn wake_recovered_member_preparations(state: &mut ZoneState) {
        if !Self::precise_member_execution_available(state) {
            return;
        }
        let ready = state.precise_admission_cleanup.extract_if(.., |batch| {
            matches!(batch, PreciseAdmissionCleanup::Retained(outputs)
                if matches!(outputs.targets.as_slice(), [target]
                    if target.deferred() && target.wake.is_some()
                        && state.active_devices.get(&target.id).is_some_and(|actor| actor.get_id() == target.actor.get_id())))
        }).collect::<Vec<_>>();
        for batch in ready {
            if let PreciseAdmissionCleanup::Retained(outputs) = batch {
                let device_id = outputs.targets[0].id.clone();
                let _ = Self::begin_precise_member_admission(state, device_id, Some(outputs));
            }
        }
    }

    pub(in crate::music_player::actors::zone) fn recover_member_preparation(
        state: &mut ZoneState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
    ) -> bool {
        if !state
            .active_devices
            .get(device_id)
            .is_some_and(|actor| actor.get_id() == actor_id)
        {
            return false;
        }
        let recovered = state.precise_admission_cleanup.iter_mut().any(|batch| {
            let PreciseAdmissionCleanup::Retained(outputs) = batch else {
                return false;
            };
            let [target] = outputs.targets.as_mut_slice() else {
                return false;
            };
            if target.id != *device_id || target.actor.get_id() != actor_id || !target.deferred() {
                return false;
            }
            target.wake = Some(outputs::PreparationWake::BindingRecovered);
            true
        });
        if recovered {
            Self::wake_recovered_member_preparations(state);
        }
        recovered
    }

    /// Recovery is input to the original cleanup, not permission to stop its
    /// session while the clear RPC can still return an exact result.
    pub(in crate::music_player::actors::zone) fn remember_admission_cleanup_binding_recovery(
        state: &mut ZoneState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
    ) -> bool {
        Self::remember_running_cleanup_recovery(
            state,
            &AdmissionCleanupRecovery {
                device_id: device_id.clone(),
                actor_id,
                retried: false,
            },
        )
    }

    fn remember_running_cleanup_recovery(state: &mut ZoneState, recovery: &AdmissionCleanupRecovery) -> bool {
        let mut retained = false;
        for batch in &mut state.precise_admission_cleanup {
            if let PreciseAdmissionCleanup::Running {
                bindings, recovered, ..
            } = batch
                && bindings.iter().any(|binding| recovery.matches(binding))
            {
                if let Some(known) = recovered
                    .iter_mut()
                    .find(|fact| fact.device_id == recovery.device_id && fact.actor_id == recovery.actor_id)
                {
                    known.retried |= recovery.retried;
                } else {
                    recovered.push(recovery.clone());
                }
                retained = true;
            }
        }
        retained
    }

    /// A fresh recovery observation can retry only this output's original
    /// unconfirmed clear. Once it has run, the same observation cannot retry it again.
    pub(in crate::music_player::actors::zone) fn retry_retained_precise_admission_cleanup(
        state: &mut ZoneState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
    ) -> bool {
        if !Self::member_recovery_is_current(state, device_id, actor_id) {
            return false;
        }
        let mut handled = false;
        for batch in std::mem::take(&mut state.precise_admission_cleanup) {
            let batch = match batch {
                PreciseAdmissionCleanup::Retained(outputs)
                    if !outputs.schedule_sent()
                        && outputs.targets.iter().any(|target| {
                            target.id == *device_id && target.actor.get_id() == actor_id && !target.deferred()
                        }) =>
                {
                    handled = true;
                    PreciseAdmissionCleanup::start(
                        outputs,
                        Some(AdmissionCleanupRecovery {
                            device_id: device_id.clone(),
                            actor_id,
                            retried: true,
                        }),
                    )
                }
                batch => {
                    if let PreciseAdmissionCleanup::Running { recovered, .. } = &batch {
                        handled |= recovered
                            .iter()
                            .any(|fact| fact.retried && fact.device_id == *device_id && fact.actor_id == actor_id);
                    }
                    batch
                }
            };
            state.precise_admission_cleanup.push(batch);
        }
        handled
    }

    pub(in crate::music_player::actors::zone) fn retain_precise_admission_cleanup(
        state: &mut ZoneState,
        outputs: PreciseAdmissionOutputs,
    ) {
        if !outputs.was_transferred() && (!outputs.is_empty() || !outputs.retired_sessions.is_empty()) {
            state
                .precise_admission_cleanup
                .push(PreciseAdmissionCleanup::start(outputs, None));
        }
    }

    /// Derived resource identities, including values temporarily held by a
    /// cleanup worker. The acquired values remain with that original owner.
    pub(in crate::music_player::actors::zone) fn precise_admission_cleanup_bindings(
        state: &ZoneState,
    ) -> impl Iterator<Item = PreciseOutputBinding> + '_ {
        state
            .precise_admission_cleanup
            .iter()
            .flat_map(PreciseAdmissionCleanup::bindings)
    }

    pub(in crate::music_player::actors::zone) fn precise_admission_cleanup_ids(state: &ZoneState) -> Vec<DeviceId> {
        state
            .precise_admission_cleanup
            .iter()
            .flat_map(PreciseAdmissionCleanup::pending_ids)
            .collect()
    }

    pub(in crate::music_player::actors::zone) fn precise_admission_cleanup_for_stream(
        state: &ZoneState,
        stream: StreamId,
    ) -> Option<ZoneOutputCleanupState> {
        use ZoneOutputCleanupState::{InProgress, Unconfirmed};

        let mut status = None;
        for batch in &state.precise_admission_cleanup {
            match batch {
                PreciseAdmissionCleanup::Retained(outputs)
                    if outputs.context.timeline.stream_id == stream && !outputs.is_empty() =>
                {
                    return Some(Unconfirmed);
                }
                PreciseAdmissionCleanup::Running { bindings, .. }
                    if bindings.iter().any(|binding| binding.execution.stream_id == stream) =>
                {
                    status = Some(InProgress);
                }
                _ => {}
            }
        }
        status
    }

    pub(in crate::music_player::actors::zone) fn drive_precise_admission_cleanup(
        state: &mut ZoneState,
        retry_retained: bool,
    ) {
        let mut recovery_after_cleanup = Vec::new();
        let mut reentry_after_cleanup = Vec::new();
        let mut unusable_sessions = Vec::new();
        for batch in std::mem::take(&mut state.precise_admission_cleanup) {
            match batch {
                PreciseAdmissionCleanup::Retained(outputs) if retry_retained => {
                    state
                        .precise_admission_cleanup
                        .push(PreciseAdmissionCleanup::start(outputs, None));
                }
                PreciseAdmissionCleanup::Running {
                    bindings,
                    seek,
                    mut result,
                    mut terminated,
                    recovered,
                    _worker,
                } => {
                    let Ok(mut outputs) = result.try_recv() else {
                        state.precise_admission_cleanup.push(PreciseAdmissionCleanup::Running {
                            bindings,
                            seek,
                            result,
                            terminated,
                            recovered,
                            _worker,
                        });
                        continue;
                    };
                    for fact in terminated.drain(..) {
                        outputs.consume_output_termination(&fact);
                    }
                    unusable_sessions.append(&mut outputs.retired_sessions);
                    for recovery in recovered {
                        if outputs.bindings().any(|binding| recovery.matches(&binding)) {
                            recovery_after_cleanup.push(recovery);
                        } else if bindings.iter().any(|binding| recovery.matches(binding)) {
                            reentry_after_cleanup.push((recovery.device_id, recovery.actor_id));
                        }
                    }
                    tracing::info!(event = "precise_candidate_cleanup_result", zone_id = %state.zone_id,
                        original = ?bindings.iter().map(|binding| (Self::cleanup_diagnostic_key(&binding.scope.participant_id), binding.execution)).collect::<Vec<_>>(),
                        remaining_keys = ?outputs.pending_ids().iter().map(|id| Self::cleanup_diagnostic_key(id)).collect::<Vec<_>>(),
                        retry_retained, "Candidate cleanup returned to its original owner");
                    if !outputs.is_empty() {
                        // Only an explicit control/new fact can retry, even if
                        // it arrived before the queued completion was consumed.
                        state.precise_admission_cleanup.push(if retry_retained {
                            PreciseAdmissionCleanup::start(outputs, None)
                        } else {
                            PreciseAdmissionCleanup::Retained(outputs)
                        });
                    }
                }
                retained => state.precise_admission_cleanup.push(retained),
            }
        }
        for recovery in recovery_after_cleanup {
            if recovery.retried {
                if !Self::remember_running_cleanup_recovery(state, &recovery) {
                    Self::handoff_precise_session_recovery(state, recovery.device_id, recovery.actor_id);
                }
            } else {
                Self::recover_precise_member_binding(state, recovery.device_id, recovery.actor_id);
            }
        }
        for binding in unusable_sessions {
            Self::recover_unusable_precise_session(state, &binding);
        }
        for (device_id, actor_id) in reentry_after_cleanup {
            Self::reassess_released_member(state, &device_id, actor_id);
        }
        Self::wake_precise_cleanup_reassessment(state);
    }

    pub(in crate::music_player::actors::zone) fn record_admission_output_termination(
        state: &mut ZoneState,
        fact: &PreciseOutputTermination,
    ) {
        for mut batch in std::mem::take(&mut state.precise_admission_cleanup) {
            match &mut batch {
                PreciseAdmissionCleanup::Retained(outputs) => {
                    outputs.consume_output_termination(fact);
                    if outputs.is_empty() {
                        continue;
                    }
                }
                PreciseAdmissionCleanup::Running {
                    bindings, terminated, ..
                } => {
                    if bindings
                        .iter()
                        .any(|binding| fact.matches(binding.actor.get_id(), &binding.scope))
                        && !terminated.contains(fact)
                    {
                        terminated.push(fact.clone());
                    }
                }
            }
            state.precise_admission_cleanup.push(batch);
        }
        Self::wake_precise_cleanup_reassessment(state);
    }
}

impl AdmissionCleanupRecovery {
    fn matches(&self, binding: &PreciseOutputBinding) -> bool {
        binding.scope.participant_id == self.device_id && binding.actor.get_id() == self.actor_id
    }
}
