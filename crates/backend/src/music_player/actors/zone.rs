//! Zone - 播放区域 Actor
//!
//! # 功能职责
//!
//! Zone 是用户可见的播放控制单元，是播放系统的核心组件。
//!
//! 主要功能：
//! - 播放控制（播放/暂停/停止/跳转）
//! - 播放列表管理（加载、切换、上一曲/下一曲）
//! - 播放模式（顺序/随机/单曲循环等）
//! - 音量控制
//! - 管理 Zone 内的多个设备，同步播放

mod audio_inputs;
mod broadcast_producer;
mod control_requests;
pub(super) mod device;

mod lifecycle;
mod member_admission;
mod member_removal;
mod metadata_attention;
mod orchestration;
mod output_route;
mod playback;
mod precise_admission;
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use precise_admission::hold_output_preparation;
mod precise_source;
mod queue_edits;
mod shared_snapshot;
mod supply;
#[cfg(test)]
pub(crate) use precise_source::hold_source_result;
mod queue_deletion;
mod seek_output;
mod selection;
mod source_resolution;
mod sync;
mod tracks;

use tracks::PipelineAction;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RestoreStepOutcome {
    SucceededUnchanged,
    SucceededChanged,
    Closed,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreciseRuntimeReadiness {
    FreshMetadata,
    Current,
    CommittedPartial,
    CandidatePartial,
    Unproven,
}

#[cfg(all(test, not(feature = "local-preview")))]
mod tests;

use crate::music_player::types::LoadSource;
use anyhow::Result;
use lianyin_share::EndpointId;
use lianyin_share::structs::emit::{EmitSenderTrait, WarningMsg};
use lianyin_share::structs::music::MusicId;
use lianyin_share::structs::music_list::MusicList;
use lianyin_share::structs::player_state::{
    DEFAULT_DEVICE_ID, ExcludedDeviceInfo, ExclusionReason, PlayerState, QueuePlaybackState, ZoneSyncState,
    ZoneTransportPreference,
};
use lianyin_share::structs::playlist_order::QueueWorkingOrderSummary;
use lianyin_share::structs::query::PlayCursor;
use lianyin_share::structs::sharing::MusicOrigin;
use ractor::{Actor, ActorProcessingErr, ActorRef, ActorStatus, call};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tokio_util::sync::CancellationToken;

#[cfg(test)]
use std::sync::LazyLock;

#[cfg(test)]
use tokio::sync::Notify;

use self::device::is_local_device;

use super::endpoint_clock_registry::EndpointClockRegistryMessage;
use crate::music_player::actors::device_manager::parse_remote_device_id;
use crate::music_player::sync::pcm_chunk::SyncPcmChunk;
use crate::music_player::types::{
    CommittedZoneSyncSnapshot, CommittedZoneTransportReplacement, DeviceId, DeviceLostReason, DeviceManagerMessage,
    DeviceUser, ExecutionLivenessScope, LocalDeviceMessage, OutputRouteFailureNotification, OutputRouteFailureReason,
    ParticipantEpoch, PlaybackLoopMode, PlaybackOrderMode, PlaybackPosition, PlaybackProjectionChanged, PlaybackState,
    PreciseCommitError, PreciseExecutionEvent, PreciseOperationKind, PreciseParticipantFailure,
    PreciseRecoveryDeadline, PreciseTeardownError, PreciseTeardownReason, RendererOutputScope, RuntimeBindingIdentity,
    SessionId, SessionLifecycleReason, StreamExecutionTuple, TrackInfo, ZoneCurrentPlayerStatePublication,
    ZoneDeliveryEpoch, ZoneExactPlaybackSeedPublication, ZoneId, ZoneManagerMessage, ZoneMessage,
    ZoneOrderProjectionPublication, ZoneOutputRouteDeliveryEnvelope, ZoneOutputRouteDeliveryPayload,
    ZoneStartupAbortFence, ZoneStartupClosedReason, ZoneStartupDisposition, ZoneStartupPlaybackSeed,
    ZoneStartupReconcileOutcome, ZoneStartupRestoreInput,
};
use crate::music_player::zone_audio_hub::ZoneAudioHub;

#[cfg(test)]
use crate::music_player::MusicPlayerController;

mod state;

pub use state::PauseReason;
pub use state::ZoneArguments;
pub use state::ZoneState;
use state::{ObservedOutputRouteDelivery, OutputRouteDeliveryStage, PreciseOutputBinding, RemoteDeviceRecoveryState};

/// Zone Actor
///
/// 管理单个播放区域的播放控制和设备管理。
pub(crate) struct Zone;

pub(super) fn startup_persistence_aborted(state: &ZoneState) -> bool {
    state.startup_abort_fence.is_abort_requested()
}

#[cfg(test)]
static ZONE_OWNER_PUBLICATION_FAILURE_TEST_GATE: LazyLock<std::sync::Mutex<Option<Arc<AtomicBool>>>> =
    LazyLock::new(|| std::sync::Mutex::new(None));

#[cfg(test)]
pub(super) struct ZoneOwnerPublicationFailureTestGateGuard(Arc<AtomicBool>);

#[cfg(test)]
impl ZoneOwnerPublicationFailureTestGateGuard {
    pub(super) fn was_triggered(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
}

#[cfg(test)]
impl Drop for ZoneOwnerPublicationFailureTestGateGuard {
    fn drop(&mut self) {
        let mut slot = ZONE_OWNER_PUBLICATION_FAILURE_TEST_GATE
            .lock()
            .expect("Zone owner publication failure test gate lock");
        if slot.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, &self.0)) {
            *slot = None;
        }
    }
}

#[cfg(test)]
pub(super) fn install_owner_publication_failure_test_gate() -> ZoneOwnerPublicationFailureTestGateGuard {
    let gate = Arc::new(AtomicBool::new(false));
    let mut slot = ZONE_OWNER_PUBLICATION_FAILURE_TEST_GATE
        .lock()
        .expect("Zone owner publication failure test gate lock");
    assert!(
        slot.is_none(),
        "Zone owner publication failure test gate already installed"
    );
    *slot = Some(gate.clone());
    ZoneOwnerPublicationFailureTestGateGuard(gate)
}

#[cfg(test)]
pub(super) fn fail_owner_publication_for_test() -> bool {
    let gate = ZONE_OWNER_PUBLICATION_FAILURE_TEST_GATE
        .lock()
        .expect("Zone owner publication failure test gate lock")
        .take();
    let Some(gate) = gate else {
        return false;
    };
    gate.store(true, std::sync::atomic::Ordering::Release);
    true
}

#[cfg(test)]
#[derive(Default)]
pub(super) struct ZoneLifecycleTestGate {
    entered: Notify,
    release: Notify,
    completed: AtomicBool,
    completed_notify: Notify,
    cancelled: AtomicBool,
    cancelled_notify: Notify,
}

#[cfg(test)]
impl ZoneLifecycleTestGate {
    pub(super) async fn wait_until_entered(&self) {
        self.entered.notified().await;
    }

    pub(super) fn release(&self) {
        self.release.notify_one();
    }

    pub(super) async fn wait_until_cancelled(&self) {
        if self.cancelled.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        self.cancelled_notify.notified().await;
    }

    pub(super) async fn wait_until_completed(&self) {
        if self.completed.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        self.completed_notify.notified().await;
    }
}

#[cfg(test)]
#[derive(Default)]
struct ZoneLifecycleTestGates {
    pre_start: Option<Arc<ZoneLifecycleTestGate>>,
    post_stop: Option<Arc<ZoneLifecycleTestGate>>,
}

#[cfg(test)]
static ZONE_LIFECYCLE_TEST_GATES: LazyLock<std::sync::Mutex<ZoneLifecycleTestGates>> =
    LazyLock::new(|| std::sync::Mutex::new(ZoneLifecycleTestGates::default()));

#[cfg(test)]
pub(super) struct ZoneLifecycleTestGateGuard {
    gate: Arc<ZoneLifecycleTestGate>,
    pre_start: bool,
}

#[cfg(test)]
impl ZoneLifecycleTestGateGuard {
    pub(super) fn gate(&self) -> Arc<ZoneLifecycleTestGate> {
        self.gate.clone()
    }
}

#[cfg(test)]
impl Drop for ZoneLifecycleTestGateGuard {
    fn drop(&mut self) {
        let mut gates = ZONE_LIFECYCLE_TEST_GATES.lock().expect("Zone lifecycle test gate lock");
        let slot = if self.pre_start {
            &mut gates.pre_start
        } else {
            &mut gates.post_stop
        };
        if slot.as_ref().is_some_and(|gate| Arc::ptr_eq(gate, &self.gate)) {
            *slot = None;
        }
    }
}

#[cfg(test)]
pub(super) fn install_pre_start_test_gate() -> ZoneLifecycleTestGateGuard {
    install_lifecycle_test_gate(true)
}

#[cfg(test)]
pub(super) fn install_post_stop_test_gate() -> ZoneLifecycleTestGateGuard {
    install_lifecycle_test_gate(false)
}

#[cfg(test)]
fn install_lifecycle_test_gate(pre_start: bool) -> ZoneLifecycleTestGateGuard {
    let gate = Arc::new(ZoneLifecycleTestGate::default());
    let mut gates = ZONE_LIFECYCLE_TEST_GATES.lock().expect("Zone lifecycle test gate lock");
    let slot = if pre_start {
        &mut gates.pre_start
    } else {
        &mut gates.post_stop
    };
    assert!(slot.is_none(), "Zone lifecycle test gate already installed");
    *slot = Some(gate.clone());
    ZoneLifecycleTestGateGuard { gate, pre_start }
}

#[cfg(test)]
struct PreStartCancellationProbe {
    gate: Arc<ZoneLifecycleTestGate>,
    completed: bool,
}

#[cfg(test)]
impl Drop for PreStartCancellationProbe {
    fn drop(&mut self) {
        if !self.completed {
            self.gate.cancelled.store(true, std::sync::atomic::Ordering::Release);
            self.gate.cancelled_notify.notify_waiters();
        }
    }
}

#[cfg(test)]
async fn wait_on_pre_start_test_gate() {
    let gate = ZONE_LIFECYCLE_TEST_GATES
        .lock()
        .expect("Zone lifecycle test gate lock")
        .pre_start
        .clone();
    let Some(gate) = gate else {
        return;
    };
    let mut probe = PreStartCancellationProbe {
        gate: gate.clone(),
        completed: false,
    };
    gate.entered.notify_one();
    gate.release.notified().await;
    probe.completed = true;
    gate.completed.store(true, std::sync::atomic::Ordering::Release);
    gate.completed_notify.notify_waiters();
}

#[cfg(test)]
async fn wait_on_post_stop_test_gate() {
    let gate = ZONE_LIFECYCLE_TEST_GATES
        .lock()
        .expect("Zone lifecycle test gate lock")
        .post_stop
        .clone();
    let Some(gate) = gate else {
        return;
    };
    gate.entered.notify_one();
    gate.release.notified().await;
}

/// 设备丢失 reason → (i18n key, 额外 arg)
///
/// 返回 `None` 表示该 reason 在本地 spec 不 emit toast（远端 reason 在远程 spec 处理）。
fn reason_to_i18n(reason: &DeviceLostReason) -> (Option<&'static str>, Option<(&'static str, String)>) {
    match reason {
        // Device-local loss/error does not imply that the Zone stopped.
        // Report the committed playback outcome instead of each topology event.
        DeviceLostReason::LocalRemoved
        | DeviceLostReason::LocalRemovedProven { .. }
        | DeviceLostReason::LocalRuntimeError(_)
        | DeviceLostReason::HeadphonesDisconnected => (None, None),
        DeviceLostReason::DefaultSwitched | DeviceLostReason::DefaultSwitchedProven { .. } => (None, None),
        DeviceLostReason::Disabled => (Some("device-lost-disabled"), None),
        DeviceLostReason::Preempted => (Some("device-lost-preempted"), None),
        DeviceLostReason::RuntimeRouteChanged => (None, None),
        // 远端 reason：本 spec 仅 trace，不 emit（在远程 Sprint 对应位置处理）
        DeviceLostReason::RemoteOffline
        | DeviceLostReason::RemoteDeviceGone
        | DeviceLostReason::RemoteDefaultOutputUnavailable
        | DeviceLostReason::RemoteSessionInvalid
        | DeviceLostReason::RemoteRuntimeUnavailable
        | DeviceLostReason::PermissionRevoked => (None, None),
    }
}

#[cfg(test)]
mod notification_qualification_tests {
    use super::*;

    #[test]
    fn default_switched_has_no_user_notification_qualification() {
        assert_eq!(reason_to_i18n(&DeviceLostReason::DefaultSwitched), (None, None));
        assert_eq!(reason_to_i18n(&DeviceLostReason::LocalRemoved), (None, None));
    }
}

impl Zone {
    fn disqualify_completed_file_hash(state: &mut ZoneState) {
        state.full_playback_eligible = false;
    }

    pub(super) fn publish_completed_precise_file_hash(state: &mut ZoneState) {
        if !std::mem::take(&mut state.full_playback_eligible) {
            return;
        }
        if let Some(LoadSource::LocalFile {
            resource: Some(resource),
            ..
        }) = &state.precise_source
            && let Some(observation) = resource.playback_observation()
        {
            crate::handler::scrape::schedule_completed_local_file(
                observation,
                state.position.total_ms.min(u32::MAX as u64) as u32,
            );
        }
    }

    fn precise_runtime_blocker(state: &ZoneState) -> PreciseCommitError {
        let mut conflicts = Self::precise_cleanup_conflicts(state, &state.device_ids)
            .into_iter()
            .collect::<Vec<_>>();
        if conflicts.is_empty() {
            // Missing/currentness metadata is not a fictitious empty cleanup debt.
            PreciseCommitError::StaleExecution
        } else {
            conflicts.sort();
            PreciseCommitError::CleanupUnproven(conflicts)
        }
    }

    fn precise_runtime_readiness(state: &ZoneState) -> PreciseRuntimeReadiness {
        let hub = &state.zone_audio_hub;
        let fresh = hub.current_timeline().is_none()
            && hub.committed_execution().is_none()
            && hub.teardown_transaction().is_none()
            && !hub.has_pending_continuation()
            && hub.sync_failure().is_none()
            && hub.cleanup_only_liveness().is_empty()
            // Only committed current outputs live here. Candidates and retired
            // resources are checked against this attempt by the admission owner.
            && state.precise_outputs.is_empty()
            && state.audio_broadcaster.is_none()
            // The retained LoadSource is only a source descriptor. It owns no
            // reader/output and must not turn a completed Stop into cleanup debt.
            && state.pending_precise_source_candidate.is_none()

            && state.producer_handle.is_none()
            && !state.producer_push_gate.load(std::sync::atomic::Ordering::Acquire);
        if fresh {
            return PreciseRuntimeReadiness::FreshMetadata;
        }

        if hub.has_pending_failed_participant_cleanup() || hub.sync_failure().is_some() {
            return PreciseRuntimeReadiness::Unproven;
        }

        let Some(execution) = hub.committed_execution() else {
            return if state
                .pending_precise_source_candidate
                .as_ref()
                .is_some_and(|candidate| {
                    candidate.resume_position_ms.is_some()
                        && state
                            .current_index
                            .and_then(|index| Self::active_music_id_at(state, index))
                            .is_some_and(|music_id| music_id == candidate.music_id)
                }) {
                PreciseRuntimeReadiness::CandidatePartial
            } else {
                PreciseRuntimeReadiness::Unproven
            };
        };
        let committed_roster = execution
            .participants
            .iter()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let proven_fenced = hub
            .proven_fenced_participants()
            .keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let unfenced = committed_roster
            .difference(&proven_fenced)
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let state_participants = state
            .participants
            .iter()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let participant_epoch_ids = state
            .participant_epochs
            .keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let output_scope_ids = state
            .precise_outputs
            .iter()
            .map(|(id, _)| id.clone())
            .collect::<std::collections::HashSet<_>>();
        let current = hub.teardown_transaction().is_none()
            && !hub.has_pending_continuation()
            && hub.sync_failure().is_none()
            && hub.cleanup_only_liveness().is_empty()
            && hub.current_timeline().is_some_and(|timeline| {
                timeline.stream_id == execution.stream_id && timeline.generation == execution.generation
            })
            && Self::has_producer_source(state)
            && state.pending_precise_source_candidate.is_none()
            && (state.source_preparation.file.is_some()
                || (state.producer_handle.is_some() && state.audio_broadcaster.is_some()))
            && state.producer_push_gate.load(std::sync::atomic::Ordering::Acquire)
            && proven_fenced.is_subset(&committed_roster)
            && hub.fenced_participant_ids() == proven_fenced
            && state_participants == unfenced
            && participant_epoch_ids == unfenced
            && output_scope_ids == unfenced
            && hub.participant_liveness_ids() == unfenced
            && unfenced.iter().all(|participant| {
                let Some(participant_epoch) = state.participant_epochs.get(participant).copied() else {
                    return false;
                };
                let exact_scope = ExecutionLivenessScope {
                    stream_id: execution.stream_id,
                    generation: execution.generation,
                    participant_epoch,
                    execution_id: execution.execution_id,
                    authority_revision: execution.authority_revision,
                };
                hub.participant_liveness(participant)
                    .is_some_and(|fact| fact.scope == exact_scope)
                    && state.precise_outputs.get(participant).is_some_and(|binding| {
                        let scope = &binding.scope;
                        let expected_attempt = RendererOutputScope::local_precise(
                            state.zone_id.clone(),
                            state.zone_lifetime_id,
                            participant.clone(),
                            scope.output_id.clone(),
                            StreamExecutionTuple::new(execution.stream_id, execution.generation, participant_epoch),
                        )
                        .attempt_id;
                        scope.zone_id == state.zone_id
                            && scope.zone_lifetime_id == state.zone_lifetime_id
                            && scope.participant_id == *participant
                            && scope.attempt_id == expected_attempt
                    })
            })
            && hub.proven_fenced_participants().iter().all(|(participant, proof)| {
                committed_roster.contains(participant)
                    && proof.scope.execution_id == execution.execution_id
                    && proof.scope.authority_revision == execution.authority_revision
                    && proof.scope.stream_id == execution.stream_id
                    && proof.scope.generation == execution.generation
            });

        if current {
            PreciseRuntimeReadiness::Current
        } else {
            PreciseRuntimeReadiness::CommittedPartial
        }
    }

    fn accept_order_projection(
        state: &mut ZoneState,
        queue_id: String,
        revision: u64,
        active_working_order: Option<QueueWorkingOrderSummary>,
        active_queue_playback_state: Option<QueuePlaybackState>,
    ) -> Result<()> {
        if revision == 0
            || active_working_order
                .as_ref()
                .is_some_and(|summary| summary.queue_id != queue_id)
            || active_queue_playback_state
                .as_ref()
                .is_some_and(|queue_state| queue_state.queue_id != queue_id)
        {
            anyhow::bail!(PlaybackProjectionChanged::Generation);
        }
        if state
            .accepted_order_projection
            .as_ref()
            .is_some_and(|accepted| accepted.queue_id == queue_id && accepted.revision >= revision)
        {
            anyhow::bail!(PlaybackProjectionChanged::Order);
        }
        state.accepted_order_projection = Some(state::AcceptedOrderProjection {
            queue_id,
            revision,
            active_working_order,
            active_queue_playback_state,
        });
        Ok(())
    }

    /// A file may appear more than once, with a different edition or
    /// pinned read on each occurrence. Reuse only the matching preparation.
    fn preparation_matches(
        state: &ZoneState,
        message: &ZoneMessage,
        music_id: &MusicId,
        position_ms: u64,
        candidate: &state::PendingPreciseSourceCandidate,
    ) -> bool {
        candidate.matches(
            music_id,
            position_ms,
            Self::message_queue_candidate(state, message).as_ref(),
        )
    }

    fn discard_pending_precise_source_candidate(state: &mut ZoneState) {
        drop(state.pending_precise_source_candidate.take());
    }

    fn auto_next_index(state: &ZoneState) -> Option<usize> {
        let current = state.current_index?;
        let len = Self::active_len(state);
        if len == 0 {
            return None;
        }
        match state.loop_mode {
            PlaybackLoopMode::RepeatOne => Some(current),
            PlaybackLoopMode::RepeatQueue => Some((current + 1) % len),
            PlaybackLoopMode::OneShotQueue => (current + 1 < len).then_some(current + 1),
        }
    }

    // Stable projection alone cannot prove there is no pending execution work.
    // Keep this check before cancellation takes the source owner out of state.
    fn quiet_command_is_idle(state: &ZoneState, message: &ZoneMessage) -> bool {
        let stable_intent = match message {
            ZoneMessage::Pause => {
                matches!(state.playback_state, PlaybackState::Paused | PlaybackState::Stopped)
                    && state.playback_intent == state.playback_state
            }
            ZoneMessage::Stop => {
                state.playback_state == PlaybackState::Stopped
                    && state.playback_intent == PlaybackState::Stopped
                    && state.source_preparation.seek_target().is_none()
            }
            _ => return false,
        };
        stable_intent
            && state.source_preparation.current.is_none()
            && state.pending_precise_source_candidate.is_none()
            && state.source_preparation.replacement.is_none()
            && state.ready_precise_operation.is_none()
            && !state.is_transitioning
            && state.zone_audio_hub.owned_execution().is_none()
            && state.zone_audio_hub.teardown_transaction().is_none()
            && !state.zone_audio_hub.has_pending_continuation()
            && state.precise_outputs.is_empty()
            && state.retiring_executions.is_empty()
            && state.precise_playback_admission.is_none()
            && state.precise_admission_cleanup.is_empty()
            && state.audio_broadcaster.is_none()
            && state.producer_handle.is_none()
            && state.position_anchor_started_at.is_none()
            && !state.playback_loop.is_active()
    }

    fn precise_play_operation(state: &ZoneState) -> PreciseOperationKind {
        // A queued Play runs after the existing retirement has settled. Select
        // its exact grant against that state, not the transient Pausing display.
        let playback_state = state
            .zone_audio_hub
            .teardown_transaction()
            .and_then(|transaction| transaction.pending_operation.as_ref())
            .map(|operation| Self::precise_retirement_playback_state(operation.reason))
            .unwrap_or_else(|| state.audio_inputs.background_state(state.playback_state));
        if playback_state == PlaybackState::Paused {
            PreciseOperationKind::Resume
        } else {
            PreciseOperationKind::Play
        }
    }

    fn source_preparation_target(
        state: &mut ZoneState,
        message: &ZoneMessage,
        ready: bool,
    ) -> Result<Option<(MusicId, u64)>, PreciseCommitError> {
        if matches!(message, ZoneMessage::PlayAuthorized { reply, .. }
            | ZoneMessage::SeekAuthorized { reply, .. }
            | ZoneMessage::LoadMusicListAuthorized { reply, .. } if reply.is_closed())
            || matches!(message, ZoneMessage::NextAuthorized { reply, .. }
                | ZoneMessage::PreviousAuthorized { reply, .. }
                | ZoneMessage::NavigateTo { reply, .. } if reply.is_closed())
        {
            return Err(PreciseCommitError::StaleExecution);
        }
        let operation = match message {
            ZoneMessage::PlayAuthorized { grant, .. } => Some((grant.as_ref(), Self::precise_play_operation(state))),
            ZoneMessage::SeekAuthorized { grant, .. } => Some((grant.as_ref(), PreciseOperationKind::Seek)),
            ZoneMessage::LoadMusicListAuthorized { grant, .. }
            | ZoneMessage::NextAuthorized { grant, .. }
            | ZoneMessage::PreviousAuthorized { grant, .. }
            | ZoneMessage::NavigateTo { grant, .. } => Some((grant.as_ref(), PreciseOperationKind::TrackReplacement)),
            _ if ready => None,
            _ => return Ok(None),
        };
        if !Self::queue_candidate_is_valid(Self::message_queue_candidate(state, message).as_ref()) {
            return Err(PreciseCommitError::StaleExecution);
        }
        if let Some((grant, operation)) = operation {
            Self::validate_precise_operation_grant(state, grant, operation)?;
        }
        if state.playback_state == PlaybackState::Playing
            && matches!(message, ZoneMessage::Play | ZoneMessage::PlayAuthorized { .. })
        {
            match Self::precise_runtime_readiness(state) {
                PreciseRuntimeReadiness::Current => return Ok(None),
                PreciseRuntimeReadiness::Unproven
                    if state.zone_audio_hub.has_pending_failed_participant_cleanup()
                        || (state.pending_precise_source_candidate.is_some()
                            && state.zone_audio_hub.sync_failure().is_some()) =>
                {
                    return Err(Self::precise_runtime_blocker(state));
                }
                PreciseRuntimeReadiness::CandidatePartial => {
                    // A previously accepted target may not yet have reached a speaker.
                    return Ok(state.pending_precise_source_candidate.as_ref().and_then(|candidate| {
                        candidate
                            .resume_position_ms
                            .map(|position| (candidate.music_id.clone(), position))
                    }));
                }
                _ => {}
            }
        }
        if let ZoneMessage::LoadMusicList {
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
        } = message
        {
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
            if Self::should_preserve_loaded_track_on_music_list_reload(
                state,
                &music_list.id,
                start_music_id.as_ref(),
                start_play_cursor.as_ref(),
            ) {
                return Ok(None);
            }
            let index = Self::source_queue_start_index(
                &ids,
                cursors.as_deref(),
                start_music_id.as_ref(),
                start_play_cursor.as_ref(),
            )?;
            return Ok(ids
                .get(index)
                .cloned()
                .map(|music| (music, Self::selected_request_position(state).unwrap_or(0))));
        }
        let mut target = Self::precise_replacement_candidate_target(state, message);
        if matches!(message, ZoneMessage::Play | ZoneMessage::PlayAuthorized { .. })
            && state.current_track.is_none()
            && let Some((_, position)) = target.as_mut()
        {
            *position = 0;
        }
        Ok(target)
    }

    fn source_queue_start_index(
        ids: &[MusicId],
        cursors: Option<&[PlayCursor]>,
        music: Option<&MusicId>,
        cursor: Option<&PlayCursor>,
    ) -> Result<usize, PreciseCommitError> {
        let index = if let Some(cursor) = cursor {
            cursors.and_then(|cursors| cursors.iter().position(|candidate| candidate == cursor))
        } else if let Some(music) = music {
            ids.iter().position(|candidate| candidate == music)
        } else {
            // Only an unspecified starting point may default to the first entry.
            return Ok(0);
        };
        index.ok_or_else(|| {
            PreciseCommitError::SelectionPreparation("selected track is no longer in the playback queue".to_owned())
        })
    }

