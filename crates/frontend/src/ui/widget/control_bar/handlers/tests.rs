use anyhow::anyhow;
use bevy::{
    a11y::AccessibilityNode,
    app::App,
    camera::NormalizedRenderTarget,
    image::Image,
    picking::{
        events::{Pointer, PointerDragEnd},
        pointer::{Location, PointerButton, PointerId},
    },
    prelude::*,
};
use lianyin_share::structs::invoke::Ivk;
use lianyin_share::structs::music::{MusicId, MusicListEntryId};
use lianyin_share::structs::player_state::{
    PlaybackPosition, PlaybackState, PlayerState, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot,
    ZoneControlAuthorityState, ZoneSyncState,
};
use lianyin_share::structs::playlist_order::{QueueWorkingOrderSummary, WorkingOrderAuthorityState};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::playback_display::PlaybackFallbackText;
use crate::plugin::AsyncTask;
use crate::ui::playback_display_clock::PlaybackDisplayClock;
use crate::ui::player_state_cache::{PlayerStateCache, PlayerStateCachePlugin};
use crate::ui::ui_event::{ControlAuthorityChanged, PlayerStateChange, WarningEvent};
use crate::ui::widget::control_bar::handlers::state_sync::{
    sync_control_bar_play_button, update_control_bar_from_state,
};
use crate::ui::widget::control_bar::handlers::{
    finish_control_bar_play_invoke, sync_control_bar_buttons, sync_control_bar_progress_from_display_clock,
};
use crate::ui::widget::control_bar::{
    CurrentPlayingPlaylistEntry, PlaybackModeInvokeGate, UiControlBarPlayBtn, UiControlBarPlayBtnLoading,
};
use lianyin_share::structs::player_state::ZoneTransportPreference;

use super::{
    ControlBarCoverState, ControlBarZoneId, CtrlNext, CtrlPlay, CtrlPrev, CurrentPlayingTrack, SliderValue,
    UiControlBarArtist, UiControlBarCover, UiControlBarMarker, UiControlBarPlayBtnPaused, UiControlBarPlayBtnPlaying,
    UiControlBarProgress, UiControlBarProgressDragging, UiControlBarProgressTotalMs, UiControlBarTitle, UiZoneId,
    sync_control_bar_cover_from_projected_state,
};

use super::playback_mode::{PlaybackModeGateField, finish_playback_mode_invoke, playback_mode_button_availability};
use crate::ui::widget::playback_cover::PlaybackCoverPlaceholder;

fn slider_node() -> AccessibilityNode {
    AccessibilityNode(accesskit::Node::new(accesskit::Role::Slider))
}

fn assert_progress_caption(world: &mut World, expected: &str) {
    let mut nodes = world.query_filtered::<&AccessibilityNode, With<UiControlBarProgress>>();
    assert_eq!(nodes.single(world).unwrap().value(), Some(expected));
}

fn test_music_id(seed: &str) -> MusicId {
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

fn test_entry_id(seed: &str) -> MusicListEntryId {
    let mut bytes = [0_u8; 16];
    for (index, byte) in format!("entry:{seed}").bytes().enumerate() {
        let primary = index % 16;
        let secondary = (index * 7 + 3) % 16;
        bytes[primary] = bytes[primary].wrapping_add(byte);
        bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).into()
}

#[derive(Resource, Default)]
struct WarningCount(u32);

#[derive(Resource, Default)]
struct PlaybackFeedbackCapture {
    warning_keys: Vec<String>,
    async_task_count: usize,
}

#[derive(Resource, Default)]
struct CapturedControlBarTasks(Vec<AsyncTask>);

fn capture_control_bar_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedControlBarTasks>) {
    tasks.0.push(AsyncTask(event.0.take()));
}

#[test]
fn control_bar_playback_actions_without_authority_warn_and_do_not_spawn_tasks() {
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::default())
        .insert_resource(ControlBarZoneId(String::new()))
        .init_resource::<PlaybackDisplayClock>()
        .init_resource::<Time<Real>>()
        .init_resource::<PlaybackFeedbackCapture>()
        .add_observer(super::on_ctrl_play)
        .add_observer(super::on_ctrl_prev)
        .add_observer(super::on_ctrl_next)
        .add_observer(super::on_progress_slider_changed)
        .add_observer(
            |event: On<WarningEvent>, mut capture: ResMut<PlaybackFeedbackCapture>| {
                capture.warning_keys.push(event.i18n_key.clone());
            },
        )
        .add_observer(|_event: On<AsyncTask>, mut capture: ResMut<PlaybackFeedbackCapture>| {
            capture.async_task_count += 1;
        });

    app.world_mut().trigger(CtrlPlay);
    app.world_mut().trigger(CtrlPrev);
    app.world_mut().trigger(CtrlNext);

    let progress = app
        .world_mut()
        .spawn((
            UiControlBarProgress,
            slider_node(),
            UiControlBarProgressTotalMs { total_ms: 180_000 },
            UiZoneId(String::new()),
            SliderValue(50.0),
        ))
        .id();
    app.world_mut().trigger(bevy::ui_widgets::ValueChange {
        source: progress,
        value: 50.0_f32,
        is_final: true,
    });
    app.world_mut().flush();

    app.world_mut().resource_mut::<ControlBarZoneId>().0 = "zone-a".to_string();
    crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
        facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: false,
                is_available: true,
            }],
        });
    });
    app.world_mut().trigger(CtrlPlay);
    app.world_mut().flush();

    let capture = app.world().resource::<PlaybackFeedbackCapture>();
    assert_eq!(
        capture.warning_keys,
        vec![
            "playback-no-active-zone",
            "playback-no-active-zone",
            "playback-no-active-zone",
            "playback-no-active-zone",
        ]
    );
    assert_eq!(capture.async_task_count, 0);
    assert!(!app.world().entity(progress).contains::<UiControlBarProgressDragging>());
}

fn seed_direct_read_authority(cache: &mut PlayerStateCache, zone_id: &str) {
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target(zone_id.to_string()),
        },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: zone_id.to_string(),
            sync_state: ZoneSyncState::Disabled,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        }],
    });
}

fn build_control_bar_world(zone_id: &str) -> World {
    let mut world = World::new();
    world.insert_resource(crate::i18n::build_i18n("zh-CN"));
    world.insert_resource(PlayerStateCache::default());
    world.insert_resource(PlaybackModeInvokeGate::default());
    world.insert_resource(ControlBarZoneId(zone_id.to_string()));
    world.insert_resource(ControlBarCoverState {
        zone_id: zone_id.to_string(),
        cover_hash: "cover-1".to_string(),
    });
    world.insert_resource(CurrentPlayingTrack(Some(test_music_id("music-1"))));
    world.insert_resource(CurrentPlayingPlaylistEntry(Some(test_entry_id("music-1"))));

    world.spawn((
        Text::new("Old title"),
        UiControlBarTitle,
        UiControlBarMarker,
        UiZoneId(zone_id.to_string()),
    ));
    world.spawn((
        Text::new("Old artist"),
        UiControlBarArtist,
        UiControlBarMarker,
        UiZoneId(zone_id.to_string()),
    ));
    world.spawn((
        UiControlBarCover,
        UiControlBarMarker,
        UiZoneId(zone_id.to_string()),
        ImageNode::new(Handle::<Image>::default()),
    ));
    let cover_entity = world
        .query_filtered::<Entity, With<UiControlBarCover>>()
        .single(&world)
        .expect("cover exists");
    world.spawn((ChildOf(cover_entity), PlaybackCoverPlaceholder, Visibility::Visible));
    world.spawn((UiControlBarPlayBtnPlaying, Visibility::Visible));
    world.spawn((UiControlBarPlayBtnPaused, Visibility::Hidden));
    world.spawn((UiControlBarPlayBtnLoading, Visibility::Hidden));
    world.spawn(UiControlBarPlayBtn);
    world.spawn((
        UiControlBarProgress,
        slider_node(),
        UiControlBarMarker,
        UiZoneId(zone_id.to_string()),
        UiControlBarProgressTotalMs { total_ms: 180_000 },
        SliderValue(23.0),
    ));
    world
}

// T1: an in-flight request must not replace the actionable center with a spinner.
#[test]
fn playback_control_intent_waiting_preserves_center_action() {
    use lianyin_share::structs::player_state::{PlaybackControlAction, PlaybackControlProjection};
    let mut world = build_control_bar_world("zone-a");
    {
        let mut cache = world.resource_mut::<PlayerStateCache>();
        seed_direct_read_authority(&mut cache, "zone-a");
        assert!(cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            control_authority_revision: Some(1),
            playback_state: Some(PlaybackState::Stopped),
            playback_control: Some(PlaybackControlProjection {
                next_action: PlaybackControlAction::Pause,
                waiting_for_playback: true,
            }),
            ..Default::default()
        }));
        assert!(cache.apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            control_authority_revision: Some(1),
            title: Some("metadata patch".into()),
            ..Default::default()
        }));
    }
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(&mut world);
    sync_control_bar_play_button(&mut world, Some(PlaybackState::Stopped));
    world.flush();
    let pause_visible = world
        .query_filtered::<&Visibility, With<UiControlBarPlayBtnPlaying>>()
        .single(&world)
        .is_ok_and(|visibility| *visibility == Visibility::Visible);
    let play_visible = world
        .query_filtered::<&Visibility, With<UiControlBarPlayBtnPaused>>()
        .single(&world)
        .is_ok_and(|visibility| *visibility == Visibility::Visible);
    let waiting_visible = world
        .query_filtered::<&Visibility, With<UiControlBarPlayBtnLoading>>()
        .single(&world)
        .is_ok_and(|visibility| *visibility == Visibility::Visible);
    assert!(
        pause_visible && !play_visible && waiting_visible,
        "preparation must retain its Pause action and independent wait through metadata patches"
    );
}

