//! Default T2: the real manager handles a blocked one-shot network read while
//! its original observation remains live. Only that one-shot IO is injected.
use super::*;
use crate::emit_sender::EmitSender;
use lianyin_share::structs::{
    emit::{Emt, PlaybackBaselineProof},
    identity::{DeviceType, InboundTrust, OutboundTrust, PeerProfile},
    permission::Permissions,
    player_state::PlayerState,
    zone_control::{JoinedZoneTarget, ZoneCapabilities, ZoneClientMembership, ZoneQueues},
};
use serial_test::serial;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::{mpsc, oneshot};

struct DbGuard {
    previous: Option<crate::db::AppDb>,
    _directory: tempfile::TempDir,
}
impl Drop for DbGuard {
    fn drop(&mut self) {
        *crate::db::APP_DB.lock().unwrap() = self.previous.take();
    }
}

struct ObservationAlive(Arc<AtomicBool>);
impl Drop for ObservationAlive {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

// Fixture initialization only; every tested turn executes the production
// ZoneManager handler, including completion/adoption and the cache read barrier.
struct InitializedManager;
#[ractor::async_trait]
impl Actor for InitializedManager {
    type Msg = ZoneManagerMessage;
    type State = ZoneManagerState;
    type Arguments = ZoneManagerState;
    async fn pre_start(
        &self,
        _: ActorRef<Self::Msg>,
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
        ZoneManager.handle(myself, message, state).await
    }
    async fn post_stop(&self, myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        ZoneManager.post_stop(myself, state).await
    }
}

struct Fixture {
    _db: DbGuard,
    state: Option<ZoneManagerState>,
    snapshot: ZoneSharedSnapshot,
    control_revision: u64,
    generation: u64,
    membership: Uuid,
    continuous_alive: Arc<AtomicBool>,
    emits: mpsc::UnboundedReceiver<Emt>,
}
impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(directory.path()).unwrap();
        let previous = std::mem::replace(&mut *crate::db::APP_DB.lock().unwrap(), Some(db.clone()));
        let guard = DbGuard {
            previous,
            _directory: directory,
        };
        let local = db.get_auth_identity().unwrap().public_key;
        let host = iroh::SecretKey::from_bytes(&[94; 32]).public();
        db.save_peers(&[PeerProfile {
            public_key: host,
            display_name: "baseline host".into(),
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
        let membership = Uuid::new_v4();
        let mut player = db.get_player_config().unwrap();
        player.joined_zones.push(JoinedZoneTarget {
            target: target.clone(),
            relationship_epoch: 1,
            name: "Shared".into(),
            membership_id: membership,
            status: JoinedZoneStatus::Joined,
        });
        db.update_player_config(player).unwrap();
        db.save_committed_authority_bundle(&CommittedAuthorityBundle {
            publication_revision: 7,
            snapshot: ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(local),
                control_authority_revision: 7,
                authority: ZoneControlAuthorityState::Active { target: target.clone() },
                summaries: vec![],
            },
            committed_zone_versions: Default::default(),
        })
        .unwrap();
        let (sender, mut emits) = mpsc::unbounded_channel();
        let mut state = ZoneManagerState::new(local);
        state.emit_sender = Some(Arc::new(EmitSender { emt_tx: sender }));
        let generation = state
            .shared_observations
            .begin(
                target.clone(),
                Some("browse-queue".into()),
                Some(membership),
                vec![Uuid::from_u128(1).into()],
                false,
            )
            .unwrap();
        let snapshot = ZoneSharedSnapshot {
            target: target.clone(),
            host_runtime_epoch: Uuid::new_v4(),
            snapshot_revision: 10,
            input_id: 4,
            playback_intent: PlaybackState::Paused,
            name: "Shared".into(),
            player: PlayerState {
                playback_state: Some(PlaybackState::Paused),
                ..PlayerState::default().with_zone_id(target.zone_id.clone())
            },
            sync: ZoneSyncSnapshot {
                zone_id: target.zone_id.clone(),
                ..Default::default()
            },
            output_levels: Default::default(),
            output_device_names: Default::default(),
            queue_metadata: None,
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: vec![],
            },
            devices: vec![],
            members: vec![ZoneClientMembership {
                endpoint_id: local,
                relationship_epoch: 1,
                membership_id: membership,
                capabilities: ZoneCapabilities::default(),
            }],
            overlay: None,
            caller_capabilities: ZoneCapabilities::default(),
            queues: vec![],
            cleanup: vec![],
        };
        state
            .adopt_shared_snapshot(target.clone(), generation, snapshot.clone())
            .await
            .unwrap();
        while emits.try_recv().is_ok() {}
        let control_revision = db
            .get_committed_authority_bundle()
            .unwrap()
            .unwrap()
            .snapshot
            .control_authority_revision;
        let continuous_alive = Arc::new(AtomicBool::new(true));
        let witness = ObservationAlive(continuous_alive.clone());
        state.shared_observations.runs.get_mut(&target).unwrap().task = Some(tokio::spawn(async move {
            let _witness = witness;
            std::future::pending::<()>().await;
        }));
        Self {
            _db: guard,
            state: Some(state),
            snapshot,
            control_revision,
            generation,
            membership,
            continuous_alive,
            emits,
        }
    }

