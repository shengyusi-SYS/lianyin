use super::*;
use crate::ui::playback_projection::PlaybackProjectionPlugin;

// T1: actual cache observers and current projection. Unrelated notifications must
// still update their cache entries without publishing a new current snapshot.
#[test]
fn unrelated_notifications_preserve_current_projection_while_cache_and_switches_update() {
    let mut app = App::new();
    app.add_plugins((PlayerStateCachePlugin, PlaybackProjectionPlugin));
    let current_music = MusicId::new();
    let other_music = MusicId::new();
    {
        let mut cache = app.world_mut().resource_mut::<PlayerStateCache>();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("a"),
            },
            summaries: Vec::new(),
        });
        for (zone, music) in [("a", &current_music), ("b", &other_music)] {
            assert!(cache.apply_player_state_change(&PlayerState {
                zone_id: zone.into(),
                control_authority_revision: Some(1),
                music_id: Some(music.clone()),
                title: Some(zone.into()),
                ..default()
            }));
        }
    }
    app.update();
    let initial = app
        .world()
        .resource::<CurrentZonePlaybackProjection>()
        .snapshot_shared()
        .unwrap();
    app.world_mut().clear_trackers();
    app.world_mut().trigger(PlayerStateChange {
        state: PlayerState {
            zone_id: "b".into(),
            title: Some("Other received".into()),
            ..default()
        },
        cache_already_applied: false,
    });
    assert_eq!(
        app.world().resource::<PlayerStateCache>().states_by_zone["b"]
            .title
            .as_deref(),
        Some("Other received")
    );
    assert!(
        !app.world()
            .get_resource_ref::<CurrentZonePlaybackProjection>()
            .unwrap()
            .is_changed()
    );
    app.world_mut().trigger(ZoneSyncChanged {
        snapshot: ZoneSyncSnapshot {
            zone_id: "b".into(),
            snapshot_version: 3,
            ..default()
        },
    });
    assert_eq!(
        app.world().resource::<PlayerStateCache>().latest_zone_sync_versions["b"],
        3
    );
    assert!(
        !app.world()
            .get_resource_ref::<CurrentZonePlaybackProjection>()
            .unwrap()
            .is_changed()
    );
    app.world_mut().trigger(MusicMetadataUpdated(
        vec![MusicMeta {
            id: other_music,
            title: "Other metadata".into(),
            ..default()
        }]
        .into(),
    ));
    assert_eq!(
        app.world().resource::<PlayerStateCache>().states_by_zone["b"]
            .title
            .as_deref(),
        Some("Other metadata")
    );
    let projection = app.world().get_resource_ref::<CurrentZonePlaybackProjection>().unwrap();
    assert!(!projection.is_changed());
    assert!(std::sync::Arc::ptr_eq(&initial, &projection.snapshot_shared().unwrap()));

    app.world_mut().trigger(MusicMetadataUpdated(
        vec![MusicMeta {
            id: current_music,
            title: "Current metadata".into(),
            ..default()
        }]
        .into(),
    ));
    assert_eq!(
        app.world().resource::<CurrentZonePlaybackProjection>().title_text(),
        "Current metadata"
    );
    app.world_mut().trigger(PlayerStateChange {
        state: PlayerState {
            zone_id: "a".into(),
            control_authority_revision: Some(1),
            volume: Some(0.75),
            ..default()
        },
        cache_already_applied: false,
    });
    assert_eq!(
        app.world()
            .resource::<CurrentZonePlaybackProjection>()
            .snapshot()
            .unwrap()
            .volume,
        Some(0.75)
    );
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 1,
        snapshot: ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("b"),
            },
            summaries: Vec::new(),
        },
    });
    let projection = app.world().resource::<CurrentZonePlaybackProjection>();
    assert_eq!(projection.zone_id(), Some("b"));
    assert_eq!(projection.title_text(), "Other metadata");
}
