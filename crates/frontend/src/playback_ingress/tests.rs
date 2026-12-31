//! T2: actual runtime receiver, a FIFO business-effect barrier, and World installation.
//! Uses real cache/projection/list observers; there is no window, device or external IO.
use super::*;
use crate::ui::{
    playback_projection::{PlaybackProjectionPlugin, current_zone::CurrentZonePlaybackProjection},
    player_state_cache::{PlayerStateCache, PlayerStateCachePlugin},
    ui_event::{PlayerStateChange, ZoneSharedStateChanged},
};
use lianyin_share::structs::{
    emit::{
        ControlAuthorityChangedMsg, WarningMsg, ZoneSharedObservationMsg, ZoneSharedObservationUpdate,
        ZoneSyncChangedMsg,
    },
    player_state::{
        PlaybackPosition, PlaybackState, PlayerState, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot,
        ZoneControlAuthorityState, ZoneSyncSnapshot,
    },
    zone_control::{ZoneAccessError, ZoneCapabilities, ZoneQueues, ZoneSharedSnapshot, ZoneTarget},
};

#[derive(Resource, Default)]
struct Installed(Vec<(String, Option<PlaybackState>)>);

#[derive(Resource, Default)]
struct AudioInputsInstalled(Vec<(String, u64)>);

#[tokio::test]
async fn audio_resource_runtime_inputs_install_latest_once_and_reject_stale_read() {
    use lianyin_share::structs::audio_input::ZoneAudioInputs;

    let (send, receive) = mpsc::unbounded_channel();
    let (ingress, mut effects) = spawn(&Handle::current(), receive, Default::default());
    let store = ingress.store();
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::with_store(store.clone()))
        .insert_resource(ingress)
        .init_resource::<AudioInputsInstalled>()
        .add_plugins(PlayerStateCachePlugin)
        .add_observer(
            |event: On<AudioInputsChangedEvent>, mut seen: ResMut<AudioInputsInstalled>| {
                seen.0.push((event.0.zone_id.clone(), event.0.revision));
            },
        );
    let mut snapshot = ZoneAudioInputs {
        zone_id: "a".into(),
        instance_id: uuid::Uuid::from_u128(8),
        revision: 1,
        ..Default::default()
    };
    for revision in 1..=3 {
        snapshot.revision = revision;
        send.send(Emt::AudioInputsChanged(snapshot.clone())).unwrap();
    }
    send.send(barrier()).unwrap();
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(2), effects.recv())
            .await
            .unwrap()
            .unwrap(),
        Emt::Warning(_)
    ));
    assert!(effects.is_empty(), "input facts must not queue UI history");
    assert_eq!(store.snapshot().zone_audio_inputs("a").unwrap().revision, 3);
    assert!(
        app.world()
            .resource::<PlayerStateCache>()
            .zone_audio_inputs("a")
            .is_none()
    );
    assert!(
        !app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_audio_inputs_read(
                ZoneAudioInputs {
                    revision: 1,
                    ..snapshot
                },
                None,
            )
    );
    apply_latest_playback(app.world_mut());
    assert_eq!(
        app.world()
            .resource::<PlayerStateCache>()
            .zone_audio_inputs("a")
            .unwrap()
            .revision,
        3
    );
    assert_eq!(app.world().resource::<AudioInputsInstalled>().0, vec![("a".into(), 3)]);
    apply_latest_playback(app.world_mut());
    assert_eq!(app.world().resource::<AudioInputsInstalled>().0.len(), 1);
    drop(effects);
}

pub(super) fn authority() -> Emt {
    Emt::ControlAuthorityChanged(ControlAuthorityChangedMsg {
        publication_revision: 1,
        snapshot: ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("a").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("a"),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "a".into(),
                snapshot_version: Some(11),
                is_available: true,
                can_accept_controls: true,
                sync_state: lianyin_share::structs::player_state::ZoneSyncState::Disabled,
            }],
        },
    })
}