    async fn start_blocked(
        &mut self,
        result: Result<ZoneSharedSnapshot, ZoneAccessError>,
    ) -> (
        ActorRef<ZoneManagerMessage>,
        JoinHandle<()>,
        oneshot::Receiver<()>,
        oneshot::Sender<()>,
    ) {
        let (entered, entry) = oneshot::channel();
        let (release, released) = oneshot::channel();
        let expected_target = self.snapshot.target.clone();
        let mut state = self.state.take().unwrap();
        state.shared_observations.baseline_read = Some(Box::new(move |target, queue, entries| {
            assert_eq!(target, expected_target);
            assert_eq!(queue.as_deref(), Some("browse-queue"));
            assert_eq!(entries, vec![MusicListEntryId::from(Uuid::from_u128(1))]);
            Box::pin(async move {
                let _ = entered.send(());
                released.await.unwrap();
                result
            })
        }));
        let (manager, join) = Actor::spawn(None, InitializedManager, state).await.unwrap();
        (manager, join, entry, release)
    }

    fn request(
        &self,
        manager: &ActorRef<ZoneManagerMessage>,
    ) -> oneshot::Receiver<Result<PlaybackBaselineProof, ZoneAccessError>> {
        let (reply, receiver) = oneshot::channel();
        manager
            .cast(ZoneManagerMessage::RefreshSelectedSharedBaseline {
                target: self.snapshot.target.clone(),
                expected_control_authority_revision: self.control_revision,
                reply: reply.into(),
            })
            .unwrap();
        receiver
    }

    async fn stop(manager: ActorRef<ZoneManagerMessage>, join: JoinHandle<()>) {
        manager.stop_and_wait(None, Some(Duration::from_secs(1))).await.unwrap();
        join.await.unwrap();
    }
}

async fn current(manager: &ActorRef<ZoneManagerMessage>, target: ZoneTarget) -> Option<ZoneSharedSnapshot> {
    tokio::time::timeout(Duration::from_secs(1), async {
        call!(manager, |reply| ZoneManagerMessage::GetSharedSnapshot { target, reply }).unwrap()
    })
    .await
    .expect("fresh-read network await must not occupy the manager turn")
}

#[tokio::test]
#[serial]
async fn refresh_current_playback_baseline_remote_same_paused_version_completes_without_restart() {
    let mut fixture = Fixture::new().await;
    let (manager, join, entered, release) = fixture.start_blocked(Ok(fixture.snapshot.clone())).await;
    let proof = fixture.request(&manager);
    tokio::time::timeout(Duration::from_secs(1), entered)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        current(&manager, fixture.snapshot.target.clone())
            .await
            .unwrap()
            .snapshot_revision,
        10
    );
    release.send(()).unwrap();
    assert_eq!(
        proof.await.unwrap().unwrap(),
        PlaybackBaselineProof::Shared {
            control_authority_revision: fixture.control_revision,
            generation: fixture.generation,
            membership_id: fixture.membership,
            host_runtime_epoch: fixture.snapshot.host_runtime_epoch,
            snapshot_revision: 10,
        }
    );
    assert!(
        fixture.emits.try_recv().is_err(),
        "same version completion does not invent a state event or Play"
    );
    assert!(
        fixture.continuous_alive.load(Ordering::SeqCst),
        "healthy observation was not closed"
    );
    Fixture::stop(manager, join).await;
}

#[tokio::test]
#[serial]
async fn refresh_current_playback_baseline_remote_proof_uses_newer_stream_adoption() {
    let mut fixture = Fixture::new().await;
    let (manager, join, entered, release) = fixture.start_blocked(Ok(fixture.snapshot.clone())).await;
    let proof = fixture.request(&manager);
    entered.await.unwrap();
    let mut newer = fixture.snapshot.clone();
    newer.snapshot_revision = 11;
    newer.playback_intent = PlaybackState::Stopped;
    newer.player.playback_state = Some(PlaybackState::Stopped);
    call!(manager, |reply| ZoneManagerMessage::AdoptSharedSnapshot {
        target: newer.target.clone(),
        generation: fixture.generation,
        snapshot: Box::new(newer),
        reply,
    })
    .unwrap()
    .unwrap();
    assert!(
        matches!(fixture.emits.try_recv().unwrap(), Emt::ZoneSharedObservationChanged(message)
        if matches!(&message.update, ZoneSharedObservationUpdate::Snapshot(snapshot) if snapshot.snapshot_revision == 11))
    );
    release.send(()).unwrap();
    assert!(
        matches!(proof.await.unwrap().unwrap(), PlaybackBaselineProof::Shared { snapshot_revision: 11, generation, .. } if generation == fixture.generation)
    );
    assert_eq!(
        current(&manager, fixture.snapshot.target.clone())
            .await
            .unwrap()
            .playback_intent,
        PlaybackState::Stopped
    );
    assert!(
        fixture.emits.try_recv().is_err(),
        "older one-shot must not replay paused state"
    );
    assert!(fixture.continuous_alive.load(Ordering::SeqCst));
    Fixture::stop(manager, join).await;
}