#[test]
fn control_bar_play_button_maps_playback_states_to_pause_play_or_loading() {
    let mut world = build_control_bar_world("zone-a");

    for (state, playing, paused, loading) in [
        (
            PlaybackState::Playing,
            Visibility::Visible,
            Visibility::Hidden,
            Visibility::Hidden,
        ),
        (
            PlaybackState::Buffering,
            Visibility::Visible,
            Visibility::Hidden,
            Visibility::Visible,
        ),
        (
            PlaybackState::Pausing,
            Visibility::Hidden,
            Visibility::Visible,
            Visibility::Hidden,
        ),
        (
            PlaybackState::Paused,
            Visibility::Hidden,
            Visibility::Visible,
            Visibility::Hidden,
        ),
        (
            PlaybackState::Stopped,
            Visibility::Hidden,
            Visibility::Visible,
            Visibility::Hidden,
        ),
        (
            PlaybackState::Error,
            Visibility::Hidden,
            Visibility::Visible,
            Visibility::Hidden,
        ),
    ] {
        sync_control_bar_play_button(&mut world, Some(state));
        world.flush();

        assert_eq!(
            world
                .query_filtered::<&Visibility, With<UiControlBarPlayBtnPlaying>>()
                .single(&world)
                .copied()
                .ok(),
            Some(playing),
            "playing icon for {state:?}"
        );
        assert_eq!(
            world
                .query_filtered::<&Visibility, With<UiControlBarPlayBtnPaused>>()
                .single(&world)
                .copied()
                .ok(),
            Some(paused),
            "paused icon for {state:?}"
        );
        assert_eq!(
            world
                .query_filtered::<&Visibility, With<UiControlBarPlayBtnLoading>>()
                .single(&world)
                .copied()
                .ok(),
            Some(loading),
            "loading icon for {state:?}"
        );
        let loading_entity = world
            .query_filtered::<Entity, With<UiControlBarPlayBtnLoading>>()
            .single(&world)
            .unwrap();
        assert_eq!(
            world.get::<ui_widget::Spinner>(loading_entity).is_some(),
            loading == Visibility::Visible,
            "animate only the visible loading icon for {state:?}"
        );
        world.clear_trackers();
        sync_control_bar_play_button(&mut world, Some(state));
        assert_eq!(
            world
                .query_filtered::<Entity, Changed<Visibility>>()
                .iter(&world)
                .count(),
            0,
            "unchanged playback state must not rewrite visibility"
        );
    }
}

#[test]
fn control_bar_play_requests_remain_available_while_previous_invoke_waits() {
    // T1: a minimal App exercises the production CtrlPlay/AsyncTask observer boundary
    // without installing the async runner or touching a backend.
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::default())
        .insert_resource(ControlBarZoneId("zone-a".to_string()))
        .insert_resource(ControlBarCoverState::default())
        .init_resource::<PlaybackModeInvokeGate>()
        .init_resource::<PlaybackFeedbackCapture>()
        .add_observer(super::on_ctrl_play)
        .add_observer(|_event: On<AsyncTask>, mut capture: ResMut<PlaybackFeedbackCapture>| {
            capture.async_task_count += 1;
        });

    crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
        facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            }],
        });
    });
    let play_button = app.world_mut().spawn(UiControlBarPlayBtn).id();
    app.world_mut().trigger(CtrlPlay);
    app.world_mut().trigger(CtrlPlay);
    app.world_mut().flush();
    assert_eq!(app.world().resource::<PlaybackFeedbackCapture>().async_task_count, 2);
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(play_button).is_none());
}

#[tokio::test]
async fn control_bar_play_waiting_follows_authoritative_state_not_invoke_completion() {
    // T1: on a remote Zone the control reply can arrive before the playback-state event.
    let mut app = App::new();
    app.add_plugins(PlayerStateCachePlugin)
        .insert_resource(crate::i18n::build_i18n("zh-CN"))
        .insert_resource(ControlBarZoneId("zone-a".to_string()))
        .insert_resource(ControlBarCoverState::default())
        .init_resource::<CurrentPlayingTrack>()
        .init_resource::<CurrentPlayingPlaylistEntry>()
        .init_resource::<PlaybackModeInvokeGate>()
        .init_resource::<CapturedControlBarTasks>()
        .add_observer(capture_control_bar_task)
        .add_observer(super::on_ctrl_play)
        .add_observer(super::on_player_state_change);

    seed_direct_read_authority(&mut app.world_mut().resource_mut::<PlayerStateCache>(), "zone-a");
    crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                playback_state: Some(PlaybackState::Paused),
                ..Default::default()
            },
        );
    });
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());

    let loading_icon = app.world_mut().spawn(UiControlBarPlayBtnLoading).id();
    sync_control_bar_play_button(app.world_mut(), Some(PlaybackState::Paused));
    app.world_mut().trigger(CtrlPlay);
    app.world_mut().flush();

    assert_eq!(app.world().get::<Visibility>(loading_icon), Some(&Visibility::Hidden));

    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedControlBarTasks>().0);
    let mut task = tasks.pop().expect("production observer emits one play task");
    assert!(tasks.is_empty());
    let run = task.0.take().expect("play task has a body");
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let invocation = tokio::spawn(run(crate::invoke_sender::InvokeSender { ivk_tx }));
    let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("play invoke is sent") else {
        panic!("playback interaction must carry its input order");
    };
    let Ivk::SwitchPlayPauseMusic(reply, params) = *request else {
        panic!("unexpected invoke");
    };
    assert_eq!(params.guard.target.zone_id, "zone-a");
    reply
        .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
            zone_id: params.guard.target.zone_id,
        }))
        .expect("reply play success");
    let mut success = invocation
        .await
        .expect("play task does not panic")
        .expect("play task succeeds");
    success.apply(app.world_mut());
    app.world_mut().flush();

    assert_eq!(app.world().get::<Visibility>(loading_icon), Some(&Visibility::Hidden));

    app.world_mut().trigger(PlayerStateChange {
        state: PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            title: Some("Metadata only".to_string()),
            ..Default::default()
        },
        cache_already_applied: false,
    });
    app.world_mut().flush();

    assert_eq!(app.world().get::<Visibility>(loading_icon), Some(&Visibility::Hidden));

    app.world_mut().trigger(PlayerStateChange {
        state: PlayerState {
            zone_id: "zone-a".to_string(),
            control_authority_revision: Some(1),
            playback_state: Some(PlaybackState::Buffering),
            ..Default::default()
        },
        cache_already_applied: false,
    });
    app.world_mut().flush();

    assert_eq!(app.world().get::<Visibility>(loading_icon), Some(&Visibility::Visible));
}

#[test]
fn control_bar_play_failed_invoke_keeps_warning_feedback() {
    // T1: a minimal App captures the real WarningEvent emitted by the completion CQ.
    let mut app = App::new();
    app.init_resource::<PlaybackFeedbackCapture>().add_observer(
        |event: On<WarningEvent>, mut capture: ResMut<PlaybackFeedbackCapture>| {
            capture.warning_keys.push(event.i18n_key.clone());
        },
    );

    let mut failure = finish_control_bar_play_invoke(Err(anyhow!("boom")), "zone-a");
    failure.apply(app.world_mut());
    app.world_mut().flush();

    assert_eq!(
        app.world().resource::<PlaybackFeedbackCapture>().warning_keys,
        vec!["playback-action-failed"]
    );
}

#[test]
fn ui_perf_zone_binding_keeps_equal_nodes_clean_and_updates_new_nodes() {
    let mut world = World::new();
    world.insert_resource(ControlBarZoneId("zone-a".into()));
    world.init_resource::<ControlBarCoverState>();
    let existing = world.spawn((UiControlBarMarker, UiZoneId("zone-a".into()))).id();
    world.clear_trackers();

    let late = world.spawn((UiControlBarMarker, UiZoneId(String::new()))).id();
    super::zone_binding::set_control_bar_zone_binding(&mut world, "zone-a");
    assert!(!world.get_resource_ref::<ControlBarZoneId>().unwrap().is_changed());
    assert!(!world.entity(existing).get_ref::<UiZoneId>().unwrap().is_changed());
    assert_eq!(world.get::<UiZoneId>(late).unwrap().0, "zone-a");
}

#[test]
fn partial_player_state_patch_preserves_current_playing_resources() {
    let mut world = build_control_bar_world("zone-a");
    let fallback = PlaybackFallbackText {
        title: "涟音".to_string(),
        artist: "V.A".to_string(),
    };
    let patch = lianyin_share::structs::player_state::PlayerState {
        zone_id: "zone-a".to_string(),
        playback_state: Some(PlaybackState::Playing),
        playback_position: Some(lianyin_share::structs::player_state::PlaybackPosition {
            current_ms: 12_345,
            total_ms: 180_000,
            buffer_fill: 0.0,
        }),
        ..Default::default()
    };

    update_control_bar_from_state(&mut world, &patch, &fallback, false);
    world.flush();

    assert_eq!(
        world.resource::<CurrentPlayingTrack>().0.as_ref(),
        Some(&test_music_id("music-1"))
    );
    assert_eq!(
        world.resource::<CurrentPlayingPlaylistEntry>().0.as_ref(),
        Some(&test_entry_id("music-1"))
    );
}

// T1: repeated projected snapshots must not invalidate unchanged global UI;
// new nodes and real metadata changes must still receive the current values.
#[test]
fn repeated_control_bar_snapshot_preserves_ui_ticks_and_updates_new_nodes() {
    let mut world = build_control_bar_world("zone-a");
    let fallback = PlaybackFallbackText {
        title: "Fallback".into(),
        artist: "Artist".into(),
    };
    let mut state = PlayerState {
        zone_id: "zone-a".into(),
        title: Some("Track".into()),
        artist: Some("Performer".into()),
        playback_position: Some(PlaybackPosition {
            current_ms: 30_000,
            total_ms: 60_000,
            ..default()
        }),
        ..default()
    };
    update_control_bar_from_state(&mut world, &state, &fallback, false);
    world.flush();
    world.clear_trackers();
    update_control_bar_from_state(&mut world, &state, &fallback, false);
    world.flush();
    assert!(
        world.query::<Ref<Text>>().iter(&world).all(|text| !text.is_changed()),
        "equal metadata must not invalidate text layout"
    );
    assert!(
        world.query::<Ref<SliderValue>>().iter(&world).all(|v| !v.is_changed()),
        "equal position must not invalidate the slider"
    );

    let new_title = world
        .spawn((UiControlBarTitle, UiZoneId("zone-a".into()), Text::new("")))
        .id();
    let new_slider = world
        .spawn((
            UiControlBarProgress,
            UiControlBarProgressTotalMs { total_ms: 0 },
            slider_node(),
            UiZoneId("zone-a".into()),
        ))
        .id();
    update_control_bar_from_state(&mut world, &state, &fallback, false);
    world.flush();
    assert_eq!(world.get::<Text>(new_title).unwrap().as_str(), "Track");
    assert_eq!(world.get::<SliderValue>(new_slider).unwrap().0, 50.0);
    state.title = Some("Next track".into());
    state.playback_position.as_mut().unwrap().current_ms = 0;
    update_control_bar_from_state(&mut world, &state, &fallback, false);
    world.flush();
    assert_eq!(world.get::<Text>(new_title).unwrap().as_str(), "Next track");
    assert_eq!(world.get::<SliderValue>(new_slider).unwrap().0, 0.0);
}

