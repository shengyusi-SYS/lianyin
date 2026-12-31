use std::collections::HashMap;
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use lianyin_share::structs::emit::Emt;
use lianyin_share::structs::music::MusicListEntryId;
use lianyin_share::structs::player_state::QueuePlaybackState;
use lianyin_share::structs::query::PlayCursor;
use uuid::Uuid;

use crate::emit_sender::EmitSender;
#[cfg(not(feature = "local-preview"))]
use crate::endpoint::EndpointBuilder;
use crate::music_player::actors::ZoneManager;
#[cfg(not(feature = "local-preview"))]
use crate::music_player::actors::{EndpointClockRegistry, EndpointClockRegistryMessage};
use iroh::SecretKey;
use ractor::{Actor, ActorProcessingErr, ActorRef, call};
use serial_test::serial;
use tokio::sync::{Mutex, Notify, mpsc::unbounded_channel};
use tracing::field::{Field, Visit};
use tracing::{Event, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use super::helpers::restored_current_zone_id;
use super::restore::normalized_restored_playback_state;
use super::{
    AuthorityRebuildPolicy, begin_startup_authority_admission, commit_startup_active_authority,
    emit_repaired_default_binding_warnings, freeze_startup_authority, rebuild_committed_authority_bundle,
    repair_illegal_android_default_bindings, select_workspace_restore_queue,
};
use super::{LIVE_ZONE_QUERY_TIMEOUT, ZoneManagerState};
use crate::music_player::types::{
    BitDepth, CommittedAuthorityBundle, CommittedZoneSyncSnapshot, DefaultDeviceProjectionSnapshot,
    DeviceEligibilityResult, DeviceManagerMessage, PendingZoneOutputRouteDelivery, PreciseCommitError,
    SupervisorMessage, TrackInfo, ZoneConfig, ZoneDeliveryEpoch, ZoneLifetimeId, ZoneManagerMessage, ZoneMessage,
    ZoneOutputRouteDeliveryEnvelope, ZoneOutputRouteDeliveryPayload,
};
use lianyin_share::structs::player_state::{
    DEFAULT_DEVICE_ID, DEFAULT_ZONE_ID, PlaybackState, ZoneAuthoritySummary, ZoneCapabilitySnapshot,
    ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneInfo, ZoneSyncSnapshot, ZoneSyncState,
    ZoneTransportPreference,
};
use lianyin_share::structs::playlist_order::{PersistedZoneWorkspaceItem, PersistedZoneWorkspaceState};

static LOAD_ZONES_TEST_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

struct DelayedOutputRouteFailureAckZone;

struct OutputRouteFailureAckRecorder;

struct OutputRouteRoutingZoneManager;

struct DelayedOutputRouteFailureAckState {
    entered: Arc<Notify>,
    release: Arc<Notify>,
}

#[ractor::async_trait]
impl Actor for DelayedOutputRouteFailureAckZone {
    type Msg = ZoneMessage;
    type State = DelayedOutputRouteFailureAckState;
    type Arguments = DelayedOutputRouteFailureAckState;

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
        if let ZoneMessage::OutputRouteDelivery {
            envelope,
            acknowledge_to,
            ..
        } = message
        {
            state.entered.notify_one();
            state.release.notified().await;
            let _ = acknowledge_to.cast(ZoneManagerMessage::OutputRouteDeliveryConsumed(envelope));
        }
        Ok(())
    }
}

#[ractor::async_trait]
impl Actor for OutputRouteFailureAckRecorder {
    type Msg = DeviceManagerMessage;
    type State = tokio::sync::mpsc::UnboundedSender<()>;
    type Arguments = tokio::sync::mpsc::UnboundedSender<()>;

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
        if matches!(
            message,
            DeviceManagerMessage::OutputRouteDeliveryAcknowledged(_)
                | DeviceManagerMessage::OutputRouteLifetimeRetirementCompleted(_)
        ) {
            let _ = state.send(());
        }
        Ok(())
    }
}

#[ractor::async_trait]
impl Actor for OutputRouteRoutingZoneManager {
    type Msg = ZoneManagerMessage;
    type State = ZoneManagerState;
    type Arguments = ZoneManagerState;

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
        match message {
            ZoneManagerMessage::DeliverOutputRoute {
                delivery,
                acknowledge_to,
            } => {
                super::forward_output_route_delivery(state, &myself, delivery, acknowledge_to, 0);
            }
            ZoneManagerMessage::OutputRouteDeliveryConsumed(envelope) => {
                super::consume_output_route_delivery(state, envelope);
            }
            _ => {}
        }
        Ok(())
    }
}

fn output_route_delivery(zone_lifetime_id: ZoneLifetimeId) -> PendingZoneOutputRouteDelivery {
    use crate::music_player::types::{OutputRouteFailureNotification, OutputRouteFailureReason, RendererOutputScope};

    PendingZoneOutputRouteDelivery {
        epoch: ZoneDeliveryEpoch::new(),
        zone_id: "zone-a".to_string(),
        zone_lifetime_id,
        payload: ZoneOutputRouteDeliveryPayload::Fatal(OutputRouteFailureNotification {
            output_scope: RendererOutputScope::local_precise(
                "zone-a".to_string(),
                zone_lifetime_id,
                DEFAULT_DEVICE_ID.to_string(),
                DEFAULT_DEVICE_ID.to_string(),
                crate::music_player::types::StreamExecutionTuple::new(Uuid::now_v7(), 1, 1),
            ),
            route_generation: 1,
            lease_id: 1,
            reason: OutputRouteFailureReason::TeardownUnproven,
        }),
    }
}

#[tokio::test]
async fn output_route_delivery_ack_is_end_to_end_after_zone_consumption() {
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (zone, zone_handle) = Actor::spawn(
        None,
        DelayedOutputRouteFailureAckZone,
        DelayedOutputRouteFailureAckState {
            entered: entered.clone(),
            release: release.clone(),
        },
    )
    .await
    .expect("spawn consuming Zone");
    let (ack_tx, mut ack_rx) = unbounded_channel();
    let (device_manager, device_manager_handle) = Actor::spawn(None, OutputRouteFailureAckRecorder, ack_tx)
        .await
        .expect("spawn DeviceManager acknowledgement recorder");
    let lifetime = ZoneLifetimeId::new();
    let mut state = ZoneManagerState::default();
    state.zones.insert("zone-a".to_string(), zone.clone());
    state.authorize_zone_lifetime("zone-a".to_string(), lifetime);
    state
        .register_zone_delivery_owner("zone-a".to_string(), lifetime)
        .expect("fresh lifetime owner");
    let (zone_manager, zone_manager_handle) = Actor::spawn(None, OutputRouteRoutingZoneManager, state)
        .await
        .expect("spawn routing ZoneManager");

    zone_manager
        .cast(ZoneManagerMessage::DeliverOutputRoute {
            delivery: output_route_delivery(lifetime),
            acknowledge_to: device_manager.clone(),
        })
        .expect("enqueue exact delivery");
    tokio::time::timeout(Duration::from_millis(100), entered.notified())
        .await
        .expect("Zone received delivery");
    assert!(
        matches!(ack_rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)),
        "Zone cannot acknowledge before the deterministic release barrier"
    );
    release.notify_one();
    tokio::time::timeout(Duration::from_millis(100), ack_rx.recv())
        .await
        .expect("end-to-end acknowledgement")
        .expect("recorder remains alive");

    zone.stop_and_wait(None, Some(Duration::from_secs(1)))
        .await
        .expect("stop Zone");
    zone_manager
        .stop_and_wait(None, Some(Duration::from_secs(1)))
        .await
        .expect("stop ZoneManager");
    device_manager
        .stop_and_wait(None, Some(Duration::from_secs(1)))
        .await
        .expect("stop DeviceManager recorder");
    zone_handle.await.expect("join Zone");
    zone_manager_handle.await.expect("join ZoneManager");
    device_manager_handle.await.expect("join DeviceManager recorder");
}

#[tokio::test]
async fn output_route_failure_late_old_zone_ack_cannot_confirm_replacement_owner() {
    use crate::music_player::types::{OutputRouteFailureNotification, OutputRouteFailureReason, RendererOutputScope};

    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (old_zone, old_zone_handle) = Actor::spawn(
        None,
        DelayedOutputRouteFailureAckZone,
        DelayedOutputRouteFailureAckState {
            entered: entered.clone(),
            release: release.clone(),
        },
    )
    .await
    .expect("spawn delayed old Zone");
    let (replacement_zone, replacement_zone_handle) = Actor::spawn(
        None,
        DelayedOutputRouteFailureAckZone,
        DelayedOutputRouteFailureAckState {
            entered: Arc::new(Notify::new()),
            release: Arc::new(Notify::new()),
        },
    )
    .await
    .expect("spawn replacement Zone");
    let (ack_tx, mut ack_rx) = unbounded_channel();
    let (device_manager, device_manager_handle) = Actor::spawn(None, OutputRouteFailureAckRecorder, ack_tx)
        .await
        .expect("spawn DeviceManager acknowledgement recorder");
    let (zone_manager, zone_manager_handle) = Actor::spawn(None, ZoneManager, ())
        .await
        .expect("spawn ZoneManager mailbox identity");
    let mut state = ZoneManagerState::default();
    state.zones.insert("zone-a".to_string(), old_zone.clone());
    let zone_lifetime_id = ZoneLifetimeId::new();
    state.authorize_zone_lifetime("zone-a".to_string(), zone_lifetime_id);
    let old_owner = state
        .register_zone_delivery_owner("zone-a".to_string(), zone_lifetime_id)
        .expect("fresh lifetime owner");
    let notification = OutputRouteFailureNotification {
        output_scope: RendererOutputScope::local_precise(
            "zone-a".to_string(),
            zone_lifetime_id,
            DEFAULT_DEVICE_ID.to_string(),
            DEFAULT_DEVICE_ID.to_string(),
            crate::music_player::types::StreamExecutionTuple::new(Uuid::now_v7(), 1, 1),
        ),
        route_generation: 1,
        lease_id: 1,
        reason: OutputRouteFailureReason::TeardownUnproven,
    };
    let delivery = PendingZoneOutputRouteDelivery {
        epoch: ZoneDeliveryEpoch::new(),
        zone_id: "zone-a".to_string(),
        zone_lifetime_id,
        payload: ZoneOutputRouteDeliveryPayload::Fatal(notification),
    };

    assert!(super::forward_output_route_delivery(
        &mut state,
        &zone_manager,
        delivery.clone(),
        device_manager.clone(),
        0,
    ));
    tokio::time::timeout(Duration::from_millis(100), entered.notified())
        .await
        .expect("old Zone received fatal before replacement");
    state.zones.insert("zone-a".to_string(), replacement_zone.clone());
    let replacement_owner = state
        .register_zone_delivery_owner("zone-a".to_string(), zone_lifetime_id)
        .expect("actor replacement preserves lifetime");
    assert_ne!(old_owner.zone_incarnation_id, replacement_owner.zone_incarnation_id);
    release.notify_one();

    assert!(!super::consume_output_route_delivery(
        &mut state,
        ZoneOutputRouteDeliveryEnvelope {
            delivery,
            zone_incarnation_id: old_owner.zone_incarnation_id,
        },
    ));

    old_zone
        .stop_and_wait(None, Some(Duration::from_secs(1)))
        .await
        .expect("stop old Zone after late acknowledgement");
    old_zone_handle.await.expect("join old Zone after late acknowledgement");
    zone_manager
        .stop_and_wait(None, Some(Duration::from_secs(1)))
        .await
        .expect("stop ZoneManager after late acknowledgement barrier");
    zone_manager_handle
        .await
        .expect("join ZoneManager after late acknowledgement barrier");
    assert!(
        matches!(ack_rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)),
        "old Zone acknowledgement must be rejected after current owner replacement"
    );

    replacement_zone
        .stop_and_wait(None, Some(Duration::from_secs(1)))
        .await
        .expect("stop replacement Zone");
    device_manager
        .stop_and_wait(None, Some(Duration::from_secs(1)))
        .await
        .expect("stop acknowledgement recorder");
    replacement_zone_handle.await.expect("join replacement Zone");
    device_manager_handle.await.expect("join acknowledgement recorder");
}

#[test]
fn zone_delivery_lifetime_seal_rejects_late_registration_but_allows_recreate() {
    let mut state = ZoneManagerState::default();
    let deleted_lifetime = ZoneLifetimeId::new();
    state.authorize_zone_lifetime("zone-a".to_string(), deleted_lifetime);
    let owner = state
        .register_zone_delivery_owner("zone-a".to_string(), deleted_lifetime)
        .expect("fresh lifetime");
    assert!(state.seal_zone_delivery_owner("zone-a", owner));
    assert!(
        state
            .register_zone_delivery_owner("zone-a".to_string(), deleted_lifetime)
            .is_none(),
        "sealed lifetime is a permanent gate"
    );
    let recreated_lifetime = ZoneLifetimeId::new();
    state.authorize_zone_lifetime("zone-a".to_string(), recreated_lifetime);
    assert!(
        state
            .register_zone_delivery_owner("zone-a".to_string(), recreated_lifetime)
            .is_some(),
        "delete/recreate receives a new lifetime"
    );
}

#[test]
fn ordinary_added_filters_fences_per_device_without_starving_peer() {
    let lifetime = ZoneLifetimeId::new();
    let added = vec!["device-a".to_string(), "device-b".to_string()];
    let fences = HashMap::from([("device-a".to_string(), HashSet::from([lifetime]))]);

    assert_eq!(
        super::ordinary_added_for_zone(&added, &fences, lifetime),
        vec!["device-b".to_string()]
    );
}

#[tokio::test]
async fn retired_zone_lifetime_state_is_reclaimed_after_quiescence() {
    let mut state = ZoneManagerState::default();
    let (completion_tx, mut completion_rx) = unbounded_channel();
    let (device_manager, device_manager_handle) = Actor::spawn(None, OutputRouteFailureAckRecorder, completion_tx)
        .await
        .expect("spawn retirement completion recorder");
    state.device_manager = Some(device_manager.clone());
    let lifetime = ZoneLifetimeId::new();
    state.authorize_zone_lifetime("zone-a".to_string(), lifetime);
    let owner = state
        .register_zone_delivery_owner("zone-a".to_string(), lifetime)
        .expect("authorized lifetime");
    assert!(state.seal_zone_delivery_owner("zone-a", owner));
    let termination = state
        .retiring_zone_lifetimes
        .get(&lifetime)
        .expect("retirement gate")
        .clone();

    assert!(super::complete_zone_lifetime_quiescence(
        &mut state,
        termination.clone()
    ));
    tokio::time::timeout(Duration::from_millis(100), completion_rx.recv())
        .await
        .expect("first retirement completion")
        .expect("completion recorder remains alive");
    assert!(state.retiring_zone_lifetimes.is_empty());
    assert!(state.authorized_zone_lifetimes.is_empty());
    assert!(
        state
            .register_zone_delivery_owner("zone-a".to_string(), lifetime)
            .is_none(),
        "old lifetime remains rejected by the positive authorization gate"
    );
    assert!(super::complete_zone_lifetime_quiescence(&mut state, termination));
    tokio::time::timeout(Duration::from_millis(100), completion_rx.recv())
        .await
        .expect("duplicate retirement completion")
        .expect("completion recorder remains alive");
    assert!(
        state.retiring_zone_lifetimes.is_empty(),
        "duplicate quiescence is bounded"
    );
    device_manager
        .stop_and_wait(None, Some(Duration::from_secs(1)))
        .await
        .expect("stop retirement recorder");
    device_manager_handle.await.expect("join retirement recorder");
}

#[derive(Clone, Default)]
struct StartupEventCapture(Arc<std::sync::Mutex<Vec<HashMap<String, String>>>>);

struct StartupEventLayer(StartupEventCapture);

#[derive(Default)]
struct StartupEventVisitor(HashMap<String, String>);

impl Visit for StartupEventVisitor {
    fn record_str(&mut self, field: &Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }

    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.insert(field.name().to_string(), format!("{value:?}"));
    }

    fn record_u64(&mut self, field: &Field, value: u64) {
        self.0.insert(field.name().to_string(), value.to_string());
    }
}

impl<S> Layer<S> for StartupEventLayer
where
    S: Subscriber,
{
    fn on_event(&self, event: &Event<'_>, _context: Context<'_, S>) {
        let mut visitor = StartupEventVisitor::default();
        event.record(&mut visitor);
        if visitor
            .0
            .get("event")
            .is_some_and(|value| value == "zone_startup_outcome")
        {
            self.0.0.lock().expect("startup event capture lock").push(visitor.0);
        }
    }
}

fn capture_startup_events() -> (StartupEventCapture, tracing::subscriber::DefaultGuard) {
    let capture = StartupEventCapture::default();
    let subscriber = Registry::default().with(StartupEventLayer(capture.clone()));
    let guard = tracing::subscriber::set_default(subscriber);
    (capture, guard)
}

fn assert_startup_event_field_denylist(events: &[HashMap<String, String>]) {
    const DENIED: &[&str] = &[
        "media_path",
        "path",
        "track_title",
        "title",
        "device_name",
        "endpoint_id",
        "endpoint_address",
        "error",
        "raw_error",
    ];
    assert!(
        events
            .iter()
            .all(|event| DENIED.iter().all(|field| !event.contains_key(*field)))
    );
}

struct AppDbOverrideGuard {
    previous_global_db: Option<crate::db::AppDb>,
    _temp_dir: Option<tempfile::TempDir>,
}

impl AppDbOverrideGuard {
    fn install_new() -> Self {
        let temp_dir = tempfile::tempdir().expect("create isolated ZoneManager test db dir");
        let db = crate::db::AppDb::new_for_test(temp_dir.path()).expect("create isolated ZoneManager test db");
        let previous_global_db = {
            let mut global = crate::db::APP_DB.lock().expect("APP_DB Mutex poisoned");
            std::mem::replace(&mut *global, Some(db))
        };
        Self {
            previous_global_db,
            _temp_dir: Some(temp_dir),
        }
    }

