//! Group admission policy around the shared exact-output resource effects.
//! Zone state is sampled before I/O, then checked and committed by the original
//! owner. Cleanup receives only the acquired resources, never the group input.
mod attach;
pub(super) mod cleanup;
mod outputs;
pub(super) use outputs::BackgroundSupply;
pub(super) use outputs::PreciseAdmissionOutputs;
pub(super) use outputs::PreciseOutputContext;

use super::device::DefaultDeviceActivation;
use super::*;
use crate::music_player::sync::lifecycle_clock::{PreciseLifecycleClock, PreciseLifecycleInstant};
use crate::music_player::sync::queue_depth::{
    PRECISE_COMMIT_BUDGET_MS, PRECISE_PREPARE_BUDGET_MS, PRECISE_PRODUCER_CHUNKS_PER_SECOND,
    PRECISE_RENDERER_CLOCK_WAIT_MS, PRECISE_START_SAFETY_MARGIN_MS,
};
use crate::music_player::types::{
    CommittedPreciseExecution, DeviceEligibilityResult, ExecutionLivenessScope, PreciseAttachReceipt,
    PreciseCommitStage, PreciseCommittedExecutionReceipt, PreciseDeviceDelayUs, PreciseExecutionMapping,
    PreciseOperationGrant, PreciseOutputReservation, PrecisePrepareFailure,
};
use crate::music_player::zone_audio_hub::ZonePlaybackTimeline;
use futures_util::future::join_all;
use lianyin_share::structs::request::{
    ExecutionLivenessAck, OutputAttachment, OutputPlaybackBudget, RenewZoneExecutionLivenessResponse,
};
use parking_lot::Mutex;
use ractor::{ActorId, ActorRef, call};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

#[cfg(test)]
type PreparationHold = (tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>);
#[cfg(test)]
static PREPARATION_HOLDS: std::sync::LazyLock<std::sync::Mutex<HashMap<ZoneId, PreparationHold>>> =
    std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn hold_output_preparation(
    zone: &str,
) -> (tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>) {
    let (entered, notice) = tokio::sync::oneshot::channel();
    let (resume, wait) = tokio::sync::oneshot::channel();
    assert!(
        PREPARATION_HOLDS
            .lock()
            .unwrap()
            .insert(zone.into(), (entered, wait))
            .is_none()
    );
    (notice, resume)
}

/// Immutable Zone settings shared by the reservation, its Attach operations
/// and any late outputs handed off to member admission.
pub(super) struct AdmissionSettings {
    latency_limit: Option<std::num::NonZeroU32>,
    channel_maps: lianyin_share::structs::player_state::ZoneOutputChannels,
}

impl AdmissionSettings {
    fn capture(state: &ZoneState, targets: &[DeviceId]) -> Arc<Self> {
        let channel_maps = targets
            .iter()
            .filter_map(|id| state.output_channels.get(id).map(|map| (id.clone(), map.clone())))
            .collect();
        Arc::new(Self {
            latency_limit: state.output_latency_limit(),
            channel_maps,
        })
    }

    // A deferred member can still carry the original group's settings.
    // Only the outputs transferring ownership now must match.
    pub(super) fn current_for(&self, state: &ZoneState, targets: &[DeviceId]) -> bool {
        self.latency_limit == state.output_latency_limit()
            && targets
                .iter()
                .all(|id| self.channel_maps.get(id) == state.output_channels.get(id))
    }
}

/// The facts needed by one attempt. The Zone publishes individual output
/// invalidations until the attempt transfers its resources.
#[derive(Clone)]
pub(super) struct PreciseAdmissionInput {
    queue_candidate: Option<super::queue_deletion::QueueCandidateIdentity>,
    grant: PreciseOperationGrant,
    operation: PreciseOperationKind,
    track_id: uuid::Uuid,
    source_tasks: crate::music_player::http_range_reader::SourceWorkerTasks,
    resume_position_ms: u64,
    use_full_start_window: bool,
    recovery_deadline: Option<PreciseRecoveryDeadline>,
    source_timeline: Option<Arc<std::sync::Mutex<crate::music_player::zone_audio::timeline::InputTimeline>>>,
    invalidated: Arc<Mutex<HashSet<DeviceId>>>,
    resources: PreciseOutputContext,
}

/// Initial member exclusions survive even when reservation acquisition fails.
/// The original operation owner accumulates these facts before retrying.
pub(super) struct PreciseAdmissionReservation {
    pub(super) excluded: HashSet<DeviceId>,
    pub(super) outputs: Result<PreciseAdmissionOutputs, PreciseCommitError>,
}

/// A validated owner termination fact, not a resource or presentation sample.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PreciseOutputTermination {
    pub(super) actor_id: ActorId,
    // None proves termination of the entire original proxy/session; Some is one exact output.
    pub(super) scope: Option<RendererOutputScope>,
}

impl PreciseOutputTermination {
    pub(super) fn matches(&self, actor: ActorId, scope: &RendererOutputScope) -> bool {
        self.actor_id == actor && self.scope.as_ref().is_none_or(|exact| exact == scope)
    }
}

// Business facts travel beside the exclusive resource value until group commit.
// Neither the cleanup ledger nor resource Drop retains queue/grant/track policy.
pub(super) struct PreciseAdmissionReady {
    pub(super) input: PreciseAdmissionInput,
    pub(super) outputs: PreciseAdmissionOutputs,
    pub(super) result: Result<PreciseAdmissionCommit, PreciseCommitError>,
}

pub(super) struct PreciseAdmissionCommit {
    execution_id: uuid::Uuid,
    mapping: PreciseExecutionMapping,
    shortened_start: bool,
    cutoff_zone_us: i64,
    acknowledgements: Vec<(DeviceId, ExecutionLivenessAck, PreciseLifecycleInstant)>,
}

impl PreciseAdmissionInput {
    fn reused_seek_start(
        &self,
        outputs: &PreciseAdmissionOutputs,
        prepared_audio_us: Option<u128>,
        latest_start_us: i64,
    ) -> Option<(i64, i64)> {
        let now = crate::music_player::sync::monotonic_clock::monotonic_usec();
        let mut device_lead_us = 0;
        let mut control_round_trip_us = 0;
        for target in &outputs.targets {
            let previous = self.resources.seek_outputs.get(&target.id)?.previous_execution();
            let OutputAttachment::Reused {
                previous_execution_id,
                timing: Some(timing),
            } = target.receipt.output
            else {
                return None;
            };
            let observation_age_us = now.abs_diff(timing.observed_zone_us);
            if previous_execution_id != previous
                || !target.receipt.defers_start()
                || observation_age_us >= PRECISE_COMMIT_BUDGET_MS * 1000
                || prepared_audio_us.is_some_and(|staged| staged < u128::from(timing.callback_period_us))
            {
                return None;
            }
            device_lead_us = device_lead_us.max(i64::from(timing.lead_us));
            control_round_trip_us = control_round_trip_us.max(i64::from(target.receipt.control_round_trip_us?));
        }
        // Confirm schedule and the first lease before commit. Leave time for
        // the following release delivery and the device's next audio block.
        let packet_us = 1_000_000 / PRECISE_PRODUCER_CHUNKS_PER_SECOND as i64;
        let cutoff = now + 2 * (control_round_trip_us + packet_us);
        let start = cutoff + control_round_trip_us + device_lead_us;
        if start >= latest_start_us || cutoff >= (outputs.context.deadline_ms as i64) * 1000 {
            return None;
        }
        tracing::debug!(
            event = "precise_reused_seek_start",
            stream_id = %self.resources.timeline.stream_id,
            device_lead_us,
            control_round_trip_us,
            selected_start_lead_us = start - now,
            "Selected a common start for the reused outputs"
        );
        Some((start, cutoff))
    }

    fn output_settings_current(&self, state: &ZoneState) -> bool {
        self.resources.settings.current_for(state, &self.resources.target_ids)
    }

    fn renew_timeline(&mut self, state: &mut ZoneState) {
        self.resources.settings = AdmissionSettings::capture(state, &self.resources.target_ids);
        let metadata = self.resources.timeline.transport_metadata.clone();
        Zone::rebuild_zone_audio_timeline(state, metadata, Zone::monotonic_ms());
        self.resources.timeline = state
            .zone_audio_hub
            .current_timeline()
            .cloned()
            .expect("rebuilt timeline");
    }

    /// Retry a short start that already sent its schedule after exact cleanup.
    pub(super) fn retry_full_start(&mut self, state: &mut ZoneState, error: &PreciseCommitError) -> bool {
        if *error != PreciseCommitError::ShortStartWindowElapsed
            || self.use_full_start_window
            || self.authority_current().is_err()
            || self.resources.remaining().is_err()
            || !Zone::precise_admission_input_is_current(state, self)
            || !Zone::precise_cleanup_conflicts_for_seek(
                state,
                &self.resources.target_ids,
                Some(&self.resources.seek_outputs),
            )
            .is_empty()
        {
            return false;
        }
        self.use_full_start_window = true;
        self.renew_timeline(state);
        true
    }