#[test]
fn live_program_updates_control_bar_without_changing_station() {
    use lianyin_share::structs::player_state::{LiveProgram, PlaybackBackgroundIdentity, PlaybackSourceProjection};

    let mut world = build_control_bar_world("zone-a");
    let label = world
        .spawn((UiControlBarTitle, UiZoneId("zone-a".into()), Text::default()))
        .id();
    let subtitle = world
        .spawn((UiControlBarArtist, UiZoneId("zone-a".into()), Text::default()))
        .id();
    let fallback = PlaybackFallbackText {
        title: "Title".into(),
        artist: "Artist".into(),
    };
    let mut state = PlayerState {
        zone_id: "zone-a".into(),
        title: Some("Fixture FM".into()),
        playback_source: Some(PlaybackSourceProjection {
            background: PlaybackBackgroundIdentity::Queue,
            can_seek: false,
            live_program: None,
        }),
        ..default()
    };

    for (program, title, artist) in [
        (
            Some(LiveProgram {
                track_id: None,
                title: "Artist A - Track A".into(),
                artist: None,
            }),
            "Artist A - Track A",
            "Fixture FM",
        ),
        (
            Some(LiveProgram {
                track_id: None,
                title: "Show B".into(),
                artist: None,
            }),
            "Show B",
            "Fixture FM",
        ),
        (None, "Fixture FM", ""),
    ] {
        state.playback_source.as_mut().unwrap().live_program = program;
        update_control_bar_from_state(&mut world, &state, &fallback, false);
        assert_eq!(world.get::<Text>(label).unwrap().as_str(), title);
        assert_eq!(world.get::<Text>(subtitle).unwrap().as_str(), artist);
    }
}

#[test]
fn mounted_control_bars_keep_track_display_during_unknown_selection() {
    use crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource;
    use lianyin_share::structs::player_state::PlaybackSelectionPhase;

    let mut world = build_control_bar_world("zone-a");
    seed_direct_read_authority(&mut world.resource_mut::<PlayerStateCache>(), "zone-a");
    let publish = |world: &mut World, state: PlayerState| {
        assert!(
            world
                .resource_mut::<PlayerStateCache>()
                .apply_player_state_change(&PlayerState {
                    zone_id: "zone-a".into(),
                    control_authority_revision: Some(1),
                    ..state
                })
        );
        refresh_current_zone_projection_resource(world);
        super::hydrate_mounted_control_bars(world);
        world.flush();
    };
    publish(
        &mut world,
        PlayerState {
            music_id: Some(test_music_id("music-1")),
            title: Some("Song A".into()),
            artist: Some("Artist A".into()),
            cover_hash: Some("cover-1".into()),
            playback_state: Some(PlaybackState::Playing),
            playback_position: Some(PlaybackPosition {
                current_ms: 42_000,
                total_ms: 180_000,
                ..default()
            }),
            ..default()
        },
    );
    let mut progress = world.query_filtered::<&UiControlBarProgressTotalMs, With<UiControlBarProgress>>();
    assert_eq!(progress.single(&world).unwrap().total_ms, 180_000);
    let mut artist = world.query_filtered::<&Text, With<UiControlBarArtist>>();
    assert_eq!(artist.single(&world).unwrap().as_str(), "Artist A");
    let second_title = world
        .spawn((
            UiControlBarTitle,
            UiControlBarMarker,
            UiZoneId("zone-a".into()),
            Text::default(),
        ))
        .id();
    let cover = world
        .query_filtered::<Entity, With<UiControlBarCover>>()
        .single(&world)
        .unwrap();
    world.entity_mut(cover).insert(ImageNode::default());
    publish(
        &mut world,
        PlayerState {
            selection: Some(lianyin_share::structs::player_state::PlaybackSelectionProjection {
                request_id: 1,
                can_navigate: true,
                phase: PlaybackSelectionPhase::Preparing,
            }),
            playback_state: Some(PlaybackState::Buffering),
            playback_position: Some(PlaybackPosition::default()),
            ..default()
        },
    );
    assert_eq!(world.get::<Text>(second_title).unwrap().as_str(), "Song A");
    assert_progress_caption(&mut world, "0:42 / 3:00");
    assert!(world.resource::<CurrentPlayingTrack>().0.is_none());
    let mut slider = world.query_filtered::<Has<bevy::ui::InteractionDisabled>, With<UiControlBarProgress>>();
    assert!(slider.single(&world).unwrap());
    assert!(world.get::<ImageNode>(cover).is_some());

    let mut cache = world.resource_mut::<PlayerStateCache>();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-b"),
        },
        summaries: Vec::new(),
    });
    assert!(cache.apply_player_state_change(&PlayerState {
        zone_id: "zone-b".into(),
        control_authority_revision: Some(2),
        selection: Some(lianyin_share::structs::player_state::PlaybackSelectionProjection {
            request_id: 2,
            can_navigate: true,
            phase: PlaybackSelectionPhase::Preparing,
        }),
        playback_state: Some(PlaybackState::Buffering),
        ..default()
    }));
    refresh_current_zone_projection_resource(&mut world);
    assert!(!super::update_control_bar_cover_if_current(
        &mut world,
        "zone-a",
        "cover-1",
        || Some(cover_fixture())
    ));
    super::hydrate_mounted_control_bars(&mut world);
    world.flush();
    assert!(world.get::<ImageNode>(cover).is_none());
    assert_ne!(world.get::<Text>(second_title).unwrap().as_str(), "Song A");
}

#[test]
fn repeated_playing_identity_does_not_invalidate_list_highlights() {
    let mut world = build_control_bar_world("zone-a");
    let fallback = PlaybackFallbackText {
        title: "Title".into(),
        artist: "Artist".into(),
    };
    let mut state = PlayerState {
        zone_id: "zone-a".into(),
        music_id: Some(test_music_id("music-1")),
        play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
            entry_id: test_entry_id("music-1"),
        }),
        ..default()
    };
    world.clear_trackers();
    update_control_bar_from_state(&mut world, &state, &fallback, false);
    assert!(!world.get_resource_ref::<CurrentPlayingTrack>().unwrap().is_changed());
    assert!(
        !world
            .get_resource_ref::<CurrentPlayingPlaylistEntry>()
            .unwrap()
            .is_changed()
    );

    state.music_id = Some(test_music_id("music-2"));
    state.play_cursor = Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
        entry_id: test_entry_id("music-2"),
    });
    update_control_bar_from_state(&mut world, &state, &fallback, false);
    assert!(world.get_resource_ref::<CurrentPlayingTrack>().unwrap().is_changed());
    assert!(
        world
            .get_resource_ref::<CurrentPlayingPlaylistEntry>()
            .unwrap()
            .is_changed()
    );
    assert_eq!(world.resource::<CurrentPlayingTrack>().0, state.music_id);
    assert_eq!(
        world.resource::<CurrentPlayingPlaylistEntry>().0,
        Some(test_entry_id("music-2"))
    );
}

#[test]
fn full_player_state_reset_applies_new_track_and_explicit_entry_identity() {
    let mut world = build_control_bar_world("zone-a");
    let fallback = PlaybackFallbackText {
        title: "娑熼煶".to_string(),
        artist: "V.A".to_string(),
    };
    let next_music_id = test_music_id("music-2");
    let next_entry_id = test_entry_id("music-2");

    update_control_bar_from_state(
        &mut world,
        &PlayerState {
            zone_id: "zone-a".to_string(),
            music_id: Some(next_music_id.clone()),
            play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                entry_id: next_entry_id.clone(),
            }),
            title: Some("New title".to_string()),
            ..Default::default()
        },
        &fallback,
        true,
    );
    world.flush();

    assert_eq!(world.resource::<CurrentPlayingTrack>().0.as_ref(), Some(&next_music_id));
    assert_eq!(
        world.resource::<CurrentPlayingPlaylistEntry>().0.as_ref(),
        Some(&next_entry_id)
    );
}

#[test]
fn mounted_control_bar_prefers_display_clock_position_for_current_zone() {
    let mut world = build_control_bar_world("zone-a");
    seed_direct_read_authority(&mut world.resource_mut::<PlayerStateCache>(), "zone-a");
    world
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(&PlayerState {
            zone_id: "zone-a".into(),
            playback_state: Some(PlaybackState::Paused),
            control_authority_revision: Some(1),
            playback_position: Some(PlaybackPosition {
                current_ms: 12_000,
                total_ms: 180_000,
                buffer_fill: 0.0,
            }),
            ..default()
        });
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(&mut world);
    let mut clock = PlaybackDisplayClock::default();
    clock.refresh_from_projection_at(
        world.resource::<crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection>(),
        Some(1),
        10.0,
        0.0,
    );
    clock.set_local_seek_optimistic("zone-a", 45_000, 180_000, Some(PlaybackState::Paused), 10.0);
    world.insert_resource(clock);

    super::hydrate_mounted_control_bars(&mut world);
    world.flush();

    let mut progress_q =
        world.query_filtered::<(&SliderValue, &UiControlBarProgressTotalMs), With<UiControlBarProgress>>();
    let (slider, total_ms) = progress_q.single(&world).expect("progress exists");
    assert_eq!(slider.0, 25.0);
    assert_eq!(total_ms.total_ms, 180_000);

    assert_progress_caption(&mut world, "0:45 / 3:00");
}

#[test]
fn frame_control_bar_projections_do_not_require_exclusive_world() {
    // T1: the real scheduled systems must expose component/resource access;
    // caching QueryState inside an exclusive World system doesn't meet this contract.
    use bevy::ecs::system::{IntoSystem, System};
    let mut world = World::new();
    let mut progress = IntoSystem::into_system(sync_control_bar_progress_from_display_clock);
    assert!(!progress.initialize(&mut world).is_exclusive());
    let mut modes = IntoSystem::into_system(super::sync_control_bar_buttons_system);
    assert!(!modes.initialize(&mut world).is_exclusive());
}

#[test]
fn per_frame_display_clock_consumer_updates_progress_without_player_state_patch() {
    let mut world = build_control_bar_world("zone-a");
    let mut clock = PlaybackDisplayClock::default();
    clock.set_local_seek_optimistic("zone-a", 60_000, 180_000, Some(PlaybackState::Paused), 20.0);
    world.insert_resource(clock);

    let mut schedule = Schedule::default();
    schedule.add_systems(sync_control_bar_progress_from_display_clock);
    schedule.run(&mut world);
    world.flush();

    let mut progress_q =
        world.query_filtered::<(&SliderValue, &UiControlBarProgressTotalMs), With<UiControlBarProgress>>();
    let (slider, total_ms) = progress_q.single(&world).expect("progress exists");
    assert!((slider.0 - 33.333_332).abs() < 0.001);
    assert_eq!(total_ms.total_ms, 180_000);

    assert_progress_caption(&mut world, "1:00 / 3:00");
}