    fn precise_replacement_candidate_target(state: &ZoneState, message: &ZoneMessage) -> Option<(MusicId, u64)> {
        if state.audio_inputs.has_bindings()
            && matches!(
                message,
                ZoneMessage::Play
                    | ZoneMessage::PlayAuthorized { .. }
                    | ZoneMessage::Seek { .. }
                    | ZoneMessage::SeekAuthorized { .. }
                    | ZoneMessage::AddDevice { .. }
                    | ZoneMessage::DevicesUpdated { .. }
            )
        {
            return None;
        }
        match message {
            ZoneMessage::CompleteQueueDeletion { reload: true, .. }
                if state.playback_intent == PlaybackState::Playing =>
            {
                state
                    .current_index
                    .and_then(|index| Self::active_music_id_at(state, index))
                    .map(|music| (music, 0))
            }

            ZoneMessage::Play | ZoneMessage::PlayAuthorized { .. } => state
                .current_index
                .and_then(|index| Self::active_music_id_at(state, index))
                .map(|music_id| (music_id, Self::resume_position_ms(state))),
            ZoneMessage::Seek { position_ms } | ZoneMessage::SeekAuthorized { position_ms, .. } => state
                .current_index
                .and_then(|index| Self::active_music_id_at(state, index))
                .map(|music_id| (music_id, *position_ms)),
            ZoneMessage::NavigateTo {
                queue_id,
                music_id,
                cursor,
                ..
            } => Self::selection_navigation_index(state, queue_id, music_id, cursor.as_ref())
                .and_then(|index| Self::active_music_id_at(state, index))
                .map(|music| (music, Self::selected_request_position(state).unwrap_or(0))),
            ZoneMessage::Next(_) | ZoneMessage::NextAuthorized { .. } => {
                let current = state.current_index?;
                let len = Self::active_len(state);
                (len > 0)
                    .then(|| Self::active_music_id_at(state, (current + 1) % len))
                    .flatten()
                    .map(|music_id| (music_id, 0))
            }
            ZoneMessage::AutoNext { .. } => Self::auto_next_index(state)
                .and_then(|index| Self::active_music_id_at(state, index))
                .map(|music_id| (music_id, 0)),
            ZoneMessage::Previous(_) | ZoneMessage::PreviousAuthorized { .. } => {
                let current = state.current_index?;
                let len = Self::active_len(state);
                (len > 0)
                    .then(|| Self::active_music_id_at(state, if current == 0 { len - 1 } else { current - 1 }))
                    .flatten()
                    .map(|music_id| (music_id, 0))
            }
            ZoneMessage::LoadMusicList {
                music_list,
                start_music_id,
                start_play_cursor,
                ordered_music_ids,
                ordered_play_cursors,
                ..
            }
            | ZoneMessage::LoadMusicListAuthorized {
                music_list,
                start_music_id,
                start_play_cursor,
                ordered_music_ids,
                ordered_play_cursors,
                ..
            } => {
                let ids = ordered_music_ids
                    .clone()
                    .or_else(|| Self::resolve_music_ids_from_list(music_list).ok())?;
                let play_cursors = ordered_play_cursors
                    .clone()
                    .or_else(|| Self::resolve_play_cursors_from_list(music_list).ok().flatten());
                if play_cursors.as_ref().is_some_and(|cursors| cursors.len() != ids.len()) {
                    return None;
                }
                let index = Self::source_queue_start_index(
                    &ids,
                    play_cursors.as_deref(),
                    start_music_id.as_ref(),
                    start_play_cursor.as_ref(),
                )
                .ok()?;
                ids.get(index)
                    .cloned()
                    .map(|music_id| (music_id, Self::selected_request_position(state).unwrap_or(0)))
            }
            _ => None,
        }
    }

    fn reply_precise_replacement_failure(state: &ZoneState, message: ZoneMessage, error: PreciseCommitError) {
        match message {
            ZoneMessage::SubmitAudioSource { reply, .. } => {
                let _ = reply.send(Err(error.into()));
            }
            ZoneMessage::PublishOrderProjection { reply, .. } => {
                let _ = reply.send(Err(error.into()));
            }

            ZoneMessage::CompleteQueueDeletion { reply, .. } => {
                Self::settle_queue_deletion(state, reply, Some(error));
            }

            ZoneMessage::SeekAuthorized { reply, .. }
            | ZoneMessage::LoadMusicListAuthorized { reply, .. }
            | ZoneMessage::PlayAuthorized { reply, .. }
            | ZoneMessage::ToggleAuthorized { reply, .. }
            | ZoneMessage::ResumeAddedOutput { reply, .. } => {
                let _ = reply.send(Err(error));
            }
            ZoneMessage::Next(reply)
            | ZoneMessage::NextDirectControl(reply)
            | ZoneMessage::NextAuthorized { reply, .. }
            | ZoneMessage::Previous(reply)
            | ZoneMessage::PreviousDirectControl(reply)
            | ZoneMessage::PreviousAuthorized { reply, .. }
            | ZoneMessage::NavigateTo { reply, .. } => {
                let _ = reply.send(Err(error));
            }
            ZoneMessage::AddDevice { reply, .. }
            | ZoneMessage::RemoveDevice { reply, .. }
            | ZoneMessage::PrepareDelete { reply } => {
                let _ = reply.send(Err(error));
            }

            ZoneMessage::FreezeConfiguredPrecise { reply } => {
                let _ = reply.send(Self::build_committed_sync_snapshot(state));
            }
            _ => {}
        }
    }

    fn commit_output_route_failure_delivery(
        state: &mut ZoneState,
        delivery_epoch: ZoneDeliveryEpoch,
        notification: OutputRouteFailureNotification,
    ) -> bool {
        if notification.reason != OutputRouteFailureReason::TeardownUnproven
            || notification.route_generation == 0
            || notification.output_scope.zone_id != state.zone_id
            || notification.output_scope.zone_lifetime_id != state.zone_lifetime_id
        {
            return false;
        }
        // The durable DM outbox may arrive after the playback owner has
        // settled. Retain that delivery receipt without recreating resource
        // ownership or applying the old failure to a same-ID successor.
        let active = Self::output_route_scope_is_owned(state, &notification.output_scope);
        if let Some(current) = state
            .consumed_output_route_failures
            .iter()
            .find(|current| current.notification.output_scope == notification.output_scope)
        {
            if current.notification == notification
                || notification.route_generation < current.notification.route_generation
                || (notification.route_generation == current.notification.route_generation
                    && notification.lease_id != current.notification.lease_id)
            {
                return false;
            }
        }

        if let Some(current) = state
            .consumed_output_route_failures
            .iter_mut()
            .find(|current| current.notification.output_scope == notification.output_scope)
        {
            current.notification = notification;
            current.delivery_epoch = delivery_epoch;
            current.active = active;
        } else {
            state
                .consumed_output_route_failures
                .push(state::ConsumedOutputRouteFailure {
                    delivery_epoch,
                    notification,
                    active,
                });
        }
        true
    }

    fn output_route_failure_is_acknowledgeable(
        state: &ZoneState,
        notification: &OutputRouteFailureNotification,
    ) -> bool {
        if notification.reason != OutputRouteFailureReason::TeardownUnproven
            || notification.route_generation == 0
            || notification.output_scope.zone_id != state.zone_id
            || notification.output_scope.zone_lifetime_id != state.zone_lifetime_id
        {
            return false;
        }
        Self::output_route_scope_is_owned(state, &notification.output_scope)
            || state.consumed_output_route_failures.iter().any(|failure| {
                failure.notification.output_scope == notification.output_scope
                    && (failure.notification == *notification
                        || notification.route_generation < failure.notification.route_generation)
            })
    }

    fn output_route_scope_is_current(state: &ZoneState, scope: &RendererOutputScope) -> bool {
        state
            .precise_outputs
            .get(&scope.participant_id)
            .is_some_and(|binding| &binding.scope == scope)
    }

    fn output_route_scope_is_owned(state: &ZoneState, scope: &RendererOutputScope) -> bool {
        Self::output_route_scope_is_current(state, scope)
            || Self::preparing_precise_output_bindings(state)
                .iter()
                .any(|binding| &binding.scope == scope)
            || Self::precise_admission_cleanup_bindings(state).any(|binding| &binding.scope == scope)
            || state
                .retiring_executions
                .values()
                .any(|retired| retired.outputs.values().any(|binding| &binding.scope == scope))
    }

    async fn clear_covered_output_route_failures(
        state: &mut ZoneState,
        device_id: &str,
        covered_failure_epochs: &[ZoneDeliveryEpoch],
    ) -> bool {
        let covered = state
            .consumed_output_route_failures
            .iter()
            .enumerate()
            .filter(|(_, failure)| {
                let scope = &failure.notification.output_scope;
                scope.is_local()
                    && covered_failure_epochs.contains(&failure.delivery_epoch)
                    && (device_id == scope.participant_id || device_id == scope.output_id)
            })
            .map(|(index, failure)| (index, failure.notification.output_scope.clone()))
            .collect::<Vec<_>>();
        // An earlier granted Ready may already have settled the same Fatal.
        // Missing receipts have no resource effect to repeat; only still-owned
        // matching scopes block settlement. Uncovered failures stay untouched.
        if covered
            .iter()
            .any(|(_, scope)| Self::output_route_scope_is_owned(state, scope))
        {
            return false;
        }
        // The playback owner has already settled these exact resources.
        // Ready settles only delivery receipts; it neither retires a renderer
        // nor changes transport intent. Keep receipts through publication retry.
        for (index, _) in covered {
            state.consumed_output_route_failures[index].active = false;
        }
        true
    }

    async fn commit_output_route_ready_settlement(state: &mut ZoneState) -> anyhow::Result<()> {
        let receipt = Self::commit_zone_owner_projection(state).await?;
        Self::publish_output_route_ready_owner_commit(state, &receipt)
            .await
            .map_err(anyhow::Error::new)?;
        let committed_sync = receipt.committed_sync;
        let authority = receipt.publication;
        let Some(zone_id) = authority.snapshot.active_local_zone_id() else {
            return Ok(());
        };
        if zone_id != &state.zone_id {
            return Ok(());
        }
        let emit_sender = state
            .emit_sender
            .clone()
            .ok_or_else(|| anyhow::anyhow!("output route Ready player publisher is unavailable"))?;
        let mut player_state =
            Self::build_player_state_snapshot_for_revision(state, None, authority.snapshot.control_authority_revision);
        player_state.control_authority_publication_revision = Some(authority.publication_revision);
        player_state.zone_sync_snapshot_version = Some(committed_sync.snapshot.snapshot_version);
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            emit_sender.player_state_changed(player_state),
        )
        .await
        .map_err(|_| anyhow::anyhow!("output route Ready player publication timed out"))?;
        Ok(())
    }

    const CONSUMED_OUTPUT_ROUTE_DELIVERY_EPOCH_CAP: usize = 64;

    fn output_route_delivery_stage(state: &ZoneState, epoch: ZoneDeliveryEpoch) -> Option<OutputRouteDeliveryStage> {
        state
            .consumed_output_route_delivery_epochs
            .iter()
            .find(|observed| observed.epoch == epoch)
            .map(|observed| observed.stage)
    }

    fn record_consumed_output_route_delivery(state: &mut ZoneState, epoch: ZoneDeliveryEpoch) {
        Self::record_output_route_delivery_stage(state, epoch, OutputRouteDeliveryStage::Committed);
    }

    fn record_output_route_delivery_stage(
        state: &mut ZoneState,
        epoch: ZoneDeliveryEpoch,
        stage: OutputRouteDeliveryStage,
    ) {
        if let Some(observed) = state
            .consumed_output_route_delivery_epochs
            .iter_mut()
            .find(|observed| observed.epoch == epoch)
        {
            if stage > observed.stage {
                observed.stage = stage;
            }
            return;
        }
        state
            .consumed_output_route_delivery_epochs
            .push_back(ObservedOutputRouteDelivery { epoch, stage });
        while state.consumed_output_route_delivery_epochs.len() > Self::CONSUMED_OUTPUT_ROUTE_DELIVERY_EPOCH_CAP {
            let Some(completed) = state
                .consumed_output_route_delivery_epochs
                .iter()
                .position(|observed| observed.stage == OutputRouteDeliveryStage::Committed)
            else {
                break;
            };
            state.consumed_output_route_delivery_epochs.remove(completed);
        }
    }

    fn acknowledge_output_route_delivery(
        acknowledge_to: &ActorRef<ZoneManagerMessage>,
        envelope: ZoneOutputRouteDeliveryEnvelope,
    ) {
        let _ = acknowledge_to.cast(ZoneManagerMessage::OutputRouteDeliveryConsumed(envelope));
    }

    fn prepare_output_route_ready(
        acknowledge_to: &ActorRef<ZoneManagerMessage>,
        envelope: ZoneOutputRouteDeliveryEnvelope,
    ) {
        let _ = acknowledge_to.cast(ZoneManagerMessage::OutputRouteReadyPrepared(envelope));
    }

    fn precise_commit_error_from_teardown(error: PreciseTeardownError) -> PreciseCommitError {
        match error {
            PreciseTeardownError::ParticipantCleanupUnproven(device_ids) => {
                let mut device_ids = device_ids;
                device_ids.sort();
                device_ids.dedup();
                PreciseCommitError::CleanupUnproven(device_ids)
            }
            PreciseTeardownError::PresentationBoundaryUnproven(mut device_ids) => {
                device_ids.sort();
                device_ids.dedup();
                PreciseCommitError::PresentationBoundaryUnproven(device_ids)
            }
            PreciseTeardownError::StaleExecution => PreciseCommitError::StaleExecution,
        }
    }

    async fn commit_internal_precise_replacement(
        state: &mut ZoneState,
        operation: PreciseOperationKind,
    ) -> Result<(), PreciseCommitError> {
        if operation == PreciseOperationKind::TrackReplacement && Self::file_recovery_window(state).is_some() {
            return Self::restart_file_outputs(state).await;
        }
        let grant = state
            .zone_audio_hub
            .take_internal_replacement_grant(&state.zone_id, operation)?;
        let authority_revision = grant.authority_revision();
        // Queue deletion has already selected its legal successor. Re-enter
        // standard source preparation for that new item, retaining the overlay
        // through install_prepared_precise_producer's ordinary restore path.
        let new_queue_item = operation == PreciseOperationKind::TrackReplacement
            && state.audio_inputs.is_queue_background()
            && state.current_track.is_none();
        if state.audio_inputs.has_bindings() && !new_queue_item {
            Self::start_bound_audio_rebuild(state, grant, None, None);
            return Ok(());
        }
        let music_id = state
            .current_index
            .and_then(|index| Self::active_music_id_at(state, index))
            .ok_or(PreciseCommitError::MissingProducer)?;
        let resume_position_ms = if new_queue_item { 0 } else { state.position.current_ms };
        Self::load_and_play_track_for_revision(
            state,
            music_id,
            authority_revision,
            resume_position_ms,
            PipelineAction::EstablishAndPlay,
            Some(grant),
            operation,
        )
        .await
        .map(|_| ())
    }

    async fn commit_or_freeze_internal_precise_replacement(
        state: &mut ZoneState,
        operation: PreciseOperationKind,
        trigger: &'static str,
    ) -> bool {
        let committed = match Self::commit_internal_precise_replacement(state, operation).await {
            Ok(()) => true,
            Err(error) if Self::settle_file_recovery_attempt(state, &error) => false,
            Err(error) => {
                tracing::error!(zone = %state.name, trigger, ?error, "internal Precise replacement failed closed");
                Self::freeze_precise_execution(state);
                state.playback_state = PlaybackState::Error;
                false
            }
        };
        // Membership replacement already published Pausing while retiring.
        // Publish its terminal transport even if loading committed an identical
        // sync/authority summary and the topology publisher has nothing to emit.
        Self::emit_zone_sync_snapshot(state).await;
        Self::emit_player_state_snapshot(state, None).await;
        committed
    }

    async fn begin_precise_replacement(state: &mut ZoneState, message: ZoneMessage) -> bool {
        // The replacement intercept precedes the ordinary command handler.
        // Validate its existing grant before source I/O or retiring audio;
        // the eventual winner still revalidates after the asynchronous wait.
        // Bare transport controls have no authority to start source I/O. Internal
        // AutoNext reaches this method only from the scoped Hub completion paths.
        if matches!(
            &message,
            ZoneMessage::Play
                | ZoneMessage::Seek { .. }
                | ZoneMessage::LoadMusicList { .. }
                | ZoneMessage::Next(_)
                | ZoneMessage::Previous(_)
        ) {
            Self::reply_precise_replacement_failure(state, message, PreciseCommitError::StaleExecution);
            return false;
        }
        if let Err(error) = Self::validate_precise_replacement_message(state, &message) {
            Self::reply_precise_replacement_failure(state, message, error);
            return false;
        }
        if let Some((music_id, resume_position_ms)) = Self::precise_replacement_candidate_target(state, &message)
            && !state
                .pending_precise_source_candidate
                .as_ref()
                .is_some_and(|candidate| {
                    Self::preparation_matches(state, &message, &music_id, resume_position_ms, candidate)
                })
        {
            let Some(execution_id) = state
                .zone_audio_hub
                .committed_execution()
                .map(|execution| execution.execution_id)
            else {
                Self::reply_precise_replacement_failure(state, message, PreciseCommitError::StaleExecution);
                return false;
            };
            Self::start_source_preparation(state, message, None, music_id, resume_position_ms);
            state
                .source_preparation
                .current
                .as_mut()
                .expect("new source preparation")
                .replacement_execution = Some(execution_id);
            Self::emit_player_state_snapshot(state, None).await;
            return true;
        }
        Self::finish_precise_source_replacement(state, message).await
    }

    async fn finish_precise_source_replacement(state: &mut ZoneState, message: ZoneMessage) -> bool {
        if let Err((error, message)) =
            Self::begin_precise_teardown_with_successor(state, PreciseTeardownReason::Replacement, message)
        {
            tracing::error!(zone = %state.name, ?error, "Precise replacement teardown could not start");
            Self::discard_pending_precise_source_candidate(state);
            Self::freeze_precise_execution(state);
            Self::emit_player_state_snapshot(state, None).await;
            Self::emit_zone_sync_snapshot(state).await;
            Self::reply_precise_replacement_failure(state, message, PreciseCommitError::StaleExecution);
            return false;
        }
        Self::emit_player_state_snapshot(state, None).await;
        true
    }

    fn is_precise_teardown_successor(message: &ZoneMessage) -> bool {
        // Membership and supply changes wait for owned outputs to retire. Loop,
        // order and persisted delay updates do not replace transport intent.
        Self::replaces_ready_precise_operation(message) || matches!(message, ZoneMessage::AddDevice { .. })
    }

    fn validate_precise_replacement_message(
        state: &mut ZoneState,
        message: &ZoneMessage,
    ) -> Result<(), PreciseCommitError> {
        let requested = match message {
            ZoneMessage::SubmitAudioSource { grant, .. } => Some((Some(grant), PreciseOperationKind::ModeReplacement)),
            ZoneMessage::PlayAuthorized { grant, .. } => Some((grant.as_ref(), Self::precise_play_operation(state))),
            ZoneMessage::SeekAuthorized { grant, .. } => Some((grant.as_ref(), PreciseOperationKind::Seek)),
            ZoneMessage::LoadMusicListAuthorized { grant, .. }
            | ZoneMessage::NextAuthorized { grant, .. }
            | ZoneMessage::PreviousAuthorized { grant, .. }
            | ZoneMessage::NavigateTo { grant, .. } => Some((grant.as_ref(), PreciseOperationKind::TrackReplacement)),
            _ => None,
        };
        match requested {
            Some((grant, operation)) => Self::validate_precise_operation_grant(state, grant, operation),
            None => Ok(()),
        }
    }

    // A completed retirement no longer needs to defer configuration/topology
    // changes. Only a new transport intent or explicit termination supersedes
    // its pending command; the winner samples the latest configuration itself.
    fn replaces_ready_precise_operation(message: &ZoneMessage) -> bool {
        matches!(
            message,
            ZoneMessage::Play
                | ZoneMessage::PlayAuthorized { .. }
                | ZoneMessage::Pause
                | ZoneMessage::Stop
                | ZoneMessage::Seek { .. }
                | ZoneMessage::SeekAuthorized { .. }
                | ZoneMessage::LoadMusicList { .. }
                | ZoneMessage::LoadMusicListAuthorized { .. }
                | ZoneMessage::Next(_)
                | ZoneMessage::NextAuthorized { .. }
                | ZoneMessage::Previous(_)
                | ZoneMessage::NavigateTo { .. }
                | ZoneMessage::PreviousAuthorized { .. }
                | ZoneMessage::PrepareDelete { .. }
                | ZoneMessage::FreezeConfiguredPrecise { .. }
        )
    }

    fn is_playing_precise_replacement(message: &ZoneMessage) -> bool {
        if let ZoneMessage::DevicesUpdated { added, .. } = message {
            return !added.is_empty();
        }
        matches!(
            message,
            ZoneMessage::Play
                | ZoneMessage::PlayAuthorized { .. }
                | ZoneMessage::Seek { .. }
                | ZoneMessage::SeekAuthorized { .. }
                | ZoneMessage::LoadMusicList { .. }
                | ZoneMessage::LoadMusicListAuthorized { .. }
                | ZoneMessage::Next(_)
                | ZoneMessage::NextAuthorized { .. }
                | ZoneMessage::Previous(_)
                | ZoneMessage::NavigateTo { .. }
                | ZoneMessage::PreviousAuthorized { .. }
                | ZoneMessage::AddDevice { .. }
        )
    }

    fn participants_with_binding_changed_on_same_actor(
        state: &ZoneState,
        previous_participants: &[DeviceId],
        previous_binding_fingerprints: &HashMap<DeviceId, u64>,
        previous_active_devices: &HashMap<DeviceId, ActorRef<LocalDeviceMessage>>,
    ) -> Vec<DeviceId> {
        state
            .participants
            .iter()
            .filter(|device_id| previous_participants.contains(*device_id))
            .filter(|device_id| {
                previous_binding_fingerprints.get(*device_id)
                    != state.participant_binding_fingerprints.get(*device_id)
            })
            .filter(|device_id| {
                let previous_actor = previous_active_devices.get(*device_id);
                let current_actor = state.active_devices.get(*device_id);
                matches!((previous_actor, current_actor), (Some(previous_actor), Some(current_actor)) if previous_actor.get_id() == current_actor.get_id())
            })
            .cloned()
            .collect()
    }

    pub(super) async fn warn_if_output_loss_paused(state: &ZoneState, previous: PlaybackState) {
        if matches!(previous, PlaybackState::Playing | PlaybackState::Buffering)
            && state.playback_intent == PlaybackState::Playing
            && state.playback_state == PlaybackState::Paused
            && state.pause_reason == Some(PauseReason::NoActiveOutputDevice)
            && let Some(emit) = &state.emit_sender
        {
            emit.warning(WarningMsg {
                i18n_key: "zone-paused-no-output".into(),
                args: HashMap::from([("zone".into(), state.name.clone())]),
            })
            .await;
        }
    }

    fn clear_startup_content(state: &mut ZoneState) {
        state.music_list = None;
        state.music_ids.clear();
        state.play_cursors = None;
        state.current_index = None;
        state.current_track = None;
        state.position = PlaybackPosition::default();
        state.position_anchor_ms = 0;
        state.position_anchor_started_at = None;
        state.position.current_ms = 0;
    }

    async fn reconcile_startup(
        state: &mut ZoneState,
        input: ZoneStartupRestoreInput,
    ) -> anyhow::Result<ZoneStartupReconcileOutcome> {
        let persisted_snapshot_version = crate::db::AppDb::get()
            .get_committed_zone_sync_snapshot(state.zone_id.clone())
            .map_err(|error| anyhow::anyhow!("startup committed sync version read failed: {error}"))?
            .map(|committed| committed.snapshot.snapshot_version)
            .unwrap_or_default();
        state.snapshot_version = state.snapshot_version.max(persisted_snapshot_version);

        state.loop_mode = input.loop_mode;
        state.playback_order_mode = input.playback_order_mode;
        state.volume = input.volume;
        state.playback_state = PlaybackState::Stopped;
        state.playback_intent = PlaybackState::Stopped;
        state.pause_reason = None;
        state.playback_loop.stop();
        Self::stop_position_clock(state);
        Self::clear_startup_content(state);

        if let Some(music_list) = input.music_list {
            let (music_ids, play_cursors) = match Self::resolve_queue_runtime_order_from_working_order(&music_list)? {
                Some(runtime_order) => runtime_order,
                None => (
                    Self::resolve_music_ids_from_list(&music_list)?,
                    Self::resolve_play_cursors_from_list(&music_list)?,
                ),
            };
            let current_index = input.play_cursor.as_ref().and_then(|cursor| {
                play_cursors
                    .as_ref()
                    .and_then(|cursors| cursors.iter().position(|candidate| candidate == cursor))
            });
            state.music_list = Some(music_list);
            state.music_ids = music_ids;
            state.play_cursors = play_cursors;
            state.current_index = current_index;
            if let Some(current_index) = current_index
                && let Some(music_id) = state.music_ids.get(current_index).cloned()
            {
                state.playback_state = if input.playback_hint == PlaybackState::Paused {
                    PlaybackState::Paused
                } else {
                    PlaybackState::Stopped
                };
                state.playback_intent = state.playback_state;
                state.pause_reason = (state.playback_state == PlaybackState::Paused).then_some(PauseReason::User);
                state.position = input.position.unwrap_or_default();
                state.position.current_ms = state.position.current_ms.min(state.position.total_ms);
                state.position_anchor_ms = state.position.current_ms;
                let music = crate::db::AppDb::get().get_list_music(vec![music_id])?;
                if let Some(music) = music.into_iter().next() {
                    state.current_track = Some(TrackInfo {
                        id: music.meta.id.as_uuid(),
                        title: music.meta.title,
                        artist: (!music.meta.artist.is_empty()).then_some(music.meta.artist),
                        album: (!music.meta.album.is_empty()).then_some(music.meta.album),
                        duration_ms: state.position.total_ms,
                        ..Default::default()
                    });
                }
            }
        }

        Self::ensure_active_devices(state).await;
        if Self::try_refresh_sync_snapshot_from_device_manager_for_restore(state).await == RestoreStepOutcome::Failed {
            anyhow::bail!("startup runtime eligibility could not be read")
        }

        if startup_persistence_aborted(state) {
            anyhow::bail!("startup owner commit aborted")
        }
        let startup_abort_fence = state.startup_abort_fence.clone();
        let _owner_commit_permit = startup_abort_fence.acquire_owner_commit_permit().await?;
        let (committed_sync, authority_summary, owner_publication, _authority_changed) =
            Self::commit_and_publish_zone_sync_snapshot_admitted(state).await?;
        let disposition = match (authority_summary.can_accept_controls, authority_summary.is_available) {
            (true, true) => ZoneStartupDisposition::Open,
            (false, false) => ZoneStartupDisposition::Closed {
                reason: ZoneStartupClosedReason::Unavailable,
            },
            _ => anyhow::bail!("startup owner authority summary is inconsistent"),
        };
        let player_state = Self::build_player_state_snapshot_for_revision(
            state,
            None,
            owner_publication.snapshot.control_authority_revision,
        );
        if let Some(emit_sender) = &state.emit_sender {
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                emit_sender.player_state_changed(player_state.clone()),
            )
            .await
            .map_err(|_| anyhow::anyhow!("startup player publication timed out"))?;
        }

        Ok(ZoneStartupReconcileOutcome {
            disposition,
            committed_sync,
            authority_summary,
            owner_publication,
            player_state,
        })
    }

    fn prepare_player_state_projection(
        state: &mut ZoneState,
        expected_control_authority_revision: u64,
        expected_snapshot_version: u64,
        expected_music_list_id: Option<String>,
        generation_mismatch_reason: PlaybackProjectionChanged,
        sender_unavailable_reason: &'static str,
    ) -> Result<(
        std::sync::Arc<dyn lianyin_share::structs::emit::EmitSenderTrait>,
        CommittedZoneSyncSnapshot,
        PlayerState,
    )> {
        let current_control_authority_revision = Self::current_control_authority_revision();
        let committed_sync = Self::build_committed_sync_snapshot(state);
        let current_music_list_id = state.music_list.as_ref().map(|music_list| music_list.id.clone());
        if current_control_authority_revision != expected_control_authority_revision
            || committed_sync.snapshot.snapshot_version != expected_snapshot_version
            || current_music_list_id != expected_music_list_id
        {
            anyhow::bail!(generation_mismatch_reason);
        }

        let emit_sender = state
            .emit_sender
            .clone()
            .ok_or_else(|| anyhow::anyhow!(sender_unavailable_reason))?;
        let player_state =
            Self::build_player_state_snapshot_for_revision(state, None, current_control_authority_revision);
        Ok((emit_sender, committed_sync, player_state))
    }

    async fn publish_exact_playback_seed(state: &mut ZoneState, input: ZoneExactPlaybackSeedPublication) -> Result<()> {
        let (emit_sender, committed_sync, mut player_state) = Self::prepare_player_state_projection(
            state,
            input.expected_control_authority_revision,
            input.expected_snapshot_version,
            input.expected_music_list_id,
            PlaybackProjectionChanged::Seed,
            "subscribe_control_bar_seed_emit_sender_unavailable",
        )?;
        if input.order_projection_revision.is_none()
            && (input.active_working_order.is_some() || input.active_queue_playback_state.is_some())
        {
            anyhow::bail!(PlaybackProjectionChanged::Generation);
        }
        if let Some(revision) = input.order_projection_revision {
            let queue_id = player_state
                .music_list_id
                .clone()
                .ok_or(PlaybackProjectionChanged::Generation)?;
            Self::accept_order_projection(
                state,
                queue_id,
                revision,
                input.active_working_order,
                input.active_queue_playback_state,
            )?;
            player_state = Self::build_player_state_snapshot(state, None);
        }
        player_state.control_authority_publication_revision = Some(input.control_authority_publication_revision);
        player_state.zone_sync_snapshot_version = Some(committed_sync.snapshot.snapshot_version);

        emit_sender
            .zone_sync_changed(lianyin_share::structs::emit::ZoneSyncChangedMsg {
                snapshot: committed_sync.snapshot,
            })
            .await;
        emit_sender.player_state_changed(player_state).await;
        Ok(())
    }

    async fn publish_current_player_state(
        state: &mut ZoneState,
        input: ZoneCurrentPlayerStatePublication,
    ) -> Result<()> {
        let (emit_sender, _committed_sync, player_state) = Self::prepare_player_state_projection(
            state,
            input.expected_control_authority_revision,
            input.expected_snapshot_version,
            input.expected_music_list_id,
            PlaybackProjectionChanged::Generation,
            "player_state_publication_emit_sender_unavailable",
        )?;
        emit_sender.player_state_changed(player_state).await;
        Ok(())
    }

    async fn publish_order_projection(state: &mut ZoneState, input: ZoneOrderProjectionPublication) -> Result<()> {
        let (emit_sender, _committed_sync, _player_state) = Self::prepare_player_state_projection(
            state,
            input.expected_control_authority_revision,
            input.expected_snapshot_version,
            input.expected_music_list_id.clone(),
            PlaybackProjectionChanged::Generation,
            "player_state_publication_emit_sender_unavailable",
        )?;
        let queue_id = input
            .expected_music_list_id
            .ok_or(PlaybackProjectionChanged::Generation)?;
        Self::accept_order_projection(
            state,
            queue_id,
            input.order_projection_revision,
            input.active_working_order,
            input.active_queue_playback_state,
        )?;
        let player_state = Self::build_player_state_snapshot(state, None);
        emit_sender.player_state_changed(player_state).await;
        Ok(())
    }
}

