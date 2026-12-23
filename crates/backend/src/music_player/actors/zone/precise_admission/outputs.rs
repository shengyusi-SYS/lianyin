//! Exact output resources and bounded effects, independent of group admission policy.
use super::*;
use futures_util::stream::{FuturesUnordered, StreamExt};
use std::sync::atomic::AtomicBool;

#[derive(Clone)]
pub(in crate::music_player::actors::zone) enum BackgroundSupply {
    Pcm {
        sender: tokio::sync::broadcast::Sender<SyncPcmChunk>,
        prefix: Option<super::super::broadcast_producer::BroadcastPrefixHandle>,
    },
    File {
        source: Arc<super::super::precise_source::PreparedFileSupply>,
        track: crate::music_player::types::TrackInfo,
        position_ms: u64,
        overlays: crate::music_player::sync::file_overlay::FileOverlayBus,
    },
}

impl BackgroundSupply {
    pub(in crate::music_player::actors::zone) fn record_binding(
        &self,
        binding: &mut PreciseOutputBinding,
        execution_id: uuid::Uuid,
        source_id: uuid::Uuid,
        transport: &lianyin_share::structs::transport_profile::TransportProfileMetadata,
        mapping: &PreciseExecutionMapping,
    ) {
        use crate::music_player::quality::{self, QualityEvent};
        use lianyin_share::structs::{player_state::ZoneTransportPreference, transport_profile::TransportProfile};
        let (actual_supply, file_source) = match self {
            Self::File { source, .. } => (ZoneTransportPreference::Raw, Some((&source.source).into())),
            Self::Pcm { .. } if transport.profile == TransportProfile::Opus => (ZoneTransportPreference::Opus, None),
            Self::Pcm { .. } => (ZoneTransportPreference::Pcm, None),
        };
        binding.observation = Some(quality::retain(QualityEvent::OutputBound {
            execution_id,
            binding: binding.scope.clone(),
            stream: binding.execution,
            source_id,
            actual_supply,
            file_source,
            transport: transport.clone(),
            mapping: mapping.clone(),
        }));
    }
    pub(in crate::music_player::actors::zone) fn current(
        state: &ZoneState,
        position_ms: u64,
    ) -> Result<Self, PreciseCommitError> {
        if let Some(source) = &state.source_preparation.file {
            let track = state.current_track.clone().ok_or(PreciseCommitError::MissingProducer)?;
            Ok(Self::File {
                source: Arc::clone(source),
                track,
                position_ms,
                overlays: state
                    .audio_inputs
                    .file_overlays
                    .clone()
                    .ok_or(PreciseCommitError::MissingProducer)?,
            })
        } else {
            state
                .audio_broadcaster
                .clone()
                .map(|sender| Self::Pcm {
                    sender,
                    prefix: state.audio_inputs.producer_prefix.clone(),
                })
                .ok_or(PreciseCommitError::MissingProducer)
        }
    }

    pub(in crate::music_player::actors::zone) fn is_current(&self, state: &ZoneState) -> bool {
        match self {
            Self::File { source, .. } => state
                .source_preparation
                .file
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(source, current)),
            Self::Pcm { sender, .. } => state
                .audio_broadcaster
                .as_ref()
                .is_some_and(|current| current.same_channel(sender)),
        }
    }

    pub(in crate::music_player::actors::zone) fn at_current_position(
        state: &ZoneState,
        mapping: &PreciseExecutionMapping,
    ) -> Result<Self, PreciseCommitError> {
        let now = crate::music_player::sync::monotonic_clock::monotonic_usec();
        let position = mapping
            .position_ms(now.max(mapping.timeline_origin_zone_us), state.position.total_ms)
            .unwrap_or(mapping.track_origin_position_ms);
        Self::current(state, position)
    }

    pub(in crate::music_player::actors::zone) async fn prepare_role(
        &self,
        device: &ActorRef<LocalDeviceMessage>,
        reservation: &crate::music_player::types::PreciseOutputReservation,
        metadata: &lianyin_share::structs::transport_profile::TransportProfileMetadata,
        cancellation: Option<&CancellationToken>,
        prepare_audio: bool,
        reuse_output_from: Option<uuid::Uuid>,
    ) -> Result<PreciseTransportRole, crate::music_player::types::PreciseAttachError> {
        Ok(match self {
            Self::Pcm { sender, .. } => PreciseTransportRole::ZoneBroadcastConsumer {
                broadcast_sender: sender.clone(),
                defer_start: prepare_audio,
            },
            Self::File {
                source,
                track,
                position_ms,
                overlays,
            } => {
                let input = crate::music_player::types::FileSupplyInput {
                    source: source.source.clone(),
                    track_id: track.id,
                    position_ms: *position_ms,
                };
                let binding = reservation.output_scope();
                let prepared = if binding.is_local() {
                    crate::music_player::actors::local_device::OutputFile::prepare_for(
                        device,
                        binding,
                        reservation.execution(),
                        input.clone(),
                        metadata,
                        reuse_output_from,
                        source.take_local(input.position_ms),
                    )
                    .await?
                } else {
                    None
                };
                PreciseTransportRole::File {
                    input,
                    clock: crate::music_player::types::FileSupplyClock::Zone,
                    overlays: Some(overlays.clone()),
                    prepared,
                    admission_cancel: cancellation.cloned(),
                    defer_start: true,
                }
            }
        })
    }
}

