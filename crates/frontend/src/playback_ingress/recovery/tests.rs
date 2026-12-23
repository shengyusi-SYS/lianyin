//! Real lifecycle input, receiver, typed Invoke and World installation. Native
//! notification delivery and backend IO are separate platform/backend checks.
use super::*;
use crate::{
    application_visibility::ActivityVisibilityState,
    playback_ingress::{self, RuntimeInputs, interests},
    ui::{
        playback_display_clock::{PlaybackDisplayClock, PlaybackDisplayClockPlugin},
        playback_projection::{PlaybackProjectionPlugin, current_zone::CurrentZonePlaybackProjection},
        player_state_cache::{PlayerStateCache, PlayerStateCachePlugin},
    },
};
use bevy::prelude::*;
use lianyin_share::structs::{
    emit::{
        Emt, PlaybackBaselineProof, PlaybackBaselineRefreshedMsg, ZoneSharedObservationMsg,
        ZoneSharedObservationUpdate, ZoneSyncChangedMsg,
    },
    player_state::{PlaybackPosition, PlaybackState, PlayerState, ZoneControlAuthorityState, ZoneSyncSnapshot},
    zone_control::{ZoneCapabilities, ZoneClientMembership, ZoneViewInterests},
};

struct Fixture {
    app: App,
    recovery: PlaybackRecovery,
    source: mpsc::UnboundedSender<Emt>,
    effects: mpsc::UnboundedReceiver<Emt>,
    backend: mpsc::Receiver<Ivk>,
    _backend_owner: InvokeSender,
    visibility: watch::Sender<ActivityVisibilityState>,
    interests: interests::ZoneInterestPublisher,
}

impl Fixture {
    fn new() -> Self {
        let (ivk_tx, backend) = mpsc::channel(16);
        let backend_owner = InvokeSender { ivk_tx };
        let interests = interests::spawn(&tokio::runtime::Handle::current(), &backend_owner);
        let (visibility, visible) = watch::channel(ActivityVisibilityState::default().transition(1, true, 1));
        let (source, receiver) = mpsc::unbounded_channel();
        let (ingress, effects) = playback_ingress::spawn(
            &tokio::runtime::Handle::current(),
            receiver,
            RuntimeInputs {
                backend: Some(backend_owner.ivk_tx.downgrade()),
                interests: Some(interests.clone()),
                visibility: Some(visible),
                ..Default::default()
            },
        );
        let recovery = ingress.recovery.clone();
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            PlayerStateCachePlugin,
            PlaybackProjectionPlugin,
            PlaybackDisplayClockPlugin,
        ))
        .insert_resource(PlayerStateCache::with_store(ingress.store()))
        .insert_resource(ingress);
        Self {
            app,
            recovery,
            source,
            effects,
            backend,
            _backend_owner: backend_owner,
            visibility,
            interests,
        }
    }

    fn visible(&self, visible: bool, generation: u64) {
        self.visibility
            .send_modify(|state| *state = state.transition(generation, visible, generation));
    }

    async fn next(&mut self) -> Ivk {
        tokio::time::timeout(std::time::Duration::from_secs(2), self.backend.recv())
            .await
            .unwrap()
            .unwrap()
    }

    async fn baseline(&mut self) -> (tokio::sync::oneshot::Sender<anyhow::Result<()>>, Uuid) {
        loop {
            match self.next().await {
                Ivk::SetZoneViewInterests(reply, _) => {
                    reply.send(Ok(())).unwrap();
                }
                Ivk::RefreshCurrentPlaybackBaseline(reply, params) => return (reply, params.request_id),
                other => panic!("unexpected business Invoke: {:?}", std::mem::discriminant(&other)),
            }
        }
    }

    async fn install(&mut self) {
        self.source.send(crate::playback_ingress::tests::barrier()).unwrap();
        assert!(matches!(self.effects.recv().await.unwrap(), Emt::Warning(_)));
        playback_ingress::apply_latest_playback(self.app.world_mut());
        self.app.update();
    }

    fn local_seed(&self, state: PlaybackState) {
        self.source.send(crate::playback_ingress::tests::authority()).unwrap();
        self.source
            .send(Emt::ZoneSyncChanged(ZoneSyncChangedMsg {
                snapshot: ZoneSyncSnapshot {
                    zone_id: "a".into(),
                    snapshot_version: 11,
                    ..Default::default()
                },
            }))
            .unwrap();
        self.source
            .send(Emt::PlayerStateChanged(PlayerState {
                zone_id: "a".into(),
                control_authority_revision: Some(1),
                control_authority_publication_revision: Some(1),
                zone_sync_snapshot_version: Some(11),
                playback_state: Some(state),
                title: Some("Current baseline".into()),
                playback_position: Some(PlaybackPosition {
                    current_ms: 12_000,
                    total_ms: 60_000,
                    ..Default::default()
                }),
                ..Default::default()
            }))
            .unwrap();
    }

    fn local_completion(&self, request_id: Uuid) {
        self.source
            .send(Emt::PlaybackBaselineRefreshed(PlaybackBaselineRefreshedMsg {
                request_id,
                target: Some(crate::zone_test_support::target("a")),
                proof: PlaybackBaselineProof::LocalExact {
                    publication_revision: 1,
                    control_authority_revision: 1,
                    snapshot_version: 11,
                },
            }))
            .unwrap();
    }
}