    fn authority_current(&self) -> Result<(), PreciseCommitError> {
        if self
            .grant
            .recovery_expires_at()
            .is_some_and(|expires_at| self.resources.clock.now() >= expires_at)
        {
            return Err(PreciseCommitError::LivenessExpired(Vec::new()));
        }
        if self.resources.cancelled.is_cancelled()
            || !Zone::precise_operation_grant_is_current(
                &self.grant,
                &self.resources.zone_id,
                self.resources.lifetime,
                self.operation,
            )?
        {
            Err(PreciseCommitError::StaleExecution)
        } else {
            Ok(())
        }
    }

    pub(super) async fn refresh_missing_participant_epochs(
        &mut self,
        state: &mut ZoneState,
    ) -> Result<(), PreciseCommitError> {
        if self
            .resources
            .target_ids
            .iter()
            .all(|id| self.resources.epochs.contains_key(id))
        {
            return Ok(());
        }
        self.authority_current()?;
        if !Zone::precise_admission_input_is_current(state, self) {
            return Err(PreciseCommitError::StaleExecution);
        }
        // Isolation can retire an epoch while leaving membership configured.
        let (outcome, _) = tokio::time::timeout(
            self.resources.remaining()?,
            Zone::try_refresh_sync_snapshot_from_device_manager_for_owner_transition(state),
        )
        .await
        .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
        if outcome == RestoreStepOutcome::Failed {
            return Err(PreciseCommitError::NoReadyParticipants);
        }
        self.resources.epochs = state.participant_epochs.clone();
        Ok(())
    }

    async fn read_activated_output_eligibility(
        &self,
        completion: tokio::sync::oneshot::Receiver<()>,
        device_ids: &[DeviceId],
    ) -> Result<Vec<DeviceEligibilityResult>, PreciseCommitError> {
        self.authority_current()?;
        let remaining = self.resources.remaining()?;
        tokio::select! {
            () = self.resources.cancelled.cancelled() => Err(PreciseCommitError::StaleExecution),
            result = tokio::time::timeout(remaining, async {
                // A closed sender means activation finished without a device.
                // Other configured outputs may still be eligible.
                let _ = completion.await;
                call!(self.resources.manager, |reply| DeviceManagerMessage::GetDeviceEligibility {
                    zone_id: self.resources.zone_id.clone(),
                    device_ids: device_ids.to_vec(),
                    reply,
                })
                .map_err(|_| PreciseCommitError::NoReadyParticipants)
            }) => result.map_err(|_| PreciseCommitError::NoReadyParticipants)?,
        }
    }

    pub(super) async fn reserve(&self) -> PreciseAdmissionReservation {
        if let Err(error) = self.authority_current() {
            return PreciseAdmissionReservation {
                excluded: HashSet::new(),
                outputs: Err(error),
            };
        }
        self.resources.clone().reserve().await
    }
}

impl PreciseAdmissionInput {
    /// Reservations stay with this candidate until the synchronous commit.
    /// Current output bindings are never used as a candidate cleanup index.
    pub(super) fn validate_before_prepare(
        &self,
        state: &ZoneState,
        outputs: &PreciseAdmissionOutputs,
    ) -> Result<(), PreciseCommitError> {
        self.authority_current()?;
        if !Zone::precise_admission_input_is_current(state, self)
            || state.output_latency_limit() != self.resources.settings.latency_limit
            || outputs
                .targets
                .iter()
                .any(|target| state.precise_outputs.contains_key(&target.id))
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        Ok(())
    }

    async fn revalidate(&self, outputs: &PreciseAdmissionOutputs) -> Result<(), PreciseCommitError> {
        self.authority_current()?;
        let result = outputs.revalidate_schedule().await;
        self.authority_current()?;
        result
    }

    pub(super) async fn prepare(
        &self,
        outputs: &mut PreciseAdmissionOutputs,
    ) -> Result<PreciseAdmissionCommit, PreciseCommitError> {
        let result = self.prepare_effects(outputs).await;
        let no_ready = !outputs.schedule_sent()
            && matches!(&result, Err(PreciseCommitError::CommitIncomplete(failures))
                if !failures.is_empty() && failures.iter().all(|failure| failure.stage == PreciseCommitStage::Attach));
        outputs.original_failure = result.as_ref().err().cloned();
        if result.is_err() {
            outputs.clear_all().await;
        }
        if outputs.targets.is_empty()
            && !matches!(&result, Err(PreciseCommitError::SourceFailure(error))
                if self.recovery_deadline.is_some() && PreciseParticipantFailure::Source(*error).recoverable())
            && matches!(result, Err(PreciseCommitError::SourceFailure(_)))
            && let BackgroundSupply::File {
                source,
                track,
                position_ms,
                ..
            } = &self.resources.supply
        {
            self.authority_current()?;
            let decode = async {
                use super::precise_source::{PreparedPreciseSource, SourceMetadata, prepare_audio_source};
                let prepared = prepare_audio_source(
                    source.source.clone(),
                    SourceMetadata::from_track(track.id, track),
                    Some(*position_ms),
                    tokio_util::sync::CancellationToken::new(),
                    &self.source_tasks,
                )
                .await?;
                PreparedPreciseSource::decoded(
                    prepared,
                    lianyin_share::structs::player_state::ZoneTransportPreference::Pcm,
                    &self.source_tasks,
                )
                .await
            };
            match tokio::time::timeout(outputs.context.remaining()?, decode).await {
                Ok(Ok(source)) => outputs.decoded_fallback = Some(source),
                Ok(Err(error)) => {
                    let error = error.into_commit_error();
                    outputs.original_failure = Some(error.clone());
                    return Err(error);
                }
                Err(_) => return Err(PreciseCommitError::SourcePreparationUnavailable),
            }
        }
        if !outputs.targets.is_empty() && result.is_err() {
            let stage = match &outputs.original_failure {
                Some(PreciseCommitError::CommitIncomplete(failures)) => failures.first().map(|failure| failure.stage),
                _ => None,
            };
            let failure_kind = match &outputs.original_failure {
                Some(PreciseCommitError::CommitIncomplete(_)) => "participant_prepare",
                Some(PreciseCommitError::StaleExecution) => "currentness",
                _ => "global_prepare",
            };
            tracing::warn!(
                ?stage,
                failure_kind,
                cleanup_pending_count = outputs.targets.len(),
                "Precise preparation failed; original error retained with cleanup owner"
            );
            Err(PreciseCommitError::CleanupUnproven(outputs.pending_ids()))
        } else if no_ready {
            Err(PreciseCommitError::NoReadyParticipants)
        } else {
            result
        }
    }

    async fn prepare_effects(
        &self,
        outputs: &mut PreciseAdmissionOutputs,
    ) -> Result<PreciseAdmissionCommit, PreciseCommitError> {
        self.authority_current()?;
        self.resources.remaining()?;
        // The receiver can be calibrating its clock while the local output
        // is ready. Use its existing clock window for selection, then the
        // usual short budget for confirming a schedule.
        let selection_budget = if outputs
            .targets
            .iter()
            .any(|target| !target.reservation.output_scope().is_local())
        {
            PRECISE_RENDERER_CLOCK_WAIT_MS
        } else {
            PRECISE_COMMIT_BUDGET_MS
        };
        let preparation_deadline = outputs.context.deadline_ms;
        let prepared = outputs
            .prepare_start(|first_ready, round_trip| {
                let confirmation = 3 * round_trip + 2_000 / PRECISE_PRODUCER_CHUNKS_PER_SECOND as u64;
                let margin = confirmation.max(PRECISE_START_SAFETY_MARGIN_MS);
                let wait = selection_budget.saturating_sub(margin);
                let wait = self
                    .configured_start_lead_ms(round_trip)
                    .map_or(wait, |lead| wait.min(lead.saturating_sub(confirmation)));
                first_ready
                    .saturating_add(wait)
                    .min(preparation_deadline.saturating_sub(margin))
            })
            .await?;
        let prepared_audio_us = prepared.staged_audio_us;
        let attach_round_trip_ms = prepared.round_trip_ms;
        #[cfg(test)]
        {
            let hold = PREPARATION_HOLDS.lock().unwrap().remove(&self.resources.zone_id);
            if let Some((entered, resume)) = hold {
                let _ = entered.send(());
                let _ = resume.await;
            }
        }
        outputs.context.deadline_ms = outputs
            .context
            .deadline_ms
            .min(prepared.first_ready_ms.saturating_add(selection_budget))
            .min(Zone::monotonic_ms().saturating_add(PRECISE_COMMIT_BUDGET_MS));
        let mut full_window = self.use_full_start_window;
        loop {
            if let Err(error) = self.revalidate(outputs).await {
                outputs.skip_failed(&error)?;
                continue;
            }
            let (mapping, shortened_start, cutoff_zone_us) =
                self.start_window(outputs, prepared_audio_us, attach_round_trip_ms, full_window)?;
            let execution_id = uuid::Uuid::new_v4();
            let current = || {
                self.authority_current()?;
                if crate::music_player::sync::monotonic_clock::monotonic_usec() < cutoff_zone_us {
                    return Ok(());
                }
                Err(if shortened_start {
                    PreciseCommitError::ShortStartWindowElapsed
                } else {
                    self.resources.schedule_failure()
                })
            };
            let scheduled = outputs
                .confirm_schedule(
                    execution_id,
                    self.grant.authority_revision(),
                    &mapping,
                    false,
                    Some(&self.invalidated),
                    current,
                )
                .await;
            match scheduled {
                Err(PreciseCommitError::ShortStartWindowElapsed) if !outputs.schedule_sent() => {
                    // Before the first send, only the time estimate has
                    // expired. Keep the output and all of its prepared media.
                    full_window = true;
                }
                Err(error @ PreciseCommitError::CommitIncomplete(_)) if !outputs.schedule_sent() => {
                    outputs.skip_failed(&error)?;
                }
                result => {
                    return result.map(|acknowledgements| PreciseAdmissionCommit {
                        execution_id,
                        mapping,
                        shortened_start,
                        cutoff_zone_us,
                        acknowledgements,
                    });
                }
            }
        }
    }