#[ractor::async_trait]
impl Actor for Zone {
    type Msg = ZoneMessage;
    type State = ZoneState;
    type Arguments = ZoneArguments;

    async fn pre_start(
        &self,
        myself: ActorRef<Self::Msg>,
        args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        let startup_abort_fence = args.startup_abort_fence.clone();
        tokio::select! {
            _ = startup_abort_fence.wait_abort_requested() => {
                Err(anyhow::anyhow!("Zone startup aborted before pre_start completed").into())
            }
            result = async move {
        tracing::info!(zone_name = %args.name, zone_id = %args.zone_id, device_count = args.device_ids.len(), "Zone 启动");

        #[cfg(test)]
        wait_on_pre_start_test_gate().await;

        let mut zone_audio_hub = ZoneAudioHub::default();
        zone_audio_hub.set_lifecycle_clock(args.lifecycle_clock);
        let startup_reconcile_deferred = args.startup_reconcile_deferred;
        let (saved_mixing, output_levels) = crate::db::AppDb::get()
            .get_zone_config(args.zone_id.clone())
            .ok().flatten()
            .map(|config| (config.mixing, config.output_levels))
            .unwrap_or_default();
        let mut state = ZoneState {
            control_requests: Default::default(),
            shared_snapshot: Default::default(),
            zone_id: args.zone_id,
            zone_lifetime_id: args.zone_lifetime_id,
            name: args.name,
            myself,
            device_manager: args.device_manager,
            emit_sender: args.emit_sender,
            startup_abort_fence: args.startup_abort_fence,
            // 保留全部 device_ids（含 `remote:` 前缀）：
            // 远端设备在启动时 proxy 可能未就绪，但绑定关系需要保留；
            // endpoint recovery 只唤醒持久化关系的 typed resume，成功建立
            // session 后再由 DeviceManager 显式 attach。
            device_ids: args.device_ids,
            active_devices: HashMap::new(),
            delete_remote_proxy_handoff: None,

            precise_outputs: HashMap::new(),
            retiring_executions: HashMap::new(),
            precise_cleanup_reassessment: Default::default(),
            ready_renderer_reassessment: Default::default(),
            precise_remove_waiters: HashMap::new(),
            precise_admission_cleanup: Vec::new(),
            precise_member_admissions: HashMap::new(),
            precise_playback_admission: None,
            pending_output_route_play: None,
            pending_output_route_add: HashMap::new(),
            consumed_output_route_failures: Vec::new(),
            consumed_output_route_delivery_epochs: std::collections::VecDeque::new(),
            music_list: None,
            music_ids: Vec::new(),
            play_cursors: None,
            current_index: None,
            current_track: None,
            playback_state: PlaybackState::Stopped,
            playback_intent: PlaybackState::Stopped,
            pause_reason: None,
            position: PlaybackPosition {
                current_ms: 0,
                total_ms: 0,
                buffer_fill: 0.0,
            },
            position_anchor_ms: 0,
            position_anchor_started_at: None,





            ready_precise_operation: None,





            loop_mode: PlaybackLoopMode::RepeatQueue,
            playback_order_mode: PlaybackOrderMode::Sequential,
            volume: 1.0,
            output_levels,
            playback_loop: Default::default(),
            is_transitioning: false,
            last_save_time: std::time::Instant::now(),
            playback_tick_count: 0,
            endpoint_server: args.endpoint_server,
            suppress_persist_on_stop: false,
            suppress_committed_sync_persistence: false,
            transport_preference: args.transport_preference,
            source_preference: args.source_preference,
            endpoint_clock_registry: args.endpoint_clock_registry,
            sync_state: ZoneSyncState::Frozen,
            participants: Vec::new(),
            excluded_devices: Vec::new(),
            snapshot_version: 0,
            participant_epochs: HashMap::new(),
            participant_binding_fingerprints: HashMap::new(),
            participant_runtime_binding_identities: HashMap::new(),
            last_versioned_sync_snapshot: None,
            zone_audio_hub,
            audio_broadcaster: None,
            precise_source: None,
            precise_source_candidate: None,
            full_playback_eligible: false,
            pending_precise_source_candidate: None,

            pending_device_activations: HashMap::new(),
            source_preparation: Default::default(),
            source_failures: Default::default(),
            lyrics_revision: 0,
            accepted_order_projection: None,
            producer_stop_flag: Arc::new(AtomicBool::new(false)),
            producer_push_gate: Arc::new(AtomicBool::new(false)),
            device_recovery_state: HashMap::new(),
            pending_offline_devices: HashSet::new(),
            producer_handle: None,
            audio_inputs: audio_inputs::AudioInputs::loaded(saved_mixing),
        };
        if let Some(registry) = &state.endpoint_clock_registry {
            Self::remove_endpoint_clock_bindings_for_zone_device_ids(&state.device_ids, registry);
        }
        if !startup_reconcile_deferred {
            match crate::db::AppDb::get().get_committed_zone_sync_snapshot(state.zone_id.clone()) {
                Ok(Some(committed)) => Self::restore_committed_sync_snapshot(&mut state, committed),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(zone_id = %state.zone_id, error = %error, "读取 Zone 同步快照 checkpoint 失败")
                }
            }
            // Physical outputs create their runtime actor lazily. Prepare the
            // configured outputs before projecting eligibility, as startup
            // restoration already does; otherwise a new idle Zone stays closed.
            Self::ensure_active_devices(&mut state).await;
            Self::refresh_sync_snapshot_from_device_manager(&mut state).await;
        }
        Ok(state)
            } => result,
        }
    }

    #[tracing::instrument(skip_all, fields(zone_id = %state.zone_id, zone = %state.name))]
    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            ZoneMessage::OutputRouteReadyCommitGranted {
                envelope,
                acknowledge_to,
                control_authority_revision,
            } => {
                Box::pin(self.handle_output_route_ready(
                    myself,
                    envelope,
                    acknowledge_to,
                    control_authority_revision,
                    state,
                ))
                .await
            }
            message => Box::pin(self.handle_zone_message(myself, message, state)).await,
        }
    }

    async fn post_stop(&self, _myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        tracing::info!(zone = %state.name, zone_id = %state.zone_id, "Zone stopped");
        Self::close_shared_observers(
            state,
            if state.suppress_persist_on_stop {
                lianyin_share::structs::zone_control::ZoneAccessError::ZoneGone
            } else {
                lianyin_share::structs::zone_control::ZoneAccessError::HostUnavailable
            },
        );
        state.control_requests.shutdown();
        Self::cancel_selected_track_request(state);
        state.source_preparation.selection.take();
        for device_id in state.pending_device_activations.keys().cloned().collect::<Vec<_>>() {
            Self::cancel_pending_device_activation(state, &device_id);
        }

        Self::cancel_source_preparation(state);
        state.source_preparation.replacement.take();
        Self::discard_pending_precise_source_candidate(state);
        Self::discard_ready_precise_operation(state);
        Self::require_full_seek_retirement(state, None);
        Self::reset_precise_producer(state);
        drop(std::mem::take(&mut state.audio_inputs));
        state.source_preparation.file_session.close();
        // Drop cancels pending admissions and releases any prepared inputs
        // still held by their result channels or uncommitted outputs.
        state.precise_playback_admission.take();
        state.precise_member_admissions.clear();
        state.precise_admission_cleanup.clear();

        #[cfg(test)]
        wait_on_post_stop_test_gate().await;

        let delete_remote_proxy_handoff = state.delete_remote_proxy_handoff.take();

        if let Some(remote_proxies) = &delete_remote_proxy_handoff {
            for proxy in remote_proxies {
                proxy.stop(Some("Zone delete remote proxy release handoff".to_string()));
            }
        }

        Self::stop_position_clock(state);
        state.playback_loop.stop();
        if !state.suppress_persist_on_stop && !startup_persistence_aborted(state) {
            let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
            Self::save_playback_state(state, current_music_id).await;
        }

        if let Some(registry) = &state.endpoint_clock_registry {
            Self::remove_endpoint_clock_bindings_for_zone_device_ids(&state.device_ids, registry);
        }
        state.endpoint_clock_registry = None;

        let precise_outputs = std::mem::take(&mut state.precise_outputs).into_iter().chain(
            std::mem::take(&mut state.retiring_executions)
                .into_values()
                .flat_map(|retired| retired.outputs),
        );
        for (device_id, _) in state.active_devices.drain() {
            if let Some(device_manager) = &state.device_manager {
                let _ = device_manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                    device_id,
                    user: DeviceUser::Zone(state.zone_id.clone()),
                });
            }
        }
        // Normal deletion reaches post_stop only after its Precise barrier.
        // Abnormal shutdown still addresses the original acquired Actor; its
        // renderer/session owner retains the actual finalization responsibility.
        for (device_id, binding) in precise_outputs {
            if is_local_device(&device_id) {
                let _ = binding.actor.cast(LocalDeviceMessage::EvictPipeline {
                    session_id: binding.scope.session_id(),
                    reason: SessionLifecycleReason::Shutdown,
                    reply: None,
                });
            } else {
                let actor = binding.actor.clone();
                let session_id = binding.scope.session_id();
                let execution = binding.execution;
                tokio::spawn(async move {
                    let result = call!(actor, |reply| LocalDeviceMessage::ClearZoneStream {
                        member_only: false,
                        session_id,
                        stream_id: execution.stream_id,
                        generation: execution.generation,
                        participant_epoch: execution.participant_epoch,
                        reply,
                    });
                    if !matches!(result, Ok(Ok(()))) {
                        tracing::warn!("shutdown synchronized output cleanup remains unproven");
                    }
                });
            }
        }
        // A local output may own the decoder whose Range server was started by
        // this Zone. It must receive EvictPipeline before we join that server.
        state.source_preparation.tasks.join(true).await;
        if !state.suppress_persist_on_stop && !startup_persistence_aborted(state) {
            Self::refresh_sync_snapshot_from_device_manager(state).await;
        }
        Ok(())
    }
}

impl Zone {
    // Delivery orchestration is separate from the playback handler:
    // reconciliation calls it once, publication retries never re-enter it.
    async fn handle_output_route_ready(
        &self,
        myself: ActorRef<ZoneMessage>,
        envelope: ZoneOutputRouteDeliveryEnvelope,
        acknowledge_to: ActorRef<ZoneManagerMessage>,
        control_authority_revision: u64,
        state: &mut ZoneState,
    ) -> Result<(), ActorProcessingErr> {
        state.source_preparation.tasks.join(false).await;

        if envelope.delivery.zone_id != state.zone_id || envelope.delivery.zone_lifetime_id != state.zone_lifetime_id {
            return Ok(());
        }
        match Self::output_route_delivery_stage(state, envelope.delivery.epoch) {
            Some(OutputRouteDeliveryStage::Committed) => {
                Self::acknowledge_output_route_delivery(&acknowledge_to, envelope);
                return Ok(());
            }
            Some(OutputRouteDeliveryStage::Prepared | OutputRouteDeliveryStage::Reconciled) => {}
            None => return Ok(()),
        }
        let ZoneOutputRouteDeliveryPayload::Ready {
            device_id,
            covered_failure_epochs,
            ..
        } = envelope.delivery.payload.clone()
        else {
            return Ok(());
        };
        if Self::output_route_delivery_stage(state, envelope.delivery.epoch) == Some(OutputRouteDeliveryStage::Prepared)
        {
            if !Self::clear_covered_output_route_failures(state, &device_id, &covered_failure_epochs).await {
                return Ok(());
            }
            // Use the whole ordinary path, including its admission and
            // retirement owners. An Ok may transfer the fact to their
            // deferred topology; it does not promise resumed audio.
            Box::pin(self.handle_zone_message(
                myself.clone(),
                ZoneMessage::DevicesUpdated {
                    removed: Vec::new(),
                    added: vec![device_id],
                    control_authority_revision,
                },
                state,
            ))
            .await?;
            Self::record_output_route_delivery_stage(
                state,
                envelope.delivery.epoch,
                OutputRouteDeliveryStage::Reconciled,
            );
        }
        if let Err(error) = Self::commit_output_route_ready_settlement(state).await {
            tracing::warn!(
                zone_id = %state.zone_id,
                error = %error,
                "output route Ready publication remains pending without replaying resource or topology effects"
            );
            return Ok(());
        }
        state
            .consumed_output_route_failures
            .retain(|failure| !covered_failure_epochs.contains(&failure.delivery_epoch));
        Self::record_consumed_output_route_delivery(state, envelope.delivery.epoch);
        Self::acknowledge_output_route_delivery(&acknowledge_to, envelope);
        return Ok(());
    }

    async fn handle_zone_message(
        &self,
        myself: ActorRef<ZoneMessage>,
        message: ZoneMessage,
        state: &mut ZoneState,
    ) -> Result<(), ActorProcessingErr> {
        let mut message = message;
        if let ZoneMessage::DevicesUpdated { removed, .. } = &message {
            let local_noisy = removed.iter().any(|(id, reason)| {
                !id.starts_with("remote:")
                    && matches!(reason, DeviceLostReason::HeadphonesDisconnected)
                    && state.active_devices.contains_key(id)
            });
            let healthy = state
                .active_devices
                .keys()
                .any(|id| !removed.iter().any(|(removed, _)| removed == id));
            if local_noisy && !healthy {
                // Consume the earlier NOISY intent in this turn. A self-cast
                // Pause would run after newer Play/Stop already in the mailbox.
                // Reuse the ordinary pause/cleanup path before this loss, while
                // the next mailbox turn remains free to replace its intent.
                Box::pin(self.handle_zone_message_body(myself.clone(), ZoneMessage::Pause, state)).await?;
                let ZoneMessage::DevicesUpdated { removed, .. } = &mut message else {
                    unreachable!()
                };
                for (_, reason) in removed {
                    if matches!(reason, DeviceLostReason::HeadphonesDisconnected) {
                        *reason = DeviceLostReason::LocalRuntimeError("headphones disconnected".into());
                    }
                }
            }
        }
        Box::pin(self.handle_zone_message_body(myself, message, state)).await?;
        if state.source_preparation.pending_seek_quiet.is_some() {
            Self::settle_seek_quiet(state).await;
        }
        Ok(())
    }