    fn install_existing(db: crate::db::AppDb) -> Self {
        let previous_global_db = {
            let mut global = crate::db::APP_DB.lock().expect("APP_DB Mutex poisoned");
            std::mem::replace(&mut *global, Some(db))
        };
        Self {
            previous_global_db,
            _temp_dir: None,
        }
    }
}

impl Drop for AppDbOverrideGuard {
    fn drop(&mut self) {
        *crate::db::APP_DB.lock().expect("APP_DB Mutex poisoned") = self.previous_global_db.take();
    }
}

async fn collect_emits(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Emt>) -> Vec<Emt> {
    let mut emits = Vec::new();
    loop {
        let timeout = if emits.is_empty() {
            Duration::from_millis(300)
        } else {
            Duration::from_millis(50)
        };
        match tokio::time::timeout(timeout, rx.recv()).await {
            Ok(Some(msg)) => emits.push(msg),
            Ok(None) | Err(_) => break,
        }
    }
    emits
}

fn workspace_state(
    items: &[&str],
    current_queue_id: Option<&str>,
    last_active_queue_id: Option<&str>,
) -> PersistedZoneWorkspaceState {
    PersistedZoneWorkspaceState {
        revision: 0,
        zone_id: "zone-a".to_string(),
        items: items
            .iter()
            .map(|queue_id| PersistedZoneWorkspaceItem {
                queue_id: (*queue_id).to_string(),
            })
            .collect(),
        current_queue_id: current_queue_id.map(str::to_string),
        last_active_queue_id: last_active_queue_id.map(str::to_string),
    }
}

#[test]
#[serial]
fn restore_play_cursor_prefers_queue_playback_state_current_entry() {
    let persisted_entry_id: MusicListEntryId = Uuid::new_v4().into();
    let fallback_entry_id: MusicListEntryId = Uuid::new_v4().into();

    assert_eq!(
        super::restore_play_cursor(
            Some(&QueuePlaybackState {
                queue_id: "queue-a".to_string(),
                order_mode: Default::default(),
                current_entry_id: Some(persisted_entry_id.clone()),
                last_entry_id: None,
                shuffle_seed: None,
                shuffle_base_kind: None,
            }),
            Some(&PlayCursor::ExplicitEntry {
                entry_id: fallback_entry_id,
            })
        ),
        Some(PlayCursor::ExplicitEntry {
            entry_id: persisted_entry_id,
        })
    );
}

#[test]
#[serial]
fn restore_play_cursor_falls_back_to_zone_config_play_cursor() {
    let fallback_entry_id: MusicListEntryId = Uuid::new_v4().into();

    assert_eq!(
        super::restore_play_cursor(
            None,
            Some(&PlayCursor::ExplicitEntry {
                entry_id: fallback_entry_id.clone(),
            })
        ),
        Some(PlayCursor::ExplicitEntry {
            entry_id: fallback_entry_id,
        })
    );
}

#[test]
fn cli_playback_restore_progress_belongs_to_the_same_nonempty_entry() {
    use lianyin_share::structs::player_state::PlaybackPosition;
    let saved = PlayCursor::ExplicitEntry {
        entry_id: Uuid::new_v4().into(),
    };
    let other = PlayCursor::ExplicitEntry {
        entry_id: Uuid::new_v4().into(),
    };
    let position = PlaybackPosition {
        current_ms: 42_000,
        total_ms: 90_000,
        buffer_fill: 0.0,
    };
    for (restored, original, expected_state, expected_ms) in [
        (Some(&saved), Some(&saved), PlaybackState::Paused, Some(42_000)),
        (Some(&other), Some(&saved), PlaybackState::Stopped, None),
        (None, None, PlaybackState::Stopped, None),
    ] {
        let (state, restored_position) =
            super::restore::restore_playback_progress(restored, original, Some(&position), PlaybackState::Paused);
        assert_eq!(state, expected_state);
        assert_eq!(restored_position.map(|position| position.current_ms), expected_ms);
    }
}

#[test]
#[serial]
fn restore_normalizes_persisted_playback_state_for_silent_startup() {
    assert_eq!(
        normalized_restored_playback_state(PlaybackState::Buffering),
        PlaybackState::Stopped
    );
    assert_eq!(
        normalized_restored_playback_state(PlaybackState::Playing),
        PlaybackState::Stopped
    );
    assert_eq!(
        normalized_restored_playback_state(PlaybackState::Error),
        PlaybackState::Stopped
    );
    assert_eq!(
        normalized_restored_playback_state(PlaybackState::Pausing),
        PlaybackState::Stopped
    );
    assert_eq!(
        normalized_restored_playback_state(PlaybackState::Paused),
        PlaybackState::Paused
    );
    assert_eq!(
        normalized_restored_playback_state(PlaybackState::Stopped),
        PlaybackState::Stopped
    );
}

fn valid_queue(queue_id: &str) -> anyhow::Result<bool> {
    Ok(matches!(queue_id, "queue-a" | "queue-b" | "queue-c"))
}

#[test]
#[serial]
fn restore_workspace_prefers_workspace_current_queue() {
    let state = workspace_state(&["queue-a", "queue-b"], Some("queue-b"), Some("queue-a"));

    assert_eq!(
        select_workspace_restore_queue(Some(&state), valid_queue).expect("select current queue"),
        Some("queue-b".to_string())
    );
}

#[test]
#[serial]
fn restore_workspace_helper_returns_none_when_workspace_state_missing() {
    assert_eq!(
        select_workspace_restore_queue(None, valid_queue).expect("select missing workspace"),
        None
    );
}

#[test]
#[serial]
fn restore_workspace_invalid_current_without_last_enters_empty_workspace() {
    let state = workspace_state(&["missing", "queue-a"], Some("missing"), None);

    assert_eq!(
        select_workspace_restore_queue(Some(&state), valid_queue).expect("drop invalid queue"),
        None
    );
}

#[test]
#[serial]
fn restore_workspace_prefers_last_active_queue_when_current_queue_is_invalid() {
    let state = workspace_state(&["queue-a", "queue-b"], Some("missing"), Some("queue-a"));

    assert_eq!(
        select_workspace_restore_queue(Some(&state), valid_queue).expect("select last active queue"),
        Some("queue-a".to_string())
    );
}

#[test]
#[serial]
fn restore_workspace_unresolved_current_and_last_enter_empty_workspace() {
    let state = workspace_state(&["queue-a", "queue-b"], Some("missing"), Some("also-missing"));

    assert_eq!(
        select_workspace_restore_queue(Some(&state), valid_queue).expect("enter empty workspace"),
        None
    );
}

#[test]
#[serial]
fn restore_workspace_enters_empty_workspace_when_all_items_are_invalid() {
    let state = workspace_state(&["missing"], Some("missing"), Some("also-missing"));

    assert_eq!(
        select_workspace_restore_queue(Some(&state), valid_queue).expect("select empty workspace"),
        None
    );
}

#[test]
#[serial]
fn restore_workspace_propagates_queue_validation_error() {
    let state = workspace_state(&["queue-a"], Some("queue-a"), None);

    let error = select_workspace_restore_queue(Some(&state), |_| anyhow::bail!("queue read failed"))
        .expect_err("queue validator read failure must propagate");

    assert_eq!(error.to_string(), "queue read failed");
}

fn authority_bundle(authority: ZoneControlAuthorityState) -> CommittedAuthorityBundle {
    authority_bundle_with_revision(authority, 1)
}

fn authority_bundle_with_revision(
    authority: ZoneControlAuthorityState,
    control_authority_revision: u64,
) -> CommittedAuthorityBundle {
    CommittedAuthorityBundle {
        publication_revision: control_authority_revision,
        snapshot: ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::test_harness::zone_target("").host_endpoint_id),
            control_authority_revision,
            authority,
            summaries: Vec::new(),
        },
        committed_zone_versions: HashMap::new(),
    }
}

#[test]
#[serial]
fn restore_prefers_committed_active_authority_zone() {
    let existing = HashSet::from([DEFAULT_ZONE_ID.to_string(), "zone-a".to_string()]);

    let restored = restored_current_zone_id(
        Some(&authority_bundle(ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target("zone-a".to_string()),
        })),
        &existing,
    );

    assert_eq!(restored, "zone-a");
}

#[test]
#[serial]
fn restore_uses_frozen_last_zone_when_present() {
    let existing = HashSet::from([DEFAULT_ZONE_ID.to_string(), "zone-a".to_string()]);

    let restored = restored_current_zone_id(
        Some(&authority_bundle(ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::test_harness::zone_target("zone-a".to_string())),
        })),
        &existing,
    );

    assert_eq!(restored, "zone-a");
}

#[test]
#[serial]
fn restore_falls_back_to_default_when_committed_authority_zone_is_invalid() {
    let existing = HashSet::from([DEFAULT_ZONE_ID.to_string()]);

    let restored = restored_current_zone_id(
        Some(&authority_bundle(ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target("zone-stale".to_string()),
        })),
        &existing,
    );

    assert_eq!(restored, DEFAULT_ZONE_ID);
}

#[test]
#[serial]
fn restore_default_zone_establishes_active_authority_without_manual_switch() {
    let existing = HashSet::from([DEFAULT_ZONE_ID.to_string(), "zone-a".to_string()]);

    let restored = restored_current_zone_id(
        Some(&authority_bundle(ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target(DEFAULT_ZONE_ID.to_string()),
        })),
        &existing,
    );

    assert_eq!(restored, DEFAULT_ZONE_ID);
}

#[test]
#[serial]
fn restored_current_zone_id_does_not_revive_legacy_zone_after_authority_missing() {
    let existing = HashSet::from([DEFAULT_ZONE_ID.to_string(), "zone-a".to_string()]);

    let restored = restored_current_zone_id(
        Some(&authority_bundle_with_revision(
            ZoneControlAuthorityState::Frozen { last_target: None },
            7,
        )),
        &existing,
    );

    assert_eq!(restored, DEFAULT_ZONE_ID);
}

#[test]
#[serial]
fn restore_defaults_to_default_zone_without_committed_authority_seed() {
    let existing = HashSet::from([DEFAULT_ZONE_ID.to_string(), "zone-a".to_string()]);

    let restored = restored_current_zone_id(None, &existing);

    assert_eq!(restored, DEFAULT_ZONE_ID);
}

#[test]
#[serial]
fn restore_defaults_to_default_zone_when_no_authority_and_any_existing_zones() {
    let existing = HashSet::from([
        DEFAULT_ZONE_ID.to_string(),
        "zone-a".to_string(),
        "zone-stale".to_string(),
    ]);

    let restored = restored_current_zone_id(None, &existing);

    assert_eq!(restored, DEFAULT_ZONE_ID);
}

#[test]
#[serial]
fn rebuild_authority_bundle_auto_activates_first_zone_without_committed_seed() {
    let _app_db = AppDbOverrideGuard::install_new();
    let zone_id = format!("zone-bootstrap-{}", Uuid::new_v4());
    let zone_configs = vec![ZoneConfig {
        mixing: Default::default(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: Default::default(),
        id: zone_id.clone(),
        name: "Zone Bootstrap".to_string(),
        device_ids: vec![],
        remote_device_relations: vec![],
        collaboration: Default::default(),
        transport_preference: ZoneTransportPreference::Raw,
        source_preference: Default::default(),
        volume: 1.0,
        loop_mode: Default::default(),
        playback_position: Default::default(),
        playback_state: Default::default(),
        play_cursor: None,
        workspace_state: None,
        sort_order: 1,
        manual_delay_ms: 0.0,
    }];

    let (rebuilt, _) = rebuild_committed_authority_bundle(
        &zone_configs,
        None,
        &HashMap::new(),
        AuthorityRebuildPolicy::PreserveSurvivingOwnerSummaries,
        crate::test_harness::zone_target("").host_endpoint_id,
        None,
    )
    .unwrap();

    // Without committed seed, first zone in roster is auto-activated as authority.
    assert_eq!(
        rebuilt.snapshot.authority,
        ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target(zone_id.clone())
        }
    );
    assert_eq!(rebuilt.snapshot.summaries.len(), 1);
    assert_eq!(rebuilt.snapshot.summaries[0].zone_id, zone_id);
}

#[test]
#[serial]
fn rebuild_authority_bundle_keeps_active_seed_when_zone_in_roster_regardless_of_sync_state() {
    let _app_db = AppDbOverrideGuard::install_new();
    let zone_id = format!("zone-bootstrap-{}", Uuid::new_v4());
    let zone_configs = vec![ZoneConfig {
        mixing: Default::default(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: Default::default(),
        id: zone_id.clone(),
        name: "Zone Bootstrap".to_string(),
        device_ids: vec![],
        remote_device_relations: vec![],
        collaboration: Default::default(),
        transport_preference: ZoneTransportPreference::Pcm,
        source_preference: Default::default(),
        volume: 1.0,
        loop_mode: Default::default(),
        playback_position: Default::default(),
        playback_state: Default::default(),
        play_cursor: None,
        workspace_state: None,
        sort_order: 1,
        manual_delay_ms: 0.0,
    }];

    crate::db::AppDb::get()
        .save_committed_zone_sync_snapshot(&crate::music_player::types::CommittedZoneSyncSnapshot {
            snapshot: ZoneSyncSnapshot {
                audio_path: None,
                zone_id: zone_id.clone(),
                snapshot_version: 7,
                transport_preference: ZoneTransportPreference::Pcm,
                source_preference: Default::default(),
                execution_active: true,
                sync_failure: None,
                sync_state: ZoneSyncState::Disabled,
                participants: Vec::new(),
                excluded_devices: Vec::new(),
                capability: Default::default(),
                out_of_sync_devices: Vec::new(),
                max_deviation_ms: None,
            },
            participant_epochs: HashMap::new(),
        })
        .unwrap();

    let (rebuilt, _) = rebuild_committed_authority_bundle(
        &zone_configs,
        Some(&authority_bundle(ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target(zone_id.clone()),
        })),
        &HashMap::new(),
        AuthorityRebuildPolicy::PreserveSurvivingOwnerSummaries,
        crate::test_harness::zone_target("").host_endpoint_id,
        None,
    )
    .unwrap();

    // Active stays Active when zone is in roster, even when sync_state is Disabled.
    // can_accept_controls only gates transport/volume, not zone switching.
    assert_eq!(
        rebuilt.snapshot.authority,
        ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target(zone_id.clone())
        }
    );
    assert_eq!(rebuilt.snapshot.control_authority_revision, 1);
}

#[test]
#[serial]
fn rebuild_authority_bundle_keeps_revision_when_snapshot_fingerprint_is_unchanged() {
    let _app_db = AppDbOverrideGuard::install_new();
    let zone_id = format!("zone-revision-stable-{}", Uuid::new_v4());
    let zone_configs = vec![ZoneConfig {
        mixing: Default::default(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: Default::default(),
        id: zone_id.clone(),
        name: "Zone Revision Stable".to_string(),
        device_ids: vec![],
        remote_device_relations: vec![],
        collaboration: Default::default(),
        transport_preference: ZoneTransportPreference::Raw,
        source_preference: Default::default(),
        volume: 1.0,
        loop_mode: Default::default(),
        playback_position: Default::default(),
        playback_state: Default::default(),
        play_cursor: None,
        workspace_state: None,
        sort_order: 1,
        manual_delay_ms: 0.0,
    }];

    crate::db::AppDb::get()
        .save_committed_zone_sync_snapshot(&crate::music_player::types::CommittedZoneSyncSnapshot {
            snapshot: ZoneSyncSnapshot {
                audio_path: None,
                zone_id: zone_id.clone(),
                snapshot_version: 3,
                transport_preference: ZoneTransportPreference::Raw,
                source_preference: Default::default(),
                execution_active: true,
                sync_failure: None,
                sync_state: ZoneSyncState::Disabled,
                participants: Vec::new(),
                excluded_devices: Vec::new(),
                capability: Default::default(),
                out_of_sync_devices: Vec::new(),
                max_deviation_ms: None,
            },
            participant_epochs: HashMap::new(),
        })
        .unwrap();

    let (first, _) = rebuild_committed_authority_bundle(
        &zone_configs,
        None,
        &HashMap::new(),
        AuthorityRebuildPolicy::PreserveSurvivingOwnerSummaries,
        crate::test_harness::zone_target("").host_endpoint_id,
        None,
    )
    .unwrap();
    let (rebuilt, _) = rebuild_committed_authority_bundle(
        &zone_configs,
        Some(&first),
        &HashMap::new(),
        AuthorityRebuildPolicy::PreserveSurvivingOwnerSummaries,
        crate::test_harness::zone_target("").host_endpoint_id,
        None,
    )
    .unwrap();

    assert_eq!(
        rebuilt.snapshot.control_authority_revision,
        first.snapshot.control_authority_revision
    );
}

#[test]
#[serial]
fn control_authority_restore_reconciles_missing_and_orphan_summaries_fail_closed() {
    let _app_db = AppDbOverrideGuard::install_new();
    let survivor_id = format!("zone-rebuild-survivor-{}", Uuid::new_v4());
    let missing_id = format!("zone-rebuild-missing-{}", Uuid::new_v4());
    let orphan_id = format!("zone-rebuild-orphan-{}", Uuid::new_v4());
    let mut survivor = test_zone_config(
        &survivor_id,
        vec!["device-a".to_string()],
        ZoneTransportPreference::Pcm,
        1,
    );
    survivor.playback_state = PlaybackState::Paused;
    let missing = test_zone_config(
        &missing_id,
        vec!["device-b".to_string()],
        ZoneTransportPreference::Pcm,
        2,
    );
    let committed_sync = CommittedZoneSyncSnapshot {
        snapshot: ZoneSyncSnapshot {
            audio_path: None,
            zone_id: survivor_id.clone(),
            snapshot_version: 3,
            transport_preference: ZoneTransportPreference::Pcm,
            source_preference: Default::default(),
            execution_active: false,
            sync_failure: None,
            sync_state: ZoneSyncState::Frozen,
            participants: Vec::new(),
            excluded_devices: Vec::new(),
            capability: ZoneCapabilitySnapshot {
                eligible_device_ids: vec!["device-a".to_string()],
                supports_precise_sync: true,
                has_remote_participants: false,
            },
            out_of_sync_devices: Vec::new(),
            max_deviation_ms: None,
        },
        participant_epochs: HashMap::new(),
    };
    let mut previous = authority_bundle(ZoneControlAuthorityState::Active {
        target: crate::test_harness::zone_target(survivor_id.clone()),
    });
    previous.snapshot.summaries = vec![
        ZoneAuthoritySummary {
            zone_id: survivor_id.clone(),

            sync_state: ZoneSyncState::Locked,
            snapshot_version: Some(3),
            can_accept_controls: true,
            is_available: true,
        },
        ZoneAuthoritySummary {
            zone_id: orphan_id.clone(),

            sync_state: ZoneSyncState::Disabled,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        },
    ];
    let (rebuilt, _) = rebuild_committed_authority_bundle(
        &[survivor, missing],
        Some(&previous),
        &HashMap::from([(survivor_id.clone(), committed_sync)]),
        AuthorityRebuildPolicy::ResetRuntimeSummaries,
        crate::test_harness::zone_target("").host_endpoint_id,
        None,
    )
    .expect("rebuild authority");
    let survivor = rebuilt
        .snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == survivor_id)
        .expect("survivor baseline");
    let missing = rebuilt
        .snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == missing_id)
        .expect("missing baseline");
    assert!(!survivor.is_available && !survivor.can_accept_controls);
    assert!(!missing.is_available && !missing.can_accept_controls);
    assert!(
        rebuilt
            .snapshot
            .summaries
            .iter()
            .all(|summary| summary.zone_id != orphan_id)
    );
}