#[derive(Clone)]
pub(in crate::music_player::actors::zone) struct PreciseOutputContext {
    pub(in crate::music_player::actors::zone) zone_id: ZoneId,
    pub(in crate::music_player::actors::zone) lifetime: crate::music_player::types::ZoneLifetimeId,
    pub(in crate::music_player::actors::zone) initial_gains: HashMap<DeviceId, f32>,
    pub(in crate::music_player::actors::zone) seek_outputs: super::super::seek_output::SeekOutputs,
    pub(in crate::music_player::actors::zone) latency_limit: Option<std::num::NonZeroU32>,
    pub(in crate::music_player::actors::zone) timeline: ZonePlaybackTimeline,
    pub(in crate::music_player::actors::zone) supply: BackgroundSupply,
    pub(in crate::music_player::actors::zone) manager: ActorRef<DeviceManagerMessage>,
    pub(in crate::music_player::actors::zone) zone: ActorRef<ZoneMessage>,
    pub(in crate::music_player::actors::zone) target_ids: Vec<DeviceId>,
    pub(in crate::music_player::actors::zone) epochs: HashMap<DeviceId, u64>,
    pub(in crate::music_player::actors::zone) delays: HashMap<DeviceId, PreciseDeviceDelayUs>,
    pub(in crate::music_player::actors::zone) queue_depth_ms: i64,
    pub(in crate::music_player::actors::zone) deadline_ms: u64,
    pub(in crate::music_player::actors::zone) clock: Arc<dyn PreciseLifecycleClock>,
    pub(in crate::music_player::actors::zone) cancelled: CancellationToken,
}

#[derive(Clone)]
pub(in crate::music_player::actors::zone) struct ReservedTarget {
    pub(in crate::music_player::actors::zone) receipt: crate::music_player::types::PreciseAttachReceipt,
    pub(in crate::music_player::actors::zone) unconfirmed_remote_preparation: bool,
    pub(in crate::music_player::actors::zone) recovery_observed: bool,
    session_retired: bool,
    pub(in crate::music_player::actors::zone) id: DeviceId,
    pub(in crate::music_player::actors::zone) epoch: u64,
    pub(in crate::music_player::actors::zone) identity: RuntimeBindingIdentity,
    pub(in crate::music_player::actors::zone) actor: ActorRef<LocalDeviceMessage>,
    pub(in crate::music_player::actors::zone) reservation: PreciseOutputReservation,
}

/// Before Attach this owns only reservations. After Attach it owns the actual
/// prepared outputs until commit or proven clear. Moving it transfers ownership.
pub(in crate::music_player::actors::zone) struct PreciseAdmissionOutputs {
    pub(in crate::music_player::actors::zone) context: PreciseOutputContext,
    pub(in crate::music_player::actors::zone) targets: Vec<ReservedTarget>,
    skipped: Vec<ReservedTarget>,
    pub(in crate::music_player::actors::zone) attach_started: bool,
    schedule_sent: AtomicBool,
    pub(in crate::music_player::actors::zone) transferred: bool,
    pub(in crate::music_player::actors::zone) original_failure: Option<PreciseCommitError>,
    pub(in crate::music_player::actors::zone) decoded_fallback:
        Option<super::super::precise_source::PreparedPreciseSource>,
    // Attempt identities, not additional cleanup owners. Clear may remove all
    // targets before the Zone consumes the need for a successor session.
    pub(in crate::music_player::actors::zone) retired_sessions: Vec<PreciseOutputBinding>,
}

impl Drop for PreciseAdmissionOutputs {
    fn drop(&mut self) {
        let mut targets = std::mem::take(&mut self.skipped);
        if !self.transferred {
            targets.append(&mut self.targets);
        }
        if targets.is_empty() {
            return;
        }
        let manager = self.context.manager.clone();
        if !self.attach_started {
            for target in targets {
                let _ = manager.cast(DeviceManagerMessage::ReleasePreciseOutputReservation {
                    reservation: target.reservation,
                    reply: None,
                });
            }
            return;
        }
        let timeline = self.context.timeline.clone();
        // An undelivered result (including Zone exit) retains the exact Actors
        // through cleanup. A timeout never releases an unproven reservation;
        // the renderer/session and route owner retain its actual resource.
        tokio::spawn(async move {
            let scopes = targets
                .iter()
                .map(|t| {
                    (
                        t.id.clone(),
                        t.epoch,
                        t.actor.clone(),
                        t.reservation.output_scope().session_id(),
                    )
                })
                .collect::<Vec<_>>();
            let unproven = Zone::clear_precise_scope(&timeline, &scopes).await;
            for target in targets {
                if !unproven.contains(&target.id) {
                    let _ = manager.cast(DeviceManagerMessage::ReleasePreciseOutputReservation {
                        reservation: target.reservation,
                        reply: None,
                    });
                }
            }
            if !unproven.is_empty() {
                tracing::warn!(
                    ?unproven,
                    "undelivered Precise preparation leaves exact renderer/route cleanup owners"
                );
            }
        });
    }
}

// Before the reply is consumed, the manager may already own a reservation
// whose token has not reached PreciseAdmissionOutputs. Keep that exact attempt
// accountable even when cancellation drops the awaiting future.
struct PendingReservationAcquire {
    manager: ActorRef<DeviceManagerMessage>,
    output_scope: RendererOutputScope,
    identity: RuntimeBindingIdentity,
    execution: StreamExecutionTuple,
    armed: bool,
}

impl Drop for PendingReservationAcquire {
    fn drop(&mut self) {
        if self.armed {
            // Same-manager mailbox ordering places reconciliation after Acquire.
            // No Attach can have started for an attempt still owned by this guard.
            let _ = self
                .manager
                .cast(DeviceManagerMessage::ReconcilePreciseOutputReservationAttempt {
                    output_scope: self.output_scope.clone(),
                    runtime_binding_identity: self.identity.clone(),
                    execution: self.execution,
                    reply: None,
                });
        }
    }
}