#[tokio::test]
async fn multizone_resume_local_pause_stop_wait_for_world_and_release_hidden_interests() {
    let mut fixture = Fixture::new();
    fixture.interests.publish(ZoneViewInterests {
        targets: vec![crate::zone_test_support::target("a")],
        ..Default::default()
    });
    let Ivk::SetZoneViewInterests(reply, demand) = fixture.next().await else {
        panic!("initial views")
    };
    assert_eq!(demand.targets.len(), 1);
    reply.send(Ok(())).unwrap();
    for state in [PlaybackState::Paused, PlaybackState::Stopped] {
        fixture.visible(false, 1);
        loop {
            let Ivk::SetZoneViewInterests(reply, demand) = fixture.next().await else {
                panic!("hidden views")
            };
            let hidden = demand.targets.is_empty();
            reply.send(Ok(())).unwrap();
            if hidden {
                break;
            }
        }
        fixture.local_seed(state);
        fixture.visible(true, 1);
        let (reply, id) = fixture.baseline().await;
        fixture.local_completion(id);
        reply.send(Ok(())).unwrap();
        assert!(
            fixture.recovery.accepts(id),
            "InvokeOk is not an installation acknowledgement"
        );
        fixture.install().await;
        assert!(fixture.recovery.wait_settled().await);
        assert_eq!(
            fixture
                .app
                .world()
                .resource::<CurrentZonePlaybackProjection>()
                .snapshot()
                .unwrap()
                .playback_state,
            Some(state)
        );
        assert!(
            !fixture
                .app
                .world()
                .resource::<PlaybackDisplayClock>()
                .awaiting_calibration()
        );
    }
}

#[tokio::test]
async fn multizone_resume_same_paused_remote_version_finishes_without_another_snapshot() {
    let mut fixture = Fixture::new();
    let local = crate::zone_test_support::target("a");
    let remote = lianyin_share::structs::zone_control::ZoneTarget {
        host_endpoint_id: "5866666666666666666666666666666666666666666666666666666666666666"
            .parse()
            .unwrap(),
        ..local.clone()
    };
    let mut publication = match crate::playback_ingress::tests::authority() {
        Emt::ControlAuthorityChanged(publication) => publication,
        _ => unreachable!(),
    };
    publication.snapshot.authority = ZoneControlAuthorityState::Active { target: remote.clone() };
    publication.snapshot.summaries.clear();
    let membership = Uuid::new_v4();
    let mut snapshot = crate::playback_ingress::tests::shared_snapshot(&remote, "Paused remote");
    snapshot.members.push(ZoneClientMembership {
        endpoint_id: local.host_endpoint_id,
        membership_id: membership,
        relationship_epoch: 1,
        capabilities: ZoneCapabilities::ALL,
    });
    fixture.source.send(Emt::ControlAuthorityChanged(publication)).unwrap();
    for update in [
        ZoneSharedObservationUpdate::Started,
        ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot.clone())),
    ] {
        fixture
            .source
            .send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                target: remote.clone(),
                generation: 7,
                update,
            }))
            .unwrap();
    }
    fixture.install().await;
    let before = fixture
        .app
        .world()
        .resource::<playback_ingress::PlaybackIngress>()
        .store()
        .snapshot();
    fixture.visible(false, 1);
    // The watch preserves this recovery even if no hidden UI frame executes.
    fixture.visible(true, 1);
    let (reply, id) = fixture.baseline().await;
    fixture
        .source
        .send(Emt::PlaybackBaselineRefreshed(PlaybackBaselineRefreshedMsg {
            request_id: id,
            target: Some(remote),
            proof: PlaybackBaselineProof::Shared {
                control_authority_revision: 1,
                generation: 7,
                membership_id: membership,
                host_runtime_epoch: snapshot.host_runtime_epoch,
                snapshot_revision: snapshot.snapshot_revision,
            },
        }))
        .unwrap();
    reply.send(Ok(())).unwrap();
    fixture.install().await;
    assert!(fixture.recovery.wait_settled().await);
    assert!(
        std::sync::Arc::ptr_eq(
            &before,
            &fixture
                .app
                .world()
                .resource::<playback_ingress::PlaybackIngress>()
                .store()
                .snapshot()
        ),
        "no synthetic snapshot/generation is needed for completion"
    );
}