// T1: real World queries and the consumer's presentation condition. No layout
// pass is needed to resume from an explicit display/visibility change.
#[test]
fn hidden_desktop_progress_stays_clean_and_catches_up_on_first_visible_update() {
    let mut world = build_control_bar_world("zone-a");
    let parent = world
        .spawn(Node {
            display: Display::None,
            ..default()
        })
        .id();
    let bar = world
        .spawn((
            crate::ui::widget::control_bar::UiControlBarProgressRow,
            Node::default(),
            ChildOf(parent),
        ))
        .id();
    let slider = world
        .query_filtered::<Entity, With<UiControlBarProgress>>()
        .single(&world)
        .unwrap();
    world.entity_mut(slider).insert(ChildOf(bar));
    let mut clock = PlaybackDisplayClock::default();
    clock.set_local_seek_optimistic("zone-a", 60_000, 180_000, Some(PlaybackState::Paused), 20.0);
    world.insert_resource(clock);
    let mut schedule = Schedule::default();
    schedule.add_systems(sync_control_bar_progress_from_display_clock.run_if(super::super::progress_displayed));
    world.clear_trackers();
    schedule.run(&mut world);
    assert_eq!(world.get::<SliderValue>(slider).unwrap().0, 23.0);
    assert!(!world.entity(slider).get_ref::<SliderValue>().unwrap().is_changed());
    // The Emit-driven projection shares the same qualification as the clock.
    super::state_sync::sync_control_bar_progress_position(
        &mut world,
        "zone-a",
        &PlaybackPosition {
            current_ms: 90_000,
            total_ms: 180_000,
            ..default()
        },
    );
    assert_eq!(world.get::<SliderValue>(slider).unwrap().0, 23.0);

    world.get_mut::<Node>(parent).unwrap().display = Display::Flex;
    schedule.run(&mut world);
    assert!((world.get::<SliderValue>(slider).unwrap().0 - 33.333_332).abs() < 0.001);

    world.get_mut::<Node>(bar).unwrap().display = Display::None;
    world.resource_mut::<PlaybackDisplayClock>().set_local_seek_optimistic(
        "zone-a",
        120_000,
        180_000,
        Some(PlaybackState::Paused),
        21.0,
    );
    world.clear_trackers();
    schedule.run(&mut world);
    assert!(!world.entity(slider).get_ref::<SliderValue>().unwrap().is_changed());
    world.get_mut::<Node>(bar).unwrap().display = Display::Flex;
    schedule.run(&mut world);
    assert!((world.get::<SliderValue>(slider).unwrap().0 - 66.666_664).abs() < 0.001);
    world.entity_mut(parent).insert(Visibility::Hidden);
    world.resource_mut::<PlaybackDisplayClock>().set_local_seek_optimistic(
        "zone-a",
        90_000,
        180_000,
        Some(PlaybackState::Paused),
        22.0,
    );
    world.clear_trackers();
    schedule.run(&mut world);
    assert!(!world.entity(slider).get_ref::<SliderValue>().unwrap().is_changed());
    *world.get_mut::<Visibility>(parent).unwrap() = Visibility::Visible;
    schedule.run(&mut world);
    assert_eq!(world.get::<SliderValue>(slider).unwrap().0, 50.0);
}

#[derive(Resource, Default, Debug, PartialEq)]
struct ProgressChanges {
    labels: usize,
    sliders: usize,
    totals: usize,
}

fn observe_progress_changes(
    labels: Query<Ref<AccessibilityNode>, With<UiControlBarProgress>>,
    sliders: Query<Ref<SliderValue>, With<UiControlBarProgress>>,
    totals: Query<Ref<UiControlBarProgressTotalMs>>,
    mut changes: ResMut<ProgressChanges>,
) {
    changes.labels += labels.iter().filter(|value| value.is_changed()).count();
    changes.sliders += sliders.iter().filter(|value| value.is_changed()).count();
    changes.totals += totals.iter().filter(|value| value.is_changed()).count();
}

// T2: the scheduled display-clock consumer must not repeatedly invalidate downstream UI.
#[test]
fn display_clock_equal_and_subsecond_frames_only_dirty_changed_progress() {
    let mut app = App::new();
    app.insert_resource(ControlBarZoneId("zone-a".into()))
        .init_resource::<PlaybackDisplayClock>()
        .init_resource::<ProgressChanges>()
        .add_systems(Update, sync_control_bar_progress_from_display_clock)
        .add_systems(PostUpdate, observe_progress_changes);
    let slider = app
        .world_mut()
        .spawn((
            UiControlBarProgress,
            slider_node(),
            UiZoneId("zone-a".into()),
            UiControlBarProgressTotalMs { total_ms: 0 },
            SliderValue(0.0),
        ))
        .id();
    app.world_mut()
        .resource_mut::<PlaybackDisplayClock>()
        .set_local_seek_optimistic("zone-a", 45_000, 180_000, Some(PlaybackState::Paused), 10.0);
    app.update();
    assert_progress_caption(app.world_mut(), "0:45 / 3:00");
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 25.0);
    *app.world_mut().resource_mut::<ProgressChanges>() = ProgressChanges::default();

    app.update();
    app.update();
    assert_eq!(*app.world().resource::<ProgressChanges>(), ProgressChanges::default());

    app.world_mut()
        .resource_mut::<PlaybackDisplayClock>()
        .set_local_seek_optimistic("zone-a", 45_500, 180_000, Some(PlaybackState::Paused), 10.5);
    app.update();
    assert_eq!(
        *app.world().resource::<ProgressChanges>(),
        ProgressChanges {
            labels: 0,
            sliders: 1,
            totals: 0
        }
    );
    assert!(app.world().get::<SliderValue>(slider).unwrap().0 > 25.0);
    *app.world_mut().resource_mut::<ProgressChanges>() = ProgressChanges::default();

    app.world_mut()
        .resource_mut::<PlaybackDisplayClock>()
        .set_local_seek_optimistic("zone-a", 46_000, 180_000, Some(PlaybackState::Paused), 11.0);
    app.update();
    assert_progress_caption(app.world_mut(), "0:46 / 3:00");
    assert_eq!(
        *app.world().resource::<ProgressChanges>(),
        ProgressChanges {
            labels: 1,
            sliders: 1,
            totals: 0
        }
    );

    app.world_mut().entity_mut(slider).insert(slider_node());
    app.world_mut().entity_mut(slider).insert(SliderValue(5.0));
    app.world_mut().entity_mut(slider).insert(UiControlBarProgressDragging);
    app.update();
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 5.0);
    assert_eq!(app.world().get::<AccessibilityNode>(slider).unwrap().value(), None);

    app.world_mut()
        .entity_mut(slider)
        .remove::<UiControlBarProgressDragging>();
    app.world_mut().entity_mut(slider).remove::<SliderValue>();
    app.update();
    assert_progress_caption(app.world_mut(), "0:46 / 3:00");
    assert!(app.world().get::<SliderValue>(slider).unwrap().0 > 25.0);
}

#[test]
fn reset_cover_sync_still_applies_new_projected_cover_hash() {
    let mut world = build_control_bar_world("zone-a");
    let state = PlayerState {
        zone_id: "zone-a".to_string(),
        music_id: Some(test_music_id("music-2")),
        cover_hash: Some("cover-2".to_string()),
        ..Default::default()
    };

    sync_control_bar_cover_from_projected_state(&mut world, &state, true, false);
    world.flush();

    let cover_state = world.resource::<ControlBarCoverState>();
    assert_eq!(cover_state.zone_id, "zone-a");
    assert_eq!(cover_state.cover_hash, "cover-2");
}

#[test]
fn failed_loop_mode_invoke_still_releases_gate() {
    let mut app = App::new();
    app.insert_resource(PlaybackModeInvokeGate {
        loop_in_flight: true,
        order_in_flight: false,
    });
    app.insert_resource(WarningCount::default());
    app.add_observer(|_event: On<WarningEvent>, mut count: ResMut<WarningCount>| {
        count.0 += 1;
    });

    let mut cq = finish_playback_mode_invoke(PlaybackModeGateField::Loop, "zone-a", Err(anyhow!("boom")));
    cq.apply(app.world_mut());
    app.update();

    let gate = app.world().resource::<PlaybackModeInvokeGate>();
    assert!(!gate.loop_in_flight);
    assert!(!gate.order_in_flight);
    assert_eq!(app.world().resource::<WarningCount>().0, 1);
}

// T2: the observer -> async task -> generated Invoke boundary is the SUT;
// a pure gate test cannot prove which target survives task scheduling. Only
// backend completion is synthetic; no app plugins or external services run.
#[tokio::test]
async fn zone_shared_control_loop_button_uses_current_target_and_capability() {
    use lianyin_share::structs::{
        player_state::ZoneSyncSnapshot,
        zone_control::{ZoneCapabilities, ZoneClientMembership, ZoneSharedSnapshot, ZoneTarget},
    };
    let local = crate::zone_test_support::target("room");
    let target = ZoneTarget {
        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap(),
        zone_id: local.zone_id.clone(),
    };
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(local.host_endpoint_id),
        control_authority_revision: 3,
        authority: ZoneControlAuthorityState::Active { target: target.clone() },
        summaries: Vec::new(),
    });
    let mut snapshot = ZoneSharedSnapshot {
        workspace: lianyin_share::structs::zone_control::ZoneQueues {
            target: target.clone(),
            revision: 0,
            queues: Vec::new(),
        },
        target: target.clone(),
        host_runtime_epoch: Uuid::from_u128(20),
        output_levels: Default::default(),
        output_device_names: Default::default(),
        snapshot_revision: 1,
        input_id: 7,
        playback_intent: PlaybackState::Paused,
        name: "Shared room".into(),
        player: PlayerState {
            zone_id: target.zone_id.clone(),
            music_list_id: Some("queue".into()),
            ..Default::default()
        },
        sync: ZoneSyncSnapshot {
            zone_id: target.zone_id.clone(),
            ..Default::default()
        },
        devices: Vec::new(),
        members: vec![ZoneClientMembership {
            endpoint_id: local.host_endpoint_id,
            relationship_epoch: 1,
            membership_id: Uuid::from_u128(21),
            capabilities: ZoneCapabilities::default(),
        }],
        overlay: None,
        caller_capabilities: ZoneCapabilities::default(),
        queues: Vec::new(),
        cleanup: Vec::new(),
        queue_metadata: None,
    };
    cache.begin_shared_observation(&target, 1);
    cache.apply_shared_snapshot(1, &snapshot);
    let gate = PlaybackModeInvokeGate::default();
    assert_eq!(
        playback_mode_button_availability(&target.zone_id, Some(&snapshot.player), &cache, &gate),
        (false, false),
        "view-only members cannot change playback modes"
    );
    snapshot.snapshot_revision += 1;
    snapshot.caller_capabilities =
        ZoneCapabilities::try_from(lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT).unwrap();
    cache.apply_shared_snapshot(1, &snapshot);
    assert_eq!(
        playback_mode_button_availability(&target.zone_id, Some(&snapshot.player), &cache, &gate),
        (false, false),
        "queue editing alone cannot change playback modes"
    );
    snapshot.snapshot_revision += 1;
    snapshot.caller_capabilities = ZoneCapabilities::default();
    cache.apply_shared_snapshot(1, &snapshot);
    let mut app = App::new();
    app.insert_resource(cache)
        .insert_resource(ControlBarZoneId(target.zone_id.clone()))
        .init_resource::<PlaybackModeInvokeGate>()
        .init_resource::<CapturedControlBarTasks>()
        .add_observer(capture_control_bar_task)
        .add_observer(super::on_ctrl_loop_mode);
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    app.world_mut().trigger(super::CtrlLoopMode);
    app.world_mut().flush();
    assert!(
        app.world().resource::<CapturedControlBarTasks>().0.is_empty(),
        "view-only member cannot change loop mode"
    );
    assert!(!app.world().resource::<PlaybackModeInvokeGate>().loop_in_flight);

    snapshot.snapshot_revision += 1;
    snapshot.caller_capabilities =
        ZoneCapabilities::try_from(lianyin_share::structs::permission::Permissions::ZONE_TRANSPORT).unwrap();
    snapshot.members[0].capabilities = ZoneCapabilities::ALL;
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_shared_snapshot(1, &snapshot);
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    assert_eq!(
        playback_mode_button_availability(
            &target.zone_id,
            Some(&snapshot.player),
            app.world().resource::<PlayerStateCache>(),
            &gate,
        ),
        (true, true),
        "transport permission enables both playback modes without queue edit permission"
    );
    app.world_mut().trigger(super::CtrlLoopMode);
    app.world_mut().flush();
    assert!(app.world().resource::<PlaybackModeInvokeGate>().loop_in_flight);
    let expected_guard = app
        .world()
        .resource::<PlayerStateCache>()
        .current_playback_guard()
        .unwrap();
    // The async task must retain the original complete target if the user
    // selects another host before the task reaches Invoke.
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: 4,
            authority: ZoneControlAuthorityState::Active { target: local },
            summaries: Vec::new(),
        });
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedControlBarTasks>().0);
    let mut task = tasks.pop().expect("authorized loop action emits its task");
    assert!(tasks.is_empty());
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let invocation = tokio::spawn(task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx }));
    let invoke = ivk_rx.recv().await.expect("loop invoke is sent");
    let invoke = match invoke {
        Ivk::Sequenced { request, .. } => *request,
        invoke => invoke,
    };
    let Ivk::CyclePlaybackLoopMode(reply, params) = invoke else {
        panic!("unexpected invoke")
    };
    assert_eq!(params.guard, expected_guard);
    assert_eq!(params.guard.target, target);
    reply.send(Err(anyhow!("synthetic backend refusal"))).unwrap();
    let mut completion = invocation.await.unwrap().unwrap();
    completion.apply(app.world_mut());
    app.world_mut().flush();
    assert!(!app.world().resource::<PlaybackModeInvokeGate>().loop_in_flight);
}