    async fn handle_zone_message_body(
        &self,
        myself: ActorRef<ZoneMessage>,
        message: ZoneMessage,
        state: &mut ZoneState,
    ) -> Result<(), ActorProcessingErr> {
        state.source_preparation.tasks.join(false).await;
        let message = match message {
            ZoneMessage::ObserveSharedState {
                target,
                client,
                browse_queue_id,
                browse_entry_ids,
                reply,
            } => {
                let _ = reply.send(Self::observe_shared_state(
                    state,
                    target,
                    client,
                    browse_queue_id,
                    browse_entry_ids,
                ));
                return Ok(());
            }
            ZoneMessage::PublishSharedState => {
                Self::publish_shared_state(state);
                return Ok(());
            }
            ZoneMessage::InvalidateSharedQueue { queue_id } => {
                Self::invalidate_shared_queue(state, &queue_id);
                return Ok(());
            }
            ZoneMessage::OpenInputSession { client, resume, reply } => {
                let result =
                    Self::command_member(state, client).and_then(|member| state.control_requests.open(&member, resume));
                let _ = reply.send(result);
                return Ok(());
            }
            ZoneMessage::CommitQueueEdit {
                input,
                admission_error,
                reply,
            } => {
                let _ = reply.send(Self::commit_queue_edit(state, input, admission_error));
                return Ok(());
            }
            ZoneMessage::CommitWorkspaceEdit { input, reply } => {
                let _ = reply.send(Self::commit_workspace_edit(state, input));
                return Ok(());
            }
            ZoneMessage::CompleteSelectionContent { id, selection, reply } => {
                let _ = reply.send(Self::complete_selection_content(state, id, selection));
                return Ok(());
            }
            ZoneMessage::RemoteControlResult {
                client,
                operation_id,
                reply,
            } => {
                let result = Self::command_member(state, client)
                    .and_then(|member| state.control_requests.result(&member, operation_id));
                let _ = reply.send(result);
                return Ok(());
            }
            ZoneMessage::RemoteControl {
                client,
                request,
                selection,
                reply,
            } => {
                let Some(command) = Self::accept_remote_control(state, client, request, selection, reply) else {
                    return Ok(());
                };
                command
            }
            ZoneMessage::RevokeClientPreparation {
                lifetime,
                client,
                membership_id,
                reply,
            } => {
                if lifetime == state.zone_lifetime_id {
                    state.control_requests.remove_member(client, membership_id);
                    Self::revoke_member_preparation(state, client, membership_id).await;
                    Self::publish_shared_state(state);
                }
                let _ = reply.send(());
                return Ok(());
            }
            message => message,
        };
        let (message, input_id) = match message {
            ZoneMessage::ControlRequest { id, entry, mut command } => {
                if id < state.source_preparation.latest_input_id
                    || entry.as_ref().is_some_and(|entry| {
                        !Self::entry_intent_is_current(state, entry, matches!(command.as_ref(), ZoneMessage::Pause))
                    })
                {
                    Self::reply_precise_replacement_failure(
                        state,
                        *command,
                        PreciseCommitError::PlaybackCancelled(lianyin_share::structs::invoke::PlaybackActionCancelled),
                    );
                    return Ok(());
                }
                {
                    if let Err(error) = Self::validate_precise_replacement_message(state, &command) {
                        Self::reply_precise_replacement_failure(state, *command, error);
                        return Ok(());
                    }
                }
                if state.source_preparation.replacement.is_some()
                    && matches!(command.as_ref(), ZoneMessage::SeekAuthorized { .. })
                {
                    Self::reply_precise_replacement_failure(state, *command, PreciseCommitError::StaleExecution);
                    return Ok(());
                }
                state.source_preparation.latest_input_id = id;
                if let ZoneMessage::SeekAuthorized { position_ms, .. } = command.as_mut()
                    && !Self::has_uncommitted_selection(state)
                    && Self::playback_source_projection(state).can_seek
                {
                    *position_ms = Self::clamp_position(state.position.total_ms, *position_ms);
                }
                (*command, Some(id))
            }
            message => (message, None),
        };
        let Some(message) = Self::handle_audio_input_message(state, message).await else {
            return Ok(());
        };
        let from_selection_effect = matches!(&message, ZoneMessage::SelectionCommand { .. });
        let message = match message {
            ZoneMessage::SelectTrack { request, reply } => {
                Self::cancel_audio_for_selection(state).await;
                Self::begin_selected_track_request(state, request, selection::SelectionReply::Invoke(reply)).await;
                return Ok(());
            }
            ZoneMessage::SelectionFinished { guard, result } => {
                Self::finish_selected_track_request(state, &guard, result).await;
                return Ok(());
            }
            ZoneMessage::SelectionCommand {
                guard,
                queue_publication,
                command,
            } => {
                if !Self::selection_command_is_current(state, &guard) {
                    Self::reply_precise_replacement_failure(
                        state,
                        *command,
                        PreciseCommitError::PlaybackCancelled(lianyin_share::structs::invoke::PlaybackActionCancelled),
                    );
                    return Ok(());
                }
                let mut command = *command;
                #[cfg(test)]
                crate::music_player::selection::queue_stage_test_gate::wait(&command).await;
                if let Err(error) = Self::filter_queue_message_membership(&mut command)
                    .and_then(|()| Self::stage_selected_queue(state, &command))
                {
                    Self::reply_precise_replacement_failure(state, command, error);
                    return Ok(());
                }
                drop(queue_publication);
                command
            }
            message => message,
        };

        if let ZoneMessage::RemoteBindingRecovered { device_id, actor_id } = &message {
            Self::recover_precise_member_binding(state, device_id.clone(), *actor_id);
            return Ok(());
        }

        let message = match message {
            ZoneMessage::RemoteRendererClockReady { device_id, actor_id } => {
                if !Self::accept_ready_renderer_clock(state, &device_id, actor_id) {
                    return Ok(());
                }
                ZoneMessage::RefreshPreciseTopologyAfterTeardown {
                    device_ids: vec![device_id],
                }
            }
            message => message,
        };

        // A cleanup wake carries one already accepted new binding fact. Keep
        // that provenance in this owner turn instead of casting it away into
        // an indistinguishable duplicate DevicesUpdated notification.
        let (message, reassessed_members) = match message {
            ZoneMessage::RefreshPreciseTopologyAfterTeardown { device_ids }
                if state.zone_audio_hub.committed_execution().is_some()
                    && state.zone_audio_hub.teardown_transaction().is_none()
                    && state.precise_playback_admission.is_none() =>
            {
                let members = device_ids.iter().cloned().collect::<HashSet<_>>();
                (
                    ZoneMessage::DevicesUpdated {
                        removed: Vec::new(),
                        added: device_ids,
                        control_authority_revision: Self::current_control_authority_revision(),
                    },
                    members,
                )
            }
            message => (message, HashSet::new()),
        };
        let message = match message {
            ZoneMessage::ToggleAuthorized {
                grants,
                pause_policy,
                reply,
            } => {
                use crate::music_player::types::TogglePausePolicy;
                use lianyin_share::structs::player_state::PlaybackControlAction;
                if reply.is_closed() {
                    return Ok(());
                }
                match Self::playback_control_projection(state).next_action {
                    PlaybackControlAction::Pause => {
                        match pause_policy {
                            TogglePausePolicy::Ignore => {
                                let _ = reply.send(Ok(()));
                                return Ok(());
                            }
                            TogglePausePolicy::Reject => {
                                let _ = reply.send(Err(PreciseCommitError::ControlPhaseBlocked));
                                return Ok(());
                            }
                            TogglePausePolicy::Allow => {}
                        }
                        // Like the explicit Pause facade, acknowledge delivery;
                        // resource retirement remains owned by the existing path.
                        let _ = reply.send(Ok(()));
                        ZoneMessage::Pause
                    }
                    PlaybackControlAction::Play => {
                        let (play, resume) = match grants {
                            Ok(grants) => grants,
                            Err(error) => {
                                let _ = reply.send(Err(error));
                                return Ok(());
                            }
                        };
                        let grant = if Self::precise_play_operation(state) == PreciseOperationKind::Resume {
                            resume
                        } else {
                            play
                        };
                        ZoneMessage::PlayAuthorized {
                            grant: Some(grant),
                            reply,
                        }
                    }
                }
            }
            message => message,
        };
        if matches!(
            &message,
            ZoneMessage::Pause | ZoneMessage::Stop | ZoneMessage::PrepareDelete { .. }
        ) {
            state.ready_renderer_reassessment.clear();
            if let Some(deadline) = Self::file_recovery_window(state) {
                state.zone_audio_hub.cancel_recovery_window(deadline.execution_id);
            }
        }
        // Repeating Play while this entry is already being prepared does not
        // transfer ownership (and cancellation) to a different member.
        let preparing_play =
            state.source_preparation.current.as_ref().is_some_and(|pending| {
                matches!(pending.message, ZoneMessage::Play | ZoneMessage::PlayAuthorized { .. })
            });
        if !from_selection_effect
            && (preparing_play || Self::has_uncommitted_selection(state))
            && let ZoneMessage::PlayAuthorized { reply, grant } = message
        {
            if let Err(error) =
                Self::validate_precise_operation_grant(state, grant.as_ref(), Self::precise_play_operation(state))
            {
                let _ = reply.send(Err(error));
            } else if preparing_play || Self::selected_track_is_waiting(state) {
                let _ = reply.send(Ok(()));
            } else {
                let authority =
                    Self::input_authority_from_grant(grant.as_ref(), Self::current_control_authority_revision());
                Self::retry_selected_track_request(state, reply, input_id, authority).await;
            }
            return Ok(());
        }
        let Some(message) = Self::begin_output_route_play(state, message) else {
            return Ok(());
        };
        let Some(message) = Self::handle_audio_input_control(state, message).await else {
            return Ok(());
        };
        if matches!(
            &message,
            ZoneMessage::Pause | ZoneMessage::Stop | ZoneMessage::PrepareDelete { .. }
        ) {
            Self::cancel_selected_track_request(state);
        }
        if Self::has_uncommitted_selection(state) {
            if let ZoneMessage::SeekAuthorized {
                position_ms,
                grant,
                reply,
            } = message
            {
                let authority =
                    Self::input_authority_from_grant(grant.as_ref(), Self::current_control_authority_revision());
                Self::seek_selected_request(state, position_ms, input_id, authority, reply).await;
                return Ok(());
            }
        }
        if matches!(
            &message,
            ZoneMessage::Next(_)
                | ZoneMessage::Previous(_)
                | ZoneMessage::NextDirectControl(_)
                | ZoneMessage::PreviousDirectControl(_)
                | ZoneMessage::NextAuthorized { .. }
                | ZoneMessage::PreviousAuthorized { .. }
        ) {
            Self::begin_manual_navigation(state, message, input_id).await;
            return Ok(());
        }
        if matches!(&message, ZoneMessage::AutoNext { .. }) && Self::has_uncommitted_selection(state) {
            return Ok(());
        }
        let mut message = message;
        if let Err(error) = Self::filter_queue_message_membership(&mut message) {
            Self::reply_precise_replacement_failure(state, message, error);
            return Ok(());
        }
        // New explicit intents own the next attempt. Retirement bookkeeping
        // remains intact; only the previous source policy and UI notices clear.
        if matches!(
            &message,
            ZoneMessage::PlayAuthorized { .. }
                | ZoneMessage::NextAuthorized { .. }
                | ZoneMessage::NavigateTo { .. }
                | ZoneMessage::PreviousAuthorized { .. }
                | ZoneMessage::LoadMusicListAuthorized { .. }
                | ZoneMessage::Next(_)
                | ZoneMessage::Previous(_)
                | ZoneMessage::NextDirectControl(_)
                | ZoneMessage::PreviousDirectControl(_)
                | ZoneMessage::LoadMusicList { .. }
                | ZoneMessage::Stop
        ) && (Self::validate_precise_replacement_message(state, &message).is_ok())
        {
            state.source_failures.notices.clear();
        }
        let (message, source_ready_context, mut source_candidate) = match message {
            ZoneMessage::SourcePreparationResolved { id } => {
                if state
                    .source_preparation
                    .current
                    .as_ref()
                    .is_none_or(|pending| pending.id != id)
                {
                    return Ok(());
                }
                let mut pending = state.source_preparation.current.take().expect("matched source owner");
                if !Self::queue_candidate_is_valid(pending.queue_candidate.as_ref()) {
                    pending.cancellation.cancel();
                    state.source_preparation.tasks.register(pending.worker);
                    Self::reply_precise_replacement_failure(state, pending.message, PreciseCommitError::StaleExecution);
                    return Ok(());
                }
                let result = pending.result.try_recv();
                state.source_preparation.tasks.register(pending.worker);
                match result {
                    Ok(Ok(candidate)) => {
                        if let Some(execution_id) = pending.replacement_execution {
                            if state
                                .zone_audio_hub
                                .committed_execution()
                                .is_none_or(|execution| execution.execution_id != execution_id)
                                || state.playback_intent != PlaybackState::Playing
                                || Self::precise_replacement_candidate_target(state, &pending.message)
                                    .is_some_and(|(music_id, _)| music_id != candidate.music_id)
                                || Self::validate_precise_replacement_message(state, &pending.message).is_err()
                            {
                                Self::reply_precise_replacement_failure(
                                    state,
                                    pending.message,
                                    PreciseCommitError::StaleExecution,
                                );
                                return Ok(());
                            }
                            state.pending_precise_source_candidate = Some(candidate);
                            let auto_next = matches!(&pending.message, ZoneMessage::AutoNext { .. });
                            if !Self::finish_precise_source_replacement(state, pending.message).await && auto_next {
                                state.is_transitioning = false;
                                Self::reset_precise_producer(state);
                                Self::freeze_precise_execution(state);
                                state.playback_state = PlaybackState::Error;
                                state.sync_state = ZoneSyncState::Frozen;
                                Self::emit_zone_sync_snapshot(state).await;
                                Self::emit_player_state_snapshot(state, None).await;
                            }
                            return Ok(());
                        }
                        if let Err(error) = Self::filter_queue_message_membership(&mut pending.message) {
                            Self::reply_precise_replacement_failure(state, pending.message, error);
                            return Ok(());
                        }
                        (pending.message, pending.ready, Some(candidate))
                    }
                    failed => {
                        let mut error = match failed {
                            Ok(Err(error)) => error,
                            _ => PreciseCommitError::MissingProducer,
                        };
                        if pending.replacement_execution.is_some_and(|execution_id| {
                            state
                                .zone_audio_hub
                                .committed_execution()
                                .is_none_or(|execution| execution.execution_id != execution_id)
                        }) || (pending.replacement_execution.is_some()
                            && state.playback_intent != PlaybackState::Playing)
                        {
                            Self::reply_precise_replacement_failure(
                                state,
                                pending.message,
                                PreciseCommitError::StaleExecution,
                            );
                            return Ok(());
                        }
                        let message = pending.message;
                        if let PreciseCommitError::SourceFailure(failure) = error {
                            error = Self::report_source_preparation_failure(state, None, failure);
                            // Ownership retains cleanup responsibility, not proof
                            // of playable audio. A normally drained old source
                            // cannot carry a failed replacement, including a manual
                            // Next accepted at the same completion boundary.
                            let completed_source_drained = state
                                .current_track
                                .as_ref()
                                .is_some_and(|track| state.zone_audio_hub.completed_source_drained(track.id));
                            let selecting_only = matches!(&message, ZoneMessage::NavigateTo { activate: false, .. });
                            if !selecting_only
                                && (completed_source_drained || state.zone_audio_hub.owned_execution().is_none())
                            {
                                state.zone_audio_hub.cancel_source_continuation();
                                state.pending_precise_source_candidate = None;
                                Self::discard_ready_precise_operation(state);
                                state.playback_intent = PlaybackState::Paused;
                                state.playback_state = PlaybackState::Paused;
                                state.pause_reason = Some(PauseReason::SourceFailure);
                                state.is_transitioning = false;
                                state.playback_loop.stop();
                                if completed_source_drained {
                                    let _ = Self::begin_precise_teardown_with_successor(
                                        state,
                                        PreciseTeardownReason::Pause,
                                        ZoneMessage::Pause,
                                    );
                                } else {
                                    drop(pending.ready.take());
                                    Self::defer_seek_quiet(
                                        state,
                                        PlaybackState::Paused,
                                        Some(PauseReason::SourceFailure),
                                    );
                                }
                            }
                            Self::emit_player_state_snapshot(state, None).await;
                            Self::reply_precise_replacement_failure(state, message, error);
                            return Ok(());
                        }
                        if matches!(&message, ZoneMessage::AutoNext { .. }) {
                            state.is_transitioning = false;
                            Self::reset_precise_producer(state);
                            Self::freeze_precise_execution(state);
                            state.playback_state = PlaybackState::Error;
                            state.sync_state = ZoneSyncState::Frozen;
                            Self::emit_zone_sync_snapshot(state).await;
                            Self::emit_player_state_snapshot(state, None).await;
                        } else if state.zone_audio_hub.owned_execution().is_none() {
                            state.playback_state = PlaybackState::Error;
                            Self::emit_player_state_snapshot(state, None).await;
                        }
                        Self::reply_precise_replacement_failure(state, message, error);
                        return Ok(());
                    }
                }
            }
            message => (message, None, None),
        };
        if Self::quiet_command_is_idle(state, &message) {
            return Ok(());
        }
        if Self::retire_cancelled_seek(state, &message).await {
            return Ok(());
        }
        if matches!(&message, ZoneMessage::Stop | ZoneMessage::PrepareDelete { .. }) {
            state.source_preparation.clear_seek();
        }
        if matches!(
            &message,
            ZoneMessage::Pause
                | ZoneMessage::Stop
                | ZoneMessage::PrepareDelete { .. }
                | ZoneMessage::FreezeConfiguredPrecise { .. }
        ) {
            Self::cancel_source_preparation(state);
            Self::cancel_precise_member_admissions(state);
        }
        let message = match message {
            ZoneMessage::RemoveDevice { device_id, reply } if parse_remote_device_id(&device_id).is_some() => {
                Self::remove_remote_member_locally(state, device_id, reply).await;
                Self::publish_shared_state(state);

                return Ok(());
            }
            ZoneMessage::RemoteProxyDetached { actor_id } => {
                // Reuse the original-Actor consumer, not the current device lookup.
                // This retires local ownership, without claiming remote silence.
                Self::consume_precise_remote_proxy_termination(state, actor_id).await;
                Self::publish_shared_state(state);
                return Ok(());
            }
            message => message,
        };
        if let ZoneMessage::RemoteSessionReleased { actor_id } = &message {
            Self::consume_precise_remote_proxy_termination(state, *actor_id).await;

            Self::publish_shared_state(state);
            return Ok(());
        }
        // Replayed membership is a binding refresh, not an instruction to
        // replace a healthy execution. DevicesUpdated already compares the
        // actual binding and still admits a changed binding for the same ID.
        let message = match message {
            ZoneMessage::AddDevice { device_id, reply } if state.device_ids.contains(&device_id) => {
                // Membership already exists; as with ReconcileAttachedDevice,
                // this acknowledgement does not promise media admission.
                let _ = reply.send(Ok(()));
                ZoneMessage::DevicesUpdated {
                    removed: Vec::new(),
                    added: vec![device_id],
                    control_authority_revision: Self::current_control_authority_revision(),
                }
            }
            message => message,
        };
        let message = match message {
            ZoneMessage::OutputRouteDelivery {
                envelope,
                acknowledge_to,
                control_authority_revision,
            } => {
                if envelope.delivery.zone_id != state.zone_id
                    || envelope.delivery.zone_lifetime_id != state.zone_lifetime_id
                {
                    return Ok(());
                }
                let observed_stage = Self::output_route_delivery_stage(state, envelope.delivery.epoch);
                match envelope.delivery.payload.clone() {
                    ZoneOutputRouteDeliveryPayload::Fatal(notification) => {
                        if observed_stage == Some(OutputRouteDeliveryStage::Committed) {
                            Self::acknowledge_output_route_delivery(&acknowledge_to, envelope);
                            return Ok(());
                        }
                        let acknowledge = Self::output_route_failure_is_acknowledgeable(state, &notification);
                        let changed = Self::commit_output_route_failure_delivery(
                            state,
                            envelope.delivery.epoch,
                            notification.clone(),
                        );
                        if changed || acknowledge || Self::output_route_failure_is_acknowledgeable(state, &notification)
                        {
                            Self::record_consumed_output_route_delivery(state, envelope.delivery.epoch);
                            Self::acknowledge_output_route_delivery(&acknowledge_to, envelope);
                        }
                        if !changed {
                            return Ok(());
                        }
                        if !Self::output_route_scope_is_current(state, &notification.output_scope) {
                            // Candidate/retired resources retain their original
                            // owner. Cancel a matching candidate's commit right;
                            // Fatal itself is never a termination proof and must
                            // not remove a same-ID successor.
                            Self::invalidate_preparing_output_route_scope(state, &notification.output_scope);
                            return Ok(());
                        }
                        // The exact scope was checked in this mailbox turn.
                        // Reuse the playback owner's failure handling before any successor
                        // can replace the binding; never queue a broad ID-only
                        // removal to be interpreted against a later instance.
                        ZoneMessage::DevicesUpdated {
                            removed: vec![(
                                notification.output_scope.participant_id,
                                DeviceLostReason::LocalRuntimeError("output teardown unproven".into()),
                            )],
                            added: Vec::new(),
                            control_authority_revision,
                        }
                    }
                    ZoneOutputRouteDeliveryPayload::Ready { .. } => {
                        match observed_stage {
                            Some(OutputRouteDeliveryStage::Committed) => {
                                // Re-enter validation so a lost completion or
                                // ZoneManager replacement can rebuild its
                                // routing-only grant state.
                                Self::prepare_output_route_ready(&acknowledge_to, envelope);
                            }
                            Some(OutputRouteDeliveryStage::Prepared | OutputRouteDeliveryStage::Reconciled) => {
                                Self::prepare_output_route_ready(&acknowledge_to, envelope);
                            }
                            None => {
                                Self::record_output_route_delivery_stage(
                                    state,
                                    envelope.delivery.epoch,
                                    OutputRouteDeliveryStage::Prepared,
                                );
                                Self::prepare_output_route_ready(&acknowledge_to, envelope);
                            }
                        }
                        return Ok(());
                    }
                }
            }
            message => message,
        };

        if let ZoneMessage::DevicesUpdated { added, .. } = &message
            && (state.zone_audio_hub.committed_execution().is_none()
                || state.zone_audio_hub.teardown_transaction().is_some()
                || state.precise_playback_admission.is_some())
        {
            // Group preparation/retirement retains its existing deferred facts.
            // The committed member path records only refreshed new facts below.
            Self::remember_precise_cleanup_reassessment(state, added);
        }
        if let ZoneMessage::DrivePreciseMemberAdmission { id } = &message {
            if let Some((device_id, result)) = Self::drive_precise_member_admission(state, *id) {
                match result {
                    Ok(()) => tracing::info!(
                        event = "precise_member_admission_committed",
                        participant_key = Self::cleanup_diagnostic_key(&device_id),
                        "Member joined the current execution"
                    ),
                    Err(error) => tracing::warn!(
                        event = "precise_member_admission_failed",
                        ?error,
                        participant_key = Self::cleanup_diagnostic_key(&device_id),
                        "Member relationship retained without participation"
                    ),
                }
                Self::emit_device_topology_snapshot(state).await;
            }
            return Ok(());
        }
        // A transport change cancels through the original admission owner, then
        // reuses supply retirement. Consume it before admission queues controls.
        if let ZoneMessage::SetPreference {
            preference,
            grant,
            reply,
        } = message
        {
            Self::set_preference(state, preference, grant, reply).await;
            return Ok(());
        }
        if input_id.is_some()
            && state.source_preparation.replacement.is_none()
            && let ZoneMessage::SeekAuthorized { position_ms, .. } = &message
            && Self::playback_source_projection(state).can_seek
        {
            state.source_preparation.remember_seek(*position_ms);
        }
        let admission_pending = state.precise_playback_admission.is_some();
        let Some(message) = Self::handle_precise_playback_admission(state, message).await else {
            if admission_pending && state.precise_playback_admission.is_none() {
                Self::wake_supply_replacement(state);
            }
            return Ok(());
        };
        if admission_pending && state.precise_playback_admission.is_none() {
            Self::wake_supply_replacement(state);
        }
        if Self::resolve_retiring_precise_result(state, &message) {
            Self::publish_shared_state(state);
            return Ok(());
        }
        if matches!(&message, ZoneMessage::AutoNext { .. })
            && (state.playback_intent != PlaybackState::Playing || Self::has_pending_precise_control(state))
        {
            return Ok(());
        }
        let message = match message {
            ZoneMessage::PreciseMemberTeardownReturned {
                cleanup_id,
                device_id,
                ack,
            } => {
                state
                    .zone_audio_hub
                    .settle_member_cleanup_request(cleanup_id, &device_id);
                ZoneMessage::PreciseTeardownParticipantResolved {
                    teardown_id: cleanup_id,
                    device_id,
                    ack,
                    conservative_boundary_zone_us: None,
                }
            }
            message => message,
        };
        if matches!(&message, ZoneMessage::DrivePreciseAdmissionCleanup) {
            Self::drive_precise_admission_cleanup(state, false);
            Self::publish_shared_state(state);
            Self::wake_precise_cleanup_reassessment(state);
            Self::wake_supply_replacement(state);
            return Ok(());
        }
        if matches!(
            &message,
            ZoneMessage::Play
                | ZoneMessage::PlayAuthorized { .. }
                | ZoneMessage::Pause
                | ZoneMessage::Stop
                | ZoneMessage::Seek { .. }
                | ZoneMessage::SeekAuthorized { .. }
                | ZoneMessage::LoadMusicList { .. }
                | ZoneMessage::LoadMusicListAuthorized { .. }
                | ZoneMessage::Next(_)
                | ZoneMessage::NextDirectControl(_)
                | ZoneMessage::NextAuthorized { .. }
                | ZoneMessage::Previous(_)
                | ZoneMessage::PreviousDirectControl(_)
                | ZoneMessage::NavigateTo { .. }
                | ZoneMessage::PreviousAuthorized { .. }
                | ZoneMessage::AddDevice { .. }
                | ZoneMessage::RemoveDevice { .. }
                | ZoneMessage::SetDeviceDelay { .. }
                | ZoneMessage::PrepareDelete { .. }
        ) {
            Self::drive_precise_admission_cleanup(state, true);
        }
        let (mut message, mut ready_context) = match message {
            ZoneMessage::DriveReadyPreciseOperation { teardown_id } => {
                if state
                    .ready_precise_operation
                    .as_ref()
                    .is_none_or(|ready| ready.teardown_id != teardown_id)
                {
                    return Ok(());
                }
                let (successor, ready) = state
                    .ready_precise_operation
                    .take()
                    .expect("matching ready operation")
                    .into_successor();
                (successor, Some(ready))
            }
            message => (message, source_ready_context),
        };
        if let Err(error) = Self::filter_queue_message_membership(&mut message) {
            Self::reply_precise_replacement_failure(state, message, error);
            return Ok(());
        }
        if Self::begin_quiet_supply_retirement(state, &message) {
            Self::emit_player_state_snapshot(state, None).await;
            return Ok(());
        }
        if state.source_preparation.replacement.is_some() {
            match &message {
                ZoneMessage::Pause => {
                    Self::record_supply_terminal_intent(state, PlaybackState::Paused);
                    Self::emit_player_state_snapshot(state, None).await;
                    return Ok(());
                }
                ZoneMessage::Stop => {
                    Self::record_supply_terminal_intent(state, PlaybackState::Stopped);
                    Self::emit_player_state_snapshot(state, None).await;
                    return Ok(());
                }
                ZoneMessage::PrepareDelete { .. }
                | ZoneMessage::Play
                | ZoneMessage::PlayAuthorized { .. }
                | ZoneMessage::Seek { .. }
                | ZoneMessage::SeekAuthorized { .. }
                | ZoneMessage::LoadMusicList { .. }
                | ZoneMessage::LoadMusicListAuthorized { .. }
                | ZoneMessage::Next(_)
                | ZoneMessage::NextAuthorized { .. }
                | ZoneMessage::Previous(_)
                | ZoneMessage::NavigateTo { .. }
                | ZoneMessage::PreviousAuthorized { .. } => {
                    Self::reply_precise_replacement_failure(state, message, PreciseCommitError::StaleExecution);
                    return Ok(());
                }
                _ => {}
            }
        }
        if let ZoneMessage::PrepareDelete { reply } = &message
            && reply.is_closed()
        {
            return Ok(());
        }
        if let ZoneMessage::DevicesUpdated { removed, added, .. } = &message {
            // A joined original Actor settles its candidate even when its
            // worker result has not reached this mailbox. Consume that owner
            // before filtering topology facts against a same-ID successor.
            for (device_id, reason) in removed {
                let actor_id = match reason {
                    DeviceLostReason::LocalRemovedProven { actor_id }
                    | DeviceLostReason::DefaultSwitchedProven { actor_id } => *actor_id,
                    _ => continue,
                };
                if is_local_device(device_id) {
                    Self::record_precise_member_termination(
                        state,
                        &precise_admission::PreciseOutputTermination { actor_id, scope: None },
                    );
                }
            }
            let relevant = |device_id: &DeviceId| {
                state.device_ids.contains(device_id)
                    || state.precise_outputs.contains_key(device_id)
                    || device_id == DEFAULT_DEVICE_ID
            };
            let pending_removed = removed
                .iter()
                .filter(|(device_id, reason)| {
                    relevant(device_id)
                        && match reason {
                            DeviceLostReason::LocalRemovedProven { actor_id }
                            | DeviceLostReason::DefaultSwitchedProven { actor_id } => state
                                .active_devices
                                .get(device_id)
                                .is_some_and(|actor| actor.get_id() == *actor_id),
                            _ => true,
                        }
                })
                .cloned()
                .collect::<Vec<_>>();
            let pending_added = added
                .iter()
                .filter(|device_id| relevant(device_id))
                .cloned()
                .collect::<Vec<_>>();
            // Repeated eligibility for the same binding must not cancel the
            // only pending replacement after its projection was refreshed.
            // Actual added-binding changes replace the source request below,
            // after comparing the refreshed bindings with the previous ones.
            if !pending_removed.is_empty() {
                for (device_id, _) in &pending_removed {
                    Self::cancel_precise_member_admission(state, device_id);
                }
                if pending_removed.iter().any(|(device_id, reason)| {
                    !matches!(reason, DeviceLostReason::RemoteDefaultOutputUnavailable)
                        || state.active_devices.contains_key(device_id)
                        || state.precise_outputs.contains_key(device_id)
                }) {
                    Self::cancel_source_preparation(state);
                }
            }
            let was_retiring = state.zone_audio_hub.teardown_transaction().is_some();
            if was_retiring {
                Self::update_excluded_devices_from_runtime(state, &pending_removed, &pending_added, None);
            }
            if let Some(transaction) = state.zone_audio_hub.teardown_transaction_mut() {
                transaction.defer_topology(&pending_removed, &pending_added);
            }
            Self::consume_precise_local_removal_proofs(state, removed).await;
            if was_retiring {
                return Ok(());
            }
            if state.zone_audio_hub.teardown_transaction().is_some() {
                Self::update_excluded_devices_from_runtime(state, &pending_removed, &pending_added, None);
                state
                    .zone_audio_hub
                    .teardown_transaction_mut()
                    .expect("owned retirement")
                    .defer_topology(&pending_removed, &pending_added);
                return Ok(());
            }
        }

        let failed_retirement_blocks_operation = state
            .zone_audio_hub
            .teardown_transaction()
            .is_some_and(|transaction| transaction.pending_operation.is_none())
            && !matches!(&message, ZoneMessage::DevicesUpdated { .. })
            && (Self::is_playing_precise_replacement(&message)
                || matches!(
                    &message,
                    ZoneMessage::NextDirectControl(_)
                        | ZoneMessage::PreviousDirectControl(_)
                        | ZoneMessage::SetDeviceDelay { .. }
                        | ZoneMessage::AutoNext { .. }
                ));
        if failed_retirement_blocks_operation {
            let (targets, excluded) = Self::partition_precise_targets(state, &state.device_ids);
            if targets.is_empty() {
                Self::reply_precise_replacement_failure(
                    state,
                    message,
                    if excluded.is_empty() {
                        PreciseCommitError::NoReadyParticipants
                    } else {
                        PreciseCommitError::CleanupUnproven(excluded.into_iter().collect())
                    },
                );
                return Ok(());
            }
            if let Err(error) = Self::clear_precise_participants_for_targets(state, &targets).await {
                Self::reply_precise_replacement_failure(state, message, error);
                return Ok(());
            }
        }
        if (state.ready_precise_operation.is_some() || ready_context.is_some())
            && Self::replaces_ready_precise_operation(&message)
        {
            if let Err(error) = Self::validate_precise_replacement_message(state, &message) {
                Self::reply_precise_replacement_failure(state, message, error);
                return Ok(());
            }
            if Self::complete_ready_precise_terminal_intent(state, &message).await {
                return Ok(());
            }
            if Self::is_seek(&message)
                && state
                    .ready_precise_operation
                    .as_ref()
                    .is_some_and(|ready| !ready.seek_outputs.is_empty())
            {
                let (superseded, mut ready) = state
                    .ready_precise_operation
                    .take()
                    .expect("matching Seek output")
                    .into_successor();
                ready.candidate = None;
                ready_context = Some(ready);
                Self::reply_precise_replacement_failure(state, superseded, PreciseCommitError::StaleExecution);
            } else {
                Self::discard_ready_precise_operation(state);
            }
        }

        if state.source_preparation.replacement.is_none()
            && state.playback_state == PlaybackState::Pausing
            && state.source_preparation.pending_seek_quiet.is_none()
            && Self::is_precise_teardown_successor(&message)
        {
            // Manual selection prepares software concurrently with the original
            // retirement barrier; installation still waits for terminal proof.
            if Self::has_uncommitted_selection(state)
                && source_candidate.is_none()
                && matches!(
                    &message,
                    ZoneMessage::LoadMusicListAuthorized { .. } | ZoneMessage::NavigateTo { .. }
                )
            {
                match Self::source_preparation_target(state, &message, false) {
                    Ok(Some((music_id, position_ms))) => {
                        Self::start_source_preparation(state, message, None, music_id, position_ms);
                        Self::emit_player_state_snapshot(state, None).await;
                        return Ok(());
                    }
                    Err(error) => {
                        Self::reply_precise_replacement_failure(state, message, error);
                        return Ok(());
                    }
                    Ok(None) => {}
                }
            }
            // The same pending operation consumes the completed software candidate.
            Self::discard_pending_precise_source_candidate(state);
            state.pending_precise_source_candidate = source_candidate.take();
            let terminal_intent = match &message {
                ZoneMessage::Pause => Some((PlaybackState::Paused, PreciseTeardownReason::Pause)),
                ZoneMessage::Stop | ZoneMessage::PrepareDelete { .. } => {
                    Some((PlaybackState::Stopped, PreciseTeardownReason::Stop))
                }
                _ => None,
            };
            if let Some((intent, _)) = terminal_intent {
                state.playback_intent = intent;
                state.pause_reason = (intent == PlaybackState::Paused).then_some(PauseReason::User);
            }
            let replaced = match state
                .zone_audio_hub
                .teardown_transaction_mut()
                .and_then(|transaction| transaction.pending_operation.as_mut())
            {
                Some(operation) => {
                    if let Some((_, reason)) = terminal_intent {
                        operation.reason = reason;
                    }
                    std::mem::replace(&mut operation.successor, message)
                }
                None => message,
            };
            Self::supersede_precise_queue_operation(state, replaced);
            if let Some(transaction) = state.zone_audio_hub.teardown_transaction() {
                let _ = state.myself.cast(ZoneMessage::DrivePreciseTeardown {
                    teardown_id: transaction.teardown_id,
                });
            }
            Self::emit_player_state_snapshot(state, None).await;
            return Ok(());
        }
        let replacing_committed_precise = matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering)
                && state.zone_audio_hub.committed_execution().is_some()
                && Self::is_playing_precise_replacement(&message)
                // Modes use their handoff owner. Device notifications first
                // refresh actual bindings before deciding whether to retire.
                && !matches!(&message, ZoneMessage::DevicesUpdated { .. } | ZoneMessage::AddDevice { .. })
                && (!matches!(&message, ZoneMessage::Play | ZoneMessage::PlayAuthorized { .. })
                    || Self::precise_runtime_readiness(state) == PreciseRuntimeReadiness::CommittedPartial);

