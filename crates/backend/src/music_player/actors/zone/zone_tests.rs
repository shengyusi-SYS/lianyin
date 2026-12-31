use std::sync::atomic::AtomicBool;
use std::{collections::HashMap, ffi::OsString, fs, path::Path, sync::Arc, time::Instant};

use ractor::{Actor, ActorProcessingErr, ActorRef};
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};
use uuid::Uuid;

use super::{Zone, ZoneState};
use crate::music_player::types::{
    DefaultDeviceProjectionSnapshot, DeviceEligibilityResult, DeviceLostReason, DeviceManagerMessage, DeviceUser,
    LoadSource, LocalDeviceMessage, PlaybackLoopMode, PlaybackOrderMode, PlaybackPosition, PlaybackState,
    RuntimeBindingIdentity, TrackInfo, ZoneLifetimeId, ZoneMessage, ZoneStartupAbortFence, ZoneStartupRestoreInput,
};
use crate::music_player::zone_audio_hub::ZoneAudioHub;
use lianyin_share::structs::{
    music::{Music, MusicMeta, MusicPrivate},
    music_list::MusicList,
    player_state::{DEFAULT_DEVICE_ID, ExcludedDeviceInfo, ExclusionReason, ZoneSyncState, ZoneTransportPreference},
    query::PlayCursor,
    sharing::MusicOrigin,
};

#[derive(Debug, PartialEq, Eq)]
enum DeviceManagerEvent {
    Unregister { device_id: String, zone_id: String },
}

struct ScopedTestEnvVar {
    key: &'static str,
    previous: Option<OsString>,
}

impl ScopedTestEnvVar {
    fn set_path(key: &'static str, value: &Path) -> Self {
        let previous = std::env::var_os(key);
        // SAFETY: project tests run through nextest, which gives this test its
        // own process. The current-thread Tokio test does not run another test
        // concurrently, and Drop restores the original process value.
        unsafe {
            std::env::set_var(key, value);
        }
        Self { key, previous }
    }
}

impl Drop for ScopedTestEnvVar {
    fn drop(&mut self) {
        // SAFETY: the same process-isolated nextest contract used by set_path
        // still holds while this guard restores the previous value.
        unsafe {
            match self.previous.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
    }
}

fn test_music_id(seed: &str) -> lianyin_share::structs::music::MusicId {
    let mut bytes = [0_u8; 16];
    for (index, byte) in seed.bytes().enumerate() {
        let primary = index % 16;
        let secondary = (index * 7 + 3) % 16;
        bytes[primary] = bytes[primary].wrapping_add(byte);
        bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).into()
}

struct AutoNextRecorder;

struct ZoneMessageCaptureActor;

fn test_play_cursor(seed: &str) -> PlayCursor {
    let mut bytes = [0_u8; 16];
    for (index, byte) in format!("entry:{seed}").bytes().enumerate() {
        let primary = index % 16;
        let secondary = (index * 5 + 1) % 16;
        bytes[primary] = bytes[primary].wrapping_add(byte);
        bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    PlayCursor::ExplicitEntry {
        entry_id: Uuid::from_bytes(bytes).into(),
    }
}

fn runtime_binding_identity(device_id: &str) -> RuntimeBindingIdentity {
    RuntimeBindingIdentity {
        device_id: device_id.to_string(),
        device_instance_id: Some(format!("{device_id}-instance")),
        occupancy_device_id: Some(device_id.to_string()),
        ..Default::default()
    }
}

#[ractor::async_trait]
impl Actor for AutoNextRecorder {
    type Msg = ZoneMessage;
    type State = UnboundedSender<&'static str>;
    type Arguments = UnboundedSender<&'static str>;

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
        if let ZoneMessage::AutoNext { .. } = message {
            let _ = state.send("auto-next");
        }
        Ok(())
    }
}

#[ractor::async_trait]
impl Actor for ZoneMessageCaptureActor {
    type Msg = ZoneMessage;
    type State = UnboundedSender<ZoneMessage>;
    type Arguments = UnboundedSender<ZoneMessage>;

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
        let _ = state.send(message);
        Ok(())
    }
}

struct NoopDeviceActor;

struct StubDeviceManagerActor;

struct StubDeviceManagerState {
    current_holder_zone_id: Option<String>,
    devices: HashMap<String, ActorRef<LocalDeviceMessage>>,
    tx: UnboundedSender<DeviceManagerEvent>,
}

#[ractor::async_trait]
impl Actor for NoopDeviceActor {
    type Msg = LocalDeviceMessage;
    type State = ();
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(())
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        _message: Self::Msg,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match _message {
            LocalDeviceMessage::AttachZoneStream { reply, .. } => {
                let _ = reply.send(Ok(Default::default()));
            }
            LocalDeviceMessage::ScheduleStart { reply, .. } | LocalDeviceMessage::ClearZoneStream { reply, .. } => {
                let _ = reply.send(Ok(()));
            }

            _ => {}
        }
        Ok(())
    }
}

#[ractor::async_trait]
impl Actor for StubDeviceManagerActor {
    type Msg = DeviceManagerMessage;
    type State = StubDeviceManagerState;
    type Arguments = StubDeviceManagerState;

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
            DeviceManagerMessage::GetDefaultDeviceProjectionSnapshot(reply) => {
                let _ = reply.send(DefaultDeviceProjectionSnapshot {
                    default_device: None,
                    display_device_is_inferred: false,
                    projection_instance_id: None,
                    occupancy_device_id: Some(DEFAULT_DEVICE_ID.to_string()),
                    current_holder_zone_id: state.current_holder_zone_id.clone(),
                });
            }
            DeviceManagerMessage::UnregisterDeviceUsage { device_id, user } => {
                if let DeviceUser::Zone(zone_id) = user {
                    let _ = state.tx.send(DeviceManagerEvent::Unregister { device_id, zone_id });
                }
            }
            DeviceManagerMessage::TryAcquireForUser { reply, .. } => {
                let _ = reply.send(Ok(()));
            }
            DeviceManagerMessage::AcquirePreciseOutputReservation {
                output_scope,
                runtime_binding_identity,
                execution,
                reply,
            } => {
                let key = runtime_binding_identity
                    .occupancy_device_id
                    .unwrap_or(runtime_binding_identity.device_id);
                let _ = reply.send(Ok(
                    crate::music_player::types::PreciseOutputReservation::issue_for_test(key, output_scope, execution),
                ));
            }
            DeviceManagerMessage::ValidatePreciseOutputReservation { reply, .. } => {
                let _ = reply.send(Ok(()));
            }
            DeviceManagerMessage::ReleasePreciseOutputReservation { reply, .. } => {
                if let Some(reply) = reply {
                    let _ = reply.send(true);
                }
            }
            DeviceManagerMessage::GetLocalDevice { device_id, reply } => {
                let _ = reply.send(state.devices.get(&device_id).cloned());
            }
            DeviceManagerMessage::GetDeviceEligibility { device_ids, reply, .. } => {
                let results = device_ids
                    .into_iter()
                    .map(|device_id| {
                        let exclusion_reason = if device_id.contains("busy") {
                            Some(ExclusionReason::OccupiedOther)
                        } else if device_id.contains("analog") {
                            Some(ExclusionReason::CapabilityMismatch)
                        } else {
                            None
                        };
                        let runtime_binding_identity =
                            exclusion_reason.is_none().then(|| runtime_binding_identity(&device_id));
                        DeviceEligibilityResult {
                            eligible: exclusion_reason.is_none(),
                            device_id,
                            exclusion_reason,
                            runtime_binding_identity,
                            ..Default::default()
                        }
                    })
                    .collect();
                let _ = reply.send(results);
            }
            _ => {}
        }

        Ok(())
    }
}