    fn configured_start_lead_ms(&self, control_round_trip_ms: u64) -> Option<u64> {
        let limit = self.resources.settings.latency_limit?;
        let now = crate::music_player::sync::monotonic_clock::monotonic_usec();
        let age_ms = self
            .source_timeline
            .as_ref()
            .and_then(|timeline| timeline.lock().ok()?.prepared_age_ms(now));
        Some(crate::music_player::zone_audio::latency::start_lead_ms(
            limit,
            age_ms,
            control_round_trip_ms,
        ))
    }

    fn start_window(
        &self,
        outputs: &PreciseAdmissionOutputs,
        prepared_audio_us: Option<u128>,
        attach_round_trip_ms: u64,
        full_window: bool,
    ) -> Result<(PreciseExecutionMapping, bool, i64), PreciseCommitError> {
        let automatic_start_ms = outputs
            .context
            .deadline_ms
            .saturating_add(PRECISE_START_SAFETY_MARGIN_MS);
        let seek_handoff = self.operation == PreciseOperationKind::Seek && !self.resources.seek_outputs.is_empty();
        let group_seek_handoff = seek_handoff && outputs.targets.len() > 1;
        let automatic_start_us = i64::try_from(automatic_start_ms)
            .unwrap_or(i64::MAX / 1000)
            .saturating_mul(1000);
        let solo_seek_handoff = matches!(outputs.targets.as_slice(), [target] if target.reservation.output_scope().is_local())
            && !outputs.has_skipped()
            && self.resources.settings.latency_limit.is_none();
        let reused_start = if seek_handoff && !full_window && (group_seek_handoff || solo_seek_handoff) {
            self.reused_seek_start(outputs, prepared_audio_us, automatic_start_us)
        } else {
            None
        };
        let start_ms = self
            .configured_start_lead_ms(attach_round_trip_ms)
            .filter(|_| !full_window && !group_seek_handoff)
            .map_or(automatic_start_ms, |lead| {
                automatic_start_ms.min(Zone::monotonic_ms().saturating_add(lead))
            });
        let scheduled_origin = i64::try_from(start_ms).unwrap_or(i64::MAX / 1000).saturating_mul(1000);
        let (start_at_zone_us, cutoff_zone_us) = reused_start.unwrap_or_else(|| {
            let missing_us = prepared_audio_us.map_or(0, |staged| {
                outputs
                    .targets
                    .iter()
                    .filter_map(|target| target.receipt.local_callback())
                    .map(|callback| callback.period().as_micros().saturating_sub(staged))
                    .max()
                    .unwrap_or(0) as i64
            });
            if missing_us == 0 {
                return (scheduled_origin, scheduled_origin);
            }
            // Release the suffix early enough to reach the first full device pull.
            let packet_us =
                1_000_000 / crate::music_player::sync::queue_depth::PRECISE_PRODUCER_CHUNKS_PER_SECOND as i64;
            let refill_us = missing_us.saturating_add(packet_us);
            let now = crate::music_player::sync::monotonic_clock::monotonic_usec();
            let start = scheduled_origin.max(now.saturating_add(refill_us).saturating_add(packet_us));
            (start, start.saturating_sub(refill_us))
        });
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: self.resume_position_ms,
            timeline_origin_zone_us: start_at_zone_us,
            transport_sample_rate_hz: self
                .resources
                .timeline
                .transport_metadata
                .sample_rate_hz
                .ok_or(PreciseCommitError::MissingProducer)?,
        };
        Ok((
            mapping,
            reused_start.is_some() || start_ms < automatic_start_ms,
            cutoff_zone_us,
        ))
    }
}

impl Zone {
    pub(super) fn precise_admission_input(
        state: &ZoneState,
        grant: PreciseOperationGrant,
        operation: PreciseOperationKind,
        resume_position_ms: u64,
        target_ids: Vec<DeviceId>,
        cancelled: CancellationToken,
    ) -> Result<PreciseAdmissionInput, PreciseCommitError> {
        if !Self::precise_operation_grant_is_current(&grant, &state.zone_id, state.zone_lifetime_id, operation)? {
            return Err(PreciseCommitError::StaleExecution);
        }
        let timeline = state
            .zone_audio_hub
            .current_timeline()
            .cloned()
            .ok_or(PreciseCommitError::MissingProducer)?;
        let supply = BackgroundSupply::current(state, resume_position_ms)?;
        let track_id = Self::current_producer_id(state).ok_or(PreciseCommitError::MissingProducer)?;
        let manager = state
            .device_manager
            .clone()
            .ok_or(PreciseCommitError::NoReadyParticipants)?;
        let delays = target_ids
            .iter()
            .filter(|id| !id.starts_with("remote:"))
            .map(|id| Self::carried_device_delay(id).map(|delay| (id.clone(), delay)))
            .collect::<Result<HashMap<_, _>, _>>()?;
        let recovery_deadline = grant
            .is_internal_continuation()
            .then(|| Self::file_recovery_window(state))
            .flatten();
        Ok(PreciseAdmissionInput {
            queue_candidate: if state.audio_inputs.queue_guard_applies() {
                Self::current_queue_candidate(state)
            } else {
                None
            },
            grant,
            operation,
            track_id,
            source_tasks: state.source_preparation.tasks.clone(),
            resume_position_ms,
            source_timeline: state.audio_inputs.timeline.clone(),
            invalidated: Default::default(),
            use_full_start_window: false,
            recovery_deadline,
            resources: PreciseOutputContext {
                settings: AdmissionSettings::capture(state, &target_ids),
                zone_id: state.zone_id.clone(),
                lifetime: state.zone_lifetime_id,
                initial_gains: target_ids
                    .iter()
                    .map(|id| (id.clone(), state.output_gain(id)))
                    .collect(),
                seek_outputs: Default::default(),
                timeline,
                supply,
                manager,
                zone: state.myself.clone(),
                target_ids,
                epochs: state.participant_epochs.clone(),
                delays,
                queue_depth_ms: Self::carried_target_queue_depth_ms(state, ""),
                deadline_ms: Self::monotonic_ms().saturating_add(PRECISE_PREPARE_BUDGET_MS),
                clock: state.zone_audio_hub.lifecycle_clock(),
                cancelled,
            },
        })
    }

    fn precise_admission_input_is_current(state: &ZoneState, input: &PreciseAdmissionInput) -> bool {
        Self::queue_candidate_is_valid(input.queue_candidate.as_ref())
            && input
                .grant
                .recovery_expires_at()
                .is_none_or(|expires_at| input.resources.clock.now() < expires_at)
            && input
                .recovery_deadline
                .is_none_or(|deadline| Self::file_recovery_window(state) == Some(deadline))
            && state.zone_id == input.resources.zone_id
            && state.zone_lifetime_id == input.resources.lifetime
            && state.zone_audio_hub.owned_execution().is_none()
            && Self::current_producer_id(state) == Some(input.track_id)
            && state.zone_audio_hub.current_timeline().is_some_and(|timeline| {
                timeline.stream_id == input.resources.timeline.stream_id
                    && timeline.generation == input.resources.timeline.generation
            })
            && input.resources.supply.is_current(state)
    }