        if ready_context.is_none()
            && state.ready_precise_operation.is_none()
            && state.playback_state == PlaybackState::Error
            && state.sync_state == ZoneSyncState::Frozen
            && matches!(
                &message,
                ZoneMessage::PlayAuthorized { .. }
                    | ZoneMessage::SeekAuthorized { .. }
                    | ZoneMessage::NextAuthorized { .. }
                    | ZoneMessage::NavigateTo { .. }
                    | ZoneMessage::PreviousAuthorized { .. }
            )
        {
            if let Err(error) = Self::validate_precise_replacement_message(state, &message) {
                Self::reply_precise_replacement_failure(state, message, error);
                return Ok(());
            }
            if state.zone_audio_hub.teardown_transaction().is_some() || state.zone_audio_hub.has_pending_continuation()
            {
                Self::reply_precise_replacement_failure(state, message, PreciseCommitError::StaleExecution);
                return Ok(());
            }
            let (targets, excluded) = Self::partition_precise_targets(state, &state.device_ids);
            if targets.is_empty() {
                Self::reply_precise_replacement_failure(
                    state,
                    message,
                    if excluded.is_empty() {
                        PreciseCommitError::NoReadyParticipants
                    } else {
                        PreciseCommitError::CleanupUnproven(excluded.into_iter().collect())
                    },
                );
                return Ok(());
            }
            if let Err(error) = Self::clear_precise_participants_for_targets(state, &targets).await {
                Self::reply_precise_replacement_failure(state, message, error);
                return Ok(());
            }
            // Current targets have no resource conflict. Unrelated old cleanup
            // remains with its owner while this command establishes fresh metadata.
            Self::discard_pending_precise_source_candidate(state);
            Self::clear_precise_source_runtime(state);
            if Self::try_refresh_sync_snapshot_from_device_manager(state).await == RestoreStepOutcome::Failed {
                Self::freeze_precise_execution(state);
                Self::emit_zone_sync_snapshot(state).await;
                Self::emit_player_state_snapshot(state, None).await;
                Self::reply_precise_replacement_failure(state, message, PreciseCommitError::NoReadyParticipants);
                return Ok(());
            }
        }

        // Preparation owns only software. Keep all existing retirement and grant
        // decisions above it, then replay the original command with one candidate.
        {
            if matches!(&message, ZoneMessage::AutoNext { .. })
                && ready_context.as_ref().is_some_and(|context| context.permit.is_none())
            {
                state.is_transitioning = false;
                return Ok(());
            }
            let target = match Self::source_preparation_target(state, &message, ready_context.is_some()) {
                Ok(target) => target,
                Err(error) => {
                    Self::reply_precise_replacement_failure(state, message, error);
                    Self::emit_player_state_snapshot(state, None).await;
                    return Ok(());
                }
            };
            if ready_context.is_none()
                && source_candidate.is_none()
                && target.is_some()
                && Self::is_seek(&message)
                && Self::validate_precise_replacement_message(state, &message).is_ok()
                && let Some(pending) = state.source_preparation.current.as_mut()
                && Self::is_seek(&pending.message)
                && pending
                    .ready
                    .as_ref()
                    .is_some_and(|ready| !ready.seek_outputs.is_empty())
            {
                ready_context = pending.ready.take();
                if let Some(ready) = &mut ready_context {
                    ready.candidate = None;
                }
            }
            if source_candidate.is_none()
                && matches!(
                    &message,
                    ZoneMessage::PlayAuthorized { .. }
                        | ZoneMessage::SeekAuthorized { .. }
                        | ZoneMessage::LoadMusicListAuthorized { .. }
                        | ZoneMessage::NextAuthorized { .. }
                        | ZoneMessage::NavigateTo { .. }
                        | ZoneMessage::PreviousAuthorized { .. }
                )
            {
                Self::cancel_source_preparation(state);
                if !matches!(&message, ZoneMessage::PlayAuthorized { .. })
                    || Self::precise_runtime_readiness(state) != PreciseRuntimeReadiness::Current
                {
                    Self::cancel_precise_member_admissions(state);
                }
            }
            if replacing_committed_precise && matches!(&message, ZoneMessage::SeekAuthorized { .. }) {
                // Retire the previous sound as soon as the new position is accepted.
                // The successor can reuse the decoder once the old output releases it.
                Self::finish_precise_source_replacement(state, message).await;
                return Ok(());
            }
            if let Some((music_id, mut position_ms)) = target {
                if source_candidate.is_none() {
                    Self::cancel_source_preparation(state);
                }
                if let Some(ready) = &ready_context
                    && matches!(
                        &message,
                        ZoneMessage::Play
                            | ZoneMessage::PlayAuthorized { .. }
                            | ZoneMessage::AddDevice { .. }
                            | ZoneMessage::DevicesUpdated { .. }
                    )
                {
                    position_ms = if matches!(&message, ZoneMessage::Play | ZoneMessage::PlayAuthorized { .. }) {
                        state
                            .source_preparation
                            .seek_target()
                            .unwrap_or(ready.cursor.position_ms)
                    } else {
                        ready.cursor.position_ms
                    };
                }
                if let Some(candidate) = source_candidate.take() {
                    if !Self::preparation_matches(state, &message, &music_id, position_ms, &candidate) {
                        drop(candidate);
                        Self::reply_precise_replacement_failure(state, message, PreciseCommitError::StaleExecution);
                        return Ok(());
                    }
                    if let Some(context) = ready_context.as_mut() {
                        context.candidate = Some(candidate);
                    } else {
                        state.pending_precise_source_candidate = Some(candidate);
                    }
                } else {
                    let candidate = ready_context
                        .as_ref()
                        .and_then(|context| context.candidate.as_ref())
                        .or(state.pending_precise_source_candidate.as_ref());
                    if !candidate.is_some_and(|candidate| {
                        Self::preparation_matches(state, &message, &music_id, position_ms, candidate)
                    }) {
                        Self::start_source_preparation(state, message, ready_context, music_id, position_ms);
                        Self::emit_player_state_snapshot(state, None).await;
                        return Ok(());
                    }
                }
            }
        }
        if replacing_committed_precise {
            Self::begin_precise_replacement(state, message).await;
            return Ok(());
        }

        let mut seek_outputs = seek_output::SeekOutputs::new();
        if let Some(context) = ready_context {
            state.pending_precise_source_candidate = context.candidate;
            state.zone_audio_hub.install_pending_continuation(
                (context.reason == PreciseTeardownReason::Replacement)
                    .then_some(context.permit)
                    .flatten(),
            );
            seek_outputs = context.seek_outputs;
        }

        let mut message = message;
        if let Err(error) = Self::reconcile_selected_queue_load(state, &mut message) {
            Self::reply_precise_replacement_failure(state, message, error);
            return Ok(());
        }
        let navigation_index = match &message {
            ZoneMessage::NavigateTo {
                queue_id,
                music_id,
                cursor,
                ..
            } => match Self::selection_navigation_index(state, queue_id, music_id, cursor.as_ref()) {
                Some(index) => Some(index),
                None => {
                    Self::reply_precise_replacement_failure(state, message, PreciseCommitError::StaleExecution);
                    return Ok(());
                }
            },
            _ => None,
        };
        let (message, mut authorized_precise_grant, mut authorized_precise_reply, direct_track_control) = match message
        {
            ZoneMessage::PlayAuthorized { grant, reply } => (ZoneMessage::Play, grant, Some(reply), false),
            ZoneMessage::SeekAuthorized {
                position_ms,
                grant,
                reply,
            } => (ZoneMessage::Seek { position_ms }, grant, Some(reply), false),
            ZoneMessage::LoadMusicListAuthorized {
                music_list,
                start_music_id,
                start_play_cursor,
                ordered_music_ids,
                ordered_play_cursors,
                grant,
                reply,
            } => (
                ZoneMessage::LoadMusicList {
                    music_list,
                    start_music_id,
                    start_play_cursor,
                    ordered_music_ids,
                    ordered_play_cursors,
                },
                grant,
                Some(reply),
                false,
            ),
            ZoneMessage::NavigateTo {
                grant, reply, activate, ..
            } => (ZoneMessage::Next(reply), grant, None, activate),
            ZoneMessage::NextAuthorized { grant, reply } => (ZoneMessage::Next(reply), grant, None, false),
            ZoneMessage::PreviousAuthorized { grant, reply } => (ZoneMessage::Previous(reply), grant, None, false),
            ZoneMessage::NextDirectControl(reply) => (ZoneMessage::Next(reply), None, None, true),
            ZoneMessage::PreviousDirectControl(reply) => (ZoneMessage::Previous(reply), None, None, true),
            message => (message, None, None, false),
        };
        if authorized_precise_grant.is_none()
            && matches!(&message, ZoneMessage::Play)
            && state.zone_audio_hub.has_pending_continuation()
        {
            match state
                .zone_audio_hub
                .take_internal_replacement_grant(&state.zone_id, PreciseOperationKind::Play)
            {
                Ok(grant) => authorized_precise_grant = Some(grant),
                Err(error) => {
                    tracing::error!(zone = %state.name, ?error, "Precise recovery continuation proof rejected");
                    state
                        .producer_push_gate
                        .store(false, std::sync::atomic::Ordering::Release);
                    Self::reset_precise_producer(state);
                    Self::freeze_precise_execution(state);
                    state.playback_state = PlaybackState::Error;
                    Self::emit_player_state_snapshot(state, None).await;
                    Self::emit_zone_sync_snapshot(state).await;
                    return Ok(());
                }
            }
        }
        if authorized_precise_grant.is_none()
            && matches!(&message, ZoneMessage::AutoNext { .. })
            && state.zone_audio_hub.has_pending_continuation()
        {
            match state
                .zone_audio_hub
                .take_internal_replacement_grant(&state.zone_id, PreciseOperationKind::TrackReplacement)
            {
                Ok(grant) => authorized_precise_grant = Some(grant),
                Err(error) => {
                    tracing::error!(zone = %state.name, ?error, "Precise AutoNext continuation proof rejected");
                    state
                        .producer_push_gate
                        .store(false, std::sync::atomic::Ordering::Release);
                    Self::reset_precise_producer(state);
                    Self::freeze_precise_execution(state);
                    state.playback_state = PlaybackState::Error;
                    Self::emit_player_state_snapshot(state, None).await;
                    Self::emit_zone_sync_snapshot(state).await;
                    return Ok(());
                }
            }
        }
        match message {
            // ==================== 播放控制 ====================
            ZoneMessage::Play => {
                tracing::info!(
                    event = "zone_play_entry",
                    zone = %state.name,
                    playback_state = ?state.playback_state,
                    playback_intent = ?state.playback_intent,
                    pause_reason = ?state.pause_reason,
                    transport_preference = ?state.transport_preference,
                    has_current_index = state.current_index.is_some(),
                    has_current_track = state.current_track.is_some(),
                    active_device_count = state.active_devices.len(),

                    "Play"
                );
                let mut final_publication_required = false;

                let precise_operation = Self::precise_play_operation(state);
                {
                    if let Err(error) = Self::validate_precise_operation_grant(
                        state,
                        authorized_precise_grant.as_ref(),
                        precise_operation,
                    ) {
                        if let Some(reply) = authorized_precise_reply.take() {
                            let _ = reply.send(Err(error.clone()));
                        }
                        tracing::warn!(zone = %state.name, "Play rejected before participant query: missing or stale precise grant");
                        return Ok(());
                    }
                }
                let precise_grant = authorized_precise_grant.clone();

                // 更新播放意图
                state.playback_intent = PlaybackState::Playing;
                state.pause_reason = None;

                // outside this mailbox turn. Precise retains its original path.
                {
                    let _ = Self::ensure_active_devices(state).await;
                }

                if state.playback_state == PlaybackState::Paused {
                    {
                        let current_position_ms = Self::resume_position_ms(state);
                        let resumed = Self::resume_precise_queue(state, current_position_ms, precise_grant).await;
                        let waiting_for_output = resumed.is_ok() && state.precise_playback_admission.is_some();
                        if waiting_for_output {
                            state.playback_state = PlaybackState::Buffering;
                        }
                        Self::emit_player_state_snapshot(state, None).await;
                        if waiting_for_output {
                            if let Some(reply) = authorized_precise_reply.take() {
                                Self::complete_precise_play_reply(state, reply);
                            }
                            return Ok(());
                        }
                        if let Err(error) = resumed {
                            if let Some(reply) = authorized_precise_reply.take() {
                                let _ = reply.send(Err(error.clone()));
                            }
                            tracing::warn!(zone = %state.name, error_kind = ?error, "PreciseSync resume transaction failed closed");
                            return Ok(());
                        }
                    }
                    state.playback_state = PlaybackState::Playing;
                    Self::start_precise_playback_progress(state);
                    final_publication_required = true;
                } else if let Some(idx) = state.current_index {
                    // Stop retires the old roster but retains track metadata.
                    // A new explicit Play must re-enter original acquisition;
                    // metadata (or its prepared source) is not a live roster.
                    let stopped_precise_reentry = state.playback_state == PlaybackState::Stopped
                        && matches!(
                            Self::precise_runtime_readiness(state),
                            PreciseRuntimeReadiness::FreshMetadata | PreciseRuntimeReadiness::CandidatePartial
                        )
                        && state.zone_audio_hub.owned_execution().is_none()
                        && state.zone_audio_hub.teardown_transaction().is_none()
                        && !state.zone_audio_hub.has_pending_continuation()
                        && state.precise_outputs.is_empty();
                    if state.current_track.is_some() && !stopped_precise_reentry {
                        if !state.participants.is_empty() {
                            match Self::precise_runtime_readiness(state) {
                                PreciseRuntimeReadiness::FreshMetadata => {
                                    let Some(music_id) = Self::active_music_id_at(state, idx) else {
                                        Self::freeze_precise_execution(state);
                                        if let Some(reply) = authorized_precise_reply.take() {
                                            let _ = reply.send(Err(PreciseCommitError::MissingProducer));
                                        }
                                        return Ok(());
                                    };
                                    let current_position_ms = Self::resume_position_ms(state);
                                    let load_result = Self::load_and_play_track_for_revision(
                                        state,
                                        music_id,
                                        Self::current_control_authority_revision(),
                                        current_position_ms,
                                        PipelineAction::EstablishAndPlay,
                                        precise_grant.clone(),
                                        PreciseOperationKind::Play,
                                    )
                                    .await;
                                    let outcome = match load_result {
                                        Ok(outcome) if outcome.loaded => outcome,
                                        Ok(_) => {
                                            state.playback_state = PlaybackState::Error;
                                            Self::emit_player_state_snapshot(state, None).await;
                                            if let Some(reply) = authorized_precise_reply.take() {
                                                Self::complete_precise_play_reply(state, reply);
                                            }
                                            return Ok(());
                                        }
                                        Err(error) => {
                                            if let Some(reply) = authorized_precise_reply.take() {
                                                let _ = reply.send(Err(error.clone()));
                                            }
                                            tracing::warn!(
                                                zone = %state.name,
                                                error_kind = ?error,
                                                "PreciseSync fresh Play establishment failed closed"
                                            );
                                            return Ok(());
                                        }
                                    };
                                    final_publication_required = !outcome.final_publication_resolved;
                                }
                                PreciseRuntimeReadiness::Current => {
                                    tracing::info!(
                                        zone = %state.name,
                                        participants = ?state.participants,
                                        "Play while Playing: current Precise execution already running"
                                    );
                                    if let Some(reply) = authorized_precise_reply.take() {
                                        Self::complete_precise_play_reply(state, reply);
                                    }
                                    return Ok(());
                                }
                                PreciseRuntimeReadiness::CandidatePartial => {
                                    let Some((candidate_music_id, candidate_cursor)) =
                                        state.pending_precise_source_candidate.as_ref().and_then(|candidate| {
                                            candidate
                                                .resume_position_ms
                                                .map(|cursor| (candidate.music_id.clone(), cursor))
                                        })
                                    else {
                                        Self::freeze_precise_execution(state);
                                        if let Some(reply) = authorized_precise_reply.take() {
                                            let _ = reply.send(Err(PreciseCommitError::StaleExecution));
                                        }
                                        return Ok(());
                                    };
                                    let target_ids = state.participants.clone();
                                    if let Err(error) =
                                        Self::clear_precise_participants_for_targets(state, &target_ids).await
                                    {
                                        Self::freeze_precise_execution(state);
                                        if let Some(reply) = authorized_precise_reply.take() {
                                            let _ = reply.send(Err(error));
                                        }
                                        return Ok(());
                                    }
                                    Self::clear_precise_source_runtime(state);
                                    let load_result = Self::load_and_play_track_for_revision(
                                        state,
                                        candidate_music_id,
                                        Self::current_control_authority_revision(),
                                        candidate_cursor,
                                        PipelineAction::EstablishAndPlay,
                                        precise_grant.clone(),
                                        PreciseOperationKind::Play,
                                    )
                                    .await;
                                    match load_result {
                                        Ok(outcome) if outcome.loaded => {
                                            final_publication_required = !outcome.final_publication_resolved;
                                        }
                                        Ok(_) => {
                                            state.playback_state = PlaybackState::Error;
                                            final_publication_required = true;
                                        }
                                        Err(error) => {
                                            Self::freeze_precise_execution(state);
                                            if let Some(reply) = authorized_precise_reply.take() {
                                                let _ = reply.send(Err(error));
                                            }
                                            return Ok(());
                                        }
                                    }
                                }
                                PreciseRuntimeReadiness::Unproven
                                    if state.zone_audio_hub.has_pending_failed_participant_cleanup()
                                        || (state.pending_precise_source_candidate.is_some()
                                            && state.zone_audio_hub.sync_failure().is_some()) =>
                                {
                                    if let Some(reply) = authorized_precise_reply.take() {
                                        let _ = reply.send(Err(Self::precise_runtime_blocker(state)));
                                    }
                                    return Ok(());
                                }
                                PreciseRuntimeReadiness::CommittedPartial | PreciseRuntimeReadiness::Unproven => {
                                    Self::freeze_precise_execution(state);
                                    if let Some(reply) = authorized_precise_reply.take() {
                                        let _ = reply.send(Err(Self::precise_runtime_blocker(state)));
                                    }
                                    return Ok(());
                                }
                            }
                        } else if state.participants.is_empty() {
                            Self::freeze_precise_execution(state);
                            if let Some(reply) = authorized_precise_reply.take() {
                                let _ = reply.send(Err(PreciseCommitError::NoReadyParticipants));
                            }
                            tracing::warn!(zone = %state.name, "PreciseSync play blocked: no participants");
                            return Ok(());
                        } else {
                            Self::freeze_precise_execution(state);
                            if let Some(reply) = authorized_precise_reply.take() {
                                let _ = reply.send(Err(Self::precise_runtime_blocker(state)));
                            }
                            return Ok(());
                        }
                    } else {
                        let control_authority_revision = Self::current_control_authority_revision();
                        if let Some(music_id) = Self::active_music_id_at(state, idx) {
                            tracing::info!(zone = %state.name, "音轨未加载，尝试 load_and_play_track");
                            // A cold-restored selection retains its cursor even
                            // though its source/output execution must be rebuilt.
                            let resume_position_ms = state.source_preparation.seek_target().unwrap_or_else(|| {
                                if state.current_track.is_some() {
                                    state.position.current_ms
                                } else {
                                    0
                                }
                            });
                            let load_result = Self::load_and_play_track_for_revision(
                                state,
                                music_id,
                                control_authority_revision,
                                resume_position_ms,
                                PipelineAction::EstablishAndPlay,
                                precise_grant.clone(),
                                PreciseOperationKind::Play,
                            )
                            .await;
                            if let Err(error) = &load_result {
                                if let Some(reply) = authorized_precise_reply.take() {
                                    let _ = reply.send(Err(error.clone()));
                                }
                                return Ok(());
                            }
                            let outcome = load_result.expect("checked load result");
                            if !outcome.loaded {
                                state.playback_state = PlaybackState::Error;
                                Self::emit_player_state_snapshot(state, None).await;
                                if let Some(reply) = authorized_precise_reply.take() {
                                    Self::complete_precise_play_reply(state, reply);
                                }
                                return Ok(());
                            }
                            final_publication_required = !outcome.final_publication_resolved;
                        }
                        // 若加载失败，由 Zone owner 发布修正后的最终状态。
                    }
                }

                // 启动播放循环
                if matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering)
                    && !state.playback_loop.is_active()
                {
                    Zone::start_playback_loop(state);
                }
                if final_publication_required {
                    Self::emit_player_state_snapshot(state, None).await;
                }
                if let Some(reply) = authorized_precise_reply.take() {
                    Self::complete_precise_play_reply(state, reply);
                }
            }

            ZoneMessage::Pause => {
                tracing::info!(zone = %state.name, "Pause");

                // 更新播放意图
                state.playback_intent = PlaybackState::Paused;
                state.pause_reason = Some(PauseReason::User);

                if state.zone_audio_hub.owned_execution().is_some() {
                    if let Err(error) = Self::begin_precise_teardown(state, PreciseTeardownReason::Pause) {
                        tracing::error!(zone = %state.name, ?error, "Precise pause teardown could not start");
                        state.playback_state = PlaybackState::Error;
                        state.sync_state = ZoneSyncState::Frozen;
                        state.zone_audio_hub.set_sync_failure(Some(
                            lianyin_share::structs::player_state::PreciseSyncFailure::TeardownUnproven,
                        ));
                    }
                    Self::emit_zone_sync_snapshot(state).await;
                    Self::emit_player_state_snapshot(state, None).await;
                    return Ok(());
                }
                Self::stop_position_clock(state);

                Self::enter_paused_state_with_emit(state, Some(PauseReason::User)).await;

                let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
                Self::save_playback_state(state, current_music_id).await;
            }