#[test]
fn failed_order_mode_invoke_still_releases_gate() {
    let mut app = App::new();
    app.insert_resource(PlaybackModeInvokeGate {
        loop_in_flight: false,
        order_in_flight: true,
    });
    app.insert_resource(WarningCount::default());
    app.add_observer(|_event: On<WarningEvent>, mut count: ResMut<WarningCount>| {
        count.0 += 1;
    });

    let mut cq = finish_playback_mode_invoke(PlaybackModeGateField::Order, "zone-a", Err(anyhow!("boom")));
    cq.apply(app.world_mut());
    app.update();

    let gate = app.world().resource::<PlaybackModeInvokeGate>();
    assert!(!gate.loop_in_flight);
    assert!(!gate.order_in_flight);
    assert_eq!(app.world().resource::<WarningCount>().0, 1);
}

#[test]
fn playback_mode_button_availability_respects_queue_pending_and_inflight() {
    let mut cache = PlayerStateCache::default();
    crate::zone_test_support::edit_facts(&mut cache, |facts| {
        facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            }],
        });
    });
    let gate = PlaybackModeInvokeGate::default();
    assert_eq!(
        playback_mode_button_availability("zone-a", None, &cache, &gate),
        (false, false)
    );

    let ready_state = PlayerState {
        music_list_id: Some("queue-a".to_string()),
        active_working_order: Some(QueueWorkingOrderSummary {
            queue_id: "queue-a".to_string(),
            state: WorkingOrderAuthorityState::Ready,
            baseline_revision: 1,
            ..Default::default()
        }),
        ..Default::default()
    };
    assert_eq!(
        playback_mode_button_availability("zone-a", Some(&ready_state), &cache, &gate),
        (true, true)
    );

    let pending_state = PlayerState {
        active_working_order: Some(QueueWorkingOrderSummary {
            queue_id: "queue-a".to_string(),
            state: WorkingOrderAuthorityState::ShufflePending,
            baseline_revision: 1,
            ..Default::default()
        }),
        ..ready_state.clone()
    };
    assert_eq!(
        playback_mode_button_availability("zone-a", Some(&pending_state), &cache, &gate),
        (true, false)
    );

    let in_flight_gate = PlaybackModeInvokeGate {
        loop_in_flight: true,
        order_in_flight: true,
    };
    assert_eq!(
        playback_mode_button_availability("zone-a", Some(&ready_state), &cache, &in_flight_gate),
        (false, false)
    );
}

#[test]
fn playback_mode_button_availability_respects_authority_summary_gate() {
    let mut cache = PlayerStateCache::default();
    cache.last_applied_current_zone = Some("legacy-zone".to_string());
    crate::zone_test_support::edit_facts(&mut cache, |facts| {
        facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: false,
                is_available: true,
            }],
        });
    });

    let ready_state = PlayerState {
        music_list_id: Some("queue-a".to_string()),
        active_working_order: Some(QueueWorkingOrderSummary {
            queue_id: "queue-a".to_string(),
            state: WorkingOrderAuthorityState::Ready,
            baseline_revision: 1,
            ..Default::default()
        }),
        ..Default::default()
    };

    assert_eq!(
        playback_mode_button_availability("zone-a", Some(&ready_state), &cache, &PlaybackModeInvokeGate::default()),
        (false, false)
    );
    assert_eq!(
        playback_mode_button_availability(
            "legacy-zone",
            Some(&ready_state),
            &cache,
            &PlaybackModeInvokeGate::default()
        ),
        (false, false)
    );
}

#[test]
fn control_bar_disables_play_and_seek_when_authority_is_not_writable() {
    let mut world = build_control_bar_world("zone-a");
    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: false,
                is_available: true,
            }],
        });
    });

    sync_control_bar_buttons(&mut world);
    world.flush();

    let play_button = world
        .query_filtered::<Entity, With<UiControlBarPlayBtn>>()
        .single(&world)
        .expect("play button exists");
    let progress = world
        .query_filtered::<Entity, With<UiControlBarProgress>>()
        .single(&world)
        .unwrap();
    assert!(world.get::<bevy::ui::InteractionDisabled>(play_button).is_some());
    assert!(world.get::<bevy::ui::InteractionDisabled>(progress).is_some());
}

#[test]
fn control_bar_effective_none_controllable_summary_keeps_transport_enabled() {
    let mut world = build_control_bar_world("zone-a");
    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(2),
                can_accept_controls: true,
                is_available: true,
            }],
        });
    });

    sync_control_bar_buttons(&mut world);
    world.flush();

    let play_button = world
        .query_filtered::<Entity, With<UiControlBarPlayBtn>>()
        .single(&world)
        .expect("play button exists");
    assert!(world.get::<bevy::ui::InteractionDisabled>(play_button).is_none());
}

#[test]
fn current_precise_zone_recovers_control_bar_interaction_after_runtime_sync_becomes_healthy() {
    let mut app = App::new();
    app.insert_resource(crate::i18n::build_i18n("zh-CN"));
    app.insert_resource(PlayerStateCache::default());
    app.insert_resource(PlaybackModeInvokeGate::default());
    app.insert_resource(ControlBarZoneId("zone-a".to_string()));
    app.insert_resource(ControlBarCoverState {
        zone_id: "zone-a".to_string(),
        cover_hash: String::new(),
    });
    app.add_observer(super::on_control_authority_changed);

    let play_button = app.world_mut().spawn(UiControlBarPlayBtn).id();

    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 7,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a".to_string())),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Frozen,
                snapshot_version: Some(1),
                can_accept_controls: false,
                is_available: false,
            }],
        });
    sync_control_bar_buttons(app.world_mut());

    assert!(app.world().get::<bevy::ui::InteractionDisabled>(play_button).is_some());

    let recovered_snapshot = ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 7,
        authority: ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::zone_test_support::target("zone-a".to_string())),
        },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: "zone-a".to_string(),
            sync_state: ZoneSyncState::Degraded,
            snapshot_version: Some(2),
            can_accept_controls: true,
            is_available: true,
        }],
    };
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&recovered_snapshot);
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 0,
        snapshot: recovered_snapshot,
    });
    app.update();

    assert!(app.world().get::<bevy::ui::InteractionDisabled>(play_button).is_none());
}

#[test]
fn control_bar_play_actions_follow_same_zone_refresh_and_new_zone_binding() {
    // T1: exercise the authority observer with real cache/projection resources and no async runner.
    let mut app = App::new();
    app.insert_resource(crate::i18n::build_i18n("zh-CN"))
        .init_resource::<PlayerStateCache>()
        .init_resource::<PlaybackModeInvokeGate>()
        .insert_resource(ControlBarZoneId("zone-a".to_string()))
        .init_resource::<ControlBarCoverState>()
        .init_resource::<CurrentPlayingTrack>()
        .add_observer(super::on_control_authority_changed);
    let play_button = app.world_mut().spawn(UiControlBarPlayBtn).id();
    let pause_icon = app.world_mut().spawn(UiControlBarPlayBtnPlaying).id();
    let loading_icon = app.world_mut().spawn(UiControlBarPlayBtnLoading).id();

    for (revision, zone_id) in [(1, "zone-a"), (2, "zone-b")] {
        let snapshot = ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: revision,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target(zone_id.to_string()),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: zone_id.to_string(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            }],
        };
        {
            let mut cache = app.world_mut().resource_mut::<PlayerStateCache>();
            assert!(cache.apply_control_authority_snapshot(&snapshot));
            assert!(cache.apply_player_state_change(&PlayerState {
                zone_id: zone_id.to_string(),
                control_authority_revision: Some(revision),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            }));
        }
        crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
        app.world_mut().trigger(ControlAuthorityChanged {
            publication_revision: revision,
            snapshot,
        });
        app.world_mut().flush();

        assert_eq!(app.world().resource::<ControlBarZoneId>().0, zone_id);
        assert_eq!(
            app.world().get::<bevy::ui::InteractionDisabled>(play_button).is_some(),
            false
        );
        assert_eq!(app.world().get::<Visibility>(loading_icon), Some(&Visibility::Hidden));
        assert_eq!(app.world().get::<Visibility>(pause_icon), Some(&Visibility::Visible));
    }
}