pub(super) fn shared_snapshot(target: &ZoneTarget, title: &str) -> ZoneSharedSnapshot {
    ZoneSharedSnapshot {
        workspace: ZoneQueues {
            target: target.clone(),
            revision: 0,
            queues: Vec::new(),
        },
        queue_metadata: None,
        target: target.clone(),
        host_runtime_epoch: uuid::Uuid::from_u128(1),
        output_levels: Default::default(),
        output_device_names: Default::default(),
        snapshot_revision: 1,
        input_id: 7,
        playback_intent: PlaybackState::Paused,
        name: title.into(),
        player: PlayerState {
            zone_id: target.zone_id.clone(),
            title: Some(title.into()),
            playback_state: Some(PlaybackState::Paused),
            ..Default::default()
        },
        sync: lianyin_share::structs::player_state::ZoneSyncSnapshot {
            zone_id: target.zone_id.clone(),
            ..Default::default()
        },
        devices: Vec::new(),
        members: Vec::new(),
        overlay: None,
        caller_capabilities: ZoneCapabilities::ALL,
        queues: Vec::new(),
        cleanup: Vec::new(),
    }
}

#[tokio::test]
async fn multizone_state_suspended_shared_lifecycle_installs_each_complete_target() {
    let local = crate::zone_test_support::target("room");
    let a = ZoneTarget {
        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap(),
        ..local.clone()
    };
    let b = ZoneTarget {
        host_endpoint_id: "5866666666666666666666666666666666666666666666666666666666666666"
            .parse()
            .unwrap(),
        ..local.clone()
    };
    let (send, receive) = mpsc::unbounded_channel();
    let (ingress, mut effects) = spawn(&Handle::current(), receive, Default::default());
    send.send(Emt::ControlAuthorityChanged(ControlAuthorityChangedMsg {
        publication_revision: 1,
        snapshot: ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active { target: a.clone() },
            summaries: Vec::new(),
        },
    }))
    .unwrap();
    for (target, generation, title) in [(&a, 1, "Room A"), (&b, 2, "Room B")] {
        for update in [
            ZoneSharedObservationUpdate::Started,
            ZoneSharedObservationUpdate::Snapshot(Box::new(shared_snapshot(target, title))),
        ] {
            send.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                target: target.clone(),
                generation,
                update,
            }))
            .unwrap();
        }
    }
    send.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
        target: a.clone(),
        generation: 1,
        update: ZoneSharedObservationUpdate::Unavailable(ZoneAccessError::HostUnavailable),
    }))
    .unwrap();
    send.send(barrier()).unwrap();
    assert!(matches!(effects.recv().await.unwrap(), Emt::Warning(_)));
    assert!(effects.is_empty());
    let store = ingress.store();
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::with_store(store));
    app.insert_resource(ingress)
        .insert_resource(SharedInstalled::default())
        .add_plugins((PlayerStateCachePlugin, PlaybackProjectionPlugin))
        .add_observer(|event: On<ZoneSharedStateChanged>, mut seen: ResMut<SharedInstalled>| {
            seen.0.push(event.target.clone());
        });
    apply_latest_playback(app.world_mut());
    let cache = app.world().resource::<PlayerStateCache>();
    assert_eq!(cache.observed_snapshot(&a).unwrap().name, "Room A");
    assert_eq!(cache.observed_snapshot(&b).unwrap().name, "Room B");
    assert!(!cache.shared_target_available(&a));
    assert!(cache.shared_target_available(&b));
    let projection = app.world().resource::<CurrentZonePlaybackProjection>();
    assert_eq!(projection.snapshot().unwrap().title.as_deref(), Some("Room A"));
    let seen = &app.world().resource::<SharedInstalled>().0;
    assert_eq!(seen.len(), 2);
    assert!(seen.contains(&a) && seen.contains(&b));
    drop(effects);
    send.closed().await;
}

#[derive(Resource, Default)]
struct SharedInstalled(Vec<ZoneTarget>);

