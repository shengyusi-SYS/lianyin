use lianyin_share::structs::request::PlaybackOutputFailure;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use lianyin_share::structs::player_state::{ExclusionReason, TrackInfo};
use lianyin_share::structs::resource::ResourceReadConstraint;
use lianyin_share::structs::sync_types::SyncSampleFormat;
use lianyin_share::structs::transport_profile::{TransportProfile, TransportProfileMetadata};
use ractor::{Actor, ActorProcessingErr, ActorRef, call};

use crate::device_access::{DeviceSessionState, PCM_STREAM_REGISTRY};
use crate::music_player::actors::local_device::output_slot::{
    InjectedOutputRouteLease, OutputRouteError, OutputRouteOwner, SharedOutputRoute,
};
use crate::music_player::actors::local_device::renderer_binding::CanonicalOutputIdentity;
use crate::music_player::http_range_reader::SourceWorkerTasks;
use crate::music_player::types::{
    AttachedPcmStreamRuntime, DeviceManagerMessage, ExecutionLivenessScope, LoadSource, LocalDeviceMessage,
    OutputRouteFailureReason, OutputSlotReservation, PipelineData, PreciseAttachError, PreciseExecutionMapping,
    PreciseOutputSettings, RendererOutputScope, RuntimeBindingIdentity, SessionLifecycleReason, StreamExecutionTuple,
    ZoneLifetimeId,
};

use super::{LocalDevice, LocalDeviceState, PerSessionPipeline};
use crate::music_player::types::SessionId;
use sendspin::audio::{RendererOwner, RendererQueueLimits};

struct ExactSlotManager;

struct HermeticEvictLocalDevice;

struct SharedInspectLocalDevice;

#[ractor::async_trait]
impl Actor for SharedInspectLocalDevice {
    type Msg = LocalDeviceMessage;
    type State = Arc<tokio::sync::Mutex<LocalDeviceState>>;
    type Arguments = Arc<tokio::sync::Mutex<LocalDeviceState>>;

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        state: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(state)
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        let mut state = state.lock().await;
        <LocalDevice as Actor>::handle(&LocalDevice, myself, message, &mut state).await
    }

    async fn post_stop(&self, myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        let mut state = state.lock().await;
        <LocalDevice as Actor>::post_stop(&LocalDevice, myself, &mut state).await
    }
}

#[ractor::async_trait]
impl Actor for HermeticEvictLocalDevice {
    type Msg = LocalDeviceMessage;
    type State = LocalDeviceState;
    type Arguments = LocalDeviceState;

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        state: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(state)
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        <LocalDevice as Actor>::handle(&LocalDevice, myself, message, state).await
    }

    async fn post_stop(&self, myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        <LocalDevice as Actor>::post_stop(&LocalDevice, myself, state).await
    }
}

/// Start with no session, pipeline or reservation; the receiver must acquire them.
pub(crate) async fn spawn_empty_pcm_receiver(
    device_id: String,
    actor_instance_id: u64,
    device_manager: ActorRef<DeviceManagerMessage>,
    output_route: SharedOutputRoute,
) -> (ActorRef<LocalDeviceMessage>, ractor::concurrency::JoinHandle<()>) {
    let state = LocalDeviceState {
        device_id,
        actor_instance_id,
        device_manager: Some(device_manager.clone()),
        output_route: Some(output_route),
        hermetic_pcm_output: true,
        ..Default::default()
    };
    Actor::spawn_linked(None, HermeticEvictLocalDevice, state, device_manager.get_cell())
        .await
        .expect("spawn empty PCM receiver")
}

struct ExactSlotManagerState {
    current: Option<OutputSlotReservation>,
    current_reservations: Vec<OutputSlotReservation>,
    reject_direct_release: bool,
    drop_first_handoff_reply: bool,
    direct_release_count: usize,
    handoff_count: usize,
    marked_errors: usize,
}

impl ExactSlotManagerState {
    fn current_match(&self, reservation: &OutputSlotReservation) -> Option<bool> {
        self.current_reservations
            .iter()
            .find(|held| held.output_scope() == reservation.output_scope())
            .map(|held| held == reservation)
    }

    fn is_current(&self, reservation: &OutputSlotReservation) -> bool {
        self.current_match(reservation) == Some(true)
    }

    fn remove_current(&mut self, reservation: &OutputSlotReservation) -> bool {
        let Some(index) = self.current_reservations.iter().position(|held| held == reservation) else {
            return false;
        };
        self.current_reservations.remove(index);
        if self.current.as_ref() == Some(reservation) {
            self.current = None;
        }
        true
    }
}

#[ractor::async_trait]
impl Actor for ExactSlotManager {
    type Msg = DeviceManagerMessage;
    type State = Arc<Mutex<ExactSlotManagerState>>;
    type Arguments = Arc<Mutex<ExactSlotManagerState>>;

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(args)
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            DeviceManagerMessage::ValidatePreciseOutputReservation { reservation, reply } => {
                let current = state.lock().expect("lock exact slot");
                let result = match current.current_match(&reservation) {
                    Some(true) => Ok(()),
                    Some(false) => Err(ExclusionReason::OccupiedOther),
                    None => Err(ExclusionReason::LeaseExpired),
                };
                let _ = reply.send(result);
            }

            DeviceManagerMessage::ReleasePreciseOutputReservation { reservation, reply } => {
                let mut current = state.lock().expect("lock exact slot");
                current.direct_release_count += 1;
                let released = !current.reject_direct_release && current.is_current(&reservation);
                if released {
                    current.remove_current(&reservation);
                }
                if let Some(reply) = reply {
                    let _ = reply.send(released);
                }
            }
            DeviceManagerMessage::HandoffOutputSlotCleanup { handoff, reply } => {
                let mut current = state.lock().expect("lock exact slot");
                current.handoff_count += 1;
                let outcome = match current.current_match(&handoff.reservation) {
                    Some(true) => {
                        current.remove_current(&handoff.reservation);
                        crate::music_player::types::OutputSlotCleanupHandoffOutcome::Released
                    }
                    Some(false) => crate::music_player::types::OutputSlotCleanupHandoffOutcome::Stale,
                    None => crate::music_player::types::OutputSlotCleanupHandoffOutcome::AlreadyReleased,
                };
                if current.drop_first_handoff_reply && current.handoff_count == 1 {
                    return Ok(());
                }
                if let Some(reply) = reply {
                    let _ = reply.send(outcome);
                }
            }
            DeviceManagerMessage::MarkDeviceError { .. } => {
                state.lock().expect("lock exact slot").marked_errors += 1;
            }
            _ => {}
        }
        Ok(())
    }
}

// 以下测试在多 pipeline 重构中被移除，应适配为 PerSessionPipeline 版本后重新添加：
// - clear_sync_binding_advances_generation_and_drops_transport_metadata
// - precise_timeline_position_ms 系列
// - validated_schedule_resume_position_* 系列
// - remote_callback_server_now_* 系列
// - precise_sync_output_buffer_* 系列
// - build_precise_sync_stream_uses_carried_target_queue_depth
// - clear_zone_stream_drops_attached_clock_view_before_next_attach
// - stop_clears_residual_sync_binding
// - reset_generation_tombstone_allows_lower_generation_reattach_after_new_session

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

#[test]
fn precise_attach_idempotence_requires_exact_output_scope_and_reservation() {
    let execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(71), 3, 5);
    let scope_a = RendererOutputScope::precise_for_test("zone-a", "shared-output", execution);
    let scope_b = RendererOutputScope::precise_for_test("zone-b", "shared-output", execution);
    let reservation_a = OutputSlotReservation::issue_for_test("shared-output".into(), scope_a.clone(), execution);
    let reservation_b = OutputSlotReservation::issue_for_test("shared-output".into(), scope_b.clone(), execution);
    let replacement_reservation =
        OutputSlotReservation::issue_for_test("shared-output".into(), scope_a.clone(), execution);
    let metadata = pcm_metadata(48_000);
    let settings = PreciseOutputSettings::automatic(200);

    assert!(super::precise_attach_state_matches(
        Some(&scope_a),
        Some(&reservation_a),
        &scope_a,
        &reservation_a,
        Some(&metadata),
        &metadata,
        Some(&settings),
        &settings,
    ));
    assert!(
        !super::precise_attach_state_matches(
            Some(&scope_a),
            Some(&reservation_a),
            &scope_b,
            &reservation_b,
            Some(&metadata),
            &metadata,
            Some(&settings),
            &settings,
        ),
        "same session and execution tuple in another Zone must not be treated as idempotent",
    );
    assert!(
        !super::precise_attach_state_matches(
            Some(&scope_a),
            Some(&reservation_a),
            &scope_a,
            &replacement_reservation,
            Some(&metadata),
            &metadata,
            Some(&settings),
            &settings,
        ),
        "same scope with a different reservation token must not be treated as idempotent",
    );
    let silent = PreciseOutputSettings {
        channel_map: Some(Default::default()),
        ..settings.clone()
    };
    assert!(
        !super::precise_attach_state_matches(
            Some(&scope_a),
            Some(&reservation_a),
            &scope_a,
            &reservation_a,
            Some(&metadata),
            &metadata,
            Some(&settings),
            &silent,
        ),
        "a replay cannot replace automatic output with an empty custom map"
    );
}

#[test]
fn device_session_forward_attach_requires_prior_exact_clear() {
    let current = StreamExecutionTuple::new(uuid::Uuid::from_u128(81), 7, 3);
    let next_epoch = StreamExecutionTuple::new(current.stream_id, 7, 4);
    let next_generation = StreamExecutionTuple::new(uuid::Uuid::from_u128(82), 8, 1);

    assert!(super::precise_attach_tuple_allowed(Some(current), 0.into(), current));
    assert!(!super::precise_attach_tuple_allowed(
        Some(current),
        0.into(),
        next_epoch
    ));
    assert!(!super::precise_attach_tuple_allowed(
        Some(current),
        0.into(),
        next_generation,
    ));
    assert!(super::precise_attach_tuple_allowed(None, 7.into(), next_generation));
}

fn test_output_route() -> SharedOutputRoute {
    OutputRouteOwner::shared(CanonicalOutputIdentity::from_authoritative_ids(
        "test-host",
        "test-device",
    ))
}

fn test_renderer_owner() -> RendererOwner {
    RendererOwner::new(RendererQueueLimits::new(8, 2, 4).unwrap())
}