async fn spawn_auto_next_recorder() -> (ActorRef<ZoneMessage>, UnboundedReceiver<&'static str>) {
    let (tx, rx) = unbounded_channel();
    let (actor_ref, _) = Actor::spawn(None, AutoNextRecorder, tx)
        .await
        .expect("spawn auto-next recorder");
    (actor_ref, rx)
}

async fn spawn_device_actor() -> ActorRef<LocalDeviceMessage> {
    let (actor_ref, _) = Actor::spawn(None, NoopDeviceActor, ())
        .await
        .expect("spawn noop device actor");
    actor_ref
}

async fn spawn_stub_device_manager(
    current_holder_zone_id: Option<&str>,
) -> (ActorRef<DeviceManagerMessage>, UnboundedReceiver<DeviceManagerEvent>) {
    spawn_stub_device_manager_with_devices(current_holder_zone_id, &[]).await
}

async fn spawn_stub_device_manager_with_devices(
    current_holder_zone_id: Option<&str>,
    device_ids: &[&str],
) -> (ActorRef<DeviceManagerMessage>, UnboundedReceiver<DeviceManagerEvent>) {
    let mut devices = HashMap::new();
    for device_id in device_ids {
        devices.insert((*device_id).to_string(), spawn_device_actor().await);
    }

    spawn_stub_device_manager_with_actor_map(current_holder_zone_id, devices).await
}

async fn spawn_stub_device_manager_with_actor_map(
    current_holder_zone_id: Option<&str>,
    devices: HashMap<String, ActorRef<LocalDeviceMessage>>,
) -> (ActorRef<DeviceManagerMessage>, UnboundedReceiver<DeviceManagerEvent>) {
    let (tx, rx) = unbounded_channel();
    let (actor_ref, _) = Actor::spawn(
        None,
        StubDeviceManagerActor,
        StubDeviceManagerState {
            current_holder_zone_id: current_holder_zone_id.map(ToOwned::to_owned),
            devices,
            tx,
        },
    )
    .await
    .expect("spawn stub device manager");
    (actor_ref, rx)
}

async fn build_zone_state(active_device_ids: &[&str]) -> (ZoneState, UnboundedReceiver<&'static str>, uuid::Uuid) {
    let (myself, rx) = spawn_auto_next_recorder().await;
    let mut active_devices = HashMap::new();
    for device_id in active_device_ids {
        active_devices.insert((*device_id).to_string(), spawn_device_actor().await);
    }
    let track_id = uuid::Uuid::new_v4();

    (
        ZoneState {
            control_requests: Default::default(),
            shared_snapshot: Default::default(),
            playback_tick_count: 0,
            zone_id: "zone-test".into(),
            zone_lifetime_id: ZoneLifetimeId::new(),
            name: "Zone Test".into(),
            myself,
            device_manager: None,
            emit_sender: None,
            device_ids: active_device_ids
                .iter()
                .map(|device_id| (*device_id).to_string())
                .collect(),
            active_devices,
            delete_remote_proxy_handoff: None,

            precise_outputs: HashMap::new(),
            retiring_executions: HashMap::new(),
            precise_cleanup_reassessment: Default::default(),
            ready_renderer_reassessment: Default::default(),
            precise_remove_waiters: HashMap::new(),
            precise_admission_cleanup: Vec::new(),
            precise_member_admissions: HashMap::new(),
            precise_playback_admission: None,
            output_routes: Default::default(),
            consumed_output_route_failures: Vec::new(),
            consumed_output_route_delivery_epochs: std::collections::VecDeque::new(),
            music_list: None,
            music_ids: vec![test_music_id("music-1")],
            play_cursors: None,
            current_index: Some(0),
            current_track: Some(TrackInfo {
                id: track_id,
                title: "Track".into(),
                duration_ms: 1_000,
                ..Default::default()
            }),
            playback_state: PlaybackState::Playing,
            playback_intent: PlaybackState::Playing,
            pause_reason: None,
            position: PlaybackPosition {
                current_ms: 1_000,
                total_ms: 1_000,
                buffer_fill: 0.0,
            },
            position_anchor_ms: 1_000,
            position_anchor_started_at: Some(Instant::now()),

            ready_precise_operation: None,

            loop_mode: PlaybackLoopMode::RepeatQueue,
            playback_order_mode: PlaybackOrderMode::Sequential,
            volume: 1.0,
            output_levels: Default::default(),
            output_channels: Default::default(),
            playback_loop: super::state::PlaybackLoopTask::test_active(),
            is_transitioning: false,
            last_save_time: Instant::now(),
            endpoint_server: None,
            suppress_persist_on_stop: false,
            startup_abort_fence: ZoneStartupAbortFence::default(),
            suppress_committed_sync_persistence: false,
            transport_preference: ZoneTransportPreference::Pcm,
            source_preference: Default::default(),
            sync_state: ZoneSyncState::Locked,
            participants: active_device_ids
                .iter()
                .map(|device_id| (*device_id).to_string())
                .collect(),
            excluded_devices: Vec::new(),
            snapshot_version: 1,
            participant_epochs: active_device_ids
                .iter()
                .map(|device_id| ((*device_id).to_string(), 1_u64))
                .collect(),
            participant_binding_fingerprints: HashMap::new(),
            participant_runtime_binding_identities: HashMap::new(),
            last_versioned_sync_snapshot: None,
            zone_audio_hub: ZoneAudioHub::default(),
            endpoint_clock_registry: None,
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
            producer_handle: None,
            audio_inputs: Default::default(),
        },
        rx,
        track_id,
    )
}

#[tokio::test]
async fn output_route_ux_late_click_does_not_supersede_current_resume() {
    let (mut state, _rx, _) = build_zone_state(&["phone"]).await;
    let (manager, _events) = spawn_stub_device_manager(None).await;
    state.device_manager = Some(manager);
    state
        .output_routes
        .headphones_disconnected
        .insert("phone".into(), Some(4));
    let (tx, mut rx) = unbounded_channel();
    let (owner, join) = Actor::spawn(None, ZoneMessageCaptureActor, tx).await.unwrap();
    state.myself = owner.clone();
    let mut submit = |version| {
        let (reply, result) = ractor::concurrency::oneshot();
        let message = ZoneMessage::ResumeZoneOutput {
            device_id: "phone".into(),
            observed_version: Some(version),
            reply: reply.into(),
        };
        assert!(Zone::begin_output_route_play(&mut state, message).is_none());
        result
    };
    let current = submit(4);
    let mut old = submit(3);
    assert!(matches!(old.try_recv(), Ok(Ok(false))));
    // The stub drops the query. The accepted request still receives its own
    // outcome, rather than a cancellation from the second, stale click.
    let completed = rx.recv().await.unwrap();
    assert!(Zone::begin_output_route_play(&mut state, completed).is_none());
    assert!(matches!(current.await, Ok(Ok(false))));
    owner.stop(None);
    join.await.unwrap();
}