#[tokio::test]
#[serial]
async fn refresh_current_playback_baseline_remote_read_failure_preserves_healthy_observation() {
    let mut fixture = Fixture::new().await;
    let (manager, join, entered, release) = fixture.start_blocked(Err(ZoneAccessError::HostUnavailable)).await;
    let proof = fixture.request(&manager);
    entered.await.unwrap();
    release.send(()).unwrap();
    assert_eq!(proof.await.unwrap(), Err(ZoneAccessError::HostUnavailable));
    assert!(current(&manager, fixture.snapshot.target.clone()).await.is_some());
    assert!(fixture.continuous_alive.load(Ordering::SeqCst));
    assert!(
        fixture.emits.try_recv().is_err(),
        "one-shot failure is not stream Unavailable"
    );
    Fixture::stop(manager, join).await;
}

#[tokio::test]
#[serial]
async fn refresh_current_playback_baseline_remote_late_selection_or_membership_rejected() {
    // Both identities are checked at the original completion, not just before IO.
    for membership_changed in [false, true] {
        let mut fixture = Fixture::new().await;
        let (manager, join, entered, release) = fixture.start_blocked(Ok(fixture.snapshot.clone())).await;
        let proof = fixture.request(&manager);
        entered.await.unwrap();
        let db = crate::db::AppDb::get();
        if membership_changed {
            let mut config = db.get_player_config().unwrap();
            config.joined_zones[0].membership_id = Uuid::new_v4();
            db.update_player_config(config).unwrap();
        } else {
            let mut authority = db.get_committed_authority_bundle().unwrap().unwrap();
            authority.snapshot.control_authority_revision += 1;
            authority.snapshot.authority = ZoneControlAuthorityState::Frozen {
                last_target: Some(fixture.snapshot.target.clone()),
            };
            db.save_committed_authority_bundle(&authority).unwrap();
        }
        release.send(()).unwrap();
        assert_eq!(
            proof.await.unwrap(),
            Err(if membership_changed {
                ZoneAccessError::NotMember
            } else {
                ZoneAccessError::StaleRevision
            })
        );
        assert!(current(&manager, fixture.snapshot.target.clone()).await.is_some());
        assert!(fixture.emits.try_recv().is_err());
        assert!(fixture.continuous_alive.load(Ordering::SeqCst));
        Fixture::stop(manager, join).await;
    }
}

#[tokio::test]
#[serial]
async fn refresh_current_playback_baseline_remote_new_epoch_requires_original_recovery() {
    let mut fixture = Fixture::new().await;
    let mut fresh = fixture.snapshot.clone();
    fresh.host_runtime_epoch = Uuid::new_v4();
    let (manager, join, entered, release) = fixture.start_blocked(Ok(fresh)).await;
    let proof = fixture.request(&manager);
    entered.await.unwrap();
    release.send(()).unwrap();
    assert_eq!(proof.await.unwrap(), Err(ZoneAccessError::HostUnavailable));
    assert_eq!(
        current(&manager, fixture.snapshot.target.clone())
            .await
            .unwrap()
            .host_runtime_epoch,
        fixture.snapshot.host_runtime_epoch
    );
    assert!(fixture.continuous_alive.load(Ordering::SeqCst));
    assert!(
        fixture.emits.try_recv().is_err(),
        "one-shot cannot hard-adopt a new epoch or fail the healthy stream"
    );
    Fixture::stop(manager, join).await;
}

#[tokio::test]
#[serial]
async fn refresh_current_playback_baseline_replaced_run_rejects_old_read_without_adoption() {
    let mut fixture = Fixture::new().await;
    let mut state = fixture.state.take().unwrap();
    let target = fixture.snapshot.target.clone();
    let context = SharedPlaybackBaselineReadContext {
        target: target.clone(),
        control_authority_revision: fixture.control_revision,
        generation: fixture.generation,
        membership_id: fixture.membership,
        host_runtime_epoch: Some(fixture.snapshot.host_runtime_epoch),
        browse_queue_id: Some("browse-queue".into()),
        browse_entry_ids: vec![Uuid::from_u128(1).into()],
    };
    let replacement = state
        .shared_observations
        .begin(target.clone(), None, Some(fixture.membership), vec![], true)
        .unwrap();
    let mut late = fixture.snapshot.clone();
    late.snapshot_revision = 99;
    assert_eq!(
        state
            .complete_selected_shared_baseline(context, Ok(Box::new(late)))
            .await,
        Err(ZoneAccessError::StaleRevision)
    );
    assert_eq!(state.shared_observations.runs[&target].generation, replacement);
    assert_eq!(
        state.shared_observations.runs[&target]
            .last_snapshot
            .as_ref()
            .unwrap()
            .snapshot_revision,
        10
    );
    assert!(fixture.emits.try_recv().is_err());
}