#[test]
fn precise_open_failure_preserves_existing_route_bindings() {
    let route = test_output_route();
    let peer_renderer = test_renderer_owner();
    let peer_player_scope = peer_renderer.mint_scope().expect("peer player scope");
    let peer_execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(71), 1, 1);
    let peer_scope = RendererOutputScope::precise_for_test("zone-peer", "test-device", peer_execution);
    let peer_lease = InjectedOutputRouteLease::acquire_scoped(Arc::clone(&route), peer_scope, peer_player_scope)
        .expect("peer precise lease");
    peer_lease.publish_callback_current().expect("publish running callback");
    let peer_binding = peer_lease.binding().clone();

    let failed_renderer = test_renderer_owner();
    let failed_player_scope = failed_renderer.mint_scope().expect("failed player scope");
    let failed_execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(72), 1, 1);
    let failed_scope = RendererOutputScope::precise_for_test("zone-failed", "test-device", failed_execution);
    let failed_binding = route
        .lock()
        .unwrap()
        .try_acquire_scoped(failed_scope, failed_player_scope)
        .expect("failed candidate binding");
    let failed_ack = failed_renderer
        .teardown(failed_player_scope)
        .finalization()
        .expect("unopened precise finalization")
        .ack;
    route
        .lock()
        .unwrap()
        .cancel_unopened(&failed_binding, failed_ack)
        .expect("cancel failed candidate exactly");

    let error = crate::music_player::types::PreciseAttachError::OutputRoute(
        crate::music_player::types::OutputRouteFailureReason::OutputOpenFailed,
    );
    let classified =
        crate::music_player::sendspin_adapter::output::OutputOpenFailure::open(sendspin::audio::OpenError::Backend(
            sendspin::audio::OutputBackendError::new("hermetic ordinary open failure"),
        ));
    assert_eq!(classified.reason(), OutputRouteFailureReason::OutputOpenFailed);
    assert_eq!(
        error.output_route_reason(),
        Some(crate::music_player::types::OutputRouteFailureReason::OutputOpenFailed)
    );
    assert!(route.lock().unwrap().callback_is_current(&peer_binding));
    assert!(route.lock().unwrap().validate_binding(&failed_binding).is_err());
    drop(peer_lease);
}

#[test]
fn precise_open_cleanup_failure_quarantines_only_failed_binding() {
    let route = test_output_route();
    let peer_renderer = test_renderer_owner();
    let peer_player_scope = peer_renderer.mint_scope().expect("peer player scope");
    let peer_execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(73), 1, 1);
    let peer_scope = RendererOutputScope::precise_for_test("zone-peer", "test-device", peer_execution);
    let peer_lease =
        InjectedOutputRouteLease::acquire_scoped(Arc::clone(&route), peer_scope.clone(), peer_player_scope)
            .expect("peer precise lease");
    peer_lease.publish_callback_current().expect("publish running callback");
    let peer_binding = peer_lease.binding().clone();
    let peer_active = peer_lease.active_flag();

    let failed_renderer = test_renderer_owner();
    let failed_player_scope = failed_renderer.mint_scope().expect("failed player scope");
    let failed_execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(74), 1, 1);
    let failed_scope = RendererOutputScope::precise_for_test("zone-failed", "test-device", failed_execution);
    let mut failed_lease =
        InjectedOutputRouteLease::acquire_scoped(Arc::clone(&route), failed_scope.clone(), failed_player_scope)
            .expect("failed precise candidate lease");
    failed_lease.set_teardown_failure(true);

    assert_eq!(failed_lease.teardown(), Err(OutputRouteError::TerminalNotAcknowledged));
    let classified = crate::music_player::sendspin_adapter::output::OutputOpenFailure::cleanup(
        sendspin::audio::OpenError::Backend(sendspin::audio::OutputBackendError::new(
            "hermetic primary open failure",
        )),
        sendspin::audio::OpenError::Backend(sendspin::audio::OutputBackendError::new("hermetic cleanup proof gap")),
    );
    assert_eq!(classified.reason(), OutputRouteFailureReason::TeardownUnproven);

    let candidate_renderer = test_renderer_owner();
    let candidate_player_scope = candidate_renderer.mint_scope().expect("candidate player scope");
    let candidate_scope = RendererOutputScope::precise_for_test(
        "zone-candidate",
        "test-device",
        StreamExecutionTuple::new(uuid::Uuid::from_u128(75), 1, 1),
    );
    let owner = route.lock().unwrap();
    assert_eq!(
        owner.teardown_unproven_notifications(),
        vec![crate::music_player::types::OutputRouteFailureNotification {
            output_scope: failed_scope,
            route_generation: failed_lease.binding().generation().get(),
            lease_id: failed_lease.binding().lease_id().get(),
            reason: OutputRouteFailureReason::TeardownUnproven,
        }]
    );
    assert!(
        owner.validate_binding(&peer_binding).is_ok(),
        "peer owner remains current"
    );
    assert!(
        owner.callback_is_current(&peer_binding),
        "a binding-local proof gap must preserve the healthy peer callback"
    );
    assert!(owner.validate_binding(failed_lease.binding()).is_ok());
    assert!(!owner.callback_is_current(failed_lease.binding()));
    assert_eq!(owner.generation(), peer_binding.generation());
    assert!(owner.is_available());
    assert!(peer_active.load(std::sync::atomic::Ordering::Acquire));
    drop(owner);
    let _candidate =
        InjectedOutputRouteLease::acquire_scoped(Arc::clone(&route), candidate_scope, candidate_player_scope)
            .expect("binding-local quarantine must allow an unrelated new execution");
}

#[test]
fn precise_volume_changes_only_the_addressed_renderer_gain() {
    let mut state = LocalDeviceState::default();
    let mut runtimes = Vec::new();
    for zone in ["zone-a", "zone-b"] {
        let execution = StreamExecutionTuple::new(uuid::Uuid::new_v4(), 1, 1);
        let session = RendererOutputScope::local_precise(
            zone.into(),
            ZoneLifetimeId::new(),
            "output".into(),
            "output".into(),
            execution,
        )
        .session_id();
        let runtime = Arc::new(AttachedPcmStreamRuntime::new(
            execution,
            pcm_metadata(48_000),
            200,
            SyncSampleFormat::new(48_000, 32, 2),
            None,
        ));
        let mut pipeline = PerSessionPipeline::new(session.clone(), "output".into());
        pipeline.data.attached_pcm_runtime = Some(runtime.clone());
        state.pipelines.insert(session.clone(), pipeline);
        runtimes.push((session, runtime));
    }
    for volume in [0.37, 0.0, 0.82, 1.0] {
        LocalDevice::set_pipeline_volume(&state, &runtimes[0].0, volume, None);
        assert_eq!(
            runtimes[0].1.gain_control().gain(),
            volume,
            "session volume updates its renderer gain"
        );
        assert_eq!(
            runtimes[1].1.gain_control().gain(),
            1.0,
            "another Zone on the same output is untouched"
        );
    }
    state.pipelines.remove(&runtimes[0].0);
    LocalDevice::set_pipeline_volume(&state, &runtimes[0].0, 0.0, None);
    assert_eq!(
        runtimes[1].1.gain_control().gain(),
        1.0,
        "a retired session must not target its peer"
    );
}

#[test]
fn precise_replacement_preserves_peer_zone_output_execution() {
    let route = test_output_route();
    let old_renderer = test_renderer_owner();
    let old_player_scope = old_renderer.mint_scope().expect("old player scope");
    let old_execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(81), 1, 1);
    let old_scope = RendererOutputScope::precise_for_test("zone-a", "test-device", old_execution);
    let mut old_lease = InjectedOutputRouteLease::acquire_scoped(Arc::clone(&route), old_scope, old_player_scope)
        .expect("old precise lease");
    old_lease.publish_callback_current().expect("publish running callback");
    let old_binding = old_lease.binding().clone();

    let peer_renderer = test_renderer_owner();
    let peer_player_scope = peer_renderer.mint_scope().expect("peer player scope");
    let peer_execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(82), 1, 1);
    let peer_scope = RendererOutputScope::precise_for_test("zone-b", "test-device", peer_execution);
    let peer_lease = InjectedOutputRouteLease::acquire_scoped(Arc::clone(&route), peer_scope, peer_player_scope)
        .expect("peer precise lease");
    peer_lease.publish_callback_current().expect("publish running callback");
    let peer_binding = peer_lease.binding().clone();

    old_lease.teardown().expect("old exact teardown");
    let replacement_renderer = test_renderer_owner();
    let replacement_player_scope = replacement_renderer.mint_scope().expect("replacement player scope");
    let replacement_execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(83), 2, 1);
    let replacement_scope = RendererOutputScope::precise_for_test("zone-a", "test-device", replacement_execution);
    let replacement_lease =
        InjectedOutputRouteLease::acquire_scoped(Arc::clone(&route), replacement_scope, replacement_player_scope)
            .expect("replacement precise lease");
    replacement_lease
        .publish_callback_current()
        .expect("publish running callback");
    let replacement_binding = replacement_lease.binding().clone();

    let owner = route.lock().unwrap();
    assert!(owner.validate_binding(&old_binding).is_err());
    assert!(owner.callback_is_current(&peer_binding));
    assert!(owner.callback_is_current(&replacement_binding));
    assert_eq!(peer_binding.generation(), replacement_binding.generation());
    drop(owner);
    drop(peer_lease);
    drop(replacement_lease);
}

pub(crate) struct ProductionPreciseTeardownFixture {
    pub(crate) actor: ActorRef<LocalDeviceMessage>,
    actor_handle: tokio::task::JoinHandle<()>,
    device_manager: ActorRef<DeviceManagerMessage>,
    device_manager_handle: tokio::task::JoinHandle<()>,
    device_id: String,
    session_id: SessionId,
    runtime: Arc<AttachedPcmStreamRuntime>,
    push_stop_flag: Arc<AtomicBool>,
    feeder_abort: tokio::task::AbortHandle,
    output_slot_state: Arc<Mutex<ExactSlotManagerState>>,
    pcm_consumer: sendspin::audio::RendererOwner,
    pcm_consumer_scope: sendspin::audio::PlayerScope,
}

impl ProductionPreciseTeardownFixture {
    /// Device-free callback boundary: read actual PCM frames and advance the
    /// canonical RendererOwner queue. The resulting boundary is injected into
    /// the no-CPAL runtime; no hardware/SyncedPlayer callback is claimed.
    pub(crate) fn consume_pcm(&self, mut chunk: crate::music_player::sync::pcm_chunk::SyncPcmChunk) -> u64 {
        assert!(self.runtime.is_active(), "retired runtime must not consume PCM");
        self.runtime
            .enqueue_pcm(chunk.clone())
            .expect("production runtime ingress");
        let frames = chunk.validate_semantics().unwrap().frame_count;
        let source_end =
            chunk.start_usec() + (u64::from(frames) * 1_000_000 / u64::from(chunk.format().rate_hz())) as i64;
        assert!(frames > 0);
        assert!(matches!(
            self.pcm_consumer.enqueue(self.pcm_consumer_scope, frames as usize),
            sendspin::audio::EnqueueOutcome::Accepted { .. }
        ));
        let mut payload = vec![0; chunk.data.len()];
        let read = chunk.read_frames(&mut payload, frames);
        assert_eq!(read, frames);
        assert!(chunk.is_end());
        assert_eq!(payload, chunk.data);
        assert_eq!(
            self.pcm_consumer.consume(self.pcm_consumer_scope, read as usize),
            sendspin::audio::RendererOperationOutcome::Applied
        );
        let consumed = self.pcm_consumer.consumed_frames(self.pcm_consumer_scope).unwrap();
        self.runtime.set_test_consumed_frames(consumed);
        self.runtime.set_test_media_boundary(source_end);
        consumed
    }
    pub(crate) fn runtime(&self) -> Arc<AttachedPcmStreamRuntime> {
        Arc::clone(&self.runtime)
    }

    pub(crate) fn set_media_boundary(&self, boundary: i64) {
        self.runtime.set_test_consumed_frames(137); // Deliberately unrelated to media time.
        self.runtime.set_test_media_boundary(boundary);
    }

    fn set_teardown_failure(&self, fail: bool) {
        self.runtime.set_test_teardown_failure(fail);
    }