impl PreciseOutputContext {
    pub(in crate::music_player::actors::zone) fn remaining(&self) -> Result<std::time::Duration, PreciseCommitError> {
        if self.cancelled.is_cancelled() {
            return Err(PreciseCommitError::StaleExecution);
        }
        Zone::remaining_precise_commit_budget(self.deadline_ms).ok_or_else(|| self.schedule_failure())
    }

    pub(in crate::music_player::actors::zone) fn schedule_failure(&self) -> PreciseCommitError {
        // An exhausted attempt budget is not evidence against an arbitrary
        // member. Empty attribution prevents member-level reselection.
        PreciseCommitError::CommitIncomplete(Vec::new())
    }

    async fn targets(
        &self,
        ids: &[DeviceId],
        revalidation_stage: Option<PreciseCommitStage>,
        excluded: &mut HashSet<DeviceId>,
    ) -> Result<Vec<(DeviceId, u64, RuntimeBindingIdentity, ActorRef<LocalDeviceMessage>)>, PreciseCommitError> {
        let eligibility = tokio::time::timeout(self.remaining()?, async {
            call!(self.manager, |reply| {
                DeviceManagerMessage::GetDeviceEligibility {
                    zone_id: self.zone_id.clone(),
                    device_ids: ids.to_vec(),

                    reply,
                }
            })
        })
        .await
        .map_err(|_| PreciseCommitError::NoReadyParticipants)?
        .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
        let requested: HashSet<_> = ids.iter().cloned().collect();
        let returned: HashSet<_> = eligibility.iter().map(|e| e.device_id.clone()).collect();
        if requested != returned || eligibility.len() != returned.len() {
            return Err(PreciseCommitError::NoReadyParticipants);
        }
        let mut targets = Vec::new();
        for member in eligibility {
            let binding = member
                .runtime_binding_identity
                .zip(self.epochs.get(&member.device_id).copied());
            if member.eligible
                && let Some((identity, epoch)) = binding
            {
                let actor = tokio::time::timeout(self.remaining()?, async {
                    call!(self.manager, |reply| DeviceManagerMessage::GetLocalDevice {
                        device_id: member.device_id.clone(),
                        reply
                    })
                })
                .await
                .map_err(|_| PreciseCommitError::NoReadyParticipants)?
                .map_err(|_| PreciseCommitError::NoReadyParticipants)?;
                if let Some(actor) = actor {
                    targets.push((member.device_id, epoch, identity, actor));
                    continue;
                }
            }
            // A configured member can wait for a binding while other outputs
            // start. Once selected, losing that binding invalidates the attempt.
            if let Some(stage) = revalidation_stage {
                return Err(PreciseCommitError::CommitIncomplete(vec![PrecisePrepareFailure {
                    device_id: member.device_id,
                    stage,
                    admission_reason: Some(member.exclusion_reason.unwrap_or(ExclusionReason::Unavailable)),
                    output_route_reason: None,
                }]));
            }
            excluded.insert(member.device_id);
        }
        Ok(targets)
    }