#[tokio::test]
async fn multizone_state_metadata_redirect_supersedes_earlier_pending_metadata() {
    use crate::ui::widget::pooled_music_list::{MusicListDataSource, PooledMusicData, PooledMusicListPlugin};
    use lianyin_share::structs::{invoke::PlaylistTrackEntry, music::MusicListEntryId};
    let old = MusicMeta {
        id: uuid::Uuid::from_u128(31).into(),
        title: "Old".into(),
        ..Default::default()
    };
    let new = MusicMeta {
        id: uuid::Uuid::from_u128(32).into(),
        title: "New".into(),
        ..Default::default()
    };
    let (send, receive) = mpsc::unbounded_channel();
    let (ingress, mut effects) = spawn(&Handle::current(), receive, Default::default());
    send.send(Emt::MusicMetadataUpdated(vec![old.clone()].into())).unwrap();
    send.send(Emt::MusicMetadataUpdated(MusicMetadataUpdatedMsg {
        metas: vec![new.clone()],
        redirects: vec![MusicIdentityRedirect {
            previous_id: old.id.clone(),
            effective_id: new.id.clone(),
        }],
        ..Default::default()
    }))
    .unwrap();
    send.send(barrier()).unwrap();
    assert!(matches!(effects.recv().await.unwrap(), Emt::Warning(_)));
    let source = MusicListDataSource::from_playlist_tracks(
        "queue".into(),
        vec![PlaylistTrackEntry {
            live_source: None,
            entry_id: MusicListEntryId::new(),
            sort_order: 0,
            music_id: old.id.clone(),
            music: old.clone(),
        }],
        1,
    );
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::with_store(ingress.store()));
    app.insert_resource(ingress)
        .add_plugins((PlayerStateCachePlugin, PlaybackProjectionPlugin, PooledMusicListPlugin));
    let row = app
        .world_mut()
        .spawn((
            PooledMusicData(source.items[0].clone()),
            ui_widget::PooledListItem { data_index: Some(0) },
            source,
        ))
        .id();
    apply_latest_playback(app.world_mut());
    app.world_mut().flush();
    let item = &app.world().get::<MusicListDataSource>(row).unwrap().items[0];
    assert_eq!(
        item.music, new,
        "the later identity confirmation must win over earlier metadata"
    );
    assert_eq!(
        item.reference_music_id(),
        &old.id,
        "Queue references must retain their original identity"
    );
    assert!(app.world().get::<ui_widget::NeedRebind>(row).is_some());
    drop(effects);
    send.closed().await;
}

pub(super) fn barrier() -> Emt {
    Emt::Warning(WarningMsg {
        i18n_key: "synthetic-business-result".into(),
        args: Default::default(),
    })
}