#[test]
#[serial]
fn control_authority_startup_restore_resets_persisted_runtime_summaries_fail_closed() {
    let _app_db = AppDbOverrideGuard::install_new();
    let db = crate::db::AppDb::get();
    let original_configs = db.get_all_zone_configs().expect("load original zone configs");
    let zone_id = format!("zone-startup-order-{}", Uuid::new_v4());
    let owner_summary = ZoneAuthoritySummary {
        zone_id: zone_id.clone(),

        sync_state: ZoneSyncState::Frozen,
        snapshot_version: Some(8),
        can_accept_controls: true,
        is_available: true,
    };
    let mut previous = authority_bundle(ZoneControlAuthorityState::Active {
        target: crate::test_harness::zone_target(zone_id.clone()),
    });
    previous.snapshot.summaries = vec![owner_summary.clone()];
    previous.committed_zone_versions = HashMap::from([(zone_id.clone(), 8)]);
    db.save_committed_authority_bundle(&previous)
        .expect("seed previous runtime authority");
    let mut startup_configs = original_configs.clone();
    startup_configs.push(test_zone_config(
        &zone_id,
        vec!["device-a".to_string()],
        ZoneTransportPreference::Pcm,
        901,
    ));

    let (reset, _) = begin_startup_authority_admission(&startup_configs).expect("persist startup reset before restore");
    let baseline = reset
        .snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == zone_id)
        .expect("startup reset should create fail-closed baseline");
    assert!(!baseline.is_available && !baseline.can_accept_controls);
    assert_ne!(baseline, &owner_summary);

    begin_startup_authority_admission(&original_configs).expect("restore original startup topology");
}

#[test]
fn control_authority_topology_preserves_surviving_owner_summaries() {
    let survivor = "zone-survivor".to_string();
    let mut previous = authority_bundle(ZoneControlAuthorityState::Active {
        target: crate::test_harness::zone_target(survivor.clone()),
    });
    previous.snapshot.summaries = vec![ZoneAuthoritySummary {
        zone_id: survivor.clone(),

        sync_state: ZoneSyncState::Disabled,
        snapshot_version: Some(3),
        can_accept_controls: true,
        is_available: true,
    }];
    let configs = vec![
        test_zone_config(&survivor, Vec::new(), ZoneTransportPreference::Raw, 1),
        test_zone_config("zone-new", Vec::new(), ZoneTransportPreference::Raw, 2),
    ];

    let (rebuilt, _) = rebuild_committed_authority_bundle(
        &configs,
        Some(&previous),
        &HashMap::new(),
        AuthorityRebuildPolicy::PreserveSurvivingOwnerSummaries,
        crate::test_harness::zone_target("").host_endpoint_id,
        None,
    )
    .expect("rebuild topology authority");
    assert!(rebuilt.snapshot.summaries.iter().any(|summary| {
        summary.zone_id == survivor && summary.snapshot_version == Some(3) && summary.can_accept_controls
    }));
    let added = rebuilt
        .snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == "zone-new")
        .expect("new zone baseline");
    assert!(!added.can_accept_controls);
}

#[derive(Clone)]
struct QueryZoneActor {
    playback_state: PlaybackState,
    current_track: Option<TrackInfo>,
    volume: f32,
    devices: Vec<String>,
    stall_on_query: bool,
    membership_ack_delay: Option<Duration>,
    membership_error: Option<PreciseCommitError>,
}

#[ractor::async_trait]
impl Actor for QueryZoneActor {
    type Msg = ZoneMessage;
    type State = Self;
    type Arguments = Self;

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
        if state.stall_on_query {
            match message {
                ZoneMessage::GetPlaybackState(reply) => {
                    tokio::time::sleep(LIVE_ZONE_QUERY_TIMEOUT + Duration::from_millis(50)).await;
                    let _ = reply.send(state.playback_state);
                }
                ZoneMessage::GetCurrentTrack(reply) => {
                    tokio::time::sleep(LIVE_ZONE_QUERY_TIMEOUT + Duration::from_millis(50)).await;
                    let _ = reply.send(state.current_track.clone());
                }
                ZoneMessage::GetVolume(reply) => {
                    tokio::time::sleep(LIVE_ZONE_QUERY_TIMEOUT + Duration::from_millis(50)).await;
                    let _ = reply.send(state.volume);
                }
                ZoneMessage::ListDevices(reply) => {
                    tokio::time::sleep(LIVE_ZONE_QUERY_TIMEOUT + Duration::from_millis(50)).await;
                    let _ = reply.send(state.devices.clone());
                }
                _ => {}
            }
            return Ok(());
        }

        match message {
            ZoneMessage::GetPlaybackState(reply) => {
                let _ = reply.send(state.playback_state);
            }
            ZoneMessage::GetCurrentTrack(reply) => {
                let _ = reply.send(state.current_track.clone());
            }
            ZoneMessage::GetVolume(reply) => {
                let _ = reply.send(state.volume);
            }
            ZoneMessage::ListDevices(reply) => {
                let _ = reply.send(state.devices.clone());
            }
            ZoneMessage::AddDevice { device_id, reply } => {
                if let Some(delay) = state.membership_ack_delay {
                    tokio::time::sleep(delay).await;
                }
                if let Some(error) = state.membership_error.clone() {
                    let _ = reply.send(Err(error));
                    return Ok(());
                }
                if !state.devices.contains(&device_id) {
                    state.devices.push(device_id);
                }
                let _ = reply.send(Ok(()));
            }
            ZoneMessage::ReconcileAttachedDevice { reply, .. } => {
                let _ = reply.send(Ok(()));
            }
            ZoneMessage::RemoveDevice { device_id, reply } => {
                if let Some(delay) = state.membership_ack_delay {
                    tokio::time::sleep(delay).await;
                }
                if let Some(error) = state.membership_error.clone() {
                    let _ = reply.send(Err(error));
                    return Ok(());
                }
                state.devices.retain(|existing| existing != &device_id);
                let _ = reply.send(Ok(()));
            }
            _ => {}
        }

        Ok(())
    }
}

async fn spawn_query_zone_actor(args: QueryZoneActor) -> ActorRef<ZoneMessage> {
    let actor_impl = args.clone();
    let (actor_ref, _) = Actor::spawn(None, actor_impl, args)
        .await
        .expect("spawn query zone actor");
    actor_ref
}

fn terminal_zone_ids(ids: &[&str]) -> HashSet<String> {
    ids.iter().map(|id| (*id).to_string()).collect()
}

#[test]
fn zone_startup_load_missing_current_selects_only_converged_default() {
    let missing = "missing-current".to_string();
    assert_eq!(
        super::select_converged_current_zone(Some(&missing), &terminal_zone_ids(&[DEFAULT_ZONE_ID, "zone-b"]),),
        Some(DEFAULT_ZONE_ID.to_string())
    );
}

#[tokio::test]
#[serial]
async fn zone_startup_load_missing_current_and_default_returns_unconverged() {
    let missing = "missing-current".to_string();
    assert_eq!(
        super::select_converged_current_zone(Some(&missing), &terminal_zone_ids(&["zone-b"])),
        None
    );

    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _db = AppDbOverrideGuard::install_new();
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(
            DEFAULT_ZONE_ID,
            Vec::new(),
            ZoneTransportPreference::Raw,
            0,
        ))
        .expect("seed default config");
    crate::db::AppDb::get()
        .save_committed_authority_bundle(&authority_bundle(ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target(DEFAULT_ZONE_ID.to_string()),
        }))
        .expect("seed active authority before failed runtime read");
    let device_manager = spawn_restore_test_device_manager().await;
    device_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("terminate DeviceManager before initial read");
    let (startup_events, _startup_event_guard) = capture_startup_events();
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ())
        .await
        .expect("spawn production ZoneManager");
    let failure = call!(zone_manager, |reply| ZoneManagerMessage::LoadZones {
        device_manager: device_manager.clone(),
        reply,
    })
    .expect("LoadZones failure reply")
    .expect_err("closed DeviceManager initial read fails startup");
    assert_eq!(
        failure.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::Retryable
    );
    assert_eq!(failure.stage, "device_manager_initial_read");
    let frozen = crate::db::AppDb::get()
        .get_committed_authority_bundle()
        .expect("read fail-closed authority")
        .expect("fail-closed authority exists");
    assert!(matches!(
        frozen.snapshot.authority,
        ZoneControlAuthorityState::Frozen { .. }
    ));
    let events = startup_events.0.lock().expect("startup event capture lock");
    let unconverged = events
        .iter()
        .find(|event| event.get("outcome").is_some_and(|value| value == "unconverged"))
        .expect("capture unconverged startup event");
    assert_eq!(
        unconverged.get("stage").map(String::as_str),
        Some("device_manager_initial_read")
    );
    assert_startup_event_field_denylist(&events);
    drop(events);
    zone_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop ZoneManager");
}

#[tokio::test]
#[serial]
async fn zone_startup_load_retry_waits_for_prior_actors_and_reconciles_fresh() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _db = AppDbOverrideGuard::install_new();
    let zone_a = DEFAULT_ZONE_ID.to_string();
    let zone_b = "startup-retry-blocked".to_string();
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(&zone_a, Vec::new(), ZoneTransportPreference::Raw, 0))
        .expect("seed first committed zone");
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(&zone_b, Vec::new(), ZoneTransportPreference::Raw, 1))
        .expect("seed blocked zone");
    crate::db::AppDb::get()
        .save_committed_authority_bundle(&authority_bundle(ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target(zone_a.clone()),
        }))
        .expect("seed first-attempt authority");
    let barrier = Arc::new(StartupEligibilityBarrier::for_zone(zone_b.clone()));
    let device_manager = spawn_barrier_restore_device_manager(barrier.clone()).await;
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ())
        .await
        .expect("spawn production ZoneManager");
    zone_manager
        .cast(ZoneManagerMessage::SetTestForceStartupFinalizeFailure { enabled: true })
        .expect("force first attempt final commit failure");
    let (zone_probe_tx, mut zone_probe_rx) = unbounded_channel();
    zone_manager
        .cast(ZoneManagerMessage::SetTestStartupZoneProbe { sender: zone_probe_tx })
        .expect("install startup Zone probe");

    let load_manager = zone_manager.clone();
    let load_device_manager = device_manager.clone();
    let load = tokio::spawn(async move {
        call!(load_manager, |reply| ZoneManagerMessage::LoadZones {
            device_manager: load_device_manager,
            reply,
        })
    });
    tokio::time::timeout(Duration::from_secs(10), barrier.second_reached.notified())
        .await
        .expect("blocked Zone reaches eligibility barrier");
    let first_zone = tokio::time::timeout(Duration::from_secs(10), zone_probe_rx.recv())
        .await
        .expect("first Zone probe arrives")
        .expect("first Zone committed before barrier");
    barrier.release_second.notify_one();
    let failure = tokio::time::timeout(Duration::from_secs(10), load)
        .await
        .expect("first LoadZones completes after rollback")
        .expect("join first LoadZones")
        .expect("first LoadZones reply")
        .expect_err("forced final commit remains retryable");
    let second_zone = tokio::time::timeout(Duration::from_secs(10), zone_probe_rx.recv())
        .await
        .expect("second Zone owner outcome probe arrives")
        .expect("second Zone commits before forced final failure");
    assert_eq!(
        failure.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::Retryable
    );
    assert_eq!(first_zone.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(second_zone.get_status(), ractor::ActorStatus::Stopped);

    crate::db::AppDb::get()
        .delete_zone_config(zone_b.clone())
        .expect("remove stale retry fact");
    let fresh_zone = "startup-retry-fresh".to_string();
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(
            &fresh_zone,
            Vec::new(),
            ZoneTransportPreference::Raw,
            2,
        ))
        .expect("persist facts changed after prior actors terminated");
    zone_manager
        .cast(ZoneManagerMessage::SetTestForceStartupFinalizeFailure { enabled: false })
        .expect("allow retry final commit");
    tokio::time::timeout(Duration::from_secs(10), async {
        call!(zone_manager, |reply| ZoneManagerMessage::LoadZones {
            device_manager: device_manager.clone(),
            reply,
        })
    })
    .await
    .expect("retry LoadZones completes")
    .expect("retry LoadZones reply")
    .expect("retry converges from fresh facts");
    let zones = call!(zone_manager, ZoneManagerMessage::ListZones).expect("list retry zones");
    assert!(zones.iter().any(|zone| zone.id == fresh_zone));
    assert!(zones.iter().all(|zone| zone.id != zone_b));

    zone_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop ZoneManager");
    device_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop DeviceManager");
}