    pub(in crate::music_player::actors::zone) async fn reserve(self) -> PreciseAdmissionReservation {
        let mut excluded = HashSet::new();
        let outputs = async {
            let selected = self.targets(&self.target_ids, None, &mut excluded).await?;
            let mut outputs = PreciseAdmissionOutputs {
                context: self,
                targets: Vec::new(),
                skipped: Vec::new(),
                attach_started: false,
                schedule_sent: AtomicBool::new(false),
                transferred: false,
                original_failure: None,
                decoded_fallback: None,
                retired_sessions: Vec::new(),
            };
            let mut failures = Vec::new();
            for (id, epoch, identity, actor) in selected {
                if Zone::precise_participant_format_admission(&id, &outputs.context.timeline.transport_metadata)
                    .is_err()
                {
                    excluded.insert(id);
                    continue;
                }
                let execution = StreamExecutionTuple::new(
                    outputs.context.timeline.stream_id,
                    outputs.context.timeline.generation,
                    epoch,
                );
                let output_scope = Zone::precise_output_scope_for(
                    &outputs.context.zone_id,
                    outputs.context.lifetime,
                    &id,
                    &identity,
                    execution,
                );
                let remaining = outputs.context.remaining()?;
                let mut pending = PendingReservationAcquire {
                    manager: outputs.context.manager.clone(),
                    output_scope: output_scope.clone(),
                    identity: identity.clone(),
                    execution,
                    armed: true,
                };
                let reservation = tokio::time::timeout(remaining, async {
                    call!(outputs.context.manager, |reply| {
                        DeviceManagerMessage::AcquirePreciseOutputReservation {
                            output_scope: output_scope.clone(),
                            runtime_binding_identity: identity.clone(),
                            execution,
                            reply,
                        }
                    })
                })
                .await;
                match reservation {
                    Ok(Ok(Ok(reservation))) => {
                        outputs.targets.push(ReservedTarget {
                            unconfirmed_remote_preparation: false,
                            recovery_observed: false,
                            session_retired: false,
                            receipt: Default::default(),
                            id,
                            epoch,
                            identity,
                            actor,
                            reservation,
                        });
                        pending.armed = false;
                    }
                    Ok(Ok(Err(reason))) => {
                        pending.armed = false;
                        failures.push(PrecisePrepareFailure {
                            device_id: id,
                            stage: PreciseCommitStage::Attach,
                            admission_reason: Some(reason),
                            output_route_reason: None,
                        });
                    }
                    _ => {
                        return Err(PreciseCommitError::CommitIncomplete(vec![PrecisePrepareFailure {
                            device_id: id,
                            stage: PreciseCommitStage::Attach,
                            admission_reason: Some(ExclusionReason::LeaseExpired),
                            output_route_reason: None,
                        }]));
                    }
                }
            }
            if outputs.targets.is_empty() {
                return Err(if failures.is_empty() {
                    PreciseCommitError::NoReadyParticipants
                } else {
                    PreciseCommitError::CommitIncomplete(failures)
                });
            }
            // Freeze owner configuration for admitted outputs before any Attach.
            outputs.context.remaining()?;
            let remote_delays = Zone::remote_device_delays(
                &outputs.context.manager,
                &outputs.pending_ids(),
                outputs.context.deadline_ms,
            )
            .await?;
            outputs.context.remaining()?;
            outputs.context.delays.extend(remote_delays);
            // Unsupported targets were never acquired. Healthy admitted targets can
            // continue, exactly as in the original format-admission behavior.
            Ok(outputs)
        }
        .await;
        PreciseAdmissionReservation { excluded, outputs }
    }
}
impl PreciseAdmissionOutputs {
    pub(in crate::music_player::actors::zone) fn original_failure(&self) -> Option<&PreciseCommitError> {
        self.original_failure.as_ref()
    }
    pub(in crate::music_player::actors::zone) fn was_transferred(&self) -> bool {
        self.transferred
    }
    pub(in crate::music_player::actors::zone) fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }
    pub(in crate::music_player::actors::zone) fn pending_ids(&self) -> Vec<DeviceId> {
        self.targets.iter().map(|t| t.id.clone()).collect()
    }
    pub(in crate::music_player::actors::zone) fn bindings(&self) -> impl Iterator<Item = PreciseOutputBinding> + '_ {
        self.targets.iter().map(|target| PreciseOutputBinding {
            observation: None,
            device_format: target.receipt.device_format.clone(),
            facts: target.receipt.facts.clone(),
            defers_start: target.receipt.defers_start(),
            actor: target.actor.clone(),
            scope: target.reservation.output_scope().clone(),
            execution: target.reservation.execution(),
        })
    }

    pub(in crate::music_player::actors::zone) fn consume_output_termination(
        &mut self,
        fact: &PreciseOutputTermination,
    ) -> bool {
        if self.transferred {
            return false;
        }
        let manager = &self.context.manager;
        let mut retain_live = |target: &ReservedTarget| {
            let terminated = target.actor.get_id() == fact.actor_id
                && fact
                    .scope
                    .as_ref()
                    .is_none_or(|scope| target.reservation.output_scope() == scope);
            if terminated {
                let _ = manager.cast(DeviceManagerMessage::ReleasePreciseOutputReservation {
                    reservation: target.reservation.clone(),
                    reply: None,
                });
            }
            !terminated
        };
        self.skipped.retain(&mut retain_live);
        let count = self.targets.len();
        self.targets.retain(retain_live);
        count != self.targets.len()
    }

    pub(super) fn schedule_sent(&self) -> bool {
        self.schedule_sent.load(Ordering::Relaxed)
    }

    pub(super) fn has_skipped(&self) -> bool {
        !self.skipped.is_empty()
    }

    pub(super) fn skip_failed(&mut self, error: &PreciseCommitError) -> Result<(), PreciseCommitError> {
        let PreciseCommitError::CommitIncomplete(failures) = error else {
            return Err(error.clone());
        };
        let ids: HashSet<_> = failures.iter().map(|failure| &failure.device_id).collect();
        if ids.is_empty() || self.targets.iter().all(|target| ids.contains(&target.id)) {
            return Err(error.clone());
        }
        let before = self.targets.len();
        self.skipped
            .extend(self.targets.extract_if(.., |target| ids.contains(&target.id)));
        if before == self.targets.len() {
            Err(error.clone())
        } else {
            Ok(())
        }
    }

    pub(super) fn reject_invalidated(&self, ids: &HashSet<DeviceId>) -> Result<(), PreciseCommitError> {
        let failures: Vec<_> = self
            .targets
            .iter()
            .filter(|target| ids.contains(&target.id))
            .map(|target| PrecisePrepareFailure {
                device_id: target.id.clone(),
                stage: PreciseCommitStage::ScheduleCommit,
                admission_reason: Some(ExclusionReason::Unavailable),
                output_route_reason: None,
            })
            .collect();
        if failures.is_empty() {
            Ok(())
        } else {
            Err(PreciseCommitError::CommitIncomplete(failures))
        }
    }

    pub(super) fn observe_recovered_outputs(&mut self, bindings: &[PreciseOutputBinding]) {
        for target in &mut self.skipped {
            if bindings.iter().any(|binding| {
                binding.scope == *target.reservation.output_scope() && binding.actor.get_id() == target.actor.get_id()
            }) {
                target.recovery_observed = true;
            }
        }
    }

    pub(super) fn take_skipped(&mut self) -> Option<Self> {
        let skipped = std::mem::take(&mut self.skipped);
        if skipped.is_empty() {
            return None;
        }
        let mut pending = self.with_targets(skipped);
        pending
            .retired_sessions
            .extend(self.retired_sessions.extract_if(.., |binding| {
                pending
                    .targets
                    .iter()
                    .any(|target| target.reservation.output_scope() == &binding.scope)
            }));
        Some(pending)
    }

    fn with_targets(&self, targets: Vec<ReservedTarget>) -> Self {
        Self {
            context: self.context.clone(),
            targets,
            skipped: Vec::new(),
            attach_started: self.attach_started,
            schedule_sent: AtomicBool::new(false),
            transferred: false,
            original_failure: self.original_failure.clone(),
            decoded_fallback: None,
            retired_sessions: Vec::new(),
        }
    }

    pub(super) async fn clear_selected(&mut self, ids: &[DeviceId]) -> Vec<DeviceId> {
        for target in self.targets.iter_mut().filter(|target| ids.contains(&target.id)) {
            target.unconfirmed_remote_preparation = false;
        }
        let scopes = self
            .targets
            .iter()
            .filter(|t| ids.contains(&t.id))
            .map(|t| {
                (
                    t.id.clone(),
                    t.epoch,
                    t.actor.clone(),
                    t.reservation.output_scope().session_id(),
                )
            })
            .collect::<Vec<_>>();
        let unproven = Zone::clear_precise_scope(&self.context.timeline, &scopes).await;
        let mut retained = Vec::new();
        for target in self.targets.drain(..) {
            if ids.contains(&target.id) && !unproven.contains(&target.id) {
                let _ = self
                    .context
                    .manager
                    .cast(DeviceManagerMessage::ReleasePreciseOutputReservation {
                        reservation: target.reservation.clone(),
                        reply: None,
                    });
            } else {
                retained.push(target);
            }
        }
        self.targets = retained;
        unproven
    }

    pub(in crate::music_player::actors::zone) async fn clear_all(&mut self) {
        let ids = self.pending_ids();
        if self.attach_started {
            self.clear_selected(&ids).await;
        } else {
            for target in self.targets.drain(..) {
                let _ = self
                    .context
                    .manager
                    .cast(DeviceManagerMessage::ReleasePreciseOutputReservation {
                        reservation: target.reservation.clone(),
                        reply: None,
                    });
            }
        }
    }

    pub(in crate::music_player::actors::zone) fn take_unconfirmed_remote_preparations(&mut self) -> Vec<Self> {
        let targets: Vec<_> = self
            .targets
            .extract_if(.., |target| target.unconfirmed_remote_preparation)
            .collect();
        targets
            .into_iter()
            .map(|target| self.with_targets(vec![target]))
            .collect()
    }

    pub(in crate::music_player::actors::zone) async fn revalidate_targets(
        &self,
        stage: PreciseCommitStage,
    ) -> Result<(), PreciseCommitError> {
        self.context.remaining()?;
        let ids = self.pending_ids();
        let current = self.context.targets(&ids, Some(stage), &mut HashSet::new()).await?;
        let failures = self
            .targets
            .iter()
            .filter(|target| {
                !current.iter().any(|(id, epoch, identity, actor)| {
                    id == &target.id
                        && epoch == &target.epoch
                        && identity == &target.identity
                        && actor.get_id() == target.actor.get_id()
                })
            })
            .map(|target| PrecisePrepareFailure {
                device_id: target.id.clone(),
                stage,
                admission_reason: Some(ExclusionReason::Unavailable),
                output_route_reason: None,
            })
            .collect::<Vec<_>>();
        if !failures.is_empty() {
            return Err(PreciseCommitError::CommitIncomplete(failures));
        }
        let current_delays =
            Zone::remote_device_delays(&self.context.manager, &self.pending_ids(), self.context.deadline_ms).await?;
        self.context.remaining()?;
        if current_delays
            .iter()
            .any(|(id, delay)| self.context.delays.get(id) != Some(delay))
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        Ok(())
    }

    pub(in crate::music_player::actors::zone) async fn revalidate_reservations(
        &self,
        stage: PreciseCommitStage,
    ) -> Result<(), PreciseCommitError> {
        let remaining = self.context.remaining()?;
        let results = join_all(self.targets.iter().map(|target| async move {
            let result = tokio::time::timeout(remaining, async {
                call!(self.context.manager, |reply| {
                    DeviceManagerMessage::ValidatePreciseOutputReservation {
                        reservation: target.reservation.clone(),
                        reply,
                    }
                })
            })
            .await;
            (target, result)
        }))
        .await;
        // Cancellation and exhausted global budget are not member failures.
        self.context.remaining()?;
        let failures = results
            .iter()
            .filter_map(|(target, result)| {
                if let Ok(Ok(Err(reason))) = result {
                    Some(PrecisePrepareFailure {
                        device_id: target.id.clone(),
                        stage,
                        admission_reason: Some(*reason),
                        output_route_reason: None,
                    })
                } else {
                    None
                }
            })
            .collect::<Vec<_>>();
        if !failures.is_empty() {
            return Err(PreciseCommitError::CommitIncomplete(failures));
        }
        if results.iter().any(|(_, result)| !matches!(result, Ok(Ok(Ok(()))))) {
            return Err(self.context.schedule_failure());
        }
        Ok(())
    }

    pub(in crate::music_player::actors::zone) async fn attach(
        &mut self,
        prepare_audio: bool,
    ) -> Result<(), PreciseCommitError> {
        self.context.remaining()?;
        self.attach_started = true;
        let [target] = self.targets.as_mut_slice() else {
            return Err(PreciseCommitError::NoReadyParticipants);
        };
        let result = self.context.attach_target(target, prepare_audio).await;
        if target.session_retired {
            self.retired_sessions.extend(self.bindings().collect::<Vec<_>>());
        }
        result
    }

    /// Selection races complete output preparations, not Attach acknowledgements.
    /// Unselected bindings stay owned here until Zone hands them to member admission.
    pub(super) async fn prepare_start(
        &mut self,
        selection_deadline: impl Fn(u64, u64) -> u64,
    ) -> Result<PreparedOutputBatch, PreciseCommitError> {
        self.context.remaining()?;
        self.attach_started = true;
        let context = &self.context;
        let stage_audio = matches!(context.supply, BackgroundSupply::Pcm { prefix: Some(_), .. });
        let mut preparing: FuturesUnordered<_> = self
            .targets
            .iter_mut()
            .map(|target| async move {
                let result = async {
                    context.attach_target(target, stage_audio).await?;
                    context.prepare_audio_prefix(target).await
                }
                .await;
                (target.id.clone(), target.receipt.control_round_trip_us, result)
            })
            .collect();

        let mut ready = HashSet::new();
        let mut failures = Vec::new();
        let mut first_ready_ms = None;
        let mut staged_audio_us: Option<u128> = None;
        let mut round_trip_ms = 0;
        let mut cutoff_ms = context.deadline_ms;
        while !preparing.is_empty() {
            let wait = std::time::Duration::from_millis(cutoff_ms.saturating_sub(Zone::monotonic_ms()));
            let next = tokio::select! {
                biased;
                _ = context.cancelled.cancelled() => return Err(PreciseCommitError::StaleExecution),
                next = preparing.next() => next,
                _ = tokio::time::sleep(wait) => break,
            };
            let Some((id, round_trip_us, result)) = next else {
                break;
            };
            match result {
                Ok(staged) => {
                    ready.insert(id);
                    if let Some(staged) = staged {
                        staged_audio_us = Some(staged_audio_us.map_or(staged, |prior| prior.min(staged)));
                    }
                    round_trip_ms = round_trip_ms.max(round_trip_us.map_or(0, |us| u64::from(us).div_ceil(1000)));
                    let first = *first_ready_ms.get_or_insert_with(Zone::monotonic_ms);
                    cutoff_ms = selection_deadline(first, round_trip_ms).min(context.deadline_ms);
                }
                Err(PreciseCommitError::CommitIncomplete(member_failures)) => {
                    failures.extend(member_failures);
                }
                Err(error) => return Err(error),
            }
        }
        drop(preparing);

        self.retired_sessions.extend(
            self.bindings()
                .zip(&self.targets)
                .filter_map(|(binding, target)| target.session_retired.then_some(binding))
                .collect::<Vec<_>>(),
        );
        let Some(first_ready_ms) = first_ready_ms else {
            return Err(if failures.is_empty() {
                PreciseCommitError::NoReadyParticipants
            } else {
                PreciseCommitError::CommitIncomplete(failures)
            });
        };
        self.skipped.extend(self.targets.extract_if(.., |target| {
            if ready.contains(&target.id) {
                return false;
            }
            // A selection cutoff is independent of device availability. Ask
            // the member path to continue this output against the live cursor.
            target.recovery_observed = !failures.iter().any(|failure| failure.device_id == target.id);
            true
        }));
        Ok(PreparedOutputBatch {
            first_ready_ms,
            staged_audio_us,
            round_trip_ms,
        })
    }

    /// After the first send, the same set and mapping are used for all replies.
    /// Zone owns the deadline/currentness check and the eventual commit.
    pub(in crate::music_player::actors::zone) async fn confirm_schedule(
        &self,
        execution_id: uuid::Uuid,
        revision: u64,
        mapping: &PreciseExecutionMapping,
        joining: bool,
        invalidated: Option<&Mutex<HashSet<DeviceId>>>,
        current: impl Fn() -> Result<(), PreciseCommitError>,
    ) -> Result<Vec<(DeviceId, ExecutionLivenessAck, PreciseLifecycleInstant)>, PreciseCommitError> {
        let still_current = || {
            current()?;
            if let Some(invalidated) = invalidated {
                self.reject_invalidated(&invalidated.lock())?;
            }
            Ok(())
        };
        let started = {
            // Serialize the first send with exact invalidations from Zone.
            // Only mailbox sends run here. Replies are awaited outside the lock.
            let invalidated = invalidated.map(Mutex::lock);
            current()?;
            if let Some(invalidated) = &invalidated {
                self.reject_invalidated(invalidated)?;
            }
            self.send_schedule(execution_id, revision, mapping)?
        };
        let (remaining, requests) = started;
        let unconfirmed: Vec<_> = join_all(requests.into_iter().map(|(id, reply)| async move {
            let confirmed = match reply {
                Some(reply) => matches!(tokio::time::timeout(remaining, reply).await, Ok(Ok(Ok(())))),
                None => false,
            };
            (!confirmed).then(|| PrecisePrepareFailure {
                device_id: id.clone(),
                stage: PreciseCommitStage::ScheduleCommit,
                admission_reason: None,
                output_route_reason: None,
            })
        }))
        .await
        .into_iter()
        .flatten()
        .collect();
        still_current()?;
        if !unconfirmed.is_empty() {
            return Err(PreciseCommitError::CommitIncomplete(unconfirmed));
        }
        self.revalidate_targets(PreciseCommitStage::ScheduleCommit).await?;
        self.revalidate_reservations(PreciseCommitStage::ScheduleCommit).await?;
        still_current()?;
        let acknowledgements = self.renew(execution_id, revision, joining).await;
        still_current()?;
        let acknowledgements = acknowledgements?;
        self.revalidate_targets(PreciseCommitStage::ScheduleCommit).await?;
        self.revalidate_reservations(PreciseCommitStage::ScheduleCommit).await?;
        still_current()?;
        Ok(acknowledgements)
    }

    fn send_schedule<'a>(
        &'a self,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        mapping: &PreciseExecutionMapping,
    ) -> Result<(std::time::Duration, Vec<(&'a DeviceId, Option<ScheduleReply>)>), PreciseCommitError> {
        let remaining = self.context.remaining()?;
        let requests = self
            .targets
            .iter()
            .map(|target| {
                let input = &self.context;
                let send = || {
                    if !target.receipt.defers_start() {
                        let &volume = input.initial_gains.get(&target.id)?;
                        target
                            .actor
                            .cast(LocalDeviceMessage::SetVolume {
                                session_id: target.reservation.output_scope().session_id(),
                                volume,
                                execution: Some(target.reservation.execution()),
                            })
                            .ok()?;
                    }
                    let (reply, receipt) = tokio::sync::oneshot::channel();
                    target
                        .actor
                        .cast(LocalDeviceMessage::ScheduleStart {
                            session_id: target.reservation.output_scope().session_id(),
                            stream_id: input.timeline.stream_id,
                            generation: input.timeline.generation,
                            participant_epoch: target.epoch,
                            execution_id,
                            authority_revision,
                            mapping: mapping.clone(),
                            reply: reply.into(),
                        })
                        .ok()?;
                    self.schedule_sent.store(true, Ordering::Relaxed);
                    Some(receipt)
                };
                (&target.id, send())
            })
            .collect();
        Ok((remaining, requests))
    }

    pub(in crate::music_player::actors::zone) async fn renew(
        &self,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        joining_running_stream: bool,
    ) -> Result<Vec<(DeviceId, ExecutionLivenessAck, PreciseLifecycleInstant)>, PreciseCommitError> {
        let acknowledgements = join_all(self.targets.iter().map(|target| async {
            let scope = ExecutionLivenessScope {
                stream_id: self.context.timeline.stream_id,
                generation: self.context.timeline.generation,
                participant_epoch: target.epoch,
                execution_id,
                authority_revision,
            };
            let ack = tokio::time::timeout(std::time::Duration::from_millis(500), async {
                call!(target.actor, |reply| {
                    LocalDeviceMessage::RenewExecutionLiveness {
                        session_id: target.reservation.output_scope().session_id(),
                        scope,
                        output_budget: Some(
                            if self.context.latency_limit.is_some()
                                || joining_running_stream
                                || !super::super::device::is_local_device(&target.id)
                            {
                                lianyin_share::structs::request::OutputPlaybackBudget::Hold
                            } else {
                                lianyin_share::structs::request::OutputPlaybackBudget::Automatic
                            },
                        ),
                        reply,
                    }
                })
            })
            .await;
            // Lease expiry uses receipt time at the effect, not delayed mailbox consumption.
            let received_at = self.context.clock.now();
            let ack = match ack {
                Ok(Ok(RenewZoneExecutionLivenessResponse::Accepted(ack)))
                    if ack.stream_id == scope.stream_id
                        && ack.generation == scope.generation
                        && ack.participant_epoch == scope.participant_epoch
                        && ack.execution_id == scope.execution_id
                        && ack.authority_revision == scope.authority_revision
                        && (self.context.latency_limit.is_none()
                            || ack.latency.is_some_and(|feedback| feedback.muted)) =>
                {
                    Some(ack)
                }
                _ => None,
            };
            (target.id.clone(), ack, received_at)
        }))
        .await;
        if acknowledgements.iter().any(|(_, ack, _)| ack.is_none()) {
            return Err(PreciseCommitError::CommitIncomplete(
                acknowledgements
                    .iter()
                    .filter(|(_, ack, _)| ack.is_none())
                    .map(|(id, _, _)| PrecisePrepareFailure {
                        device_id: id.clone(),
                        stage: PreciseCommitStage::ScheduleCommit,
                        admission_reason: None,
                        output_route_reason: None,
                    })
                    .collect(),
            ));
        }
        Ok(acknowledgements
            .into_iter()
            .map(|(id, ack, at)| (id, ack.expect("all ACKs validated"), at))
            .collect())
    }
}