#[tokio::test]
async fn multizone_state_topology_publications_retain_adopted_paused_baseline() {
    let (send, receive) = mpsc::unbounded_channel();
    let (ingress, mut effects) = spawn(&Handle::current(), receive, Default::default());
    send.send(authority()).unwrap();
    send.send(Emt::ZoneSyncChanged(ZoneSyncChangedMsg {
        snapshot: ZoneSyncSnapshot {
            zone_id: "a".into(),
            snapshot_version: 11,
            ..Default::default()
        },
    }))
    .unwrap();
    let seed = PlayerState {
        zone_id: "a".into(),
        control_authority_revision: Some(1),
        control_authority_publication_revision: Some(1),
        zone_sync_snapshot_version: Some(11),
        playback_input_id: Some(3),
        music_id: Some(uuid::Uuid::from_u128(31).into()),
        music_list_id: Some("queue-a".into()),
        play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
            entry_id: uuid::Uuid::from_u128(3).into(),
        }),
        playback_state: Some(PlaybackState::Paused),
        title: Some("Paused A".into()),
        ..Default::default()
    };
    send.send(Emt::PlayerStateChanged(seed.clone())).unwrap();
    send.send(barrier()).unwrap();
    assert!(matches!(effects.recv().await.unwrap(), Emt::Warning(_)));
    let store = ingress.store();
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::with_store(store.clone()))
        .insert_resource(ingress)
        .add_plugins((PlayerStateCachePlugin, PlaybackProjectionPlugin));
    apply_latest_playback(app.world_mut());
    let current = app
        .world()
        .resource::<CurrentZonePlaybackProjection>()
        .snapshot_shared()
        .unwrap();
    let version = store.snapshot().realtime_version("a");

    // A nonselected owner publishes its own sync and a global summary update;
    // it does not promise another A seed or tick, particularly while A is paused.
    send.send(Emt::ZoneSyncChanged(ZoneSyncChangedMsg {
        snapshot: ZoneSyncSnapshot {
            zone_id: "b".into(),
            snapshot_version: 12,
            ..Default::default()
        },
    }))
    .unwrap();
    let Emt::ControlAuthorityChanged(mut publication) = authority() else {
        unreachable!()
    };
    publication.publication_revision = 2;
    publication.snapshot.summaries.push(ZoneAuthoritySummary {
        zone_id: "b".into(),
        snapshot_version: Some(12),
        is_available: true,
        can_accept_controls: true,
        sync_state: lianyin_share::structs::player_state::ZoneSyncState::Disabled,
    });
    send.send(Emt::ControlAuthorityChanged(publication.clone())).unwrap();
    send.send(barrier()).unwrap();
    assert!(matches!(effects.recv().await.unwrap(), Emt::Warning(_)));
    apply_latest_playback(app.world_mut());
    assert!(Arc::ptr_eq(
        &current,
        &app.world()
            .resource::<CurrentZonePlaybackProjection>()
            .snapshot_shared()
            .unwrap()
    ));

    // Removing an output also advances A's own sync version, without changing
    // its control target or producing a new track. No tick follows while paused.
    send.send(Emt::ZoneSyncChanged(ZoneSyncChangedMsg {
        snapshot: ZoneSyncSnapshot {
            zone_id: "a".into(),
            snapshot_version: 12,
            ..Default::default()
        },
    }))
    .unwrap();
    publication.publication_revision = 3;
    publication.snapshot.summaries[0].snapshot_version = Some(12);
    send.send(Emt::ControlAuthorityChanged(publication)).unwrap();
    let mut late = seed;
    late.title = Some("Stale incoming A".into());
    send.send(Emt::PlayerStateChanged(late)).unwrap();
    send.send(barrier()).unwrap();
    assert!(matches!(effects.recv().await.unwrap(), Emt::Warning(_)));
    assert!(effects.is_empty());
    apply_latest_playback(app.world_mut());

    let cache = app.world().resource::<PlayerStateCache>();
    assert_eq!(
        cache.effective_current_state().and_then(|state| state.title.as_deref()),
        Some("Paused A")
    );
    assert!(
        matches!(cache.current_entry_intent(), Some(lianyin_share::structs::zone_control::ZoneEntryIntent::Queue { queue_id, .. }) if queue_id == "queue-a")
    );
    assert_eq!(
        cache.effective_current_hydration_state(),
        crate::playback_state::PlayerStateHydrationState::PlayerStateHydrated
    );
    assert_eq!(
        cache.realtime_version("a"),
        version,
        "the old incoming seed stays rejected"
    );
    assert_eq!(cache.zone_sync_snapshot("a").unwrap().snapshot_version, 12);
    let projection = app.world().resource::<CurrentZonePlaybackProjection>();
    assert_eq!(
        projection.snapshot().and_then(|state| state.title.as_deref()),
        Some("Paused A")
    );
    drop(effects);
    send.closed().await;
}