#[tokio::test]
#[serial]
async fn zone_startup_load_stop_timeout_forces_termination_and_blocks_same_manager_retry() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let first_db = AppDbOverrideGuard::install_new();

    // Subcase 1: a bounded spawn/pre_start timeout cancels in place and leaves no orphan.
    let zone_id = DEFAULT_ZONE_ID.to_string();
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(&zone_id, Vec::new(), ZoneTransportPreference::Raw, 0))
        .expect("seed Zone whose pre_start will block");
    let device_manager = spawn_restore_test_device_manager().await;
    let pre_start_guard = crate::music_player::actors::zone::install_pre_start_test_gate();
    let pre_start_gate = pre_start_guard.gate();
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ())
        .await
        .expect("spawn production ZoneManager");
    let load_manager = zone_manager.clone();
    let load_device_manager = device_manager.clone();
    let mut load = tokio::spawn(async move {
        call!(load_manager, |reply| ZoneManagerMessage::LoadZones {
            device_manager: load_device_manager,
            reply,
        })
    });
    tokio::time::timeout(Duration::from_secs(2), pre_start_gate.wait_until_entered())
        .await
        .expect("production LoadZones reaches blocked Zone pre_start");
    let bounded = tokio::time::timeout(Duration::from_secs(7), &mut load).await;
    let failure = match bounded {
        Ok(joined) => joined
            .expect("join bounded production LoadZones")
            .expect("bounded LoadZones reply")
            .expect_err("blocked Zone spawn remains a typed startup failure"),
        Err(_) => {
            pre_start_gate.release();
            let _ = tokio::time::timeout(Duration::from_secs(2), &mut load).await;
            zone_manager.stop(None);
            device_manager.stop(None);
            panic!("production LoadZones did not bound a blocked Zone spawn");
        }
    };
    tokio::time::timeout(Duration::from_secs(1), pre_start_gate.wait_until_cancelled())
        .await
        .expect("timed-out spawn future is cancelled in place");
    assert_eq!(
        failure.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::Retryable
    );
    assert_eq!(failure.stage, "spawn_zone_timeout");
    assert!(
        ractor::registry::where_is(format!("zone_{zone_id}")).is_none(),
        "timed-out pre_start must not leave a registered orphan actor"
    );
    zone_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop ZoneManager after bounded spawn failure");
    device_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop DeviceManager after bounded spawn failure");
    drop(pre_start_guard);
    drop(first_db);

    // Subcase 2: a registered Zone whose graceful cleanup times out is killed and
    // proven Stopped before the failure reply; the same manager is then terminal.
    let _registered_db = AppDbOverrideGuard::install_new();
    let registered_zone_id = format!("startup-registered-force-kill-{}", uuid::Uuid::now_v7());
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(
            &registered_zone_id,
            Vec::new(),
            ZoneTransportPreference::Raw,
            0,
        ))
        .expect("seed registered Zone cleanup fixture");
    let registered_device_manager = spawn_restore_test_device_manager().await;
    let (registered_manager, _) = Actor::spawn(None, ZoneManager, ())
        .await
        .expect("spawn ZoneManager for registered cleanup");
    registered_manager
        .cast(ZoneManagerMessage::SetTestStartupCleanupBehavior {
            force_graceful_timeout: true,
            force_kill_timeout: false,
        })
        .expect("force graceful timeout with proven kill");
    registered_manager
        .cast(ZoneManagerMessage::SetTestForceStartupFailureAfterZoneRegistration { enabled: true })
        .expect("fail immediately after startup Zone registration");
    let forced_kill_entered = Arc::new(Notify::new());
    let forced_kill_release = Arc::new(Notify::new());
    registered_manager
        .cast(ZoneManagerMessage::SetTestStartupForcedKillGate {
            entered: forced_kill_entered.clone(),
            release: forced_kill_release.clone(),
        })
        .expect("install forced-kill cleanup barrier");
    let registered_latch = call!(registered_manager, ZoneManagerMessage::GetStartupFatalCleanupLatch)
        .expect("apply cleanup seams before LoadZones");
    let load_manager = registered_manager.clone();
    let load_device_manager = registered_device_manager.clone();
    let mut registered_load = tokio::spawn(async move {
        call!(load_manager, |reply| ZoneManagerMessage::LoadZones {
            device_manager: load_device_manager,
            reply,
        })
    });
    tokio::select! {
        entered = tokio::time::timeout(Duration::from_secs(10), forced_kill_entered.notified()) => {
            entered.expect("registered Zone cleanup reaches forced-kill barrier");
        }
        completed = &mut registered_load => {
            let failure = completed
                .expect("join early registered cleanup LoadZones")
                .expect("early registered cleanup LoadZones reply")
                .expect_err("registered cleanup LoadZones must not succeed before forced-kill barrier");
            panic!(
                "registered cleanup LoadZones completed before forced-kill barrier: kind={:?}, stage={}",
                failure.kind,
                failure.stage,
            );
        }
    }
    let attempt_zones = registered_latch.seal_and_snapshot_zone_children();
    assert!(
        !attempt_zones.is_empty(),
        "forced cleanup must own a registered attempt Zone graph"
    );
    assert!(
        !registered_load.is_finished(),
        "LoadZones failure reply must wait until every attempt Zone is proven Stopped"
    );
    forced_kill_release.notify_one();
    let forced_failure = tokio::time::timeout(Duration::from_secs(10), &mut registered_load)
        .await
        .expect("forced cleanup LoadZones completes after child termination")
        .expect("join forced cleanup LoadZones")
        .expect("forced cleanup LoadZones reply")
        .expect_err("forced cleanup remains a typed fatal startup failure");
    assert_eq!(
        forced_failure.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::CleanupBlocked
    );
    assert_eq!(forced_failure.stage, "registered_zone_cleanup");
    assert!(
        attempt_zones
            .iter()
            .all(|zone| zone.get_status() == ractor::ActorStatus::Stopped),
        "failure reply must follow proof that every registered attempt Zone is Stopped"
    );

    let retry_failure = call!(registered_manager, |reply| ZoneManagerMessage::LoadZones {
        device_manager: registered_device_manager.clone(),
        reply,
    })
    .expect("same-manager retry reply")
    .expect_err("CleanupBlocked manager rejects in-process retry");
    assert_eq!(
        retry_failure.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::CleanupBlocked
    );
    assert_eq!(retry_failure.stage, "admission");
    registered_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop CleanupBlocked ZoneManager");
    registered_device_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop registered cleanup DeviceManager");
    drop(_registered_db);

    // Subcase 3: the primary spawn deadline may win just before pre_start
    // completes. Cleanup classification must include that late child instead
    // of consulting the still-empty manager maps and returning Retryable.
    let _race_db = AppDbOverrideGuard::install_new();
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(
            DEFAULT_ZONE_ID,
            Vec::new(),
            ZoneTransportPreference::Raw,
            0,
        ))
        .expect("seed spawn-timeout race fixture");
    let race_device_manager = spawn_restore_test_device_manager().await;
    let race_pre_start_guard = crate::music_player::actors::zone::install_pre_start_test_gate();
    let race_pre_start_gate = race_pre_start_guard.gate();
    let (race_manager, _) = Actor::spawn(None, ZoneManager, ())
        .await
        .expect("spawn ZoneManager for timeout-success race");
    race_manager
        .cast(ZoneManagerMessage::SetTestStartupCleanupBehavior {
            force_graceful_timeout: true,
            force_kill_timeout: false,
        })
        .expect("force late child cleanup through proven kill");
    let race_timeout_entered = Arc::new(Notify::new());
    let race_timeout_release = Arc::new(Notify::new());
    race_manager
        .cast(ZoneManagerMessage::SetTestStartupSpawnTimeoutRaceGate {
            entered: race_timeout_entered.clone(),
            release: race_timeout_release.clone(),
        })
        .expect("install timeout-success race barrier");
    let race_load_manager = race_manager.clone();
    let race_load_device_manager = race_device_manager.clone();
    let race_load = tokio::spawn(async move {
        call!(race_load_manager, |reply| ZoneManagerMessage::LoadZones {
            device_manager: race_load_device_manager,
            reply,
        })
    });
    tokio::time::timeout(Duration::from_secs(2), race_pre_start_gate.wait_until_entered())
        .await
        .expect("race Zone reaches pre_start gate");
    tokio::time::timeout(Duration::from_secs(10), race_timeout_entered.notified())
        .await
        .expect("primary spawn timeout reaches race barrier");
    race_pre_start_gate.release();
    tokio::time::timeout(Duration::from_secs(2), race_pre_start_gate.wait_until_completed())
        .await
        .expect("pre_start completes before timeout cleanup resumes");
    race_timeout_release.notify_one();
    let race_failure = tokio::time::timeout(Duration::from_secs(10), race_load)
        .await
        .expect("timeout-success race returns after cleanup proof")
        .expect("join timeout-success race LoadZones")
        .expect("timeout-success race LoadZones reply")
        .expect_err("forced cleanup after timeout-success race is terminal");
    assert_eq!(
        race_failure.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::CleanupBlocked
    );
    assert_eq!(race_failure.stage, "spawn_zone_timeout");
    assert!(ractor::registry::where_is(format!("zone_{DEFAULT_ZONE_ID}")).is_none());
    let race_retry = call!(race_manager, |reply| ZoneManagerMessage::LoadZones {
        device_manager: race_device_manager.clone(),
        reply,
    })
    .expect("timeout-success same-manager retry reply")
    .expect_err("forced timeout-success cleanup blocks same-manager retry");
    assert_eq!(
        race_retry.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::CleanupBlocked
    );
    race_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop timeout-success ZoneManager");
    race_device_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop timeout-success DeviceManager");
    drop(race_pre_start_guard);
}

#[tokio::test]
#[serial]
async fn zone_startup_cleanup_blocked_rolls_back_actor_graph_and_exposes_exit_only() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let data_dir = tempfile::tempdir().expect("create ActivatedRuntime test data dir");
    let storage = crate::lifecycle::storage::StorageOwner::new_for_test(data_dir.path().to_path_buf())
        .expect("create isolated ActivatedRuntime storage");
    let _global_db = AppDbOverrideGuard::install_existing(storage.app_db().clone());
    storage
        .app_db()
        .save_zone_config(test_zone_config(
            DEFAULT_ZONE_ID,
            Vec::new(),
            ZoneTransportPreference::Raw,
            0,
        ))
        .expect("seed production startup Zone");
    let post_stop_guard = crate::music_player::actors::zone::install_post_stop_test_gate();
    let post_stop_gate = post_stop_guard.gate();
    let (graph_receiver, mut zone_receiver, mut shutdown_probe) =
        crate::lifecycle::activated::install_cleanup_blocked_startup_test_control(storage.app_db(), None);
    let (emit_tx, _emit_rx) = unbounded_channel();
    let (_ivk_tx, ivk_rx) = tokio::sync::mpsc::channel(1);

    let mut start = tokio::spawn(async move {
        crate::lifecycle::activated::ActivatedRuntime::start(crate::lifecycle::activated::ActivatedRuntimeInput {
            storage,
            phase: crate::lifecycle::activated::ActivatedPhase::new(),
            emit_tx,
            ivk_rx,
            commercial_warning_presentation:
                crate::lifecycle::activation_coordinator::CommercialWarningPresentation::Silent,
            activation_generation: 1,
        })
        .await
    });

    let graph = graph_receiver.await.expect("capture production controller actor graph");
    let zone = zone_receiver
        .recv()
        .await
        .expect("capture production startup Zone child");
    if tokio::time::timeout(Duration::from_secs(3), post_stop_gate.wait_until_entered())
        .await
        .is_err()
    {
        post_stop_gate.release();
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut start).await;
        panic!("Supervisor did not take ownership of the delayed Zone child shutdown");
    }
    assert!(
        !start.is_finished(),
        "ActivatedRuntime::start returned before the delayed Zone child terminated"
    );
    let mut shutdown_events = Vec::new();
    while shutdown_events.len() < 6 {
        let event = tokio::time::timeout(Duration::from_secs(2), shutdown_probe.recv())
            .await
            .expect("Supervisor shutdown progress remains observable")
            .expect("Supervisor shutdown probe remains open");
        shutdown_events.push(event);
        if shutdown_events.contains(&"device_manager_kill_failed")
            && shutdown_events.contains(&"source_manager_cleanup_started")
            && shutdown_events.contains(&"zone_manager_stopped_before_child_snapshot")
            && shutdown_events.contains(&"zone_child_snapshot_sealed")
        {
            break;
        }
    }
    assert!(shutdown_events.contains(&"device_manager_kill_failed"));
    let manager_stopped_index = shutdown_events
        .iter()
        .position(|event| *event == "zone_manager_stopped_before_child_snapshot")
        .expect("ZoneManager stop proof precedes child snapshot");
    let snapshot_index = shutdown_events
        .iter()
        .position(|event| *event == "zone_child_snapshot_sealed")
        .expect("Zone child registry snapshot is sealed");
    assert!(manager_stopped_index < snapshot_index);
    let (late_child, _) = Actor::spawn(None, RestoreTestDeviceManager, ())
        .await
        .expect("spawn late child registration probe");
    assert!(
        !graph.4.register_zone_child(late_child.get_cell()),
        "a child registered after the stable shutdown snapshot must be rejected"
    );
    let late_abort_fence = crate::music_player::types::ZoneStartupAbortFence::default();
    assert!(
        super::cleanup_rejected_zone_child(late_child.get_cell(), &late_abort_fence, &graph.4, true, true).await
            == super::StartupCleanupOutcome::Unresolved,
        "a rejected late child with unproven stop+kill must enter fatal ownership"
    );
    assert_ne!(late_child.get_status(), ractor::ActorStatus::Stopped);
    assert!(
        shutdown_events.contains(&"source_manager_cleanup_started"),
        "a manager kill failure must not skip cleanup of the remaining managers"
    );
    post_stop_gate.release();
    while !shutdown_events.contains(&"shutdown_proof_blocked") {
        shutdown_events.push(
            tokio::time::timeout(Duration::from_secs(2), shutdown_probe.recv())
                .await
                .expect("Supervisor exposes pending shutdown proof")
                .expect("Supervisor shutdown proof probe remains open"),
        );
    }
    assert!(
        !start.is_finished(),
        "ActivatedRuntime::start must remain pending while Supervisor proof is unresolved"
    );
    let (recovery_probe, _recovery_events) = unbounded_channel();
    graph
        .0
        .cast(SupervisorMessage::SetTestShutdownBehavior {
            force_device_manager_graceful_timeout: false,
            force_device_manager_kill_failure: false,
            force_device_manager_proof_failure: false,
            probe: recovery_probe,
        })
        .expect("restore Supervisor shutdown proof");
    let error = match start.await.expect("join ActivatedRuntime startup") {
        Ok(_) => panic!("forced production startup cleanup remains blocking"),
        Err(error) => error,
    };
    assert!(matches!(
        &error,
        crate::lifecycle::activated::ActivatedRuntimeStartError::Runtime { retry: None, .. }
    ));
    let startup_failure = match &error {
        crate::lifecycle::activated::ActivatedRuntimeStartError::Runtime { error, .. } => error
            .downcast_ref::<crate::music_player::types::ZoneStartupLoadFailure>()
            .expect("ActivatedRuntime preserves typed Zone startup failure"),
        _ => panic!("cleanup-blocked Zone startup remains a runtime failure"),
    };
    assert_eq!(
        startup_failure.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::CleanupBlocked
    );
    assert_eq!(
        startup_failure.stage, "manager_terminated",
        "manager_terminated is produced only after LoadZones reply closure and acquire-reading the fatal latch"
    );
    assert_eq!(zone.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(graph.1.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(graph.2.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(graph.3.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(late_child.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(graph.0.get_status(), ractor::ActorStatus::Stopped);
    assert!(crate::lifecycle::activation_coordinator::cleanup_blocked_maps_to_exit_only(error));
    drop(post_stop_guard);
    drop(_global_db);

    // Independent subcase: a spawn future that outlives its second cleanup
    // budget is synchronously transferred to the fatal latch. The real
    // ActivatedRuntime rollback must wait for that tracked owner without an
    // external second Shutdown request.
    let pending_data_dir = tempfile::tempdir().expect("create pending-owner ActivatedRuntime data dir");
    let pending_storage = crate::lifecycle::storage::StorageOwner::new_for_test(pending_data_dir.path().to_path_buf())
        .expect("create isolated pending-owner storage");
    let _pending_global_db = AppDbOverrideGuard::install_existing(pending_storage.app_db().clone());
    pending_storage
        .app_db()
        .save_zone_config(test_zone_config(
            DEFAULT_ZONE_ID,
            Vec::new(),
            ZoneTransportPreference::Raw,
            0,
        ))
        .expect("seed pending-owner production startup Zone");
    let pending_pre_start_guard = crate::music_player::actors::zone::install_pre_start_test_gate();
    let pending_pre_start_gate = pending_pre_start_guard.gate();
    let owner_entered = Arc::new(Notify::new());
    let owner_release = Arc::new(Notify::new());
    let (pending_graph_receiver, _pending_zone_receiver, _pending_shutdown_probe) =
        crate::lifecycle::activated::install_cleanup_blocked_startup_test_control(
            pending_storage.app_db(),
            Some((owner_entered.clone(), owner_release.clone())),
        );
    let (pending_emit_tx, _pending_emit_rx) = unbounded_channel();
    let (_pending_ivk_tx, pending_ivk_rx) = tokio::sync::mpsc::channel(1);
    let mut pending_start = tokio::spawn(async move {
        crate::lifecycle::activated::ActivatedRuntime::start(crate::lifecycle::activated::ActivatedRuntimeInput {
            storage: pending_storage,
            phase: crate::lifecycle::activated::ActivatedPhase::new(),
            emit_tx: pending_emit_tx,
            ivk_rx: pending_ivk_rx,
            commercial_warning_presentation:
                crate::lifecycle::activation_coordinator::CommercialWarningPresentation::Silent,
            activation_generation: 2,
        })
        .await
    });
    let pending_graph = pending_graph_receiver
        .await
        .expect("capture pending-owner production actor graph");
    tokio::time::timeout(Duration::from_secs(2), pending_pre_start_gate.wait_until_entered())
        .await
        .expect("pending-owner Zone reaches pre_start");
    tokio::time::timeout(Duration::from_secs(10), owner_entered.notified())
        .await
        .expect("spawn cleanup future is synchronously registered under tracked owner");
    assert_eq!(pending_graph.1.get_status(), ractor::ActorStatus::Stopped);
    assert!(
        !pending_start.is_finished(),
        "ActivatedRuntime rollback must wait while the tracked spawn cleanup owner is blocked"
    );
    owner_release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), pending_pre_start_gate.wait_until_cancelled())
        .await
        .expect("tracked owner continues the same aborted spawn future");
    let pending_error = match tokio::time::timeout(Duration::from_secs(10), &mut pending_start)
        .await
        .expect("pending-owner rollback completes after owner proof")
        .expect("join pending-owner ActivatedRuntime startup")
    {
        Ok(_) => panic!("pending spawn cleanup remains fatal"),
        Err(error) => error,
    };
    assert!(matches!(
        &pending_error,
        crate::lifecycle::activated::ActivatedRuntimeStartError::Runtime { retry: None, .. }
    ));
    let pending_failure = match &pending_error {
        crate::lifecycle::activated::ActivatedRuntimeStartError::Runtime { error, .. } => error
            .downcast_ref::<crate::music_player::types::ZoneStartupLoadFailure>()
            .expect("pending owner preserves typed Zone startup failure"),
        _ => panic!("pending owner remains a runtime failure"),
    };
    assert_eq!(
        pending_failure.kind,
        crate::music_player::types::ZoneStartupLoadFailureKind::CleanupBlocked
    );
    assert_eq!(pending_failure.stage, "manager_terminated");
    assert_eq!(pending_graph.1.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(pending_graph.2.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(pending_graph.3.get_status(), ractor::ActorStatus::Stopped);
    assert_eq!(pending_graph.0.get_status(), ractor::ActorStatus::Stopped);
    assert!(crate::lifecycle::activation_coordinator::cleanup_blocked_maps_to_exit_only(pending_error));
    drop(pending_pre_start_guard);
}

struct RestoreTestDeviceManager;

struct StartupEligibilityBarrier {
    blocked_zone_id: String,
    blocked_once: AtomicBool,
    second_reached: Notify,
    release_second: Notify,
    runtime_refresh_zone_id: std::sync::Mutex<Option<String>>,
    runtime_refresh_reached: Notify,
    activation_requested: AtomicBool,
}

impl StartupEligibilityBarrier {
    fn for_zone(blocked_zone_id: String) -> Self {
        Self {
            blocked_zone_id,
            blocked_once: AtomicBool::new(false),
            second_reached: Notify::new(),
            release_second: Notify::new(),
            runtime_refresh_zone_id: std::sync::Mutex::new(None),
            runtime_refresh_reached: Notify::new(),
            activation_requested: AtomicBool::new(false),
        }
    }

    fn observe_runtime_refresh(&self, zone_id: String) {
        *self.runtime_refresh_zone_id.lock().expect("runtime refresh probe lock") = Some(zone_id);
    }
}

struct BarrierRestoreDeviceManager;

struct BarrierRestoreDeviceManagerState {
    barrier: Arc<StartupEligibilityBarrier>,
}

#[ractor::async_trait]
impl Actor for BarrierRestoreDeviceManager {
    type Msg = DeviceManagerMessage;
    type State = BarrierRestoreDeviceManagerState;
    type Arguments = Arc<StartupEligibilityBarrier>;

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        barrier: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        Ok(BarrierRestoreDeviceManagerState { barrier })
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            DeviceManagerMessage::ListDevices(reply) => {
                let _ = reply.send(Vec::new());
            }
            DeviceManagerMessage::GetDefaultDeviceProjectionSnapshot(reply) => {
                let _ = reply.send(DefaultDeviceProjectionSnapshot {
                    default_device: None,
                    display_device_is_inferred: false,
                    projection_instance_id: None,
                    occupancy_device_id: Some(DEFAULT_DEVICE_ID.to_string()),
                    current_holder_zone_id: None,
                });
            }
            DeviceManagerMessage::GetDeviceEligibility {
                zone_id,
                device_ids,
                reply,
                ..
            } => {
                if zone_id == state.barrier.blocked_zone_id && !state.barrier.blocked_once.swap(true, Ordering::AcqRel)
                {
                    state.barrier.second_reached.notify_one();
                    state.barrier.release_second.notified().await;
                }
                if state
                    .barrier
                    .runtime_refresh_zone_id
                    .lock()
                    .expect("runtime refresh probe lock")
                    .as_ref()
                    == Some(&zone_id)
                {
                    state.barrier.runtime_refresh_reached.notify_one();
                }
                let _ = reply.send(
                    device_ids
                        .into_iter()
                        .map(|device_id| DeviceEligibilityResult {
                            eligible: true,
                            runtime_binding_identity: Some(crate::music_player::types::RuntimeBindingIdentity {
                                device_id: device_id.clone(),
                                ..Default::default()
                            }),
                            device_id,
                            ..Default::default()
                        })
                        .collect(),
                );
            }
            DeviceManagerMessage::TryAcquireForUser { reply, .. } => {
                let _ = reply.send(Ok(()));
            }
            DeviceManagerMessage::GetLocalDevice { reply, .. } => {
                state.barrier.activation_requested.store(true, Ordering::Release);
                let _ = reply.send(None);
            }
            _ => {}
        }
        Ok(())
    }
}

async fn spawn_barrier_restore_device_manager(
    barrier: Arc<StartupEligibilityBarrier>,
) -> ActorRef<DeviceManagerMessage> {
    let (actor_ref, _) = Actor::spawn(None, BarrierRestoreDeviceManager, barrier)
        .await
        .expect("spawn barrier restore DeviceManager");
    actor_ref
}

#[ractor::async_trait]
impl Actor for RestoreTestDeviceManager {
    type Msg = DeviceManagerMessage;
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
        message: Self::Msg,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            DeviceManagerMessage::ListDevices(reply) => {
                let _ = reply.send(Vec::new());
            }
            DeviceManagerMessage::GetDefaultDeviceProjectionSnapshot(reply) => {
                let _ = reply.send(DefaultDeviceProjectionSnapshot {
                    default_device: None,
                    display_device_is_inferred: false,
                    projection_instance_id: None,
                    occupancy_device_id: Some(DEFAULT_DEVICE_ID.to_string()),
                    current_holder_zone_id: None,
                });
            }
            DeviceManagerMessage::TryAcquireForUser { reply, .. } => {
                let _ = reply.send(Ok(()));
            }
            DeviceManagerMessage::GetLocalDevice { reply, .. } => {
                let _ = reply.send(None);
            }
            DeviceManagerMessage::GetDeviceEligibility { device_ids, reply, .. } => {
                let _ = reply.send(
                    device_ids
                        .into_iter()
                        .map(|device_id| DeviceEligibilityResult {
                            eligible: true,
                            device_id,
                            ..Default::default()
                        })
                        .collect(),
                );
            }
            _ => {}
        }

        Ok(())
    }
}