            ZoneMessage::Stop => {
                tracing::info!(zone = %state.name, "Stop");

                // 更新播放意图
                state.playback_intent = PlaybackState::Stopped;
                state.pause_reason = None;
                state.source_preparation.file_session.clear();

                if state.zone_audio_hub.owned_execution().is_some() {
                    if let Err(error) = Self::begin_precise_teardown(state, PreciseTeardownReason::Stop) {
                        tracing::error!(zone = %state.name, ?error, "Precise stop teardown could not start");
                        state.playback_state = PlaybackState::Error;
                        state.sync_state = ZoneSyncState::Frozen;
                        state.zone_audio_hub.set_sync_failure(Some(
                            lianyin_share::structs::player_state::PreciseSyncFailure::TeardownUnproven,
                        ));
                    }
                    Self::emit_zone_sync_snapshot(state).await;
                    Self::emit_player_state_snapshot(state, None).await;
                    return Ok(());
                }
                state.zone_audio_hub.clear();
                // Phase B: 停止 producer，避免残留解码任务
                Self::reset_precise_producer(state);

                state.playback_state = PlaybackState::Stopped;
                Self::set_position_snapshot(state, 0);
                state.position_anchor_started_at = None;
                state.playback_loop.stop();
                Self::emit_player_state_snapshot(state, None).await;
                let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
                Self::save_playback_state(state, current_music_id).await;
            }

            ZoneMessage::PrepareDelete { reply } => {
                tracing::info!(zone = %state.name, zone_id = %state.zone_id, "PrepareDelete");
                if state.zone_audio_hub.owned_execution().is_some() {
                    let message = ZoneMessage::PrepareDelete { reply };
                    match Self::begin_precise_teardown_with_successor(state, PreciseTeardownReason::Stop, message) {
                        Ok(_) => {
                            state.playback_intent = PlaybackState::Stopped;
                            Self::emit_player_state_snapshot(state, None).await;
                        }
                        Err((error, message)) => Self::reply_precise_replacement_failure(
                            state,
                            message,
                            Self::precise_commit_error_from_teardown(error),
                        ),
                    }
                    return Ok(());
                }
                let mut pending = Self::retiring_precise_cleanup_ids(state);
                pending.extend(state.precise_outputs.keys().cloned());
                pending.extend(Self::precise_admission_cleanup_ids(state));
                pending.extend(state.precise_member_admissions.keys().cloned());
                if !pending.is_empty() {
                    pending.sort();
                    pending.dedup();
                    let _ = reply.send(Err(PreciseCommitError::CleanupUnproven(pending)));
                    return Ok(());
                }
                state.delete_remote_proxy_handoff = Some(
                    state
                        .active_devices
                        .iter()
                        .filter(|(device_id, _)| parse_remote_device_id(device_id).is_some())
                        .map(|(_, proxy)| proxy.clone())
                        .collect(),
                );
                if reply.is_closed() {
                    state.delete_remote_proxy_handoff = None;
                    tracing::warn!(zone = %state.name, zone_id = %state.zone_id, "PrepareDelete caller already timed out; retaining Zone owner");
                    return Ok(());
                }

                state.suppress_persist_on_stop = true;
                state.suppress_committed_sync_persistence = true;
                if reply.send(Ok(())).is_err() {
                    state.suppress_persist_on_stop = false;
                    state.suppress_committed_sync_persistence = false;
                    state.delete_remote_proxy_handoff = None;
                    tracing::warn!(zone = %state.name, zone_id = %state.zone_id, "PrepareDelete caller closed before commit barrier reply; retaining Zone owner");
                }
            }

            ZoneMessage::SetCommittedSyncPersistenceSuppressed { suppressed, reply } => {
                tracing::debug!(zone = %state.name, zone_id = %state.zone_id, suppressed, "SetCommittedSyncPersistenceSuppressed");
                state.suppress_persist_on_stop = suppressed;
                state.suppress_committed_sync_persistence = suppressed;
                if !suppressed {
                    state.delete_remote_proxy_handoff = None;
                }
                let _ = reply.send(());
            }

            ZoneMessage::Seek { position_ms } => {
                tracing::info!(zone = %state.name, position_ms, "Seek");

                if matches!(state.playback_state, PlaybackState::Paused | PlaybackState::Stopped) {
                    Self::disqualify_completed_file_hash(state);
                    Self::set_position_snapshot(state, position_ms);
                    let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
                    Self::save_playback_state(state, current_music_id).await;
                    Self::emit_player_state_snapshot(state, Some(state.playback_state)).await;
                    if let Some(reply) = authorized_precise_reply.take() {
                        Self::complete_precise_play_reply(state, reply);
                    }
                    return Ok(());
                }

                {
                    if let Err(error) = Self::validate_precise_operation_grant(
                        state,
                        authorized_precise_grant.as_ref(),
                        PreciseOperationKind::Seek,
                    ) {
                        if let Some(reply) = authorized_precise_reply.take() {
                            let _ = reply.send(Err(error));
                        }
                        tracing::warn!(zone = %state.name, "Seek rejected before participant query: missing or stale precise grant");
                        return Ok(());
                    }
                    let grant = authorized_precise_grant
                        .clone()
                        .expect("validated precise seek grant must be present");
                    if state.participants.is_empty() {
                        // A playing Seek still requires an output after topology
                        // refresh. It cannot succeed as a cursor-only operation.
                        Self::freeze_precise_execution(state);
                        Self::emit_zone_sync_snapshot(state).await;
                        Self::emit_player_state_snapshot(state, None).await;
                        if let Some(reply) = authorized_precise_reply.take() {
                            let _ = reply.send(Err(PreciseCommitError::NoReadyParticipants));
                        }
                        return Ok(());
                    }
                    // Rebuild from the source descriptor after committed teardown,
                    // then attach outputs and schedule the replacement execution.
                    match Self::seek_rebuild_for_precise_sync(state, position_ms, grant, seek_outputs).await {
                        Ok(_) => Self::disqualify_completed_file_hash(state),
                        Err(error) => {
                            if let Some(reply) = authorized_precise_reply.take() {
                                let _ = reply.send(Err(error.clone()));
                            }
                            tracing::warn!(
                                zone = %state.name,
                                error_kind = ?error,
                                "PreciseSync seek transaction failed closed"
                            );
                            return Ok(());
                        }
                    }
                }

                Self::emit_player_state_snapshot(state, Some(state.playback_state)).await;
                if let Some(reply) = authorized_precise_reply.take() {
                    Self::complete_precise_play_reply(state, reply);
                }
            }

            // ==================== 播放列表管理 ====================
            ZoneMessage::LoadMusicList {
                music_list,
                start_music_id,
                start_play_cursor,
                ordered_music_ids,
                ordered_play_cursors,
            } => {
                {
                    if let Err(error) = Self::validate_precise_operation_grant(
                        state,
                        authorized_precise_grant.as_ref(),
                        PreciseOperationKind::TrackReplacement,
                    ) {
                        if let Some(reply) = authorized_precise_reply.take() {
                            let _ = reply.send(Err(error));
                        }
                        tracing::warn!(zone = %state.name, "LoadMusicList rejected before participant query: missing or stale precise grant");
                        return Ok(());
                    }
                }
                let precise_grant = authorized_precise_grant.clone();
                tracing::info!(zone = %state.name, list_id = %music_list.id, source_type = ?music_list.source_type, "加载 MusicList");

                // 从 MusicList 解析曲目 ID 列表；session 视图可显式覆盖顺序。
                let resolved_ids = match ordered_music_ids {
                    Some(ids) => ids,
                    None => match Self::resolve_music_ids_from_list(&music_list) {
                        Ok(ids) => ids,
                        Err(error) => {
                            tracing::error!(zone = %state.name, list_id = %music_list.id, error = %error, "MusicList 解析失败");
                            if let Some(reply) = authorized_precise_reply.take() {
                                let _ = reply.send(Err(PreciseCommitError::MissingProducer));
                            }
                            return Ok(());
                        }
                    },
                };
                let list_len = resolved_ids.len();
                tracing::info!(zone = %state.name, track_count = list_len, "MusicList 解析完成");

                let play_cursors = match ordered_play_cursors {
                    Some(cursors) => Some(cursors),
                    None => match Self::resolve_play_cursors_from_list(&music_list) {
                        Ok(cursors) => cursors,
                        Err(error) => {
                            tracing::error!(zone = %state.name, list_id = %music_list.id, error = %error, "MusicList 播放游标解析失败");
                            if let Some(reply) = authorized_precise_reply.take() {
                                let _ = reply.send(Err(PreciseCommitError::MissingProducer));
                            }
                            return Ok(());
                        }
                    },
                };
                if let Some(ref cursors) = play_cursors
                    && cursors.len() != list_len
                {
                    tracing::error!(
                        zone = %state.name,
                        list_id = %music_list.id,
                        cursor_count = cursors.len(),
                        track_count = list_len,
                        "MusicList 播放游标数量与曲目数量不一致"
                    );
                    if let Some(reply) = authorized_precise_reply.take() {
                        let _ = reply.send(Err(PreciseCommitError::MissingProducer));
                    }
                    return Ok(());
                }

                let preserve_current_track = Self::should_preserve_loaded_track_on_music_list_reload(
                    state,
                    &music_list.id,
                    start_music_id.as_ref(),
                    start_play_cursor.as_ref(),
                );

                // 查找起始位置
                let start_index = match Self::source_queue_start_index(
                    &resolved_ids,
                    play_cursors.as_deref(),
                    start_music_id.as_ref(),
                    start_play_cursor.as_ref(),
                ) {
                    Ok(index) => index,
                    Err(error) => {
                        if let Some(reply) = authorized_precise_reply.take() {
                            let _ = reply.send(Err(error));
                        }
                        return Ok(());
                    }
                };

                state.music_ids = resolved_ids;
                state.play_cursors = play_cursors;
                state.music_list = Some(music_list);
                if !preserve_current_track
                    && precise_grant
                        .as_ref()
                        .and_then(|grant| grant.selection_guard())
                        .is_none()
                {
                    state
                        .source_preparation
                        .select_entry(crate::music_player::selection::next_selection_id());
                }

                state.current_index = if start_index < list_len {
                    Some(start_index)
                } else if list_len > 0 {
                    Some(0)
                } else {
                    None
                };

                let music_id_to_play = if let Some(index) = state.current_index {
                    Self::active_music_id_at(state, index)
                } else {
                    None
                };

                if let Some(music_id) = music_id_to_play {
                    if preserve_current_track {
                        tracing::info!(
                            zone = %state.name,
                            music_id = %music_id,
                            list_id = state.music_list.as_ref().map(|music_list| music_list.id.as_str()).unwrap_or_default(),
                            "MusicList 重载命中当前曲目，保留现有播放与位置"
                        );
                    } else {
                        let load_result = { Self::load_and_play_track(state, music_id.clone(), precise_grant).await };
                        if let Err(error) = load_result {
                            if let Some(reply) = authorized_precise_reply.take() {
                                let _ = reply.send(Err(error));
                            }
                            return Ok(());
                        }
                    }
                    Self::save_playback_state(state, Some(music_id)).await;
                } else {
                    Self::clear_loaded_music_list(state, false);
                    Self::emit_player_state_snapshot(state, None).await;
                    Self::save_playback_state(state, None).await;
                }
                if let Some(reply) = authorized_precise_reply.take() {
                    Self::complete_precise_play_reply(state, reply);
                }
            }

            ZoneMessage::RefreshQueue {
                music_list,
                ordered_music_ids,
                ordered_play_cursors,
                order_mode,
                reply,
            } => {
                let queue_id = music_list.id.clone();
                let result =
                    Self::refresh_queue_order(state, music_list, ordered_music_ids, ordered_play_cursors, order_mode);
                if result.is_ok() {
                    Self::invalidate_shared_queue(state, &queue_id);
                }
                if matches!(&result, Ok(true)) {
                    Self::emit_player_state_snapshot(state, None).await;
                    let current_music_id = state
                        .current_index
                        .and_then(|index| Self::active_music_id_at(state, index));
                    Self::save_playback_state(state, current_music_id).await;
                }
                let _ = reply.send(result.map(|_| ()));
            }

            ZoneMessage::Next(reply) => {
                {
                    if let Err(error) = Self::validate_precise_operation_grant(
                        state,
                        authorized_precise_grant.as_ref(),
                        PreciseOperationKind::TrackReplacement,
                    ) {
                        let _ = reply.send(Err(error));
                        return Ok(());
                    }
                }
                let precise_grant = authorized_precise_grant.clone();
                tracing::info!(zone = %state.name, "Next (manual)");
                state.is_transitioning = false;

                let intent = state.playback_intent;
                // An ordinary NavigateTo carries the selection owner's load-only decision.
                let pipeline_action =
                    if !direct_track_control && (navigation_index.is_some() || intent == PlaybackState::Stopped) {
                        PipelineAction::LoadAndPause
                    } else {
                        PipelineAction::EstablishAndPlay
                    };

                let mut result_music_id: Option<MusicId> = None;
                let mut final_publication_required = false;
                if let Some(current) = state.current_index {
                    let list_len = Self::active_len(state);
                    let next_index = if let Some(index) = navigation_index {
                        Some(index)
                    } else if current + 1 < list_len {
                        Some(current + 1)
                    } else {
                        Some(0)
                    };

                    if let Some(next) = next_index {
                        if let Some(music_id) = Self::active_music_id_at(state, next) {
                            let previous_selection = (!Self::has_uncommitted_selection(state)).then(|| {
                                (
                                    state.current_track.clone(),
                                    state.position.clone(),
                                    state.precise_source.clone(),
                                    state.precise_source_candidate.clone(),
                                )
                            });
                            state.current_index = Some(next);
                            if direct_track_control
                                || (intent == PlaybackState::Paused
                                    && pipeline_action == PipelineAction::EstablishAndPlay)
                            {
                                state.playback_intent = PlaybackState::Playing;
                                state.pause_reason = None;
                            }
                            let load_outcome = {
                                Self::load_and_play_track_for_revision(
                                    state,
                                    music_id.clone(),
                                    Self::current_control_authority_revision(),
                                    Self::selected_request_position(state).unwrap_or(0),
                                    pipeline_action,
                                    precise_grant,
                                    PreciseOperationKind::TrackReplacement,
                                )
                                .await
                            };
                            if !matches!(&load_outcome, Ok(outcome) if outcome.loaded)
                                && let Some((track, position, source, source_candidate)) = previous_selection
                            {
                                // Failed selection retains coherent metadata. The loader
                                // still owns the actual post-retirement Error/Frozen state.
                                state.current_index = Some(current);
                                state.current_track = track;
                                state.position = position;
                                state.position_anchor_ms = state.position.current_ms;
                                state.precise_source = source;
                                state.precise_source_candidate = source_candidate;
                                if matches!(pipeline_action, PipelineAction::LoadAndPause) {
                                    state.playback_state = intent;
                                }
                            }
                            if let Err(error) = load_outcome {
                                if error != PreciseCommitError::OwnerCommitFailed {
                                    Self::emit_player_state_snapshot(state, None).await;
                                }
                                let _ = reply.send(Err(error));
                                return Ok(());
                            }
                            let load_outcome = load_outcome.expect("checked load outcome");
                            if !load_outcome.loaded {
                                Self::emit_player_state_snapshot(state, None).await;
                                let _ = reply.send(Ok(None));
                                return Ok(());
                            }
                            result_music_id = Some(music_id.clone());
                            if matches!(pipeline_action, PipelineAction::LoadAndPause) {
                                let normalization_changed = state.playback_state != intent
                                    || state.playback_loop.is_active()
                                    || state.position_anchor_started_at.is_some();
                                Self::stop_position_clock(state);
                                state.playback_state = intent;
                                state.playback_intent = intent;
                                state.playback_loop.stop();
                                final_publication_required =
                                    normalization_changed || !load_outcome.final_publication_resolved;
                            } else if !load_outcome.final_publication_resolved {
                                final_publication_required = true;
                            }
                            tracing::info!(zone = %state.name, index = next + 1, total = list_len, "播放下一曲");
                        }
                    }
                }
                if final_publication_required {
                    Self::emit_player_state_snapshot(state, None).await;
                }
                Self::complete_precise_track_reply(state, reply, result_music_id);
            }

            ZoneMessage::AutoNext {
                control_authority_revision,
            } => {
                if state.playback_intent != PlaybackState::Playing {
                    tracing::info!(
                        zone = %state.name,
                        playback_intent = ?state.playback_intent,
                        "AutoNext ignored because the Zone no longer intends to play"
                    );
                    state.is_transitioning = false;
                    return Ok(());
                }
                if authorized_precise_grant
                    .as_ref()
                    .is_none_or(|grant| !grant.is_internal_continuation())
                {
                    state.is_transitioning = false;
                    return Ok(());
                }
                if state.participants.is_empty() {
                    tracing::warn!(zone = %state.name, "AutoNext blocked: PreciseSync 无活跃参与者，冻结播放");
                    return Ok(());
                }
                // Only an accepted natural successor owns a new source policy.
                // An old AutoNext rejected by intent/continuation gates must not
                // clear the current failure projection or target policy.
                state.source_failures.notices.clear();
                tracing::info!(zone = %state.name, "AutoNext");
                state.is_transitioning = false;
                let mut result_music_id: Option<MusicId> = None;
                let mut final_publication_resolved = false;
                if let Some(current) = state.current_index {
                    let list_len = Self::active_len(state);
                    let next_index = Self::auto_next_index(state);

                    if let Some(next) = next_index {
                        if let Some(music_id) = Self::active_music_id_at(state, next) {
                            state
                                .source_preparation
                                .select_entry(crate::music_player::selection::next_selection_id());
                            state.current_index = Some(next);
                            result_music_id = Some(music_id.clone());
                            let load_result = {
                                Self::load_and_play_track_for_revision(
                                    state,
                                    music_id.clone(),
                                    control_authority_revision,
                                    0,
                                    PipelineAction::EstablishAndPlay,
                                    authorized_precise_grant.clone(),
                                    PreciseOperationKind::TrackReplacement,
                                )
                                .await
                            };
                            let load_outcome = match load_result {
                                Ok(load_outcome) => load_outcome,
                                Err(error) => {
                                    tracing::warn!(zone = %state.name, error_kind = ?error, "AutoNext precise replacement failed closed");
                                    state
                                        .producer_push_gate
                                        .store(false, std::sync::atomic::Ordering::Release);
                                    Self::reset_precise_producer(state);
                                    state.playback_state = PlaybackState::Error;
                                    state.sync_state = ZoneSyncState::Frozen;
                                    Self::emit_player_state_snapshot(state, None).await;
                                    Self::emit_zone_sync_snapshot(state).await;
                                    return Ok(());
                                }
                            };
                            final_publication_resolved = load_outcome.final_publication_resolved;
                            tracing::info!(zone = %state.name, index = next + 1, total = list_len, "自动播放下一曲");
                        }
                    } else if let Some(grant) = authorized_precise_grant.as_ref()
                        && Self::continue_overlay_after_background(state, grant.clone())
                    {
                        return Ok(());
                    } else if matches!(state.loop_mode, PlaybackLoopMode::OneShotQueue) {
                        Self::discard_pending_precise_source_candidate(state);
                        Self::stop_position_clock(state);
                        state.playback_state = PlaybackState::Stopped;
                        state.playback_intent = PlaybackState::Stopped;
                        state.pause_reason = None;
                        state.playback_loop.stop();
                        {
                            // The replacement barrier already retired the final execution.
                            // Publish the terminal authority instead of retaining Buffering/Frozen.
                            state.sync_state = ZoneSyncState::Disabled;
                            Self::emit_zone_sync_snapshot(state).await;
                        }
                        tracing::info!(zone = %state.name, index = current + 1, total = list_len, "一次性队列播放完成，停止播放");
                    }
                }

                if let Some(music_id) = result_music_id {
                    if !final_publication_resolved {
                        Self::emit_player_state_snapshot(state, None).await;
                    }
                    Self::save_playback_state(state, Some(music_id)).await;
                } else if matches!(state.loop_mode, PlaybackLoopMode::OneShotQueue) {
                    let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
                    Self::emit_player_state_snapshot(state, Some(PlaybackState::Stopped)).await;
                    Self::save_playback_state(state, current_music_id).await;
                }
            }

            ZoneMessage::RemoveQueueEntry {
                playlist_id,
                entry_id,
                reply,
            } => {
                Box::pin(Self::delete_queue_fact(state, playlist_id, Some(entry_id), reply)).await;
            }
            ZoneMessage::DeleteLoadedMusicList { music_list_id, reply } => {
                Box::pin(Self::delete_queue_fact(state, music_list_id, None, reply)).await;
            }
            ZoneMessage::CompleteQueueDeletion { reload, reply } => {
                Box::pin(Self::complete_queue_deletion(state, reload, reply)).await;
            }

            ZoneMessage::Previous(_) => {
                unreachable!("manual navigation resolves its target before source preparation")
            }

            ZoneMessage::SetPlaybackLoopMode(loop_mode) => {
                tracing::info!(zone = %state.name, ?loop_mode, "SetPlaybackLoopMode");
                Self::set_runtime_playback_loop_mode(state, loop_mode);

                let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
                Self::save_playback_state(state, current_music_id).await;
                Self::emit_player_state_snapshot(state, None).await;
            }

            ZoneMessage::SetPlaybackOrderMode(order_mode) => {
                tracing::info!(zone = %state.name, ?order_mode, "SetPlaybackOrderMode");
                Self::set_runtime_playback_order_mode(state, order_mode).await;

                let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
                Self::save_playback_state(state, current_music_id).await;
            }

            // ==================== 设备管理 ====================
            ZoneMessage::AddDevice { device_id, reply } => {
                tracing::info!(zone = %state.name, device_id, "AddDevice");
                let device_id_for_log = device_id.clone();
                let inserted = if !state.device_ids.contains(&device_id) {
                    state.device_ids.push(device_id);
                    true
                } else {
                    false
                };

                Self::remember_precise_cleanup_reassessment(state, std::slice::from_ref(&device_id_for_log));

                if state.zone_audio_hub.committed_execution().is_some()
                    && state.ready_precise_operation.is_none()
                    && !state.zone_audio_hub.has_pending_continuation()
                {
                    Self::refresh_added_active_devices(state, std::slice::from_ref(&device_id_for_log)).await;
                    Self::ensure_active_devices(state).await;
                    Self::refresh_sync_snapshot_from_device_manager(state).await;
                    Self::reconcile_precise_member_admissions(
                        state,
                        std::slice::from_ref(&device_id_for_log),
                        &HashSet::new(),
                    );
                    Self::emit_device_topology_snapshot(state).await;
                    let _ = reply.send(Ok(()));
                    return Ok(());
                }

                if state.ready_precise_operation.is_some()
                    || matches!(
                        state.playback_state,
                        PlaybackState::Paused | PlaybackState::Stopped | PlaybackState::Pausing
                    )
                    || Self::has_retryable_output_failure(state)
                {
                    // Topology authority is derived from live runtime bindings. A newly created
                    // stopped Zone has no active device actors yet, so establish those bindings
                    // before publishing topology. A retired NoReady failure may become
                    // controllable again, but adding a member is not a new playback command.
                    let _ = Self::ensure_active_devices(state).await;
                    Self::refresh_sync_snapshot_from_device_manager(state).await;
                    Self::emit_device_topology_snapshot(state).await;
                    let _ = reply.send(Ok(()));
                    return Ok(());
                }

                if inserted {
                    if state.playback_state == PlaybackState::Playing {
                        Self::refresh_position_from_clock(state);
                    }
                    Self::ensure_active_devices(state).await;
                }

                Self::refresh_sync_snapshot_from_device_manager(state).await;
                {
                    if state.zone_audio_hub.has_pending_continuation() {
                        let _ = Self::commit_or_freeze_internal_precise_replacement(
                            state,
                            PreciseOperationKind::TrackReplacement,
                            "add_device",
                        )
                        .await;
                        Self::emit_device_topology_snapshot(state).await;
                        let _ = reply.send(Ok(()));
                        return Ok(());
                    }
                    state
                        .producer_push_gate
                        .store(false, std::sync::atomic::Ordering::Release);
                    Self::reset_precise_producer(state);
                    state.participants.clear();
                    state.sync_state = ZoneSyncState::Frozen;
                    if matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering) {
                        state.playback_state = PlaybackState::Error;
                    }
                    tracing::warn!(zone = %state.name, device_id = %device_id_for_log, "Precise topology change frozen pending a newly authorized replacement");
                }