    pub(super) fn adopt_file_fallback(state: &mut ZoneState, ready: &mut PreciseAdmissionReady) -> bool {
        if ready.outputs.decoded_fallback.is_none()
            || !ready.outputs.targets.is_empty()
            || ready.input.authority_current().is_err()
            || !Self::precise_admission_input_is_current(state, &ready.input)
        {
            return false;
        }
        let mut source = ready.outputs.decoded_fallback.take().expect("prepared fallback");
        // The same file is now decoded here. Only the delivery format changes.
        source.track_info.source_format = state.source_format_for(source.track_info.id);
        Self::install_prepared_precise_producer(state, source);
        let metadata = Self::producer_transport_metadata(state).expect("prepared background format");
        Self::rebuild_zone_audio_timeline(state, metadata, Self::monotonic_ms());
        ready.input.resources.supply =
            BackgroundSupply::current(state, ready.input.resume_position_ms).expect("installed PCM");
        ready.input.resources.timeline = state
            .zone_audio_hub
            .current_timeline()
            .cloned()
            .expect("rebuilt timeline");
        ready.input.resources.deadline_ms = Self::monotonic_ms().saturating_add(PRECISE_PREPARE_BUDGET_MS);
        true
    }

    /// Synchronous owner commit: no Actor/network waits occur between validation
    /// and publishing the actual execution. The producer gate was closed in I/O.
    pub(super) fn commit_prepared_precise_admission(
        state: &mut ZoneState,
        ready: &mut PreciseAdmissionReady,
    ) -> Result<PreciseCommittedExecutionReceipt, PreciseCommitError> {
        let input = &ready.input;
        let commit = ready.result.as_ref().map_err(Clone::clone)?;
        input.authority_current()?;
        ready.outputs.reject_invalidated(&input.invalidated.lock())?;
        ready.outputs.context.remaining()?;
        if !Self::precise_admission_input_is_current(state, input)
            || !input.output_settings_current(state)
            || commit.acknowledgements.iter().any(|(_, _, received_at)| {
                input.resources.clock.now()
                    >= received_at.saturating_add(std::time::Duration::from_millis(
                        crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
                    ))
            })
            || ready.outputs.targets.iter().any(|target| {
                !state.device_ids.contains(&target.id)
                    || state.participant_epochs.get(&target.id) != Some(&target.epoch)
                    || state
                        .participant_runtime_binding_identities
                        .get(&target.id)
                        .is_some_and(|identity| identity != &target.identity)
                    || state.precise_outputs.contains_key(&target.id)
                    || !ready.outputs.context.delays.contains_key(&target.id)
                    || (!target.id.starts_with("remote:")
                        && Self::carried_device_delay(&target.id).ok().as_ref()
                            != ready.outputs.context.delays.get(&target.id))
            })
            || Self::carried_target_queue_depth_ms(state, "") != input.resources.queue_depth_ms
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        if crate::music_player::sync::monotonic_clock::monotonic_usec() >= commit.cutoff_zone_us {
            return Err(if commit.shortened_start {
                PreciseCommitError::ShortStartWindowElapsed
            } else {
                PreciseCommitError::StaleExecution
            });
        }
        // Origin is armed here, after initial ACKs, while gate=false. The
        // renderer mapping/start_at are unchanged; no PCM was published earlier.
        if !state
            .zone_audio_hub
            .arm_producer_origin(commit.mapping.timeline_origin_zone_us)
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        for (id, ack, received_at) in &commit.acknowledgements {
            if !state
                .zone_audio_hub
                .record_liveness_ack(id.clone(), ack.clone(), *received_at)
            {
                return Err(PreciseCommitError::StaleExecution);
            }
        }
        let participants = ready.outputs.pending_ids();
        for target in &ready.outputs.targets {
            state.active_devices.insert(target.id.clone(), target.actor.clone());
        }
        state.participants = participants.clone();
        state.participant_epochs.retain(|id, _| participants.contains(id));
        let execution = CommittedPreciseExecution {
            execution_id: commit.execution_id,
            stream_id: input.resources.timeline.stream_id,
            generation: input.resources.timeline.generation,
            authority_revision: input.grant.authority_revision(),
            participants: participants.clone(),
            mapping: commit.mapping.clone(),
            continuation_proof: Some(input.grant.clone().bind_committed_scope(
                commit.execution_id,
                input.resources.timeline.stream_id,
                input.resources.timeline.generation,
            )),
        };
        let receipt = PreciseCommittedExecutionReceipt {
            execution_id: execution.execution_id,
            stream_id: execution.stream_id,
            generation: execution.generation,
            authority_revision: execution.authority_revision,
            participants,
            mapping: execution.mapping.clone(),
        };
        // This owner turn transfers the acquired resources exactly once. Failed
        // candidates never enter the current execution's output collection.
        for mut binding in ready.outputs.bindings() {
            input.resources.supply.record_binding(
                &mut binding,
                commit.execution_id,
                input.track_id,
                &input.resources.timeline.transport_metadata,
                &commit.mapping,
            );
            state
                .precise_outputs
                .insert(binding.scope.participant_id.clone(), binding);
        }
        state.zone_audio_hub.commit_execution(execution);
        state.zone_audio_hub.bind_playback_file(
            state.precise_source.as_ref(),
            input.operation,
            matches!(input.resources.supply, BackgroundSupply::File { .. }),
            state.audio_inputs.queue_input,
            state.audio_inputs.timeline.clone(),
        );
        for (_, ack, _) in &commit.acknowledgements {
            state.zone_audio_hub.observe_playback(&ack.rendered_media);
        }
        if matches!(input.resources.supply, BackgroundSupply::File { .. }) {
            state.zone_audio_hub.bind_file_track(input.track_id);
        }
        if !state.zone_audio_hub.arm_producer_terminal_scope(input.track_id) {
            // The committed Hub now owns retirement even when final producer
            // wiring fails. Do not let the prepared guard clear it independently.
            ready.outputs.transferred = true;
            Self::freeze_precise_execution(state);
            return Err(PreciseCommitError::StaleExecution);
        }
        ready.outputs.transferred = true;
        state
            .source_preparation
            .bind_seek_execution(commit.execution_id, commit.mapping.track_origin_position_ms);
        for target in &ready.outputs.targets {
            if !target.receipt.defers_start()
                && ready.outputs.context.initial_gains.get(&target.id) != Some(&state.output_gain(&target.id))
            {
                Self::send_output_gain(state, &target.id, &state.precise_outputs[&target.id]);
            }
        }
        Self::start_precise_liveness_loop(state, receipt.execution_id, receipt.authority_revision);
        let mut depth_us = input.resources.queue_depth_ms.saturating_mul(1_000);
        if commit.shortened_start {
            // A warm seek keeps its shorter mixing horizon.
            let now = crate::music_player::sync::monotonic_clock::monotonic_usec();
            depth_us = depth_us.min(commit.mapping.timeline_origin_zone_us.saturating_sub(now));
        }
        state.audio_inputs.latency.set_file_depth_us(depth_us);
        if state.output_latency_limit().is_none() {
            for (id, ack, _) in &commit.acknowledgements {
                state
                    .audio_inputs
                    .latency
                    .record_prepared_file_lead(id, ack.latency.and_then(|feedback| feedback.file_mix_lead_us));
            }
            Self::sync_producer_latency(state);
        }
        state.producer_push_gate.store(true, Ordering::Release);
        for target in &ready.outputs.targets {
            let scope = ExecutionLivenessScope {
                stream_id: receipt.stream_id,
                generation: receipt.generation,
                participant_epoch: target.epoch,
                execution_id: receipt.execution_id,
                authority_revision: receipt.authority_revision,
            };
            Self::release_output_start(
                state,
                &state.precise_outputs[&target.id],
                &target.receipt,
                scope,
                &commit.mapping,
            );
        }
        if matches!(input.resources.supply, BackgroundSupply::File { .. })
            && input.recovery_deadline.is_some()
            && state.audio_inputs.commands.is_none()
        {
            Self::restore_overlay_for_background(state);
        }
        state
            .output_routes
            .headphones_disconnected
            .retain(|id, _| !state.participants.contains(id));
        state.excluded_devices = Self::merge_excluded_devices(state, &state.participants);
        state.sync_state = if state.excluded_devices.is_empty() {
            ZoneSyncState::Locked
        } else {
            ZoneSyncState::Degraded
        };
        if ready.outputs.targets.iter().any(|target| !is_local_device(&target.id)) {
            let _ = state.myself.cast(ZoneMessage::RenewPreciseExecutionLiveness {
                execution_id: receipt.execution_id,
                authority_revision: receipt.authority_revision,
            });
        }
        tracing::info!(event = "precise_admission_committed",
            execution_id = %receipt.execution_id, stream_id = %receipt.stream_id,
            generation = receipt.generation, authority_revision = receipt.authority_revision,
            output_count = receipt.participants.len(), "Precise admission committed");
        Ok(receipt)
    }