type ScheduleReply = tokio::sync::oneshot::Receiver<anyhow::Result<()>>;

impl PreciseOutputContext {
    async fn attach_target(&self, target: &mut ReservedTarget, prepare_audio: bool) -> Result<(), PreciseCommitError> {
        use crate::music_player::types::PreciseAttachError;
        let result = match self.remaining() {
            Ok(remaining) => tokio::time::timeout(remaining, async {
                let source_preparation = std::time::Instant::now();
                let offer = self.seek_outputs.get(&target.id);
                let reuse_output_from =
                    offer.and_then(|offer| offer.execution_for(&target.actor, target.reservation.output_scope()));
                let transport_role = tokio::select! {
                    biased;
                    _ = self.cancelled.cancelled() => {
                        return Err(crate::music_player::types::PreciseAttachError::LeaseExpired);
                    }
                    prepared = self.supply.prepare_role(
                        &target.actor,
                        &target.reservation,
                        &self.timeline.transport_metadata,
                        Some(&self.cancelled),
                        prepare_audio,
                        reuse_output_from,
                    ) => prepared?,
                };
                let remaining = self
                    .remaining()
                    .map_err(|_| crate::music_player::types::PreciseAttachError::LeaseExpired)?;
                if !super::super::device::is_local_device(&target.id) {
                    target
                        .actor
                        .cast(LocalDeviceMessage::SetZoneRef {
                            session_id: SessionId::remote_proxy_ignored(),
                            zone_ref: self.zone.clone(),
                        })
                        .map_err(|_| crate::music_player::types::PreciseAttachError::LeaseExpired)?;
                }
                let attach_started = std::time::Instant::now();
                // A dropped wait can still leave a preparation on the receiver.
                target.unconfirmed_remote_preparation = !target.reservation.output_scope().is_local();
                let mut receipt = target
                    .actor
                    .call(
                        |reply| LocalDeviceMessage::AttachZoneStream {
                            session_id: target.reservation.output_scope().session_id(),
                            output_scope: target.reservation.output_scope().clone(),
                            stream_id: self.timeline.stream_id,
                            generation: self.timeline.generation,
                            participant_epoch: target.epoch,
                            runtime_binding_identity: target.identity.clone(),
                            reservation_manager: self.manager.clone(),
                            output_reservation: target.reservation.clone(),
                            transport_role,
                            transport_metadata: self.timeline.transport_metadata.clone(),
                            device_delay: self.delays[&target.id],
                            target_queue_depth_ms: self.queue_depth_ms,
                            reuse_output_from,
                            reply,
                        },
                        Some(remaining),
                    )
                    .await
                    .map_err(|_| {
                        tracing::debug!(reason = "actor_call_failed", "Precise Attach attempt did not return");
                        crate::music_player::types::PreciseAttachError::LeaseExpired
                    })?
                    .success_or(crate::music_player::types::PreciseAttachError::LeaseExpired)??;
                if target.reservation.output_scope().is_local() {
                    receipt.control_round_trip_us = u32::try_from(attach_started.elapsed().as_micros()).ok();
                }
                if let Some(offer) = offer
                    && reuse_output_from.is_some()
                {
                    tracing::debug!(
                        event = "precise_seek_output_prepared",
                        stream_id = %self.timeline.stream_id,
                        source_role_us = attach_started.duration_since(source_preparation).as_micros() as u64,
                        attachment_us = attach_started.elapsed().as_micros() as u64,
                        control_round_trip_us = ?receipt.control_round_trip_us,
                        "Seek output is ready for scheduling"
                    );
                    offer.claim_finished();
                }
                Ok(receipt)
            })
            .await
            .inspect_err(|_| tracing::debug!(reason = "prepare_timeout", "Precise Attach attempt did not return"))
            .unwrap_or(Err(crate::music_player::types::PreciseAttachError::LeaseExpired)),
            Err(_) => {
                tracing::debug!(
                    reason = "prepare_budget_exhausted",
                    "Precise Attach attempt did not start"
                );
                Err(crate::music_player::types::PreciseAttachError::LeaseExpired)
            }
        };
        match result {
            Ok(receipt) => {
                target.unconfirmed_remote_preparation = false;
                target.receipt = receipt;
                Ok(())
            }
            Err(error) => {
                target.session_retired = error == PreciseAttachError::SessionRetired;
                target.unconfirmed_remote_preparation &= matches!(
                    error,
                    PreciseAttachError::UnconfirmedRemotePreparation | PreciseAttachError::LeaseExpired
                );
                Err(match error {
                    PreciseAttachError::Source(failure) => PreciseCommitError::SourceFailure(failure),
                    _ => Self::attach_failure(target, Some(error)),
                })
            }
        }
    }