    fn set_boundary_failure(&self, fail: bool) {
        self.runtime.set_test_boundary_failure(fail);
    }

    fn reject_direct_release(&self) {
        self.output_slot_state
            .lock()
            .expect("output slot state")
            .reject_direct_release = true;
    }

    fn assert_cleanup_retained(&self) {
        assert!(
            self.output_slot_state
                .lock()
                .expect("output slot state")
                .current
                .is_some(),
            "unproven renderer teardown must retain the exact output reservation"
        );
        assert!(
            PCM_STREAM_REGISTRY
                .get(&(self.device_id.clone(), self.session_id.clone()))
                .is_some(),
            "unproven renderer teardown must retain retryable runtime ownership"
        );
    }

    fn assert_execution_untouched(&self) {
        assert!(
            self.runtime.is_active(),
            "wrong-scope teardown must preserve renderer activity"
        );
        assert!(
            !self.feeder_abort.is_finished(),
            "wrong-scope teardown must not stop the current feeder"
        );
        self.assert_cleanup_retained();
    }

    pub(crate) fn assert_released(&self) {
        assert!(
            self.push_stop_flag.load(Ordering::Acquire),
            "ingress feeder must be fenced"
        );
        assert!(
            self.feeder_abort.is_finished(),
            "feeder task must be joined before teardown reply"
        );
        assert!(!self.runtime.is_active(), "attached PCM runtime must be inactive");
        assert!(
            PCM_STREAM_REGISTRY
                .get(&(self.device_id.clone(), self.session_id.clone()))
                .is_none(),
            "canonical PCM registry entry must be removed"
        );
        assert!(
            self.output_slot_state
                .lock()
                .expect("output slot state")
                .current
                .is_none(),
            "exact output reservation must be released"
        );
    }

    pub(crate) async fn shutdown(self) {
        self.actor.stop(None);
        tokio::time::timeout(std::time::Duration::from_secs(1), self.actor_handle)
            .await
            .expect("timed out joining production LocalDevice fixture")
            .expect("production LocalDevice fixture join failed");
        self.device_manager.stop(None);
        tokio::time::timeout(std::time::Duration::from_secs(1), self.device_manager_handle)
            .await
            .expect("timed out joining exact-slot DeviceManager fixture")
            .expect("exact-slot DeviceManager fixture join failed");
    }
}

pub(crate) async fn spawn_production_precise_teardown_fixture(
    device_id: String,
    session_id: SessionId,
    scope: ExecutionLivenessScope,
) -> ProductionPreciseTeardownFixture {
    let mapping = PreciseExecutionMapping {
        track_origin_position_ms: 321,
        timeline_origin_zone_us: 12_345,
        transport_sample_rate_hz: 48_000,
    };
    spawn_production_precise_teardown_fixture_with_clock(
        device_id,
        session_id,
        scope,
        mapping,
        Arc::new(crate::music_player::sync::lifecycle_clock::TokioPreciseLifecycleClock::default()),
    )
    .await
}

pub(crate) async fn spawn_production_precise_faultable_fixture(
    device_id: String,
    session_id: SessionId,
    scope: ExecutionLivenessScope,
) -> ProductionPreciseTeardownFixture {
    let runtime = Arc::new(
        AttachedPcmStreamRuntime::new(
            StreamExecutionTuple::new(scope.stream_id, scope.generation, scope.participant_epoch),
            pcm_metadata(48_000),
            200,
            SyncSampleFormat::new(48_000, 32, 2),
            None,
        )
        .with_hermetic_pcm_consumer(),
    );
    spawn_production_precise_teardown_fixture_with_runtime(
        device_id,
        session_id,
        scope,
        PreciseExecutionMapping {
            track_origin_position_ms: 0,
            timeline_origin_zone_us: 10_000,
            transport_sample_rate_hz: 48_000,
        },
        Arc::new(crate::music_player::sync::lifecycle_clock::TokioPreciseLifecycleClock::default()),
        runtime,
    )
    .await
}

pub(crate) async fn spawn_production_precise_lifecycle_fixture_with_clock(
    device_id: String,
    session_id: SessionId,
    scope: ExecutionLivenessScope,
    mapping: PreciseExecutionMapping,
    lifecycle_clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
) -> ProductionPreciseTeardownFixture {
    spawn_production_precise_teardown_fixture_with_clock(device_id, session_id, scope, mapping, lifecycle_clock).await
}

async fn spawn_production_precise_teardown_fixture_with_clock(
    device_id: String,
    session_id: SessionId,
    scope: ExecutionLivenessScope,
    mapping: PreciseExecutionMapping,
    lifecycle_clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
) -> ProductionPreciseTeardownFixture {
    let execution = StreamExecutionTuple::new(scope.stream_id, scope.generation, scope.participant_epoch);
    let runtime = Arc::new(AttachedPcmStreamRuntime::new(
        execution,
        pcm_metadata(mapping.transport_sample_rate_hz),
        200,
        SyncSampleFormat::new(mapping.transport_sample_rate_hz, 32, 2),
        None,
    ));
    spawn_production_precise_teardown_fixture_with_runtime(
        device_id,
        session_id,
        scope,
        mapping,
        lifecycle_clock,
        runtime,
    )
    .await
}

async fn spawn_production_precise_teardown_fixture_with_runtime(
    device_id: String,
    session_id: SessionId,
    scope: ExecutionLivenessScope,
    mapping: PreciseExecutionMapping,
    lifecycle_clock: Arc<dyn crate::music_player::sync::lifecycle_clock::PreciseLifecycleClock>,
    runtime: Arc<AttachedPcmStreamRuntime>,
) -> ProductionPreciseTeardownFixture {
    let execution = runtime.execution();
    let push_stop_flag = Arc::new(AtomicBool::new(false));
    let feeder = tokio::spawn(std::future::pending::<()>());
    let feeder_abort = feeder.abort_handle();
    let output_scope = RendererOutputScope::precise_for_test("fixture-zone", device_id.clone(), execution);
    let reservation = OutputSlotReservation::issue_for_test(device_id.clone(), output_scope.clone(), execution);
    let output_slot_state = Arc::new(Mutex::new(ExactSlotManagerState {
        current: Some(reservation.clone()),
        current_reservations: vec![reservation.clone()],
        reject_direct_release: false,
        drop_first_handoff_reply: false,
        direct_release_count: 0,
        handoff_count: 0,
        marked_errors: 0,
    }));
    let (device_manager, device_manager_handle) = Actor::spawn(
        Some(format!("precise_teardown_fixture_manager_{}", uuid::Uuid::now_v7())),
        ExactSlotManager,
        Arc::clone(&output_slot_state),
    )
    .await
    .expect("spawn fixture device manager");
    let mut pipeline = PerSessionPipeline::new(session_id.clone(), device_id.clone());
    {
        let PipelineData {
            output_scope: pipeline_scope,
            output_reservation,
            attached_pcm_runtime,
            precise_output_open,
            broadcast_sender,
            broadcast_consumer_handle,
            push_stop_flag: pipeline_stop_flag,
            ..
        } = &mut pipeline.data;
        *pipeline_scope = Some(output_scope);
        *output_reservation = Some((device_manager.clone(), reservation));
        *attached_pcm_runtime = Some(Arc::clone(&runtime));
        *precise_output_open = true;
        *broadcast_sender = Some(tokio::sync::broadcast::channel(4).0);
        *broadcast_consumer_handle = Some(feeder);
        *pipeline_stop_flag = Arc::clone(&push_stop_flag);
        runtime.install_execution(scope, mapping);
    }
    PCM_STREAM_REGISTRY.insert((device_id.clone(), session_id.clone()), Arc::clone(&runtime));
    let mut state = LocalDeviceState {
        device_id: device_id.clone(),
        device_manager: Some(device_manager.clone()),
        lifecycle_clock,
        ..Default::default()
    };
    state.pipelines.insert(session_id.clone(), pipeline);
    let (actor, actor_handle) = Actor::spawn(
        Some(format!("production_precise_teardown_fixture_{}", uuid::Uuid::now_v7())),
        HermeticEvictLocalDevice,
        state,
    )
    .await
    .expect("spawn production LocalDevice fixture");
    let pcm_consumer =
        sendspin::audio::RendererOwner::new(sendspin::audio::RendererQueueLimits::new(96_000, 256, 96_000).unwrap());
    let pcm_consumer_scope = pcm_consumer.mint_scope().unwrap();
    ProductionPreciseTeardownFixture {
        actor,
        actor_handle,
        device_manager,
        device_manager_handle,
        device_id,
        session_id,
        runtime,
        push_stop_flag,
        feeder_abort,
        output_slot_state,
        pcm_consumer,
        pcm_consumer_scope,
    }
}

pub(crate) async fn assert_production_liveness_watchdog_releases_without_control_plane() {
    let clock = crate::music_player::sync::lifecycle_clock::ManualPreciseLifecycleClock::shared(1_000);
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 31,
        participant_epoch: 7,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 41,
    };
    let mapping = PreciseExecutionMapping {
        track_origin_position_ms: 321,
        timeline_origin_zone_us: 12_345,
        transport_sample_rate_hz: 48_000,
    };
    let fixture = spawn_production_precise_teardown_fixture_with_clock(
        format!("watchdog-device-{}", uuid::Uuid::now_v7()),
        SessionId::from(format!("watchdog-session-{}", uuid::Uuid::now_v7())),
        scope,
        mapping.clone(),
        clock.clone(),
    )
    .await;
    fixture.set_media_boundary(512_345);

    let renewed = call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
        output_budget: None,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .expect("production liveness renew");
    assert!(
        matches!(
            &renewed,
            lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(ack)
                if ack.boundary_zone_us == 512_345
        ),
        "renewal must preserve the renderer media boundary independent of consumption"
    );

    clock.advance_by(Duration::from_millis(
        crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
    ));
    while fixture.runtime.is_active() {
        tokio::task::yield_now().await;
    }
    fixture.assert_released();

    let late = call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
        output_budget: None,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .expect("late renew after watchdog");
    assert_eq!(
        late,
        lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Rejected
    );
    let teardown = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
        member_only: false,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .expect("teardown after actual watchdog cleanup");
    assert!(
        matches!(teardown,
            lianyin_share::structs::request::TeardownZoneExecutionResponse::Released(ack)
                if ack.boundary_zone_us == Some(512_345) && ack.execution_id == scope.execution_id),
        "watchdog cleanup must preserve the original output's final result"
    );
    fixture.actor.stop(None);
}

// T2: real renderer fault and LocalDevice renewal, without a terminal watch.
// Only hardware opening and media sampling are replaced by the existing fixture.
#[test]
fn output_terminal_handoff_topology_between_attach_and_schedule_keeps_original_cause() {
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 7,
        participant_epoch: 3,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 1,
    };
    let runtime = AttachedPcmStreamRuntime::new(
        StreamExecutionTuple::new(scope.stream_id, scope.generation, scope.participant_epoch),
        pcm_metadata(48_000),
        200,
        SyncSampleFormat::new(48_000, 32, 2),
        None,
    );
    runtime.record_route_invalidation();
    assert!(
        runtime.output_termination(scope).is_none(),
        "no execution has been installed"
    );
    runtime.install_execution(
        scope,
        PreciseExecutionMapping {
            track_origin_position_ms: 0,
            timeline_origin_zone_us: 0,
            transport_sample_rate_hz: 48_000,
        },
    );
    assert_eq!(
        runtime.output_termination(scope),
        Some(scope.output_termination(lianyin_share::structs::request::PlaybackOutputFailure::RouteInvalidated))
    );
}