    pub(super) fn release_output_start(
        state: &ZoneState,
        binding: &PreciseOutputBinding,
        receipt: &PreciseAttachReceipt,
        scope: ExecutionLivenessScope,
        mapping: &PreciseExecutionMapping,
    ) {
        if !receipt.defers_start() {
            receipt.release_file();
            return;
        }

        let device_id = binding.scope.participant_id.clone();
        let gain = state.output_gain(&device_id);
        let output_budget = state
            .output_latency_limit()
            .map_or(OutputPlaybackBudget::Automatic, OutputPlaybackBudget::Milliseconds);
        let zone = state.myself.clone();
        let reply_budget = std::time::Duration::from_millis(PRECISE_COMMIT_BUDGET_MS);
        let (reply, received) = tokio::sync::oneshot::channel();
        let sent = binding.actor.cast(LocalDeviceMessage::ReleasePreparedOutput {
            session_id: binding.scope.session_id(),
            scope,
            mapping: mapping.clone(),
            gain,
            output_budget,
            reply: (reply, reply_budget).into(),
        });
        let delivery_started = sent.is_ok();
        tokio::spawn(async move {
            if !delivery_started || !matches!(tokio::time::timeout(reply_budget, received).await, Ok(Ok(Ok(())))) {
                let _ = zone.cast(ZoneMessage::PreciseExecutionEvent(
                    PreciseExecutionEvent::ParticipantFailed {
                        execution_id: scope.execution_id,
                        authority_revision: scope.authority_revision,
                        device_id,
                        participant_epoch: scope.participant_epoch,
                        failure: crate::music_player::types::PreciseParticipantFailure::LivenessExpired,
                    },
                ));
            }
        });
    }
}

/// One foreground operation; effects return their original acquired value to
/// this Zone. It owns no second playback truth or cleanup ledger.
pub(super) struct PrecisePlaybackAdmission {
    id: uuid::Uuid,
    input: PreciseAdmissionInput,
    excluded: HashSet<DeviceId>,
    result: tokio::sync::oneshot::Receiver<PlaybackAdmissionResult>,
    reply: Option<PlaybackAdmissionReply>,
    terminated: Vec<PreciseOutputTermination>,
    recovered_bindings: Vec<PreciseOutputBinding>,
    default_activation: Option<uuid::Uuid>,
    default_completion: Option<tokio::sync::oneshot::Receiver<()>>,
    supply_replacement: Option<uuid::Uuid>,
    // Read-only routing identities; the effect owns the reservations.
    bindings: Vec<PreciseOutputBinding>,
    successor: Option<ZoneMessage>,
    superseded_queue_deletions: Vec<crate::music_player::types::QueueDeletionReply>,
    // Availability is not a new playback operation. Replay its latest facts
    // after this admission settles, through the ordinary topology owner.
    topology_update: Option<ZoneMessage>,
    _worker: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for PrecisePlaybackAdmission {
    fn drop(&mut self) {
        self.input.resources.cancelled.cancel();
        for offer in self.input.resources.seek_outputs.values() {
            offer.cancel();
        }
        if let Some(reply) = self.reply.take() {
            reply.send(Err(PreciseCommitError::StaleExecution));
        }
    }
}

enum PlaybackAdmissionResult {
    DefaultBindings {
        device_ids: Vec<DeviceId>,
        eligibility: Result<Vec<DeviceEligibilityResult>, PreciseCommitError>,
    },
    Reserved(PreciseAdmissionReservation),
    Prepared(PreciseAdmissionReady),
}

enum PlaybackAdmissionReply {
    Queue(crate::music_player::types::QueueDeletionReply),
    Unit(ractor::RpcReplyPort<Result<(), PreciseCommitError>>),
    Track(
        ractor::RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>,
        Option<MusicId>,
    ),
}

impl PlaybackAdmissionReply {
    fn send(self, result: Result<(), PreciseCommitError>) {
        // Drop has no live owner to prove resource completion.
        self.send_with_state(None, result);
    }

    fn send_with_state(self, state: Option<&ZoneState>, result: Result<(), PreciseCommitError>) {
        match self {
            Self::Queue(reply) => {
                if let Some(state) = state {
                    Zone::settle_queue_deletion(state, reply, result.err());
                } else {
                    let _ = reply.reply.send(crate::music_player::types::QueueExecutionResult {
                        superseded: false,
                        failure: Some(crate::music_player::types::QueueExecutionError::Handoff(
                            result.err().unwrap_or(PreciseCommitError::StaleExecution),
                        )),
                    });
                }
            }
            Self::Unit(reply) => {
                let _ = reply.send(result);
            }
            Self::Track(reply, music) => {
                let _ = reply.send(result.map(|()| music));
            }
        }
    }
}

struct PlaybackAdmissionReturn {
    input: PreciseAdmissionInput,
    outputs: Option<PreciseAdmissionOutputs>,
    sender: Option<tokio::sync::oneshot::Sender<PlaybackAdmissionResult>>,
    zone: ActorRef<ZoneMessage>,
    id: uuid::Uuid,
}

impl Drop for PlaybackAdmissionReturn {
    fn drop(&mut self) {
        if let Some(sender) = self.sender.take() {
            let result = match self.outputs.take() {
                Some(outputs) => PlaybackAdmissionResult::Prepared(PreciseAdmissionReady {
                    input: self.input.clone(),
                    outputs,
                    result: Err(PreciseCommitError::StaleExecution),
                }),
                None => PlaybackAdmissionResult::Reserved(PreciseAdmissionReservation {
                    excluded: HashSet::new(),
                    outputs: Err(PreciseCommitError::StaleExecution),
                }),
            };
            let _ = sender.send(result);
        }
        let _ = self
            .zone
            .cast(ZoneMessage::DrivePrecisePlaybackAdmission { id: self.id });
    }
}

impl PrecisePlaybackAdmission {
    fn new(
        input: PreciseAdmissionInput,
        excluded: HashSet<DeviceId>,
        default_activation: Option<DefaultDeviceActivation>,
        supply_replacement: Option<uuid::Uuid>,
    ) -> Self {
        let (_, result) = tokio::sync::oneshot::channel();
        Self {
            id: uuid::Uuid::new_v4(),
            input,
            excluded,
            result,
            reply: None,
            terminated: Vec::new(),
            recovered_bindings: Vec::new(),
            default_activation: default_activation.as_ref().map(|activation| activation.id),
            default_completion: default_activation.map(|activation| activation.completion),
            supply_replacement,
            bindings: Vec::new(),
            successor: None,
            superseded_queue_deletions: Vec::new(),
            topology_update: None,
            _worker: None,
        }
    }

    pub(super) fn seek_quiet_target(&self) -> Option<super::seek_output::PendingSeekQuiet> {
        Some(super::seek_output::PendingSeekQuiet {
            previous: Some(self.input.resources.seek_outputs.values().next()?.previous_execution()),
            successor_stream: Some(self.input.resources.timeline.stream_id),
        })
    }

    pub(super) fn defer_topology_additions(&mut self, added: &[DeviceId], authority: u64) {
        if added.is_empty() {
            return;
        }
        tracing::debug!(
            event = "precise_admission_topology_deferred",
            admission_id = %self.id,
            stream_id = %self.input.resources.timeline.stream_id,
            "Retained output availability during admission"
        );
        if let Some(ZoneMessage::DevicesUpdated {
            added: queued,
            control_authority_revision: revision,
            ..
        }) = &mut self.topology_update
        {
            for id in added {
                if !queued.contains(id) {
                    queued.push(id.clone());
                }
            }
            *revision = (*revision).max(authority);
        } else {
            self.topology_update = Some(ZoneMessage::DevicesUpdated {
                removed: Vec::new(),
                added: added.to_vec(),
                control_authority_revision: authority,
            });
        }
    }

    fn effect_return(&mut self, outputs: Option<PreciseAdmissionOutputs>) -> PlaybackAdmissionReturn {
        let (sender, result) = tokio::sync::oneshot::channel();
        self.bindings = outputs
            .as_ref()
            .map(|outputs| outputs.bindings().collect())
            .unwrap_or_default();
        self.result = result;
        PlaybackAdmissionReturn {
            input: self.input.clone(),
            outputs,
            sender: Some(sender),
            zone: self.input.resources.zone.clone(),
            id: self.id,
        }
    }

    fn wait_for_default_activation(&mut self, device_ids: Vec<DeviceId>) {
        let completion = self
            .default_completion
            .take()
            .expect("pending default output activation");
        let mut task = self.effect_return(None);
        self._worker = Some(tokio::spawn(async move {
            let eligibility = task
                .input
                .read_activated_output_eligibility(completion, &device_ids)
                .await;
            if let Some(sender) = task.sender.take() {
                let _ = sender.send(PlaybackAdmissionResult::DefaultBindings {
                    device_ids,
                    eligibility,
                });
            }
        }));
    }