#[tokio::test]
async fn control_bar_precise_replacement_leaves_pausing_on_final_player_emit() {
    // Default T2: real Emit ingress, cache/projection and control-bar observers
    // must agree; a direct cache/query test cannot cover their event ordering.
    // Backend publication is covered separately by the real Zone Actor tests.
    // No backend, window, audio device or async Invoke runner is started here.
    use crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection;
    use lianyin_share::structs::emit::{ControlAuthorityChangedMsg, Emt, ZoneSyncChangedMsg};
    use lianyin_share::structs::player_state::ZoneSyncSnapshot;

    let (emit_tx, emit_rx) = mpsc::unbounded_channel();
    let (ingress, emit_rx) =
        crate::playback_ingress::spawn(&tokio::runtime::Handle::current(), emit_rx, Default::default());
    let (ivk_tx, _ivk_rx) = mpsc::channel(1);
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::with_store(ingress.store()));
    app.insert_resource(ingress);
    app.insert_resource(crate::ResourceClientCtx {
        invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
        emt_rx: emit_rx,
        rt: tokio::runtime::Handle::current(),
    })
    .add_plugins((PlayerStateCachePlugin, crate::emit_handler::EmitHandlerPlugin))
    .init_resource::<CurrentZonePlaybackProjection>()
    .insert_resource(crate::i18n::build_i18n("zh-CN"))
    .insert_resource(ControlBarZoneId("zone-a".into()))
    .init_resource::<ControlBarCoverState>()
    .init_resource::<CurrentPlayingTrack>()
    .init_resource::<PlaybackModeInvokeGate>()
    .add_observer(super::on_player_state_change)
    .add_observer(super::on_control_authority_changed);
    let play = app.world_mut().spawn(UiControlBarPlayBtn).id();
    let loading = app.world_mut().spawn(UiControlBarPlayBtnLoading).id();
    let playing = app.world_mut().spawn(UiControlBarPlayBtnPlaying).id();

    for (version, can_accept_controls, playback_state) in [
        (1, false, Some(PlaybackState::Pausing)),
        (2, true, None),
        (2, true, Some(PlaybackState::Playing)),
    ] {
        emit_tx
            .send(Emt::ZoneSyncChanged(ZoneSyncChangedMsg {
                snapshot: ZoneSyncSnapshot {
                    zone_id: "zone-a".into(),
                    snapshot_version: version,
                    transport_preference: ZoneTransportPreference::Pcm,
                    source_preference: Default::default(),
                    execution_active: true,
                    sync_state: ZoneSyncState::Locked,
                    ..Default::default()
                },
            }))
            .unwrap();
        emit_tx
            .send(Emt::ControlAuthorityChanged(ControlAuthorityChangedMsg {
                publication_revision: version,
                snapshot: ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                    control_authority_revision: 7,
                    authority: ZoneControlAuthorityState::Active {
                        target: crate::zone_test_support::target("zone-a"),
                    },
                    summaries: vec![ZoneAuthoritySummary {
                        zone_id: "zone-a".into(),
                        sync_state: ZoneSyncState::Locked,
                        snapshot_version: Some(version),
                        is_available: true,
                        can_accept_controls,
                    }],
                },
            }))
            .unwrap();
        if let Some(playback_state) = playback_state {
            emit_tx
                .send(Emt::PlayerStateChanged(PlayerState {
                    zone_id: "zone-a".into(),
                    control_authority_revision: Some(7),
                    playback_state: Some(playback_state),
                    ..Default::default()
                }))
                .unwrap();
        }
        // Wait for the production receiver to adopt this batch before the UI frame.
        emit_tx
            .send(Emt::Warning(lianyin_share::structs::emit::WarningMsg {
                i18n_key: "synthetic-receiver-barrier".into(),
                args: Default::default(),
            }))
            .unwrap();
        assert!(matches!(
            app.world_mut()
                .resource_mut::<crate::ResourceClientCtx>()
                .emt_rx
                .recv()
                .await,
            Some(Emt::Warning(_))
        ));
        app.update();

        let settled = playback_state == Some(PlaybackState::Playing);
        assert_eq!(
            app.world().get::<bevy::ui::InteractionDisabled>(play).is_none(),
            settled
        );
        assert_eq!(app.world().get::<Visibility>(loading), Some(&Visibility::Hidden));
        assert_eq!(
            app.world().get::<Visibility>(playing),
            Some(&if settled {
                Visibility::Visible
            } else {
                Visibility::Hidden
            })
        );
    }
}

#[tokio::test]
async fn adopted_volume_patch_reaches_widgets_after_other_zone_publication() {
    // T2: the real receiver merges a partial Emit, installs the projection and
    // notifies both UI consumers. Cache-only tests miss a second admission check.
    // Async Invokes are captured; no backend, window or user data is involved.
    use crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection;
    use crate::ui::widget::zone_popup::{ZonePopupItem, ZonePopupPlugin, ZonePopupVolumeSlider, ZonePopupVolumeText};
    use lianyin_share::structs::emit::{ControlAuthorityChangedMsg, Emt, ZoneSyncChangedMsg};
    use lianyin_share::structs::player_state::ZoneSyncSnapshot;

    async fn install(app: &mut App, send: &mpsc::UnboundedSender<Emt>, effects: &mut mpsc::UnboundedReceiver<Emt>) {
        send.send(Emt::Warning(lianyin_share::structs::emit::WarningMsg {
            i18n_key: "synthetic-receiver-barrier".into(),
            args: Default::default(),
        }))
        .unwrap();
        assert!(matches!(effects.recv().await, Some(Emt::Warning(_))));
        crate::playback_ingress::apply_latest_playback(app.world_mut());
        app.world_mut().flush();
    }

    let (send, receive) = mpsc::unbounded_channel();
    let (ingress, mut effects) =
        crate::playback_ingress::spawn(&tokio::runtime::Handle::current(), receive, Default::default());
    let mut app = App::new();
    app.insert_resource(PlayerStateCache::with_store(ingress.store()))
        .insert_resource(ingress)
        .add_plugins((PlayerStateCachePlugin, ZonePopupPlugin))
        .init_resource::<CurrentZonePlaybackProjection>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .insert_resource(ControlBarZoneId("a".into()))
        .init_resource::<ControlBarCoverState>()
        .init_resource::<CurrentPlayingTrack>()
        .init_resource::<PlaybackModeInvokeGate>()
        .init_resource::<CapturedControlBarTasks>()
        .add_observer(capture_control_bar_task)
        .add_observer(super::on_player_state_change);
    let popup_card = app.world_mut().spawn((ZonePopupItem, UiZoneId("a".into()))).id();
    let slider = app
        .world_mut()
        .spawn((
            ZonePopupVolumeSlider,
            UiZoneId("a".into()),
            SliderValue(42.0),
            ChildOf(popup_card),
        ))
        .id();
    let label = app
        .world_mut()
        .spawn((
            ZonePopupVolumeText,
            UiZoneId("a".into()),
            Text::new("42"),
            ChildOf(popup_card),
        ))
        .id();
    let mut publication = ControlAuthorityChangedMsg {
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
                sync_state: ZoneSyncState::Disabled,
            }],
        },
    };
    send.send(Emt::ControlAuthorityChanged(publication.clone())).unwrap();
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
        music_id: Some(test_music_id("adopted-volume")),
        music_list_id: Some("queue-a".into()),
        play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
            entry_id: test_entry_id("adopted-volume"),
        }),
        playback_state: Some(PlaybackState::Paused),
        volume: Some(1.0),
        ..Default::default()
    };
    send.send(Emt::PlayerStateChanged(seed.clone())).unwrap();
    install(&mut app, &send, &mut effects).await;
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 100.0);

    // B advances the global publication, without invalidating A's adopted seed.
    publication.publication_revision = 2;
    publication.snapshot.summaries.push(ZoneAuthoritySummary {
        zone_id: "b".into(),
        snapshot_version: Some(12),
        is_available: true,
        can_accept_controls: true,
        sync_state: ZoneSyncState::Disabled,
    });
    send.send(Emt::ControlAuthorityChanged(publication)).unwrap();
    install(&mut app, &send, &mut effects).await;

    // Ordinary volume Emts have no bootstrap binding; the merged snapshot still
    // carries A's original publication. It is already adopted, not a new seed.
    send.send(Emt::PlayerStateChanged(PlayerState {
        zone_id: "a".into(),
        control_authority_revision: Some(1),
        volume: Some(0.0),
        ..Default::default()
    }))
    .unwrap();
    install(&mut app, &send, &mut effects).await;
    assert_eq!(
        app.world().resource::<PlayerStateCache>().states_by_zone["a"].volume,
        Some(0.0)
    );
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 0.0);
    assert_eq!(app.world().get::<Text>(label).unwrap().as_str(), "0");

    // The same old binding on a genuinely incoming seed must remain rejected.
    let version = app.world().resource::<PlayerStateCache>().realtime_version("a");
    send.send(Emt::PlayerStateChanged(seed)).unwrap();
    install(&mut app, &send, &mut effects).await;
    assert_eq!(
        app.world().resource::<PlayerStateCache>().realtime_version("a"),
        version
    );
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 0.0);
    drop(effects);
    send.closed().await;
}

#[test]
fn authority_projection_gap_preserves_same_zone_identity_but_resets_on_zone_change() {
    let mut app = App::new();
    app.insert_resource(crate::i18n::build_i18n("zh-CN"));
    // T2: authority publication first refreshes the real cache projection;
    // widget-only state cannot establish the identity of a same-named host.
    app.add_plugins(PlayerStateCachePlugin)
        .init_resource::<crate::ui::playback_projection::current_zone::CurrentZonePlaybackProjection>();
    crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".into(),
            PlayerState {
                zone_id: "zone-a".into(),
                music_id: Some(test_music_id("music-a")),
                music_list_id: Some("queue-a".into()),
                play_cursor: Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                    entry_id: test_entry_id("music-a"),
                }),
                ..Default::default()
            },
        );
    });
    app.insert_resource(PlaybackModeInvokeGate::default());
    app.insert_resource(ControlBarZoneId("zone-a".to_string()));
    app.insert_resource(ControlBarCoverState {
        zone_id: "zone-a".to_string(),
        cover_hash: "cover-a".to_string(),
    });
    app.insert_resource(CurrentPlayingTrack(Some(test_music_id("music-a"))));
    app.insert_resource(CurrentPlayingPlaylistEntry(Some(test_entry_id("music-a"))));
    app.add_observer(super::on_control_authority_changed);
    app.world_mut().spawn(UiControlBarPlayBtn);

    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 1,
        snapshot: ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        },
    });
    app.update();

    assert_eq!(app.world().resource::<ControlBarZoneId>().0, "zone-a");
    assert_eq!(
        app.world().resource::<CurrentPlayingTrack>().0.as_ref(),
        Some(&test_music_id("music-a"))
    );
    assert_eq!(
        app.world().resource::<CurrentPlayingPlaylistEntry>().0.as_ref(),
        Some(&test_entry_id("music-a"))
    );

    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 2,
        snapshot: ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: Vec::new(),
        },
    });
    app.update();

    assert_eq!(app.world().resource::<ControlBarZoneId>().0, "zone-b");
    assert_eq!(app.world().resource::<CurrentPlayingTrack>().0, None);
    assert_eq!(app.world().resource::<CurrentPlayingPlaylistEntry>().0, None);
}