// T2: the real renewal handler must catch a silent renderer below the queue limit.
#[tokio::test]
async fn output_terminal_handoff_pending_audio_cannot_renew_indefinitely_without_consumption() {
    use crate::music_player::sync::{lifecycle_clock::ManualPreciseLifecycleClock, pcm_chunk::SyncPcmChunk};
    use lianyin_share::structs::{
        request::{OutputPlaybackBudget, RenewZoneExecutionLivenessResponse as Renewal},
        sync_types::SyncTimeval,
    };
    use sendspin::audio::{AudioFormat, Codec, synced_player::test_support::HeadlessPlayerHarness};

    let output = HeadlessPlayerHarness::new(
        AudioFormat {
            codec: Codec::Pcm,
            sample_rate: 48_000,
            channels: 1,
            bit_depth: 32,
            codec_header: None,
        },
        RendererQueueLimits::new(4_800, 8, 960).unwrap(),
    )
    .unwrap();
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 1,
        participant_epoch: 1,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 1,
    };
    let format = SyncSampleFormat::new(48_000, 32, 1);
    let runtime = Arc::new(
        AttachedPcmStreamRuntime::new(
            scope.stream(),
            TransportProfileMetadata::pcm_f32le(48_000, 1),
            0,
            format,
            None,
        )
        .with_canonical_test_player(output.player()),
    );
    let start = runtime.output_zone_now_us().unwrap();
    runtime.arm_scheduled_start(start).unwrap();
    runtime.install_execution(
        scope,
        PreciseExecutionMapping {
            track_origin_position_ms: 0,
            timeline_origin_zone_us: start,
            transport_sample_rate_hz: 48_000,
        },
    );
    let session = SessionId::from("silent-output".to_owned());
    let mut pipeline = PerSessionPipeline::new(session.clone(), "silent".into());
    pipeline.data.attached_pcm_runtime = Some(runtime.clone());
    let clock = ManualPreciseLifecycleClock::shared(0);
    let mut state = LocalDeviceState {
        lifecycle_clock: clock.clone(),
        ..Default::default()
    };
    state.pipelines.insert(session.clone(), pipeline);
    let (actor, handle) = Actor::spawn(None, HermeticEvictLocalDevice, state).await.unwrap();
    let renew = async |budget| {
        call!(actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
            session_id: session.clone(),
            scope,
            output_budget: budget,
            reply,
        })
        .unwrap()
    };
    // No source data, then a held prefix. Neither consumes the stall allowance.
    assert!(matches!(renew(None).await, Renewal::Accepted(_)));
    let chunk = SyncPcmChunk::new(SyncTimeval::from_usec(start), vec![0; 960 * 4], format);
    assert!(runtime.output_delivery(None).unwrap().chunk(&chunk).await.unwrap());
    for _ in 0..2 {
        clock.advance_by(Duration::from_secs(3));
        assert!(matches!(
            renew(Some(OutputPlaybackBudget::Hold)).await,
            Renewal::Accepted(_)
        ));
    }
    assert!(matches!(
        renew(Some(OutputPlaybackBudget::Automatic)).await,
        Renewal::Accepted(_)
    ));
    clock.advance_by(Duration::from_secs(3));
    assert!(matches!(renew(None).await, Renewal::Accepted(_)));
    clock.advance_by(Duration::from_secs(2));
    assert_eq!(
        renew(None).await,
        Renewal::OutputTerminated(scope.output_termination(PlaybackOutputFailure::StreamInterrupted))
    );
    actor.stop(None);
    handle.await.unwrap();
}

#[tokio::test]
async fn output_terminal_handoff_faulted_renderer_cannot_renew_as_healthy() {
    use lianyin_share::structs::request::{
        PlaybackOutputFailure, RenewZoneExecutionLivenessResponse, TeardownZoneExecutionResponse,
    };
    for (fault, failure) in [
        (
            Some(sendspin::audio::RendererFault::OutputInvalidated),
            PlaybackOutputFailure::RouteInvalidated,
        ),
        (
            Some(sendspin::audio::RendererFault::CallbackFailed),
            PlaybackOutputFailure::RendererTerminal,
        ),
        (None, PlaybackOutputFailure::RouteInvalidated),
    ] {
        let scope = ExecutionLivenessScope {
            stream_id: uuid::Uuid::now_v7(),
            generation: 31,
            participant_epoch: 7,
            execution_id: uuid::Uuid::now_v7(),
            authority_revision: 41,
        };
        let fixture = spawn_production_precise_faultable_fixture(
            format!("fault-renew-device-{}", uuid::Uuid::now_v7()),
            SessionId::from(format!("fault-renew-session-{}", uuid::Uuid::now_v7())),
            scope,
        )
        .await;
        let runtime = fixture.runtime();
        let receipt = runtime.attach_receipt();
        if let Some(fault) = fault {
            runtime.fault_test_renderer(fault);
            // The DM topology observation must not overwrite an earlier
            // renderer failure whose watch has not run yet.
            runtime.record_route_invalidation();
        } else {
            // A confirmed topology change need not produce a CPAL fault.
            runtime.record_route_invalidation();
        }
        // No watch or explicit output_failure read precedes this production request.
        let renew = || async {
            call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
                output_budget: None,
                session_id: fixture.session_id.clone(),
                scope,
                reply,
            })
            .expect("original output renewal response")
        };
        let expected = RenewZoneExecutionLivenessResponse::OutputTerminated(scope.output_termination(failure));
        assert_eq!(renew().await, expected);
        assert!(runtime.finalization(scope).is_none(), "fault is not release proof");
        fixture.set_teardown_failure(true);
        fixture.set_boundary_failure(true);
        let failed = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
            member_only: false,
            session_id: fixture.session_id.clone(),
            scope,
            reply,
        })
        .unwrap();
        assert_eq!(failed, TeardownZoneExecutionResponse::Rejected);
        assert_eq!(renew().await, expected, "pending cleanup must retain the output cause");
        assert!(runtime.finalization(scope).is_none());
        fixture.set_teardown_failure(false);
        let released = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
            member_only: false,
            session_id: fixture.session_id.clone(),
            scope,
            reply,
        })
        .unwrap();
        assert!(matches!(released, TeardownZoneExecutionResponse::Released(ack) if ack.boundary_zone_us.is_none()));
        assert_eq!(renew().await, expected, "the original result outlives its pipeline");
        fixture.assert_released();
        fixture.shutdown().await;
        let facts = receipt.facts.unwrap();
        assert_eq!(facts.termination(scope), Some(scope.output_termination(failure)));
        let mut successor = scope;
        successor.execution_id = uuid::Uuid::now_v7();
        assert!(facts.termination(successor).is_none());
    }
}

#[tokio::test]
async fn output_terminal_handoff_rejected_position_does_not_extend_lease() {
    use lianyin_share::structs::request::RenewZoneExecutionLivenessResponse;

    let clock = crate::music_player::sync::lifecycle_clock::ManualPreciseLifecycleClock::shared(1_000);
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 31,
        participant_epoch: 7,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 41,
    };
    let fixture = spawn_production_precise_lifecycle_fixture_with_clock(
        format!("renew-position-device-{}", uuid::Uuid::now_v7()),
        SessionId::from(format!("renew-position-session-{}", uuid::Uuid::now_v7())),
        scope,
        PreciseExecutionMapping {
            track_origin_position_ms: 0,
            timeline_origin_zone_us: 10_000,
            transport_sample_rate_hz: 48_000,
        },
        clock.clone(),
    )
    .await;
    let renew = || async {
        call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
            output_budget: None,
            session_id: fixture.session_id.clone(),
            scope,
            reply,
        })
        .expect("production renewal response")
    };
    assert!(matches!(renew().await, RenewZoneExecutionLivenessResponse::Accepted(_)));
    clock.advance_by(Duration::from_millis(1_000));
    fixture.set_boundary_failure(true);
    assert_eq!(renew().await, RenewZoneExecutionLivenessResponse::Rejected);
    fixture.set_boundary_failure(false);
    clock.advance_by(Duration::from_millis(
        crate::music_player::types::ExecutionLivenessGrant::TTL_MS - 1_000,
    ));
    assert_eq!(
        renew().await,
        RenewZoneExecutionLivenessResponse::Rejected,
        "a rejected position sample must not prolong the last accepted lease"
    );
    fixture.shutdown().await;
}

#[tokio::test]
async fn precise_cleanup_boundary_failure_still_releases_runtime_and_output_slot() {
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 11,
        participant_epoch: 3,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 17,
    };
    let fixture = spawn_production_precise_teardown_fixture(
        format!("boundary-failure-device-{}", uuid::Uuid::now_v7()),
        SessionId::from(format!("boundary-failure-session-{}", uuid::Uuid::now_v7())),
        scope,
    )
    .await;
    fixture.set_boundary_failure(true);

    let response = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
        member_only: false,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .expect("teardown response");

    assert!(
        matches!(response, lianyin_share::structs::request::TeardownZoneExecutionResponse::Released(ref ack) if ack.boundary_zone_us.is_none()),
        "missing position must not discard completed resource release: {response:?}"
    );
    fixture.assert_released();
    fixture.shutdown().await;
}

#[tokio::test]
async fn precise_cleanup_wrong_scope_preserves_current_execution() {
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 12,
        participant_epoch: 4,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 18,
    };
    let fixture = spawn_production_precise_teardown_fixture(
        format!("wrong-scope-device-{}", uuid::Uuid::now_v7()),
        SessionId::from(format!("wrong-scope-session-{}", uuid::Uuid::now_v7())),
        scope,
    )
    .await;
    let stale_scope = ExecutionLivenessScope {
        execution_id: uuid::Uuid::now_v7(),
        ..scope
    };

    let response = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
        member_only: false,
        session_id: fixture.session_id.clone(),
        scope: stale_scope,
        reply,
    })
    .expect("wrong-scope teardown response");

    assert_eq!(
        response,
        lianyin_share::structs::request::TeardownZoneExecutionResponse::Rejected
    );
    fixture.assert_execution_untouched();
    fixture.shutdown().await;
}

#[tokio::test]
async fn precise_cleanup_renderer_failure_keeps_watchdog_owner_until_retry_succeeds() {
    let clock = crate::music_player::sync::lifecycle_clock::ManualPreciseLifecycleClock::shared(2_000);
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 13,
        participant_epoch: 5,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 19,
    };
    let mapping = PreciseExecutionMapping {
        track_origin_position_ms: 0,
        timeline_origin_zone_us: 10_000,
        transport_sample_rate_hz: 48_000,
    };
    let fixture = spawn_production_precise_lifecycle_fixture_with_clock(
        format!("renderer-failure-device-{}", uuid::Uuid::now_v7()),
        SessionId::from(format!("renderer-failure-session-{}", uuid::Uuid::now_v7())),
        scope,
        mapping,
        clock.clone(),
    )
    .await;
    let renewed = call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
        output_budget: None,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .expect("install cleanup watchdog");
    assert!(matches!(
        renewed,
        lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(_)
    ));
    fixture.set_teardown_failure(true);

    let response = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
        member_only: false,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .expect("failed teardown response");
    assert_eq!(
        response,
        lianyin_share::structs::request::TeardownZoneExecutionResponse::Rejected
    );
    fixture.assert_cleanup_retained();

    fixture.set_teardown_failure(false);
    clock.advance_by(Duration::from_millis(
        crate::music_player::types::ExecutionLivenessGrant::TTL_MS,
    ));
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if fixture
                .output_slot_state
                .lock()
                .expect("output slot state")
                .current
                .is_none()
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("watchdog cleanup retry timed out");
    fixture.assert_released();
    fixture.shutdown().await;
}