    fn spawn_effect(&mut self, outputs: Option<PreciseAdmissionOutputs>, clear_error: Option<PreciseCommitError>) {
        let mut task = self.effect_return(outputs);
        let input = task.input.clone();
        self._worker = Some(tokio::spawn(async move {
            let result = if let Some(outputs) = task.outputs.as_mut() {
                let result = if let Some(error) = clear_error {
                    outputs.clear_all().await;
                    Err(if outputs.targets.is_empty() {
                        error
                    } else {
                        PreciseCommitError::CleanupUnproven(outputs.pending_ids())
                    })
                } else {
                    input.prepare(outputs).await
                };
                PlaybackAdmissionResult::Prepared(PreciseAdmissionReady {
                    input,
                    outputs: task.outputs.take().expect("effect borrows original outputs"),
                    result,
                })
            } else {
                PlaybackAdmissionResult::Reserved(input.reserve().await)
            };
            if let Some(sender) = task.sender.take() {
                let _ = sender.send(result);
            }
        }));
    }
}

impl Zone {
    pub(super) fn invalidate_preparing_output_route_scope(state: &mut ZoneState, scope: &RendererOutputScope) {
        if let Some(pending) = &state.precise_playback_admission
            && pending.bindings.iter().any(|binding| &binding.scope == scope)
        {
            pending.input.invalidated.lock().insert(scope.participant_id.clone());
        }
        for binding in Self::precise_member_admission_bindings(state) {
            if &binding.scope == scope {
                Self::cancel_precise_member_admission(state, &binding.scope.participant_id);
            }
        }
    }

    pub(super) fn preparing_precise_output_bindings(state: &ZoneState) -> Vec<PreciseOutputBinding> {
        let mut bindings = Self::precise_member_admission_bindings(state);
        if let Some(pending) = &state.precise_playback_admission {
            bindings.extend(pending.bindings.iter().cloned());
        }
        bindings
    }

    pub(super) async fn begin_precise_playback_admission(
        state: &mut ZoneState,
        grant: PreciseOperationGrant,
        operation: PreciseOperationKind,
        resume_position_ms: u64,
        mut seek_outputs: super::seek_output::SeekOutputs,
    ) -> Result<(), PreciseCommitError> {
        if state.precise_playback_admission.is_some() {
            return Err(PreciseCommitError::StaleExecution);
        }
        seek_outputs.retain(|_, offer| {
            state
                .current_track
                .as_ref()
                .is_some_and(|track| offer.belongs_to(track.id))
        });
        let excluded = Self::precise_cleanup_conflicts_for_seek(state, &state.device_ids, Some(&seek_outputs));
        let targets = state
            .device_ids
            .iter()
            .filter(|id| !excluded.contains(*id))
            .cloned()
            .collect::<Vec<_>>();
        Self::log_precise_cleanup_inventory(state, &excluded);
        Self::clear_available_precise_participants(state, &targets).await?;
        let mut input = Self::precise_admission_input(
            state,
            grant,
            operation,
            resume_position_ms,
            targets,
            CancellationToken::new(),
        )?;
        let default_activation = if input
            .resources
            .target_ids
            .iter()
            .any(|id| id == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID)
        {
            Self::start_default_device_activation(state)
        } else {
            None
        };
        let wait_default = default_activation.is_some() && input.resources.target_ids.len() == 1;
        if !wait_default {
            input.refresh_missing_participant_epochs(state).await?;
        }
        seek_outputs.retain(|id, _| input.resources.target_ids.contains(id));
        input.resources.seek_outputs = seek_outputs;
        Self::start_output_admission(state, input, excluded, default_activation, wait_default, None);
        Ok(())
    }

    pub(super) fn begin_supply_output_admission(
        state: &mut ZoneState,
        id: uuid::Uuid,
        input: PreciseAdmissionInput,
    ) -> Result<(), PreciseCommitError> {
        if state.precise_playback_admission.is_some() {
            return Err(PreciseCommitError::StaleExecution);
        }
        Self::start_output_admission(state, input, HashSet::new(), None, false, Some(id));
        Ok(())
    }

    fn start_output_admission(
        state: &mut ZoneState,
        input: PreciseAdmissionInput,
        excluded: HashSet<DeviceId>,
        default_activation: Option<DefaultDeviceActivation>,
        wait_default: bool,
        supply_replacement: Option<uuid::Uuid>,
    ) {
        let mut pending = Box::new(PrecisePlaybackAdmission::new(
            input,
            excluded,
            default_activation,
            supply_replacement,
        ));
        if wait_default {
            pending.wait_for_default_activation(state.device_ids.clone());
        } else {
            pending.spawn_effect(None, None);
        }
        state.precise_playback_admission = Some(pending);
    }

    #[cfg(test)]
    pub(super) async fn assert_unpolled_output_admission_returns_outputs(
        state: &mut ZoneState,
        input: PreciseAdmissionInput,
    ) {
        let outputs = input.reserve().await.outputs.expect("fixture reservations");
        let expected_ids = outputs.pending_ids();
        assert!(!expected_ids.is_empty());
        input
            .validate_before_prepare(state, &outputs)
            .expect("reserved candidate is current");
        let mut preparation = PrecisePlaybackAdmission::new(input, HashSet::new(), None, None);
        preparation.spawn_effect(Some(outputs), None);
        let worker = preparation._worker.take().expect("output admission worker");
        worker.abort();
        assert!(worker.await.expect_err("unpolled worker was aborted").is_cancelled());
        let PlaybackAdmissionResult::Prepared(mut ready) = (&mut preparation.result).await.expect("outputs returned")
        else {
            panic!("task exit must return its acquired outputs");
        };
        assert!(matches!(ready.result, Err(PreciseCommitError::StaleExecution)));
        assert_eq!(ready.outputs.pending_ids(), expected_ids);
        ready.outputs.clear_all().await;
        assert!(ready.outputs.is_empty());
        assert!(state.precise_outputs.is_empty());
    }

    pub(super) fn complete_precise_queue_deletion_reply(
        state: &mut ZoneState,
        reply: crate::music_player::types::QueueDeletionReply,
    ) {
        if let Some(pending) = state.precise_playback_admission.as_mut() {
            debug_assert!(pending.reply.is_none() && pending.supply_replacement.is_none());
            pending.reply = Some(PlaybackAdmissionReply::Queue(reply));
        } else {
            Self::settle_queue_deletion(state, reply, None);
        }
    }

    pub(super) fn complete_precise_play_reply(
        state: &mut ZoneState,
        reply: ractor::RpcReplyPort<Result<(), PreciseCommitError>>,
    ) {
        if let Some(pending) = state.precise_playback_admission.as_mut() {
            debug_assert!(pending.reply.is_none() && pending.supply_replacement.is_none());
            pending.reply = Some(PlaybackAdmissionReply::Unit(reply));
        } else {
            let _ = reply.send(Ok(()));
        }
    }

    pub(super) fn complete_precise_track_reply(
        state: &mut ZoneState,
        reply: ractor::RpcReplyPort<Result<Option<MusicId>, PreciseCommitError>>,
        music: Option<MusicId>,
    ) {
        if let Some(pending) = state.precise_playback_admission.as_mut() {
            debug_assert!(pending.reply.is_none() && pending.supply_replacement.is_none());
            pending.reply = Some(PlaybackAdmissionReply::Track(reply, music));
        } else {
            let _ = reply.send(Ok(music));
        }
    }

    pub(super) fn invalidate_preparing_output(state: &mut ZoneState, device_id: &DeviceId) {
        if let Some(pending) = &state.precise_playback_admission
            && pending.input.resources.target_ids.contains(device_id)
        {
            pending.input.invalidated.lock().insert(device_id.clone());
        }
        Self::cancel_precise_member_admission(state, device_id);
    }

    pub(super) fn cancel_precise_playback_admission(state: &mut ZoneState) {
        if let Some(pending) = &state.precise_playback_admission {
            pending.input.resources.cancelled.cancel();
            for offer in pending.input.resources.seek_outputs.values() {
                offer.cancel();
            }
            state.producer_push_gate.store(false, Ordering::Release);
            Self::reset_precise_producer(state);
        }
    }

    pub(super) fn revoke_member_precise_admission(
        state: &mut ZoneState,
        client: lianyin_share::EndpointId,
        membership_id: uuid::Uuid,
    ) -> bool {
        let Some(pending) = state.precise_playback_admission.as_mut() else {
            return false;
        };
        let revoke_input = pending.input.grant.revoke_member(client, membership_id);
        let removed = pending
            .successor
            .as_ref()
            .is_some_and(|message| Self::revoke_member_message(message, client, membership_id))
            .then(|| pending.successor.take())
            .flatten();
        let changed = revoke_input || removed.is_some();
        if revoke_input {
            Self::cancel_precise_playback_admission(state);
        }
        if let Some(removed) = removed {
            Self::reply_precise_replacement_failure(state, removed, PreciseCommitError::StaleExecution);
        }
        changed
    }