// T2: actual App observers and Invoke envelopes cross the UI control boundary. Backend
// source_outcome_*_manual_* journeys separately prove these actions produce PCM.
#[tokio::test]
async fn source_outcome_control_bar_keeps_play_next_actionable_after_failure() {
    use lianyin_share::structs::player_state::{
        PlaybackControlAction, PlaybackControlProjection, SourceFailureNotice, SourceFailureNoticeScope,
        SourceFailureProjection,
    };
    use lianyin_share::structs::request::{
        PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage,
    };
    let mut app = App::new();
    app.add_plugins(PlayerStateCachePlugin)
        .insert_resource(crate::i18n::build_i18n("en"))
        .insert_resource(ControlBarZoneId("zone-a".into()))
        .insert_resource(ControlBarCoverState::default())
        .init_resource::<CurrentPlayingTrack>()
        .init_resource::<CurrentPlayingPlaylistEntry>()
        .init_resource::<PlaybackModeInvokeGate>()
        .init_resource::<CapturedControlBarTasks>()
        .add_observer(capture_control_bar_task)
        .add_observer(super::on_ctrl_play)
        .add_observer(super::on_ctrl_next);
    seed_direct_read_authority(&mut app.world_mut().resource_mut::<PlayerStateCache>(), "zone-a");
    assert!(
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_player_state_change(&PlayerState {
                zone_id: "zone-a".into(),
                control_authority_revision: Some(1),
                playback_state: Some(PlaybackState::Paused),
                playback_control: Some(PlaybackControlProjection {
                    next_action: PlaybackControlAction::Play,
                    waiting_for_playback: false
                }),
                source_failure: Some(SourceFailureProjection {
                    notices: vec![SourceFailureNotice {
                        notice_id: Uuid::now_v7(),
                        scope: SourceFailureNoticeScope::CommonSource,
                        failure: PlaybackSourceFailure {
                            stage: PlaybackSourceStage::Read,
                            scope: PlaybackSourceScope::RemoteContentRange,
                            cause: PlaybackSourceCause::HttpStatus(503)
                        },
                    }]
                }),
                ..Default::default()
            })
    );
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    let loading = app.world_mut().spawn(UiControlBarPlayBtnLoading).id();
    sync_control_bar_play_button(app.world_mut(), Some(PlaybackState::Paused));
    app.world_mut().trigger(CtrlPlay);
    app.world_mut().trigger(CtrlNext);
    app.world_mut().flush();
    assert_eq!(app.world().get::<Visibility>(loading), Some(&Visibility::Hidden));
    let tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedControlBarTasks>().0);
    assert_eq!(tasks.len(), 2);
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let mut actions = Vec::new();
    for mut task in tasks {
        let run = task.0.take().unwrap();
        let invocation = tokio::spawn(run(crate::invoke_sender::InvokeSender { ivk_tx: ivk_tx.clone() }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.unwrap() else {
            panic!("playback interaction must carry its input order");
        };
        match *request {
            Ivk::SwitchPlayPauseMusic(reply, params) => {
                assert_eq!(params.guard.target.zone_id, "zone-a");
                actions.push("play");
                reply
                    .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
                        zone_id: params.guard.target.zone_id,
                    }))
                    .unwrap();
            }
            Ivk::NextMusic(reply, params) => {
                assert_eq!(params.guard.target.zone_id, "zone-a");
                actions.push("next");
                reply
                    .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
                        zone_id: params.guard.target.zone_id,
                    }))
                    .unwrap();
            }
            _ => panic!("unexpected playback Invoke"),
        }
        invocation.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
    }
    assert_eq!(actions, vec!["play", "next"]);
}

// Synthetic in-memory WebP for the real shared worker and playback completion tests.
fn cover_fixture() -> image::DynamicImage {
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .encode(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .expect("synthetic WebP encodes");
    image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP).expect("synthetic cover decodes")
}