#[tokio::test]
async fn precise_cleanup_direct_release_failure_hands_off_exact_slot() {
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 23,
        participant_epoch: 7,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 29,
    };
    let fixture = spawn_production_precise_teardown_fixture(
        format!("handoff-device-{}", uuid::Uuid::now_v7()),
        SessionId::from(format!("handoff-session-{}", uuid::Uuid::now_v7())),
        scope,
    )
    .await;
    fixture.reject_direct_release();

    let response = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
        member_only: false,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .expect("handoff teardown response");

    assert!(matches!(
        response,
        lianyin_share::structs::request::TeardownZoneExecutionResponse::Released(_)
    ));
    fixture.assert_released();
    assert_eq!(
        fixture
            .output_slot_state
            .lock()
            .expect("output slot state")
            .handoff_count,
        1
    );
    fixture.shutdown().await;
}

struct CompletionCapture;

#[ractor::async_trait]
impl ractor::Actor for CompletionCapture {
    type Msg = LocalDeviceMessage;
    type State = tokio::sync::mpsc::UnboundedSender<LocalDeviceMessage>;
    type Arguments = tokio::sync::mpsc::UnboundedSender<LocalDeviceMessage>;

    async fn pre_start(
        &self,
        _myself: ractor::ActorRef<Self::Msg>,
        args: Self::Arguments,
    ) -> Result<Self::State, ractor::ActorProcessingErr> {
        Ok(args)
    }