    fn attach_failure(
        target: &ReservedTarget,
        error: Option<crate::music_player::types::PreciseAttachError>,
    ) -> PreciseCommitError {
        PreciseCommitError::CommitIncomplete(vec![PrecisePrepareFailure {
            device_id: target.id.clone(),
            stage: PreciseCommitStage::Attach,
            admission_reason: error.as_ref().map(|error| error.exclusion_reason()),
            output_route_reason: error.as_ref().and_then(|error| error.output_route_reason()),
        }])
    }

    /// Prime one attached output from the same producer prefix used by its peers.
    async fn prepare_audio_prefix(&self, target: &ReservedTarget) -> Result<Option<u128>, PreciseCommitError> {
        use super::super::broadcast_producer::{BroadcastPrefixError, PreparedBroadcastPrefix};
        use crate::music_player::sync::queue_depth::precise_producer_chunk_frames;

        let BackgroundSupply::Pcm {
            prefix: Some(producer), ..
        } = &self.supply
        else {
            return Ok(None);
        };
        if !target.receipt.defers_start() {
            return Ok(None);
        }
        let rate = self
            .timeline
            .transport_metadata
            .sample_rate_hz
            .ok_or(PreciseCommitError::MissingProducer)?;
        let frames = precise_producer_chunk_frames(rate).ok_or(PreciseCommitError::MissingProducer)?;
        let callback_frames = target
            .receipt
            .local_callback()
            .map_or(0, |callback| callback.frames_at_rate(rate));
        let prefix = tokio::select! {
            biased;
            _ = self.cancelled.cancelled() => return Err(PreciseCommitError::StaleExecution),
            prefix = tokio::time::timeout(self.remaining()?, producer.prepare(callback_frames.max(4 * frames))) => {
                match prefix {
                    Ok(Ok(prefix)) => prefix,
                    Ok(Err(BroadcastPrefixError::Empty)) => Arc::new(PreparedBroadcastPrefix {
                        eof: true,
                        ..Default::default()
                    }),
                    Ok(Err(BroadcastPrefixError::Source(failure))) => return Err(PreciseCommitError::SourceFailure(failure)),
                    Ok(Err(BroadcastPrefixError::Cancelled)) => return Err(PreciseCommitError::StaleExecution),
                    _ => return Err(self.schedule_failure()),
                }
            }
        };
        let (chunks, eof, staged_us) =
            prefix
                .staged(!target.reservation.output_scope().is_local())
                .map_err(|error| {
                    tracing::warn!(%error, "prepared audio does not fit the output");
                    Self::attach_failure(target, None)
                })?;
        let staged = target
            .actor
            .call(
                |reply| LocalDeviceMessage::PrepareOutputAudio {
                    session_id: target.reservation.output_scope().session_id(),
                    execution: target.reservation.execution(),
                    chunks: chunks.to_vec(),
                    eof,
                    cancelled: self.cancelled.clone(),
                    reply,
                },
                Some(self.remaining()?),
            )
            .await;
        if !matches!(staged, Ok(ractor::rpc::CallResult::Success(Ok(())))) {
            return Err(Self::attach_failure(target, None));
        }
        Ok((!eof).then_some(staged_us as u128))
    }
}

pub(super) struct PreparedOutputBatch {
    pub(super) first_ready_ms: u64,
    pub(super) staged_audio_us: Option<u128>,
    pub(super) round_trip_ms: u64,
}