#[tokio::test]
async fn output_route_ux_stop_rejects_late_play_release_without_restarting() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    state.transport_preference = ZoneTransportPreference::Raw;
    let (operation_id, cancellation) = state.output_routes.begin(&ZoneMessage::Play);
    <Zone as Actor>::handle(&Zone, state.myself.clone(), ZoneMessage::Stop, &mut state)
        .await
        .expect("actual Stop consumer");
    assert!(cancellation.is_cancelled());
    let intent = state.playback_intent;
    let (reply, response) = ractor::concurrency::oneshot();
    <Zone as Actor>::handle(
        &Zone,
        state.myself.clone(),
        ZoneMessage::OutputRoutePlayResumed {
            had_restricted_outputs: true,
            operation_id,
            original: Box::new(ZoneMessage::PlayAuthorized {
                grant: None,
                reply: reply.into(),
            }),
            resumed: vec!["removed-output".into()],
            failed: false,
        },
        &mut state,
    )
    .await
    .expect("late completion consumer");
    let outcome = response.await.unwrap();
    assert!(
        matches!(
            outcome,
            Err(crate::music_player::types::PreciseCommitError::PlaybackCancelled(_))
        ),
        "Stop cancels the superseded Play without reporting a playback failure: {outcome:?}"
    );
    assert_eq!(state.playback_intent, intent);
    assert_ne!(state.playback_intent, PlaybackState::Playing);
    assert!(state.active_devices.is_empty());
}

#[tokio::test]
async fn output_route_ux_local_noisy_preserves_stable_stopped_quiet_guard() {
    for mode in [ZoneTransportPreference::Raw, ZoneTransportPreference::Pcm] {
        let (mut state, _rx, _) = build_zone_state(&[DEFAULT_DEVICE_ID]).await;
        state.transport_preference = mode;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (owner, join) = Actor::spawn(None, ZoneMessageCaptureActor, tx).await.unwrap();
        state.myself = owner.clone();
        <Zone as Actor>::handle(
            &Zone,
            owner.clone(),
            ZoneMessage::DevicesUpdated {
                removed: vec![(
                    DEFAULT_DEVICE_ID.into(),
                    DeviceLostReason::HeadphonesDisconnected { version: Some(4) },
                )],
                added: Vec::new(),
                control_authority_revision: 0,
            },
            &mut state,
        )
        .await
        .unwrap();
        let snapshot = Zone::build_zone_sync_snapshot(&state);
        assert!(
            snapshot
                .excluded_devices
                .iter()
                .any(|device| device.device_id == DEFAULT_DEVICE_ID
                    && device.resume_version == Some(4)
                    && device.feedback
                        == Some(lianyin_share::structs::player_state::OutputFeedback::HeadphonesDisconnected))
        );
        // A Stop already queued behind the NOISY fact is accepted before any
        // message produced by that fact, just as in the real actor mailbox.
        <Zone as Actor>::handle(&Zone, owner.clone(), ZoneMessage::Stop, &mut state)
            .await
            .unwrap();
        owner.stop(None);
        join.await.unwrap();
        while let Ok(message) = rx.try_recv() {
            <Zone as Actor>::handle(&Zone, owner.clone(), message, &mut state)
                .await
                .unwrap();
        }
        assert_eq!(
            state.playback_intent,
            PlaybackState::Stopped,
            "later Stop wins in {mode:?}"
        );
    }
}

#[cfg(not(feature = "local-preview"))]
include!("private_tests/zone_tests.rs");

fn assert_zone_sync_snapshot_omits_transport_profile(state: &ZoneState) {
    let snapshot = Zone::build_zone_sync_snapshot(state);
    let value = serde_json::to_value(&snapshot).expect("serialize zone sync snapshot");

    assert!(value.get("transport_profile").is_none());
}

#[tokio::test]
async fn precise_sync_projection_preserves_execution_timeline_across_roster_changes() {
    let (mut state, _rx, _track_id) = build_zone_state(&["device-local"]).await;
    state.transport_preference = ZoneTransportPreference::Pcm;
    state.sync_state = ZoneSyncState::Frozen;
    state.snapshot_version = 0;
    state.last_versioned_sync_snapshot = None;

    Zone::refresh_sync_snapshot(&mut state);
    assert!(state.zone_audio_hub.current_timeline().is_none());
    assert_eq!(state.snapshot_version, 1);
    assert_zone_sync_snapshot_omits_transport_profile(&state);
    let metadata = Zone::producer_transport_metadata(&state).expect("runtime PCM metadata");
    Zone::rebuild_zone_audio_timeline(&mut state, metadata, 100);
    let timeline = state.zone_audio_hub.current_timeline().unwrap().clone();

    state.device_ids.push("rem-device".to_string());
    state
        .active_devices
        .insert("rem-device".to_string(), spawn_device_actor().await);
    Zone::refresh_sync_snapshot(&mut state);
    assert_eq!(state.zone_audio_hub.current_timeline(), Some(&timeline));
    assert_eq!(state.snapshot_version, 2);
    assert_zone_sync_snapshot_omits_transport_profile(&state);

    state.device_ids.retain(|device_id| *device_id != "rem-device");
    state.active_devices.retain(|device_id, _| *device_id != "rem-device");
    Zone::refresh_sync_snapshot(&mut state);
    assert_eq!(state.zone_audio_hub.current_timeline(), Some(&timeline));
    assert_eq!(state.snapshot_version, 3);
    assert_zone_sync_snapshot_omits_transport_profile(&state);

    state.device_ids.clear();
    state.active_devices.clear();
    Zone::refresh_sync_snapshot(&mut state);
    assert_eq!(state.zone_audio_hub.current_timeline(), Some(&timeline));
    assert_eq!(state.snapshot_version, 4);
    assert_zone_sync_snapshot_omits_transport_profile(&state);

    state.device_ids.push("device-local".to_string());
    state
        .active_devices
        .insert("device-local".to_string(), spawn_device_actor().await);
    Zone::refresh_sync_snapshot(&mut state);
    assert_eq!(state.zone_audio_hub.current_timeline(), Some(&timeline));
    assert_eq!(state.snapshot_version, 5);
    assert_zone_sync_snapshot_omits_transport_profile(&state);
}

#[tokio::test]
async fn preserve_loaded_track_when_reloading_same_queue_and_cursor() {
    let (mut state, _rx, _track_id) = build_zone_state(&["device-a"]).await;
    state.transport_preference = ZoneTransportPreference::Raw;
    let current_music_id = test_music_id("music-current");
    let other_music_id = test_music_id("music-other");
    let current_cursor = test_play_cursor("current");
    let other_cursor = test_play_cursor("other");

    state.music_list = Some(MusicList {
        id: "queue-a".into(),
        ..Default::default()
    });
    state.music_ids = vec![other_music_id, current_music_id.clone()];
    state.play_cursors = Some(vec![other_cursor.clone(), current_cursor.clone()]);
    state.current_index = Some(1);
    state.playback_state = PlaybackState::Playing;
    state.current_track.as_mut().unwrap().id = current_music_id.as_uuid();
    state
        .zone_audio_hub
        .commit_execution(crate::music_player::types::CommittedPreciseExecution {
            execution_id: uuid::Uuid::new_v4(),
            stream_id: uuid::Uuid::new_v4(),
            generation: 1,
            authority_revision: 1,
            participants: vec!["device-a".into()],
            continuation_proof: None,
            mapping: lianyin_share::structs::request::PreciseExecutionMapping {
                track_origin_position_ms: 0,
                timeline_origin_zone_us: 100_000,
                transport_sample_rate_hz: 48_000,
            },
        });
    assert!(!Zone::should_preserve_loaded_track_on_music_list_reload(
        &state,
        "queue-a",
        Some(&current_music_id),
        Some(&other_cursor),
    ));

    assert!(Zone::should_preserve_loaded_track_on_music_list_reload(
        &state,
        "queue-a",
        Some(&current_music_id),
        Some(&current_cursor),
    ));
}

