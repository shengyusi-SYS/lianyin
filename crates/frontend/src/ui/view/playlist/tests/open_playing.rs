use super::*;
use crate::{
    router_setup::test_support::{normal_ui_layout_app_with_native_widgets, settle_navigation},
    ui::{playback_projection::selection_feedback::selection_task, view::player},
};
use lianyin_share::structs::player_state::{PlaybackSelectionPhase, PlaybackSelectionProjection, PlaybackState};

#[tokio::test]
async fn queue_root_waits_for_external_selection_and_locates_the_adopted_entry() {
    assert_external_selection_located(PlaybackSelectionPhase::Adopted, PlaybackState::Playing).await;
}

#[tokio::test]
async fn queue_root_locates_the_resolved_entry_after_audio_load_failure() {
    assert_external_selection_located(PlaybackSelectionPhase::SettledUncommitted, PlaybackState::Error).await;
}

async fn assert_external_selection_located(phase: PlaybackSelectionPhase, playback: PlaybackState) {
    let mut app = configure_routed_playlist_app(normal_ui_layout_app_with_native_widgets());
    app.finish();
    app.cleanup();
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    settle_navigation(&mut app);

    let cache = app.world().resource::<PlayerStateCache>();
    let guard = cache.current_playback_guard().unwrap();
    let mut selection = selection_task(&mut app.world_mut().commands(), guard, None, |_| async {
        Ok((None, CommandQueue::default()))
    });
    app.world_mut().flush();
    let request_id = app
        .world()
        .resource::<CurrentZonePlaybackProjection>()
        .snapshot()
        .unwrap()
        .selection
        .unwrap()
        .request_id;

    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    settle_navigation(&mut app);
    let owner = routed_playlist_owner(&app);
    assert!(
        app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
        "opening Queue while the source selection is pending must not load the remembered list"
    );

    if phase == PlaybackSelectionPhase::SettledUncommitted {
        let (ivk_tx, _rx) = mpsc::channel(1);
        selection.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap()
            .apply(app.world_mut());
    }
    let mut state = PlayerState::new()
        .with_zone_id("zone-a".into())
        .with_control_authority_revision(1)
        .with_playback_state(playback)
        .with_music_list_id("queue-a".into())
        .with_play_cursor(PlayCursor::ExplicitEntry {
            entry_id: explicit_entry("retained-song-25"),
        });
    state.selection = Some(PlaybackSelectionProjection {
        request_id,
        phase,
        can_navigate: true,
    });
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(&state);
    refresh_current_zone_projection_resource(app.world_mut());
    app.update();

    app.insert_resource(PlaylistExpectedWindow("queue-a"));
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 40, None)
        .await
        .apply(app.world_mut());
    let data = app.world().get::<MusicListDataSource>(owner).unwrap();
    let queue = data.zone_queue.as_ref().unwrap();
    assert_eq!(queue.queue_id, "queue-a");
    assert_eq!(
        app.world()
            .get::<locate::LocatePlayingQueue>(owner)
            .map(|intent| &intent.0),
        Some(queue)
    );
    for _ in 0..5 {
        app.update();
    }
    let position = app
        .world_mut()
        .query::<(&PlaylistListOwner, &ScrollPosition)>()
        .iter(app.world())
        .find(|(list_owner, _)| list_owner.0 == owner)
        .unwrap()
        .1;
    assert!(position.y > 600.0, "the resolved track must be scrolled into view");
    assert!(app.world().get::<locate::LocatePlayingQueue>(owner).is_none());
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}

#[tokio::test]
async fn fullscreen_queue_opens_playing_list_with_locate_intent() {
    let mut app = configure_routed_playlist_app(normal_ui_layout_app_with_native_widgets());
    app.add_plugins(player::PlayerViewPlugin);
    app.init_resource::<crate::ui::widget::zone_volume::ZoneVolumeRequests>();
    player::panels::install(&mut app);
    register_page_fixture(&mut app, R_PLAYER, player::build);
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: explicit_entry("retained-song-25"),
                }),
        );
    refresh_current_zone_projection_resource(app.world_mut());
    app.insert_resource(PlaylistExpectedWindow("queue-a"));
    app.finish();
    app.cleanup();
    push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
    settle_navigation(&mut app);
    let host = routed_playlist_owner(&app);
    let opener = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find_map(|(entity, name)| (name.as_str() == "player-queue").then_some(entity))
        .expect("fullscreen Queue button");
    app.world_mut().trigger(ui_widget::TapActivate { entity: opener });
    app.world_mut().flush();
    app.update();
    let owner = surface::active_container(app.world_mut()).expect("Queue panel on the current page");
    assert_ne!(owner, host);
    // The real loader must read A with B still saved as the browse Queue.
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 40, None)
        .await
        .apply(app.world_mut());
    let data = app.world().get::<MusicListDataSource>(owner).unwrap();
    let queue = data.zone_queue.as_ref().unwrap();
    assert_eq!(queue.queue_id, "queue-a");
    // The real-window fixture covers the popover's CSS and viewport. Here
    // the production action must hand the same Queue to the shared locator.
    assert!(
        app.world()
            .get::<locate::LocatePlayingQueue>(owner)
            .is_some_and(|intent| &intent.0 == queue)
    );
    assert_eq!(routed_playlist_owner(&app), host);
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}