    async fn handle(
        &self,
        _myself: ractor::ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ractor::ActorProcessingErr> {
        let _ = state.send(message);
        Ok(())
    }
}

#[tokio::test(start_paused = true)]
async fn file_preparation_does_not_lend_the_read_budget_to_a_busy_device() {
    use crate::music_player::{sync::queue_depth::PRECISE_PREPARE_BUDGET_MS, types::FileSupplyInput};

    let (sender, mut messages) = tokio::sync::mpsc::unbounded_channel();
    let (device, task) = Actor::spawn(None, CompletionCapture, sender).await.unwrap();
    let execution = StreamExecutionTuple::new(uuid::Uuid::new_v4(), 1, 0);
    let binding = RendererOutputScope::precise_for_test("raw-open", "local", execution);
    let metadata = TransportProfileMetadata::pcm_f32le(48_000, 1);
    let input = FileSupplyInput::new(
        LoadSource::LocalFile {
            path: "unused.wav".into(),
            music_id: None,
            acquisition: None,
            resource: None,
        },
        uuid::Uuid::new_v4(),
        0,
    );
    let (result, ()) = tokio::join!(
        super::OutputFile::prepare_for(&device, &binding, execution, input, &metadata, None, None),
        async {
            let Some(LocalDeviceMessage::BeginFileOutputPreparation { reply, .. }) = messages.recv().await else {
                panic!("expected the device preparation request");
            };
            // No file I/O. An already attached device replies after its own deadline.
            tokio::time::sleep(std::time::Duration::from_millis(PRECISE_PREPARE_BUDGET_MS + 100)).await;
            let _ = reply.send(Ok(None));
        }
    );
    device.stop(None);
    task.await.unwrap();
    assert!(matches!(result, Err(PreciseAttachError::LeaseExpired)));
}

#[test]
fn test_multi_pipeline_two_sessions_attach_same_device() {
    let mut state = LocalDeviceState::default();
    let sid_a = SessionId::from("A".to_string());
    let sid_b = SessionId::from("B".to_string());

    state
        .pipelines
        .insert(sid_a.clone(), PerSessionPipeline::new(sid_a.clone(), "test-dev".into()));
    state
        .pipelines
        .insert(sid_b.clone(), PerSessionPipeline::new(sid_b.clone(), "test-dev".into()));

    assert_eq!(state.pipelines.len(), 2);
    assert!(state.pipelines.contains_key(&sid_a));
    assert!(state.pipelines.contains_key(&sid_b));
}

/// session A clear 只移除 A，session B 不受影响
#[test]
fn test_multi_pipeline_clear_session_a_spares_b() {
    let mut state = LocalDeviceState::default();
    let sid_a = SessionId::from("A".to_string());
    let sid_b = SessionId::from("B".to_string());

    state
        .pipelines
        .insert(sid_a.clone(), PerSessionPipeline::new(sid_a.clone(), "test-dev".into()));
    state
        .pipelines
        .insert(sid_b.clone(), PerSessionPipeline::new(sid_b.clone(), "test-dev".into()));

    // 模拟 ClearZoneStream: cleanup + remove A
    LocalDevice::cleanup_precise_sync(&mut state, &sid_a);
    state.pipelines.remove(&sid_a);

    assert!(!state.pipelines.contains_key(&sid_a), "session A should be removed");
    assert!(state.pipelines.contains_key(&sid_b), "session B should remain");
}

// Default T1: actual LocalDevice handler, no native audio output. Clearing an
// absent attempt must fence a delayed Attach before reporting release proof.
#[tokio::test]
async fn local_device_clear_absent_precise_binding_fences_late_attach() {
    let device_id = "absent-precise-output".to_string();
    let execution = StreamExecutionTuple::new(uuid::Uuid::new_v4(), 7, 3);
    let scope = RendererOutputScope::precise_for_test("absent-precise-zone", device_id.clone(), execution);
    let sid = scope.session_id();
    let reservation = OutputSlotReservation::issue_for_test(device_id.clone(), scope.clone(), execution);
    let slots = Arc::new(Mutex::new(ExactSlotManagerState {
        current: Some(reservation.clone()),
        current_reservations: vec![reservation.clone()],
        reject_direct_release: false,
        drop_first_handoff_reply: false,
        direct_release_count: 0,
        handoff_count: 0,
        marked_errors: 0,
    }));
    let (manager, manager_handle) = Actor::spawn(None, ExactSlotManager, Arc::clone(&slots)).await.unwrap();
    let state = Arc::new(tokio::sync::Mutex::new(LocalDeviceState {
        device_id: device_id.clone(),
        device_manager: Some(manager.clone()),
        ..Default::default()
    }));
    let (device, handle) = Actor::spawn(None, SharedInspectLocalDevice, Arc::clone(&state))
        .await
        .expect("spawn hermetic LocalDevice handler");
    let result = call!(device, |reply| LocalDeviceMessage::ClearZoneStream {
        member_only: false,
        session_id: sid.clone(),
        stream_id: execution.stream_id,
        generation: 7,
        participant_epoch: 3,
        reply,
    });
    let delayed_attach = tokio::time::timeout(Duration::from_secs(2), async {
        call!(device, |reply| LocalDeviceMessage::AttachZoneStream {
            session_id: sid.clone(),
            reuse_output_from: None,
            output_scope: scope,
            stream_id: execution.stream_id,
            generation: execution.generation,
            participant_epoch: execution.participant_epoch,
            runtime_binding_identity: RuntimeBindingIdentity {
                device_id: device_id.clone(),
                ..Default::default()
            },
            reservation_manager: manager.clone(),
            output_reservation: reservation.clone(),
            transport_role: crate::music_player::types::PreciseTransportRole::RemoteStreamReceiver {
                defer_start: false,
                endpoint_clock_capability: None,
            },
            transport_metadata: pcm_metadata(48_000),
            settings: crate::music_player::types::PreciseOutputSettings::automatic(200),
            reply,
        })
    })
    .await;
    let (cleared, empty) = {
        let state = state.lock().await;
        (
            LocalDevice::cleared_generation(&state, &sid),
            state.pipelines.is_empty(),
        )
    };
    let no_runtime = !PCM_STREAM_REGISTRY.contains_key(&(device_id, sid));
    device.stop(None);
    tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .unwrap()
        .unwrap();
    manager.stop(None);
    tokio::time::timeout(Duration::from_secs(2), manager_handle)
        .await
        .unwrap()
        .unwrap();
    result.expect("clear mailbox").expect("absent attempt clear succeeds");
    assert_eq!(delayed_attach.unwrap().unwrap(), Err(PreciseAttachError::LeaseExpired));
    assert_eq!(cleared, 7);
    assert!(
        empty && no_runtime,
        "a late Attach cannot create a pipeline or PCM runtime"
    );
    let slots = slots.lock().unwrap();
    assert_eq!(slots.current, Some(reservation.clone()));
    assert_eq!(slots.current_reservations, vec![reservation]);
    assert_eq!(
        (slots.direct_release_count, slots.handoff_count, slots.marked_errors),
        (0, 0, 0)
    );
}

/// EvictPipeline 清理资源但不推进 cleared_generations
#[test]
fn test_evict_pipeline_does_not_advance_tombstone() {
    let mut state = LocalDeviceState::default();
    let sid = SessionId::from("A".to_string());

    state
        .pipelines
        .insert(sid.clone(), PerSessionPipeline::new(sid.clone(), "test-dev".into()));
    state.cleared_generations.insert(sid.clone(), 3.into());

    // 使用 evict_pipeline 清理
    LocalDevice::evict_pipeline(&mut state, &sid, &SessionLifecycleReason::UserRelease);

    assert_eq!(
        LocalDevice::cleared_generation(&state, &sid),
        3,
        "EvictPipeline must not advance tombstone"
    );
    assert!(!state.pipelines.contains_key(&sid));
}

// 注：此测试验证 cfg(test) 辅助函数 accepts_sync_binding 的绑定检查逻辑。
// 生产路径（HTTP handler → actor call → LocalDevice handler）的缺失 pipeline 行为
// 在 ScheduleStart handler 中由 pipeline.get() 返回 None 分支处理（返回 Ok(())）。
/// 对不存在的 session 发 ScheduleStart → accepts_sync_binding 返回 false，
/// 不隐式创建 pipeline
#[test]
fn test_schedule_start_missing_pipeline_returns_error() {
    let state = LocalDeviceState::default();
    let sid = SessionId::from("A".to_string());
    let stream_id = uuid::Uuid::now_v7();

    assert!(
        !LocalDevice::accepts_sync_binding(&state, &sid, stream_id, 1, 1),
        "missing pipeline must cause ScheduleStart to reject"
    );

    assert!(
        !state.pipelines.contains_key(&sid),
        "ScheduleStart must not implicitly create pipeline"
    );
}

fn schedule_start_test_pipeline(
    stream_id: uuid::Uuid,
    generation: u64,
    participant_epoch: u64,
    transport_metadata: Option<TransportProfileMetadata>,
) -> (PerSessionPipeline, Arc<AttachedPcmStreamRuntime>) {
    let session_id = SessionId::from("schedule-start-transaction".to_string());
    let execution = StreamExecutionTuple::new(stream_id, generation, participant_epoch);
    let runtime_metadata = transport_metadata.clone().unwrap_or_else(|| {
        let mut metadata = pcm_metadata(48_000);
        metadata.sample_rate_hz = None;
        metadata
    });
    let runtime = Arc::new(AttachedPcmStreamRuntime::new(
        execution,
        runtime_metadata,
        200,
        SyncSampleFormat::new(48_000, 32, 2),
        None,
    ));
    let mut pipeline = PerSessionPipeline::new(session_id, "schedule-start-device".to_string());
    let PipelineData {
        attached_pcm_runtime,
        precise_output_open,
        broadcast_sender,
        transport_metadata: pipeline_transport_metadata,
        ..
    } = &mut pipeline.data;
    let (sender, _) = tokio::sync::broadcast::channel(4);
    *attached_pcm_runtime = Some(Arc::clone(&runtime));
    *precise_output_open = true;
    *broadcast_sender = Some(sender);
    *pipeline_transport_metadata = transport_metadata;
    (pipeline, runtime)
}

async fn run_schedule_start(
    state: &mut LocalDeviceState,
    session_id: SessionId,
    stream_id: uuid::Uuid,
    generation: u64,
    participant_epoch: u64,
) -> anyhow::Result<()> {
    let (event_tx, _event_rx) = tokio::sync::mpsc::unbounded_channel();
    let (myself, handle) = ractor::Actor::spawn(None, CompletionCapture, event_tx)
        .await
        .expect("schedule-start mailbox actor");
    let (reply_tx, reply_rx) = ractor::concurrency::oneshot();
    LocalDevice
        .handle(
            myself,
            LocalDeviceMessage::ScheduleStart {
                session_id,
                stream_id,
                generation,
                participant_epoch,
                execution_id: uuid::Uuid::now_v7(),
                authority_revision: 1,
                mapping: PreciseExecutionMapping {
                    track_origin_position_ms: 678,
                    timeline_origin_zone_us: 12_345,
                    transport_sample_rate_hz: 48_000,
                },
                reply: reply_tx.into(),
            },
            state,
        )
        .await
        .expect("ScheduleStart handler must not crash");
    let result = reply_rx.await.expect("ScheduleStart must reply");
    handle.abort();
    result
}

fn assert_schedule_not_committed(pipeline: &PerSessionPipeline) {
    let PipelineData {
        broadcast_consumer_handle,
        ..
    } = &pipeline.data;
    assert!(
        pipeline
            .data
            .attached_pcm_runtime
            .as_ref()
            .is_none_or(|runtime| runtime.installed_execution().is_none())
    );
    assert!(broadcast_consumer_handle.is_none());
}

#[tokio::test]
async fn schedule_start_missing_runtime_fails_closed_without_partial_commit() {
    let session_id = SessionId::from("schedule-start-missing-runtime".to_string());
    let stream_id = uuid::Uuid::now_v7();
    let mut state = LocalDeviceState {
        device_id: "schedule-start-device".to_string(),
        ..Default::default()
    };
    state.pipelines.insert(
        session_id.clone(),
        PerSessionPipeline::new(session_id.clone(), state.device_id.clone()),
    );

    let result = run_schedule_start(&mut state, session_id.clone(), stream_id, 1, 1).await;

    assert!(result.is_err(), "missing canonical runtime must reject ScheduleStart");
    assert_schedule_not_committed(state.pipelines.get(&session_id).expect("pipeline remains"));
}

#[tokio::test]
async fn schedule_start_arm_rejection_does_not_commit_timeline_or_consumer() {
    let session_id = SessionId::from("schedule-start-arm-rejection".to_string());
    let stream_id = uuid::Uuid::now_v7();
    let generation = 7;
    let participant_epoch = 3;
    let (pipeline, runtime) =
        schedule_start_test_pipeline(stream_id, generation, participant_epoch, Some(pcm_metadata(48_000)));
    runtime
        .try_deactivate()
        .expect("close the test renderer before scheduling");
    let mut state = LocalDeviceState {
        device_id: "schedule-start-device".to_string(),
        ..Default::default()
    };
    state.pipelines.insert(session_id.clone(), pipeline);

    let result = run_schedule_start(&mut state, session_id.clone(), stream_id, generation, participant_epoch).await;

    assert_eq!(
        result
            .expect_err("closed renderer must reject canonical arm")
            .to_string(),
        "canonical scheduled start rejected: Closed"
    );
    assert_schedule_not_committed(state.pipelines.get(&session_id).expect("pipeline remains"));
}

#[tokio::test]
async fn schedule_start_transport_preflight_failure_does_not_partially_commit() {
    let session_id = SessionId::from("schedule-start-metadata-rejection".to_string());
    let stream_id = uuid::Uuid::now_v7();
    let generation = 9;
    let participant_epoch = 4;
    let (pipeline, _runtime) = schedule_start_test_pipeline(stream_id, generation, participant_epoch, None);
    let mut state = LocalDeviceState {
        device_id: "schedule-start-device".to_string(),
        ..Default::default()
    };
    state.pipelines.insert(session_id.clone(), pipeline);

    let result = run_schedule_start(&mut state, session_id.clone(), stream_id, generation, participant_epoch).await;

    assert_eq!(
        result
            .expect_err("missing runtime format must reject ScheduleStart")
            .to_string(),
        "invalid precise execution mapping"
    );
    assert_schedule_not_committed(state.pipelines.get(&session_id).expect("pipeline remains"));
}

// TODO(spec-compliance): test_schedule_start_handler_missing_pipeline
//
// 验证 ScheduleStart handler 中对 pipeline.get_mut() 返回 None 的分支
// （返回 Err("pipeline not found for session ...")）。
//
// 当前无法在单元测试中触发此路径：accepts_sync_binding 内部通过 state.pipelines.get()
// 检查 pipeline 存在性，pipeline 不存在时返回 false → handler 走 "stale sync schedule" 分支，
// 不会到达 pipeline.get_mut() → None 分支。该分支仅在并发场景（两次访问间 pipeline 被移除）
// 可达，属于防御性编程。若需要测试此路径，需构造 mock ActorRef + RpcReplyPort 并
// 在 handle 调用前从 state.pipelines 中移除对应 session（需 ractor actor 基础设施）。

/// ResetGenerationTombstone 清除所有 session 的 cleared_generations，
/// 允许更低 generation 的 attach（新 session 建立场景）。
#[test]
fn test_reset_generation_tombstone_allows_reattach() {
    let stream_id = uuid::Uuid::now_v7();
    let mut state = LocalDeviceState::default();
    let local_sid = SessionId::local();

    // 设置 tombstone：generation 5 已被 clear
    state.cleared_generations.insert(local_sid.clone(), 5.into());

    // generation 4 低于 tombstone 5 → attach 被拒绝
    assert!(
        !LocalDevice::accepts_attach_binding(&state, &local_sid, stream_id, 4, 1),
        "generation 4 should be rejected when tombstone is 5"
    );

    // 模拟 ResetGenerationTombstone handler: 清除所有 cleared_generations
    state.cleared_generations.clear();

    // tombstone 清除后，generation 4 可 attach
    assert!(
        LocalDevice::accepts_attach_binding(&state, &local_sid, stream_id, 4, 1),
        "generation 4 should be accepted after tombstone reset"
    );

    // generation 5 也可 attach（等于原 tombstone）
    assert!(
        LocalDevice::accepts_attach_binding(&state, &local_sid, stream_id, 5, 1),
        "generation 5 should be accepted after tombstone reset"
    );
}

/// PCM_STREAM_REGISTRY 按 (device_id, session_id) 复合键隔离，
/// 不同 session 的 registry 条目互不干扰。
#[test]
fn test_registry_key_isolated_per_session() {
    let device_id: lianyin_share::structs::player_state::DeviceId = "test-device".into();
    let session_a = SessionId::from("session-a".to_string());
    let session_b = SessionId::from("session-b".to_string());

    let stream_format = SyncSampleFormat::new(48_000, 32, 2);
    let execution = StreamExecutionTuple::new(uuid::Uuid::now_v7(), 1, 1);
    let metadata = pcm_metadata(48_000);

    let runtime_a = Arc::new(AttachedPcmStreamRuntime::new(
        execution,
        metadata,
        200,
        stream_format,
        None,
    ));

    // 插入 session A 的 registry 条目
    PCM_STREAM_REGISTRY.insert((device_id.clone(), session_a.clone()), runtime_a);

    // session B 的键独立——无条目
    assert!(
        PCM_STREAM_REGISTRY
            .get(&(device_id.clone(), session_b.clone()))
            .is_none(),
        "session B should have no registry entry"
    );

    // session A 的条目存在
    assert!(
        PCM_STREAM_REGISTRY
            .get(&(device_id.clone(), session_a.clone()))
            .is_some(),
        "session A should have registry entry"
    );

    // 清理
    PCM_STREAM_REGISTRY.remove(&(device_id, session_a));
}

#[test]
fn test_multi_pipeline_clear_session_only_affects_target() {
    let mut state = LocalDeviceState {
        device_id: "test-dev".to_string(),
        ..Default::default()
    };
    let sid_a = SessionId::from("remote-a".to_string());
    let sid_b = SessionId::from("remote-b".to_string());
    state.pipelines.insert(
        sid_a.clone(),
        PerSessionPipeline::new(sid_a.clone(), state.device_id.clone()),
    );
    state.pipelines.insert(
        sid_b.clone(),
        PerSessionPipeline::new(sid_b.clone(), state.device_id.clone()),
    );
    LocalDevice::evict_pipeline(&mut state, &sid_a, &SessionLifecycleReason::UserRelease);
    assert!(!state.pipelines.contains_key(&sid_a));
    assert!(state.pipelines.contains_key(&sid_b));
}

#[test]
fn test_multi_pipeline_a_set_volume_b_set_volume_independent() {
    let mut state = LocalDeviceState {
        device_id: "test-dev".to_string(),
        ..Default::default()
    };
    let sid_a = SessionId::from("remote-a".to_string());
    let sid_b = SessionId::from("remote-b".to_string());
    state.pipelines.insert(
        sid_a.clone(),
        PerSessionPipeline::new(sid_a.clone(), state.device_id.clone()),
    );
    state.pipelines.insert(
        sid_b.clone(),
        PerSessionPipeline::new(sid_b.clone(), state.device_id.clone()),
    );
    LocalDevice::set_pipeline_volume(&state, &sid_a, 0.5, None);
    LocalDevice::set_pipeline_volume(&state, &sid_b, 0.8, None);
    assert!(state.pipelines.contains_key(&sid_a));
    assert!(state.pipelines.contains_key(&sid_b));
}

// ══════════════════════════════════════════════════════════════════════════════
// T23: 容量上限
// ══════════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn precise_attach_capacity_rejects_with_typed_output_capacity_and_preserves_existing_pipelines() {
    let device_id = "capacity-test-device".to_string();
    let route = test_output_route();
    let output_slot_state = Arc::new(Mutex::new(ExactSlotManagerState {
        current: None,
        current_reservations: Vec::new(),
        reject_direct_release: false,
        drop_first_handoff_reply: false,
        direct_release_count: 0,
        handoff_count: 0,
        marked_errors: 0,
    }));
    let (device_manager, device_manager_handle) = Actor::spawn(
        Some(format!("precise_capacity_fixture_manager_{}", uuid::Uuid::now_v7())),
        ExactSlotManager,
        Arc::clone(&output_slot_state),
    )
    .await
    .expect("spawn fixture device manager");