async fn spawn_restore_test_device_manager() -> ActorRef<DeviceManagerMessage> {
    let (actor_ref, _) = Actor::spawn(None, RestoreTestDeviceManager, ())
        .await
        .expect("spawn restore test device manager");
    actor_ref
}

#[cfg(not(feature = "local-preview"))]
include!("private_tests/tests.rs");

async fn endpoint_clock_registry_actor_id(
    zone_manager: &ActorRef<ZoneManagerMessage>,
    zone_id: &str,
) -> Option<ractor::ActorId> {
    let zone_ref = call!(zone_manager, |reply| ZoneManagerMessage::GetZone {
        zone_id: zone_id.to_string(),
        reply
    })
    .expect("get zone actor")
    .expect("zone actor should exist");

    call!(zone_ref, |reply| ZoneMessage::GetEndpointClockRegistryActorId(reply))
        .expect("get injected endpoint clock registry actor id")
}

fn test_zone_config(
    zone_id: &str,
    device_ids: Vec<String>,
    transport_preference: ZoneTransportPreference,
    sort_order: u32,
) -> ZoneConfig {
    ZoneConfig {
        mixing: Default::default(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: Default::default(),
        id: zone_id.to_string(),
        name: format!("Zone {zone_id}"),
        device_ids,
        remote_device_relations: vec![],
        collaboration: Default::default(),
        transport_preference,
        source_preference: Default::default(),
        volume: 1.0,
        loop_mode: Default::default(),
        playback_position: Default::default(),
        playback_state: Default::default(),
        play_cursor: None,
        workspace_state: None,
        sort_order,
        manual_delay_ms: 0.0,
    }
}

// T2: real startup, AppDb normalization and Zone roster publication must agree.
// The DeviceManager has no devices; no network or audio resource is opened.
// The existing isolated AppDb guard is needed by production startup owners.
#[tokio::test]
#[serial]
async fn restart_keeps_offline_remote_member_visible_without_starting_playback() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _app_db = AppDbOverrideGuard::install_new();
    use lianyin_share::structs::player_state::{RemoteZoneDeviceRelation, ResumeEpochToken};
    let endpoint = SecretKey::generate().public();
    let device_id = format!("remote:{endpoint}:offline-speaker");
    let relation = RemoteZoneDeviceRelation {
        membership: Default::default(),
        stable_device_id: device_id.clone(),
        owner_endpoint_id: endpoint,
        share_revision: 7,
        resume_epoch_token: ResumeEpochToken::generate(),
        captured_grant_epoch: 11,
    };
    for mode in [ZoneTransportPreference::Raw, ZoneTransportPreference::Pcm] {
        let zone_id = format!("restart-offline-{mode:?}");
        let mut config = test_zone_config(&zone_id, Vec::new(), mode, 1);
        config.remote_device_relations = vec![relation.clone()];
        config.playback_state = PlaybackState::Playing;
        crate::db::AppDb::get()
            .save_zone_config(config)
            .expect("persist remote member");
        let device_manager = spawn_restore_test_device_manager().await;
        let (manager, _) = Actor::spawn(None, ZoneManager, ()).await.expect("spawn manager");
        call!(manager, |reply| ZoneManagerMessage::LoadZones {
            device_manager: device_manager.clone(),
            reply,
        })
        .expect("load reply")
        .expect("load zones");
        let zones = call!(manager, ZoneManagerMessage::ListZones).expect("list restored zones");
        let restored = zones
            .into_iter()
            .find(|zone| zone.id == zone_id)
            .expect("restored Zone");
        for child in manager.get_cell().get_children() {
            child
                .stop_and_wait(None, Some(Duration::from_secs(2)))
                .await
                .expect("stop restored Zone");
        }
        manager
            .stop_and_wait(None, Some(Duration::from_secs(2)))
            .await
            .expect("stop manager");
        device_manager
            .stop_and_wait(None, Some(Duration::from_secs(2)))
            .await
            .expect("stop devices");
        assert_eq!(
            restored.devices,
            vec![device_id.clone()],
            "offline configured member must remain removable: {mode:?}"
        );
        assert_eq!(
            restored.playback_state,
            PlaybackState::Stopped,
            "restart is not a playback command"
        );
        crate::db::AppDb::get()
            .delete_zone_config(zone_id)
            .expect("delete test Zone");
    }
}

#[tokio::test]
#[serial]
async fn zone_startup_load_keeps_global_frozen_until_all_owner_outcomes_commit() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _db = AppDbOverrideGuard::install_new();
    let zone_id = DEFAULT_ZONE_ID.to_string();
    let blocked_zone_id = "zone-startup-frozen-blocked".to_string();
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(&zone_id, Vec::new(), ZoneTransportPreference::Raw, 0))
        .expect("seed first ZoneConfig");
    crate::db::AppDb::get()
        .save_zone_config(test_zone_config(
            &blocked_zone_id,
            Vec::new(),
            ZoneTransportPreference::Raw,
            1,
        ))
        .expect("seed blocked ZoneConfig");
    crate::db::AppDb::get()
        .save_committed_authority_bundle(&CommittedAuthorityBundle {
            publication_revision: 7,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::test_harness::zone_target("").host_endpoint_id),
                control_authority_revision: 7,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::test_harness::zone_target(zone_id.clone()),
                },
                summaries: vec![ZoneAuthoritySummary {
                    zone_id: zone_id.clone(),

                    sync_state: ZoneSyncState::Disabled,
                    snapshot_version: Some(3),
                    can_accept_controls: true,
                    is_available: true,
                }],
            },
            committed_zone_versions: HashMap::from([(zone_id.clone(), 3)]),
        })
        .expect("seed active authority");

    let barrier = Arc::new(StartupEligibilityBarrier::for_zone(blocked_zone_id.clone()));
    let device_manager = spawn_barrier_restore_device_manager(barrier.clone()).await;
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ())
        .await
        .expect("spawn production ZoneManager");
    let load_manager = zone_manager.clone();
    let load_device_manager = device_manager.clone();
    let load = tokio::spawn(async move {
        call!(load_manager, |reply| ZoneManagerMessage::LoadZones {
            device_manager: load_device_manager,
            reply,
        })
    });
    barrier.second_reached.notified().await;
    let admission = crate::db::AppDb::get()
        .get_committed_authority_bundle()
        .expect("read authority at owner barrier")
        .expect("authority exists at owner barrier");
    assert_eq!(
        admission.snapshot.authority,
        ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::test_harness::zone_target(zone_id.clone()))
        }
    );
    let committed = admission
        .snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == zone_id)
        .expect("first Zone owner outcome committed before second barrier");
    assert!(committed.snapshot_version.is_some());
    let blocked = admission
        .snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == blocked_zone_id)
        .expect("blocked Zone retains reset admission summary");
    assert!(blocked.snapshot_version.is_none());
    assert!(
        admission
            .snapshot
            .summaries
            .iter()
            .all(|summary| !summary.can_accept_controls)
    );

    barrier.release_second.notify_one();
    load.await
        .expect("join LoadZones")
        .expect("LoadZones reply")
        .expect("all owners converge");
    let active = crate::db::AppDb::get()
        .get_committed_authority_bundle()
        .expect("read active authority")
        .expect("active authority exists");
    assert_eq!(
        active.snapshot.authority,
        ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target(zone_id)
        }
    );

    // The following runtime lifecycle subcases intentionally share this production
    // ZoneManager/DeviceManager graph to avoid duplicating the full LoadZones fixture;
    // each subcase owns and releases its own post_stop gate and actor references.
    let fatal_latch =
        call!(zone_manager, ZoneManagerMessage::GetStartupFatalCleanupLatch).expect("read ZoneManager child registry");
    let rollback_zone_id = "runtime-create-finalize-rollback".to_string();
    let rollback_post_stop_guard = crate::music_player::actors::zone::install_post_stop_test_gate();
    let rollback_post_stop_gate = rollback_post_stop_guard.gate();
    let (rollback_probe_tx, mut rollback_probe_rx) = unbounded_channel();
    zone_manager
        .cast(ZoneManagerMessage::SetTestStartupZoneProbe {
            sender: rollback_probe_tx,
        })
        .expect("observe runtime CreateZone before finalize rollback");
    zone_manager
        .cast(ZoneManagerMessage::SetTestForceAuthorityPersistFailure { enabled: true })
        .expect("force runtime CreateZone finalize rollback");
    call!(zone_manager, |reply| ZoneManagerMessage::CreateZone {
        id: Some(rollback_zone_id.clone()),
        name: "Runtime rollback".to_string(),
        device_ids: Vec::new(),
        reply,
    })
    .expect("runtime rollback CreateZone reply")
    .expect_err("forced topology finalize failure rolls back runtime Zone");
    tokio::time::timeout(Duration::from_secs(2), rollback_post_stop_gate.wait_until_entered())
        .await
        .expect("rolled-back Zone reaches delayed post_stop");
    let rollback_child = rollback_probe_rx
        .recv()
        .await
        .expect("capture rolled-back Zone ActorRef")
        .get_cell();
    assert!(
        fatal_latch.contains_live_zone_child(rollback_child.get_id()),
        "CreateZone rollback must retain a post_stop child until ActorTerminated proves termination"
    );
    rollback_post_stop_gate.release();
    rollback_child
        .wait(Some(Duration::from_secs(2)))
        .await
        .expect("rolled-back runtime Zone terminates");
    let fatal_latch_after_termination = call!(zone_manager, ZoneManagerMessage::GetStartupFatalCleanupLatch)
        .expect("barrier after rollback ActorTerminated");
    assert!(
        !fatal_latch_after_termination.contains_live_zone_child(rollback_child.get_id()),
        "ActorTerminated must unregister the rolled-back child"
    );
    while rollback_probe_rx.try_recv().is_ok() {}
    drop(rollback_probe_rx);
    drop(rollback_post_stop_guard);
    zone_manager
        .cast(ZoneManagerMessage::SetTestForceAuthorityPersistFailure { enabled: false })
        .expect("restore runtime topology persistence");

    let runtime_zone_id = "runtime-create-restores-baseline".to_string();
    barrier.observe_runtime_refresh(runtime_zone_id.clone());
    crate::db::AppDb::get()
        .save_committed_zone_sync_snapshot(&CommittedZoneSyncSnapshot {
            snapshot: ZoneSyncSnapshot {
                audio_path: None,
                zone_id: runtime_zone_id.clone(),
                snapshot_version: 41,
                transport_preference: ZoneTransportPreference::Raw,
                source_preference: Default::default(),
                execution_active: true,
                sync_failure: None,
                sync_state: ZoneSyncState::Disabled,
                participants: Vec::new(),
                excluded_devices: Vec::new(),
                capability: ZoneCapabilitySnapshot::default(),
                out_of_sync_devices: Vec::new(),
                max_deviation_ms: None,
            },
            participant_epochs: HashMap::new(),
        })
        .expect("seed runtime CreateZone checkpoint");
    let created = call!(zone_manager, |reply| ZoneManagerMessage::CreateZone {
        id: Some(runtime_zone_id.clone()),
        name: "Runtime baseline".to_string(),
        device_ids: Vec::new(),
        reply,
    })
    .expect("runtime CreateZone reply")
    .expect("runtime CreateZone succeeds");
    assert_eq!(created, runtime_zone_id);
    tokio::time::timeout(Duration::from_secs(2), barrier.runtime_refresh_reached.notified())
        .await
        .expect("ordinary runtime CreateZone performs DeviceManager refresh in pre_start");
    let runtime_zone = call!(zone_manager, |reply| ZoneManagerMessage::GetZone {
        zone_id: runtime_zone_id.clone(),
        reply,
    })
    .expect("get runtime-created Zone");
    let runtime_zone = runtime_zone.expect("runtime-created Zone exists");
    let runtime_snapshot = call!(runtime_zone, ZoneMessage::GetSyncSnapshot).expect("read runtime Zone snapshot");
    assert!(
        runtime_snapshot.snapshot.snapshot_version >= 41,
        "ordinary runtime CreateZone must restore its committed checkpoint before runtime refresh"
    );

    let post_stop_guard = crate::music_player::actors::zone::install_post_stop_test_gate();
    let post_stop_gate = post_stop_guard.gate();
    call!(zone_manager, |reply| ZoneManagerMessage::DeleteZone {
        zone_id: runtime_zone_id,
        reply,
    })
    .expect("DeleteZone reply")
    .expect("DeleteZone succeeds");
    tokio::time::timeout(Duration::from_secs(2), post_stop_gate.wait_until_entered())
        .await
        .expect("deleted Zone reaches delayed post_stop");
    let child_id = runtime_zone.get_id();
    assert!(
        fatal_latch
            .seal_and_snapshot_zone_children()
            .iter()
            .any(|child| child.get_id() == child_id),
        "DeleteZone must retain a post_stop child until ActorTerminated proves termination"
    );
    post_stop_gate.release();
    runtime_zone
        .wait(Some(Duration::from_secs(2)))
        .await
        .expect("deleted runtime Zone terminates");
    assert!(
        fatal_latch
            .seal_and_snapshot_zone_children()
            .iter()
            .all(|child| child.get_id() != child_id),
        "ActorTerminated removes the proven-stopped Zone from the live registry"
    );
    drop(post_stop_guard);

    zone_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop ZoneManager");
    device_manager
        .stop_and_wait(None, Some(Duration::from_secs(2)))
        .await
        .expect("stop DeviceManager");
}

fn static_zone_info(id: &str, playback_state: PlaybackState, devices: &[&str], sort_order: u32) -> ZoneInfo {
    ZoneInfo {
        output_device_names: Default::default(),
        id: id.to_string(),
        name: format!("Zone {id}"),
        playback_state,
        current_track: None,
        volume: 0.25,
        devices: devices.iter().map(|device_id| (*device_id).to_string()).collect(),
        sort_order,
    }
}

fn sample_track(title: &str) -> TrackInfo {
    TrackInfo {
        id: Uuid::new_v4(),
        title: title.to_string(),
        artist: Some("Artist".to_string()),
        album: Some("Album".to_string()),
        duration_ms: 180_000,
        sample_rate: 48_000,
        bit_depth: BitDepth::Bit16,
        channels: 2,
        source_format: None,
    }
}