    pub(super) fn replace_playback_admission_successor(state: &mut ZoneState, message: Option<ZoneMessage>) {
        let replaced = state
            .precise_playback_admission
            .as_mut()
            .and_then(|pending| std::mem::replace(&mut pending.successor, message));
        if let Some(replaced) = replaced {
            if let ZoneMessage::CompleteQueueDeletion { mut reply, .. } = replaced {
                reply.superseded = true;
                state
                    .precise_playback_admission
                    .as_mut()
                    .expect("original admission owner")
                    .superseded_queue_deletions
                    .push(reply);
            } else {
                Self::reply_precise_replacement_failure(state, replaced, PreciseCommitError::StaleExecution);
            }
        }
        Self::cancel_precise_playback_admission(state);
        // A newer intent has already superseded the seek. Its caller need not
        // wait for remote Clear; this admission still owns and retires its outputs.
        if let Some(pending) = state.precise_playback_admission.as_mut()
            && pending.input.operation == PreciseOperationKind::Seek
            && matches!(pending.reply, Some(PlaybackAdmissionReply::Unit(_)))
            && let Some(reply) = pending.reply.take()
        {
            reply.send(Err(PreciseCommitError::PlaybackCancelled(
                lianyin_share::structs::invoke::PlaybackActionCancelled,
            )));
        }
    }

    pub(super) fn remember_playback_binding_recovery(
        state: &mut ZoneState,
        device_id: &DeviceId,
        actor_id: ractor::ActorId,
    ) -> bool {
        let Some(pending) = state.precise_playback_admission.as_mut() else {
            return false;
        };
        let Some(binding) = pending
            .bindings
            .iter()
            .find(|binding| binding.actor.get_id() == actor_id && binding.scope.participant_id == *device_id)
        else {
            return false;
        };
        if !pending.recovered_bindings.contains(binding) {
            pending.recovered_bindings.push(binding.clone());
        }
        !pending.input.resources.cancelled.is_cancelled()
    }

    pub(super) fn record_playback_admission_termination(state: &mut ZoneState, fact: &PreciseOutputTermination) {
        if let Some(pending) = state.precise_playback_admission.as_mut() {
            pending.input.invalidated.lock().extend(
                pending
                    .bindings
                    .iter()
                    .filter(|binding| fact.matches(binding.actor.get_id(), &binding.scope))
                    .map(|binding| binding.scope.participant_id.clone()),
            );
            pending.terminated.push(fact.clone());
        }
    }

    pub(super) fn handle_precise_playback_admission(
        state: &mut ZoneState,
        message: ZoneMessage,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Option<ZoneMessage>> + Send + '_>> {
        Box::pin(async move {
            if let ZoneMessage::RemoteZoneStreamAttachAccepted { reservation } = &message {
                let scope = reservation.output_scope();
                let execution = reservation.execution();
                if let Some(pending) = &state.precise_playback_admission {
                    let context = &pending.input.resources;
                    if !context.cancelled.is_cancelled()
                        && scope.zone_lifetime_id == context.lifetime
                        && execution.stream_id == context.timeline.stream_id
                        && execution.generation == context.timeline.generation
                        && context.epochs.get(&scope.participant_id) == Some(&execution.participant_epoch)
                    {
                        tracing::debug!(admission_id = %pending.id, participant_id = %scope.participant_id,
                            "remote output accepted attachment and is preparing");
                    }
                }
                return None;
            }
            let message = if let ZoneMessage::DrivePrecisePlaybackAdmission { id } = &message {
                match Self::drive_precise_playback_admission(state, *id).await {
                    Some(successor) => successor,
                    None => return None,
                }
            } else {
                message
            };
            if state.precise_playback_admission.is_some() {
                if let ZoneMessage::DevicesUpdated {
                    removed,
                    added,
                    control_authority_revision,
                } = &message
                    && removed.is_empty()
                {
                    let pending = state.precise_playback_admission.as_mut().expect("pending admission");
                    pending.defer_topology_additions(added, *control_authority_revision);
                    return None;
                }
                if state
                    .precise_playback_admission
                    .as_ref()
                    .is_some_and(|pending| pending.supply_replacement.is_some())
                {
                    return Some(message);
                }
                if matches!(&message, ZoneMessage::Pause | ZoneMessage::Stop) {
                    state.playback_intent = if matches!(&message, ZoneMessage::Stop) {
                        PlaybackState::Stopped
                    } else {
                        PlaybackState::Paused
                    };
                    state.pause_reason = (state.playback_intent == PlaybackState::Paused).then_some(PauseReason::User);
                    Self::replace_playback_admission_successor(state, None);
                    Self::stop_position_clock(state);
                    state.playback_state = PlaybackState::Pausing;
                    Self::emit_player_state_snapshot(state, None).await;
                    return None;
                }

                if Self::is_precise_teardown_successor(&message) {
                    if let Err(error) = Self::validate_precise_replacement_message(state, &message) {
                        Self::reply_precise_replacement_failure(state, message, error);
                    } else {
                        Self::replace_playback_admission_successor(state, Some(message));
                        Self::stop_position_clock(state);
                        state.playback_state = PlaybackState::Pausing;
                    }
                    return None;
                }
            }
            Some(message)
        })
    }