#[tokio::test]
async fn multizone_state_suspended_ui_installs_merged_latest_without_replaying_fifo() {
    let (send, receive) = mpsc::unbounded_channel();
    let (ingress, mut effects) = spawn(&Handle::current(), receive, Default::default());
    send.send(authority()).unwrap();
    send.send(Emt::ZoneSyncChanged(ZoneSyncChangedMsg {
        snapshot: ZoneSyncSnapshot {
            zone_id: "a".into(),
            snapshot_version: 11,
            ..Default::default()
        },
    }))
    .unwrap();
    send.send(Emt::PlayerStateChanged(PlayerState {
        zone_id: "a".into(),
        control_authority_revision: Some(1),
        control_authority_publication_revision: Some(1),
        zone_sync_snapshot_version: Some(11),
        playback_input_id: Some(3),
        music_id: Some(uuid::Uuid::from_u128(31).into()),
        music_list_id: Some("queue-a".into()),
        play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
            entry_id: uuid::Uuid::from_u128(3).into(),
        }),
        playback_state: Some(PlaybackState::Playing),
        volume: Some(0.65),
        source_failure: Some(Default::default()),
        title: Some("Initial".into()),
        ..Default::default()
    }))
    .unwrap();
    for current_ms in 0..1_000 {
        send.send(Emt::PlayerStateChanged(PlayerState {
            zone_id: "a".into(),
            control_authority_revision: Some(1),
            playback_position: Some(PlaybackPosition {
                current_ms,
                total_ms: 10_000,
                buffer_fill: 0.0,
            }),
            ..Default::default()
        }))
        .unwrap();
    }
    send.send(Emt::PlayerStateChanged(PlayerState {
        zone_id: "b".into(),
        playback_state: Some(PlaybackState::Playing),
        ..Default::default()
    }))
    .unwrap();
    send.send(Emt::PlayerStateChanged(PlayerState {
        zone_id: "a".into(),
        control_authority_revision: Some(1),
        playback_state: Some(PlaybackState::Paused),
        title: Some("Final".into()),
        ..Default::default()
    }))
    .unwrap();
    send.send(barrier()).unwrap();

    // The real receiver has accepted every preceding state before forwarding this effect.
    let effect = effects.recv().await.unwrap();
    assert!(
        matches!(&effect, Emt::Warning(msg) if msg.i18n_key == "synthetic-business-result"),
        "playback state must not remain in the UI effect FIFO: {}",
        effect.variant_name()
    );
    assert!(effects.is_empty());

    let store = ingress.store();
    let received_version = store.snapshot().realtime_version("a");
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::with_store(store.clone()));
    app.insert_resource(ingress)
        .init_resource::<Installed>()
        .add_plugins((PlayerStateCachePlugin, PlaybackProjectionPlugin))
        .add_observer(
            |event: On<PlayerStateChange>,
             cache: Res<PlayerStateCache>,
             projection: Res<CurrentZonePlaybackProjection>,
             mut installed: ResMut<Installed>| {
                assert!(event.cache_already_applied);
                assert_eq!(cache.states_by_zone["a"].title.as_deref(), Some("Final"));
                assert_eq!(projection.snapshot().unwrap().title.as_deref(), Some("Final"));
                installed
                    .0
                    .push((event.state.zone_id.clone(), event.state.playback_state));
            },
        );
    apply_latest_playback(app.world_mut());
    let cache = app.world().resource::<PlayerStateCache>();
    assert_eq!(cache.states_by_zone["a"].volume, Some(0.65));
    assert_eq!(
        cache.states_by_zone["a"].playback_position.as_ref().unwrap().current_ms,
        999
    );
    assert_eq!(cache.states_by_zone["a"].playback_state, Some(PlaybackState::Paused));
    assert!(
        matches!(cache.current_entry_intent(), Some(lianyin_share::structs::zone_control::ZoneEntryIntent::Queue { queue_id, .. }) if queue_id == "queue-a")
    );
    assert_eq!(cache.zone_sync_snapshot("a").unwrap().snapshot_version, 11);
    assert!(
        cache.states_by_zone["a"]
            .source_failure
            .as_ref()
            .unwrap()
            .notices
            .is_empty()
    );
    assert_eq!(
        cache.realtime_version("a"),
        received_version,
        "notices must not reduce the adopted facts twice"
    );
    assert_eq!(app.world().resource::<Installed>().0.len(), 2);
    apply_latest_playback(app.world_mut());
    assert_eq!(
        app.world().resource::<Installed>().0.len(),
        2,
        "no new tick is needed, and unchanged state is not replayed"
    );

    drop(effects);
    send.closed().await;
}