#[test]
#[serial]
fn restore_repairs_illegal_multiple_non_default_default_bindings() {
    let mut zone_configs = vec![
        ZoneConfig {
            mixing: Default::default(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: DEFAULT_ZONE_ID.to_string(),
            name: "Default".to_string(),
            device_ids: vec![DEFAULT_DEVICE_ID.to_string()],
            remote_device_relations: vec![],
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: Default::default(),
            playback_state: Default::default(),
            play_cursor: None,
            workspace_state: None,
            sort_order: 0,
            manual_delay_ms: 0.0,
        },
        ZoneConfig {
            mixing: Default::default(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: "zone-a".to_string(),
            name: "Zone A".to_string(),
            device_ids: vec![DEFAULT_DEVICE_ID.to_string(), "aaudio:2".to_string()],
            remote_device_relations: vec![],
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: Default::default(),
            playback_state: Default::default(),
            play_cursor: None,
            workspace_state: None,
            sort_order: 1,
            manual_delay_ms: 0.0,
        },
        ZoneConfig {
            mixing: Default::default(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: "zone-b".to_string(),
            name: "Zone B".to_string(),
            device_ids: vec![DEFAULT_DEVICE_ID.to_string(), "aaudio:3".to_string()],
            remote_device_relations: vec![],
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: Default::default(),
            playback_state: Default::default(),
            play_cursor: None,
            workspace_state: None,
            sort_order: 2,
            manual_delay_ms: 0.0,
        },
    ];

    let repaired = repair_illegal_android_default_bindings(&mut zone_configs);

    assert_eq!(repaired, vec!["zone-b".to_string()]);
    assert_eq!(
        zone_configs[1].device_ids,
        vec![DEFAULT_DEVICE_ID.to_string(), "aaudio:2".to_string()]
    );
    assert_eq!(zone_configs[2].device_ids, vec!["aaudio:3".to_string()]);
}

#[test]
#[serial]
fn restore_keeps_default_zone_and_one_non_default_default_binding() {
    let mut zone_configs = vec![
        ZoneConfig {
            mixing: Default::default(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: DEFAULT_ZONE_ID.to_string(),
            name: "Default".to_string(),
            device_ids: vec![DEFAULT_DEVICE_ID.to_string()],
            remote_device_relations: vec![],
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: Default::default(),
            playback_state: Default::default(),
            play_cursor: None,
            workspace_state: None,
            sort_order: 0,
            manual_delay_ms: 0.0,
        },
        ZoneConfig {
            mixing: Default::default(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: "zone-a".to_string(),
            name: "Zone A".to_string(),
            device_ids: vec![DEFAULT_DEVICE_ID.to_string(), "aaudio:2".to_string()],
            remote_device_relations: vec![],
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: Default::default(),
            playback_state: Default::default(),
            play_cursor: None,
            workspace_state: None,
            sort_order: 1,
            manual_delay_ms: 0.0,
        },
    ];

    let repaired = repair_illegal_android_default_bindings(&mut zone_configs);

    assert!(repaired.is_empty());
    assert_eq!(zone_configs[0].device_ids, vec![DEFAULT_DEVICE_ID.to_string()]);
    assert_eq!(
        zone_configs[1].device_ids,
        vec![DEFAULT_DEVICE_ID.to_string(), "aaudio:2".to_string()]
    );
}

#[tokio::test]
#[serial]
async fn restore_emits_warning_when_invalid_default_bindings_are_repaired() {
    let _app_db = AppDbOverrideGuard::install_new();
    let original_configs = crate::db::AppDb::get().get_all_zone_configs().unwrap();

    let zone_id = format!("zone-warning-{}", Uuid::new_v4());
    let zone_name = "Zone Warning".to_string();
    crate::db::AppDb::get()
        .save_zone_config(ZoneConfig {
            mixing: Default::default(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: zone_id.clone(),
            name: zone_name.clone(),
            device_ids: vec![DEFAULT_DEVICE_ID.to_string(), "aaudio:9".to_string()],
            remote_device_relations: vec![],
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: Default::default(),
            playback_state: Default::default(),
            play_cursor: None,
            workspace_state: None,
            sort_order: 9,
            manual_delay_ms: 0.0,
        })
        .unwrap();

    let repaired = ZoneConfig {
        mixing: Default::default(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: Default::default(),
        id: zone_id.clone(),
        name: zone_name.clone(),
        device_ids: vec!["aaudio:9".to_string()],
        remote_device_relations: vec![],
        collaboration: Default::default(),
        transport_preference: Default::default(),
        source_preference: Default::default(),
        volume: 1.0,
        loop_mode: Default::default(),
        playback_position: Default::default(),
        playback_state: Default::default(),
        play_cursor: None,
        workspace_state: None,
        sort_order: 9,
        manual_delay_ms: 0.0,
    };

    let (tx, mut rx) = unbounded_channel();
    let state = ZoneManagerState {
        emit_sender: Some(Arc::new(EmitSender { emt_tx: tx })),
        ..Default::default()
    };

    let mut startup_configs = original_configs.clone();
    startup_configs.push(repaired.clone());
    begin_startup_authority_admission(&startup_configs).expect("persist repaired startup control plane");
    emit_repaired_default_binding_warnings(&state, &[repaired], std::slice::from_ref(&zone_id)).await;

    let saved = crate::db::AppDb::get()
        .get_zone_config(zone_id.clone())
        .unwrap()
        .unwrap();
    assert_eq!(saved.device_ids, vec!["aaudio:9".to_string()]);

    let emitted = tokio::time::timeout(std::time::Duration::from_secs(1), rx.recv())
        .await
        .expect("warning should be emitted")
        .expect("emit channel should stay open");
    match emitted {
        lianyin_share::structs::emit::Emt::Warning(msg) => {
            assert_eq!(msg.i18n_key, "settings-audio-zone-default-binding-repaired");
            assert_eq!(msg.args.get("zone"), Some(&zone_name));
        }
        other => panic!("expected warning emit, got {other:?}"),
    }

    begin_startup_authority_admission(&original_configs).expect("restore original startup control plane");
}

#[tokio::test]
#[serial]
async fn restore_non_default_zone_keeps_original_binding_when_local_device_is_unavailable() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _app_db = AppDbOverrideGuard::install_new();

    let zone_id = format!("zone-restore-unavailable-{}", Uuid::new_v4());
    let zone_name = format!("Restore Unavailable {zone_id}");
    let unavailable_device_id = "coreaudio:missing-device".to_string();
    let mixed_id = format!("{zone_id}-mixed");

    let db = crate::db::AppDb::get();
    db.save_zone_config(ZoneConfig {
        mixing: Default::default(),
        output_levels: Default::default(),
        output_channels: Default::default(),
        output_device_names: Default::default(),
        id: zone_id.clone(),
        name: zone_name.clone(),
        device_ids: vec![unavailable_device_id.clone()],
        remote_device_relations: vec![],
        collaboration: Default::default(),
        transport_preference: ZoneTransportPreference::Raw,
        source_preference: Default::default(),
        volume: 1.0,
        loop_mode: Default::default(),
        playback_position: Default::default(),
        playback_state: Default::default(),
        play_cursor: None,
        workspace_state: None,
        sort_order: 19,
        manual_delay_ms: 0.0,
    })
    .expect("save zone config");
    db.save_zone_config(ZoneConfig {
        id: mixed_id.clone(),
        name: "Mixed outputs".into(),
        device_ids: vec![DEFAULT_DEVICE_ID.to_owned(), unavailable_device_id.clone()],
        output_levels: HashMap::from([(unavailable_device_id.clone(), 60)]),
        output_channels: Default::default(),
        ..db.get_zone_config(zone_id.clone()).unwrap().unwrap()
    })
    .expect("save a partially offline configured Zone");

    let (tx, mut rx) = unbounded_channel();
    let device_manager = spawn_restore_test_device_manager().await;
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ()).await.expect("spawn zone manager");
    zone_manager
        .cast(ZoneManagerMessage::SetEmitSender {
            emit_sender: Arc::new(EmitSender { emt_tx: tx }),
        })
        .expect("set emit sender");
    call!(zone_manager, |reply| ZoneManagerMessage::LoadZones {
        device_manager: device_manager.clone(),
        reply,
    })
    .expect("load zones reply")
    .expect("load zones");

    let zones = call!(zone_manager, ZoneManagerMessage::ListZones).expect("list zones after restore");
    let restored_zone = zones
        .iter()
        .find(|zone| zone.id == zone_id)
        .expect("restored zone should exist");

    assert_eq!(restored_zone.devices, vec![unavailable_device_id.clone()]);
    assert_eq!(
        zones.iter().find(|zone| zone.id == mixed_id).unwrap().devices,
        vec![DEFAULT_DEVICE_ID.to_owned(), unavailable_device_id.clone()]
    );
    let mixed_zone = call!(zone_manager, |reply| ZoneManagerMessage::GetZone {
        zone_id: mixed_id.clone(),
        reply,
    })
    .unwrap()
    .unwrap();
    call!(mixed_zone, |reply| ZoneMessage::SetOutputVolume {
        output: unavailable_device_id.clone(),
        volume: lianyin_share::volume::percent_to_gain(65.0),
        reply,
    })
    .unwrap()
    .expect("update a configured output that is offline");
    zone_manager.cast(ZoneManagerMessage::SaveConfig).unwrap();
    call!(zone_manager, ZoneManagerMessage::ListZones).unwrap();
    assert_eq!(
        db.get_zone_config(mixed_id.clone())
            .unwrap()
            .unwrap()
            .output_levels
            .get(&unavailable_device_id),
        Some(&65)
    );

    let emits = collect_emits(&mut rx).await;
    let warning = emits
        .iter()
        .find_map(|emit| match emit {
            Emt::Warning(msg)
                if msg.i18n_key == "zone-devices-unavailable" && msg.args.get("zone") == Some(&zone_name) =>
            {
                Some(msg)
            }
            _ => None,
        })
        .expect("restore should emit zone-devices-unavailable warning");
    assert_eq!(warning.args.get("zone"), Some(&zone_name));

    crate::db::AppDb::get().delete_zone_config(zone_id).unwrap();
    db.delete_zone_config(mixed_id).unwrap();
    zone_manager.stop(None);
    device_manager.stop(None);
    tokio::task::yield_now().await;
}

#[tokio::test]
async fn get_zone_info_uses_live_runtime_fields_when_zone_actor_replies() {
    let zone_ref = spawn_query_zone_actor(QueryZoneActor {
        playback_state: PlaybackState::Playing,
        current_track: Some(sample_track("Song A")),
        volume: 0.66,
        devices: vec!["device-live".to_string()],
        stall_on_query: false,
        membership_ack_delay: None,
        membership_error: None,
    })
    .await;

    let mut state = ZoneManagerState::default();
    state.zone_infos.insert(
        "zone-a".to_string(),
        static_zone_info("zone-a", PlaybackState::Stopped, &["device-static"], 0),
    );
    state.zones.insert("zone-a".to_string(), zone_ref);

    let result = state
        .build_live_zone_info_result(&"zone-a".to_string())
        .await
        .expect("zone snapshot exists");

    assert!(result.runtime_fresh);
    assert_eq!(result.info.playback_state, PlaybackState::Playing);
    assert_eq!(result.info.volume, 0.66);
    assert_eq!(result.info.devices, vec!["device-live".to_string()]);
    assert_eq!(
        result.info.current_track.as_ref().map(|track| track.title.as_str()),
        Some("Song A")
    );
}

#[tokio::test]
#[serial]
async fn zone_list_and_emit_include_only_current_output_names() {
    let _db = AppDbOverrideGuard::install_new();
    let db = crate::db::AppDb::get();
    let config: ZoneConfig = serde_json::from_value(serde_json::json!({
        "id": "zone-a", "name": "Room", "device_ids": ["speaker", "not-in-live-roster"],
        "volume": 1.0, "playback_position": null, "playback_state": "Stopped", "sort_order": 0
    }))
    .unwrap();
    db.save_zone_config(config).unwrap();
    db.refresh_zone_output_names(
        None,
        &[
            ("speaker".into(), "Desk".into()),
            ("not-in-live-roster".into(), "Other".into()),
        ],
    )
    .unwrap();
    let (tx, mut rx) = unbounded_channel();
    let mut state = ZoneManagerState {
        emit_sender: Some(Arc::new(EmitSender { emt_tx: tx })),
        ..Default::default()
    };
    state.zone_infos.insert(
        "zone-a".into(),
        static_zone_info("zone-a", PlaybackState::Stopped, &["speaker"], 0),
    );
    let zones = state.sorted_live_zone_infos().await;
    assert_eq!(
        zones[0].output_device_names.get("speaker").map(String::as_str),
        Some("Desk")
    );
    assert_eq!(zones[0].output_device_names.len(), 1);
    db.refresh_zone_output_names(None, &[("speaker".into(), "Renamed".into())])
        .unwrap();
    state.emit_zone_list_changed().await;
    let Some(Emt::ZoneListChanged(zones)) = rx.recv().await else {
        panic!("expected Zone list")
    };
    assert_eq!(
        zones[0].output_device_names.get("speaker").map(String::as_str),
        Some("Renamed")
    );
    assert_eq!(zones[0].output_device_names.len(), 1);
}

#[tokio::test]
#[serial]
async fn list_zones_degrades_single_timeout_without_blocking_other_zones() {
    let _db = AppDbOverrideGuard::install_new();
    let live_zone = spawn_query_zone_actor(QueryZoneActor {
        playback_state: PlaybackState::Playing,
        current_track: Some(sample_track("Song Live")),
        volume: 0.75,
        devices: vec!["device-live".to_string()],
        stall_on_query: false,
        membership_ack_delay: None,
        membership_error: None,
    })
    .await;
    let stalled_zone = spawn_query_zone_actor(QueryZoneActor {
        playback_state: PlaybackState::Paused,
        current_track: Some(sample_track("Song Slow")),
        volume: 0.9,
        devices: vec!["device-slow".to_string()],
        stall_on_query: true,
        membership_ack_delay: None,
        membership_error: None,
    })
    .await;

    let mut state = ZoneManagerState::default();
    state.zone_infos.insert(
        "zone-b".to_string(),
        static_zone_info("zone-b", PlaybackState::Stopped, &["device-static-b"], 1),
    );
    state.zone_infos.insert(
        "zone-a".to_string(),
        static_zone_info("zone-a", PlaybackState::Paused, &["device-static-a"], 0),
    );
    state.zones.insert("zone-a".to_string(), live_zone);
    state.zones.insert("zone-b".to_string(), stalled_zone);

    let started = Instant::now();
    let zones = state.sorted_live_zone_infos().await;
    let elapsed = started.elapsed();

    assert_eq!(zones.len(), 2);
    assert_eq!(zones[0].id, "zone-a");
    assert_eq!(zones[0].playback_state, PlaybackState::Playing);
    assert_eq!(zones[1].id, "zone-b");
    assert_eq!(zones[1].playback_state, PlaybackState::Stopped);
    assert_eq!(zones[1].devices, vec!["device-static-b".to_string()]);
    assert!(elapsed < Duration::from_millis(250), "elapsed = {:?}", elapsed);
}

#[tokio::test]
#[serial]
async fn get_current_zone_snapshot_marks_timeout_as_runtime_stale() {
    let _db = AppDbOverrideGuard::install_new();
    let stalled_zone = spawn_query_zone_actor(QueryZoneActor {
        playback_state: PlaybackState::Playing,
        current_track: Some(sample_track("Song Slow")),
        volume: 0.9,
        devices: vec!["device-slow".to_string()],
        stall_on_query: true,
        membership_ack_delay: None,
        membership_error: None,
    })
    .await;

    let mut state = ZoneManagerState::default();
    crate::db::AppDb::get()
        .save_committed_authority_bundle(&authority_bundle(ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target("zone-current"),
        }))
        .unwrap();
    state.zone_infos.insert(
        "zone-current".to_string(),
        static_zone_info("zone-current", PlaybackState::Paused, &["device-static"], 0),
    );
    state.zones.insert("zone-current".to_string(), stalled_zone);

    let result = state
        .build_current_zone_snapshot()
        .await
        .expect("current zone snapshot exists");

    assert!(!result.runtime_fresh);
    assert_eq!(result.info.id, "zone-current");
    assert_eq!(result.info.playback_state, PlaybackState::Paused);
    assert_eq!(result.info.devices, vec!["device-static".to_string()]);
}

#[tokio::test]
#[serial]
async fn remove_device_from_zone_waits_for_zone_ack_before_returning() {
    let _app_db = AppDbOverrideGuard::install_new();

    let zone_id = format!("zone-remove-{}", Uuid::new_v4());
    let zone_ref = spawn_query_zone_actor(QueryZoneActor {
        playback_state: PlaybackState::Paused,
        current_track: None,
        volume: 0.5,
        devices: vec!["device-a".to_string(), "device-b".to_string()],
        stall_on_query: false,
        membership_ack_delay: Some(Duration::from_millis(60)),
        membership_error: None,
    })
    .await;

    crate::db::AppDb::get()
        .save_zone_config(ZoneConfig {
            mixing: Default::default(),
            output_levels: Default::default(),
            output_channels: Default::default(),
            output_device_names: Default::default(),
            id: zone_id.clone(),
            name: "Zone zone-a".to_string(),
            device_ids: vec!["device-a".to_string(), "device-b".to_string()],
            remote_device_relations: vec![],
            collaboration: Default::default(),
            transport_preference: Default::default(),
            source_preference: Default::default(),
            volume: 1.0,
            loop_mode: Default::default(),
            playback_position: Default::default(),
            playback_state: Default::default(),
            play_cursor: None,
            workspace_state: None,
            sort_order: 0,
            manual_delay_ms: 0.0,
        })
        .unwrap();

    let mut state = ZoneManagerState::default();
    state.zone_infos.insert(
        zone_id.clone(),
        static_zone_info(&zone_id, PlaybackState::Paused, &["device-a", "device-b"], 0),
    );
    state.zones.insert(zone_id.clone(), zone_ref);

    let started = Instant::now();
    state
        .remove_device_from_zone(zone_id.clone(), "device-b".to_string())
        .await
        .expect("remove device should succeed");
    let elapsed = started.elapsed();

    assert!(elapsed >= Duration::from_millis(60), "elapsed = {:?}", elapsed);
    assert_eq!(
        state.zone_infos.get(&zone_id).expect("zone exists").devices,
        vec!["device-a".to_string()]
    );

    crate::db::AppDb::get().delete_zone_config(zone_id).unwrap();
}

// T1: after membership removal has committed, a late attach notice must be
// ignored before looking up an actor. Remote deletion/lease commit is covered
// by device_manager::tests::relation_commit; no DB or device graph is needed here.
#[tokio::test]
async fn post_attach_reconcile_ignores_removed_member() {
    let mut state = ZoneManagerState::default();
    state.zone_infos.insert(
        "zone-a".into(),
        static_zone_info("zone-a", PlaybackState::Paused, &[], 0),
    );
    state
        .reconcile_attached_device("zone-a".into(), "remote:fixture:device-a".into())
        .await
        .expect("removed member must not dispatch another attach reconciliation");
    assert!(state.zone_infos["zone-a"].devices.is_empty());
}

#[tokio::test]
async fn add_device_to_zone_returns_error_when_zone_actor_is_missing() {
    let mut state = ZoneManagerState::default();
    state.zone_infos.insert(
        "zone-a".to_string(),
        static_zone_info("zone-a", PlaybackState::Paused, &["device-a"], 0),
    );

    let error = state
        .add_device_to_zone("zone-a".to_string(), "device-b".to_string())
        .await
        .expect_err("missing zone actor should fail");

    assert!(error.to_string().contains("Zone actor 'zone-a' not found"));
    assert_eq!(
        state.zone_infos.get("zone-a").expect("zone exists").devices,
        vec!["device-a".to_string()]
    );
}

#[tokio::test]
async fn zone_membership_rejection_preserves_manager_projection() {
    let zone_id = format!("zone-membership-rejected-{}", Uuid::new_v4());
    let zone_ref = spawn_query_zone_actor(QueryZoneActor {
        playback_state: PlaybackState::Paused,
        current_track: None,
        volume: 1.0,
        devices: vec!["device-a".to_string()],
        stall_on_query: false,
        membership_ack_delay: None,
        membership_error: Some(PreciseCommitError::StaleExecution),
    })
    .await;
    let mut state = ZoneManagerState::default();
    state.zone_infos.insert(
        zone_id.clone(),
        static_zone_info(&zone_id, PlaybackState::Paused, &["device-a"], 0),
    );
    state.zones.insert(zone_id.clone(), zone_ref.clone());

    let add_error = state
        .add_device_to_zone(zone_id.clone(), "device-b".to_string())
        .await
        .expect_err("rejected add must not update the manager projection");
    assert!(add_error.to_string().contains("stale"));
    assert_eq!(
        state.zone_infos.get(&zone_id).expect("zone exists").devices,
        vec!["device-a".to_string()]
    );

    let remove_error = state
        .remove_device_from_zone(zone_id.clone(), "device-a".to_string())
        .await
        .expect_err("rejected remove must not update the manager projection");
    assert!(remove_error.to_string().contains("stale"));
    assert_eq!(
        state.zone_infos.get(&zone_id).expect("zone exists").devices,
        vec!["device-a".to_string()]
    );
    zone_ref.stop(None);
}

// Zone reads process-global APP_DB; the guard restores it after stopping its actors.
// serial coordinates existing in-process fixtures; nextest isolates each test
// in its own process, so no cross-process lock or additional local mutex is needed.
#[tokio::test]
#[serial]
async fn create_zone_with_eligible_output_commits_controllable_owner_before_reply() {
    let _app_db = AppDbOverrideGuard::install_new();
    let activation = Arc::new(StartupEligibilityBarrier::for_zone("unused-create-barrier".to_string()));
    let device_manager = spawn_barrier_restore_device_manager(activation.clone()).await;
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ()).await.expect("spawn zone manager");
    zone_manager
        .cast(ZoneManagerMessage::SetDeviceManager {
            device_manager: device_manager.clone(),
        })
        .expect("set device eligibility boundary");

    let zone_id = format!("zone-create-controllable-{}", Uuid::new_v4());
    let device_id = "eligible-create-output".to_string();
    call!(zone_manager, |reply| ZoneManagerMessage::CreateZone {
        id: Some(zone_id.clone()),
        name: "Controllable Created Zone".to_string(),
        device_ids: vec![device_id.clone()],
        reply,
    })
    .expect("create zone rpc")
    .expect("create zone should succeed");

    let zone = call!(zone_manager, |reply| ZoneManagerMessage::GetZone {
        zone_id: zone_id.clone(),
        reply,
    })
    .expect("get created zone")
    .expect("created zone is live");
    let runtime = call!(zone, ZoneMessage::GetStartupPlaybackSeed).expect("read owner state");
    let committed = crate::db::AppDb::get()
        .get_committed_zone_sync_snapshot(zone_id.clone())
        .expect("read committed sync")
        .expect("created zone has committed sync");
    let bundle = crate::db::AppDb::get()
        .get_committed_authority_bundle()
        .expect("read committed authority")
        .expect("created zone has committed authority");
    let summary = bundle
        .snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == zone_id)
        .expect("created zone has authority summary");

    // DeviceManager initializes physical runtime actors lazily on GetLocalDevice.
    // The real Zone must reach that boundary before creation returns.
    assert!(activation.activation_requested.load(Ordering::Acquire));
    assert_eq!(
        runtime.committed_sync.snapshot.capability.eligible_device_ids,
        vec![device_id]
    );
    assert!(
        summary.is_available,
        "an eligible idle zone must be available when creation returns"
    );
    assert!(
        summary.can_accept_controls,
        "creation must not leave a topology-only closed summary"
    );
    assert_eq!(summary.snapshot_version, Some(committed.snapshot.snapshot_version));
    assert_eq!(committed.snapshot, runtime.committed_sync.snapshot);

    zone_manager.stop_and_wait(None, None).await.expect("stop zone manager");
    device_manager
        .stop_and_wait(None, None)
        .await
        .expect("stop eligibility boundary");
}

#[tokio::test]
#[serial]
async fn create_zone_waits_for_topology_finalize_before_reply() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _app_db = AppDbOverrideGuard::install_new();
    let (tx, mut rx) = unbounded_channel();
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ()).await.expect("spawn zone manager");
    zone_manager
        .cast(ZoneManagerMessage::SetEmitSender {
            emit_sender: Arc::new(EmitSender { emt_tx: tx }),
        })
        .expect("set emit sender");
    zone_manager
        .cast(ZoneManagerMessage::SetTestTopologyFinalizeDelay {
            delay: Duration::from_millis(60),
        })
        .expect("set test finalize delay");

    let zone_id = format!("zone-create-finalize-{}", Uuid::new_v4());
    let started = Instant::now();
    let created_zone_id = call!(zone_manager, |reply| ZoneManagerMessage::CreateZone {
        id: Some(zone_id.clone()),
        name: "Create Finalize Zone".to_string(),
        device_ids: Vec::new(),
        reply,
    })
    .expect("create zone rpc should succeed")
    .expect("create zone finalize should succeed");
    let elapsed = started.elapsed();

    assert_eq!(created_zone_id, zone_id);
    assert!(elapsed >= Duration::from_millis(60), "elapsed = {:?}", elapsed);

    let saved_config = crate::db::AppDb::get()
        .get_zone_config(zone_id.clone())
        .expect("read zone config")
        .expect("zone config should already be persisted when reply returns");
    assert_eq!(saved_config.id, zone_id);

    let committed_sync_snapshot = crate::db::AppDb::get()
        .get_committed_zone_sync_snapshot(zone_id.clone())
        .expect("read committed sync snapshot")
        .expect("zone sync snapshot should already be persisted when reply returns");
    assert_eq!(committed_sync_snapshot.snapshot.zone_id, zone_id);
    assert_eq!(committed_sync_snapshot.snapshot.sync_state, ZoneSyncState::Frozen);
    assert_eq!(committed_sync_snapshot.snapshot.execution_active, false);

    let committed_bundle = crate::db::AppDb::get()
        .get_committed_authority_bundle()
        .expect("read authority bundle")
        .expect("authority bundle should already be persisted when reply returns");
    let created_summary = committed_bundle
        .snapshot
        .summaries
        .iter()
        .find(|summary| summary.zone_id == created_zone_id)
        .expect("created zone should have authority summary");
    assert_eq!(created_summary.sync_state, ZoneSyncState::Frozen);
    assert!(!created_summary.is_available);
    assert!(!created_summary.can_accept_controls);

    let zones = call!(zone_manager, ZoneManagerMessage::ListZones).expect("list zones after create");
    assert!(zones.iter().any(|zone| zone.id == created_zone_id));

    let emits = collect_emits(&mut rx).await;
    assert_eq!(
        emits
            .iter()
            .filter(|emit| matches!(emit, Emt::ZoneListChanged(_)))
            .count(),
        1
    );
    assert_eq!(
        emits
            .iter()
            .filter(|emit| matches!(emit, Emt::ControlAuthorityChanged(_)))
            .count(),
        1
    );
    let authority_index = emits
        .iter()
        .position(|emit| matches!(emit, Emt::ControlAuthorityChanged(_)))
        .expect("topology finalize should publish authority");
    let player_index = emits
        .iter()
        .position(|emit| matches!(emit, Emt::PlayerStateChanged(_)))
        .expect("topology finalize should rehydrate the active player state");
    assert!(authority_index < player_index);

    let authority = emits
        .iter()
        .find_map(|emit| match emit {
            Emt::ControlAuthorityChanged(authority) => Some(authority),
            _ => None,
        })
        .expect("authority publication");
    let player_state = emits
        .iter()
        .find_map(|emit| match emit {
            Emt::PlayerStateChanged(player_state) => Some(player_state),
            _ => None,
        })
        .expect("exact player publication");
    assert_eq!(player_state.zone_id, created_zone_id);
    assert_eq!(
        player_state.control_authority_revision,
        Some(authority.snapshot.control_authority_revision)
    );
    assert_eq!(
        player_state.control_authority_publication_revision,
        Some(authority.publication_revision)
    );
    assert_eq!(
        player_state.zone_sync_snapshot_version,
        created_summary.snapshot_version
    );

    crate::db::AppDb::get()
        .delete_zone_config(created_zone_id.clone())
        .unwrap();
    crate::db::AppDb::get()
        .delete_committed_zone_sync_snapshot(created_zone_id)
        .unwrap();
    zone_manager.stop(None);
    tokio::task::yield_now().await;
}