#[tokio::test]
async fn do_not_preserve_loaded_track_after_precise_execution_retirement() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    state.transport_preference = ZoneTransportPreference::Pcm;
    state.music_list = Some(MusicList {
        id: "queue".into(),
        ..Default::default()
    });
    state.play_cursors = Some(vec![test_play_cursor("current")]);
    state.playback_state = PlaybackState::Buffering;
    assert!(state.zone_audio_hub.committed_execution().is_none());
    assert!(!Zone::should_preserve_loaded_track_on_music_list_reload(
        &state,
        "queue",
        state.music_ids.first(),
        Some(&test_play_cursor("current")),
    ));
}

#[tokio::test]
async fn queue_refresh_preserves_live_cursor_position_and_intent_across_modes() {
    // T1: deterministic queue update contract, independent of audio startup.
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    let music = test_music_id("repeat");
    let first = test_play_cursor("first");
    let current = test_play_cursor("current");
    let queue = MusicList {
        id: "queue".into(),
        ..Default::default()
    };
    state.music_list = Some(queue.clone());
    state.music_ids = vec![music.clone(), music.clone()];
    state.play_cursors = Some(vec![first.clone(), current.clone()]);
    state.current_index = Some(1);
    for mode in [PlaybackOrderMode::Sequential, PlaybackOrderMode::Shuffle] {
        for playback in [
            PlaybackState::Playing,
            PlaybackState::Paused,
            PlaybackState::Stopped,
            PlaybackState::Pausing,
        ] {
            state.playback_state = playback;
            // Pausing is a transition; the retained user intent is Paused.
            let intent = if playback == PlaybackState::Pausing {
                PlaybackState::Paused
            } else {
                playback
            };
            state.playback_intent = intent;
            let position = state.position.current_ms;
            let track = state.current_track.as_ref().unwrap().id;
            assert!(
                Zone::refresh_queue_order(
                    &mut state,
                    queue.clone(),
                    vec![music.clone(), music.clone()],
                    vec![current.clone(), first.clone()],
                    mode
                )
                .unwrap()
            );
            assert_eq!(state.current_index, Some(0));
            assert_eq!(Zone::current_play_cursor(&state), Some(current.clone()));
            assert_eq!(state.position.current_ms, position);
            assert_eq!(state.current_track.as_ref().unwrap().id, track);
            assert_eq!(state.playback_state, playback);
            assert_eq!(state.playback_intent, intent);
            assert_eq!(state.playback_order_mode, mode);
        }
    }
}

#[tokio::test]
async fn queue_refresh_rejects_invalid_current_entry_before_mutating_and_ignores_old_queue() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    let music = test_music_id("current");
    let cursor = test_play_cursor("current");
    let queue = MusicList {
        id: "current-queue".into(),
        ..Default::default()
    };
    state.music_list = Some(queue.clone());
    state.music_ids = vec![music.clone()];
    state.play_cursors = Some(vec![cursor.clone()]);
    for (ids, cursors) in [
        (vec![music.clone()], vec![]),
        (vec![music.clone()], vec![test_play_cursor("missing-current")]),
        (vec![test_music_id("changed-music")], vec![cursor.clone()]),
    ] {
        assert!(
            Zone::refresh_queue_order(&mut state, queue.clone(), ids, cursors, PlaybackOrderMode::Shuffle).is_err()
        );
        assert_eq!(state.music_ids, vec![music.clone()]);
        assert_eq!(state.play_cursors, Some(vec![cursor.clone()]));
        assert_eq!(state.current_index, Some(0));
        assert_eq!(state.playback_order_mode, PlaybackOrderMode::Sequential);
    }
    assert!(
        !Zone::refresh_queue_order(
            &mut state,
            MusicList {
                id: "old-queue".into(),
                ..Default::default()
            },
            vec![],
            vec![],
            PlaybackOrderMode::Shuffle
        )
        .unwrap()
    );
    assert_eq!(state.music_list.unwrap().id, "current-queue");
    assert_eq!(state.music_ids, vec![music]);
}

#[tokio::test]
async fn queue_refresh_empty_queue_selects_first_without_starting_playback() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    let queue = MusicList {
        id: "empty".into(),
        ..Default::default()
    };
    state.music_list = Some(queue.clone());
    state.music_ids.clear();
    state.play_cursors = Some(vec![]);
    state.current_index = None;
    state.current_track = None;
    state.playback_state = PlaybackState::Stopped;
    state.playback_intent = PlaybackState::Stopped;
    state.playback_loop.stop();
    assert!(
        Zone::refresh_queue_order(&mut state, queue.clone(), vec![], vec![], PlaybackOrderMode::Sequential).unwrap()
    );
    assert_eq!(state.current_index, None);
    assert!(
        Zone::refresh_queue_order(
            &mut state,
            queue,
            vec![test_music_id("first")],
            vec![test_play_cursor("first")],
            PlaybackOrderMode::Sequential
        )
        .unwrap()
    );
    assert_eq!(state.current_index, Some(0));
    assert_eq!(state.playback_state, PlaybackState::Stopped);
    assert_eq!(state.playback_intent, PlaybackState::Stopped);
    assert!(state.current_track.is_none());
    assert!(state.zone_audio_hub.committed_execution().is_none());
}

#[tokio::test]
async fn explicit_override_reload_keeps_override_order_for_same_queue() {
    let (mut state, _rx, _track_id) = build_zone_state(&[]).await;
    state.transport_preference = ZoneTransportPreference::Raw;
    let queue = MusicList {
        id: "queue-a".into(),
        ..Default::default()
    };
    let ordered_music_ids = vec![test_music_id("m2"), test_music_id("m3"), test_music_id("m1")];
    let ordered_cursors = vec![test_play_cursor("m2"), test_play_cursor("m3"), test_play_cursor("m1")];

    state.music_list = Some(queue.clone());
    state.music_ids = ordered_music_ids.clone();
    state.play_cursors = Some(ordered_cursors.clone());
    state.current_index = Some(0);
    state.playback_state = PlaybackState::Playing;

    <Zone as Actor>::handle(
        &Zone,
        state.myself.clone(),
        ZoneMessage::LoadMusicList {
            music_list: queue,
            start_music_id: Some(ordered_music_ids[0].clone()),
            start_play_cursor: Some(ordered_cursors[0].clone()),
            ordered_music_ids: Some(ordered_music_ids.clone()),
            ordered_play_cursors: Some(ordered_cursors.clone()),
        },
        &mut state,
    )
    .await
    .expect("handle explicit override reload");

    assert_eq!(state.music_ids, ordered_music_ids);
    assert_eq!(state.play_cursors, Some(ordered_cursors));
}

