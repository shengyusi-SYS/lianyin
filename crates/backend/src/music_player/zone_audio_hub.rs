mod retention;

use std::collections::{HashMap, HashSet};

use lianyin_share::structs::clock::{Generation, StreamId};
use lianyin_share::structs::player_state::PreciseSyncFailure;
use lianyin_share::structs::request::FileSourceEnd;
use lianyin_share::structs::transport_profile::TransportProfileMetadata;
use uuid::Uuid;

use crate::music_player::sync::lifecycle_clock::{
    PreciseLifecycleClock, PreciseLifecycleInstant, TokioPreciseLifecycleClock,
};
use crate::music_player::types::{
    CommittedPreciseExecution, DeviceId, DeviceLostReason, ExecutionLivenessScope, PreciseCommitError,
    PreciseContinuationPermit, PreciseOperationGrant, PreciseOperationKind, PreciseRecoveryDeadline,
    PreciseTeardownReason, ZoneId, ZoneMessage,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreciseSourceTerminalScope {
    pub execution_id: uuid::Uuid,
    pub track_id: uuid::Uuid,
    pub authority_revision: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PreciseSourceFinish {
    scope: PreciseSourceTerminalScope,
    final_boundary_zone_us: i64,
    failure: Option<lianyin_share::structs::request::PlaybackSourceFailure>,
}

pub(crate) enum PreciseLivenessAckError {
    Stale,
    InvalidFileEnd,
}

struct PreciseTrackTail {
    ends_reported: bool,
    drained: bool,
    unproven: Vec<DeviceId>,
}

pub struct PendingPreciseTeardownOperation {
    pub reason: PreciseTeardownReason,
    pub successor: ZoneMessage,
    pub(crate) continuation_permit: Option<PreciseContinuationPermit>,
}

pub struct PreciseTeardownTransaction {
    presentation: Option<std::sync::Arc<retention::Presentation>>,
    pub teardown_id: uuid::Uuid,
    /// Result identities inherited from exact failed-member cleanup. These identify
    /// in-flight results for owned resources, never a replacement user intent.
    pub inherited_cleanup_ids: HashMap<DeviceId, Uuid>,
    pub execution: CommittedPreciseExecution,
    /// Present while the user operation awaits completion. Failure consumes
    /// this operation, while the same transaction retains unresolved resources.
    pub pending_operation: Option<PendingPreciseTeardownOperation>,
    /// Replies superseded while this same execution is still retiring.
    pub(crate) superseded_queue_deletions: Vec<crate::music_player::types::QueueDeletionReply>,
    /// Availability refreshes deferred while actual outputs retire. This is a
    /// bounded effect input per relevant device, never topology authority.
    pub(crate) deferred_added_devices: std::collections::HashSet<DeviceId>,
    /// Frozen committed roster. Only these participants may contribute a
    /// replacement cursor.
    pub cursor_participants: std::collections::HashSet<DeviceId>,
    /// Frozen cleanup roster. Cleanup-only runtime evidence never contributes
    /// a replacement cursor boundary.
    pub cleanup_participants: std::collections::HashSet<DeviceId>,
    pub pending_participants: std::collections::HashSet<DeviceId>,
    pub participant_scopes: std::collections::HashMap<DeviceId, ExecutionLivenessScope>,
    /// An exact media-only receipt can settle a Seek while device cleanup
    /// stays with the original output. Other successors require full receipts.
    pub(crate) seek_outputs: HashSet<DeviceId>,
    pub boundaries: std::collections::HashMap<DeviceId, i64>,
    pub unproven: std::collections::HashSet<DeviceId>,
    /// Renewals already dispatched when teardown began. Their handler result
    /// must settle before an expiry boundary can be trusted.
    pub settling_renewals: std::collections::HashSet<DeviceId>,
    pub deferred_resolutions:
        std::collections::HashMap<DeviceId, (Option<lianyin_share::structs::request::PreciseTeardownAck>, Option<i64>)>,
}

impl PreciseTeardownTransaction {
    pub(crate) fn retirement_fragment(&self) -> Self {
        Self {
            teardown_id: self.teardown_id,
            presentation: self.presentation.clone(),
            execution: CommittedPreciseExecution {
                execution_id: self.execution.execution_id,
                stream_id: self.execution.stream_id,
                generation: self.execution.generation,
                authority_revision: self.execution.authority_revision,
                participants: Vec::new(),
                mapping: self.execution.mapping.clone(),
                continuation_proof: None,
            },
            pending_operation: None,
            superseded_queue_deletions: Vec::new(),
            inherited_cleanup_ids: Default::default(),
            deferred_added_devices: Default::default(),
            cursor_participants: Default::default(),
            cleanup_participants: HashSet::new(),
            pending_participants: HashSet::new(),
            participant_scopes: Default::default(),
            seek_outputs: HashSet::new(),
            boundaries: Default::default(),
            unproven: Default::default(),
            settling_renewals: Default::default(),
            deferred_resolutions: Default::default(),
        }
    }

    pub(crate) fn defer_topology(&mut self, removed: &[(DeviceId, DeviceLostReason)], added: &[DeviceId]) {
        for (device_id, _) in removed {
            self.deferred_added_devices.remove(device_id);
        }
        self.deferred_added_devices.extend(added.iter().cloned());
    }

    pub(crate) fn resolve_participant(
        &mut self,
        teardown_id: uuid::Uuid,
        device_id: DeviceId,
        ack: Option<lianyin_share::structs::request::PreciseTeardownAck>,
        conservative_boundary_zone_us: Option<i64>,
        has_conservative_liveness: bool,
    ) -> Option<bool> {
        if (self.teardown_id != teardown_id && self.inherited_cleanup_ids.get(&device_id) != Some(&teardown_id))
            || !self.pending_participants.contains(&device_id)
        {
            return None;
        }
        if let Some(ack) = ack.as_ref() {
            let expected_scope = self.participant_scopes.get(&device_id)?;
            if !expected_scope.matches_teardown_ack(ack)
                || !(ack.confirms_full_release()
                    || self.seek_outputs.contains(&device_id) && ack.confirms_media_retirement())
            {
                return None;
            }
            self.observe_playback(&ack.rendered_media);
        }
        if self.settling_renewals.contains(&device_id) {
            match self.deferred_resolutions.entry(device_id) {
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert((ack, conservative_boundary_zone_us));
                }
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    // A validated terminal ACK cannot be erased by a later rejection,
                    // expiry sample, or duplicate response for the same owned resource.
                    if entry.get().0.is_none() {
                        entry.insert((ack, conservative_boundary_zone_us));
                    }
                }
            }
            return None;
        }
        let media_retired = ack.as_ref().is_some_and(|ack| ack.confirms_media_retirement());
        let release_proven = ack.is_some();
        let boundary = ack
            .and_then(|ack| ack.boundary_zone_us)
            .or(conservative_boundary_zone_us);
        if let Some(boundary) = boundary {
            if self.cursor_participants.contains(&device_id) {
                self.boundaries.insert(device_id.clone(), boundary);
            }
            self.unproven.remove(&device_id);
        } else if release_proven {
            self.unproven.remove(&device_id);
        } else if !has_conservative_liveness {
            self.unproven.insert(device_id);
            // An operation may fail now, but this owned resource and any
            // inherited result identity remain until release is proven.
            return Some(false);
        } else {
            return None;
        }
        self.pending_participants.remove(&device_id);
        self.inherited_cleanup_ids.remove(&device_id);
        if !media_retired {
            self.seek_outputs.remove(&device_id);
        }
        Some(self.pending_participants.is_empty())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProvenFencedParticipant {
    pub scope: ExecutionLivenessScope,
    /// Exact termination can be known without a final presentation sample.
    pub boundary_zone_us: Option<i64>,
    /// Retry only a recoverable source failure after exact output cleanup.
    pub(crate) retry_file: bool,
    reuse_remote_session: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PreciseMemberCleanupCause {
    Failure(crate::music_player::types::PreciseParticipantFailure),
    Remove,
}

impl PreciseMemberCleanupCause {
    fn retry_file(self) -> bool {
        matches!(self, Self::Failure(failure @ crate::music_player::types::PreciseParticipantFailure::Source(_))
            if failure.recoverable())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingFailedParticipantCleanup {
    cleanup_id: uuid::Uuid,
    scope: ExecutionLivenessScope,
    cause: PreciseMemberCleanupCause,
    request_in_flight: bool,
    deferred_ack: Option<lianyin_share::structs::request::PreciseTeardownAck>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ResolvedFailedParticipantCleanup {
    pub scope: ExecutionLivenessScope,
    pub boundary_zone_us: Option<i64>,
    pub(crate) cause: PreciseMemberCleanupCause,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreciseParticipantLivenessFact {
    pub file_end: Option<lianyin_share::structs::request::FileSourceEnd>,
    pub scope: ExecutionLivenessScope,
    pub boundary_zone_us: i64,
    pub expires_at: PreciseLifecycleInstant,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZonePlaybackTimeline {
    pub stream_id: StreamId,
    pub generation: Generation,
    pub transport_metadata: TransportProfileMetadata,
    pub started_at_monotonic_ms: u64,
}

/// Renewable facts of the original outputs, moved out of the current Hub.
#[derive(Default)]
pub(crate) struct PreciseRetirementLiveness {
    pub(crate) facts: HashMap<DeviceId, PreciseParticipantLivenessFact>,
    pub(crate) renew_in_flight: HashSet<DeviceId>,
    pub(crate) renew_request_ids: HashMap<DeviceId, uuid::Uuid>,
    pub(crate) renew_unproven: HashSet<DeviceId>,
}

pub struct ZoneAudioHub {
    pub(crate) last_quality_control: Option<super::quality::ControlState>,
    current_timeline: Option<ZonePlaybackTimeline>,
    last_timeline: Option<ZonePlaybackTimeline>,
    last_generation: Generation,
    // Identity allocator only: failed candidates consume epochs without rollback.
    member_epoch_high_watermark: u64,
    committed_execution: Option<CommittedPreciseExecution>,
    presentation: Option<std::sync::Arc<retention::Presentation>>,
    last_decision: Option<retention::Decision>,
    sync_failure: Option<PreciseSyncFailure>,
    liveness_handle: Option<tokio::task::JoinHandle<()>>,
    producer_origin_zone_us: std::sync::Arc<std::sync::atomic::AtomicI64>,
    participant_liveness: std::collections::HashMap<DeviceId, PreciseParticipantLivenessFact>,
    cleanup_only_liveness: std::collections::HashMap<DeviceId, PreciseParticipantLivenessFact>,
    renew_in_flight: std::collections::HashSet<DeviceId>,
    renew_request_ids: HashMap<DeviceId, uuid::Uuid>,
    renew_unproven: std::collections::HashSet<DeviceId>,
    // Active-playback retry budget, never a proof of remote execution/release.
    renew_recovery_deadlines: HashMap<DeviceId, PreciseLifecycleInstant>,
    // Recovery classification belongs to the current fence, not the whole execution.
    fenced_participants: HashMap<DeviceId, bool>,
    pending_failed_participant_cleanups: std::collections::HashMap<DeviceId, PendingFailedParticipantCleanup>,
    proven_fenced_participants: std::collections::HashMap<DeviceId, ProvenFencedParticipant>,
    lifecycle_clock: std::sync::Arc<dyn PreciseLifecycleClock>,
    teardown_transaction: Option<PreciseTeardownTransaction>,
    pending_continuation_permit: Option<PreciseContinuationPermit>,
    producer_terminal_scope: std::sync::Arc<std::sync::OnceLock<PreciseSourceTerminalScope>>,
    file_track: Option<uuid::Uuid>,
    source_finish: Option<PreciseSourceFinish>,
    auto_next_consumed: bool,
    recovery_deadline: Option<PreciseRecoveryDeadline>,
}

impl Default for ZoneAudioHub {
    fn default() -> Self {
        Self {
            last_quality_control: None,
            current_timeline: None,
            last_timeline: None,
            last_generation: 0,
            member_epoch_high_watermark: 0,
            committed_execution: None,
            presentation: None,
            last_decision: None,
            sync_failure: None,
            liveness_handle: None,
            producer_origin_zone_us: std::sync::Arc::new(std::sync::atomic::AtomicI64::new(-1)),
            participant_liveness: std::collections::HashMap::new(),
            cleanup_only_liveness: std::collections::HashMap::new(),
            renew_in_flight: std::collections::HashSet::new(),
            renew_request_ids: HashMap::new(),
            renew_unproven: std::collections::HashSet::new(),
            renew_recovery_deadlines: HashMap::new(),
            fenced_participants: HashMap::new(),
            pending_failed_participant_cleanups: std::collections::HashMap::new(),
            proven_fenced_participants: std::collections::HashMap::new(),
            lifecycle_clock: std::sync::Arc::new(TokioPreciseLifecycleClock::default()),
            teardown_transaction: None,
            pending_continuation_permit: None,
            producer_terminal_scope: Default::default(),
            file_track: None,
            source_finish: None,
            auto_next_consumed: false,
            recovery_deadline: None,
        }
    }
}

impl ZoneAudioHub {
    pub fn begin_teardown_transaction(
        &mut self,
        reason: PreciseTeardownReason,
        pending_successor: ZoneMessage,
        continuation_permit: Option<PreciseContinuationPermit>,
        owned_output_ids: impl IntoIterator<Item = DeviceId>,
    ) -> Option<uuid::Uuid> {
        if self.teardown_transaction.is_some() {
            return None;
        }
        let execution = self.committed_execution.take()?;
        self.reset_terminal_metadata();
        let teardown_id = uuid::Uuid::now_v7();
        let mut cleanup_participants = execution
            .participants
            .iter()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        // The Hub owns scope facts; Zone contributes only actual acquired outputs.
        // Projection membership and epochs alone cannot create cleanup identity.
        cleanup_participants.extend(owned_output_ids);
        cleanup_participants.extend(self.participant_liveness.keys().cloned());
        cleanup_participants.extend(self.pending_failed_participant_cleanups.keys().cloned());
        cleanup_participants.extend(self.cleanup_only_liveness.keys().cloned());
        let mut participant_scopes = self
            .participant_liveness
            .iter()
            .map(|(id, fact)| (id.clone(), fact.scope))
            .collect::<HashMap<_, _>>();
        participant_scopes.extend(
            self.cleanup_only_liveness
                .iter()
                .map(|(id, fact)| (id.clone(), fact.scope)),
        );
        participant_scopes.extend(self.pending_failed_participant_scopes());
        participant_scopes.extend(
            self.proven_fenced_participants
                .iter()
                .filter(|(id, _)| cleanup_participants.contains(*id))
                .map(|(id, proof)| (id.clone(), proof.scope)),
        );
        let proven_participants = self
            .proven_fenced_participants
            .iter()
            .filter(|(id, proof)| participant_scopes.get(*id) == Some(&proof.scope))
            .map(|(id, _)| id.clone())
            .collect::<std::collections::HashSet<_>>();

        // Freeze position obligations once, before teardown effects. Previously
        // isolated outputs retain cleanup ownership but cannot constrain a healthy
        // survivor's cursor, regardless of whether their release arrived already.
        // With no healthy survivor retain the last-output retirement contract.
        let has_healthy = execution
            .participants
            .iter()
            .any(|id| !self.fenced_participants.contains_key(id));
        let cursor_participants = execution
            .participants
            .iter()
            .filter(|id| !has_healthy || !self.fenced_participants.contains_key(*id))
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let boundaries = self
            .proven_fenced_participants
            .iter()
            .filter(|(id, proof)| {
                cursor_participants.contains(*id)
                    && proven_participants.contains(*id)
                    && proof.scope.execution_id == execution.execution_id
                    && proof.scope.authority_revision == execution.authority_revision
                    && proof.scope.stream_id == execution.stream_id
                    && proof.scope.generation == execution.generation
            })
            .filter_map(|(id, proof)| proof.boundary_zone_us.map(|boundary| (id.clone(), boundary)))
            .collect::<HashMap<_, _>>();
        let pending_participants = cleanup_participants
            .difference(&proven_participants)
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let unproven = pending_participants
            .iter()
            .filter(|id| !participant_scopes.contains_key(*id))
            .cloned()
            .collect();
        let inherited_cleanup_ids = self
            .pending_failed_participant_cleanups
            .iter()
            .filter_map(|(device_id, pending)| {
                (participant_scopes.get(device_id) == Some(&pending.scope)
                    && pending.scope.execution_id == execution.execution_id
                    && pending.scope.authority_revision == execution.authority_revision
                    && pending.scope.stream_id == execution.stream_id
                    && pending.scope.generation == execution.generation)
                    .then_some((device_id.clone(), pending.cleanup_id))
            })
            .collect::<std::collections::HashMap<_, _>>();
        let deferred_resolutions = self
            .pending_failed_participant_cleanups
            .iter()
            .filter(|(device_id, _)| inherited_cleanup_ids.contains_key(*device_id))
            .filter_map(|(device_id, pending)| {
                pending
                    .deferred_ack
                    .clone()
                    .map(|ack| (device_id.clone(), (Some(ack), None)))
            })
            .collect();
        self.pending_failed_participant_cleanups
            .retain(|device_id, _| !inherited_cleanup_ids.contains_key(device_id));
        self.teardown_transaction = Some(PreciseTeardownTransaction {
            presentation: self.presentation.take(),
            teardown_id,
            inherited_cleanup_ids,
            superseded_queue_deletions: Vec::new(),
            cursor_participants,
            cleanup_participants,
            pending_participants,
            participant_scopes,
            seek_outputs: HashSet::new(),
            execution,
            pending_operation: Some(PendingPreciseTeardownOperation {
                reason,
                successor: pending_successor,
                continuation_permit,
            }),
            deferred_added_devices: Default::default(),
            boundaries,
            unproven,
            settling_renewals: self.renew_in_flight.clone(),
            deferred_resolutions,
        });
        Some(teardown_id)
    }

    pub fn teardown_transaction(&self) -> Option<&PreciseTeardownTransaction> {
        self.teardown_transaction.as_ref()
    }

    pub fn teardown_transaction_mut(&mut self) -> Option<&mut PreciseTeardownTransaction> {
        self.teardown_transaction.as_mut()
    }

    pub fn take_teardown_transaction(&mut self) -> Option<PreciseTeardownTransaction> {
        let transaction = self.teardown_transaction.take();
        if transaction.is_some() {
            self.cleanup_only_liveness.clear();
        }
        transaction
    }

    /// Transfer the exact outputs and lease facts without transferring the command or its cursor.
    pub(crate) fn move_retiring_participants(
        &mut self,
        retired: &mut PreciseTeardownTransaction,
        liveness: &mut PreciseRetirementLiveness,
        isolated: &HashSet<DeviceId>,
    ) {
        let current = self.teardown_transaction.as_mut().expect("original teardown");
        debug_assert_eq!(retired.teardown_id, current.teardown_id);
        for id in isolated {
            debug_assert!(current.pending_participants.contains(id) || current.seek_outputs.contains(id));
            retired.execution.participants.push(id.clone());
            retired.cleanup_participants.insert(id.clone());
            retired.pending_participants.insert(id.clone());
            current.cursor_participants.remove(id);
            current.cleanup_participants.remove(id);
            current.pending_participants.remove(id);
            current.execution.participants.retain(|participant| participant != id);
            current.boundaries.remove(id);
            if !current.seek_outputs.remove(id) {
                current.deferred_added_devices.remove(id);
            }
            if let Some(scope) = current.participant_scopes.remove(id) {
                retired.participant_scopes.insert(id.clone(), scope);
            }
            if let Some(cleanup_id) = current.inherited_cleanup_ids.remove(id) {
                retired.inherited_cleanup_ids.insert(id.clone(), cleanup_id);
            }
            if let Some(resolution) = current.deferred_resolutions.remove(id) {
                retired.deferred_resolutions.insert(id.clone(), resolution);
            }
            if current.unproven.remove(id) {
                retired.unproven.insert(id.clone());
            }
            if current.settling_renewals.remove(id) {
                retired.settling_renewals.insert(id.clone());
            }
            if let Some(fact) = self.participant_liveness.remove(id) {
                liveness.facts.insert(id.clone(), fact);
            }
            if let Some(fact) = self.cleanup_only_liveness.remove(id) {
                liveness.facts.insert(id.clone(), fact);
            }
            if let Some(request_id) = self.renew_request_ids.remove(id) {
                liveness.renew_request_ids.insert(id.clone(), request_id);
            }
            if self.renew_in_flight.remove(id) {
                liveness.renew_in_flight.insert(id.clone());
            }
            self.renew_recovery_deadlines.remove(id);
            if self.renew_unproven.remove(id) {
                liveness.renew_unproven.insert(id.clone());
            }
            self.fenced_participants.remove(id);
            self.proven_fenced_participants.remove(id);
            // begin_teardown_transaction transferred member cleanup identity and
            // any deferred ACK to the transaction, before this split.
            debug_assert!(!self.pending_failed_participant_cleanups.contains_key(id));
        }
    }

    pub(crate) fn take_replacement_continuation(
        &mut self,
        zone_id: &ZoneId,
    ) -> Result<PreciseContinuationPermit, PreciseCommitError> {
        let execution = self
            .committed_execution
            .as_mut()
            .ok_or(PreciseCommitError::StaleExecution)?;
        let proof = execution
            .continuation_proof
            .take()
            .ok_or(PreciseCommitError::StaleExecution)?;
        proof.consume_for_teardown(zone_id, execution)
    }

    pub(crate) fn install_pending_continuation(&mut self, permit: Option<PreciseContinuationPermit>) {
        self.pending_continuation_permit = permit;
    }

    pub(crate) fn has_pending_continuation(&self) -> bool {
        self.pending_continuation_permit.is_some()
    }

    pub(crate) fn file_recovery_grant(&self, zone_id: &ZoneId) -> Result<PreciseOperationGrant, PreciseCommitError> {
        let deadline = self
            .recovery_deadline
            .filter(|d| self.lifecycle_clock.now() < d.expires_at)
            .ok_or(PreciseCommitError::StaleExecution)?;
        self.pending_continuation_permit
            .as_ref()
            .ok_or(PreciseCommitError::StaleExecution)?
            .recovery_grant(zone_id, deadline)
    }

    pub(crate) fn take_internal_replacement_grant(
        &mut self,
        zone_id: &ZoneId,
        operation: PreciseOperationKind,
    ) -> Result<PreciseOperationGrant, PreciseCommitError> {
        self.pending_continuation_permit
            .take()
            .ok_or(PreciseCommitError::StaleExecution)?
            .authorize_internal_replacement(zone_id, operation)
    }

    pub fn set_lifecycle_clock(&mut self, lifecycle_clock: std::sync::Arc<dyn PreciseLifecycleClock>) {
        self.lifecycle_clock = lifecycle_clock;
    }

    pub fn lifecycle_clock(&self) -> std::sync::Arc<dyn PreciseLifecycleClock> {
        std::sync::Arc::clone(&self.lifecycle_clock)
    }
    pub fn record_liveness_ack(
        &mut self,
        device_id: DeviceId,
        ack: lianyin_share::structs::request::ExecutionLivenessAck,
        accepted_at: PreciseLifecycleInstant,
    ) -> bool {
        self.record_liveness_sample(device_id, ack, accepted_at).is_ok()
    }

    pub(crate) fn record_liveness_sample(
        &mut self,
        device_id: DeviceId,
        ack: lianyin_share::structs::request::ExecutionLivenessAck,
        accepted_at: PreciseLifecycleInstant,
    ) -> Result<(), PreciseLivenessAckError> {
        if !self.liveness_ack_matches_current_scope(&device_id, &ack) {
            return Err(PreciseLivenessAckError::Stale);
        }
        let scope = ExecutionLivenessScope {
            stream_id: ack.stream_id,
            generation: ack.generation,
            participant_epoch: ack.participant_epoch,
            execution_id: ack.execution_id,
            authority_revision: ack.authority_revision,
        };
        let previous = self
            .participant_liveness
            .get(&device_id)
            .filter(|fact| fact.scope == scope);
        let retained_end = previous.and_then(|fact| fact.file_end);
        let file_end = ack.file_end.or(retained_end);
        let invalid_file_end = self.committed_execution.as_ref().is_some_and(|execution| {
            ack.file_end
                .zip(retained_end)
                .is_some_and(|(reported, retained)| reported != retained)
                || file_end.is_some_and(|end| Self::file_end_boundary(execution, self.file_track, end).is_none())
        });
        let boundary_zone_us = previous.map_or(ack.boundary_zone_us, |fact| {
            fact.boundary_zone_us.max(ack.boundary_zone_us)
        });
        self.observe_playback(&ack.rendered_media);
        self.member_epoch_high_watermark = self.member_epoch_high_watermark.max(scope.participant_epoch);
        self.participant_liveness.insert(
            device_id,
            PreciseParticipantLivenessFact {
                scope,
                // The accepted lease still belongs to this output. An invalid
                // EOF cannot authorize completion before its cleanup is handled.
                file_end: if invalid_file_end { None } else { file_end },
                boundary_zone_us,
                expires_at: accepted_at.saturating_add(std::time::Duration::from_millis(
                    crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
                )),
            },
        );
        if invalid_file_end {
            Err(PreciseLivenessAckError::InvalidFileEnd)
        } else {
            Ok(())
        }
    }

    pub(crate) fn allocate_member_admission_epoch(&mut self, minimum: u64) -> Result<u64, PreciseCommitError> {
        if self.committed_execution.is_none() || self.teardown_transaction.is_some() {
            return Err(PreciseCommitError::StaleExecution);
        }
        let known = self
            .participant_liveness
            .values()
            .map(|fact| fact.scope.participant_epoch)
            .chain(
                self.cleanup_only_liveness
                    .values()
                    .map(|fact| fact.scope.participant_epoch),
            )
            .chain(
                self.proven_fenced_participants
                    .values()
                    .map(|fact| fact.scope.participant_epoch),
            )
            .chain(
                self.pending_failed_participant_cleanups
                    .values()
                    .map(|fact| fact.scope.participant_epoch),
            )
            .max()
            .unwrap_or(0);
        let epoch = self
            .member_epoch_high_watermark
            .max(known)
            .max(minimum)
            .checked_add(1)
            .ok_or(PreciseCommitError::StaleExecution)?;
        self.member_epoch_high_watermark = epoch;
        Ok(epoch)
    }

    pub(crate) fn observe_member_admission_epoch(&mut self, epoch: u64) {
        self.member_epoch_high_watermark = self.member_epoch_high_watermark.max(epoch);
    }

    /// Installs one admitted output without resetting the original execution.
    /// The Zone owns binding/reservation validation; this owner validates all
    /// execution and old-scope facts before mutating any of its indices.
    pub(crate) fn commit_member_admission(
        &mut self,
        device_id: DeviceId,
        scope: ExecutionLivenessScope,
        track_id: Uuid,
        mapping: &crate::music_player::types::PreciseExecutionMapping,
        expected_old_scope: Option<ExecutionLivenessScope>,
        ack: lianyin_share::structs::request::ExecutionLivenessAck,
        received_at: PreciseLifecycleInstant,
    ) -> bool {
        let Some(execution) = self.committed_execution.as_ref() else {
            return false;
        };
        let expires_at = received_at.saturating_add(std::time::Duration::from_millis(
            crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
        ));
        let terminal = PreciseSourceTerminalScope {
            execution_id: scope.execution_id,
            authority_revision: scope.authority_revision,
            track_id,
        };
        if self.teardown_transaction.is_some()
            || self.sync_failure.is_some()
            || self.pending_continuation_permit.is_some()
            || self.source_terminal_recorded(terminal)
            || execution.execution_id != scope.execution_id
            || execution.authority_revision != scope.authority_revision
            || execution.stream_id != scope.stream_id
            || execution.generation != scope.generation
            || &execution.mapping != mapping
            || ack.execution_id != scope.execution_id
            || ack.authority_revision != scope.authority_revision
            || ack.stream_id != scope.stream_id
            || ack.generation != scope.generation
            || ack.participant_epoch != scope.participant_epoch
            || self.lifecycle_clock.now() >= expires_at
            || self.pending_failed_participant_cleanups.contains_key(&device_id)
            || self.participant_liveness.contains_key(&device_id)
        {
            return false;
        }
        match self.proven_fenced_participants.get(&device_id) {
            Some(proof) => {
                if expected_old_scope != Some(proof.scope)
                    || proof.scope.execution_id != scope.execution_id
                    || proof.scope.authority_revision != scope.authority_revision
                    || proof.scope.stream_id != scope.stream_id
                    || proof.scope.generation != scope.generation
                    || proof.scope.participant_epoch >= scope.participant_epoch
                {
                    return false;
                }
            }
            None => {
                // A fully retired member needs no second proof; any remaining
                // roster/fence/cleanup fact still owns a resource and blocks reuse.
                if expected_old_scope.is_some()
                    || execution.participants.contains(&device_id)
                    || self.fenced_participants.contains_key(&device_id)
                    || self.cleanup_only_liveness.contains_key(&device_id)
                {
                    return false;
                }
            }
        }
        if self
            .cleanup_only_liveness
            .get(&device_id)
            .is_some_and(|fact| Some(fact.scope) != expected_old_scope)
        {
            return false;
        }
        self.fenced_participants.remove(&device_id);
        self.proven_fenced_participants.remove(&device_id);
        self.cleanup_only_liveness.remove(&device_id);
        self.renew_in_flight.remove(&device_id);
        self.renew_request_ids.remove(&device_id);
        self.renew_unproven.remove(&device_id);
        self.renew_recovery_deadlines.remove(&device_id);
        let execution = self
            .committed_execution
            .as_mut()
            .expect("validated committed execution");
        if !execution.participants.contains(&device_id) {
            execution.participants.push(device_id.clone());
        }
        self.observe_playback(&ack.rendered_media);
        self.member_epoch_high_watermark = self.member_epoch_high_watermark.max(scope.participant_epoch);
        self.participant_liveness.insert(
            device_id,
            PreciseParticipantLivenessFact {
                scope,
                file_end: ack.file_end,
                boundary_zone_us: ack.boundary_zone_us,
                expires_at,
            },
        );
        true
    }

    pub fn replace_participant_liveness_ack(
        &mut self,
        device_id: DeviceId,
        expected_old_scope: ExecutionLivenessScope,
        ack: lianyin_share::structs::request::ExecutionLivenessAck,
        accepted_at: PreciseLifecycleInstant,
    ) -> bool {
        let Some(execution) = self.committed_execution.as_ref() else {
            return false;
        };
        if execution.execution_id != ack.execution_id
            || execution.authority_revision != ack.authority_revision
            || execution.stream_id != ack.stream_id
            || execution.generation != ack.generation
            || expected_old_scope.execution_id != execution.execution_id
            || expected_old_scope.authority_revision != execution.authority_revision
            || expected_old_scope.stream_id != execution.stream_id
            || expected_old_scope.generation != execution.generation
            || !execution
                .participants
                .iter()
                .any(|participant| participant == &device_id)
            || ack.participant_epoch <= expected_old_scope.participant_epoch
            || self
                .participant_liveness
                .get(&device_id)
                .is_none_or(|fact| fact.scope != expected_old_scope)
        {
            return false;
        }
        let scope = ExecutionLivenessScope {
            stream_id: ack.stream_id,
            generation: ack.generation,
            participant_epoch: ack.participant_epoch,
            execution_id: ack.execution_id,
            authority_revision: ack.authority_revision,
        };
        let teardown_boundary_zone_us = self
            .participant_liveness
            .get(&device_id)
            .expect("validated replacement liveness fact")
            .boundary_zone_us;
        self.observe_playback(&ack.rendered_media);
        self.member_epoch_high_watermark = self.member_epoch_high_watermark.max(scope.participant_epoch);
        self.participant_liveness.insert(
            device_id,
            PreciseParticipantLivenessFact {
                scope,
                file_end: ack.file_end,
                boundary_zone_us: teardown_boundary_zone_us.max(ack.boundary_zone_us),
                expires_at: accepted_at.saturating_add(std::time::Duration::from_millis(
                    crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
                )),
            },
        );
        true
    }

    /// Records that a replacement candidate was renewed and then proved terminal,
    /// but could not atomically replace the participant's previous liveness fact.
    /// The participant is fenced without disturbing the committed execution or peers.
    pub fn fence_replacement_after_proven_cleanup(
        &mut self,
        device_id: DeviceId,
        ack: &lianyin_share::structs::request::ExecutionLivenessAck,
    ) -> bool {
        let Some(execution) = self.committed_execution.as_ref() else {
            return false;
        };
        if execution.execution_id != ack.execution_id
            || execution.authority_revision != ack.authority_revision
            || execution.stream_id != ack.stream_id
            || execution.generation != ack.generation
            || !execution
                .participants
                .iter()
                .any(|participant| participant == &device_id)
        {
            return false;
        }
        let scope = ExecutionLivenessScope {
            stream_id: ack.stream_id,
            generation: ack.generation,
            participant_epoch: ack.participant_epoch,
            execution_id: ack.execution_id,
            authority_revision: ack.authority_revision,
        };
        self.member_epoch_high_watermark = self.member_epoch_high_watermark.max(scope.participant_epoch);
        self.fence_participant(device_id.clone(), true);
        self.pending_failed_participant_cleanups.remove(&device_id);
        self.participant_liveness.remove(&device_id);
        self.proven_fenced_participants.insert(
            device_id,
            ProvenFencedParticipant {
                scope,
                boundary_zone_us: Some(ack.boundary_zone_us),
                retry_file: false,
                reuse_remote_session: false,
            },
        );
        true
    }

    pub fn liveness_ack_matches_current_scope(
        &self,
        device_id: &str,
        ack: &lianyin_share::structs::request::ExecutionLivenessAck,
    ) -> bool {
        let scope = ExecutionLivenessScope {
            stream_id: ack.stream_id,
            generation: ack.generation,
            participant_epoch: ack.participant_epoch,
            execution_id: ack.execution_id,
            authority_revision: ack.authority_revision,
        };
        self.execution_scope_matches_current(device_id, scope)
    }

    pub(crate) fn execution_scope_matches_current(&self, device_id: &str, scope: ExecutionLivenessScope) -> bool {
        if let Some(transaction) = self.teardown_transaction.as_ref() {
            return transaction.execution.execution_id == scope.execution_id
                && transaction.execution.authority_revision == scope.authority_revision
                && transaction.execution.stream_id == scope.stream_id
                && transaction.execution.generation == scope.generation
                && transaction.participant_scopes.get(device_id) == Some(&scope);
        }
        if let Some(execution) = self.committed_execution.as_ref() {
            return execution.execution_id == scope.execution_id
                && execution.authority_revision == scope.authority_revision
                && execution.stream_id == scope.stream_id
                && execution.generation == scope.generation
                && self
                    .participant_liveness
                    .get(device_id)
                    .is_some_and(|fact| fact.scope == scope);
        }
        // Initial commit records exact participant acknowledgements before
        // publishing the candidate as the committed execution.
        true
    }

    /// Earliest confirmed presentation of the current healthy cursor owners.
    /// Teardown freezes its own obligations; history must survive until that
    /// owner resolves them. With no survivor, keep the last-output history too.
    pub(crate) fn confirmed_presentation_floor(&self) -> Option<i64> {
        if self.teardown_transaction.is_some() {
            return None;
        }
        let execution = self.committed_execution.as_ref()?;
        let mut floor: Option<i64> = None;
        for id in execution
            .participants
            .iter()
            .filter(|id| !self.fenced_participants.contains_key(*id))
        {
            let fact = self.participant_liveness.get(id)?;
            if fact.scope.execution_id != execution.execution_id
                || fact.scope.authority_revision != execution.authority_revision
                || fact.scope.stream_id != execution.stream_id
                || fact.scope.generation != execution.generation
            {
                return None;
            }
            floor = Some(floor.map_or(fact.boundary_zone_us, |boundary| boundary.min(fact.boundary_zone_us)));
        }
        floor
    }

    pub fn participant_liveness(&self, device_id: &str) -> Option<&PreciseParticipantLivenessFact> {
        self.participant_liveness.get(device_id)
    }

    pub fn discard_participant_liveness(&mut self, device_id: &str) {
        self.participant_liveness.remove(device_id);
    }

    pub fn extend_ambiguous_renewal_liveness(
        &mut self,
        device_id: &str,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        settled_at: PreciseLifecycleInstant,
    ) -> Option<PreciseLifecycleInstant> {
        let fact = self.participant_liveness.get_mut(device_id)?;
        if fact.scope.execution_id != execution_id || fact.scope.authority_revision != authority_revision {
            return None;
        }
        let expires_at = settled_at.saturating_add(std::time::Duration::from_millis(
            crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
        ));
        fact.expires_at = expires_at;
        Some(expires_at)
    }

    pub(crate) fn renewal_recovery_deadline(&self, device_id: &str) -> Option<PreciseLifecycleInstant> {
        self.renew_recovery_deadlines.get(device_id).copied()
    }

    pub(crate) fn begin_renewal_recovery(&mut self, device_id: &str) -> Option<PreciseLifecycleInstant> {
        let confirmed_deadline = self.participant_liveness.get(device_id)?.expires_at;
        Some(
            *self
                .renew_recovery_deadlines
                .entry(device_id.to_owned())
                .or_insert(confirmed_deadline),
        )
    }

    pub fn begin_renew(&mut self, device_id: &str) -> bool {
        if !self.renew_in_flight.insert(device_id.to_string()) {
            return false;
        }
        self.renew_request_ids
            .insert(device_id.to_string(), uuid::Uuid::now_v7());
        true
    }

    /// Retained after the reply so an ambiguous settlement wake keeps its identity.
    pub(crate) fn renew_request_id(&self, device_id: &str) -> Option<uuid::Uuid> {
        self.renew_request_ids.get(device_id).copied()
    }

    pub fn finish_renew(&mut self, device_id: &str) -> bool {
        self.renew_in_flight.remove(device_id)
    }

    pub fn renew_is_in_flight(&self, device_id: &str) -> bool {
        self.renew_in_flight.contains(device_id)
    }

    pub fn mark_renew_unproven(&mut self, device_id: DeviceId) {
        self.renew_unproven.insert(device_id);
    }

    pub fn clear_renew_unproven(&mut self, device_id: &str) {
        self.renew_unproven.remove(device_id);
        self.renew_recovery_deadlines.remove(device_id);
    }

    pub fn renew_is_unproven(&self, device_id: &str) -> bool {
        self.renew_unproven.contains(device_id)
    }

    pub fn fence_participant(&mut self, device_id: DeviceId, failure_is_recoverable: bool) -> bool {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.fenced_participants.entry(device_id) {
            entry.insert(failure_is_recoverable);
            true
        } else {
            false
        }
    }

    pub fn begin_failed_participant_cleanup(
        &mut self,
        device_id: DeviceId,
        scope: ExecutionLivenessScope,
        failure: crate::music_player::types::PreciseParticipantFailure,
        failure_is_recoverable: bool,
    ) -> Option<uuid::Uuid> {
        self.begin_member_cleanup(
            device_id,
            scope,
            PreciseMemberCleanupCause::Failure(failure),
            failure_is_recoverable,
        )
    }

    pub(crate) fn begin_member_cleanup(
        &mut self,
        device_id: DeviceId,
        scope: ExecutionLivenessScope,
        cause: PreciseMemberCleanupCause,
        failure_is_recoverable: bool,
    ) -> Option<uuid::Uuid> {
        let execution = self.committed_execution.as_ref()?;
        if self.teardown_transaction.is_some()
            || execution.execution_id != scope.execution_id
            || execution.authority_revision != scope.authority_revision
            || execution.stream_id != scope.stream_id
            || execution.generation != scope.generation
            || !execution.participants.contains(&device_id)
            || self
                .participant_liveness
                .get(&device_id)
                .is_none_or(|fact| fact.scope != scope)
            || self.pending_failed_participant_cleanups.contains_key(&device_id)
            || self.proven_fenced_participants.contains_key(&device_id)
        {
            return None;
        }
        // Explicit membership edits are not failures and cannot poison a
        // surviving participant's later recovery classification.
        let recoverable = match cause {
            PreciseMemberCleanupCause::Failure(_) => failure_is_recoverable,
            PreciseMemberCleanupCause::Remove => true,
        };
        if !self.fence_participant(device_id.clone(), recoverable) {
            return None;
        }
        let cleanup_id = uuid::Uuid::now_v7();
        self.pending_failed_participant_cleanups.insert(
            device_id,
            PendingFailedParticipantCleanup {
                cleanup_id,
                scope,
                cause,
                request_in_flight: false,
                deferred_ack: None,
            },
        );
        Some(cleanup_id)
    }

    pub fn resolve_failed_participant_cleanup(
        &mut self,
        cleanup_id: uuid::Uuid,
        device_id: &str,
        ack: Option<&lianyin_share::structs::request::PreciseTeardownAck>,
        conservative_boundary_zone_us: Option<i64>,
    ) -> Option<Result<ResolvedFailedParticipantCleanup, ()>> {
        let pending = self.pending_failed_participant_cleanups.get(device_id)?.clone();
        if pending.cleanup_id != cleanup_id {
            return None;
        }
        let execution = self.committed_execution.as_ref()?;
        if execution.execution_id != pending.scope.execution_id
            || execution.authority_revision != pending.scope.authority_revision
            || execution.stream_id != pending.scope.stream_id
            || execution.generation != pending.scope.generation
            || !execution
                .participants
                .iter()
                .any(|participant| participant == device_id)
        {
            return None;
        }
        if let Some(ack) = ack
            && (ack.stream_id != pending.scope.stream_id
                || ack.generation != pending.scope.generation
                || ack.participant_epoch != pending.scope.participant_epoch
                || ack.execution_id != pending.scope.execution_id
                || ack.authority_revision != pending.scope.authority_revision
                || !ack.ingress_closed
                || !ack.feeder_stopped
                || !ack.callback_stopped
                || !ack.stream_released
                || !ack.output_slot_released)
        {
            return None;
        }
        if let Some(ack) = ack {
            self.observe_playback(&ack.rendered_media);
        }
        if self.renew_is_in_flight(device_id) {
            // Validate before retaining. Only a terminal ACK needs replay; an
            // expiry is re-sampled from the settled current liveness fact.
            if let Some(ack) = ack {
                self.pending_failed_participant_cleanups
                    .get_mut(device_id)?
                    .deferred_ack = Some(ack.clone());
            }
            return None;
        }
        let boundary_zone_us = ack
            .and_then(|ack| ack.boundary_zone_us)
            .or(conservative_boundary_zone_us);
        if ack.is_none() && boundary_zone_us.is_none() {
            return Some(Err(()));
        }
        self.pending_failed_participant_cleanups.remove(device_id);
        self.proven_fenced_participants.insert(
            device_id.to_string(),
            ProvenFencedParticipant {
                scope: pending.scope,
                boundary_zone_us,
                retry_file: pending.cause.retry_file(),
                reuse_remote_session: ack.is_some()
                    && matches!(
                        pending.cause,
                        PreciseMemberCleanupCause::Failure(
                            crate::music_player::types::PreciseParticipantFailure::PcmStreamFailed
                                | crate::music_player::types::PreciseParticipantFailure::TransportDisconnected
                                | crate::music_player::types::PreciseParticipantFailure::LivenessExpired
                        )
                    ),
            },
        );
        self.participant_liveness.remove(device_id);
        Some(Ok(ResolvedFailedParticipantCleanup {
            scope: pending.scope,
            boundary_zone_us,
            cause: pending.cause,
        }))
    }

    pub fn failed_participant_cleanup_scope(
        &self,
        cleanup_id: Uuid,
        device_id: &str,
    ) -> Option<ExecutionLivenessScope> {
        self.pending_failed_participant_cleanups
            .get(device_id)
            .filter(|pending| pending.cleanup_id == cleanup_id)
            .map(|pending| pending.scope)
    }

    /// Configuration removal can leave an already failed output with its
    /// original cleanup owner. Explicit Remove cleanup is not a failure.
    pub(crate) fn participant_has_failure_cleanup(&self, device_id: &str) -> bool {
        self.pending_failed_participant_cleanups
            .get(device_id)
            .is_some_and(|pending| matches!(pending.cause, PreciseMemberCleanupCause::Failure(_)))
    }

    pub(crate) fn member_cleanup_has_deferred_ack(&self, cleanup_id: Uuid, device_id: &str) -> bool {
        self.pending_failed_participant_cleanups
            .get(device_id)
            .is_some_and(|pending| pending.cleanup_id == cleanup_id && pending.deferred_ack.is_some())
    }

    pub(crate) fn member_cleanup_awaits_result(&self, device_id: &str) -> bool {
        self.pending_failed_participant_cleanups
            .get(device_id)
            .is_some_and(|pending| pending.request_in_flight || pending.deferred_ack.is_some())
    }

    pub(crate) fn can_reuse_remote_session(&self, device_id: &str) -> bool {
        self.proven_fenced_participants
            .get(device_id)
            .is_some_and(|proof| proof.reuse_remote_session)
    }

    pub(crate) fn consume_remote_session_reuse(&mut self, device_id: &str) {
        if let Some(proof) = self.proven_fenced_participants.get_mut(device_id) {
            proof.reuse_remote_session = false;
        }
    }

    pub(crate) fn begin_member_cleanup_request(
        &mut self,
        cleanup_id: Uuid,
        device_id: &str,
        scope: ExecutionLivenessScope,
    ) -> bool {
        let Some(pending) = self.pending_failed_participant_cleanups.get_mut(device_id) else {
            return false;
        };
        if pending.cleanup_id != cleanup_id
            || pending.scope != scope
            || pending.request_in_flight
            || pending.deferred_ack.is_some()
        {
            return false;
        }
        pending.request_in_flight = true;
        true
    }

    pub(crate) fn settle_member_cleanup_request(&mut self, cleanup_id: Uuid, device_id: &str) {
        if let Some(pending) = self.pending_failed_participant_cleanups.get_mut(device_id)
            && pending.cleanup_id == cleanup_id
        {
            pending.request_in_flight = false;
        }
    }

    /// Local scheduling input for whole-execution takeover. The actual owner
    /// and result identities still transfer through the existing transaction.
    pub(crate) fn active_member_cleanup_scopes(&self) -> HashMap<DeviceId, ExecutionLivenessScope> {
        self.pending_failed_participant_cleanups
            .iter()
            .filter(|(_, pending)| pending.request_in_flight || pending.deferred_ack.is_some())
            .map(|(device_id, pending)| (device_id.clone(), pending.scope))
            .collect()
    }

    /// Zone matched an acquired output against local finalization or a current
    /// owner-proven terminal remote relation. This proves termination, never a cursor.
    /// `scope` is the existing Hub-owned identity, not reconstructed metadata.
    pub(crate) fn resolve_output_termination(
        &mut self,
        device_id: &str,
        scope: Option<ExecutionLivenessScope>,
        finalization: Option<crate::music_player::types::PreciseOutputFinalization>,
    ) -> bool {
        let finalization = finalization.filter(|result| Some(result.scope) == scope);
        let final_boundary = finalization.as_ref().and_then(|result| result.boundary_zone_us);
        if let Some(transaction) = self.teardown_transaction.as_mut() {
            if !transaction.cleanup_participants.contains(device_id)
                || transaction.participant_scopes.get(device_id).copied() != scope
            {
                return false;
            }
            if let Some(result) = &finalization {
                transaction.observe_playback(&result.rendered_media);
            }
            if let Some((Some(ack), _)) = transaction.deferred_resolutions.remove(device_id)
                && transaction.cursor_participants.contains(device_id)
                && let Some(boundary_zone_us) = ack.boundary_zone_us
            {
                // Deferred ACKs were validated before being retained. A later
                // local proof must not discard their final sample.
                transaction
                    .boundaries
                    .entry(device_id.to_owned())
                    .or_insert(boundary_zone_us);
            }
            if transaction.cursor_participants.contains(device_id)
                && let Some(boundary) = final_boundary
            {
                transaction.boundaries.insert(device_id.to_owned(), boundary);
            }
            transaction.pending_participants.remove(device_id);
            transaction.inherited_cleanup_ids.remove(device_id);
            transaction.unproven.remove(device_id);
            transaction.settling_renewals.remove(device_id);
        } else if let Some(execution) = self.committed_execution.as_ref() {
            let Some(scope) = scope else { return false };
            if execution.execution_id != scope.execution_id
                || execution.authority_revision != scope.authority_revision
                || execution.stream_id != scope.stream_id
                || execution.generation != scope.generation
                || !execution.participants.iter().any(|id| id == device_id)
            {
                return false;
            }
            if self
                .participant_liveness
                .get(device_id)
                .is_some_and(|fact| fact.scope != scope)
            {
                return false;
            }
            let pending = self.pending_failed_participant_cleanups.get(device_id);
            if pending.is_some_and(|pending| pending.scope != scope)
                || self
                    .proven_fenced_participants
                    .get(device_id)
                    .is_some_and(|proof| proof.scope != scope)
            {
                return false;
            }
            if let Some(result) = &finalization {
                self.observe_playback(&result.rendered_media);
            }
            let boundary_zone_us = final_boundary.or_else(|| {
                pending
                    .and_then(|pending| pending.deferred_ack.as_ref())
                    .and_then(|ack| ack.boundary_zone_us)
                    .or_else(|| {
                        self.proven_fenced_participants
                            .get(device_id)
                            .and_then(|proof| proof.boundary_zone_us)
                    })
            });
            let terminal_failure = finalization
                .and_then(|result| result.failure)
                .map(crate::music_player::types::PreciseParticipantFailure::from);
            let pending_cause = pending.map(|pending| pending.cause);
            let failure = terminal_failure.or_else(|| match pending_cause {
                Some(PreciseMemberCleanupCause::Failure(failure)) => Some(failure),
                _ => None,
            });
            // Absence proves cleanup, not a new failure classification. Keep
            // the original source cause/fence when no terminal cause was sent.
            let recoverable = failure.map_or_else(
                || self.fenced_participants.get(device_id).copied().unwrap_or(true),
                |failure| failure.recoverable(),
            );
            let retry_file = failure
                .map(|failure| PreciseMemberCleanupCause::Failure(failure).retry_file())
                .or_else(|| pending_cause.map(|cause| cause.retry_file()))
                .unwrap_or_else(|| {
                    self.proven_fenced_participants
                        .get(device_id)
                        .is_some_and(|proof| proof.retry_file)
                });
            self.fence_participant(device_id.to_owned(), recoverable);
            self.pending_failed_participant_cleanups.remove(device_id);
            self.proven_fenced_participants.insert(
                device_id.to_owned(),
                ProvenFencedParticipant {
                    scope,
                    boundary_zone_us,
                    retry_file,
                    reuse_remote_session: false,
                },
            );
        }
        // No renewal can keep an owner-proven absent runtime alive. Its late
        // response no longer owns a pending renewal and cannot reinstall a lease.
        self.participant_liveness.remove(device_id);
        self.cleanup_only_liveness.remove(device_id);
        self.renew_in_flight.remove(device_id);
        self.renew_request_ids.remove(device_id);
        self.renew_unproven.remove(device_id);
        self.renew_recovery_deadlines.remove(device_id);
        true
    }

    /// Permanent membership retirement changes the next control's participant
    /// set, not a teardown's already frozen cursor set. Keep the last member for
    /// the existing whole-execution retirement path.
    pub(crate) fn retire_proven_terminal_member(&mut self, device_id: &str) {
        if self.teardown_transaction.is_some()
            || !self.proven_fenced_participants.contains_key(device_id)
            || self.unfenced_participant_count() == 0
        {
            return;
        }
        if let Some(execution) = self.committed_execution.as_mut() {
            execution.participants.retain(|id| id != device_id);
        }
        self.proven_fenced_participants.remove(device_id);
        self.fenced_participants.remove(device_id);
    }

    pub fn take_failed_participant_deferred_ack(
        &mut self,
        device_id: &str,
    ) -> Option<lianyin_share::structs::request::PreciseTeardownAck> {
        self.pending_failed_participant_cleanups
            .get_mut(device_id)?
            .deferred_ack
            .take()
    }

    pub fn has_pending_failed_participant_cleanup(&self) -> bool {
        !self.pending_failed_participant_cleanups.is_empty()
    }

    pub fn pending_failed_participant_scopes(&self) -> HashMap<DeviceId, ExecutionLivenessScope> {
        self.pending_failed_participant_cleanups
            .iter()
            .map(|(device_id, pending)| (device_id.clone(), pending.scope))
            .collect()
    }

    pub fn pending_failed_participant_ids(&self) -> std::collections::HashSet<DeviceId> {
        self.pending_failed_participant_cleanups.keys().cloned().collect()
    }

    pub fn pending_failed_participant_cleanup_id(&self, device_id: &str) -> Option<uuid::Uuid> {
        self.pending_failed_participant_cleanups
            .get(device_id)
            .map(|pending| pending.cleanup_id)
    }

    pub fn fenced_participant_ids(&self) -> std::collections::HashSet<DeviceId> {
        self.fenced_participants.keys().cloned().collect()
    }

    pub fn proven_fenced_participants(&self) -> &std::collections::HashMap<DeviceId, ProvenFencedParticipant> {
        &self.proven_fenced_participants
    }

    /// A failed replacement may disable only the old scope it tried to repair.
    pub(crate) fn clear_file_reader_retry(&mut self, device_id: &str, expected_scope: ExecutionLivenessScope) -> bool {
        let Some(proof) = self
            .proven_fenced_participants
            .get_mut(device_id)
            .filter(|proof| proof.scope == expected_scope)
        else {
            return false;
        };
        proof.retry_file = false;
        true
    }

    pub fn participant_liveness_ids(&self) -> std::collections::HashSet<DeviceId> {
        self.participant_liveness.keys().cloned().collect()
    }

    pub fn cleanup_only_liveness(&self) -> &std::collections::HashMap<DeviceId, PreciseParticipantLivenessFact> {
        &self.cleanup_only_liveness
    }

    pub fn all_fenced_failures_recoverable(&self) -> bool {
        self.fenced_participants.values().all(|recoverable| *recoverable)
    }

    pub fn participant_is_fenced(&self, device_id: &str) -> bool {
        self.fenced_participants.contains_key(device_id)
    }

    pub fn unfenced_participant_count(&self) -> usize {
        self.owned_execution()
            .map(|execution| {
                execution
                    .participants
                    .iter()
                    .filter(|device_id| !self.fenced_participants.contains_key(device_id.as_str()))
                    .count()
            })
            .unwrap_or_default()
    }
    #[cfg(test)]
    pub(crate) fn liveness_test_snapshot(
        &self,
    ) -> (
        Vec<(DeviceId, ExecutionLivenessScope, i64)>,
        Vec<DeviceId>,
        Vec<DeviceId>,
        Vec<DeviceId>,
    ) {
        let mut facts = self
            .participant_liveness
            .iter()
            .map(|(device_id, fact)| (device_id.clone(), fact.scope, fact.boundary_zone_us))
            .collect::<Vec<_>>();
        let mut in_flight = self.renew_in_flight.iter().cloned().collect::<Vec<_>>();
        let mut unproven = self.renew_unproven.iter().cloned().collect::<Vec<_>>();
        let mut fenced = self.fenced_participants.keys().cloned().collect::<Vec<_>>();
        facts.sort_by(|left, right| left.0.cmp(&right.0));
        in_flight.sort();
        unproven.sort();
        fenced.sort();
        (facts, in_flight, unproven, fenced)
    }
    pub fn producer_origin_handle(&self) -> std::sync::Arc<std::sync::atomic::AtomicI64> {
        std::sync::Arc::clone(&self.producer_origin_zone_us)
    }

    pub fn arm_producer_origin(&self, origin_zone_us: i64) -> bool {
        self.producer_origin_zone_us
            .compare_exchange(
                -1,
                origin_zone_us,
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
            )
            .is_ok()
    }

    pub fn reset_producer_origin(&self) {
        self.producer_origin_zone_us
            .store(-1, std::sync::atomic::Ordering::Release);
    }
    pub fn current_timeline(&self) -> Option<&ZonePlaybackTimeline> {
        self.current_timeline.as_ref()
    }

    #[cfg(test)]
    pub fn last_timeline(&self) -> Option<&ZonePlaybackTimeline> {
        self.current_timeline.as_ref().or(self.last_timeline.as_ref())
    }

    pub fn committed_execution(&self) -> Option<&CommittedPreciseExecution> {
        self.committed_execution.as_ref()
    }

    /// Includes an execution that still owns retiring resources. This is not
    /// evidence of an effective or admissible playback execution.
    pub fn owned_execution(&self) -> Option<&CommittedPreciseExecution> {
        self.committed_execution.as_ref().or_else(|| {
            self.teardown_transaction
                .as_ref()
                .map(|transaction| &transaction.execution)
        })
    }

    pub fn commit_execution(&mut self, execution: CommittedPreciseExecution) {
        self.cleanup_only_liveness = self
            .participant_liveness
            .iter()
            .filter_map(|(device_id, fact)| {
                (!execution.participants.contains(device_id)
                    && fact.scope.execution_id == execution.execution_id
                    && fact.scope.authority_revision == execution.authority_revision
                    && fact.scope.stream_id == execution.stream_id
                    && fact.scope.generation == execution.generation)
                    .then_some((device_id.clone(), fact.clone()))
            })
            .collect();
        self.participant_liveness.retain(|device_id, fact| {
            execution.participants.contains(device_id)
                && fact.scope.execution_id == execution.execution_id
                && fact.scope.authority_revision == execution.authority_revision
                && fact.scope.stream_id == execution.stream_id
                && fact.scope.generation == execution.generation
        });
        self.member_epoch_high_watermark = self
            .participant_liveness
            .values()
            .map(|fact| fact.scope.participant_epoch)
            .max()
            .unwrap_or(0);
        self.committed_execution = Some(execution);
        self.sync_failure = None;
        self.renew_in_flight.clear();
        self.renew_request_ids.clear();
        self.renew_unproven.clear();
        self.renew_recovery_deadlines.clear();
        self.fenced_participants.clear();
        self.pending_failed_participant_cleanups.clear();
        self.proven_fenced_participants.clear();
        self.pending_continuation_permit = None;
        self.file_track = None;
        self.source_finish = None;
        self.auto_next_consumed = false;
        self.recovery_deadline = None;
    }

    pub fn revoke_committed_execution(&mut self) {
        self.committed_execution = None;
        self.presentation = None;
        if self.teardown_transaction.is_none() {
            self.cleanup_only_liveness.clear();
        }
        self.reset_terminal_metadata();
    }

    pub fn new_producer_terminal_scope_slot(
        &mut self,
    ) -> std::sync::Arc<std::sync::OnceLock<PreciseSourceTerminalScope>> {
        let slot = std::sync::Arc::new(std::sync::OnceLock::new());
        self.producer_terminal_scope = std::sync::Arc::clone(&slot);
        slot
    }

    pub(crate) fn bind_file_track(&mut self, track: uuid::Uuid) {
        self.file_track = Some(track);
    }

    fn file_end_boundary(
        execution: &CommittedPreciseExecution,
        track_id: Option<Uuid>,
        end: FileSourceEnd,
    ) -> Option<i64> {
        if track_id != Some(end.track_id) {
            return None;
        }
        execution.mapping.file_frame_time_us(end.final_frame)
    }

    pub fn arm_producer_terminal_scope(&mut self, track_id: uuid::Uuid) -> bool {
        let Some(execution) = self.committed_execution.as_ref() else {
            return false;
        };
        let scope = PreciseSourceTerminalScope {
            execution_id: execution.execution_id,
            track_id,
            authority_revision: execution.authority_revision,
        };
        self.producer_terminal_scope.set(scope).is_ok()
    }

    pub fn reset_producer_terminal_scope(&mut self) {
        self.producer_terminal_scope = Default::default();
    }

    pub fn record_source_finish(&mut self, scope: PreciseSourceTerminalScope, final_boundary_zone_us: i64) -> bool {
        if self
            .source_finish
            .is_some_and(|finish| finish.scope == scope && finish.failure.is_some())
        {
            return false;
        }
        if !self.committed_execution.as_ref().is_some_and(|execution| {
            execution.execution_id == scope.execution_id && execution.authority_revision == scope.authority_revision
        }) {
            return false;
        }
        self.source_finish = Some(PreciseSourceFinish {
            scope,
            final_boundary_zone_us,
            failure: None,
        });
        true
    }

    pub(crate) fn record_source_failure(
        &mut self,
        scope: PreciseSourceTerminalScope,
        final_boundary_zone_us: i64,
        failure: lianyin_share::structs::request::PlaybackSourceFailure,
    ) -> bool {
        let current = self.owned_execution().is_some_and(|execution| {
            execution.execution_id == scope.execution_id && execution.authority_revision == scope.authority_revision
        }) || self.recovery_deadline.is_some_and(|deadline| {
            deadline.execution_id == scope.execution_id && deadline.authority_revision == scope.authority_revision
        });
        if !current {
            return false;
        }
        self.source_finish = Some(PreciseSourceFinish {
            scope,
            final_boundary_zone_us,
            failure: Some(failure),
        });
        true
    }

    /// Includes normal EOF before drain and explicit failure; querying it must
    /// never consume the existing AutoNext/continuation permission.
    pub(crate) fn source_terminal_recorded(&self, scope: PreciseSourceTerminalScope) -> bool {
        self.source_finish.is_some_and(|finish| finish.scope == scope)
            || (self.file_track == Some(scope.track_id)
                && self.committed_execution.as_ref().is_some_and(|execution| {
                    execution.execution_id == scope.execution_id
                        && execution.authority_revision == scope.authority_revision
                })
                && self
                    .committed_track_tail(scope.track_id)
                    .is_some_and(|tail| tail.ends_reported))
    }

    #[cfg(test)]
    pub(crate) fn completed_source_boundary(&self) -> Option<i64> {
        self.source_finish
            .filter(|finish| finish.failure.is_none())
            .map(|finish| finish.final_boundary_zone_us)
    }

    pub(crate) fn source_failure(
        &self,
        track_id: uuid::Uuid,
    ) -> Option<lianyin_share::structs::request::PlaybackSourceFailure> {
        self.source_finish
            .filter(|finish| finish.scope.track_id == track_id)
            .and_then(|finish| finish.failure)
    }

    pub(crate) fn source_failure_drained(&self, track_id: uuid::Uuid) -> bool {
        if self.source_failure(track_id).is_none() {
            return false;
        }
        // An existing teardown or recovery owner already established that no
        // audible participant may continue. Its cleanup proofs remain owned.
        self.teardown_transaction.is_some()
            || self.recovery_deadline.is_some()
            || self.committed_track_tail(track_id).is_some_and(|tail| tail.drained)
    }

    pub(crate) fn cancel_source_continuation(&mut self) {
        self.install_pending_continuation(None);
        self.recovery_deadline = None;
    }

    pub fn update_presentation_boundary(
        &mut self,
        execution_id: uuid::Uuid,
        authority_revision: u64,
        device_id: &str,
        participant_epoch: u64,
        boundary_zone_us: i64,
    ) -> bool {
        let Some(execution) = self.committed_execution.as_ref() else {
            return false;
        };
        if execution.execution_id != execution_id
            || execution.authority_revision != authority_revision
            || !execution
                .participants
                .iter()
                .any(|participant| participant == device_id)
        {
            return false;
        }
        let Some(fact) = self.participant_liveness.get_mut(device_id) else {
            return false;
        };
        if fact.scope.execution_id != execution_id
            || fact.scope.authority_revision != authority_revision
            || fact.scope.participant_epoch != participant_epoch
        {
            return false;
        }
        fact.boundary_zone_us = fact.boundary_zone_us.max(boundary_zone_us);
        true
    }

    /// A finished track cannot progress through a member whose renewal budget
    /// settled without proof. This reports failure inputs, never release proof.
    pub(crate) fn finished_track_unproven_participants(&self, track_id: uuid::Uuid) -> Vec<DeviceId> {
        if self.teardown_transaction.is_some() || self.auto_next_consumed {
            return Vec::new();
        }
        self.committed_track_tail(track_id)
            .map_or_else(Vec::new, |tail| tail.unproven)
    }

    fn committed_track_tail(&self, track_id: Uuid) -> Option<PreciseTrackTail> {
        let execution = self.committed_execution.as_ref()?;
        let shared_boundary = self
            .source_finish
            .filter(|finish| {
                finish.scope.track_id == track_id
                    && finish.scope.execution_id == execution.execution_id
                    && finish.scope.authority_revision == execution.authority_revision
            })
            .map(|finish| finish.final_boundary_zone_us);
        if shared_boundary.is_none() && self.file_track != Some(track_id) {
            return None;
        }

        let now = self.lifecycle_clock.now();
        let mut has_end = shared_boundary.is_some();
        let mut ends_reported = true;
        let mut drained = true;
        let mut other_outputs_drained = true;
        let mut unproven = Vec::new();
        for device_id in &execution.participants {
            if self.proven_fenced_participants.contains_key(device_id) {
                continue;
            }
            let fact = self.participant_liveness.get(device_id);
            let end = shared_boundary.or_else(|| Self::file_end_boundary(execution, Some(track_id), fact?.file_end?));
            let presented = end.zip(fact).is_some_and(|(end, fact)| fact.boundary_zone_us >= end);
            has_end |= end.is_some();
            ends_reported &= end.is_some();
            drained &= presented;
            if self.pending_failed_participant_cleanups.contains_key(device_id)
                && self.renew_is_unproven(device_id)
                && !self.renew_is_in_flight(device_id)
                && fact.is_none_or(|fact| now >= fact.expires_at)
            {
                unproven.push(device_id.clone());
            } else {
                other_outputs_drained &= presented;
            }
        }
        if !has_end || !other_outputs_drained {
            unproven.clear();
        }
        Some(PreciseTrackTail {
            ends_reported: has_end && ends_reported,
            drained: has_end && drained,
            unproven,
        })
    }

    /// Normal EOF and presentation/fencing facts, independent of whether the
    /// one-shot AutoNext permission has already been consumed.
    pub(crate) fn completed_source_drained(&self, track_id: uuid::Uuid) -> bool {
        self.source_failure(track_id).is_none() && self.committed_track_tail(track_id).is_some_and(|tail| tail.drained)
    }

    pub fn take_ready_auto_next(&mut self, track_id: uuid::Uuid) -> bool {
        if self.auto_next_consumed || !self.completed_source_drained(track_id) {
            return false;
        }
        self.consume_auto_next();
        true
    }

    /// The caller has settled the current track's tail or transferred the
    /// outstanding failed outputs to the existing cleanup path.
    pub(crate) fn consume_auto_next(&mut self) {
        debug_assert!(!self.auto_next_consumed);
        self.auto_next_consumed = true;
        if let Some(execution) = &self.committed_execution {
            tracing::info!(
                event = "precise_auto_next_ready",
                execution_id = %execution.execution_id,
                authority_revision = execution.authority_revision,
                shared_final_boundary_zone_us = ?self.source_finish.map(|finish| finish.final_boundary_zone_us),
                participant_count = execution.participants.len(),
                "Precise AutoNext boundary satisfied"
            );
        }
    }

    /// Called on source completion and at most once per ten playback ticks.
    /// Participant indices are scoped to the committed roster; no device identity is logged.
    pub(super) fn log_auto_next_status(&self, current_track: Option<Uuid>, position_at_end: bool) {
        if (self.source_finish.is_none() && self.file_track.is_none() && !position_at_end)
            || !tracing::enabled!(tracing::Level::TRACE)
        {
            return;
        }
        let execution = self.committed_execution.as_ref();
        let finish = self.source_finish;
        tracing::trace!(
            event = "precise_auto_next_status",
            execution_id = ?execution.map(|execution| execution.execution_id),
            source_finish_recorded = finish.is_some(),
            source_track_matches = finish.is_some_and(|finish| Some(finish.scope.track_id) == current_track),
            final_boundary_zone_us = ?finish.map(|finish| finish.final_boundary_zone_us),
            auto_next_consumed = self.auto_next_consumed,
            teardown_pending = self.teardown_transaction.is_some(),
            participant_count = execution.map_or(0, |execution| execution.participants.len()),
            "Precise AutoNext terminal status"
        );
        let Some(execution) = execution else {
            return;
        };
        let now = self.lifecycle_clock.now();
        for (participant_index, device_id) in execution.participants.iter().enumerate() {
            let fact = self.participant_liveness.get(device_id);
            let end = finish
                .map(|finish| finish.final_boundary_zone_us)
                .or_else(|| Self::file_end_boundary(execution, self.file_track, fact?.file_end?));
            tracing::trace!(
                event = "precise_auto_next_participant",
                execution_id = %execution.execution_id,
                participant_index,
                participant_epoch = ?fact.map(|fact| fact.scope.participant_epoch),
                liveness_present = fact.is_some(),
                liveness_expired = fact.is_some_and(|fact| fact.expires_at <= now),
                proven_fenced = self.proven_fenced_participants.contains_key(device_id),
                boundary_zone_us = ?fact.map(|fact| fact.boundary_zone_us),
                remaining_us = ?end.zip(fact).map(|(end, fact)| end.saturating_sub(fact.boundary_zone_us).max(0)),
                "Precise AutoNext participant boundary"
            );
        }
    }

    pub fn set_recovery_deadline(&mut self, deadline: PreciseRecoveryDeadline) -> bool {
        if !self.has_pending_continuation() {
            return false;
        }
        match self.recovery_deadline {
            Some(_) => false,
            None => {
                self.recovery_deadline = Some(deadline);
                true
            }
        }
    }

    pub fn recovery_deadline(&self) -> Option<PreciseRecoveryDeadline> {
        self.recovery_deadline
    }

    pub(crate) fn cancel_recovery_window(&mut self, execution_id: uuid::Uuid) {
        if self
            .recovery_deadline
            .is_some_and(|deadline| deadline.execution_id == execution_id)
        {
            self.cancel_liveness();
            self.recovery_deadline = None;
            self.pending_continuation_permit = None;
        }
    }

    pub fn take_expired_recovery_deadline(&mut self, deadline: PreciseRecoveryDeadline) -> bool {
        if self.recovery_deadline != Some(deadline) {
            return false;
        }
        self.recovery_deadline = None;
        true
    }

    fn reset_terminal_metadata(&mut self) {
        // The producer owns its immutable EOF binding. Execution cleanup can run
        // after its successor producer is prepared; only producer replacement
        // may replace that shared slot (Zone::reset_precise_producer).
        self.file_track = None;
        self.source_finish = None;
        self.auto_next_consumed = false;
        self.recovery_deadline = None;
    }

    pub fn sync_failure(&self) -> Option<PreciseSyncFailure> {
        self.sync_failure
    }

    pub fn set_sync_failure(&mut self, failure: Option<PreciseSyncFailure>) {
        self.sync_failure = failure;
    }

    pub fn replace_liveness_handle(&mut self, handle: tokio::task::JoinHandle<()>) {
        if let Some(previous) = self.liveness_handle.replace(handle) {
            previous.abort();
        }
    }

    pub fn cancel_liveness(&mut self) {
        if let Some(handle) = self.liveness_handle.take() {
            handle.abort();
        }
    }

    pub fn rebuild_timeline(
        &mut self,
        transport_metadata: TransportProfileMetadata,
        started_at_monotonic_ms: u64,
    ) -> &ZonePlaybackTimeline {
        let next_generation = self.last_generation.saturating_add(1);
        self.last_generation = next_generation;
        let timeline = ZonePlaybackTimeline::new(
            uuid::Uuid::now_v7(),
            next_generation,
            transport_metadata,
            started_at_monotonic_ms,
        );
        self.last_timeline = Some(timeline.clone());
        self.current_timeline = Some(timeline);
        self.current_timeline.as_ref().expect("timeline")
    }

    pub fn clear(&mut self) {
        self.member_epoch_high_watermark = 0;
        self.cancel_liveness();
        self.reset_producer_origin();
        self.current_timeline = None;
        self.committed_execution = None;
        self.presentation = None;
        // Clearing source/timeline metadata cannot retire an owned resource.
        // Only the completion consumer may take the teardown transaction.
        if self.teardown_transaction.is_some() {
            return;
        }
        self.sync_failure = None;
        self.renew_in_flight.clear();
        self.renew_request_ids.clear();
        self.renew_unproven.clear();
        self.renew_recovery_deadlines.clear();
        self.fenced_participants.clear();
        self.pending_failed_participant_cleanups.clear();
        self.proven_fenced_participants.clear();
        self.cleanup_only_liveness.clear();
        self.pending_continuation_permit = None;
        self.reset_terminal_metadata();
    }
}

impl ZonePlaybackTimeline {
    pub fn new(
        stream_id: StreamId,
        generation: Generation,
        transport_metadata: TransportProfileMetadata,
        started_at_monotonic_ms: u64,
    ) -> Self {
        Self {
            stream_id,
            generation,
            transport_metadata,
            started_at_monotonic_ms,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::request::{ExecutionLivenessAck, PreciseExecutionMapping};

    use lianyin_share::structs::transport_profile::{TransportProfile, TransportProfileMetadata};

    use super::ZoneAudioHub;

    fn pcm_metadata(sample_rate_hz: u32) -> TransportProfileMetadata {
        TransportProfileMetadata {
            profile: TransportProfile::Pcm,
            delay_ms: 0,
            sample_rate_hz: Some(sample_rate_hz),
            channels: Some(2),
            codec: Some("pcm_f32le".to_string()),
            channel_layout: None,
        }
    }

    fn file_end_hub() -> (ZoneAudioHub, uuid::Uuid) {
        use super::CommittedPreciseExecution;
        use lianyin_share::structs::request::{ExecutionLivenessAck, PreciseExecutionMapping};

        let mut hub = ZoneAudioHub::default();
        let execution_id = uuid::Uuid::now_v7();
        let stream_id = uuid::Uuid::now_v7();
        let track = uuid::Uuid::now_v7();
        for device in ["a", "b"] {
            assert!(hub.record_liveness_ack(
                device.into(),
                ExecutionLivenessAck {
                    rendered_media: Vec::new(),
                    stream_id,
                    execution_id,
                    generation: 1,
                    participant_epoch: 3,
                    authority_revision: 7,
                    boundary_zone_us: 1_000_000,
                    file_end: None,
                    latency: None,
                },
                hub.lifecycle_clock().now()
            ));
        }
        hub.commit_execution(CommittedPreciseExecution {
            execution_id,
            stream_id,
            generation: 1,
            authority_revision: 7,
            participants: vec!["a".into(), "b".into()],
            mapping: PreciseExecutionMapping {
                track_origin_position_ms: 713,
                timeline_origin_zone_us: 1_000_000,
                transport_sample_rate_hz: 48_000,
            },
            continuation_proof: None,
        });
        hub.bind_file_track(track);
        (hub, track)
    }

    fn file_ack(
        hub: &ZoneAudioHub,
        device: &str,
        file_end: Option<lianyin_share::structs::request::FileSourceEnd>,
    ) -> lianyin_share::structs::request::ExecutionLivenessAck {
        let fact = hub.participant_liveness(device).unwrap();
        lianyin_share::structs::request::ExecutionLivenessAck {
            rendered_media: Vec::new(),
            stream_id: fact.scope.stream_id,
            execution_id: fact.scope.execution_id,
            generation: fact.scope.generation,
            participant_epoch: fact.scope.participant_epoch,
            authority_revision: fact.scope.authority_revision,
            boundary_zone_us: fact.boundary_zone_us,
            file_end,
            latency: None,
        }
    }

    // T2: the same track has two injected reader tails after a nonzero seek.
    // Both canonical outputs must dispose of their own PCM before AutoNext.
    #[test]
    fn unified_supply_file_end_waits_for_both_actual_output_tails_once() {
        use crate::music_player::{
            sync::pcm_chunk::SyncPcmChunk,
            types::{AttachedPcmStreamRuntime, StreamExecutionTuple},
        };
        use lianyin_share::structs::{
            request::FileSourceEnd,
            sync_types::{SyncSampleFormat, SyncTimeval},
        };
        use sendspin::audio::{
            AudioFormat, Codec, RendererQueueLimits, synced_player::test_support::HeadlessPlayerHarness,
        };
        let (mut hub, track) = file_end_hub();
        let execution = hub.committed_execution().unwrap();
        let stream = execution.stream_id;
        let execution_id = execution.execution_id;
        let mapping = execution.mapping.clone();
        let scope = PreciseSourceTerminalScope {
            execution_id,
            track_id: track,
            authority_revision: 7,
        };
        let format = SyncSampleFormat::new(48_000, 32, 2);
        let mut outputs = Vec::new();
        for (device, end_frame, end_time) in [("a", 34_704, 1_010_000), ("b", 34_944, 1_015_000)] {
            let mut harness = HeadlessPlayerHarness::new(
                AudioFormat {
                    codec: Codec::Pcm,
                    sample_rate: 48_000,
                    channels: 2,
                    bit_depth: 32,
                    codec_header: None,
                },
                RendererQueueLimits::new(960, 2, 480).unwrap(),
            )
            .unwrap();
            let player = harness.player();
            assert_eq!(
                player.arm_scheduled_start(1_000_000),
                sendspin::audio::ScheduledArmOutcome::Armed
            );
            let runtime = AttachedPcmStreamRuntime::new(
                StreamExecutionTuple::new(stream, 1, 3),
                TransportProfileMetadata::pcm_f32le(48_000, 2),
                0,
                format,
                None,
            )
            .with_canonical_test_player(player);
            runtime
                .enqueue_pcm(SyncPcmChunk::new(
                    SyncTimeval::from_usec(1_000_000),
                    bytemuck::cast_slice(&vec![0.25_f32; 480 * 2]).to_vec(),
                    format,
                ))
                .unwrap();
            if device == "b" {
                runtime
                    .enqueue_pcm(SyncPcmChunk::new(
                        SyncTimeval::from_usec(1_010_000),
                        bytemuck::cast_slice(&vec![0.5_f32; 240 * 2]).to_vec(),
                        format,
                    ))
                    .unwrap();
            }
            runtime.finish_pcm_input().unwrap();
            runtime.record_file_end(
                FileSourceEnd {
                    track_id: track,
                    final_frame: end_frame,
                },
                Some(end_time),
            );
            assert!(
                harness
                    .render_at(980_000, 10_000, 480)
                    .iter()
                    .all(|sample| *sample == 0.0)
            );
            outputs.push((device, harness, runtime));
        }
        let a_end = file_ack(&hub, "a", outputs[0].2.file_end());
        assert!(hub.record_liveness_ack("a".into(), a_end, hub.lifecycle_clock().now()));
        assert!(!hub.source_terminal_recorded(scope));
        assert!(
            !hub.take_ready_auto_next(track),
            "one reader's EOF cannot end both outputs"
        );
        let b_end = file_ack(&hub, "b", outputs[1].2.file_end());
        assert!(hub.record_liveness_ack("b".into(), b_end, hub.lifecycle_clock().now()));
        assert!(hub.source_failure(track).is_none());
        assert!(
            hub.source_terminal_recorded(scope),
            "both EOF reports close old-track admission"
        );
        assert!(
            !hub.take_ready_auto_next(track),
            "both EOF reports still leave actual PCM obligations"
        );
        // A later lease sample may omit the one-shot reader EOF fact.
        let a_renewal = file_ack(&hub, "a", None);
        assert!(hub.record_liveness_ack("a".into(), a_renewal, hub.lifecycle_clock().now()));
        for (device, harness, runtime) in &mut outputs {
            let samples = harness.render_at(990_000, 10_000, 480);
            assert!(samples.iter().any(|sample| *sample != 0.0));
            assert_eq!(runtime.execution_media_boundary(&mapping).unwrap(), Some(1_010_000));
            assert!(hub.update_presentation_boundary(
                execution_id,
                7,
                device,
                3,
                runtime.execution_media_boundary(&mapping).unwrap().unwrap()
            ));
        }
        assert!(
            !hub.take_ready_auto_next(track),
            "the longer output still owns its final block"
        );
        let (_, harness, runtime) = &mut outputs[1];
        let samples = harness.render_at(1_000_000, 10_000, 240);
        assert!(samples.iter().any(|sample| *sample > 0.25));
        assert_eq!(harness.player().consumed_frames().unwrap(), 720);
        let boundary = runtime.execution_media_boundary(&mapping).unwrap().unwrap();
        assert_eq!(boundary, 1_015_000);
        assert!(hub.update_presentation_boundary(execution_id, 7, "b", 3, boundary));
        assert!(hub.take_ready_auto_next(track));
        let duplicate = file_ack(&hub, "b", runtime.file_end());
        assert!(hub.record_liveness_ack("b".into(), duplicate, hub.lifecycle_clock().now()));
        assert!(
            !hub.take_ready_auto_next(track),
            "duplicate EOF and renewal cannot advance twice"
        );
    }

    // T0: current-binding faults go to the output cleanup owner. An old scope
    // cannot contribute EOF or mutate the current output's accepted lease.
    #[test]
    fn unified_supply_file_end_conflicts_fail_only_the_reporting_output() {
        use crate::music_player::types::PreciseParticipantFailure;

        for conflict in ["track", "changed", "before start", "overflow"] {
            let (mut hub, track) = file_end_hub();
            let end = FileSourceEnd {
                track_id: track,
                final_frame: 34_704,
            };
            let mut stale = file_ack(&hub, "a", Some(FileSourceEnd { final_frame: 1, ..end }));
            stale.participant_epoch -= 1;
            assert!(matches!(
                hub.record_liveness_sample("a".into(), stale, hub.lifecycle_clock().now()),
                Err(PreciseLivenessAckError::Stale)
            ));
            let mut stale = file_ack(&hub, "a", Some(end));
            stale.execution_id = Uuid::now_v7();
            assert!(matches!(
                hub.record_liveness_sample("a".into(), stale, hub.lifecycle_clock().now()),
                Err(PreciseLivenessAckError::Stale)
            ));
            let mut healthy = file_ack(&hub, "a", Some(end));
            healthy.boundary_zone_us = 1_010_000;
            assert!(hub.record_liveness_ack("a".into(), healthy, hub.lifecycle_clock().now()));
            let conflicting = match conflict {
                "track" => FileSourceEnd {
                    track_id: Uuid::now_v7(),
                    ..end
                },
                "changed" => {
                    let original = file_ack(&hub, "b", Some(end));
                    assert!(hub.record_liveness_ack("b".into(), original, hub.lifecycle_clock().now()));
                    FileSourceEnd {
                        final_frame: 34_705,
                        ..end
                    }
                }
                "before start" => FileSourceEnd {
                    final_frame: 34_223,
                    ..end
                },
                "overflow" => FileSourceEnd {
                    final_frame: u64::MAX,
                    ..end
                },
                _ => unreachable!(),
            };
            let mut ack = file_ack(&hub, "b", Some(conflicting));
            ack.boundary_zone_us = 1_020_000;
            assert!(
                matches!(
                    hub.record_liveness_sample("b".into(), ack, hub.lifecycle_clock().now()),
                    Err(PreciseLivenessAckError::InvalidFileEnd)
                ),
                "{conflict}"
            );
            assert!(hub.source_failure(track).is_none());
            let failed = hub.participant_liveness("b").unwrap();
            assert_eq!(
                failed.boundary_zone_us, 1_020_000,
                "cleanup keeps the accepted lease boundary"
            );
            assert!(
                hub.begin_failed_participant_cleanup(
                    "b".into(),
                    failed.scope,
                    PreciseParticipantFailure::TransportMalformed,
                    false
                )
                .is_some()
            );
            assert!(
                !hub.take_ready_auto_next(track),
                "an invalid EOF cannot discharge the output even after its claimed boundary"
            );
            let scope = hub.participant_liveness("b").unwrap().scope;
            assert!(hub.resolve_output_termination("b", Some(scope), None));
            assert!(
                hub.take_ready_auto_next(track),
                "the healthy reader can finish after exact exit"
            );
        }
    }

    #[test]
    fn unified_supply_file_end_withdrawn_output_leaves_only_after_termination_proof() {
        use lianyin_share::structs::request::FileSourceEnd;
        let (mut hub, track) = file_end_hub();
        let end = FileSourceEnd {
            track_id: track,
            final_frame: 34_704,
        };
        let mut ack = file_ack(&hub, "a", Some(end));
        ack.boundary_zone_us = 1_010_000;
        assert!(hub.record_liveness_ack("a".into(), ack, hub.lifecycle_clock().now()));
        assert!(hub.fence_participant("b".into(), true));
        assert!(
            !hub.take_ready_auto_next(track),
            "a fence alone does not discharge the missing reader"
        );
        let old_scope = hub.participant_liveness("b").unwrap().scope;
        let old_ack = file_ack(&hub, "b", Some(FileSourceEnd { final_frame: 1, ..end }));
        assert!(hub.resolve_output_termination("b", Some(old_scope), None));
        assert!(
            !hub.record_liveness_ack("b".into(), old_ack, hub.lifecycle_clock().now()),
            "withdrawn output cannot install a conflicting EOF"
        );
        assert!(
            hub.take_ready_auto_next(track),
            "proven withdrawal removes both EOF and presentation obligations"
        );
        assert!(!hub.take_ready_auto_next(track));
    }

    #[test]
    fn unified_supply_file_end_unproven_cleanup_waits_for_a_healthy_tail() {
        use crate::music_player::types::PreciseParticipantFailure;

        let (mut hub, track) = file_end_hub();
        let failed = hub.participant_liveness("b").unwrap().scope;
        assert!(
            hub.begin_failed_participant_cleanup(
                "b".into(),
                failed,
                PreciseParticipantFailure::TransportDisconnected,
                true
            )
            .is_some()
        );
        hub.mark_renew_unproven("b".into());
        hub.discard_participant_liveness("b");
        assert!(
            hub.finished_track_unproven_participants(track).is_empty(),
            "failure alone is not EOF"
        );

        let ack = file_ack(
            &hub,
            "a",
            Some(FileSourceEnd {
                track_id: track,
                final_frame: 34_704,
            }),
        );
        let execution = ack.execution_id;
        assert!(hub.record_liveness_ack("a".into(), ack, hub.lifecycle_clock().now()));
        assert!(
            hub.finished_track_unproven_participants(track).is_empty(),
            "healthy PCM still needs presentation"
        );
        assert!(hub.update_presentation_boundary(execution, 7, "a", 3, 1_010_000));
        assert_eq!(hub.finished_track_unproven_participants(track), vec!["b".to_owned()]);
        assert!(
            !hub.take_ready_auto_next(track),
            "only the original cleanup path can transfer this obligation"
        );
    }

    #[test]
    fn output_terminal_handoff_retired_failure_does_not_poison_surviving_member() {
        use super::{CommittedPreciseExecution, ExecutionLivenessScope};
        use crate::music_player::types::PreciseParticipantFailure;

        let mut hub = ZoneAudioHub::default();
        let execution_id = uuid::Uuid::now_v7();
        let stream_id = uuid::Uuid::now_v7();
        let scope = ExecutionLivenessScope {
            execution_id,
            stream_id,
            generation: 1,
            authority_revision: 2,
            participant_epoch: 3,
        };
        for id in ["retiring", "survivor"] {
            hub.record_liveness_ack(
                id.into(),
                ExecutionLivenessAck {
                    rendered_media: Vec::new(),
                    file_end: None,
                    latency: None,
                    execution_id,
                    stream_id,
                    generation: 1,
                    authority_revision: 2,
                    participant_epoch: 3,
                    boundary_zone_us: 123_456,
                },
                hub.lifecycle_clock().now(),
            );
        }
        hub.commit_execution(CommittedPreciseExecution {
            execution_id,
            stream_id,
            generation: 1,
            authority_revision: 2,
            participants: vec!["retiring".into(), "survivor".into()],
            mapping: PreciseExecutionMapping {
                track_origin_position_ms: 0,
                timeline_origin_zone_us: 0,
                transport_sample_rate_hz: 48_000,
            },
            continuation_proof: None,
        });
        assert!(
            hub.begin_failed_participant_cleanup(
                "retiring".into(),
                scope,
                PreciseParticipantFailure::RendererTerminal,
                false,
            )
            .is_some()
        );
        assert!(hub.resolve_output_termination("retiring", Some(scope), None));
        hub.retire_proven_terminal_member("retiring");
        assert_eq!(hub.committed_execution().unwrap().participants, ["survivor"]);
        assert!(
            hub.begin_failed_participant_cleanup(
                "survivor".into(),
                scope,
                PreciseParticipantFailure::RouteInvalidated,
                true,
            )
            .is_some()
        );
        assert_eq!(hub.unfenced_participant_count(), 0);
        assert!(
            hub.all_fenced_failures_recoverable(),
            "a fully retired member must not disable recovery of the surviving output"
        );
    }

    #[test]
    fn zone_audio_hub_bumps_generation_on_rebuild() {
        let mut hub = ZoneAudioHub::default();
        let first_generation = hub.rebuild_timeline(pcm_metadata(44_100), 100).generation;
        let second_generation = hub
            .rebuild_timeline(
                TransportProfileMetadata {
                    profile: TransportProfile::Opus,
                    delay_ms: 60,
                    sample_rate_hz: Some(48_000),
                    channels: Some(2),
                    codec: Some("opus".to_string()),
                    channel_layout: None,
                },
                200,
            )
            .generation;

        assert_eq!(first_generation, 1);
        assert_eq!(second_generation, 2);
    }

    #[test]
    fn zone_audio_hub_keeps_generation_watermark_after_clear() {
        let mut hub = ZoneAudioHub::default();
        assert_eq!(hub.rebuild_timeline(pcm_metadata(44_100), 100).generation, 1);
        hub.clear();
        assert_eq!(hub.last_timeline().expect("last timeline").generation, 1);
        assert_eq!(hub.rebuild_timeline(pcm_metadata(48_000), 200).generation, 2);
    }

    #[test]
    fn zone_audio_hub_rebuild_timeline_keeps_runtime_pcm_metadata_as_single_truth() {
        let mut hub = ZoneAudioHub::default();
        let metadata = pcm_metadata(44_100);

        let timeline = hub.rebuild_timeline(metadata.clone(), 123);

        assert_eq!(timeline.transport_metadata, metadata);
    }

    #[test]
    fn zone_audio_hub_rebuild_timeline_changes_generation_when_metadata_changes() {
        let mut hub = ZoneAudioHub::default();

        let first_generation = hub.rebuild_timeline(pcm_metadata(44_100), 100).generation;
        let second_generation = hub.rebuild_timeline(pcm_metadata(48_000), 200).generation;

        assert_eq!(first_generation, 1);
        assert_eq!(second_generation, 2);
    }
    // The producer's fractional-rate fixture emits these two chunks. Read their
    // actual presentation boundary from the renderer before advancing the Hub.
    #[test]
    fn precise_media_boundary_fractional_chunks_complete_after_all_source_frames() {
        use super::{CommittedPreciseExecution, PreciseSourceTerminalScope};
        use crate::music_player::{
            sync::pcm_chunk::SyncPcmChunk,
            types::{AttachedPcmStreamRuntime, StreamExecutionTuple},
        };
        use lianyin_share::structs::{
            request::{ExecutionLivenessAck, PreciseExecutionMapping},
            sync_types::{SyncSampleFormat, SyncTimeval},
            transport_profile::TransportProfileMetadata,
        };
        use sendspin::audio::{
            AudioFormat, Codec, RendererQueueLimits, synced_player::test_support::HeadlessPlayerHarness,
        };

        let mut harness = HeadlessPlayerHarness::new(
            AudioFormat {
                codec: Codec::Pcm,
                sample_rate: 11_025,
                channels: 2,
                bit_depth: 32,
                codec_header: None,
            },
            RendererQueueLimits::new(440, 2, 220).unwrap(),
        )
        .unwrap();
        let player = harness.player();
        assert_eq!(
            player.arm_scheduled_start(1_000_000),
            sendspin::audio::ScheduledArmOutcome::Armed
        );
        let stream_id = uuid::Uuid::from_u128(1);
        let execution_id = uuid::Uuid::from_u128(2);
        let track_id = uuid::Uuid::from_u128(3);
        let format = SyncSampleFormat::new(11_025, 32, 2);
        let runtime = AttachedPcmStreamRuntime::new(
            StreamExecutionTuple::new(stream_id, 1, 3),
            TransportProfileMetadata::pcm_f32le(11_025, 2),
            0,
            format,
            None,
        )
        .with_canonical_test_player(player.clone());
        let mut submitted_end = None;
        for stamp in [1_000_000, 1_019_954] {
            let chunk = SyncPcmChunk::from_samples(SyncTimeval::from_usec(stamp), vec![0.25; 220 * 2].into(), format);
            submitted_end = Some(chunk.start_usec() + chunk.duration_usec());
            runtime.enqueue_pcm(chunk).unwrap();
        }

        let mut hub = ZoneAudioHub::default();
        assert!(hub.record_liveness_ack(
            "a".into(),
            ExecutionLivenessAck {
                rendered_media: Vec::new(),
                file_end: None,
                latency: None,
                stream_id,
                generation: 1,
                participant_epoch: 3,
                execution_id,
                authority_revision: 7,
                boundary_zone_us: 1_000_000,
            },
            hub.lifecycle_clock().now(),
        ));
        hub.commit_execution(CommittedPreciseExecution {
            execution_id,
            stream_id,
            generation: 1,
            authority_revision: 7,
            participants: vec!["a".into()],
            mapping: PreciseExecutionMapping {
                track_origin_position_ms: 0,
                timeline_origin_zone_us: 1_000_000,
                transport_sample_rate_hz: 11_025,
            },
            continuation_proof: None,
        });
        // Use the same production source fact as SourceFinished. Event dispatch
        // is injected here; the separate producer test covers actual dispatch.
        assert_eq!(submitted_end, Some(1_039_908));
        assert!(hub.record_source_finish(
            PreciseSourceTerminalScope {
                execution_id,
                track_id,
                authority_revision: 7,
            },
            submitted_end.unwrap(),
        ));
        assert!(!hub.take_ready_auto_next(track_id));
        // Supply the production worker its first measured callback before start.
        assert!(
            harness
                .render_at(823_000, 167_000, 110)
                .iter()
                .all(|sample| *sample == 0.0)
        );
        harness.render_at(833_000, 167_000, 440);
        assert_eq!(player.consumed_frames(), Ok(440), "all source frames were consumed");
        let boundary = player.media_boundary_us().unwrap().unwrap();
        assert_eq!(boundary, 1_039_908);
        assert!(hub.update_presentation_boundary(execution_id, 7, "a", 3, boundary));
        assert!(
            hub.take_ready_auto_next(track_id),
            "normal source finish must complete after all 440 frames; renderer reported {boundary}"
        );
        assert!(!hub.take_ready_auto_next(track_id), "completion is emitted once");
    }

    #[test]
    fn precise_media_boundary_autonext_requires_source_finish_and_every_media_end() {
        let mut hub = ZoneAudioHub::default();
        let execution_id = uuid::Uuid::now_v7();
        let stream_id = uuid::Uuid::now_v7();
        let track_id = uuid::Uuid::now_v7();
        for device in ["a", "b"] {
            assert!(hub.record_liveness_ack(
                device.into(),
                ExecutionLivenessAck {
                    rendered_media: Vec::new(),
                    file_end: None,
                    latency: None,
                    stream_id,
                    generation: 1,
                    participant_epoch: 3,
                    execution_id,
                    authority_revision: 7,
                    boundary_zone_us: 1_200_000,
                },
                hub.lifecycle_clock().now()
            ));
        }
        hub.commit_execution(CommittedPreciseExecution {
            execution_id,
            stream_id,
            generation: 1,
            authority_revision: 7,
            participants: vec!["a".into(), "b".into()],
            mapping: PreciseExecutionMapping {
                track_origin_position_ms: 0,
                timeline_origin_zone_us: 1_000_000,
                transport_sample_rate_hz: 44_100,
            },
            continuation_proof: None,
        });
        assert!(hub.update_presentation_boundary(execution_id, 7, "a", 3, 1_810_000));
        assert!(!hub.take_ready_auto_next(track_id), "a boundary alone is not EOF");
        assert!(!hub.record_source_finish(
            PreciseSourceTerminalScope {
                execution_id: uuid::Uuid::now_v7(),
                track_id,
                authority_revision: 7,
            },
            1_810_000
        ));
        assert!(hub.record_source_finish(
            PreciseSourceTerminalScope {
                execution_id,
                track_id,
                authority_revision: 7,
            },
            1_810_000
        ));
        assert!(
            !hub.take_ready_auto_next(track_id),
            "source EOF cannot skip the slower obligation"
        );
        assert!(hub.finished_track_unproven_participants(track_id).is_empty());
        assert!(!hub.update_presentation_boundary(execution_id, 7, "b", 2, 1_810_000));
        assert!(!hub.take_ready_auto_next(track_id));
        assert!(hub.update_presentation_boundary(execution_id, 7, "b", 3, 1_810_000));
        assert!(
            hub.take_ready_auto_next(track_id),
            "actual expired-tail disposition can finish the source"
        );
        assert!(!hub.take_ready_auto_next(track_id), "completion is emitted once");
    }
    // T0: injected current execution/presentation facts; real Hub owns the boundary.
    #[test]
    fn source_outcome_precise_failure_drains_without_auto_next_and_rejects_old_scope() {
        use lianyin_share::structs::request::{
            ExecutionLivenessAck, PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage,
            PreciseExecutionMapping,
        };
        let mut hub = ZoneAudioHub::default();
        let execution_id = uuid::Uuid::now_v7();
        let track_id = uuid::Uuid::now_v7();
        let stream_id = uuid::Uuid::now_v7();
        hub.record_liveness_ack(
            "a".into(),
            ExecutionLivenessAck {
                rendered_media: Vec::new(),
                file_end: None,
                latency: None,
                stream_id,
                generation: 1,
                participant_epoch: 2,
                execution_id,
                authority_revision: 3,
                boundary_zone_us: 10,
            },
            hub.lifecycle_clock().now(),
        );
        hub.commit_execution(CommittedPreciseExecution {
            execution_id,
            stream_id,
            generation: 1,
            authority_revision: 3,
            participants: vec!["a".into()],
            mapping: PreciseExecutionMapping {
                track_origin_position_ms: 0,
                timeline_origin_zone_us: 0,
                transport_sample_rate_hz: 48_000,
            },
            continuation_proof: None,
        });
        let scope = PreciseSourceTerminalScope {
            execution_id,
            track_id,
            authority_revision: 3,
        };
        let failure = PlaybackSourceFailure {
            stage: PlaybackSourceStage::Read,
            scope: PlaybackSourceScope::RemoteContentRange,
            cause: PlaybackSourceCause::HttpStatus(503),
        };
        assert!(!hub.record_source_failure(
            PreciseSourceTerminalScope {
                execution_id: uuid::Uuid::now_v7(),
                ..scope
            },
            100,
            failure
        ));
        assert!(hub.record_source_failure(scope, 100, failure));
        assert!(!hub.source_failure_drained(track_id));
        assert!(!hub.take_ready_auto_next(track_id));
        assert!(hub.update_presentation_boundary(execution_id, 3, "a", 2, 100));
        assert!(hub.source_failure_drained(track_id));
        assert!(!hub.take_ready_auto_next(track_id));
        assert!(
            !hub.record_source_finish(scope, 100),
            "failure cannot be overwritten by an exhausted inference"
        );
    }
}