    // Construct this effect driver behind its own allocation boundary: placing
    // its large returned-Outputs future inline grows every Zone handle frame.
    pub(super) fn drive_precise_playback_admission(
        state: &mut ZoneState,
        id: uuid::Uuid,
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = Option<ZoneMessage>> + Send + '_>> {
        Box::pin(async move {
            if state
                .precise_playback_admission
                .as_ref()
                .is_none_or(|pending| pending.id != id)
            {
                return None;
            }
            let mut pending = state.precise_playback_admission.take().expect("matching admission");
            let returned = match pending.result.try_recv() {
                Ok(result) => result,
                Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
                    state.precise_playback_admission = Some(pending);
                    return None;
                }
                Err(_) => PlaybackAdmissionResult::Reserved(PreciseAdmissionReservation {
                    excluded: HashSet::new(),
                    outputs: Err(PreciseCommitError::StaleExecution),
                }),
            };
            if let PlaybackAdmissionResult::Reserved(reservation) = &returned {
                pending.excluded.extend(reservation.excluded.iter().cloned());
            }
            let cancelled = pending.input.resources.cancelled.is_cancelled();
            let mut outward_failure = None;
            let mut scheduled = false;
            let failure = match returned {
                PlaybackAdmissionResult::DefaultBindings {
                    device_ids,
                    eligibility,
                } => {
                    let eligibility = eligibility.and_then(|eligibility| {
                        pending.input.authority_current()?;
                        pending.input.resources.remaining()?;
                        if device_ids != state.device_ids
                            || !Self::precise_admission_input_is_current(state, &pending.input)
                        {
                            return Err(PreciseCommitError::StaleExecution);
                        }
                        Ok(eligibility)
                    });
                    match eligibility {
                        Ok(eligibility) => {
                            if let Some(activation_id) = pending.default_activation.take() {
                                Self::settle_default_device_activation(state, activation_id, true);
                            }
                            Self::apply_owner_transition_sync_eligibility(state, eligibility);
                            pending.input.resources.epochs.clone_from(&state.participant_epochs);
                            pending.spawn_effect(None, None);
                            state.precise_playback_admission = Some(pending);
                            return None;
                        }
                        Err(error) => error,
                    }
                }
                PlaybackAdmissionResult::Reserved(PreciseAdmissionReservation {
                    outputs: Ok(mut outputs),
                    ..
                }) => {
                    for fact in pending.terminated.drain(..) {
                        outputs.consume_output_termination(&fact);
                    }
                    match pending.input.validate_before_prepare(state, &outputs) {
                        Ok(()) if !cancelled => {
                            pending.spawn_effect(Some(outputs), None);
                            state.precise_playback_admission = Some(pending);
                            return None;
                        }
                        _ => {
                            // No Attach has been sent: Drop releases reservations.
                            drop(outputs);
                            PreciseCommitError::StaleExecution
                        }
                    }
                }
                PlaybackAdmissionResult::Reserved(PreciseAdmissionReservation {
                    outputs: Err(error), ..
                }) => error,
                PlaybackAdmissionResult::Prepared(mut ready) => {
                    scheduled = ready.outputs.schedule_sent();
                    ready.outputs.observe_recovered_outputs(&pending.recovered_bindings);
                    let mut invalidation = ready
                        .outputs
                        .reject_invalidated(&pending.input.invalidated.lock())
                        .err();
                    for fact in pending.terminated.drain(..) {
                        if ready.outputs.consume_output_termination(&fact) {
                            invalidation.get_or_insert(PreciseCommitError::StaleExecution);
                        }
                    }
                    if !cancelled && Self::adopt_file_fallback(state, &mut ready) {
                        pending.input = ready.input;
                        pending.spawn_effect(None, None);
                        state.precise_playback_admission = Some(pending);
                        return None;
                    }
                    outward_failure = ready.result.as_ref().err().cloned();
                    let committed = match invalidation {
                        Some(error) if ready.result.is_ok() => Err(error),
                        _ => Self::commit_prepared_precise_admission(state, &mut ready),
                    };
                    if committed.is_ok() {
                        Self::handoff_skipped_outputs(state, &mut ready.outputs, true);
                        if pending.input.operation == PreciseOperationKind::Seek {
                            // ScheduleStart already activates this exact execution;
                            // only the published media position remains to update.
                            Self::set_position_snapshot(state, pending.input.resume_position_ms);
                        }
                        state.playback_state = PlaybackState::Playing;
                        state.playback_intent = PlaybackState::Playing;
                        state.pause_reason = None;
                        Self::start_precise_playback_progress(state);
                        if let Some(id) = pending.supply_replacement {
                            Self::finish_supply_output_admission(
                                state,
                                id,
                                Ok(pending.input.resume_position_ms),
                                false,
                            )
                            .await;
                            Self::wake_precise_cleanup_reassessment(state);
                            return pending.topology_update.take();
                        }
                        Self::wake_precise_cleanup_reassessment(state);
                        Self::emit_zone_sync_snapshot(state).await;
                        Self::emit_player_state_snapshot(state, None).await;
                        let music = state
                            .current_index
                            .and_then(|index| Self::active_music_id_at(state, index));
                        Self::save_playback_state(state, music).await;
                        if let Some(reply) = pending.reply.take() {
                            reply.send_with_state(Some(state), Ok(()));
                        }
                        return pending.topology_update.take();
                    }
                    let error = ready
                        .result
                        .as_ref()
                        .err()
                        .filter(|error| matches!(error, PreciseCommitError::CleanupUnproven(_)))
                        .or_else(|| ready.outputs.original_failure())
                        .cloned()
                        .unwrap_or_else(|| committed.unwrap_err());
                    if ready.result.is_ok() && !ready.outputs.was_transferred() {
                        // Cancellation/currentness may win after Prepare returned.
                        // Return these same outputs through a clear effect before
                        // settling the latest terminal intent or original reply.
                        pending.spawn_effect(Some(ready.outputs), Some(error));
                        state.precise_playback_admission = Some(pending);
                        return None;
                    }
                    if !cancelled && Self::precise_admission_input_is_current(state, &pending.input) {
                        Self::defer_member_preparations(state, &mut ready.outputs);
                    }
                    Self::handoff_skipped_outputs(state, &mut ready.outputs, false);
                    Self::retain_precise_admission_cleanup(state, ready.outputs);
                    for binding in pending.recovered_bindings.drain(..) {
                        Self::recover_precise_member_binding(
                            state,
                            binding.scope.participant_id,
                            binding.actor.get_id(),
                        );
                    }
                    error
                }
            };
            if !cancelled
                && matches!(failure, PreciseCommitError::NoReadyParticipants)
                && pending.default_completion.is_some()
                && pending.input.resources.remaining().is_ok()
            {
                pending
                    .input
                    .resources
                    .target_ids
                    .retain(|id| id == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID);
                pending.wait_for_default_activation(state.device_ids.clone());
                state.precise_playback_admission = Some(pending);
                return None;
            }
            if let Some(activation_id) = pending.default_activation.take() {
                Self::settle_default_device_activation(state, activation_id, false);
            }
            if let Some(PlaybackAdmissionReply::Queue(reply)) = pending.reply.as_mut() {
                reply
                    .output_scopes
                    .extend(pending.bindings.iter().map(|binding| binding.scope.clone()));
            }
            if let Some(ZoneMessage::CompleteQueueDeletion { reply, .. }) = pending.successor.as_mut() {
                reply
                    .output_scopes
                    .extend(pending.bindings.iter().map(|binding| binding.scope.clone()));
                reply.output_scopes.extend(
                    Self::precise_admission_cleanup_bindings(state)
                        .filter(|binding| binding.execution.stream_id == pending.input.resources.timeline.stream_id)
                        .map(|binding| binding.scope.clone()),
                );
            }
            let failed = Self::precise_failed_attempt_members(&failure, &pending.input.resources.target_ids);
            let refresh_settings =
                matches!(failure, PreciseCommitError::StaleExecution) && !pending.input.output_settings_current(state);
            if !cancelled
                && scheduled
                && !matches!(failure, PreciseCommitError::CleanupUnproven(_))
                && pending.input.retry_full_start(state, &failure)
            {
                pending.spawn_effect(None, None);
                state.precise_playback_admission = Some(pending);
                return None;
            }
            if !cancelled
                && (refresh_settings || (scheduled && !pending.input.use_full_start_window && !failed.is_empty()))
                && !matches!(failure, PreciseCommitError::CleanupUnproven(_))
                && pending.input.resources.remaining().is_ok()
                && Self::precise_admission_input_is_current(state, &pending.input)
            {
                pending.excluded.extend(failed);
                pending.excluded.extend(Self::precise_cleanup_conflicts_for_seek(
                    state,
                    &pending.input.resources.target_ids,
                    Some(&pending.input.resources.seek_outputs),
                ));
                let before = pending.input.resources.target_ids.len();
                pending
                    .input
                    .resources
                    .target_ids
                    .retain(|id| !pending.excluded.contains(id));
                if !pending.input.resources.target_ids.is_empty()
                    && (refresh_settings || pending.input.resources.target_ids.len() < before)
                {
                    pending.input.use_full_start_window = scheduled && !refresh_settings;
                    pending.input.renew_timeline(state);
                    pending.spawn_effect(None, None);
                    state.precise_playback_admission = Some(pending);
                    return None;
                }
            }
            let cleanup_proven = !matches!(failure, PreciseCommitError::CleanupUnproven(_));
            let cleanup_error = (!cleanup_proven).then(|| failure.clone());
            let error = if cancelled {
                PreciseCommitError::PlaybackCancelled(lianyin_share::structs::invoke::PlaybackActionCancelled)
            } else {
                outward_failure.unwrap_or(failure)
            };
            if let Some(id) = pending.supply_replacement {
                let result = cleanup_error.unwrap_or(error);
                Self::finish_supply_output_admission(state, id, Err(result), cancelled).await;
                Self::wake_precise_cleanup_reassessment(state);
                return pending.topology_update.take();
            }
            if !cancelled {
                let settled = cleanup_proven
                    && pending.input.recovery_deadline.is_some()
                    && Self::settle_file_recovery_attempt(state, &error);
                if !settled {
                    Self::freeze_precise_execution(state);
                    state.playback_state = PlaybackState::Error;
                    if cleanup_proven && matches!(error, PreciseCommitError::NoReadyParticipants) {
                        state.zone_audio_hub.set_sync_failure(Some(
                            lianyin_share::structs::player_state::PreciseSyncFailure::NoReadyParticipants,
                        ));
                    }
                }
            } else {
                // The producer gate stayed closed. A later explicit Play can
                // retry; Pause and Stop retain the accepted terminal intent.
                state.playback_state = if state.source_preparation.pending_seek_quiet.is_some() {
                    PlaybackState::Pausing
                } else if Self::selected_track_is_waiting(state) {
                    PlaybackState::Buffering
                } else if state.playback_intent == PlaybackState::Playing && pending.successor.is_none() {
                    PlaybackState::Error
                } else {
                    state.playback_intent
                };
                state.sync_state = if state.playback_state == PlaybackState::Error {
                    // Reuse the existing explicit-retry path, which checks
                    // conflicts for current targets before rebuilding source.
                    ZoneSyncState::Frozen
                } else {
                    ZoneSyncState::Disabled
                };
                if state.playback_intent == PlaybackState::Stopped {
                    Self::set_position_snapshot(state, 0);
                }
                if matches!(state.playback_state, PlaybackState::Paused | PlaybackState::Stopped) {
                    let music = state
                        .current_index
                        .and_then(|index| Self::active_music_id_at(state, index));
                    Self::save_playback_state(state, music).await;
                }
            }
            if state.playback_state != PlaybackState::Playing {
                Self::clear_deferred_member_preparations(state);
            }
            for mut reply in std::mem::take(&mut pending.superseded_queue_deletions) {
                reply
                    .output_scopes
                    .extend(pending.bindings.iter().map(|binding| binding.scope.clone()));
                reply.output_scopes.extend(
                    Self::precise_admission_cleanup_bindings(state)
                        .filter(|binding| binding.execution.stream_id == pending.input.resources.timeline.stream_id)
                        .map(|binding| binding.scope.clone()),
                );
                Self::settle_queue_deletion(state, reply, Some(error.clone()));
            }
            if let Some(reply) = pending.reply.take() {
                reply.send_with_state(Some(state), Err(error));
            }
            Self::wake_precise_cleanup_reassessment(state);
            Self::emit_zone_sync_snapshot(state).await;
            Self::emit_player_state_snapshot(state, None).await;
            if let Some(successor) = pending.successor.take() {
                // Preserve a newer explicit operation's priority. The queued
                // notification carries no saved intent and rechecks live facts.
                if let Some(update) = pending.topology_update.take() {
                    let _ = state.myself.cast(update);
                }
                Some(successor)
            } else {
                pending.topology_update.take()
            }
        })
    }
}