#[tokio::test]
async fn resolve_load_source_ignores_legacy_hash_cache_when_local_path_missing() {
    let xdg_data_home = tempfile::tempdir().expect("create isolated XDG data home");
    let _xdg_guard = ScopedTestEnvVar::set_path("XDG_DATA_HOME", xdg_data_home.path());

    let (state, _rx, _track_id) = build_zone_state(&[]).await;
    let music_hash = format!("hash-{}", Uuid::now_v7().simple());
    let legacy_cache_path = lianyin_share::data_dir()
        .join("library")
        .join("cache")
        .join(&music_hash[..3])
        .join(&music_hash);
    fs::create_dir_all(legacy_cache_path.parent().unwrap()).unwrap();
    fs::write(&legacy_cache_path, b"legacy-cache").unwrap();

    let music = Music {
        meta: MusicMeta {
            id: test_music_id("legacy-cache-music"),
            hash: music_hash,
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        private: MusicPrivate {
            local_path: String::new(),
            origin: MusicOrigin::Local,
            ..Default::default()
        },
        ..Default::default()
    };

    let load_source = Zone::resolve_load_source(&state, &music.meta.id, &music).await;

    assert!(matches!(
        load_source,
        Err(crate::music_player::types::PreciseCommitError::SourceFailure(_))
    ));
}

#[tokio::test]
#[serial_test::serial]
async fn resolve_load_source_prefers_existing_local_path_for_remote_origin() {
    struct DbGuard(Option<crate::db::AppDb>);
    impl Drop for DbGuard {
        fn drop(&mut self) {
            *crate::db::APP_DB.lock().unwrap() = self.0.take();
        }
    }
    let library_dir = tempfile::tempdir().expect("create isolated library");
    let db = crate::db::AppDb::new_for_test(library_dir.path()).unwrap();
    let _guard = DbGuard(crate::db::APP_DB.lock().unwrap().replace(db.clone()));
    let (state, _rx, _track_id) = build_zone_state(&[]).await;
    let local_path = library_dir.path().join("finalized.flac");
    fs::write(&local_path, b"finalized-local-audio").expect("write finalized local fixture");
    let music_id = test_music_id("finalized-remote-music");
    let expected_path = lianyin_share::normalize_path(&local_path);
    let music = Music {
        meta: MusicMeta {
            id: music_id.clone(),
            hash: "finalized-remote-hash".to_string(),
            origin_type: "Remote".to_string(),
            ..Default::default()
        },
        private: MusicPrivate {
            local_path: expected_path.clone(),
            origin: MusicOrigin::Remote { endpoints: Vec::new() },
            ..Default::default()
        },
        ..Default::default()
    };
    db.batch_insert_music(vec![music.clone()])
        .expect("admit the local resource independently of its remote metadata origin");
    let selected_instance = db.resolve_music_resources(&music_id).unwrap()[0]
        .observation
        .unwrap()
        .instance_id;

    let load_source = Zone::resolve_load_source(&state, &music.meta.id, &music).await;

    match load_source {
        Ok(LoadSource::LocalFile {
            path,
            music_id: Some(resolved_music_id),
            acquisition: None,
            resource: Some(resource),
        }) => {
            assert_eq!(path, expected_path);
            assert_eq!(resolved_music_id, music_id);
            assert_eq!(resource.requested_music_id, music_id);
            assert_eq!(resource.instance_id, selected_instance);
        }
        other => panic!("expected finalized remote music to use LocalFile, got {other:?}"),
    }
}

#[tokio::test]
async fn precise_playback_tick_does_not_auto_next_at_track_end() {
    let (mut state, mut rx, _) = build_zone_state(&["device-a"]).await;

    <Zone as Actor>::handle(
        &Zone,
        state.myself.clone(),
        ZoneMessage::PlaybackTick {
            control_authority_revision: 0,
        },
        &mut state,
    )
    .await
    .expect("playback tick handled");

    assert!(!state.is_transitioning);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn playback_tick_does_not_auto_next_when_active_devices_is_empty() {
    let (mut state, mut rx, _) = build_zone_state(&[]).await;

    <Zone as Actor>::handle(
        &Zone,
        state.myself.clone(),
        ZoneMessage::PlaybackTick {
            control_authority_revision: 0,
        },
        &mut state,
    )
    .await
    .expect("playback tick handled");

    assert!(!state.is_transitioning);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn playback_tick_does_not_auto_next_when_total_duration_is_unknown() {
    let (mut state, mut rx, _) = build_zone_state(&["device-a"]).await;
    state.position.total_ms = 0;

    <Zone as Actor>::handle(
        &Zone,
        state.myself.clone(),
        ZoneMessage::PlaybackTick {
            control_authority_revision: 0,
        },
        &mut state,
    )
    .await
    .expect("playback tick handled");

    assert!(!state.is_transitioning);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn playback_tick_does_not_auto_next_when_transition_is_in_progress() {
    let (mut state, mut rx, _) = build_zone_state(&["device-a"]).await;
    state.is_transitioning = true;

    <Zone as Actor>::handle(
        &Zone,
        state.myself.clone(),
        ZoneMessage::PlaybackTick {
            control_authority_revision: 0,
        },
        &mut state,
    )
    .await
    .expect("playback tick handled");

    assert!(state.is_transitioning);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn restore_state_uses_explicit_loop_and_order_fields() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    state.current_index = None;
    state.current_track = None;
    state.music_ids.clear();
    state.play_cursors = None;

    let (reply, _reply_rx) = tokio::sync::oneshot::channel();
    <Zone as Actor>::handle(
        &Zone,
        state.myself.clone(),
        ZoneMessage::ReconcileStartup {
            input: ZoneStartupRestoreInput {
                music_list: None,
                play_cursor: None,
                loop_mode: PlaybackLoopMode::OneShotQueue,
                playback_order_mode: PlaybackOrderMode::Shuffle,
                playback_hint: PlaybackState::Paused,
                volume: 0.5,
                position: Some(PlaybackPosition {
                    current_ms: 321,
                    total_ms: 654,
                    buffer_fill: 0.0,
                }),
            },
            reply: reply.into(),
        },
        &mut state,
    )
    .await
    .expect("startup reconciliation handled");

    assert_eq!(state.loop_mode, PlaybackLoopMode::OneShotQueue);
    assert_eq!(state.playback_order_mode, PlaybackOrderMode::Shuffle);
    assert_eq!(state.volume, 0.5);
    assert_eq!(state.position.current_ms, 0);
    assert_eq!(state.position.total_ms, 0);
}

#[tokio::test]
async fn switching_order_mode_does_not_destroy_one_shot_loop_runtime_state() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    state.loop_mode = PlaybackLoopMode::OneShotQueue;
    state.playback_order_mode = PlaybackOrderMode::Sequential;
    state.music_ids = vec![test_music_id("m1"), test_music_id("m2"), test_music_id("m3")];
    state.play_cursors = Some(vec![
        test_play_cursor("m1"),
        test_play_cursor("m2"),
        test_play_cursor("m3"),
    ]);
    state.current_index = Some(1);

    Zone::set_runtime_playback_order_mode(&mut state, PlaybackOrderMode::Shuffle).await;
    assert_eq!(state.loop_mode, PlaybackLoopMode::OneShotQueue);
    assert_eq!(state.playback_order_mode, PlaybackOrderMode::Shuffle);

    Zone::set_runtime_playback_order_mode(&mut state, PlaybackOrderMode::Sequential).await;
    assert_eq!(state.loop_mode, PlaybackLoopMode::OneShotQueue);
    assert_eq!(state.playback_order_mode, PlaybackOrderMode::Sequential);
}

#[tokio::test]
async fn get_current_music_id_uses_current_entry_order() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    state.music_ids = vec![test_music_id("m1"), test_music_id("m2"), test_music_id("m3")];
    state.play_cursors = Some(vec![
        test_play_cursor("m1"),
        test_play_cursor("m2"),
        test_play_cursor("m3"),
    ]);
    state.music_list = Some(MusicList {
        id: "queue-a".into(),
        baseline_revision: 9,
        ..Default::default()
    });
    state.current_index = Some(2);

    let (reply_tx, reply_rx) = ractor::concurrency::oneshot();
    <Zone as Actor>::handle(
        &Zone,
        state.myself.clone(),
        ZoneMessage::GetCurrentMusicId(reply_tx.into()),
        &mut state,
    )
    .await
    .expect("handle GetCurrentMusicId");

    let current_music_id = reply_rx.await.expect("reply");
    assert_eq!(current_music_id, Some(test_music_id("m3")));
}

#[tokio::test]
async fn runtime_route_exclusion_is_cleared_when_default_route_is_readded() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    state.device_ids = vec![DEFAULT_DEVICE_ID.to_string()];
    state.excluded_devices = vec![ExcludedDeviceInfo::new(
        DEFAULT_DEVICE_ID.to_string(),
        ExclusionReason::RuntimeRouteChanged,
    )];

    Zone::update_excluded_devices_from_runtime(
        &mut state,
        &[(DEFAULT_DEVICE_ID.to_string(), DeviceLostReason::RuntimeRouteChanged)],
        &[DEFAULT_DEVICE_ID.to_string()],
        None,
    );

    assert!(state.excluded_devices.is_empty());
}

#[tokio::test]
async fn non_default_current_zone_can_reactivate_default_device_before_playback() {
    let (mut state, _rx, _) = build_zone_state(&[]).await;
    let (device_manager, _device_manager_rx) = spawn_stub_device_manager_with_devices(None, &[DEFAULT_DEVICE_ID]).await;
    state.device_manager = Some(device_manager);
    state.device_ids = vec![DEFAULT_DEVICE_ID.to_string()];
    state.playback_state = PlaybackState::Stopped;
    state.current_track = Some(TrackInfo {
        id: uuid::Uuid::new_v4(),
        title: "Track".into(),
        duration_ms: 1_000,
        ..Default::default()
    });
    state.excluded_devices = vec![ExcludedDeviceInfo::new(
        DEFAULT_DEVICE_ID.to_string(),
        ExclusionReason::RuntimeRouteChanged,
    )];

    Zone::update_excluded_devices_from_runtime(&mut state, &[], &[DEFAULT_DEVICE_ID.to_string()], None);
    let activated = Zone::ensure_active_devices(&mut state).await;

    assert_eq!(activated, vec![DEFAULT_DEVICE_ID.to_string()]);
    assert!(state.active_devices.contains_key(DEFAULT_DEVICE_ID));
    assert!(state.excluded_devices.is_empty());
}

#[tokio::test]
async fn refresh_sync_snapshot_uses_device_manager_eligibility_for_precise_mode() {
    let (mut state, _rx, _) = build_zone_state(&["device-a"]).await;
    let (device_manager, _device_manager_rx) = spawn_stub_device_manager(None).await;
    state.device_manager = Some(device_manager);
    state.transport_preference = ZoneTransportPreference::Pcm;

    Zone::refresh_sync_snapshot_from_device_manager(&mut state).await;

    assert_eq!(state.sync_state, ZoneSyncState::Locked);
    assert_eq!(state.participants, vec!["device-a".to_string()]);
    assert!(state.excluded_devices.is_empty());
    assert_eq!(state.snapshot_version, 2);
}

#[tokio::test]
async fn refresh_sync_snapshot_marks_ineligible_devices_as_excluded() {
    let (mut state, _rx, _) = build_zone_state(&["analog-busy"]).await;
    let (device_manager, _device_manager_rx) = spawn_stub_device_manager(None).await;
    state.device_manager = Some(device_manager);
    state.transport_preference = ZoneTransportPreference::Pcm;
    state.sync_state = ZoneSyncState::Frozen;

    Zone::refresh_sync_snapshot_from_device_manager(&mut state).await;

    assert!(state.participants.is_empty());
    assert_eq!(state.sync_state, ZoneSyncState::Frozen);
    assert_eq!(state.excluded_devices.len(), 1);
    assert_eq!(state.excluded_devices[0].reason, ExclusionReason::OccupiedOther);
}

#[tokio::test]
async fn refresh_sync_snapshot_preserves_replayed_truth_before_devices_attach() {
    let (mut state, _rx, _) = build_zone_state(&["device-a", "device-b"]).await;
    let (device_manager, _device_manager_rx) = spawn_stub_device_manager(None).await;
    state.device_manager = Some(device_manager);
    state.transport_preference = ZoneTransportPreference::Pcm;
    state.active_devices.clear();
    state.participants = vec!["device-a".to_string()];
    state.excluded_devices = vec![ExcludedDeviceInfo::new(
        "device-b".to_string(),
        ExclusionReason::LeaseExpired,
    )];

    Zone::refresh_sync_snapshot_from_device_manager(&mut state).await;

    assert_eq!(state.participants, vec!["device-a".to_string()]);
    assert_eq!(state.excluded_devices.len(), 1);
    assert_eq!(state.excluded_devices[0].device_id, "device-b");
    assert_eq!(state.excluded_devices[0].reason, ExclusionReason::LeaseExpired);
    assert_eq!(state.sync_state, ZoneSyncState::Locked);
}

// T2, default: real Zone message handling -> watch consumer, isolated AppDb,
// no audio/network. The existing recorder substitutes only the self mailbox.
// DB membership mutations deliberately test observation consumption; manager
// mutation -> notification wiring belongs to the Handler/HTTP journey.
#[tokio::test]
#[serial_test::serial]
async fn zone_shared_control_observation_tracks_member_permissions_and_exit() {
    use lianyin_share::structs::{
        identity::{DeviceType, InboundTrust, OutboundTrust, PeerProfile},
        permission::Permissions,
        player_state::ZoneConfig,
        zone_control::*,
    };
    let directory = tempfile::tempdir().unwrap();
    let db = crate::db::AppDb::new_for_test(directory.path()).unwrap();
    let previous = crate::db::APP_DB.lock().unwrap().replace(db.clone());
    let _restore = scopeguard::guard(previous, |previous| *crate::db::APP_DB.lock().unwrap() = previous);
    let (mut state, _mailbox, _) = build_zone_state(&[]).await;
    state.transport_preference = ZoneTransportPreference::Pcm;
    state.playback_state = PlaybackState::Paused;
    state.playback_intent = PlaybackState::Paused;
    state.playback_loop.stop();
    let owner = state.myself.clone();
    let client = iroh::SecretKey::from_bytes(&[41; 32]).public();
    db.save_peers(&[PeerProfile {
        public_key: client,
        display_name: "observer".into(),
        alias: String::new(),
        device_type: DeviceType::Desktop,
        outbound_trust: OutboundTrust::Bound,
        inbound_trust: InboundTrust::Bound,
        permissions: Permissions::empty(),
        custom_permissions: None,
        device_role: None,
        user_relation: None,
        remote_permissions: None,
        last_seen_ts: 0,
        direct_addresses: vec![],
        trust_epoch: 0,
        grant_epoch: 0,
        remote_permission_epoch: None,
        relationship_epoch: 1,
        inbound_tombstones: vec![],
        relationship_operations: vec![],
        runtime_cleanup_intents: vec![],
    }])
    .unwrap();
    let membership_id = Uuid::new_v4();
    let mut config = ZoneConfig {
        mixing: Default::default(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: Default::default(),
        id: state.zone_id.clone(),
        name: "Shared test".into(),
        device_ids: vec![],
        remote_device_relations: vec![],
        collaboration: ZoneCollaborationConfig {
            revision: 1,
            members: vec![ZoneClientMembership {
                endpoint_id: client,
                relationship_epoch: 1,
                membership_id,
                capabilities: ZoneCapabilities::try_from(Permissions::ZONE_VOLUME).unwrap(),
            }],
            joins: vec![],
        },
        transport_preference: ZoneTransportPreference::Pcm,
        source_preference: Default::default(),
        volume: 0.5,
        loop_mode: PlaybackLoopMode::default(),
        playback_position: None,
        playback_state: PlaybackState::Paused,
        play_cursor: None,
        workspace_state: None,
        sort_order: 0,
        manual_delay_ms: 0.0,
    };
    db.save_zone_config(config.clone()).unwrap();
    let target = ZoneTarget {
        zone_id: state.zone_id.clone(),
        host_endpoint_id: db.get_auth_identity().unwrap().public_key,
    };
    let (reply, received) = ractor::concurrency::oneshot();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::ObserveSharedState {
            browse_entry_ids: Vec::new(),
            target: target.clone(),
            client: Some(client),
            browse_queue_id: None,
            reply: reply.into(),
        },
        &mut state,
    )
    .await
    .unwrap();
    let mut observation = received.await.unwrap().unwrap();
    let baseline = observation.borrow_and_update().as_ref().unwrap().clone();
    assert_eq!(baseline.target, target);
    assert!(baseline.caller_capabilities.allows(Permissions::ZONE_VOLUME));
    assert_eq!(baseline.player.control_authority_revision, None);
    // No active GUI authority was installed; a non-current Precise Zone still publishes.
    let (reply, received) = ractor::concurrency::oneshot();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::SetVolume {
            volume: 0.25,
            reply: reply.into(),
        },
        &mut state,
    )
    .await
    .unwrap();
    received.await.unwrap();
    assert!(observation.has_changed().unwrap());
    assert_eq!(
        observation.borrow_and_update().as_ref().unwrap().player.volume,
        Some(0.25)
    );
    let (reply, received) = ractor::concurrency::oneshot();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::GetPlayerStateSnapshot(reply.into()),
        &mut state,
    )
    .await
    .unwrap();
    received.await.unwrap();
    assert!(
        !observation.has_changed().unwrap(),
        "reads must not publish another frame"
    );
    db.set_zone_client_capabilities(&state.zone_id, client, membership_id, ZoneCapabilities::default())
        .unwrap();
    <Zone as Actor>::handle(&Zone, owner.clone(), ZoneMessage::PublishSharedState, &mut state)
        .await
        .unwrap();
    assert_eq!(
        observation.borrow_and_update().as_ref().unwrap().caller_capabilities,
        ZoneCapabilities::default()
    );
    config.collaboration.members.clear();
    db.save_zone_config(config).unwrap();
    <Zone as Actor>::handle(&Zone, owner.clone(), ZoneMessage::PublishSharedState, &mut state)
        .await
        .unwrap();
    assert!(matches!(
        *observation.borrow_and_update(),
        Err(ZoneAccessError::NotMember)
    ));
    assert!(
        observation.changed().await.is_err(),
        "removed membership closes its observer"
    );
    owner
        .stop_and_wait(None, Some(std::time::Duration::from_secs(1)))
        .await
        .unwrap();
}