#[tokio::test]
#[serial]
async fn create_zone_authority_persist_failure_does_not_emit_new_snapshot() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _app_db = AppDbOverrideGuard::install_new();
    let (tx, mut rx) = unbounded_channel();
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ()).await.expect("spawn zone manager");
    zone_manager
        .cast(ZoneManagerMessage::SetEmitSender {
            emit_sender: Arc::new(EmitSender { emt_tx: tx }),
        })
        .expect("set emit sender");
    zone_manager
        .cast(ZoneManagerMessage::SetTestForceAuthorityPersistFailure { enabled: true })
        .expect("force authority persist failure");

    let zone_id = format!("zone-create-failclosed-{}", Uuid::new_v4());
    let error = call!(zone_manager, |reply| ZoneManagerMessage::CreateZone {
        id: Some(zone_id.clone()),
        name: "Create Fail Closed Zone".to_string(),
        device_ids: Vec::new(),
        reply,
    })
    .expect("create zone rpc should return finalize result")
    .expect_err("authority persist failure should fail create_zone");

    assert!(error.to_string().contains("authority"));
    assert!(
        crate::db::AppDb::get()
            .get_committed_zone_sync_snapshot(zone_id.clone())
            .expect("read committed sync snapshot after failed create")
            .is_none()
    );

    let emits = collect_emits(&mut rx).await;
    assert_eq!(
        emits
            .iter()
            .filter(|emit| matches!(emit, Emt::ZoneListChanged(_)))
            .count(),
        0
    );
    assert_eq!(
        emits
            .iter()
            .filter(|emit| matches!(emit, Emt::ControlAuthorityChanged(_)))
            .count(),
        0
    );

    crate::db::AppDb::get().delete_zone_config(zone_id).unwrap();
    zone_manager.stop(None);
    tokio::task::yield_now().await;
}

#[tokio::test]
#[serial]
async fn delete_zone_authority_persist_failure_does_not_emit_new_snapshot() {
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _app_db = AppDbOverrideGuard::install_new();
    let (tx, mut rx) = unbounded_channel();
    let (zone_manager, _) = Actor::spawn(None, ZoneManager, ()).await.expect("spawn zone manager");
    zone_manager
        .cast(ZoneManagerMessage::SetEmitSender {
            emit_sender: Arc::new(EmitSender { emt_tx: tx }),
        })
        .expect("set emit sender");

    let zone_id = format!("zone-delete-failclosed-{}", Uuid::new_v4());
    call!(zone_manager, |reply| ZoneManagerMessage::CreateZone {
        id: Some(zone_id.clone()),
        name: "Delete Fail Closed Zone".to_string(),
        device_ids: Vec::new(),
        reply,
    })
    .expect("create zone rpc should succeed")
    .expect("create zone should succeed");
    let _ = collect_emits(&mut rx).await;
    let db = crate::db::AppDb::get();
    let queue_id = format!("{zone_id}-workspace-queue");
    db.create_music_list_tx(
        &lianyin_share::structs::music_list::MusicList {
            id: queue_id.clone(),
            kind: lianyin_share::structs::music_list::ListKind::Queue,
            is_visible: true,
            ..Default::default()
        },
        &[],
    )
    .unwrap();
    let committed_workspace = db
        .commit_zone_workspace_state(&lianyin_share::structs::playlist_order::PersistedZoneWorkspaceState {
            zone_id: zone_id.clone(),
            items: vec![lianyin_share::structs::playlist_order::PersistedZoneWorkspaceItem {
                queue_id: queue_id.clone(),
            }],
            ..Default::default()
        })
        .unwrap();
    assert!(db.zone_workspace_contains_queue(&zone_id, &queue_id).unwrap());

    zone_manager
        .cast(ZoneManagerMessage::SetTestForceAuthorityPersistFailure { enabled: true })
        .expect("force authority persist failure");

    let error = call!(zone_manager, |reply| ZoneManagerMessage::DeleteZone {
        zone_id: zone_id.clone(),
        reply,
    })
    .expect("delete zone rpc should return finalize result")
    .expect_err("authority persist failure should fail delete_zone");

    assert!(error.to_string().contains("authority"));
    assert_eq!(
        db.get_zone_config(zone_id.clone())
            .unwrap()
            .unwrap()
            .workspace_state
            .unwrap(),
        committed_workspace,
        "failed topology deletion must retain the shared workspace"
    );

    let emits = collect_emits(&mut rx).await;
    assert_eq!(
        emits
            .iter()
            .filter(|emit| matches!(emit, Emt::ZoneListChanged(_)))
            .count(),
        0
    );
    assert_eq!(
        emits
            .iter()
            .filter(|emit| matches!(emit, Emt::ControlAuthorityChanged(_)))
            .count(),
        0
    );

    zone_manager.stop(None);
    tokio::task::yield_now().await;
}

#[test]
#[serial]
fn zone_shared_control_selection_survives_local_restart_and_roster_change() {
    let _db = AppDbOverrideGuard::install_new();
    let local_host = crate::db::AppDb::get().get_auth_identity().unwrap().public_key;
    let remote = lianyin_share::structs::zone_control::ZoneTarget {
        host_endpoint_id: iroh::SecretKey::generate().public(),
        zone_id: DEFAULT_ZONE_ID.to_string(),
    };
    let previous = authority_bundle_with_revision(ZoneControlAuthorityState::Active { target: remote.clone() }, 7);
    crate::db::AppDb::get()
        .save_committed_authority_bundle(&previous)
        .unwrap();
    let configs = vec![test_zone_config(
        DEFAULT_ZONE_ID,
        vec![],
        ZoneTransportPreference::Raw,
        0,
    )];
    let (frozen, _) = freeze_startup_authority(Some(&configs)).unwrap();
    assert_eq!(
        frozen.snapshot.authority,
        ZoneControlAuthorityState::Frozen {
            last_target: Some(remote.clone())
        }
    );
    assert_eq!(frozen.snapshot.local_endpoint_id, Some(local_host));
    let (restored, commit) = commit_startup_active_authority(DEFAULT_ZONE_ID.to_string()).unwrap();
    assert!(
        !commit.changed,
        "restoring local output does not reselect the local default Zone"
    );
    assert_eq!(restored, frozen);
    let (without_local_roster, _) = rebuild_committed_authority_bundle(
        &[],
        Some(&restored),
        &HashMap::new(),
        AuthorityRebuildPolicy::PreserveSurvivingOwnerSummaries,
        local_host,
        None,
    )
    .unwrap();
    assert_eq!(without_local_roster.snapshot.authority, frozen.snapshot.authority);

    // A previous version could persist the departure without changing selection.
    use lianyin_share::structs::zone_control::{JoinedZoneStatus, JoinedZoneTarget};
    let db = crate::db::AppDb::get();
    let mut player = db.get_player_config().unwrap();
    let membership_id = uuid::Uuid::new_v4();
    player.joined_zones.push(JoinedZoneTarget {
        target: remote,
        name: "Room".into(),
        membership_id,
        status: JoinedZoneStatus::PendingLeave { membership_id },
        relationship_epoch: 0,
    });
    db.update_player_config(player).unwrap();
    let (restored, commit) = commit_startup_active_authority(DEFAULT_ZONE_ID.into()).unwrap();
    assert!(commit.changed);
    assert_eq!(
        restored.snapshot.local_zone_id().map(String::as_str),
        Some(DEFAULT_ZONE_ID)
    );
}