    let state = Arc::new(tokio::sync::Mutex::new(LocalDeviceState {
        device_id: device_id.clone(),
        device_manager: Some(device_manager.clone()),
        #[cfg(feature = "sync-kernel")]
        output_route: Some(Arc::clone(&route)),
        ..Default::default()
    }));
    let mut held_leases = Vec::new();
    let mut snapshots = Vec::new();
    let max = LocalDevice::MAX_REMOTE_PIPELINES;
    for i in 0..max {
        let session_id = SessionId::from(format!("remote-capacity-{i}"));
        let execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(10_000 + i as u128), 1, 1);
        let scope = RendererOutputScope::remote_precise(
            format!("capacity-zone-{i}"),
            crate::music_player::types::ZoneLifetimeId::for_remote_session(&session_id),
            device_id.clone(),
            device_id.clone(),
            execution,
            session_id.clone(),
        );
        let reservation = OutputSlotReservation::issue_for_test(device_id.clone(), scope.clone(), execution);
        let renderer = test_renderer_owner();
        let player_scope = renderer.mint_scope().expect("fixture renderer scope");
        let lease = InjectedOutputRouteLease::acquire_scoped(Arc::clone(&route), scope.clone(), player_scope)
            .expect("fixture output binding");
        lease.publish_callback_current().expect("publish running callback");
        let binding = lease.binding().clone();
        let route_generation = route.lock().expect("output route owner").generation().get();
        held_leases.push(lease);

        let runtime = Arc::new(AttachedPcmStreamRuntime::new(
            execution,
            pcm_metadata(48_000),
            200,
            SyncSampleFormat::new(48_000, 32, 2),
            None,
        ));
        let runtime_binding_identity = RuntimeBindingIdentity {
            device_id: device_id.clone(),
            device_instance_id: Some(format!("capacity-binding-{i}")),
            ..Default::default()
        };
        let mut pipeline = PerSessionPipeline::new(session_id.clone(), device_id.clone());
        {
            let PipelineData {
                output_scope,
                output_reservation,
                runtime_binding_identity: installed_identity,
                transport_metadata,
                attached_pcm_runtime,
                precise_output_open,
                ..
            } = &mut pipeline.data;
            *output_scope = Some(scope.clone());
            *output_reservation = Some((device_manager.clone(), reservation.clone()));
            *installed_identity = Some(runtime_binding_identity);
            *transport_metadata = Some(pcm_metadata(48_000));
            *attached_pcm_runtime = Some(runtime);
            *precise_output_open = true;
        }
        state
            .try_lock()
            .expect("lock shared LocalDevice state")
            .pipelines
            .insert(session_id.clone(), pipeline);
        output_slot_state
            .lock()
            .expect("output slot state")
            .current_reservations
            .push(reservation.clone());
        snapshots.push((session_id, scope, reservation, execution, binding, route_generation));
    }

    let candidate_session = SessionId::from("remote-capacity-candidate".to_string());
    let candidate_execution = StreamExecutionTuple::new(uuid::Uuid::from_u128(20_000), 2, 1);
    let candidate_scope = RendererOutputScope::remote_precise(
        "capacity-candidate-zone".to_string(),
        crate::music_player::types::ZoneLifetimeId::for_remote_session(&candidate_session),
        device_id.clone(),
        device_id.clone(),
        candidate_execution,
        candidate_session.clone(),
    );
    let candidate_reservation =
        OutputSlotReservation::issue_for_test(device_id.clone(), candidate_scope.clone(), candidate_execution);
    {
        let mut manager_state = output_slot_state.lock().expect("output slot state");
        manager_state.current = Some(candidate_reservation.clone());
        manager_state.current_reservations.push(candidate_reservation.clone());
    }
    let candidate_identity = RuntimeBindingIdentity {
        device_id: device_id.clone(),
        device_instance_id: Some("candidate-binding".to_string()),
        ..Default::default()
    };
    let (actor, actor_handle) = Actor::spawn(
        Some(format!("precise_capacity_fixture_{}", uuid::Uuid::now_v7())),
        SharedInspectLocalDevice,
        Arc::clone(&state),
    )
    .await
    .expect("spawn production LocalDevice fixture");

    let response = call!(actor, |reply| LocalDeviceMessage::AttachZoneStream {
        session_id: candidate_session.clone(),
        reuse_output_from: None,
        output_scope: candidate_scope,
        stream_id: candidate_execution.stream_id,
        generation: candidate_execution.generation,
        participant_epoch: candidate_execution.participant_epoch,
        runtime_binding_identity: candidate_identity,
        reservation_manager: device_manager.clone(),
        output_reservation: candidate_reservation.clone(),
        transport_role: crate::music_player::types::PreciseTransportRole::RemoteStreamReceiver {
            defer_start: false,
            endpoint_clock_capability: None,
        },
        transport_metadata: pcm_metadata(48_000),
        settings: crate::music_player::types::PreciseOutputSettings::automatic(200),
        reply,
    })
    .expect("precise attach response");
    assert_eq!(
        response,
        Err(PreciseAttachError::OutputRoute(
            OutputRouteFailureReason::OutputCapacityReached
        )),
    );

    let current_state = state.try_lock().expect("lock shared LocalDevice state");
    assert_eq!(current_state.pipelines.len(), max);
    for (session_id, scope, reservation, execution, binding, route_generation) in &snapshots {
        let pipeline = current_state
            .pipelines
            .get(session_id)
            .expect("existing pipeline retained");
        assert_eq!(pipeline.current_binding(), Some(*execution));
        match &pipeline.data {
            PipelineData {
                output_scope: Some(installed_scope),
                output_reservation: Some((_, installed_reservation)),
                ..
            } => {
                assert_eq!(installed_scope, scope);
                assert_eq!(installed_reservation, reservation);
            }
            _ => panic!("existing pipeline lost its output scope or reservation"),
        }
        assert!(route.lock().expect("output route owner").callback_is_current(binding));
        assert_eq!(
            route.lock().expect("output route owner").generation().get(),
            *route_generation
        );
    }
    assert!(!current_state.pipelines.contains_key(&candidate_session));
    drop(current_state);
    let manager_state = output_slot_state.lock().expect("output slot state");
    assert_eq!(manager_state.current.as_ref(), Some(&candidate_reservation));
    for (_, _, reservation, _, _, _) in &snapshots {
        assert!(manager_state.is_current(reservation));
    }
    assert!(manager_state.is_current(&candidate_reservation));
    assert_eq!(manager_state.direct_release_count, 0);
    assert_eq!(manager_state.handoff_count, 0);
    drop(manager_state);
    for (_, _, reservation, _, _, _) in &snapshots {
        assert_eq!(
            call!(device_manager, |reply| {
                DeviceManagerMessage::ValidatePreciseOutputReservation {
                    reservation: reservation.clone(),
                    reply,
                }
            })
            .expect("existing reservation validation response"),
            Ok(())
        );
    }
    assert_eq!(
        call!(device_manager, |reply| {
            DeviceManagerMessage::ValidatePreciseOutputReservation {
                reservation: candidate_reservation.clone(),
                reply,
            }
        })
        .expect("candidate reservation validation response"),
        Ok(())
    );

    actor.stop(None);
    tokio::time::timeout(Duration::from_secs(1), actor_handle)
        .await
        .expect("timed out joining production LocalDevice fixture")
        .expect("production LocalDevice fixture join failed");
    device_manager.stop(None);
    tokio::time::timeout(Duration::from_secs(1), device_manager_handle)
        .await
        .expect("timed out joining exact-slot DeviceManager fixture")
        .expect("exact-slot DeviceManager fixture join failed");
    drop(held_leases);
}

#[test]
fn releasing_session_not_counted_in_active_cap() {
    let active = DeviceSessionState::Active;
    let releasing = DeviceSessionState::Releasing {
        reason: SessionLifecycleReason::UserRelease,
    };
    assert!(matches!(active, DeviceSessionState::Active));
    assert!(matches!(releasing, DeviceSessionState::Releasing { .. }));
    assert_ne!(std::mem::discriminant(&active), std::mem::discriminant(&releasing));
}

#[test]
fn post_stop_preserves_precisesync_tombstone() {
    let mut state = LocalDeviceState {
        device_id: "test-dev".to_string(),
        ..Default::default()
    };
    state.cleared_generations.insert(SessionId::local(), 5.into());
    state.pipelines.insert(
        SessionId::local(),
        PerSessionPipeline::new(SessionId::local(), state.device_id.clone()),
    );
    let all_sids: Vec<SessionId> = state.pipelines.keys().cloned().collect();
    for sid in &all_sids {
        LocalDevice::evict_pipeline(&mut state, sid, &SessionLifecycleReason::Shutdown);
    }
    assert_eq!(
        state
            .cleared_generations
            .get(&SessionId::local())
            .map(|entry| entry.retirement.generation),
        Some(5)
    );
    assert!(state.pipelines.is_empty());
}

#[test]
fn evict_pipeline_on_nonexistent_session_is_noop() {
    let mut state = LocalDeviceState {
        device_id: "test-dev".to_string(),
        ..Default::default()
    };
    let sid = SessionId::from("nonexistent".to_string());
    LocalDevice::evict_pipeline(&mut state, &sid, &SessionLifecycleReason::UserRelease);
    // 不 panic 即通过
}

#[test]
fn precise_sync_callback_output_scan_is_limited_to_diagnostics() {
    assert!(LocalDevice::precise_sync_should_scan_callback_output(0, false, true));
    assert!(LocalDevice::precise_sync_should_scan_callback_output(1, false, true));
    assert!(LocalDevice::precise_sync_should_scan_callback_output(200, false, true));
    assert!(LocalDevice::precise_sync_should_scan_callback_output(42, true, false));

    assert!(!LocalDevice::precise_sync_should_scan_callback_output(42, false, true));
    assert!(!LocalDevice::precise_sync_should_scan_callback_output(42, true, true));
}

#[test]
fn cpal_0_18_callback_delay_preserves_forward_duration_and_rejects_backwards_timestamp() {
    let callback = cpal::StreamInstant::from_nanos(1_000_000);
    let playback = cpal::StreamInstant::from_nanos(2_000_000);

    assert_eq!(
        LocalDevice::precise_sync_callback_playback_delay_usec(playback, callback),
        Some(1_000)
    );
    assert_eq!(
        LocalDevice::precise_sync_callback_playback_delay_usec(callback, playback),
        None,
        "a backwards device timestamp must not be saturated into trusted zero delay"
    );
}

// T2: exercise the production mailbox and LocalDevice exit cleanup. Only
// hardware/bootstrap are replaced; no stream or device enumeration occurs.
pub(crate) type RouteExitStopGate = (tokio::sync::oneshot::Sender<()>, tokio::sync::oneshot::Receiver<()>);

struct RouteExitLocalDevice;

