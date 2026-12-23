//! Real source adoption and existing wake-bus drain, without Winit/media IO.
use super::*;
use crate::plugin::desktop_wake::{DesktopWakeBus, LatestPlaybackWake};
use crate::ui::{
    playback_projection::{PlaybackProjectionPlugin, current_zone::CurrentZonePlaybackProjection},
    player_state_cache::PlayerStateCachePlugin,
};
use lianyin_share::{
    frontend_wake::FrontendWakeHandle,
    structs::{
        emit::{ControlAuthorityChangedMsg, ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
        player_state::ZoneControlAuthorityState,
        zone_control::{ZoneTarget, ZoneViewInterests},
    },
};

async fn barrier(source: &mpsc::UnboundedSender<Emt>, effects: &mut mpsc::UnboundedReceiver<Emt>) {
    source.send(super::tests::barrier()).unwrap();
    assert!(matches!(effects.recv().await.unwrap(), Emt::Warning(_)));
}

#[tokio::test]
async fn desktop_wake_latest_shared_publication_is_readable_and_preserves_next_drain() {
    let (ivk_tx, _backend) = mpsc::channel(8);
    let backend = crate::invoke_sender::InvokeSender { ivk_tx };
    let views = interests::spawn(&Handle::current(), &backend);
    let bus = DesktopWakeBus::new(FrontendWakeHandle::default());
    let (source, receiver) = mpsc::unbounded_channel();
    let (ingress, mut effects) = spawn(
        &Handle::current(),
        receiver,
        RuntimeInputs {
            wake: Some(LatestPlaybackWake::new(bus.handle(), views.clone())),
            ..Default::default()
        },
    );
    let store = ingress.store();
    let (notified, mut wakes) = mpsc::unbounded_channel();
    let published = store.clone();
    bus.register_callback(move || notified.send(published.snapshot()).map_err(|error| error.to_string()));
    let local = crate::zone_test_support::target("a");
    let a = ZoneTarget {
        host_endpoint_id: "5866666666666666666666666666666666666666666666666666666666666666"
            .parse()
            .unwrap(),
        ..local.clone()
    };
    let b = ZoneTarget {
        zone_id: "b".into(),
        ..a.clone()
    };
    let Emt::ControlAuthorityChanged(mut publication) = super::tests::authority() else {
        unreachable!()
    };
    publication.snapshot.authority = ZoneControlAuthorityState::Active { target: a.clone() };
    publication.snapshot.summaries.clear();
    source
        .send(Emt::ControlAuthorityChanged(ControlAuthorityChangedMsg {
            ..publication
        }))
        .unwrap();
    let send = |target: &ZoneTarget, revision, title: &str, started| {
        if started {
            source
                .send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                    target: target.clone(),
                    generation: 1,
                    update: ZoneSharedObservationUpdate::Started,
                }))
                .unwrap();
        }
        let mut snapshot = super::tests::shared_snapshot(target, title);
        snapshot.snapshot_revision = revision;
        source
            .send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                target: target.clone(),
                generation: 1,
                update: ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot)),
            }))
            .unwrap();
    };
    send(&a, 1, "Paused A1", true);
    barrier(&source, &mut effects).await;
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::with_store(store))
        .insert_resource(ingress)
        .add_plugins((PlayerStateCachePlugin, PlaybackProjectionPlugin));
    apply_latest_playback(app.world_mut());
    bus.complete_update_drain(bus.begin_update_drain());
    while wakes.try_recv().is_ok() {}

    send(&a, 2, "Paused A2", false);
    barrier(&source, &mut effects).await;
    let ready = wakes.recv().await.unwrap();
    assert_eq!(
        ready.effective_current_state().unwrap().title.as_deref(),
        Some("Paused A2"),
        "wake happens after source adoption, without a local player tick"
    );
    let drain = bus.begin_update_drain();
    apply_latest_playback(app.world_mut());
    send(&a, 3, "Paused A3", false);
    barrier(&source, &mut effects).await;
    assert!(wakes.try_recv().is_err(), "one update is already in flight");
    bus.complete_update_drain(drain);
    assert_eq!(
        wakes
            .recv()
            .await
            .unwrap()
            .effective_current_state()
            .unwrap()
            .title
            .as_deref(),
        Some("Paused A3")
    );
    apply_latest_playback(app.world_mut());
    assert_eq!(
        app.world()
            .resource::<CurrentZonePlaybackProjection>()
            .snapshot()
            .unwrap()
            .title
            .as_deref(),
        Some("Paused A3")
    );
    bus.complete_update_drain(bus.begin_update_drain());

    let before = bus.snapshot().requested_generation;
    send(&b, 1, "Unshown B1", true);
    barrier(&source, &mut effects).await;
    assert_eq!(
        bus.snapshot().requested_generation,
        before,
        "an unshown noncurrent Zone does not wake the UI"
    );
    views.publish(ZoneViewInterests {
        targets: vec![b.clone()],
        ..Default::default()
    });
    send(&b, 2, "Shown B2", false);
    barrier(&source, &mut effects).await;
    assert_eq!(
        wakes.recv().await.unwrap().observed_snapshot(&b).unwrap().name,
        "Shown B2"
    );
}