                let _ = reply.send(Ok(()));
            }

            ZoneMessage::ReconcileAttachedDevice { device_id, reply } => {
                if !state.device_ids.contains(&device_id) {
                    let _ = reply.send(Ok(()));
                    return Ok(());
                }

                // Remote session registration reports the same binding fact
                // as DevicesUpdated. Let the existing lifecycle compare it
                // with the acquired outputs before publishing participants.
                // The reply acknowledges reconciliation, not audio admission.
                let result = myself
                    .cast(ZoneMessage::DevicesUpdated {
                        removed: Vec::new(),
                        added: vec![device_id],
                        control_authority_revision: Self::current_control_authority_revision(),
                    })
                    .map_err(|error| anyhow::anyhow!("could not enqueue device reconciliation: {error}"));
                let _ = reply.send(result);
            }

            ZoneMessage::RemoveDevice { device_id, reply } => {
                if reply.is_closed() {
                    tracing::warn!(zone = %state.name, device_id, "RemoveDevice caller already timed out; retaining membership and actor owner");
                    return Ok(());
                }
                if state.device_ids.contains(&device_id) || state.active_devices.contains_key(&device_id) {
                    Self::cancel_source_preparation(state);
                }
                tracing::info!(zone = %state.name, device_id, "RemoveDevice");
                Self::cancel_precise_member_admission(state, &device_id);
                let reply = match Self::remove_precise_member(state, &device_id, reply) {
                    Some(reply) => reply,
                    None => {
                        Self::emit_player_state_snapshot(state, None).await;
                        Self::emit_device_topology_snapshot(state).await;
                        return Ok(());
                    }
                };

                if reply.is_closed() {
                    tracing::warn!(zone = %state.name, device_id, "RemoveDevice caller timed out during exact cleanup; retaining membership and actor owner");
                    return Ok(());
                }
                if reply.send(Ok(())).is_err() {
                    tracing::warn!(zone = %state.name, device_id, "RemoveDevice commit grant was not accepted; retaining membership and actor owner");
                    return Ok(());
                }

                // The successful reply send is the commit grant. Keep this
                // membership/ActorRef segment synchronous: the caller cannot
                // observe a timeout failure while a late core mutation proceeds.
                state.device_ids.retain(|d| *d != device_id);
                state.output_levels.remove(&device_id);
                Self::cancel_pending_device_activation(state, &device_id);
                state.precise_cleanup_reassessment.remove(&device_id);
                state.ready_renderer_reassessment.remove(&device_id);
                if let Some(registry) = &state.endpoint_clock_registry {
                    Self::remove_endpoint_clock_bindings_for_zone_device_ids(
                        std::slice::from_ref(&device_id),
                        registry,
                    );
                }
                if state.active_devices.remove(&device_id).is_some()
                    && let Some(device_manager) = &state.device_manager
                {
                    let _ = device_manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                        device_id: device_id.clone(),
                        user: DeviceUser::Zone(state.zone_id.clone()),
                    });
                }

                Self::pause_due_to_missing_active_devices(state).await;
                Self::refresh_sync_snapshot_from_device_manager(state).await;
                Self::emit_device_topology_snapshot(state).await;
                tracing::info!(
                    zone = %state.name,
                    device_id = %device_id,
                    participants_after = ?state.participants,
                    active_after = ?state.active_devices.keys().collect::<Vec<_>>(),
                    "RemoveDevice: state after removal"
                );
            }

            ZoneMessage::RetireTerminalRemoteRelation { device_id, reply } => {
                tracing::info!(zone = %state.name, device_id, "RetireTerminalRemoteRelation");
                if reply.is_closed() {
                    tracing::warn!(
                        zone = %state.name,
                        device_id,
                        "terminal relation retirement caller already timed out; retaining current membership"
                    );
                    return Ok(());
                }
                if reply.send(Ok(())).is_err() {
                    tracing::warn!(
                        zone = %state.name,
                        device_id,
                        "terminal relation retirement commit grant was not accepted; retaining current membership"
                    );
                    return Ok(());
                }

                state.participants.retain(|participant| participant != &device_id);
                state.device_ids.retain(|configured| configured != &device_id);
                state.output_levels.remove(&device_id);
                Self::cancel_pending_device_activation(state, &device_id);
                state.precise_cleanup_reassessment.remove(&device_id);
                state.ready_renderer_reassessment.remove(&device_id);
                state.device_recovery_state.remove(&device_id);
                if state.active_devices.remove(&device_id).is_some()
                    && let Some(device_manager) = &state.device_manager
                {
                    let _ = device_manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                        device_id: device_id.clone(),
                        user: DeviceUser::Zone(state.zone_id.clone()),
                    });
                }

                // Membership and the acquired output are consumed before the first
                // await can admit a later relation, using the terminal session proof.
                Self::consume_precise_terminal_remote_proof(state, device_id.clone()).await;

                Self::pause_due_to_missing_active_devices(state).await;
                Self::refresh_sync_snapshot_from_device_manager(state).await;
                Self::emit_device_topology_snapshot(state).await;

                tracing::info!(
                    zone = %state.name,
                    device_id = %device_id,
                    participants_after = ?state.participants,
                    active_after = ?state.active_devices.keys().collect::<Vec<_>>(),
                    "owner-proven terminal remote relation retired without proxy Evict"
                );
            }

            ZoneMessage::ListDevices(reply) => {
                let _ = reply.send(state.device_ids.clone());
            }

            ZoneMessage::SetDeviceDelay { device_id, delay_ms } => {
                Self::cancel_precise_member_admission(state, &device_id);
                tracing::debug!(zone = %state.name, device_id, delay_ms, "SetDeviceDelay");
                if state.ready_precise_operation.is_some()
                    || matches!(
                        state.playback_state,
                        PlaybackState::Paused | PlaybackState::Stopped | PlaybackState::Pausing
                    )
                {
                    // Handler has persisted the delay. A pending replacement
                    // samples it during admission; there is no committed binding
                    // to replace in this interval.
                    return Ok(());
                }
                // Playing Precise updates replace only the affected output binding. The
                // committed execution/timeline and every healthy peer remain current.
                if state.current_track.is_some() && state.participants.iter().any(|p| p == &device_id) {
                    let device_delay = match crate::music_player::types::PreciseDeviceDelayUs::from_config_ms(delay_ms)
                    {
                        Ok(delay) => delay,
                        Err(_) => {
                            Self::freeze_precise_execution(state);
                            state.playback_state = PlaybackState::Error;
                            Self::emit_player_state_snapshot(state, None).await;
                            Self::emit_zone_sync_snapshot(state).await;
                            return Ok(());
                        }
                    };
                    if let Err(error) = Self::replace_precise_participant_delay(state, &device_id, device_delay).await {
                        tracing::warn!(zone = %state.name, %device_id, ?error, "Precise participant delay replacement failed");
                        if matches!(error, PreciseCommitError::CleanupUnproven(_)) {
                            state.playback_state = PlaybackState::Error;
                            state.sync_state = ZoneSyncState::Frozen;
                        } else {
                            Self::preserve_proven_fenced_delay_participant(state, &device_id);
                        }
                        Self::emit_player_state_snapshot(state, None).await;
                        Self::emit_zone_sync_snapshot(state).await;
                    }
                }
            }

            ZoneMessage::DeviceActivationReady {
                device_id,
                id,
                zone_lifetime_id,
            } => {
                Self::complete_device_activation(state, device_id, id, zone_lifetime_id).await;
            }

            ZoneMessage::RefreshPreciseTopologyAfterTeardown { mut device_ids } => {
                device_ids.retain(|id| state.device_ids.contains(id));
                if device_ids.is_empty() {
                    return Ok(());
                }
                if let Some(transaction) = state.zone_audio_hub.teardown_transaction_mut() {
                    transaction.defer_topology(&[], &device_ids);
                    return Ok(());
                }
                // Active playback, admission and recovery all reconcile availability
                // in DevicesUpdated. Looking it up here first stalls the actor twice.
                let recovering = state.playback_state == PlaybackState::Buffering
                    && state.playback_intent == PlaybackState::Playing
                    && state.zone_audio_hub.has_pending_continuation()
                    && state.zone_audio_hub.recovery_deadline().is_some();
                if state.zone_audio_hub.committed_execution().is_some()
                    || state.precise_playback_admission.is_some()
                    || recovering
                {
                    let _ = state.myself.cast(ZoneMessage::DevicesUpdated {
                        removed: Vec::new(),
                        added: device_ids,
                        control_authority_revision: Self::current_control_authority_revision(),
                    });
                    return Ok(());
                }
                // Reuse the ordinary availability lookup, after completing the
                // user operation. It cannot start an output or revive old scope.
                let refresh = tokio::time::timeout(
                    std::time::Duration::from_millis(crate::music_player::sync::queue_depth::PRECISE_COMMIT_BUDGET_MS),
                    async {
                        Self::refresh_added_active_devices(state, &device_ids).await;
                        Self::ensure_active_devices(state).await;
                        if Self::has_retryable_output_failure(state) {
                            Self::refresh_sync_snapshot_from_device_manager(state).await;
                        }
                    },
                )
                .await;
                if refresh.is_err() {
                    tracing::warn!(zone = %state.name, "deferred Precise topology lookup did not complete within admission budget");
                }
                Self::emit_device_topology_snapshot(state).await;
            }

            ZoneMessage::DevicesUpdated {
                mut removed,
                added,
                control_authority_revision,
            } => {
                // A delayed old-instance removal is not a topology change for
                // its successor and must not cancel the successor's admission.
                removed.retain(|(device_id, reason)| match reason {
                    DeviceLostReason::LocalRemovedProven { actor_id }
                    | DeviceLostReason::DefaultSwitchedProven { actor_id } => state
                        .active_devices
                        .get(device_id)
                        .is_some_and(|actor| actor.get_id() == *actor_id),
                    _ => true,
                });
                for (device_id, _) in &removed {
                    Self::cancel_precise_member_admission(state, device_id);
                }
                if removed.is_empty() && added.is_empty() {
                    return Ok(());
                }
                let route_failures =
                    if matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering) {
                        Self::precise_removed_participant_failures(state, &removed)
                    } else {
                        Vec::new()
                    };
                // Keep pure removal on its existing bounded path: it does not
                // need device activation or a fresh eligibility query.
                if added.is_empty() && !route_failures.is_empty() {
                    let preparable = removed
                        .iter()
                        .filter(|(_, reason)| matches!(reason, DeviceLostReason::RemoteDefaultOutputUnavailable))
                        .cloned()
                        .collect::<Vec<_>>();
                    Self::update_excluded_devices_from_runtime(state, &preparable, &[], None);
                    for event in route_failures {
                        let _ = myself.cast(ZoneMessage::PreciseExecutionEvent(event));
                    }
                    return Ok(());
                }
                // Task 3: 按 reason emit Warning（仅对 Zone 绑定的设备 / 默认设备）
                if let Some(emit) = &state.emit_sender {
                    for (device_id, reason) in &removed {
                        let is_bound =
                            state.device_ids.iter().any(|d| d == device_id) || device_id == DEFAULT_DEVICE_ID;
                        if !is_bound {
                            continue;
                        }
                        let (key, extra) = reason_to_i18n(reason);
                        let Some(key) = key else { continue };
                        let mut args: HashMap<String, String> = HashMap::new();
                        args.insert("device".into(), device_id.clone());
                        args.insert("zone".into(), state.name.clone());
                        if let Some((k, v)) = extra {
                            args.insert(k.into(), v);
                        }
                        emit.warning(WarningMsg {
                            i18n_key: key.into(),
                            args,
                        })
                        .await;
                    }
                }

                let default_runtime_route_holder_zone_id =
                    Self::default_runtime_route_holder_for_removed(state, &removed).await;
                let removed_device_ids: Vec<DeviceId> = removed.iter().map(|(id, _)| id.clone()).collect();
                let default_device_changed = removed.iter().any(|(device_id, reason)| {
                    device_id == DEFAULT_DEVICE_ID
                        && matches!(
                            reason,
                            DeviceLostReason::DefaultSwitched | DeviceLostReason::DefaultSwitchedProven { .. }
                        )
                });
                tracing::info!(
                    zone = %state.name,
                    ?removed_device_ids,
                    default_device_changed,
                    ?default_runtime_route_holder_zone_id,
                    "收到设备变更通知"
                );

                let was_playing = matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering);
                if state.playback_state == PlaybackState::Playing {
                    Self::refresh_position_from_clock(state);
                }
                let previous_active_devices = state.active_devices.clone();
                let previous_participants = state.participants.clone();
                let previous_binding_fingerprints = state.participant_binding_fingerprints.clone();

                for (device_id, reason) in &removed {
                    if Self::should_ignore_default_runtime_route_removal_for_current_holder(
                        state,
                        device_id,
                        reason,
                        default_runtime_route_holder_zone_id.as_deref(),
                    ) {
                        tracing::info!(
                            zone = %state.name,
                            device_id,
                            ?default_runtime_route_holder_zone_id,
                            "忽略发给当前 holder 的默认路由切换移除通知"
                        );
                        continue;
                    }

                    Self::cancel_pending_device_activation(state, device_id);

                    // Actor status alone is not teardown proof: Stopping may
                    // still be blocked before its release/handoff completes.
                    // The exact owner retains active/usage projection until a
                    // current ACK completion commits it.
                    Self::invalidate_preparing_output(state, device_id);
                    state.active_devices.remove(device_id);
                    Self::publish_shared_state(state);
                }

                // P1-1: 标记被移除的远端设备为 Offline（P2: 加入 flapping 去抖）
                for (device_id, _reason) in &removed {
                    if !is_local_device(device_id) {
                        // P2 flapping 去抖：不立即标 Offline，先进入 pending 状态，
                        // 若在 2s 窗口内收到同一设备的 added 则取消。
                        state.pending_offline_devices.insert(device_id.clone());
                        let myself_clone = myself.clone();
                        let device_id_clone = device_id.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                            let _ = myself_clone.cast(ZoneMessage::FlappingDebounceExpired {
                                device_id: device_id_clone,
                            });
                        });
                    }
                }

                // 清除默认设备引用：
                // 1. 如果系统默认设备 ID 确实变了（桌面端常见）
                // 2. 或者有物理设备被移除且默认设备 Actor 已不再存活
                //    （Android AAudio 虚拟 ID aaudio:-1 在物理设备切换时不变，
                //     所以 default_device_changed 永远为 false，但底层 Actor 可能已被 DeviceManager 停止）
                let default_actor_status = state
                    .active_devices
                    .get(DEFAULT_DEVICE_ID)
                    .map(|actor| actor.get_cell().get_status());

                let should_clear_default = default_device_changed
                    || (!removed_device_ids.is_empty()
                        && default_actor_status.is_some_and(|s| s >= ActorStatus::Stopping));

                tracing::info!(
                    zone = %state.name,
                    default_device_changed,
                    has_default = default_actor_status.is_some(),
                    ?default_actor_status,
                    should_clear_default,
                    "默认设备评估"
                );

                if should_clear_default {
                    Self::invalidate_preparing_output(state, &DEFAULT_DEVICE_ID.to_owned());
                    state.active_devices.remove(DEFAULT_DEVICE_ID);
                }

                Self::update_excluded_devices_from_runtime(
                    state,
                    &removed,
                    &added,
                    default_runtime_route_holder_zone_id.as_deref(),
                );

                let activated_device_ids = Self::refresh_added_active_devices(state, &added).await;

                // P2 flapping 去抖：若 added 设备在 pending_offline 中，取消其离线标记
                for device_id in &activated_device_ids {
                    state.pending_offline_devices.remove(device_id);
                }

                Self::ensure_active_devices(state).await;

                if let Some(pending) = &mut state.precise_playback_admission {
                    // The admission already revalidates its reservations. A
                    // topology refresh must not assign new epochs to its outputs.
                    pending.defer_topology_additions(&added, control_authority_revision);
                    Self::emit_device_topology_snapshot(state).await;
                    return Ok(());
                }
                if state.ready_precise_operation.is_some() {
                    Self::refresh_sync_snapshot_from_device_manager(state).await;
                    Self::emit_device_topology_snapshot(state).await;
                    return Ok(());
                }

                if state.playback_state == PlaybackState::Error {
                    // Eligibility can reopen explicit controls, but an actor
                    // reappearing does not retry the failed playback operation.
                    Self::refresh_sync_snapshot_from_device_manager(state).await;
                    Self::emit_device_topology_snapshot(state).await;
                    return Ok(());
                }

                if state.zone_audio_hub.committed_execution().is_some() {
                    let _ = Self::try_refresh_sync_snapshot_from_device_manager(state).await;
                    let changed_bindings: HashSet<_> = previous_participants
                        .iter()
                        .chain(state.participants.iter())
                        .filter(|id| {
                            previous_binding_fingerprints.get(*id) != state.participant_binding_fingerprints.get(*id)
                        })
                        .cloned()
                        .collect();
                    let mut targets = state
                        .participants
                        .iter()
                        .filter(|id| !previous_participants.contains(id))
                        .cloned()
                        .collect::<Vec<_>>();
                    targets.extend(changed_bindings.iter().cloned());
                    targets.extend(reassessed_members.iter().cloned());
                    targets.sort();
                    targets.dedup();
                    for event in route_failures {
                        let _ = myself.cast(ZoneMessage::PreciseExecutionEvent(event));
                    }
                    Self::remember_precise_cleanup_reassessment(state, &targets);
                    Self::reconcile_precise_member_admissions(state, &targets, &changed_bindings);
                    Self::emit_device_topology_snapshot(state).await;
                    return Ok(());
                }

                if state.active_devices.is_empty() {
                    if was_playing {
                        tracing::info!(zone = %state.name, "所有设备失效，暂停播放");
                        Self::stop_position_clock(state);
                        state.playback_state = PlaybackState::Paused;
                        state.pause_reason = Some(PauseReason::NoActiveOutputDevice);
                        state.playback_loop.stop();
                        Self::publish_shared_state(state);
                        if let Some(emit_sender) = &state.emit_sender {
                            let player_state = Self::stamp_player_state_control_authority_revision_for_revision(
                                PlayerState::new()
                                    .with_zone_id(state.zone_id.clone())
                                    .with_playback_state(PlaybackState::Paused)
                                    .with_playback_control(Self::playback_control_projection(state))
                                    .with_playback_position(state.position.clone()),
                                control_authority_revision,
                            );
                            emit_sender.player_state_changed(player_state).await;
                        }
                    }
                }

                // Exact cleanup completion owns last-output settlement.
                // A topology notification alone cannot end a pending admission.

                if state.zone_audio_hub.has_pending_continuation() {
                    Self::refresh_sync_snapshot_from_device_manager(state).await;
                    let _ = Self::commit_or_freeze_internal_precise_replacement(
                        state,
                        PreciseOperationKind::TrackReplacement,
                        "devices_updated",
                    )
                    .await;
                    Self::emit_device_topology_snapshot(state).await;
                    return Ok(());
                }

                if Self::refresh_sync_snapshot_from_device_manager(state).await {
                    let changed_bindings = Self::participants_with_binding_changed_on_same_actor(
                        state,
                        &previous_participants,
                        &previous_binding_fingerprints,
                        &previous_active_devices,
                    );
                    if Self::clear_removed_participants(state).await.is_err()
                        || Self::clear_precise_outputs(state, &changed_bindings).await.is_err()
                    {
                        Self::freeze_precise_execution(state);
                        Self::emit_device_topology_snapshot(state).await;
                        return Ok(());
                    }
                    if matches!(state.playback_state, PlaybackState::Playing | PlaybackState::Buffering) {
                        let error = Self::reject_ungated_precise_establishment(state);
                        tracing::warn!(zone = %state.name, error_kind = ?error, "Precise topology change froze execution");
                    }
                    Self::emit_device_topology_snapshot(state).await;
                }
            }

            ZoneMessage::GetSyncSnapshot(reply) => {
                let mut snapshot = Self::build_committed_sync_snapshot(state);
                snapshot.snapshot.audio_path = Self::audio_path(state, &snapshot.snapshot.participants);
                let _ = reply.send(snapshot);
            }

            ZoneMessage::DriveSupplyReplacement {
                id,
                zone_lifetime_id,
                expired,
            } => {
                Self::drive_supply_replacement(state, id, zone_lifetime_id, expired).await?;
            }

            ZoneMessage::FreezeConfiguredPrecise { reply } => {
                Self::freeze_precise_execution(state);
                state.playback_state = PlaybackState::Error;
                Self::publish_shared_state(state);
                let _ = reply.send(Self::build_committed_sync_snapshot(state));
            }

            // ==================== 音量控制 ====================
            ZoneMessage::SetVolume { volume, reply } => {
                tracing::debug!(zone = %state.name, volume, "SetVolume");
                state.volume = volume.clamp(0.0, 1.0);
                Self::broadcast_volume_to_devices(state);
                #[cfg(test)]
                MusicPlayerController::wait_on_volume_publication_test_gate().await;
                let player_state = Self::build_player_state_snapshot(state, None);
                Self::publish_shared_state(state);
                if let Some(emit_sender) = &state.emit_sender {
                    emit_sender.player_state_changed(player_state).await;
                } else {
                    tracing::warn!(
                        reason = "player_state_publication_emit_sender_unavailable",
                        mutation_committed = true,
                        "volume mutation committed without player publication"
                    );
                }
                let _ = reply.send(());
            }

            ZoneMessage::GetVolume(reply) => {
                let _ = reply.send(state.volume);
            }

            ZoneMessage::SetOutputVolume { output, volume, reply } => {
                let result = Self::persist_output_level(&state.zone_id, &state.device_ids, &output, volume)
                    .map(|percent| Self::apply_output_level(state, &output, percent));
                let _ = reply.send(result);
            }

            // ==================== 状态查询 ====================
            ZoneMessage::GetPlaybackState(reply) => {
                let _ = reply.send(state.playback_state);
            }

            ZoneMessage::GetPlaybackPosition(reply) => {
                if state.playback_state == PlaybackState::Playing {
                    Self::refresh_position_from_clock(state);
                }
                let _ = reply.send(state.position.clone());
            }

            ZoneMessage::SourceLyricsInvalidated { source } => {
                if Self::current_lyrics_uses_source(state, source) {
                    state.lyrics_revision = state.lyrics_revision.saturating_add(1);
                    Self::emit_player_state_snapshot(state, None).await;
                }
            }

            ZoneMessage::MusicMetadataUpdated(update) => {
                // A metadata-only change can affect a browsed Queue while the
                // playing entry stays unchanged. Never route it through load.
                if !Self::refresh_current_music_metadata(state, &update).await {
                    Self::publish_shared_state(state);
                }
            }

            ZoneMessage::GetCurrentTrack(reply) => {
                let _ = reply.send(state.current_track.clone());
            }

            ZoneMessage::GetPlaybackLoopMode(reply) => {
                let _ = reply.send(state.loop_mode);
            }

            ZoneMessage::GetPlaybackOrderMode(reply) => {
                let _ = reply.send(state.playback_order_mode);
            }

            ZoneMessage::GetCurrentMusicId(reply) => {
                let music_id = Self::playing_queue_music_id(state);
                let _ = reply.send(music_id);
            }

            ZoneMessage::GetPlayerStateSnapshot(reply) => {
                let _ = reply.send(Self::build_player_state_snapshot(state, None));
            }

            #[cfg(test)]
            ZoneMessage::GetQueueRuntimeOrder(reply) => {
                let _ = reply.send((state.music_ids.clone(), state.play_cursors.clone()));
            }

            ZoneMessage::GetStartupPlaybackSeed(reply) => {
                let _ = reply.send(ZoneStartupPlaybackSeed {
                    player_state: Self::build_player_state_snapshot(state, None),
                    committed_sync: Self::build_committed_sync_snapshot(state),
                });
            }

            ZoneMessage::PublishExactPlaybackSeed { input, reply } => {
                let result = Self::publish_exact_playback_seed(state, input).await;
                let _ = reply.send(result);
            }

            ZoneMessage::PublishCurrentPlayerState { input, reply } => {
                let result = Self::publish_current_player_state(state, input).await;
                if let Err(error) = &result {
                    tracing::warn!(reason = %error, "current player publication rejected");
                }
                let _ = reply.send(result);
            }

            ZoneMessage::PublishOrderProjection { input, reply } => {
                let result = Self::publish_order_projection(state, input).await;
                let _ = reply.send(result);
            }

            #[cfg(test)]
            ZoneMessage::TestPublishRealtimeVolume { volume } => {
                state.volume = volume.clamp(0.0, 1.0);
                let player_state = Self::build_player_state_snapshot(state, None);
                Self::publish_shared_state(state);
                if let Some(emit_sender) = &state.emit_sender {
                    emit_sender.player_state_changed(player_state).await;
                }
            }

            #[cfg(test)]
            ZoneMessage::TestSetEmitSender { emit_sender } => {
                state.emit_sender = Some(emit_sender);
            }

            #[cfg(test)]
            ZoneMessage::GetEndpointClockRegistryActorId(reply) => {
                let _ = reply.send(state.endpoint_clock_registry.as_ref().map(|actor| actor.get_id()));
            }

            ZoneMessage::SubmitAudioSource { .. }
            | ZoneMessage::GetZoneAudioInputs(_)
            | ZoneMessage::UpdateInputTrack { .. }
            | ZoneMessage::MemberOverlay { .. }
            | ZoneMessage::RevokeOverlay { .. }
            | ZoneMessage::GetAudioInput { .. }
            | ZoneMessage::StopAudioInput { .. }
            | ZoneMessage::SetZoneMixing { .. }
            | ZoneMessage::AudioInputPrepared { .. }
            | ZoneMessage::AudioInputEvent(..) => {
                unreachable!("audio input messages are consumed by their existing owner")
            }
            ZoneMessage::SetPreference { .. } => {
                unreachable!("transport preference consumed before admission")
            }

            #[cfg(test)]
            ZoneMessage::GetPreciseLifecycleTestSnapshot(reply) => {
                use crate::music_player::types::PreciseLifecyclePendingKind;

                // The historical test snapshot follows the owned execution
                // through its teardown, independently of the effective projection.
                let committed = state.zone_audio_hub.owned_execution();
                let pending_successor = state
                    .zone_audio_hub
                    .teardown_transaction()
                    .and_then(|transaction| transaction.pending_operation.as_ref())
                    .or_else(|| state.ready_precise_operation.as_ref().map(|ready| &ready.operation))
                    .map(|operation| &operation.successor)
                    .map(|message| match message {
                        ZoneMessage::Play | ZoneMessage::PlayAuthorized { .. } => PreciseLifecyclePendingKind::Play,
                        ZoneMessage::Pause => PreciseLifecyclePendingKind::Pause,
                        ZoneMessage::Stop => PreciseLifecyclePendingKind::Stop,
                        ZoneMessage::Seek { .. } | ZoneMessage::SeekAuthorized { .. } => {
                            PreciseLifecyclePendingKind::Seek
                        }
                        ZoneMessage::AddDevice { .. } | ZoneMessage::RemoveDevice { .. } => {
                            PreciseLifecyclePendingKind::Roster
                        }
                        ZoneMessage::SetDeviceDelay { .. } => PreciseLifecyclePendingKind::Route,

                        _ => PreciseLifecyclePendingKind::Other,
                    });
                let snapshot = Self::build_committed_sync_snapshot(state);
                let (liveness_facts, renew_in_flight, renew_unproven, fenced_participants) =
                    state.zone_audio_hub.liveness_test_snapshot();
                let _ = reply.send(crate::music_player::types::PreciseLifecycleTestSnapshot {
                    playback_state: state.playback_state,
                    playback_loop_active: state.playback_loop.is_active(),
                    playback_intent: state.playback_intent,
                    position_ms: state.position.current_ms,
                    total_ms: state.position.total_ms,
                    committed_scope: committed.map(|execution| {
                        (
                            execution.execution_id,
                            execution.stream_id,
                            execution.generation,
                            execution.authority_revision,
                        )
                    }),
                    committed_mapping: committed.map(|execution| execution.mapping.clone()),
                    source_end_zone_us: state.zone_audio_hub.completed_source_boundary(),
                    continuation_proof_present: committed
                        .is_some_and(|execution| execution.continuation_proof.is_some()),
                    teardown_id: state
                        .zone_audio_hub
                        .teardown_transaction()
                        .map(|transaction| transaction.teardown_id),
                    pending_successor,
                    pending_candidate_present: state.pending_precise_source_candidate.is_some()
                        || state
                            .ready_precise_operation
                            .as_ref()
                            .is_some_and(|ready| ready.candidate.is_some()),
                    precise_source_present: state.precise_source.is_some(),
                    timeline_present: state.zone_audio_hub.current_timeline().is_some(),
                    audio_broadcaster_present: state.audio_broadcaster.is_some(),
                    producer_present: state.producer_handle.is_some(),
                    participants: state.participants.clone(),
                    execution_active: snapshot.snapshot.execution_active,
                    renew_request_ids: liveness_facts
                        .iter()
                        .filter_map(|(device, _, _)| {
                            state
                                .zone_audio_hub
                                .renew_request_id(device)
                                .map(|id| (device.clone(), id))
                        })
                        .collect(),
                    liveness_facts,
                    renew_in_flight,
                    renew_unproven,
                    fenced_participants,
                    producer_gate_open: state.producer_push_gate.load(std::sync::atomic::Ordering::Acquire),
                    admission_cleanup_count: state.precise_admission_cleanup.len(),
                    retiring_execution_count: state.retiring_executions.len(),

                    retiring_output_scopes: state
                        .retiring_executions
                        .values()
                        .flat_map(|retired| {
                            retired.transaction.pending_participants.iter().filter_map(move |id| {
                                retired
                                    .transaction
                                    .participant_scopes
                                    .get(id)
                                    .map(|scope| (id.clone(), *scope))
                            })
                        })
                        .collect(),
                    retiring_teardown_ids: {
                        let mut ids = state
                            .retiring_executions
                            .values()
                            .map(|retired| retired.transaction.teardown_id)
                            .collect::<Vec<_>>();
                        ids.sort();
                        ids
                    },
                    precise_output_count: state.precise_outputs.len(),
                });
            }

            // ==================== 内部消息 ====================
            ZoneMessage::PrecisePresentationStarted { execution_id } => {
                if Self::precise_presentation_execution(state)
                    .is_some_and(|execution| execution.execution_id == execution_id)
                {
                    Self::refresh_position_from_clock(state);
                    Self::emit_player_state_snapshot(state, None).await;
                }
            }
            ZoneMessage::PlaybackTick { .. } => {
                state.playback_tick_count += 1;

                if state.playback_state != PlaybackState::Playing {
                    return Ok(());
                }

                if Self::settle_failed_precise_source(state).await
                    || (!Self::has_pending_precise_control(state)
                        && Self::begin_finished_precise_track_cleanup(state).await)
                {
                    return Ok(());
                }

                // 使用 Zone 本地时钟推进播放位置，避免依赖远端设备轮询。
                Self::refresh_position_from_clock(state);
                Self::prune_audio_input_timeline(state);

                if state.playback_tick_count % 10 == 0 {
                    state.zone_audio_hub.log_auto_next_status(
                        Self::current_producer_id(state),
                        state.position.total_ms > 0 && state.position.current_ms >= state.position.total_ms,
                    );
                }

                // 定期持久化 + Emit 位置
                let program_changed = state
                    .audio_inputs
                    .live_program
                    .as_ref()
                    .is_some_and(|program| program.has_changed().unwrap_or(false));
                let saved = Self::maybe_save_playback_state_on_tick(state, "playback_tick").await;
                if program_changed {
                    Self::emit_player_state_snapshot(state, None).await;
                } else if saved {
                    Self::publish_shared_state(state);
                    let publication_revision = { Self::current_authority_revision_for_player_publication(state) };
                    if let (Some(emit_sender), Some(control_authority_revision)) =
                        (&state.emit_sender, publication_revision)
                    {
                        let (position, precise_progress) = Self::project_playback_position(state, state.playback_state);
                        if state.playback_tick_count % 10 == 0 {
                            tracing::trace!(
                                zone_id = %state.zone_id,
                                current_ms = position.current_ms,
                                total_ms = position.total_ms,
                                anchor_ms = state.position_anchor_ms,
                                revision = control_authority_revision,
                                "Playback position update"
                            );
                        }
                        let mut player = PlayerState::new()
                            .with_zone_id(state.zone_id.clone())
                            .with_playback_position(position);
                        player.precise_progress = precise_progress;
                        emit_sender
                            .player_state_changed(Self::stamp_player_state_control_authority_revision_for_revision(
                                player,
                                control_authority_revision,
                            ))
                            .await;
                    }
                }
            }

            ZoneMessage::RenewPreciseExecutionLiveness {
                execution_id,
                authority_revision,
            } => {
                if state.zone_audio_hub.committed_execution().is_some_and(|execution| {
                    execution.execution_id == execution_id && execution.authority_revision == authority_revision
                }) {
                    Self::retry_file_reader_recovery(state);
                    Self::renew_committed_precise_execution_liveness(state, execution_id, authority_revision);
                } else if Self::file_recovery_window(state).is_some_and(|deadline| {
                    deadline.execution_id == execution_id
                        && deadline.authority_revision == authority_revision
                        && state.zone_audio_hub.lifecycle_clock().now() < deadline.expires_at
                }) && state.precise_playback_admission.is_none()
                    && state.source_preparation.current.is_none()
                    && !Self::has_pending_precise_control(state)
                {
                    Self::commit_or_freeze_internal_precise_replacement(
                        state,
                        PreciseOperationKind::TrackReplacement,
                        "file_reader_recovery",
                    )
                    .await;
                }
            }

            ZoneMessage::PreciseExecutionLivenessRenewed {
                request_id,
                execution_id,
                authority_revision,
                device_id,
                response,
            } => {
                if state.zone_audio_hub.renew_request_id(&device_id) != Some(request_id) {
                    return Ok(());
                }
                if !state.zone_audio_hub.owned_execution().is_some_and(|execution| {
                    execution.execution_id == execution_id && execution.authority_revision == authority_revision
                }) {
                    return Ok(());
                }
                let was_muted = state.audio_inputs.latency.is_muted(&device_id);
                Self::finish_precise_execution_liveness_renewal(
                    state,
                    execution_id,
                    authority_revision,
                    device_id.clone(),
                    response,
                );
                if Self::confirm_presented_seek(state) {
                    Self::emit_player_state_snapshot(state, None).await;
                }
                if was_muted != state.audio_inputs.latency.is_muted(&device_id) {
                    Self::emit_audio_inputs(state).await;
                }
                if Self::settle_failed_precise_source(state).await {
                    return Ok(());
                }
                if !Self::has_pending_precise_control(state)
                    && Self::current_producer_id(state).is_some_and(|id| state.zone_audio_hub.take_ready_auto_next(id))
                {
                    if !Self::finish_presented_producer(state, authority_revision).await {
                        state.is_transitioning = false;
                        Self::reset_precise_producer(state);
                        Self::freeze_precise_execution(state);
                        state.playback_state = PlaybackState::Error;
                        state.sync_state = ZoneSyncState::Frozen;
                        Self::emit_player_state_snapshot(state, None).await;
                        Self::emit_zone_sync_snapshot(state).await;
                    }
                }
            }

            ZoneMessage::PreciseExecutionLivenessRenewTimedOut {
                request_id,
                execution_id,
                authority_revision,
                device_id,
            } => {
                if state.zone_audio_hub.renew_request_id(&device_id) != Some(request_id) {
                    return Ok(());
                }
                Self::mark_precise_execution_liveness_renew_timeout(state, execution_id, authority_revision, device_id)
            }

            ZoneMessage::DrivePreciseTeardown { teardown_id } => {
                let completion = Self::finish_precise_teardown_if_ready(state, teardown_id);
                Self::apply_precise_teardown_completion(state, completion).await;
                Self::publish_shared_state(state);
            }

            ZoneMessage::PreciseTeardownParticipantResolved {
                teardown_id,
                device_id,
                ack,
                conservative_boundary_zone_us,
            } => {
                let expiry_wake = ack.is_none() && conservative_boundary_zone_us.is_some();
                let conservative_boundary_zone_us = Self::precise_cleanup_expiry_boundary(
                    state,
                    teardown_id,
                    &device_id,
                    conservative_boundary_zone_us,
                );
                if expiry_wake && conservative_boundary_zone_us.is_none() {
                    return Ok(());
                }
                if ack.is_none() && !expiry_wake {
                    Self::fail_precise_remove_for_cleanup_result(state, teardown_id, &device_id);
                    Self::recover_unproven_remote_teardown(state, teardown_id, &device_id);
                }
                if let Some(resolution) = state.zone_audio_hub.resolve_failed_participant_cleanup(
                    teardown_id,
                    &device_id,
                    ack.as_ref(),
                    conservative_boundary_zone_us,
                ) {
                    tracing::info!(event = "precise_member_cleanup_result", zone_id = %state.zone_id,
                        %teardown_id, participant_key = Self::cleanup_diagnostic_key(&device_id),
                        proven = resolution.is_ok(), "Current member cleanup result consumed");
                    match resolution {
                        Ok(resolved) => {
                            Self::consume_precise_remove_proofs(state);
                            state.participants.retain(|participant| participant != &device_id);
                            state.participant_epochs.remove(&device_id);
                            let binding = state.precise_outputs.remove(&device_id);
                            if state.zone_audio_hub.can_reuse_remote_session(&device_id)
                                && let Some(binding) = binding.as_ref().filter(|binding| !binding.scope.is_local())
                            {
                                Self::reassess_proven_remote_member(state, &device_id, binding.actor.get_id());
                            }
                            if matches!(
                                resolved.cause,
                                crate::music_player::zone_audio_hub::PreciseMemberCleanupCause::Failure(
                                    PreciseParticipantFailure::RouteInvalidated
                                )
                            ) && binding.as_ref().is_some_and(|binding| {
                                state
                                    .active_devices
                                    .get(&device_id)
                                    .is_some_and(|actor| actor.get_id() == binding.actor.get_id())
                            }) {
                                state.active_devices.remove(&device_id);
                                if let Some(device_manager) = &state.device_manager {
                                    let _ = device_manager.cast(DeviceManagerMessage::UnregisterDeviceUsage {
                                        device_id: device_id.clone(),
                                        user: DeviceUser::Zone(state.zone_id.clone()),
                                    });
                                }
                            }
                            Self::emit_player_state_snapshot(state, None).await;
                            if matches!(
                                resolved.cause,
                                crate::music_player::zone_audio_hub::PreciseMemberCleanupCause::Remove
                            ) {
                                Self::emit_device_topology_snapshot(state).await;
                            } else {
                                Self::emit_zone_sync_snapshot(state).await;
                            }
                        }
                        Err(()) => {
                            Self::fail_precise_remove_waiter(state, &device_id);
                            if state.zone_audio_hub.unfenced_participant_count() == 0 {
                                state.playback_state = PlaybackState::Error;
                                state.sync_state = ZoneSyncState::Frozen;
                                state.zone_audio_hub.set_sync_failure(Some(
                                    lianyin_share::structs::player_state::PreciseSyncFailure::TeardownUnproven,
                                ));
                            } else {
                                state.sync_state = ZoneSyncState::Degraded;
                            }
                            Self::emit_player_state_snapshot(state, None).await;
                            Self::emit_zone_sync_snapshot(state).await;
                        }
                    }
                    Self::wake_precise_cleanup_reassessment(state);
                    Self::publish_shared_state(state);
                    return Ok(());
                }
                let completion = Self::resolve_precise_teardown_participant(
                    state,
                    teardown_id,
                    device_id,
                    ack,
                    conservative_boundary_zone_us,
                );
                Self::apply_precise_teardown_completion(state, completion).await;
                Self::publish_shared_state(state);
            }

            ZoneMessage::CompletePreciseMemberRemoval => {}

            ZoneMessage::PreciseExecutionEvent(event) => {
                let mut maybe_auto_next_revision = None;
                match event {
                    PreciseExecutionEvent::SourceFailed {
                        execution_id,
                        track_id,
                        authority_revision,
                        final_boundary_zone_us,
                        failure,
                    } => {
                        let scope = crate::music_player::zone_audio_hub::PreciseSourceTerminalScope {
                            execution_id,
                            track_id,
                            authority_revision,
                        };
                        if state.playback_intent == PlaybackState::Playing
                            && Self::current_producer_id(state) == Some(track_id)
                            && state
                                .zone_audio_hub
                                .record_source_failure(scope, final_boundary_zone_us, failure)
                        {
                            Self::cancel_precise_member_admissions(state);
                            if !Self::has_pending_precise_control(state) {
                                Self::record_source_failure(state, None, failure);
                                Self::emit_player_state_snapshot(state, None).await;
                            }
                        }
                    }
                    PreciseExecutionEvent::SourceFinished {
                        execution_id,
                        track_id,
                        authority_revision,
                        final_boundary_zone_us,
                    } => {
                        let current_track = Self::current_producer_id(state);
                        let scope = crate::music_player::zone_audio_hub::PreciseSourceTerminalScope {
                            execution_id,
                            track_id,
                            authority_revision,
                        };
                        let source_finish_accepted = state.playback_state == PlaybackState::Playing
                            && current_track == Some(track_id)
                            && state.zone_audio_hub.record_source_finish(scope, final_boundary_zone_us);
                        tracing::info!(
                            event = "precise_source_finish_received",
                            %execution_id,
                            authority_revision,
                            final_boundary_zone_us,
                            playback_state = ?state.playback_state,
                            current_track_matches = current_track == Some(track_id),
                            accepted = source_finish_accepted,
                            "Precise source completion received"
                        );
                        if source_finish_accepted {
                            Self::cancel_precise_member_admissions(state);
                        }
                        // Record the old execution's terminal truth even while
                        // a manual command owns preparation. Only automatic
                        // advancement yields to that accepted command.
                        if source_finish_accepted
                            && !Self::has_pending_precise_control(state)
                            && state.zone_audio_hub.take_ready_auto_next(track_id)
                        {
                            maybe_auto_next_revision = Some(authority_revision);
                        }
                        state.zone_audio_hub.log_auto_next_status(current_track, true);
                    }
                    PreciseExecutionEvent::PresentationBoundary {
                        execution_id,
                        authority_revision,
                        device_id,
                        participant_epoch,
                        boundary_zone_us,
                    } => {
                        if state.playback_state == PlaybackState::Playing
                            && state.zone_audio_hub.update_presentation_boundary(
                                execution_id,
                                authority_revision,
                                &device_id,
                                participant_epoch,
                                boundary_zone_us,
                            )
                            && !Self::has_pending_precise_control(state)
                            && Self::current_producer_id(state)
                                .is_some_and(|id| state.zone_audio_hub.take_ready_auto_next(id))
                        {
                            maybe_auto_next_revision = Some(authority_revision);
                        }
                    }
                    PreciseExecutionEvent::ParticipantFailed {
                        execution_id,
                        authority_revision,
                        device_id,
                        participant_epoch,
                        failure,
                    } => {
                        if state.playback_state != PlaybackState::Playing
                            || state.zone_audio_hub.teardown_transaction().is_some()
                        {
                            return Ok(());
                        }
                        let Some(execution) = state.zone_audio_hub.committed_execution() else {
                            return Ok(());
                        };
                        if execution.execution_id != execution_id
                            || execution.authority_revision != authority_revision
                            || !execution.participants.contains(&device_id)
                            || state
                                .zone_audio_hub
                                .participant_liveness(&device_id)
                                .is_none_or(|fact| fact.scope.participant_epoch != participant_epoch)
                        {
                            return Ok(());
                        }
                        tracing::warn!(zone = %state.name, %device_id, ?failure, "isolating failed Precise participant");
                        let failed_fact = state.zone_audio_hub.participant_liveness(&device_id).cloned();
                        let failure_is_recoverable = failure.recoverable();
                        let Some(failed_fact) = failed_fact else {
                            return Ok(());
                        };
                        let Some(cleanup_id) = state.zone_audio_hub.begin_failed_participant_cleanup(
                            device_id.clone(),
                            failed_fact.scope,
                            failure,
                            failure_is_recoverable,
                        ) else {
                            return Ok(());
                        };
                        let retry_file =
                            failure_is_recoverable && matches!(failure, PreciseParticipantFailure::Source(_));
                        if (retry_file
                            || matches!(
                                failure,
                                PreciseParticipantFailure::TransportDisconnected
                                    | PreciseParticipantFailure::PcmStreamFailed
                                    | PreciseParticipantFailure::LivenessExpired
                            ))
                            && let Some(binding) = state.precise_outputs.get(&device_id)
                            && let Some(manager) = &state.device_manager
                        {
                            // Once per isolation, not once per failed cleanup: the
                            // existing endpoint owner verifies communication recovery.
                            let _ = manager.cast(DeviceManagerMessage::RevalidateRemoteBinding {
                                device_id: device_id.clone(),
                                actor_id: binding.actor.get_id(),
                            });
                        }
                        if let PreciseParticipantFailure::Source(source) = failure
                            && !failure_is_recoverable
                            && state.zone_audio_hub.unfenced_participant_count() == 0
                            && let Some(track_id) = Self::current_producer_id(state)
                        {
                            state.zone_audio_hub.record_source_failure(
                                crate::music_player::zone_audio_hub::PreciseSourceTerminalScope {
                                    track_id,
                                    execution_id,
                                    authority_revision,
                                },
                                failed_fact.boundary_zone_us,
                                source,
                            );
                        }
                        // A file error owns the source result before retirement clears it.
                        // Teardown adopts all live member cleanups, including this one.
                        let source_owns_result = Self::settle_failed_precise_source(state).await;
                        if state.zone_audio_hub.teardown_transaction().is_none()
                            && (source_owns_result || !Self::retire_failed_precise_execution(state, failed_fact.scope))
                        {
                            Self::dispatch_precise_member_cleanup(
                                state,
                                cleanup_id,
                                device_id.clone(),
                                failed_fact.scope,
                            );
                        }
                        Self::emit_player_state_snapshot(state, None).await;
                        Self::emit_zone_sync_snapshot(state).await;
                    }
                }
                if Self::settle_failed_precise_source(state).await
                    || (!Self::has_pending_precise_control(state)
                        && maybe_auto_next_revision.is_none()
                        && Self::begin_finished_precise_track_cleanup(state).await)
                {
                    return Ok(());
                }
                if let Some(control_authority_revision) = maybe_auto_next_revision {
                    if !Self::finish_presented_producer(state, control_authority_revision).await {
                        state.is_transitioning = false;
                        Self::reset_precise_producer(state);
                        Self::freeze_precise_execution(state);
                        state.playback_state = PlaybackState::Error;
                        state.sync_state = ZoneSyncState::Frozen;
                        Self::emit_player_state_snapshot(state, None).await;
                        Self::emit_zone_sync_snapshot(state).await;
                    }
                }
            }

            ZoneMessage::PreciseRecoveryDeadlineExpired(deadline) => {
                if state.zone_audio_hub.lifecycle_clock().now() >= deadline.expires_at
                    && state.zone_audio_hub.take_expired_recovery_deadline(deadline)
                {
                    Self::cancel_precise_playback_admission(state);
                    state
                        .producer_push_gate
                        .store(false, std::sync::atomic::Ordering::Release);
                    Self::reset_precise_producer(state);
                    state.playback_state = PlaybackState::Error;
                    state.sync_state = ZoneSyncState::Frozen;
                    state.zone_audio_hub.clear();
                    state.zone_audio_hub.set_sync_failure(Some(
                        lianyin_share::structs::player_state::PreciseSyncFailure::AllParticipantsFailed,
                    ));
                    state.participants.clear();
                    Self::emit_player_state_snapshot(state, None).await;
                    Self::emit_zone_sync_snapshot(state).await;
                }
            }

            ZoneMessage::CompletePreciseFailureCleanup { .. } => {
                tracing::error!(zone = %state.name, "recovery-window marker escaped teardown resolution");
                state
                    .producer_push_gate
                    .store(false, std::sync::atomic::Ordering::Release);
                Self::reset_precise_producer(state);
                state.playback_state = PlaybackState::Error;
                state.sync_state = ZoneSyncState::Frozen;
                state.zone_audio_hub.clear();
                state.zone_audio_hub.set_sync_failure(Some(
                    lianyin_share::structs::player_state::PreciseSyncFailure::TeardownUnproven,
                ));
                state.participants.clear();
                Self::emit_player_state_snapshot(state, None).await;
                Self::emit_zone_sync_snapshot(state).await;
            }

            ZoneMessage::SetEndpointServer { endpoint_server } => {
                tracing::debug!(zone = %state.name, "Zone: 收到 EndpointServer 引用");
                state.endpoint_server = Some(endpoint_server);
                Self::publish_shared_state(state);
            }

            ZoneMessage::EndpointRevoked { endpoint_id } => {
                tracing::debug!(zone = %state.name, endpoint_id, "Zone: 收到 EndpointRevoked");
                // 检查当前播放歌曲是否依赖被撤销的端点
                let current_music_id = state.current_index.and_then(|idx| Self::active_music_id_at(state, idx));
                if let Some(music_id) = current_music_id {
                    if let Ok(musics) = crate::db::AppDb::get().get_list_music(vec![music_id]) {
                        if let Some(music) = musics.into_iter().next() {
                            if let MusicOrigin::Remote { endpoints } = &music.private.origin {
                                let remaining: Vec<_> =
                                    endpoints.iter().filter(|s| s.endpoint_id != endpoint_id).collect();
                                if remaining.is_empty() {
                                    tracing::warn!(zone = %state.name, "Source endpoint revoked; scoped source terminal remains the only AutoNext authority");
                                    return Ok(());
                                }
                            }
                        }
                    }
                }
            }

            // P2: Flapping 去抖 — 离线确认延迟到期
            ZoneMessage::FlappingDebounceExpired { device_id } => {
                // 仅当设备仍在 pending_offline 中（未被后续 added 取消）时才标记 Offline
                if state.pending_offline_devices.remove(&device_id) {
                    let current_gen = state
                        .device_recovery_state
                        .get(&device_id)
                        .map(|s| match s {
                            RemoteDeviceRecoveryState::Offline { generation } => *generation,
                            #[cfg(test)]
                            RemoteDeviceRecoveryState::Recovering { generation }
                            | RemoteDeviceRecoveryState::Failed { generation, .. } => *generation,
                            #[cfg(test)]
                            RemoteDeviceRecoveryState::Online => 0,
                        })
                        .unwrap_or(0);
                    Self::mark_remote_offline(state, &device_id, current_gen);
                }
            }

            ZoneMessage::ReconcileStartup { input, reply } => {
                let result = Self::reconcile_startup(state, input).await;
                let _ = reply.send(result);
            }
            ZoneMessage::RemoteProxyDetached { .. }
            | ZoneMessage::ObserveSharedState { .. }
            | ZoneMessage::PublishSharedState
            | ZoneMessage::InvalidateSharedQueue { .. }
            | ZoneMessage::OpenInputSession { .. }
            | ZoneMessage::CommitQueueEdit { .. }
            | ZoneMessage::CommitWorkspaceEdit { .. }
            | ZoneMessage::RemoteControl { .. }
            | ZoneMessage::RemoteControlResult { .. }
            | ZoneMessage::CompleteSelectionContent { .. }
            | ZoneMessage::RevokeClientPreparation { .. }
            | ZoneMessage::RemoteSessionReleased { .. }
            | ZoneMessage::ControlRequest { .. }
            | ZoneMessage::SelectTrack { .. }
            | ZoneMessage::SelectionCommand { .. }
            | ZoneMessage::SelectionFinished { .. }
            | ZoneMessage::CompleteSelectionRetirement { .. }
            | ZoneMessage::ToggleAuthorized { .. }
            | ZoneMessage::PlayAuthorized { .. }
            | ZoneMessage::SeekAuthorized { .. }
            | ZoneMessage::LoadMusicListAuthorized { .. }
            | ZoneMessage::NextAuthorized { .. }
            | ZoneMessage::NextDirectControl(_)
            | ZoneMessage::NavigateTo { .. }
            | ZoneMessage::PreviousAuthorized { .. }
            | ZoneMessage::PreviousDirectControl(_)
            | ZoneMessage::SourcePreparationResolved { .. }
            | ZoneMessage::DriveReadyPreciseOperation { .. }
            | ZoneMessage::SeekOutputClaimed { .. }
            | ZoneMessage::RemoteBindingRecovered { .. }
            | ZoneMessage::RemoteRendererClockReady { .. }
            | ZoneMessage::ResumeAddedOutput { .. }
            | ZoneMessage::OutputRoutePlayResumed { .. }
            | ZoneMessage::PreciseMemberTeardownReturned { .. }
            | ZoneMessage::DrivePreciseAdmissionCleanup
            | ZoneMessage::DrivePrecisePlaybackAdmission { .. }
            | ZoneMessage::RemoteZoneStreamAttachAccepted { .. }
            | ZoneMessage::DrivePreciseMemberAdmission { .. }
            | ZoneMessage::OutputRouteDelivery { .. }
            | ZoneMessage::OutputRouteReadyCommitGranted { .. } => {
                unreachable!("pre-dispatch messages are canonicalized before dispatch")
            }
        }
        Ok(())
    }
}