#[test]
fn cover_completion_reuses_bound_image_and_skips_absent_targets() {
    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    let _runtime = crate::ui::widget::playback_cover::tests::setup(&mut world);
    world.insert_resource(ControlBarCoverState {
        zone_id: "zone-a".into(),
        cover_hash: "fixture".into(),
    });
    let entity = world.spawn((UiControlBarCover, UiZoneId("zone-a".into()))).id();
    super::update_control_bar_cover_if_current(&mut world, "zone-a", "fixture", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    let first = world.get::<ImageNode>(entity).expect("cover bound").image.id();
    world.clear_trackers();
    super::update_control_bar_cover_if_current(&mut world, "zone-a", "fixture", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert_eq!(
        world.get::<ImageNode>(entity).unwrap().image.id(),
        first,
        "same cover must retain image identity"
    );
    assert_eq!(world.resource::<Assets<Image>>().len(), 1);
    world.despawn(entity);
    super::update_control_bar_cover_if_current(&mut world, "zone-a", "fixture", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert_eq!(
        world.resource::<Assets<Image>>().len(),
        1,
        "no target must allocate no image"
    );
}

#[test]
fn cover_position_and_same_album_track_change_preserve_completed_image() {
    // T2: real cache -> projection -> observer -> shared cover path; synthetic bytes, no device.
    // Completion installs the binding first; the production short circuit avoids disk IO.
    let hash = "synthetic-cover";
    let mut app = App::new();
    app.add_plugins(PlayerStateCachePlugin)
        .insert_resource(crate::i18n::build_i18n("zh-CN"))
        .insert_resource(ControlBarZoneId("zone-a".into()))
        .insert_resource(ControlBarCoverState {
            zone_id: "zone-a".into(),
            cover_hash: hash.into(),
        })
        .init_resource::<Assets<Image>>()
        .insert_resource(CurrentPlayingTrack(Some(test_music_id("track"))))
        .init_resource::<PlaybackModeInvokeGate>()
        .add_observer(super::on_player_state_change);
    let _runtime = crate::ui::widget::playback_cover::tests::setup(app.world_mut());
    seed_direct_read_authority(&mut app.world_mut().resource_mut::<PlayerStateCache>(), "zone-a");
    crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".into(),
            PlayerState {
                zone_id: "zone-a".into(),
                music_id: Some(test_music_id("track")),
                cover_hash: Some(hash.into()),
                ..Default::default()
            },
        );
    });
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    let entity = app
        .world_mut()
        .spawn((UiControlBarCover, UiControlBarMarker, UiZoneId("zone-a".into())))
        .id();
    super::update_control_bar_cover_if_current(app.world_mut(), "zone-a", hash, || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(app.world_mut());
    let first = app.world().get::<ImageNode>(entity).unwrap().image.id();
    app.world_mut().clear_trackers();
    let time_entity = app
        .world_mut()
        .spawn((
            UiControlBarProgress,
            UiControlBarProgressTotalMs { total_ms: 0 },
            UiZoneId("zone-a".into()),
            slider_node(),
            SliderValue(0.0),
        ))
        .id();
    for current_ms in [1000, 2000, 3000] {
        app.world_mut().trigger(PlayerStateChange {
            cache_already_applied: false,
            state: PlayerState {
                zone_id: "zone-a".into(),
                control_authority_revision: Some(1),
                playback_position: Some(PlaybackPosition {
                    current_ms,
                    total_ms: 10_000,
                    buffer_fill: 0.0,
                }),
                ..Default::default()
            },
        });
        app.world_mut().flush();
        assert_eq!(
            app.world()
                .get::<AccessibilityNode>(time_entity)
                .unwrap()
                .value()
                .unwrap(),
            format!("0:0{} / 0:10", current_ms / 1000)
        );
        assert_eq!(
            app.world().get::<ImageNode>(entity).map(|node| node.image.id()),
            Some(first)
        );
    }
    let state = PlayerState {
        zone_id: "zone-a".into(),
        music_id: Some(test_music_id("next-track")),
        cover_hash: Some(hash.into()),
        ..default()
    };
    let fallback = super::fallback_text(app.world_mut());
    super::apply_control_bar_state(app.world_mut(), &state, &fallback, false);
    assert_eq!(app.world().get::<ImageNode>(entity).unwrap().image.id(), first);
    assert!(!app.world().entity(entity).get_ref::<ImageNode>().unwrap().is_changed());
    assert_eq!(app.world().resource::<Assets<Image>>().len(), 1);
}

#[test]
fn cover_completion_without_target_does_not_allocate() {
    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    let _runtime = crate::ui::widget::playback_cover::tests::setup(&mut world);
    world.insert_resource(ControlBarCoverState {
        zone_id: "zone-a".into(),
        cover_hash: "fixture".into(),
    });
    super::update_control_bar_cover_if_current(&mut world, "zone-a", "fixture", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert!(world.resource::<Assets<Image>>().is_empty());
}

#[test]
fn cover_binding_checks_actual_entity_before_loading_and_recovers_missing_images() {
    // T2: the same shared worker/target boundary used by snapshots, replay and callbacks.
    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    let _runtime = crate::ui::widget::playback_cover::tests::setup(&mut world);
    super::cover::update_covers(&mut world, "zone-a", "fixture", || panic!("no targets must not read"));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    let entity = world.spawn((UiControlBarCover, UiZoneId("zone-a".into()))).id();
    assert!(super::cover::update_covers(&mut world, "zone-a", "fixture", || None));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert!(world.get::<ImageNode>(entity).is_none());
    super::cover::update_covers(&mut world, "zone-a", "fixture", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    let first = world.get::<ImageNode>(entity).unwrap().image.id();
    world.clear_trackers();
    super::cover::update_covers(&mut world, "zone-a", "fixture", || panic!("bound image must not read"));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert!(!world.entity(entity).get_ref::<ImageNode>().unwrap().is_changed());
    // Render extraction can remove the CPU asset while the ImageNode remains valid.
    world.resource_mut::<Assets<Image>>().remove(first);
    super::cover::update_covers(&mut world, "zone-a", "fixture", || {
        panic!("render-world image must not read")
    });
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert_eq!(world.get::<ImageNode>(entity).unwrap().image.id(), first);
    world.entity_mut(entity).remove::<ImageNode>();
    super::cover::update_covers(&mut world, "zone-a", "fixture", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert_ne!(world.get::<ImageNode>(entity).unwrap().image.id(), first);
    world.despawn(entity);
    let remounted = world.spawn((UiControlBarCover, UiZoneId("zone-a".into()))).id();
    super::cover::update_covers(&mut world, "zone-a", "fixture", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert!(world.get::<ImageNode>(remounted).is_some());
}

#[test]
fn cover_transition_survives_flush_and_rejects_old_zone_and_track_callbacks() {
    let mut world = build_control_bar_world("zone-a");
    world.init_resource::<Assets<Image>>();
    let _runtime = crate::ui::widget::playback_cover::tests::setup(&mut world);
    let entity = world
        .query_filtered::<Entity, With<UiControlBarCover>>()
        .single(&world)
        .unwrap();
    super::update_control_bar_cover_if_current(&mut world, "zone-a", "cover-1", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    let first = world.get::<ImageNode>(entity).unwrap().image.id();
    let state = PlayerState {
        zone_id: "zone-a".into(),
        music_id: Some(test_music_id("next")),
        cover_hash: Some("cover-2".into()),
        ..Default::default()
    };
    update_control_bar_from_state(
        &mut world,
        &state,
        &PlaybackFallbackText {
            title: "title".into(),
            artist: "artist".into(),
        },
        true,
    );
    world.resource_mut::<ControlBarCoverState>().cover_hash = "cover-2".into();
    super::update_control_bar_cover_if_current(&mut world, "zone-a", "cover-2", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    world.flush();
    let second = world
        .get::<ImageNode>(entity)
        .expect("new cover survives reset commands")
        .image
        .id();
    assert_ne!(first, second);
    assert!(!super::update_control_bar_cover_if_current(
        &mut world,
        "zone-a",
        "cover-1",
        || Some(cover_fixture())
    ));
    world.resource_mut::<ControlBarCoverState>().zone_id = "zone-b".into();
    world.entity_mut(entity).insert(UiZoneId("zone-b".into()));
    assert!(!super::update_control_bar_cover_if_current(
        &mut world,
        "zone-a",
        "cover-2",
        || Some(cover_fixture())
    ));
    super::update_control_bar_cover_if_current(&mut world, "zone-b", "cover-2", || Some(cover_fixture()));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert!(world.get::<ImageNode>(entity).is_some());
    world.resource_mut::<ControlBarCoverState>().cover_hash.clear();
    super::update_control_bar_cover_if_current(&mut world, "zone-b", "", || None);
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    world.flush();
    assert!(world.get::<ImageNode>(entity).is_none());
    assert!(!super::update_control_bar_cover_if_current(
        &mut world,
        "zone-b",
        "cover-2",
        || Some(cover_fixture())
    ));
}

#[test]
fn downloaded_cover_supersedes_an_in_flight_miss_for_bar_and_popup() {
    // T2: actual callback, shared worker and completion dispatch. Only the old
    // disk read and downloaded bytes are controlled; no cache or backend IO.
    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    let runtime = crate::ui::widget::playback_cover::tests::setup(&mut world);
    world.insert_resource(ControlBarCoverState {
        zone_id: "zone-a".into(),
        cover_hash: "fixture".into(),
    });
    let bar = world.spawn((UiControlBarCover, UiZoneId("zone-a".into()))).id();
    let popup = world.spawn((super::ZonePopupCover, UiZoneId("zone-a".into()))).id();
    let placeholder = world
        .spawn((ChildOf(bar), PlaybackCoverPlaceholder, Visibility::Visible))
        .id();
    let (release, wait) = std::sync::mpsc::channel();
    let (started, started_rx) = std::sync::mpsc::channel();
    super::cover::update_covers(&mut world, "zone-a", "fixture", move || {
        started.send(()).unwrap();
        wait.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
        None
    });
    started_rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap();
    let other = world.spawn_empty().id();
    let (other_sender, other_receiver) = crossbeam_channel::unbounded();
    let other_request = world
        .resource_mut::<crate::ui::widget::cover_images::CoverImages>()
        .request("fixture", other, &other_sender, runtime.handle());
    super::update_control_bar_cover_if_current(&mut world, "zone-a", "fixture", || Some(cover_fixture()));
    release.send(()).unwrap();
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    let image = world
        .get::<ImageNode>(bar)
        .expect("download refresh must survive an older in-flight miss")
        .image
        .id();
    assert_eq!(world.get::<ImageNode>(popup).unwrap().image.id(), image);
    assert_eq!(world.get::<Visibility>(placeholder), Some(&Visibility::Hidden));
    assert_eq!(world.resource::<Assets<Image>>().len(), 1);
    let shared = other_receiver
        .try_recv()
        .expect("refresh must retain another consumer of the in-flight hash");
    assert_eq!(shared.request_id, other_request);
    assert_eq!(shared.image.unwrap().image.id(), image);
}

// T2: progress refresh after the shared slider ends a cancelled interaction.
#[test]
fn control_bar_cancelled_seek_resumes_projection_without_submitting() {
    use bevy::ecs::system::RunSystemOnce;
    use lianyin_share::structs::query::PlayCursor;
    let mut app = App::new();
    *app.world_mut() = build_control_bar_world("zone-a");
    app.init_resource::<PlaybackDisplayClock>()
        .init_resource::<Time<Real>>()
        .init_resource::<CapturedControlBarTasks>()
        .add_observer(capture_control_bar_task)
        .add_observer(super::on_progress_slider_changed)
        .add_observer(super::on_progress_interaction_end);
    {
        let mut cache = app.world_mut().resource_mut::<PlayerStateCache>();
        seed_direct_read_authority(&mut cache, "zone-a");
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".into(),
                PlayerState {
                    zone_id: "zone-a".into(),
                    music_list_id: Some("queue-a".into()),
                    play_cursor: Some(PlayCursor::ExplicitEntry {
                        entry_id: test_entry_id("music-1"),
                    }),
                    playback_input_id: Some(1),
                    ..default()
                },
            );
        });
        assert!(super::PlaybackSeekGesture::capture(&cache, 180_000).is_some());
    }
    let slider = app
        .world_mut()
        .query_filtered::<Entity, With<UiControlBarProgress>>()
        .single(app.world())
        .unwrap();
    let pointer = || {
        Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        )
    };
    app.world_mut().trigger(bevy::ui_widgets::ValueChange {
        source: slider,
        value: 80.0_f32,
        is_final: false,
    });
    app.world_mut().flush();
    assert!(app.world().get::<UiControlBarProgressDragging>(slider).is_some());
    assert!(app.world().get::<super::PlaybackSeekGesture>(slider).is_some());
    app.world_mut().entity_mut(slider).insert(SliderValue(80.));
    app.world_mut()
        .resource_mut::<PlaybackDisplayClock>()
        .set_local_seek_optimistic("zone-a", 60_000, 180_000, Some(PlaybackState::Paused), 0.);
    app.world_mut()
        .run_system_once(sync_control_bar_progress_from_display_clock)
        .unwrap();
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 80.);
    assert_progress_caption(app.world_mut(), "2:24 / 3:00");
    app.world_mut()
        .trigger(ui_widget::design_system::SliderInteractionEnd { entity: slider });
    app.world_mut().flush();
    assert!(app.world().get::<UiControlBarProgressDragging>(slider).is_none());
    assert!(app.world().get::<super::PlaybackSeekGesture>(slider).is_none());
    app.world_mut().trigger(PointerDragEnd {
        entity: slider,
        pointer: pointer(),
        button: PointerButton::Primary,
        distance: Vec2::splat(30.),
    });
    app.world_mut().flush();
    app.world_mut()
        .run_system_once(sync_control_bar_progress_from_display_clock)
        .unwrap();
    app.world_mut().flush();
    assert!((app.world().get::<SliderValue>(slider).unwrap().0 - 33.333_332).abs() < 0.001);
    assert_progress_caption(app.world_mut(), "1:00 / 3:00");
    assert!(app.world().resource::<CapturedControlBarTasks>().0.is_empty());
}

// T2: seek gestures receive the same full file snapshot notifications as playback ingress.
#[tokio::test]
async fn audio_resource_control_bar_file_seek_preserves_preview_and_submits_position() {
    use lianyin_share::structs::{
        player_state::{PlaybackBackgroundIdentity, PlaybackSourceProjection},
        zone_control::ZoneEntryIntent,
    };
    let mut app = App::new();
    *app.world_mut() = build_control_bar_world("zone-a");
    let ingress = crate::playback_ingress::PlaybackIngress::default();
    app.insert_resource(PlayerStateCache::with_store(ingress.store()))
        .insert_resource(ingress)
        .init_resource::<PlaybackDisplayClock>()
        .init_resource::<Time<Real>>()
        .init_resource::<CapturedControlBarTasks>()
        .add_observer(capture_control_bar_task)
        .add_observer(super::on_player_state_change)
        .add_observer(super::on_progress_slider_changed);
    seed_direct_read_authority(&mut app.world_mut().resource_mut::<PlayerStateCache>(), "zone-a");
    let file_id = Uuid::from_u128(42);
    let position_tick = |current_ms| PlayerState {
        zone_id: "zone-a".into(),
        control_authority_revision: Some(1),
        playback_position: Some(PlaybackPosition {
            current_ms,
            total_ms: 180_000,
            buffer_fill: 0.0,
        }),
        ..default()
    };
    let publish = |app: &mut App, patch: PlayerState| {
        let world = app.world_mut();
        assert!(
            world
                .resource_mut::<PlayerStateCache>()
                .apply_player_state_change(&patch)
        );
        crate::playback_ingress::apply_latest_playback(world);
        world.flush();
    };
    publish(
        &mut app,
        PlayerState {
            playback_input_id: Some(7),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Input { id: file_id },
                can_seek: true,
                live_program: None,
            }),
            playback_state: Some(PlaybackState::Playing),
            title: Some("Recording.wav".into()),
            ..position_tick(60_000)
        },
    );
    assert!(app.world().resource::<CurrentPlayingTrack>().0.is_none());
    assert!(app.world().resource::<CurrentPlayingPlaylistEntry>().0.is_none());
    assert!(app.world().resource::<ControlBarCoverState>().cover_hash.is_empty());
    let slider = app
        .world_mut()
        .query_filtered::<Entity, With<UiControlBarProgress>>()
        .single(app.world())
        .unwrap();
    let change = |value, is_final| super::ValueChange::<f32> {
        source: slider,
        value,
        is_final,
    };
    app.world_mut().trigger(change(80., false));
    app.world_mut().flush();
    assert!(app.world().get::<UiControlBarProgressDragging>(slider).is_some());
    assert!(app.world().get::<super::PlaybackSeekGesture>(slider).is_some());
    app.world_mut().entity_mut(slider).insert(SliderValue(80.));
    publish(&mut app, position_tick(61_000));
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 80.);
    assert_eq!(
        app.world().get::<UiControlBarProgressTotalMs>(slider).unwrap().total_ms,
        180_000
    );
    assert_progress_caption(app.world_mut(), "2:24 / 3:00");
    assert!(app.world().resource::<CapturedControlBarTasks>().0.is_empty());

    app.world_mut().trigger(change(75., true));
    app.world_mut().flush();
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedControlBarTasks>().0);
    assert_eq!(tasks.len(), 1);
    let run = tasks.pop().unwrap().0.take().unwrap();
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let invoke = tokio::spawn(run(crate::invoke_sender::InvokeSender { ivk_tx }));
    let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.unwrap() else {
        panic!("expected sequenced playback action");
    };
    let Ivk::SeekMusic(reply, seek) = *request else {
        panic!("expected seek")
    };
    assert_eq!(seek.position_ms, 135_000);
    assert_eq!(
        seek.entry,
        Some(ZoneEntryIntent::AudioInput {
            audio_input_id: file_id,
            input_id: 7
        })
    );
    assert_eq!(seek.guard.target.zone_id, "zone-a");
    reply
        .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
            zone_id: "zone-a".into(),
        }))
        .unwrap();
    invoke.await.unwrap().unwrap().apply(app.world_mut());
}