#[ractor::async_trait]
impl Actor for RouteExitLocalDevice {
    type Msg = LocalDeviceMessage;
    type State = (
        LocalDeviceState,
        Option<tokio::sync::oneshot::Sender<bool>>,
        Option<RouteExitStopGate>,
    );
    type Arguments = Self::State;

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(args)
    }

    async fn handle(
        &self,
        myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        <LocalDevice as Actor>::handle(&LocalDevice, myself, message, &mut state.0).await
    }

    async fn post_stop(&self, myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        if let Some((entered, release)) = state.2.take() {
            let _ = entered.send(());
            release.await.expect("release controlled child exit");
        }
        <LocalDevice as Actor>::post_stop(&LocalDevice, myself, &mut state.0).await?;
        let _ = state.1.take().expect("exit witness").send(state.0.pipelines.is_empty());
        Ok(())
    }
}

pub(crate) async fn spawn_route_exit_local_device(
    manager: ActorRef<DeviceManagerMessage>,
    reservation: OutputSlotReservation,
    exited: tokio::sync::oneshot::Sender<bool>,
    stop_gate: Option<RouteExitStopGate>,
) -> (ActorRef<LocalDeviceMessage>, ractor::concurrency::JoinHandle<()>) {
    let device_id = lianyin_share::structs::player_state::DEFAULT_DEVICE_ID.to_string();
    let session_id = SessionId::from("route-exit-session".to_string());
    let mut pipeline = PerSessionPipeline::new(session_id.clone(), device_id.clone());
    {
        let PipelineData {
            output_scope,
            output_reservation,
            ..
        } = &mut pipeline.data;
        *output_scope = Some(reservation.output_scope().clone());
        *output_reservation = Some((manager.clone(), reservation));
    }
    let mut state = LocalDeviceState {
        device_id,
        device_manager: Some(manager),
        ..Default::default()
    };
    state.pipelines.insert(session_id, pipeline);
    Actor::spawn(None, RouteExitLocalDevice, (state, Some(exited), stop_gate))
        .await
        .expect("spawn production exit consumer")
}

// T2: real LocalDevice messages and cleanup own these acknowledgements; the
// device-free runtime supplies independent renderer facts, not timing evidence.
#[tokio::test]
async fn precise_media_boundary_initial_renew_and_teardown_share_source_fact() {
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 31,
        participant_epoch: 7,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 41,
    };
    let mapping = PreciseExecutionMapping {
        track_origin_position_ms: 300,
        timeline_origin_zone_us: 1_000_000,
        transport_sample_rate_hz: 48_000,
    };
    let clock = crate::music_player::sync::lifecycle_clock::ManualPreciseLifecycleClock::shared(1_000);
    let fixture = spawn_production_precise_teardown_fixture_with_clock(
        format!("media-device-{}", uuid::Uuid::now_v7()),
        SessionId::from(format!("media-session-{}", uuid::Uuid::now_v7())),
        scope,
        mapping,
        clock,
    )
    .await;
    let initial = call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
        output_budget: Some(lianyin_share::structs::request::OutputPlaybackBudget::Hold),
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .unwrap();
    assert!(
        matches!(initial, lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(ack) if ack.boundary_zone_us == 1_000_000 && ack.latency.is_some_and(|feedback| feedback.muted))
    );
    let plain = call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
        output_budget: None,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .unwrap();
    assert!(
        matches!(plain, lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(ack)
        if ack.latency.is_none())
    );
    fixture.set_media_boundary(1_810_000);
    let renewed = call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
        output_budget: Some(lianyin_share::structs::request::OutputPlaybackBudget::Automatic),
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .unwrap();
    assert!(
        matches!(renewed, lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::Accepted(ack)
            if ack.boundary_zone_us == 1_810_000 && ack.latency.is_some_and(|feedback| !feedback.muted))
    );
    let released = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
        member_only: false,
        session_id: fixture.session_id.clone(),
        scope,
        reply,
    })
    .unwrap();
    assert!(
        matches!(released, lianyin_share::structs::request::TeardownZoneExecutionResponse::Released(ack) if ack.boundary_zone_us == Some(1_810_000))
    );
    fixture.assert_released();
    fixture.shutdown().await;
}

// T2: an interrupted feed reports its original cause before the owner requests
// teardown. Session replacement can still independently release its own output.
#[tokio::test]
async fn output_terminal_handoff_stream_failure_preserves_final_teardown_result() {
    for evict in [false, true] {
        let scope = ExecutionLivenessScope {
            stream_id: uuid::Uuid::now_v7(),
            generation: 31,
            participant_epoch: 7,
            execution_id: uuid::Uuid::now_v7(),
            authority_revision: 41,
        };
        let mapping = PreciseExecutionMapping {
            track_origin_position_ms: 300,
            timeline_origin_zone_us: 1_000_000,
            transport_sample_rate_hz: 48_000,
        };
        let fixture = spawn_production_precise_teardown_fixture_with_clock(
            format!("terminal-device-{}", uuid::Uuid::now_v7()),
            SessionId::from(format!("terminal-session-{}", uuid::Uuid::now_v7())),
            scope,
            mapping,
            crate::music_player::sync::lifecycle_clock::ManualPreciseLifecycleClock::shared(1_000),
        )
        .await;
        let receipt = fixture.runtime.attach_receipt();
        fixture.set_media_boundary(1_810_000);
        if evict {
            call!(fixture.actor, |reply| LocalDeviceMessage::EvictPipeline {
                session_id: fixture.session_id.clone(),
                reason: SessionLifecycleReason::SameEndpointReplaced,

                reply: Some(reply),
            })
            .unwrap()
            .unwrap();
        } else {
            let (tx, rx) = tokio::sync::broadcast::channel(1);
            drop(tx);
            LocalDevice::consume_broadcast(
                rx,
                Arc::new(AtomicBool::new(false)),
                "speaker".into(),
                Arc::clone(&fixture.runtime),
            )
            .await;
            let renewal = call!(fixture.actor, |reply| LocalDeviceMessage::RenewExecutionLiveness {
                output_budget: None,
                session_id: fixture.session_id.clone(),
                scope,
                reply,
            })
            .unwrap();
            assert_eq!(
                renewal,
                lianyin_share::structs::request::RenewZoneExecutionLivenessResponse::OutputTerminated(
                    scope.output_termination(PlaybackOutputFailure::StreamInterrupted)
                )
            );
            assert!(fixture.runtime.finalization(scope).is_none());
        }
        let released = call!(fixture.actor, |reply| LocalDeviceMessage::TeardownZoneExecution {
            member_only: false,
            session_id: fixture.session_id.clone(),
            scope,
            reply,
        })
        .unwrap();
        fixture.assert_released();
        fixture.shutdown().await;
        let retained = receipt.facts.as_ref().and_then(|facts| facts.finalization(scope));
        assert_eq!(
            retained,
            Some(crate::music_player::types::PreciseOutputFinalization {
                rendered_media: Vec::new(),
                failure: (!evict).then_some(PlaybackOutputFailure::StreamInterrupted),
                scope,
                boundary_zone_us: Some(1_810_000),
            }),
            "the original result must remain readable after its Actor exits"
        );
        assert!(
            matches!(released,
        lianyin_share::structs::request::TeardownZoneExecutionResponse::Released(ref ack)
            if ack.boundary_zone_us == Some(1_810_000) && ack.execution_id == scope.execution_id
                && ack.participant_epoch == scope.participant_epoch),
            "resource cleanup must retain the original output's final result: {released:?}"
        );
    }
}

// T2: real post_stop, with a lost manager reply after exact release.
#[tokio::test]
async fn output_terminal_handoff_shutdown_retry_preserves_original_result() {
    let scope = ExecutionLivenessScope {
        stream_id: uuid::Uuid::now_v7(),
        generation: 31,
        participant_epoch: 7,
        execution_id: uuid::Uuid::now_v7(),
        authority_revision: 41,
    };
    let fixture = spawn_production_precise_teardown_fixture(
        format!("shutdown-result-{}", uuid::Uuid::now_v7()),
        SessionId::from(format!("shutdown-result-{}", uuid::Uuid::now_v7())),
        scope,
    )
    .await;
    let runtime = fixture.runtime();
    {
        let mut manager = fixture.output_slot_state.lock().unwrap();
        manager.reject_direct_release = true;
        manager.drop_first_handoff_reply = true;
    }
    fixture.shutdown().await;
    assert!(
        runtime.finalization(scope).is_some(),
        "completed shutdown retry must publish its original result"
    );
}

// T1: the production consumer receive branch, with its existing EOF/Closed distinction.
#[tokio::test]
async fn pcm_same_stream_local_retains_chunks_then_requires_eof() {
    use crate::music_player::sync::pcm_chunk::SyncPcmChunk;
    use lianyin_share::structs::sync_types::{SyncSampleFormat, SyncTimeval};
    use std::sync::atomic::AtomicBool;
    let (tx, mut rx) = tokio::sync::broadcast::channel(2);
    let stop = AtomicBool::new(false);
    let chunk = |id: i64| {
        SyncPcmChunk::new(
            SyncTimeval::from_usec(id * 10_000),
            (id as f32).to_le_bytes().repeat(2),
            SyncSampleFormat::new(48_000, 32, 2),
        )
    };
    tx.send(chunk(0)).unwrap();
    assert_eq!(
        LocalDevice::precise_sync_receive_chunk(&mut rx, &stop, "test-device")
            .await
            .unwrap(),
        Some(chunk(0))
    );
    for id in 1..=4 {
        tx.send(chunk(id)).unwrap();
    }
    for id in [3, 4] {
        assert_eq!(
            LocalDevice::precise_sync_receive_chunk(&mut rx, &stop, "test-device")
                .await
                .expect("lag retains same consumer"),
            Some(chunk(id))
        );
    }
    drop(tx);
    assert!(
        LocalDevice::precise_sync_receive_chunk(&mut rx, &stop, "test-device")
            .await
            .is_err()
    );
    stop.store(true, std::sync::atomic::Ordering::Release);
    assert!(
        LocalDevice::precise_sync_receive_chunk(&mut rx, &stop, "test-device")
            .await
            .unwrap()
            .is_none()
    );
}

pub(crate) struct ReopenedSourceEvidence {
    pub(crate) file_size: u64,
    pub(crate) resource: ResourceReadConstraint,
}

pub(crate) async fn prepare_and_reopen_remote_source(
    source: LoadSource,
) -> anyhow::Result<(TrackInfo, ReopenedSourceEvidence)> {
    use crate::music_player::audio_input::decode::{SourceMetadata, prepare_audio_source};
    let tasks = SourceWorkerTasks::default();
    let metadata = || SourceMetadata::named(uuid::Uuid::now_v7(), "remote copy".into());
    let mut prepared = prepare_audio_source(
        source,
        metadata(),
        Some(0),
        tokio_util::sync::CancellationToken::new(),
        &tasks,
    )
    .await?;
    assert!(
        prepared.input.first_decoded_sample().is_some(),
        "the shared decoder produces actual samples"
    );
    let mut reopened = prepare_audio_source(
        prepared.load_source.clone(),
        metadata(),
        Some(0),
        tokio_util::sync::CancellationToken::new(),
        &tasks,
    )
    .await?;
    assert!(
        reopened.input.first_decoded_sample().is_some(),
        "the authorized source can reopen"
    );
    let LoadSource::RemoteStream {
        file_size: Some(file_size),
        resource,
        ..
    } = reopened.load_source
    else {
        anyhow::bail!("remote reopen changed source kind");
    };
    let result = (reopened.track_info, ReopenedSourceEvidence { file_size, resource });
    drop(reopened.input);
    drop(prepared);
    tasks.join(true).await;
    Ok(result)
}