#[tokio::test]
async fn multizone_resume_page_hydration_coalesces_and_failed_reads_have_one_retry() {
    let mut fixture = Fixture::new();
    let entity = fixture.app.world_mut().spawn_empty().id();
    for _ in 0..2 {
        crate::ui::view::player::on_player_enter(
            fixture.app.world_mut(),
            entity,
            &crate::router_setup::PageArgs::new(),
        );
    }
    let (first, id) = fixture.baseline().await;
    assert!(fixture.backend.try_recv().is_err(), "one original read is in flight");
    first.send(Err(anyhow::anyhow!("read unavailable"))).unwrap();
    let (retry, retry_id) = fixture.baseline().await;
    assert_ne!(id, retry_id);
    fixture.local_completion(id);
    retry.send(Err(anyhow::anyhow!("retry unavailable"))).unwrap();
    assert!(!fixture.recovery.wait_settled().await);
    fixture.install().await;
    assert!(
        fixture.backend.try_recv().is_err(),
        "no unbound PlayerState fallback or Play is sent"
    );
}

#[tokio::test]
async fn multizone_resume_new_activity_replaces_old_wait_without_overlapping_reads() {
    let mut fixture = Fixture::new();
    fixture.recovery.request();
    let (old, old_id) = fixture.baseline().await;
    fixture.visible(false, 1);
    fixture.visible(true, 2);
    fixture.visible(false, 2);
    let mut visibility = fixture.recovery.0.subscribe();
    while visibility.borrow_and_update().visible {
        visibility.changed().await.unwrap();
    }
    assert!(
        !fixture.recovery.accepts(old_id),
        "the latest Hidden wins without a UI frame"
    );
    fixture.visible(true, 3);
    fixture.source.send(crate::playback_ingress::tests::barrier()).unwrap();
    assert!(matches!(fixture.effects.recv().await.unwrap(), Emt::Warning(_)));
    assert!(
        fixture.backend.try_recv().is_err(),
        "old accepted read must settle first"
    );
    old.send(Ok(())).unwrap();
    let (current, id) = fixture.baseline().await;
    assert_ne!(old_id, id);
    fixture.local_seed(PlaybackState::Paused);
    fixture.local_completion(old_id);
    fixture.install().await;
    assert!(
        fixture.recovery.accepts(id),
        "old completion cannot finish the new request"
    );
    fixture.local_completion(id);
    current.send(Ok(())).unwrap();
    fixture.install().await;
    assert!(fixture.recovery.wait_settled().await);
}

#[tokio::test]
async fn multizone_resume_uninstalled_proof_settles_and_retries_once() {
    let mut fixture = Fixture::new();
    fixture.local_seed(PlaybackState::Paused);
    fixture.install().await;
    fixture.recovery.request();
    let (reply, id) = fixture.baseline().await;
    fixture
        .source
        .send(Emt::PlaybackBaselineRefreshed(PlaybackBaselineRefreshedMsg {
            request_id: id,
            target: Some(crate::zone_test_support::target("a")),
            proof: PlaybackBaselineProof::LocalExact {
                publication_revision: 1,
                control_authority_revision: 1,
                snapshot_version: 12,
            },
        }))
        .unwrap();
    reply.send(Ok(())).unwrap();
    fixture.install().await;
    let (retry, next_id) = fixture.baseline().await;
    assert_ne!(
        id, next_id,
        "an uninstalled proof cannot leave InvokeOk waiting indefinitely"
    );
    fixture.local_completion(next_id);
    retry.send(Ok(())).unwrap();
    fixture.install().await;
    assert!(fixture.recovery.wait_settled().await);
}