// T2, default: real ZoneManager handle -> authority/observation Emits with an
// isolated DB. Parsed snapshots replace only network IO; this tests adoption,
// not transport reconnection. No secondary playback model or network fixture.
#[tokio::test]
#[serial]
async fn zone_shared_control_selected_observation_adopts_only_current_baseline() {
    use lianyin_share::structs::{
        emit::ZoneSharedObservationUpdate,
        identity::{DeviceType, InboundTrust, OutboundTrust, PeerProfile},
        permission::Permissions,
        player_state::PlayerState,
        zone_control::*,
    };
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let isolated = AppDbOverrideGuard::install_new();
    let db = crate::db::AppDb::get();
    let local = db.get_auth_identity().unwrap().public_key;
    let host = SecretKey::from_bytes(&[73; 32]).public();
    db.save_peers(&[PeerProfile {
        public_key: host,
        display_name: "host".into(),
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
    let target = ZoneTarget {
        host_endpoint_id: host,
        zone_id: "shared-zone".into(),
    };
    let membership_id = Uuid::new_v4();
    let mut player = db.get_player_config().unwrap();
    player.joined_zones.push(JoinedZoneTarget {
        target: target.clone(),
        relationship_epoch: 1,
        name: "Shared".into(),
        membership_id,
        status: JoinedZoneStatus::Joined,
    });
    db.update_player_config(player).unwrap();
    db.save_committed_authority_bundle(&authority_bundle(ZoneControlAuthorityState::Frozen {
        last_target: Some(target.clone()),
    }))
    .unwrap();
    let (sender, mut emits) = unbounded_channel();
    let mut state = ZoneManagerState::new(local);
    state.emit_sender = Some(Arc::new(EmitSender { emt_tx: sender }));
    let (manager, join) = Actor::spawn(None, ZoneManager, ()).await.unwrap();
    let generation = state
        .shared_observations
        .begin(target.clone(), None, Some(membership_id), Vec::new(), false)
        .unwrap();
    let mut snapshot = ZoneSharedSnapshot {
        output_levels: Default::default(),
        output_device_names: Default::default(),
        queue_metadata: None,
        workspace: lianyin_share::structs::zone_control::ZoneQueues {
            target: target.clone(),
            revision: 0,
            queues: vec![],
        },
        target: target.clone(),
        host_runtime_epoch: Uuid::new_v4(),
        snapshot_revision: 1,
        input_id: 4,
        playback_intent: PlaybackState::Paused,
        name: "Renamed shared room".into(),
        player: PlayerState::default(),
        sync: ZoneSyncSnapshot::default(),
        devices: vec![],
        members: vec![ZoneClientMembership {
            endpoint_id: local,
            relationship_epoch: 1,
            membership_id,
            capabilities: ZoneCapabilities::default(),
        }],
        overlay: None,
        caller_capabilities: ZoneCapabilities::default(),
        queues: vec![],
        cleanup: vec![],
    };
    // The original DB commit must succeed before a baseline becomes live.
    let blocker = isolated
        ._temp_dir
        .as_ref()
        .unwrap()
        .path()
        .join("config/authority_bundle.json.tmp");
    std::fs::create_dir(&blocker).unwrap();
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: target.clone(),
                generation,
                snapshot: Box::new(snapshot.clone()),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    assert_eq!(result.await.unwrap(), Err(ZoneAccessError::HostUnavailable));
    assert!(!state.shared_observations.runs.get(&target).unwrap().available);
    assert!(emits.try_recv().is_err());
    std::fs::remove_dir(blocker).unwrap();
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: target.clone(),
                generation,
                snapshot: Box::new(snapshot.clone()),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap().unwrap();
    assert_eq!(
        db.get_player_config().unwrap().joined_zones[0].name,
        "Renamed shared room"
    );
    assert!(matches!(emits.try_recv().unwrap(), Emt::ControlAuthorityChanged(_)));
    assert!(
        matches!(emits.try_recv().unwrap(), Emt::ZoneSharedObservationChanged(message)
        if message.generation == generation && matches!(message.update, ZoneSharedObservationUpdate::Snapshot(_)))
    );
    assert!(
        matches!(db.get_committed_authority_bundle().unwrap().unwrap().snapshot.authority,
        ZoneControlAuthorityState::Active { target: active } if active == target)
    );
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: target.clone(),
                generation,
                snapshot: Box::new(snapshot.clone()),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap().unwrap();
    assert!(emits.try_recv().is_err(), "same revision is not republished");
    // A different host incarnation cannot be adopted inside the same stream.
    snapshot.host_runtime_epoch = Uuid::new_v4();
    snapshot.snapshot_revision = 2;
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: target.clone(),
                generation,
                snapshot: Box::new(snapshot.clone()),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    assert_eq!(result.await.unwrap(), Err(ZoneAccessError::HostUnavailable));
    assert!(emits.try_recv().is_err());
    let next_generation = state
        .shared_observations
        .begin(target.clone(), None, Some(membership_id), Vec::new(), false)
        .unwrap();
    let mut regressed_baseline = snapshot.clone();
    regressed_baseline.host_runtime_epoch = state
        .shared_observations
        .runs
        .get(&target)
        .unwrap()
        .last_snapshot
        .as_ref()
        .unwrap()
        .host_runtime_epoch;
    regressed_baseline.snapshot_revision = 0;
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: target.clone(),
                generation: next_generation,
                snapshot: Box::new(regressed_baseline),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    assert_eq!(result.await.unwrap(), Err(ZoneAccessError::HostUnavailable));
    assert_eq!(
        state
            .shared_observations
            .runs
            .get(&target)
            .unwrap()
            .last_snapshot
            .as_ref()
            .unwrap()
            .snapshot_revision,
        1
    );
    assert!(
        emits.try_recv().is_err(),
        "reconnect baseline must not regress the retained epoch"
    );
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: target.clone(),
                generation,
                snapshot: Box::new(snapshot.clone()),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    assert_eq!(result.await.unwrap(), Err(ZoneAccessError::StaleRevision));
    assert!(emits.try_recv().is_err());
    // Only the first baseline of the new generation can adopt the new epoch.
    snapshot.snapshot_revision = 1;
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: target.clone(),
                generation: next_generation,
                snapshot: Box::new(snapshot.clone()),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap().unwrap();
    assert!(matches!(emits.try_recv().unwrap(), Emt::ControlAuthorityChanged(_)));
    assert!(
        matches!(emits.try_recv().unwrap(), Emt::ZoneSharedObservationChanged(message)
        if message.generation == next_generation)
    );
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::SharedObservationUnavailable {
                target: target.clone(),
                generation: next_generation,
                error: ZoneAccessError::NotMember,
            },
            &mut state,
        )
        .await
        .unwrap();
    assert!(
        state
            .shared_observations
            .runs
            .get(&target)
            .unwrap()
            .last_snapshot
            .is_none()
    );
    assert!(
        matches!(emits.try_recv().unwrap(), Emt::ZoneSharedObservationChanged(message)
        if matches!(message.update, ZoneSharedObservationUpdate::Unavailable(ZoneAccessError::NotMember)))
    );
    db.save_committed_authority_bundle(&authority_bundle(ZoneControlAuthorityState::Frozen {
        last_target: None,
    }))
    .unwrap();
    snapshot.snapshot_revision = 2;
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target,
                generation: next_generation,
                snapshot: Box::new(snapshot),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    assert_eq!(result.await.unwrap(), Err(ZoneAccessError::StaleRevision));
    assert!(emits.try_recv().is_err());
    manager.stop_and_wait(None, Some(Duration::from_secs(1))).await.unwrap();
    join.await.unwrap();
}

// T2, default: real ZoneManager message/adoption with isolated DB and synthetic
// parsed snapshots; no network, output device, or replacement observation model.
#[tokio::test]
#[serial]
async fn multizone_observation_zone_shared_control_view_preserves_selected_authority() {
    use lianyin_share::structs::{
        identity::{DeviceType, InboundTrust, OutboundTrust, PeerProfile},
        permission::Permissions,
        player_state::PlayerState,
        zone_control::*,
    };
    // The real observation owner reads process-global APP_DB; serialize its replacement.
    let _guard = LOAD_ZONES_TEST_LOCK.lock().await;
    let _isolated = AppDbOverrideGuard::install_new();
    let db = crate::db::AppDb::get();
    let local = db.get_auth_identity().unwrap().public_key;
    let host = SecretKey::from_bytes(&[73; 32]).public();
    db.save_peers(&[PeerProfile {
        public_key: host,
        display_name: "host".into(),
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
    let target = ZoneTarget {
        host_endpoint_id: host,
        zone_id: "shared-zone".into(),
    };
    let membership_id = Uuid::new_v4();
    let mut player = db.get_player_config().unwrap();
    player.joined_zones.push(JoinedZoneTarget {
        target: target.clone(),
        relationship_epoch: 1,
        name: "Shared".into(),
        membership_id,
        status: JoinedZoneStatus::Joined,
    });
    db.update_player_config(player).unwrap();
    db.save_committed_authority_bundle(&authority_bundle(ZoneControlAuthorityState::Frozen {
        last_target: Some(target.clone()),
    }))
    .unwrap();
    let (sender, mut emits) = unbounded_channel();
    let mut state = ZoneManagerState::new(local);
    state.emit_sender = Some(Arc::new(EmitSender { emt_tx: sender }));
    let (manager, join) = Actor::spawn(None, ZoneManager, ()).await.unwrap();
    let generation = state
        .shared_observations
        .begin(target.clone(), None, Some(membership_id), Vec::new(), false)
        .unwrap();
    let snapshot = ZoneSharedSnapshot {
        output_levels: Default::default(),
        output_device_names: Default::default(),
        queue_metadata: None,
        workspace: lianyin_share::structs::zone_control::ZoneQueues {
            target: target.clone(),
            revision: 0,
            queues: vec![],
        },
        target: target.clone(),
        host_runtime_epoch: Uuid::new_v4(),
        snapshot_revision: 1,
        input_id: 4,
        playback_intent: PlaybackState::Paused,
        name: "Shared".into(),
        player: PlayerState::default().with_zone_id(target.zone_id.clone()),
        sync: ZoneSyncSnapshot {
            zone_id: target.zone_id.clone(),
            ..Default::default()
        },
        devices: vec![],
        members: vec![ZoneClientMembership {
            endpoint_id: local,
            relationship_epoch: 1,
            membership_id,
            capabilities: ZoneCapabilities::default(),
        }],
        overlay: None,
        caller_capabilities: ZoneCapabilities::default(),
        queues: vec![],
        cleanup: vec![],
    };
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: target.clone(),
                generation,
                snapshot: Box::new(snapshot.clone()),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap().unwrap();
    while emits.try_recv().is_ok() {}
    let selected_authority = db.get_committed_authority_bundle().unwrap().unwrap();
    let browse_target = ZoneTarget {
        host_endpoint_id: host,
        zone_id: "browse-zone".into(),
    };
    let details_target = ZoneTarget {
        host_endpoint_id: host,
        zone_id: "details-zone".into(),
    };
    let failed_target = ZoneTarget {
        host_endpoint_id: host,
        zone_id: "not-joined".into(),
    };
    let mut player = db.get_player_config().unwrap();
    player.joined_zones.push(JoinedZoneTarget {
        target: details_target.clone(),
        relationship_epoch: 1,
        name: "Details".into(),
        membership_id,
        status: JoinedZoneStatus::Joined,
    });
    player.joined_zones.push(JoinedZoneTarget {
        target: browse_target.clone(),
        relationship_epoch: 1,
        name: "Browse".into(),
        membership_id,
        status: JoinedZoneStatus::Joined,
    });
    db.update_player_config(player).unwrap();
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::SetZoneViewInterests {
                interests: ZoneViewInterests {
                    queue_entries: Vec::new(),
                    generation: 7,
                    queue: Some(ZoneQueueRef {
                        target: browse_target.clone(),
                        queue_id: "browse-queue".into(),
                    }),
                    targets: vec![
                        details_target.clone(),
                        browse_target.clone(),
                        details_target.clone(),
                        failed_target.clone(),
                    ],
                },
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap();
    // Replace network delivery only: the real owner must admit a baseline for
    // the registered view target without selecting it in the committed DB.
    let browse_generation = state.shared_observations.runs.get(&browse_target).unwrap().generation;
    let mut browse_snapshot = snapshot.clone();
    browse_snapshot.target = browse_target.clone();
    browse_snapshot.player.zone_id = browse_target.zone_id.clone();
    browse_snapshot.sync.zone_id = browse_target.zone_id.clone();
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: browse_target.clone(),
                generation: browse_generation,
                snapshot: Box::new(browse_snapshot.clone()),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    let adopted = result.await.unwrap();
    assert_eq!(adopted, Ok(()), "registered nonselected view baseline must be adopted");
    let details_generation = state
        .shared_observations
        .runs
        .get(&details_target)
        .expect("details has its own run")
        .generation;
    let mut details_snapshot = snapshot;
    details_snapshot.target = details_target.clone();
    details_snapshot.player.zone_id = details_target.zone_id.clone();
    details_snapshot.sync.zone_id = details_target.zone_id.clone();
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: details_target.clone(),
                generation: details_generation,
                snapshot: Box::new(details_snapshot),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap().unwrap();
    assert_eq!(
        state.shared_observations.runs.len(),
        4,
        "selected, multiple view targets and one failed target stay independent"
    );
    assert!(!state.shared_observations.runs.get(&failed_target).unwrap().available);
    assert!(std::iter::from_fn(|| emits.try_recv().ok()).any(|emit| matches!(emit, Emt::ZoneSharedObservationChanged(message)
        if message.target == failed_target && matches!(message.update, lianyin_share::structs::emit::ZoneSharedObservationUpdate::Unavailable(ZoneAccessError::NotMember)))));
    for observed in [&target, &browse_target, &details_target] {
        let (reply, result) = tokio::sync::oneshot::channel();
        ZoneManager
            .handle(
                manager.clone(),
                ZoneManagerMessage::GetSharedSnapshot {
                    target: observed.clone(),
                    reply: reply.into(),
                },
                &mut state,
            )
            .await
            .unwrap();
        let snapshot = result.await.unwrap().expect("each interest publishes its own baseline");
        assert_eq!(&snapshot.target, observed);
        assert_eq!(snapshot.player.zone_id, observed.zone_id);
        assert_eq!(snapshot.sync.zone_id, observed.zone_id);
    }
    // Moving details onto the Queue target reuses that run and releases only C.
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::SetZoneViewInterests {
                interests: ZoneViewInterests {
                    queue_entries: Vec::new(),
                    generation: 8,
                    queue: Some(ZoneQueueRef {
                        target: browse_target.clone(),
                        queue_id: "browse-queue".into(),
                    }),
                    targets: vec![browse_target.clone()],
                },
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap();
    assert_eq!(
        state.shared_observations.runs.get(&browse_target).unwrap().generation,
        browse_generation
    );
    assert!(!state.shared_observations.runs.contains_key(&details_target));
    // An older whole-scene packet cannot clear the newer Queue/details pair.
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::SetZoneViewInterests {
                interests: ZoneViewInterests {
                    queue_entries: Vec::new(),
                    generation: 6,
                    queue: None,
                    targets: Vec::new(),
                },
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap();
    assert_eq!(
        state.shared_observations.runs.len(),
        2,
        "one run per target, not per view"
    );
    for observed in [&target, &browse_target] {
        let (reply, result) = tokio::sync::oneshot::channel();
        ZoneManager
            .handle(
                manager.clone(),
                ZoneManagerMessage::GetSharedSnapshot {
                    target: observed.clone(),
                    reply: reply.into(),
                },
                &mut state,
            )
            .await
            .unwrap();
        assert_eq!(result.await.unwrap().unwrap().target, *observed);
    }
    while emits.try_recv().is_ok() {}
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::SetZoneViewInterests {
                interests: ZoneViewInterests {
                    queue_entries: Vec::new(),
                    generation: 9,
                    queue: None,
                    targets: Vec::new(),
                },
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    result.await.unwrap();
    assert_eq!(state.shared_observations.runs.len(), 1);
    assert_eq!(
        state.shared_observations.runs.get(&target).unwrap().generation,
        generation
    );
    assert!(
        matches!(emits.try_recv().unwrap(), Emt::ZoneSharedObservationChanged(message)
        if message.target == browse_target && matches!(message.update,
            lianyin_share::structs::emit::ZoneSharedObservationUpdate::Stopped))
    );
    // A queued resume and baseline from the released run cannot revive it.
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::ResumeSharedObservation {
                target: browse_target.clone(),
                generation: browse_generation,
            },
            &mut state,
        )
        .await
        .unwrap();
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::AdoptSharedSnapshot {
                target: browse_target.clone(),
                generation: browse_generation,
                snapshot: Box::new(browse_snapshot),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    assert_eq!(result.await.unwrap(), Err(ZoneAccessError::StaleRevision));
    assert!(!state.shared_observations.runs.contains_key(&browse_target));
    let (reply, result) = tokio::sync::oneshot::channel();
    ZoneManager
        .handle(
            manager.clone(),
            ZoneManagerMessage::GetSharedSnapshot {
                target: target.clone(),
                reply: reply.into(),
            },
            &mut state,
        )
        .await
        .unwrap();
    assert_eq!(result.await.unwrap().unwrap().target, target);
    let after = db.get_committed_authority_bundle().unwrap().unwrap();
    manager.stop_and_wait(None, Some(Duration::from_secs(1))).await.unwrap();
    join.await.unwrap();
    assert_eq!(
        after, selected_authority,
        "view baseline must not change selected authority"
    );
}