impl Zone {
    fn remove_endpoint_clock_bindings_for_zone_device_ids(
        device_ids: &[DeviceId],
        registry: &ActorRef<EndpointClockRegistryMessage>,
    ) {
        for device_id in device_ids {
            let Some((endpoint_id_str, _)) = parse_remote_device_id(device_id) else {
                continue;
            };
            let Ok(endpoint_id) = endpoint_id_str.parse::<EndpointId>() else {
                tracing::warn!(
                    device_id,
                    "无法从 remote device_id 解析 endpoint_id，跳过 post-stop/restore registry cleanup"
                );
                continue;
            };
            let _ = registry.cast(EndpointClockRegistryMessage::RemoveMember {
                endpoint_id,
                device_id: device_id.clone(),
                reply: None,
            });
        }
    }

    pub(super) fn current_control_authority_revision() -> u64 {
        crate::db::AppDb::get()
            .get_committed_authority_bundle()
            .ok()
            .flatten()
            .map(|bundle| bundle.snapshot.control_authority_revision)
            .unwrap_or(0)
    }

    pub(super) fn current_control_authority_revision_result() -> Result<u64, PreciseCommitError> {
        let bundle = crate::db::AppDb::get()
            .get_committed_authority_bundle()
            .map_err(|_| PreciseCommitError::AuthorityUnavailable)?;
        bundle
            .map(|bundle| bundle.snapshot.control_authority_revision)
            .ok_or(PreciseCommitError::AuthorityUnavailable)
    }

    pub(super) fn stamp_player_state_control_authority_revision_for_revision(
        mut player_state: PlayerState,
        control_authority_revision: u64,
    ) -> PlayerState {
        player_state.control_authority_revision = Some(control_authority_revision);
        player_state
    }
}

#[cfg(test)]
mod zone_tests;