// T2, default: one observer retains both Queue versions across conflation;
// out-of-scope Queue IDs disclose only Deleted, with no network or audio.
// APP_DB replacement is serialized because the real Zone projection reads that owner.
#[tokio::test]
#[serial_test::serial]
async fn zone_shared_control_observation_keeps_playing_and_browsing_queue_versions() {
    use lianyin_share::structs::{
        player_state::ZoneConfig,
        playlist_order::{PersistedZoneWorkspaceItem, PersistedZoneWorkspaceState},
        zone_control::*,
    };
    let directory = tempfile::tempdir().unwrap();
    let db = crate::db::AppDb::new_for_test(directory.path()).unwrap();
    let previous = crate::db::APP_DB.lock().unwrap().replace(db.clone());
    let _restore = scopeguard::guard(previous, |previous| *crate::db::APP_DB.lock().unwrap() = previous);
    let (mut state, _mailbox, _) = build_zone_state(&[]).await;
    state.playback_loop.stop();
    let owner = state.myself.clone();
    let playing = MusicList {
        id: "shared-playing".into(),
        baseline_revision: 1,
        ..Default::default()
    };
    let browsing = MusicList {
        id: "shared-browsing".into(),
        baseline_revision: 2,
        ..Default::default()
    };
    let foreign = MusicList {
        id: "other-zone-queue".into(),
        ..Default::default()
    };
    for list in [&playing, &browsing, &foreign] {
        db.create_music_list(list).unwrap();
    }
    let mut displayed = lianyin_share::structs::music::Music::default();
    displayed.meta.id = lianyin_share::structs::music::MusicId::new();
    displayed.meta.title = "Before".into();
    let lyric_source = iroh::SecretKey::generate().public();
    displayed.private.origin = lianyin_share::structs::sharing::MusicOrigin::Remote {
        endpoints: vec![lianyin_share::structs::sharing::RemoteSource {
            endpoint_id: lyric_source.to_string(),
            remote_id: displayed.meta.id.clone(),
        }],
    };
    db.batch_insert_music(vec![displayed.clone()]).unwrap();
    db.list_music_append(&browsing.id, &[displayed.meta.id.clone(), displayed.meta.id.clone()])
        .unwrap();
    let display_entries = db.get_list_entry_ids(&browsing.id).unwrap();
    db.list_music_append(&playing.id, &[displayed.meta.id.clone()]).unwrap();
    state.music_ids = vec![displayed.meta.id.clone()];
    state.current_index = Some(0);
    state.music_list = Some(playing.clone());
    db.save_zone_config(ZoneConfig {
        mixing: Default::default(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: Default::default(),
        id: state.zone_id.clone(),
        name: "Shared queues".into(),
        device_ids: vec![],
        remote_device_relations: vec![],
        collaboration: Default::default(),
        transport_preference: ZoneTransportPreference::Raw,
        source_preference: Default::default(),
        volume: 0.5,
        loop_mode: PlaybackLoopMode::default(),
        playback_position: None,
        playback_state: PlaybackState::Paused,
        play_cursor: None,
        workspace_state: Some(PersistedZoneWorkspaceState {
            zone_id: state.zone_id.clone(),
            items: vec![
                PersistedZoneWorkspaceItem {
                    queue_id: playing.id.clone(),
                },
                PersistedZoneWorkspaceItem {
                    queue_id: browsing.id.clone(),
                },
            ],
            ..Default::default()
        }),
        sort_order: 0,
        manual_delay_ms: 0.0,
    })
    .unwrap();
    let target = ZoneTarget {
        zone_id: state.zone_id.clone(),
        host_endpoint_id: db.get_auth_identity().unwrap().public_key,
    };
    let (reply, received) = ractor::concurrency::oneshot();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::ObserveSharedState {
            browse_entry_ids: Vec::new(),
            target: target.clone(),
            client: None,
            browse_queue_id: Some(foreign.id.clone()),
            reply: reply.into(),
        },
        &mut state,
    )
    .await
    .unwrap();
    let foreign_observation = received.await.unwrap().unwrap();
    assert!(
        foreign_observation
            .borrow()
            .as_ref()
            .unwrap()
            .queues
            .iter()
            .any(|queue| queue.queue_id == foreign.id && matches!(queue.state, ZoneQueueVersionState::Deleted))
    );
    drop(foreign_observation);
    let (reply, received) = ractor::concurrency::oneshot();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::ObserveSharedState {
            browse_entry_ids: vec![display_entries[0].clone()],
            target: target.clone(),
            client: None,
            browse_queue_id: Some(browsing.id.clone()),
            reply: reply.into(),
        },
        &mut state,
    )
    .await
    .unwrap();
    let mut observation = received.await.unwrap().unwrap();
    let initial = observation.borrow_and_update().as_ref().unwrap().clone();
    assert_eq!(initial.queue_metadata.as_ref().unwrap().entries.len(), 1);
    assert_eq!(
        initial.queue_metadata.as_ref().unwrap().entries[0].entry_id,
        display_entries[0]
    );
    let before_order = db.get_queue_working_order_meta(&browsing.id).unwrap();
    let before_revision = db.get_music_list(&browsing.id).unwrap().unwrap().baseline_revision;
    let before_input = state.source_preparation.latest_input_id;
    displayed.meta.title = "Adopted title".into();
    displayed.meta.cover_hash = "adopted-cover".into();
    let adopted = db.update_music(displayed).unwrap();
    db.advance_metadata_publication_revision();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::MusicMetadataUpdated(vec![adopted.meta].into()),
        &mut state,
    )
    .await
    .unwrap();
    let updated = observation.borrow_and_update().as_ref().unwrap().clone();
    let versions = |snapshot: &ZoneSharedSnapshot| {
        snapshot
            .queues
            .iter()
            .map(|queue| match &queue.state {
                ZoneQueueVersionState::Available {
                    baseline_revision,
                    working_order,
                } => (queue.queue_id.clone(), *baseline_revision, working_order.clone()),
                ZoneQueueVersionState::Deleted => panic!("metadata refresh deleted a Queue"),
            })
            .collect::<Vec<_>>()
    };
    assert_eq!(
        versions(&updated),
        versions(&initial),
        "metadata does not change either Queue version"
    );
    assert!(updated.player.lyrics_revision > initial.player.lyrics_revision);
    let position_before = state.position.clone();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::SourceLyricsInvalidated { source: lyric_source },
        &mut state,
    )
    .await
    .unwrap();
    let lyrics_changed = observation.borrow_and_update().as_ref().unwrap().clone();
    assert!(lyrics_changed.player.lyrics_revision > updated.player.lyrics_revision);
    assert_eq!(versions(&lyrics_changed), versions(&updated));
    assert_eq!(state.position.current_ms, position_before.current_ms);
    assert_eq!(state.position.total_ms, position_before.total_ms);
    let metadata = updated.queue_metadata.unwrap();
    assert_eq!(metadata.entries[0].music.title, "Adopted title");
    assert_eq!(metadata.entries[0].music.cover_hash, "adopted-cover");
    assert_eq!(db.get_list_entry_ids(&browsing.id).unwrap(), display_entries);
    assert_eq!(db.get_queue_working_order_meta(&browsing.id).unwrap(), before_order);
    assert_eq!(
        db.get_music_list(&browsing.id).unwrap().unwrap().baseline_revision,
        before_revision
    );
    assert_eq!(state.source_preparation.latest_input_id, before_input);
    db.list_music_replace_all(&playing.id, &[]).unwrap();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::InvalidateSharedQueue {
            queue_id: playing.id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap();
    db.list_music_replace_all(&browsing.id, &[]).unwrap();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::InvalidateSharedQueue {
            queue_id: browsing.id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap();
    let latest = observation.borrow_and_update().as_ref().unwrap().clone();
    let versions: Vec<_> = latest
        .queues
        .iter()
        .map(|queue| match queue.state {
            ZoneQueueVersionState::Available { baseline_revision, .. } => (queue.queue_id.as_str(), baseline_revision),
            ZoneQueueVersionState::Deleted => panic!("existing queue was reported deleted"),
        })
        .collect();
    // Playing starts at revision 1, then receives the current entry and the replacement.
    assert_eq!(versions, vec![("shared-playing", 3), ("shared-browsing", 4)]);
    db.delete_music_list(&browsing.id).unwrap();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::InvalidateSharedQueue {
            queue_id: browsing.id.clone(),
        },
        &mut state,
    )
    .await
    .unwrap();
    assert!(
        observation
            .borrow_and_update()
            .as_ref()
            .unwrap()
            .queues
            .iter()
            .any(|queue| queue.queue_id == "shared-browsing" && matches!(queue.state, ZoneQueueVersionState::Deleted))
    );
    // Reconnection after workspace removal must retain the Zone projection.
    let mut config = db.get_zone_config(state.zone_id.clone()).unwrap().unwrap();
    config
        .workspace_state
        .as_mut()
        .unwrap()
        .items
        .retain(|item| item.queue_id != browsing.id);
    db.save_zone_config(config).unwrap();
    drop(observation);
    let (reply, received) = ractor::concurrency::oneshot();
    <Zone as Actor>::handle(
        &Zone,
        owner.clone(),
        ZoneMessage::ObserveSharedState {
            browse_entry_ids: Vec::new(),
            target: target.clone(),
            client: None,
            browse_queue_id: Some(browsing.id.clone()),
            reply: reply.into(),
        },
        &mut state,
    )
    .await
    .unwrap();
    let reopened = received
        .await
        .unwrap()
        .expect("deleted browse Queue must not terminate Zone observation");
    let baseline = reopened.borrow().as_ref().unwrap().clone();
    assert_eq!(baseline.target, target);
    assert!(baseline.queues.iter().any(|queue| queue.queue_id == playing.id
        && matches!(queue.state, ZoneQueueVersionState::Available { .. })));
    assert!(
        baseline
            .queues
            .iter()
            .any(|queue| queue.queue_id == browsing.id && matches!(queue.state, ZoneQueueVersionState::Deleted))
    );
    drop(reopened);
    owner
        .stop_and_wait(None, Some(std::time::Duration::from_secs(1)))
        .await
        .unwrap();
}
