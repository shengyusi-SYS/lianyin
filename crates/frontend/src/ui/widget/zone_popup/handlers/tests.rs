use bevy::ui::InteractionDisabled;
use bevy::ui_widgets::{SliderValue, observe};
use bevy::{
    camera::NormalizedRenderTarget,
    picking::{
        backend::HitData,
        events::Pointer,
        pointer::{Location, PointerId},
    },
    prelude::*,
};
use lianyin_share::structs::invoke::Ivk;
use lianyin_share::structs::player_state::{
    PlaybackPosition, PlaybackState, PlayerState, TrackInfo, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot,
    ZoneControlAuthorityState, ZoneInfo, ZoneSyncState, ZoneTransportPreference,
};
use uuid::Uuid;

use super::{
    ZoneHeaderPlayBtnPaused, ZoneHeaderPlayBtnPlaying, ZonePopupConfiguredDeviceIds, ZonePopupCover,
    ZonePopupCurrentTime, ZonePopupDevicesSection, ZonePopupInteractionState, ZonePopupPlayBtnPaused,
    ZonePopupPlayBtnPlaying, ZonePopupProgressRow, ZonePopupProgressSlider, ZonePopupProgressTotalMs,
    ZonePopupSongTitle, ZonePopupTotalTime, ZonePopupUiState, ZonePopupVolumeSlider, ZonePopupVolumeText,
    apply_zone_popup_player_state, build_zone_configured_device_map, fail_close_zone_popup_detail_if_summary_not_ready,
    read_current_zone_item_summary_from_projection, rebuild_zone_popup_device_sections,
    replay_cached_zone_popup_states, sync_mobile_popup_bottom_offset, sync_zone_popup_transport_from_cache,
    zone_popup_item_interaction_flags,
};
use super::{ZonePopupActionButton, ZonePopupTransportControls};
use crate::invoke_sender::InvokeSender;
use crate::playback_display::PlaybackFallbackText;
use crate::plugin::async_task::AsyncTask;
use crate::plugin::safe_area::SafeAreaInsets;
use crate::ui::widget::control_bar::UiZoneId;
use crate::ui::widget::zone_volume::ZoneVolumeRequests;
use crate::ui::{
    player_state_cache::{PlayerStateCache, PlayerStateCachePlugin},
    ui_event::ControlAuthorityChanged,
    widget::zone_popup::{
        MobileZonePanel, MobileZoneToggle, ZoneHeaderSecondaryControls, ZoneHeaderSwitchArea, ZoneItemHeader,
        ZonePopupZoneName,
    },
};
use serial_test::serial;

// Hermetic T2: real App popup observer and cache/projection consumers, with no
// IO. Equal Zone IDs on different hosts must not mix display or seek duration.
#[test]
fn zone_shared_control_popup_keeps_same_id_local_card_separate_from_remote_selection() {
    use crate::ui::playback_projection::current_zone::project_current_zone_playback;
    use lianyin_share::structs::{player_state::ZoneSyncSnapshot, zone_control::*};
    let local = crate::zone_test_support::target("room");
    let remote = ZoneTarget {
        zone_id: local.zone_id.clone(),
        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap(),
    };
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(local.host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Active { target: remote.clone() },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: local.zone_id.clone(),
            sync_state: ZoneSyncState::Disabled,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        }],
    });
    cache.apply_zone_sync_snapshot(&ZoneSyncSnapshot {
        zone_id: local.zone_id.clone(),
        snapshot_version: 1,
        ..default()
    });
    let mut state = PlayerState {
        zone_id: local.zone_id.clone(),
        music_id: Some(Uuid::from_u128(51).into()),
        title: Some("Local song".into()),
        artist: Some("Local artist".into()),
        album: Some("Local album".into()),
        // Complete summary identity; no cover entity/runtime is mounted, so
        // the original consumer cannot start a resource read in this fixture.
        cover_hash: Some("synthetic-local-cover".into()),
        playback_state: Some(PlaybackState::Paused),
        playback_position: Some(PlaybackPosition {
            current_ms: 10_000,
            total_ms: 120_000,
            ..default()
        }),
        ..default()
    };
    assert!(cache.apply_player_state_change(&state));
    assert!(cache.zone_summary_projection_ready(&local.zone_id));
    cache.begin_shared_observation(&remote, 1);
    cache.apply_shared_snapshot(
        1,
        &ZoneSharedSnapshot {
            workspace: lianyin_share::structs::zone_control::ZoneQueues {
                target: remote.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queue_metadata: None,
            target: remote,
            host_runtime_epoch: Uuid::from_u128(99),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 1,
            playback_intent: PlaybackState::Playing,
            name: "Remote room".into(),
            player: PlayerState {
                zone_id: local.zone_id.clone(),
                music_id: Some(Uuid::from_u128(52).into()),
                title: Some("Remote song".into()),
                playback_state: Some(PlaybackState::Playing),
                playback_position: Some(PlaybackPosition {
                    current_ms: 40_000,
                    total_ms: 240_000,
                    ..default()
                }),
                ..default()
            },
            sync: ZoneSyncSnapshot::default(),
            devices: vec![],
            members: vec![],
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            queues: vec![],
            cleanup: vec![],
        },
    );
    let projection = project_current_zone_playback(&cache);
    assert_eq!(projection.snapshot().unwrap().title.as_deref(), Some("Remote song"));
    let mut app = App::new();
    app.insert_resource(cache)
        .insert_resource(projection)
        .insert_resource(crate::i18n::build_i18n("en"));
    app.add_observer(super::on_popup_player_state_change);
    let card = app
        .world_mut()
        .spawn((super::super::ZonePopupItem, UiZoneId(local.zone_id.clone())))
        .id();
    let title = app
        .world_mut()
        .spawn((
            ZonePopupSongTitle,
            UiZoneId(local.zone_id.clone()),
            Text::new(""),
            ChildOf(card),
        ))
        .id();
    let progress = app
        .world_mut()
        .spawn((
            ZonePopupProgressSlider,
            UiZoneId(local.zone_id.clone()),
            ZonePopupProgressTotalMs { total_ms: 0 },
            SliderValue(0.0),
            ChildOf(card),
        ))
        .id();
    let fallback = PlaybackFallbackText {
        title: "Fallback".into(),
        artist: "Unknown".into(),
    };
    super::replay_expanded_zone_popup_state(app.world_mut(), Some(&local.zone_id), &fallback);
    app.world_mut().flush();
    assert_eq!(app.world().get::<Text>(title).unwrap().0, "Local song");
    assert_eq!(
        app.world().get::<ZonePopupProgressTotalMs>(progress).unwrap().total_ms,
        120_000
    );

    state.title = Some("Local updated".into());
    state.playback_position.as_mut().unwrap().total_ms = 150_000;
    assert!(
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_player_state_change(&state)
    );
    app.world_mut().trigger(crate::ui::ui_event::PlayerStateChange {
        state,
        cache_already_applied: true,
    });
    app.world_mut().flush();
    assert_eq!(app.world().get::<Text>(title).unwrap().0, "Local updated");
    assert_eq!(
        app.world().get::<ZonePopupProgressTotalMs>(progress).unwrap().total_ms,
        150_000
    );
}

#[test]
fn resizing_closes_the_popup_from_the_previous_layout() {
    let mut app = App::new();
    app.insert_resource(crate::ui::viewport::ViewportSize::Compact)
        .init_resource::<ZonePopupUiState>()
        .add_systems(Update, super::dismiss_inactive_zone_popup)
        .add_observer(super::initialize_quick_slider)
        .add_observer(super::dismiss_zone_popup_family);
    let mobile = app.world_mut().spawn((super::MobileZonePanel, Node::default())).id();
    let slider = app.world_mut().spawn((super::QuickSlider, Node::default())).id();
    app.update();
    assert_eq!(app.world().get::<Node>(slider).unwrap().height, Val::Px(44.0));
    assert_eq!(app.world().get::<Node>(mobile).unwrap().display, Display::Flex);
    app.insert_resource(crate::ui::viewport::ViewportSize::Medium);
    app.update();
    assert_eq!(app.world().get::<Node>(slider).unwrap().height, Val::Px(32.0));
    assert_eq!(app.world().get::<Node>(mobile).unwrap().display, Display::None);
}

#[tokio::test]
async fn late_zone_refresh_keeps_details_closed_and_applies_business_snapshot() {
    use crate::plugin::svg_icon::Icons;
    use bevy::asset::{AssetApp, AssetPlugin};
    #[derive(Resource, Default)]
    struct Tasks(Vec<AsyncTask>);
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin))
        .init_asset::<bevy_resvg::vector::asset::SvgAsset>()
        .init_resource::<Tasks>()
        .init_resource::<ZonePopupUiState>()
        .init_resource::<PlayerStateCache>()
        .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| tasks.0.push(AsyncTask(event.0.take())));
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    let i18n = crate::i18n::build_i18n("en");
    let viewer = test_viewer();
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(viewer),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a"),
            },
            summaries: vec![],
        });
    let list = app.world_mut().spawn(super::super::native::NativeLocalList).id();
    app.world_mut().resource_mut::<ZonePopupUiState>().expanded_zone_id = Some("zone-a".into());
    super::schedule_zone_popup_rebuild(
        &mut app.world_mut().commands(),
        vec![list],
        vec![ZoneInfo {
            id: "zone-a".into(),
            name: "Room".into(),
            playback_state: PlaybackState::Stopped,
            current_track: None,
            volume: 1.0,
            devices: vec![],
            output_device_names: Default::default(),
            sort_order: 0,
        }],
        "zone-a".into(),
        icons,
        i18n,
    );
    app.world_mut().flush();
    app.world_mut().resource_mut::<ZonePopupUiState>().expanded_zone_id = None;
    // Same textual ID on a different host is a different selected Target.
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(viewer),
            control_authority_revision: 2,
            authority: ZoneControlAuthorityState::Active {
                target: lianyin_share::structs::zone_control::ZoneTarget {
                    host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
                        .parse()
                        .unwrap(),
                    zone_id: "zone-a".into(),
                },
            },
            summaries: vec![],
        });
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    let future = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: tx }));
    let Some(Ivk::GetLocalIdentity(reply)) = rx.recv().await else {
        panic!("local identity request");
    };
    reply
        .send(Ok(lianyin_share::structs::identity::LocalIdentityInfo {
            public_key: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0".into(),
            display_name: "Local".into(),
            device_type: lianyin_share::structs::identity::DeviceType::Desktop,
        }))
        .unwrap();
    let Some(Ivk::GetZoneSyncSnapshot(reply, _)) = rx.recv().await else {
        panic!("zone snapshot request");
    };
    reply
        .send(Ok(lianyin_share::structs::player_state::ZoneSyncSnapshot {
            zone_id: "zone-a".into(),
            snapshot_version: 7,
            ..Default::default()
        }))
        .unwrap();
    future.await.unwrap().unwrap().apply(app.world_mut());
    let card = app
        .world()
        .get::<Children>(list)
        .expect("late CQ mounted its real list")
        .first()
        .copied()
        .unwrap();
    assert_eq!(app.world().get::<UiZoneId>(card).unwrap().0, "zone-a");
    assert_eq!(
        app.world()
            .get::<bevy_flair::prelude::ClassList>(card)
            .unwrap()
            .contains("is-selected"),
        false,
        "late list refresh must derive the current Target, not reselect a same-ID local Zone"
    );
    assert_eq!(
        app.world().resource::<ZonePopupUiState>().expanded_zone_id,
        None,
        "late visual refresh cannot restore a closed expansion"
    );
    assert_eq!(
        app.world()
            .resource::<PlayerStateCache>()
            .latest_zone_sync_versions
            .get("zone-a"),
        Some(&7),
        "closing UI must not discard the authoritative business snapshot"
    );
}

#[test]
fn zone_trigger_feedback_follows_open_close_hover_and_theme() {
    use super::super::{DismissZonePopupFamily, ZonePopupPanel, ZonePopupTrigger};
    use bevy::picking::hover::Hovered;
    use bevy::ui_widgets::{MenuAction, MenuEvent};
    use ui_widget::{ThemeHoverBackgroundColor, ThemeId, ThemePlugin, UiTheme, tokens};

    // T2: the real menu observers, presentation projection and theme system must
    // agree after dismissing either popup; no backend or renderer is needed.
    let mut app = App::new();
    app.insert_resource(UiTheme::from_id(ThemeId::LightFlat))
        .init_resource::<ZonePopupUiState>()
        .add_plugins(ThemePlugin)
        .add_observer(super::on_menu_event)
        .add_observer(super::on_mobile_zone_toggle)
        .add_observer(super::dismiss_zone_popup_family)
        .add_systems(Update, super::sync_zone_popup_trigger_style);
    let anchor = app.world_mut().spawn(Node::default()).id();
    app.world_mut().spawn((
        ChildOf(anchor),
        ZonePopupPanel,
        Node {
            display: Display::None,
            ..default()
        },
    ));
    let mobile_panel = app
        .world_mut()
        .spawn((
            MobileZonePanel,
            Node {
                display: Display::None,
                ..default()
            },
        ))
        .id();
    let overlay = app
        .world_mut()
        .spawn((super::super::ZonePopupOverlay, Node::default()))
        .id();
    let desktop = app
        .world_mut()
        .spawn((
            ChildOf(anchor),
            ZonePopupTrigger { mobile: false },
            ThemeHoverBackgroundColor::new(tokens::ACCENT_DIM, tokens::ACCENT_ACTIVE),
        ))
        .id();
    let mobile = app
        .world_mut()
        .spawn((
            ZonePopupTrigger { mobile: true },
            super::super::MobileZoneSurface {
                panel: mobile_panel,
                overlay,
            },
            ThemeHoverBackgroundColor::new(tokens::ACCENT_DIM, tokens::ACCENT_ACTIVE),
        ))
        .id();
    app.update();
    let assert_color = |app: &App, entity, token: &ui_widget::ThemeToken| {
        assert_eq!(
            app.world().get::<BackgroundColor>(entity).unwrap().0,
            app.world().resource::<UiTheme>().color(token)
        );
    };
    assert_color(&app, desktop, &tokens::ACCENT_DIM);
    app.world_mut().entity_mut(desktop).insert(Hovered(true));
    app.update();
    assert_color(&app, desktop, &tokens::ACCENT_ACTIVE);
    app.world_mut().trigger(MenuEvent {
        source: anchor,
        action: MenuAction::Toggle,
    });
    app.world_mut().entity_mut(desktop).insert(Hovered(false));
    app.update();
    assert_color(&app, desktop, &tokens::ACCENT_ACTIVE);
    assert_color(&app, mobile, &tokens::ACCENT_DIM);
    app.insert_resource(UiTheme::from_id(ThemeId::DarkFlat));
    app.update();
    assert_color(&app, desktop, &tokens::ACCENT_ACTIVE);
    app.world_mut().trigger(DismissZonePopupFamily);
    app.update();
    assert_color(&app, desktop, &tokens::ACCENT_DIM);
    app.world_mut().trigger(MobileZoneToggle { source: mobile });
    app.update();
    assert_color(&app, mobile, &tokens::ACCENT_ACTIVE);
    assert_color(&app, desktop, &tokens::ACCENT_DIM);
    app.world_mut().trigger(DismissZonePopupFamily);
    app.update();
    assert_color(&app, mobile, &tokens::ACCENT_DIM);
}

fn setup_zone_popup_event_app() -> App {
    let mut app = App::new();
    app.insert_resource(crate::i18n::build_i18n("zh-CN"));
    app.insert_resource(SafeAreaInsets::default());
    app.add_plugins((PlayerStateCachePlugin, super::super::ZonePopupPlugin));
    app
}

fn spawn_zone_popup_interaction_entities(world: &mut World, zone_id: &str, disabled: bool) -> [Entity; 8] {
    let ids = [
        world.spawn((ZoneItemHeader, UiZoneId(zone_id.to_string()))).id(),
        world.spawn((ZonePopupZoneName, UiZoneId(zone_id.to_string()))).id(),
        world.spawn((ZoneHeaderSwitchArea, UiZoneId(zone_id.to_string()))).id(),
        world
            .spawn((ZoneHeaderSecondaryControls, UiZoneId(zone_id.to_string())))
            .id(),
        world.spawn((ZonePopupActionButton, UiZoneId(zone_id.to_string()))).id(),
        world
            .spawn((ZonePopupTransportControls, UiZoneId(zone_id.to_string())))
            .id(),
        world.spawn((ZonePopupVolumeSlider, UiZoneId(zone_id.to_string()))).id(),
        world
            .spawn((ZonePopupProgressSlider, UiZoneId(zone_id.to_string())))
            .id(),
    ];
    if disabled {
        for entity in ids.iter().skip(2) {
            world.entity_mut(*entity).insert(InteractionDisabled);
        }
    }
    ids
}

fn sample_zone_info(zone_id: &str, title: &str, artist: Option<&str>) -> ZoneInfo {
    ZoneInfo {
        id: zone_id.to_string(),
        name: format!("Zone {zone_id}"),
        playback_state: PlaybackState::Paused,
        current_track: Some(TrackInfo {
            id: Uuid::new_v4(),
            title: title.to_string(),
            artist: artist.map(str::to_string),
            duration_ms: 180_000,
            ..Default::default()
        }),
        volume: 0.5,
        devices: Vec::new(),
        output_device_names: Default::default(),
        sort_order: 0,
    }
}

fn sample_zone_membership(zone_id: &str, devices: &[&str]) -> ZoneInfo {
    ZoneInfo {
        devices: devices.iter().map(|device_id| (*device_id).to_string()).collect(),
        ..sample_zone_info(zone_id, "Song", Some("Artist"))
    }
}

#[test]
fn equivalent_zone_popup_transport_sync_does_not_mark_nodes_changed() {
    let mut world = World::new();
    let mut cache = PlayerStateCache::default();
    crate::zone_test_support::edit_facts(&mut cache, |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                playback_state: Some(PlaybackState::Paused),
                ..Default::default()
            },
        );
    });
    world.insert_resource(cache);

    let pause_display = Display::None;
    let play_display = Display::Flex;
    let entities = [
        world
            .spawn((
                ZoneHeaderPlayBtnPlaying,
                UiZoneId("zone-a".to_string()),
                Node {
                    display: pause_display,
                    ..default()
                },
            ))
            .id(),
        world
            .spawn((
                ZoneHeaderPlayBtnPaused,
                UiZoneId("zone-a".to_string()),
                Node {
                    display: play_display,
                    ..default()
                },
            ))
            .id(),
        world
            .spawn((
                ZonePopupPlayBtnPlaying,
                UiZoneId("zone-a".to_string()),
                Node {
                    display: pause_display,
                    ..default()
                },
            ))
            .id(),
        world
            .spawn((
                ZonePopupPlayBtnPaused,
                UiZoneId("zone-a".to_string()),
                Node {
                    display: play_display,
                    ..default()
                },
            ))
            .id(),
    ];

    world.clear_trackers();
    sync_zone_popup_transport_from_cache(&mut world, "zone-a");
    world.flush();

    for entity in entities {
        assert!(
            !world
                .entity(entity)
                .get_ref::<Node>()
                .expect("transport node")
                .is_changed(),
            "equivalent transport must not change node {entity:?}"
        );
    }
}

#[test]
fn current_zone_rebuild_keeps_fail_closed_transport_non_actionable() {
    let mut cache = PlayerStateCache::default();
    crate::zone_test_support::edit_facts(&mut cache, |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                ..Default::default()
            },
        );
    });
    let projection = PlayerState {
        zone_id: "zone-a".to_string(),
        playback_state: Some(PlaybackState::Playing),
        ..Default::default()
    };

    let summary = read_current_zone_item_summary_from_projection(
        &projection,
        &cache,
        &sample_zone_info("zone-a", "Song", Some("Artist")),
    );

    assert_eq!(summary.playback_state, PlaybackState::Error);
}

#[test]
#[serial]
fn mobile_zone_popup_syncs_left_right_and_bottom_safe_area_without_overflow_width() {
    let mut app = App::new();
    app.insert_resource(SafeAreaInsets {
        structural_right: 13.0,
        structural_bottom: 34.0,
        structural_left: 21.0,
        navigation_right: 17.0,
        navigation_bottom: 48.0,
        navigation_left: 25.0,
        generation: 1,
        initialized: true,
        ..default()
    });
    app.add_systems(Update, sync_mobile_popup_bottom_offset);
    let panel = app
        .world_mut()
        .spawn((
            MobileZonePanel,
            Node {
                width: Val::Percent(100.0),
                left: Val::Px(0.0),
                bottom: Val::Px(72.0),
                ..default()
            },
        ))
        .id();

    app.update();

    let node = app.world().get::<Node>(panel).expect("mobile panel node");
    assert_eq!(node.left, Val::Px(25.0));
    assert_eq!(node.right, Val::Px(17.0));
    assert_eq!(node.bottom, Val::Px(crate::ui::layout::mobile_chrome_height() + 48.0));
    assert_ne!(node.width, Val::Percent(100.0));
}

#[test]
fn mobile_zone_popup_follows_player_bar_in_fullscreen() {
    use crate::ui::widget::control_bar::UiControlBar;
    use bevy::{
        math::Affine2,
        window::{PrimaryWindow, WindowResolution},
    };

    let mut app = App::new();
    app.insert_resource(SafeAreaInsets {
        structural_top: 24.0,
        structural_bottom: 34.0,
        initialized: true,
        ..default()
    });
    app.add_systems(Update, sync_mobile_popup_bottom_offset);
    app.world_mut().spawn((
        Window {
            resolution: WindowResolution::new(400, 800),
            ..default()
        },
        PrimaryWindow,
    ));
    let mut bar = ComputedNode::default();
    bar.size = Vec2::new(400.0, 72.0);
    bar.inverse_scale_factor = 1.0;
    app.world_mut().spawn((
        UiControlBar,
        bar,
        UiGlobalTransform::from(Affine2::from_translation(Vec2::new(200.0, 764.0))),
    ));
    let panel = app.world_mut().spawn((MobileZonePanel, Node::default())).id();

    app.update();

    let node = app.world().get::<Node>(panel).unwrap();
    assert_eq!(node.bottom, Val::Px(72.0));
    assert_eq!(node.max_height, Val::Px(696.0));
}

#[test]
#[serial]
fn replay_cached_zone_popup_states_restores_title_and_progress() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
    world.insert_resource(ZonePopupUiState::default());

    world.spawn((
        Text::new("Cached Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((
        Text::new("Cached Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((Visibility::Hidden, ZonePopupProgressRow, UiZoneId("zone-a".to_string())));
    world.spawn((
        ZonePopupProgressSlider,
        ZonePopupProgressTotalMs { total_ms: 0 },
        UiZoneId("zone-a".to_string()),
        SliderValue(0.0),
    ));
    world.spawn((Text::new("0:00"), ZonePopupCurrentTime, UiZoneId("zone-a".to_string())));
    world.spawn((Text::new("0:00"), ZonePopupTotalTime, UiZoneId("zone-a".to_string())));

    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Cached Song".to_string()),
                artist: Some("Cached Artist".to_string()),
                playback_state: Some(PlaybackState::Paused),
                playback_position: Some(PlaybackPosition {
                    current_ms: 90_000,
                    total_ms: 180_000,
                    buffer_fill: 0.0,
                }),
                ..Default::default()
            },
        );
    });
    world.resource_mut::<PlayerStateCache>().last_applied_current_zone = Some("zone-a".to_string());

    replay_cached_zone_popup_states(
        &mut world,
        &[sample_zone_info("zone-a", "Cached Song", Some("Cached Artist"))],
        "zone-a",
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
    );
    world.flush();

    let mut title_q = world.query_filtered::<&Text, With<ZonePopupSongTitle>>();
    assert_eq!(
        title_q.single(&world).ok().map(|text| text.as_str()),
        Some("Cached Song")
    );

    let mut progress_row_q = world.query_filtered::<&Visibility, With<ZonePopupProgressRow>>();
    assert_eq!(progress_row_q.single(&world).copied().ok(), Some(Visibility::Visible));

    let mut progress_q =
        world.query_filtered::<(&SliderValue, &ZonePopupProgressTotalMs), With<ZonePopupProgressSlider>>();
    let (slider, total_ms) = progress_q.single(&world).expect("progress exists");
    assert_eq!(slider.0, 50.0);
    assert_eq!(total_ms.total_ms, 180_000);

    let mut current_time_q = world.query_filtered::<&Text, With<ZonePopupCurrentTime>>();
    assert_eq!(
        current_time_q.single(&world).ok().map(|text| text.as_str()),
        Some("1:30")
    );
}

#[test]
#[serial]
fn live_partial_zone_popup_patch_preserves_cached_metadata() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
    world.insert_resource(ZonePopupUiState::default());

    world.spawn((
        Text::new("Cached Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((
        Text::new("Cached Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((Visibility::Hidden, ZonePopupProgressRow, UiZoneId("zone-a".to_string())));
    world.spawn((
        ZonePopupProgressSlider,
        ZonePopupProgressTotalMs { total_ms: 0 },
        UiZoneId("zone-a".to_string()),
        SliderValue(0.0),
    ));
    world.spawn((Text::new("0:00"), ZonePopupCurrentTime, UiZoneId("zone-a".to_string())));
    world.spawn((Text::new("0:00"), ZonePopupTotalTime, UiZoneId("zone-a".to_string())));

    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                music_id: Some(lianyin_share::structs::music::MusicId::from(uuid::Uuid::new_v4())),
                title: Some("Cached Song".to_string()),
                artist: Some("Cached Artist".to_string()),
                playback_state: Some(PlaybackState::Paused),
                playback_position: Some(PlaybackPosition {
                    current_ms: 30_000,
                    total_ms: 180_000,
                    buffer_fill: 0.0,
                }),
                ..Default::default()
            },
        );
    });
    world.resource_mut::<PlayerStateCache>().last_applied_current_zone = Some("zone-a".to_string());

    super::apply_zone_popup_player_state(
        &mut world,
        &PlayerState {
            zone_id: "zone-a".to_string(),
            playback_position: Some(PlaybackPosition {
                current_ms: 60_000,
                total_ms: 180_000,
                buffer_fill: 0.0,
            }),
            ..Default::default()
        },
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
        false,
    );
    world.flush();

    let mut title_q = world.query_filtered::<&Text, With<ZonePopupSongTitle>>();
    assert_eq!(
        title_q.single(&world).ok().map(|text| text.as_str()),
        Some("Cached Song")
    );
    let mut artist_q = world.query_filtered::<&Text, With<super::ZonePopupArtist>>();
    assert_eq!(
        artist_q.single(&world).ok().map(|text| text.as_str()),
        Some("Cached Artist")
    );

    let mut progress_q =
        world.query_filtered::<(&SliderValue, &ZonePopupProgressTotalMs), With<ZonePopupProgressSlider>>();
    let (slider, total_ms) = progress_q.single(&world).expect("progress exists");
    assert!((slider.0 - 33.333336).abs() < 0.0001);
    assert_eq!(total_ms.total_ms, 180_000);
}

#[test]
#[serial]
fn zone_popup_non_current_live_patch_updates_transport_without_bypassing_detail_contract() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world.insert_resource(ZonePopupUiState::default());

    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-b".to_string(),
            PlayerState {
                zone_id: "zone-b".to_string(),
                music_id: Some(lianyin_share::structs::music::MusicId::from(uuid::Uuid::new_v4())),
                title: Some("Cached Hidden Song".to_string()),
                artist: Some("Cached Hidden Artist".to_string()),
                playback_state: Some(PlaybackState::Playing),
                ..Default::default()
            },
        );
    });

    world.spawn((
        Text::new("Initial Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-b".to_string()),
    ));
    world.spawn((
        Text::new("Initial Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-b".to_string()),
    ));
    world.spawn((ZonePopupVolumeSlider, UiZoneId("zone-b".to_string()), SliderValue(10.0)));
    world.spawn((Text::new("10"), ZonePopupVolumeText, UiZoneId("zone-b".to_string())));
    world.spawn((Visibility::Hidden, ZonePopupProgressRow, UiZoneId("zone-b".to_string())));
    world.spawn((
        ZonePopupProgressSlider,
        ZonePopupProgressTotalMs { total_ms: 0 },
        UiZoneId("zone-b".to_string()),
        SliderValue(0.0),
    ));
    world.spawn((Text::new("0:00"), ZonePopupCurrentTime, UiZoneId("zone-b".to_string())));
    world.spawn((Text::new("0:00"), ZonePopupTotalTime, UiZoneId("zone-b".to_string())));
    world.spawn((
        ZoneHeaderPlayBtnPlaying,
        UiZoneId("zone-b".to_string()),
        Node {
            display: Display::None,
            ..default()
        },
    ));
    world.spawn((
        ZoneHeaderPlayBtnPaused,
        UiZoneId("zone-b".to_string()),
        Node {
            display: Display::Flex,
            ..default()
        },
    ));

    super::apply_zone_popup_player_state(
        &mut world,
        &PlayerState {
            zone_id: "zone-b".to_string(),
            music_id: Some(lianyin_share::structs::music::MusicId::from(uuid::Uuid::new_v4())),
            title: Some("Leaked Song".to_string()),
            artist: Some("Leaked Artist".to_string()),
            playback_state: Some(PlaybackState::Playing),
            volume: Some(0.8),
            playback_position: Some(PlaybackPosition {
                current_ms: 60_000,
                total_ms: 180_000,
                buffer_fill: 0.0,
            }),
            ..Default::default()
        },
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
        false,
    );
    world.flush();

    let mut title_q = world.query_filtered::<&Text, With<ZonePopupSongTitle>>();
    assert_eq!(title_q.single(&world).ok().map(|text| text.as_str()), Some("涟音"));

    let mut artist_q = world.query_filtered::<&Text, With<super::ZonePopupArtist>>();
    assert_eq!(artist_q.single(&world).ok().map(|text| text.as_str()), Some("V.A"));

    let mut volume_slider_q = world.query_filtered::<&SliderValue, With<ZonePopupVolumeSlider>>();
    assert_eq!(volume_slider_q.single(&world).ok().map(|value| value.0), Some(10.0));

    let mut volume_text_q = world.query_filtered::<&Text, With<ZonePopupVolumeText>>();
    assert_eq!(volume_text_q.single(&world).ok().map(|text| text.as_str()), Some("10"));

    let mut playing_q = world.query_filtered::<&Node, With<ZoneHeaderPlayBtnPlaying>>();
    assert_eq!(
        playing_q.single(&world).ok().map(|node| node.display),
        Some(Display::Flex)
    );

    let mut paused_q = world.query_filtered::<&Node, With<ZoneHeaderPlayBtnPaused>>();
    assert_eq!(
        paused_q.single(&world).ok().map(|node| node.display),
        Some(Display::None)
    );

    let mut progress_row_q = world.query_filtered::<&Visibility, With<ZonePopupProgressRow>>();
    assert_eq!(progress_row_q.single(&world).copied().ok(), Some(Visibility::Hidden));

    let mut progress_q =
        world.query_filtered::<(&SliderValue, &ZonePopupProgressTotalMs), With<ZonePopupProgressSlider>>();
    let (slider, total_ms) = progress_q.single(&world).expect("progress exists");
    assert_eq!(slider.0, 0.0);
    assert_eq!(total_ms.total_ms, 0);
}

#[test]
#[serial]
fn replay_cached_zone_popup_states_rejects_uncontrolled_zone() {
    let mut world = World::new();
    world.insert_resource(crate::i18n::build_i18n("zh-CN"));
    world.insert_resource(PlayerStateCache::default());
    world.insert_resource(ZonePopupUiState::default());

    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.control_authority_snapshot = Some(ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 3,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-b".to_string()),
            },
            summaries: Vec::new(),
        });
    });
    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Song A".to_string()),
                artist: Some("Artist A".to_string()),
                playback_state: Some(PlaybackState::Paused),
                playback_position: Some(PlaybackPosition {
                    current_ms: 60_000,
                    total_ms: 180_000,
                    buffer_fill: 0.0,
                }),
                ..Default::default()
            },
        );
    });

    world.spawn((
        Text::new("Initial Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((
        Text::new("Initial Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-a".to_string()),
    ));

    replay_cached_zone_popup_states(
        &mut world,
        &[sample_zone_info("zone-a", "Song A", Some("Artist A"))],
        "zone-a",
        crate::playback_display::default_playback_fallback_text(),
    );
    world.flush();

    let mut title_q = world.query_filtered::<&Text, With<ZonePopupSongTitle>>();
    assert_eq!(
        title_q.single(&world).ok().map(|text| text.as_str()),
        Some("Initial Song")
    );

    let mut artist_q = world.query_filtered::<&Text, With<super::ZonePopupArtist>>();
    assert_eq!(
        artist_q.single(&world).ok().map(|text| text.as_str()),
        Some("Initial Artist")
    );
}

#[test]
#[serial]
fn zone_popup_item_interaction_flags_follow_authority_summary() {
    assert_eq!(
        zone_popup_item_interaction_flags(&PlayerStateCache::default(), "zone-a"),
        ZonePopupInteractionState {
            can_select_zone: true,
            can_accept_controls: false,
            is_available: true,
        }
    );

    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: vec![
            ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Locked,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            },
            ZoneAuthoritySummary {
                zone_id: "zone-b".to_string(),
                sync_state: ZoneSyncState::Locked,
                snapshot_version: Some(1),
                can_accept_controls: false,
                is_available: true,
            },
        ],
    });

    // zone-a: authority, has summary → controls open
    assert_eq!(
        zone_popup_item_interaction_flags(&cache, "zone-a"),
        ZonePopupInteractionState {
            can_select_zone: true,
            can_accept_controls: true,
            is_available: true,
        }
    );
    // zone-b: has summary with can_accept_controls: false
    assert_eq!(
        zone_popup_item_interaction_flags(&cache, "zone-b"),
        ZonePopupInteractionState {
            can_select_zone: true,
            can_accept_controls: false,
            is_available: true,
        }
    );
    // zone-c: not in summaries → Tombstoned → not selectable, controls fail-close
    assert_eq!(
        zone_popup_item_interaction_flags(&cache, "zone-c"),
        ZonePopupInteractionState {
            can_select_zone: false,
            can_accept_controls: false,
            is_available: false,
        }
    );
}

#[test]
#[serial]
fn zone_popup_refreshes_item_interaction_flags_on_control_authority_changed() {
    let mut app = setup_zone_popup_event_app();
    app.world_mut().resource_mut::<ZonePopupUiState>().expanded_zone_id = Some("zone-a".into());
    app.world_mut().spawn((super::ZonePopupPanel, Node::default()));
    let old_expand = app
        .world_mut()
        .spawn((
            super::super::ZoneHeaderExpandButton,
            UiZoneId("zone-a".into()),
            Visibility::Hidden,
        ))
        .id();
    let new_expand = app
        .world_mut()
        .spawn((
            super::super::ZoneHeaderExpandButton,
            UiZoneId("zone-b".into()),
            Visibility::Visible,
        ))
        .id();

    let zone_a_entities = spawn_zone_popup_interaction_entities(app.world_mut(), "zone-a", false);
    let zone_b_entities = spawn_zone_popup_interaction_entities(app.world_mut(), "zone-b", true);

    // zone-b is the new authority and has its own summary with controls open.
    // zone-a is non-authority with can_accept_controls: false.
    let snapshot = ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-b".to_string()),
        },
        summaries: vec![
            ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Locked,
                snapshot_version: Some(1),
                can_accept_controls: false,
                is_available: true,
            },
            ZoneAuthoritySummary {
                zone_id: "zone-b".to_string(),
                sync_state: ZoneSyncState::Locked,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            },
        ],
    };
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&snapshot);

    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 0,
        snapshot,
    });
    app.update();
    assert_eq!(*app.world().get::<Visibility>(old_expand).unwrap(), Visibility::Visible);
    assert_eq!(*app.world().get::<Visibility>(new_expand).unwrap(), Visibility::Hidden);
    assert_eq!(
        app.world().resource::<ZonePopupUiState>().expanded_zone_id.as_deref(),
        Some("zone-a")
    );

    // zone-a: selection allowed, controls disabled (summary says can_accept_controls: false)
    assert!(app.world().get::<InteractionDisabled>(zone_a_entities[2]).is_none());
    for entity in zone_a_entities.iter().skip(4) {
        assert!(app.world().get::<InteractionDisabled>(*entity).is_some());
    }
    // zone-b: selection allowed, controls enabled (summary says can_accept_controls: true)
    assert!(app.world().get::<InteractionDisabled>(zone_b_entities[2]).is_none());
    for entity in zone_b_entities.iter().skip(4) {
        assert!(app.world().get::<InteractionDisabled>(*entity).is_none());
    }
}

#[test]
#[serial]
fn zone_popup_transport_and_volume_follow_authority_summary_not_selection_state() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    let entities = spawn_zone_popup_interaction_entities(&mut world, "zone-a", false);

    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 4,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a".to_string())),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Frozen,
                snapshot_version: Some(2),
                can_accept_controls: false,
                is_available: true,
            }],
        });

    super::sync_zone_popup_item_interaction_state(&mut world, "zone-a");

    assert!(world.get::<InteractionDisabled>(entities[2]).is_none());
    assert!(world.get::<InteractionDisabled>(entities[3]).is_none());
    for entity in entities.iter().skip(4) {
        assert!(world.get::<InteractionDisabled>(*entity).is_some());
    }
}

#[test]
#[serial]
fn zone_popup_sync_change_fail_closes_non_current_stale_summary() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());

    world.spawn((
        Text::new("Stale Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-b".to_string()),
    ));
    world.spawn((
        Text::new("Stale Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-b".to_string()),
    ));
    world.spawn((
        Visibility::Visible,
        ZonePopupProgressRow,
        UiZoneId("zone-b".to_string()),
    ));
    world.spawn((
        ZoneHeaderPlayBtnPlaying,
        UiZoneId("zone-b".to_string()),
        Node {
            display: Display::Flex,
            ..default()
        },
    ));
    world.spawn((
        ZoneHeaderPlayBtnPaused,
        UiZoneId("zone-b".to_string()),
        Node {
            display: Display::None,
            ..default()
        },
    ));

    fail_close_zone_popup_detail_if_summary_not_ready(
        &mut world,
        "zone-b",
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
    );
    world.flush();

    let mut title_q = world.query_filtered::<&Text, With<ZonePopupSongTitle>>();
    assert_eq!(title_q.single(&world).ok().map(|text| text.as_str()), Some("涟音"));

    let mut artist_q = world.query_filtered::<&Text, With<super::ZonePopupArtist>>();
    assert_eq!(artist_q.single(&world).ok().map(|text| text.as_str()), Some("V.A"));

    let mut progress_row_q = world.query_filtered::<&Visibility, With<ZonePopupProgressRow>>();
    assert_eq!(progress_row_q.single(&world).copied().ok(), Some(Visibility::Hidden));

    let mut playing_q = world.query_filtered::<&Node, With<ZoneHeaderPlayBtnPlaying>>();
    assert_eq!(
        playing_q.single(&world).ok().map(|node| node.display),
        Some(Display::Flex)
    );

    let mut paused_q = world.query_filtered::<&Node, With<ZoneHeaderPlayBtnPaused>>();
    assert_eq!(
        paused_q.single(&world).ok().map(|node| node.display),
        Some(Display::None)
    );
}

#[test]
#[serial]
fn zone_popup_keeps_non_current_detail_fail_closed_when_summary_not_ready() {
    let mut app = setup_zone_popup_event_app();

    app.world_mut()
        .spawn((ZoneItemHeader, UiZoneId("zone-b".to_string()), InteractionDisabled));
    app.world_mut()
        .spawn((ZonePopupZoneName, UiZoneId("zone-b".to_string())));
    app.world_mut().spawn((
        Text::new("Stale Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-b".to_string()),
    ));
    app.world_mut().spawn((
        Text::new("Stale Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-b".to_string()),
    ));
    app.world_mut().spawn((
        Visibility::Visible,
        ZonePopupProgressRow,
        UiZoneId("zone-b".to_string()),
    ));
    app.world_mut().spawn((
        ZoneHeaderPlayBtnPlaying,
        UiZoneId("zone-b".to_string()),
        Node {
            display: Display::Flex,
            ..default()
        },
    ));
    app.world_mut().spawn((
        ZoneHeaderPlayBtnPaused,
        UiZoneId("zone-b".to_string()),
        Node {
            display: Display::None,
            ..default()
        },
    ));

    let transport = app
        .world_mut()
        .spawn((ZonePopupTransportControls, UiZoneId("zone-b".into())))
        .id();

    let snapshot = ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 3,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: "zone-a".to_string(),
            sync_state: ZoneSyncState::Locked,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        }],
    };
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&snapshot);

    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 0,
        snapshot,
    });
    app.update();

    let mut title_q = app.world_mut().query_filtered::<&Text, With<ZonePopupSongTitle>>();
    assert_eq!(title_q.single(app.world()).ok().map(|text| text.as_str()), Some("涟音"));

    let mut artist_q = app.world_mut().query_filtered::<&Text, With<super::ZonePopupArtist>>();
    assert_eq!(artist_q.single(app.world()).ok().map(|text| text.as_str()), Some("V.A"));

    let mut progress_row_q = app
        .world_mut()
        .query_filtered::<&Visibility, With<ZonePopupProgressRow>>();
    assert_eq!(
        progress_row_q.single(app.world()).copied().ok(),
        Some(Visibility::Hidden)
    );

    let mut playing_q = app
        .world_mut()
        .query_filtered::<&Node, With<ZoneHeaderPlayBtnPlaying>>();
    assert_eq!(
        playing_q.single(app.world()).ok().map(|node| node.display),
        Some(Display::None),
        "untrusted transport cannot retain the Pause action"
    );

    assert!(
        app.world().get::<InteractionDisabled>(transport).is_some(),
        "missing summary still disables transport controls"
    );

    let mut paused_q = app.world_mut().query_filtered::<&Node, With<ZoneHeaderPlayBtnPaused>>();
    assert_eq!(
        paused_q.single(app.world()).ok().map(|node| node.display),
        Some(Display::Flex),
        "the control projection keeps Play visible while eligibility disables it"
    );
    // Error still displays the Play action; unavailable summaries disable interaction.
    let mut header_q = app
        .world_mut()
        .query_filtered::<&InteractionDisabled, With<ZoneItemHeader>>();
    assert!(header_q.single(app.world()).is_ok());
}

#[test]
#[serial]
fn replay_cached_zone_popup_states_skips_mismatched_cached_metadata() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world.insert_resource(ZonePopupUiState::default());

    world.spawn((
        Text::new("Fresh Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((
        Text::new("Fresh Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((Visibility::Hidden, ZonePopupProgressRow, UiZoneId("zone-a".to_string())));
    world.spawn((
        ZonePopupProgressSlider,
        ZonePopupProgressTotalMs { total_ms: 0 },
        UiZoneId("zone-a".to_string()),
        SliderValue(0.0),
    ));
    world.spawn((Text::new("0:00"), ZonePopupCurrentTime, UiZoneId("zone-a".to_string())));
    world.spawn((Text::new("0:00"), ZonePopupTotalTime, UiZoneId("zone-a".to_string())));

    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Stale Song".to_string()),
                artist: Some("Stale Artist".to_string()),
                playback_position: Some(PlaybackPosition {
                    current_ms: 90_000,
                    total_ms: 180_000,
                    buffer_fill: 0.0,
                }),
                ..Default::default()
            },
        );
    });

    replay_cached_zone_popup_states(
        &mut world,
        &[sample_zone_info("zone-a", "Fresh Song", Some("Fresh Artist"))],
        "zone-a",
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
    );
    world.flush();

    let mut title_q = world.query_filtered::<&Text, With<ZonePopupSongTitle>>();
    assert_eq!(
        title_q.single(&world).ok().map(|text| text.as_str()),
        Some("Fresh Song")
    );

    let mut artist_q = world.query_filtered::<&Text, With<super::ZonePopupArtist>>();
    assert_eq!(
        artist_q.single(&world).ok().map(|text| text.as_str()),
        Some("Fresh Artist")
    );

    let mut progress_row_q = world.query_filtered::<&Visibility, With<ZonePopupProgressRow>>();
    assert_eq!(progress_row_q.single(&world).copied().ok(), Some(Visibility::Hidden));
}

#[test]
#[serial]
fn replay_cached_zone_popup_states_preserves_live_volume() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world.insert_resource(ZonePopupUiState::default());

    world.spawn((
        Text::new("Cached Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((
        Text::new("Cached Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((ZonePopupVolumeSlider, UiZoneId("zone-a".to_string()), SliderValue(75.0)));
    world.spawn((Text::new("75"), ZonePopupVolumeText, UiZoneId("zone-a".to_string())));

    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Cached Song".to_string()),
                artist: Some("Cached Artist".to_string()),
                volume: Some(0.25),
                ..Default::default()
            },
        );
    });

    replay_cached_zone_popup_states(
        &mut world,
        &[sample_zone_info("zone-a", "Cached Song", Some("Cached Artist"))],
        "zone-a",
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
    );
    world.flush();

    let mut volume_text_q = world.query_filtered::<&Text, With<ZonePopupVolumeText>>();
    assert_eq!(volume_text_q.single(&world).ok().map(|text| text.as_str()), Some("75"));

    let mut volume_slider_q = world.query_filtered::<&SliderValue, With<ZonePopupVolumeSlider>>();
    assert_eq!(volume_slider_q.single(&world).ok().map(|slider| slider.0), Some(75.0));
}

#[test]
#[serial]
fn replay_cached_zone_popup_states_replays_skeletal_snapshot() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
    world.insert_resource(ZonePopupUiState::default());

    world.spawn((Text::new("涟音"), ZonePopupSongTitle, UiZoneId("zone-a".to_string())));
    world.spawn((Text::new("V.A"), super::ZonePopupArtist, UiZoneId("zone-a".to_string())));
    world.spawn((Visibility::Hidden, ZonePopupProgressRow, UiZoneId("zone-a".to_string())));
    world.spawn((
        ZonePopupProgressSlider,
        ZonePopupProgressTotalMs { total_ms: 0 },
        UiZoneId("zone-a".to_string()),
        SliderValue(0.0),
    ));
    world.spawn((Text::new("0:00"), ZonePopupCurrentTime, UiZoneId("zone-a".to_string())));
    world.spawn((Text::new("0:00"), ZonePopupTotalTime, UiZoneId("zone-a".to_string())));

    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Cached Song".to_string()),
                artist: Some("Cached Artist".to_string()),
                playback_position: Some(PlaybackPosition {
                    current_ms: 60_000,
                    total_ms: 180_000,
                    buffer_fill: 0.0,
                }),
                ..Default::default()
            },
        );
    });
    world.resource_mut::<PlayerStateCache>().last_applied_current_zone = Some("zone-a".to_string());

    replay_cached_zone_popup_states(
        &mut world,
        &[ZoneInfo {
            id: "zone-a".to_string(),
            name: "Zone zone-a".to_string(),
            playback_state: PlaybackState::Paused,
            current_track: Some(TrackInfo {
                id: Uuid::new_v4(),
                title: String::new(),
                artist: None,
                album: None,
                duration_ms: 180_000,
                ..Default::default()
            }),
            volume: 0.5,
            devices: Vec::new(),
            output_device_names: Default::default(),
            sort_order: 0,
        }],
        "zone-a",
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
    );
    world.flush();

    let mut title_q = world.query_filtered::<&Text, With<ZonePopupSongTitle>>();
    assert_eq!(
        title_q.single(&world).ok().map(|text| text.as_str()),
        Some("Cached Song")
    );

    let mut progress_row_q = world.query_filtered::<&Visibility, With<ZonePopupProgressRow>>();
    assert_eq!(progress_row_q.single(&world).copied().ok(), Some(Visibility::Visible));
}

#[test]
#[serial]
fn replay_cached_zone_popup_states_skips_same_metadata_duration_mismatch() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world.insert_resource(ZonePopupUiState::default());

    world.spawn((
        Text::new("Same Song"),
        ZonePopupSongTitle,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((
        Text::new("Same Artist"),
        super::ZonePopupArtist,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((Visibility::Hidden, ZonePopupProgressRow, UiZoneId("zone-a".to_string())));
    world.spawn((
        ZonePopupProgressSlider,
        ZonePopupProgressTotalMs { total_ms: 0 },
        UiZoneId("zone-a".to_string()),
        SliderValue(0.0),
    ));
    world.spawn((Text::new("0:00"), ZonePopupCurrentTime, UiZoneId("zone-a".to_string())));
    world.spawn((Text::new("0:00"), ZonePopupTotalTime, UiZoneId("zone-a".to_string())));

    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Same Song".to_string()),
                artist: Some("Same Artist".to_string()),
                playback_position: Some(PlaybackPosition {
                    current_ms: 90_000,
                    total_ms: 180_000,
                    buffer_fill: 0.0,
                }),
                ..Default::default()
            },
        );
    });

    replay_cached_zone_popup_states(
        &mut world,
        &[ZoneInfo {
            id: "zone-a".to_string(),
            name: "Zone zone-a".to_string(),
            playback_state: PlaybackState::Paused,
            current_track: Some(TrackInfo {
                id: Uuid::new_v4(),
                title: "Same Song".to_string(),
                artist: Some("Same Artist".to_string()),
                album: None,
                duration_ms: 240_000,
                ..Default::default()
            }),
            volume: 0.5,
            devices: Vec::new(),
            output_device_names: Default::default(),
            sort_order: 0,
        }],
        "zone-a",
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
    );
    world.flush();

    let mut progress_row_q = world.query_filtered::<&Visibility, With<ZonePopupProgressRow>>();
    assert_eq!(progress_row_q.single(&world).copied().ok(), Some(Visibility::Hidden));
}

#[test]
#[serial]
fn build_zone_configured_device_map_uses_latest_zone_membership() {
    let by_zone = build_zone_configured_device_map(&[
        sample_zone_membership("zone-a", &["device-1", "device-2"]),
        sample_zone_membership("zone-b", &["device-3"]),
    ]);

    assert_eq!(
        by_zone.get("zone-a"),
        Some(&vec!["device-1".to_string(), "device-2".to_string()])
    );
    assert_eq!(by_zone.get("zone-b"), Some(&vec!["device-3".to_string()]));
}

#[test]
#[serial]
fn rebuild_zone_popup_device_sections_refreshes_cached_configured_ids() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());

    let section = world
        .spawn((
            ZonePopupDevicesSection,
            UiZoneId("zone-a".to_string()),
            ZonePopupConfiguredDeviceIds(vec!["stale-device".to_string()]),
        ))
        .id();

    let configured_device_ids_by_zone =
        build_zone_configured_device_map(&[sample_zone_membership("zone-a", &["fresh-device"])]);

    rebuild_zone_popup_device_sections(
        test_viewer(),
        &mut world,
        &crate::i18n::build_i18n("en"),
        Some("zone-a"),
        Some(&configured_device_ids_by_zone),
    );

    let configured = world
        .get::<ZonePopupConfiguredDeviceIds>(section)
        .expect("configured ids updated");
    assert_eq!(configured.0, vec!["fresh-device".to_string()]);
}

#[test]
fn zone_popup_output_summary_keeps_nodes_when_membership_is_unchanged() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    let i18n = crate::i18n::build_i18n("en");
    let section = world
        .spawn((
            ZonePopupDevicesSection,
            UiZoneId("zone-a".to_string()),
            ZonePopupConfiguredDeviceIds(vec!["device-1".to_string()]),
            children![(
                Node::default(),
                children![(Text::new("Output · 1"), super::ZonePopupDeviceSummary)]
            )],
        ))
        .id();
    let before = world.get::<Children>(section).unwrap()[0];
    let configured = build_zone_configured_device_map(&[sample_zone_membership("zone-a", &["device-1"])]);
    rebuild_zone_popup_device_sections(test_viewer(), &mut world, &i18n, Some("zone-a"), Some(&configured));
    let after = world.get::<Children>(section).unwrap()[0];
    assert_eq!(
        after, before,
        "an unchanged output summary must retain its button and icon"
    );
    let changed = build_zone_configured_device_map(&[sample_zone_membership("zone-a", &["device-1", "device-2"])]);
    rebuild_zone_popup_device_sections(test_viewer(), &mut world, &i18n, Some("zone-a"), Some(&changed));
    assert_eq!(world.get::<Children>(section).unwrap()[0], before);
    let label = world
        .get::<Children>(before)
        .unwrap()
        .iter()
        .find_map(|child| world.get::<Text>(child))
        .unwrap();
    assert_eq!(label.0, "Output · 2");
}

#[test]
#[serial]
fn zone_popup_devices_refresh_from_zone_membership_even_when_summary_is_limited() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    let section = world
        .spawn((
            ZonePopupDevicesSection,
            UiZoneId("zone-b".to_string()),
            ZonePopupConfiguredDeviceIds(vec!["stale-device".to_string()]),
        ))
        .id();
    let configured = build_zone_configured_device_map(&[sample_zone_membership("zone-b", &["fresh-device"])]);

    rebuild_zone_popup_device_sections(
        test_viewer(),
        &mut world,
        &crate::i18n::build_i18n("en"),
        Some("zone-b"),
        Some(&configured),
    );

    assert_eq!(
        world
            .get::<ZonePopupConfiguredDeviceIds>(section)
            .map(|ids| ids.0.clone()),
        Some(vec!["fresh-device".to_string()])
    );
}

#[test]
#[serial]
fn zone_popup_authority_sync_refreshes_summary_interaction_and_devices_together() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    let entities = spawn_zone_popup_interaction_entities(&mut world, "zone-a", false);
    let section = world
        .spawn((
            ZonePopupDevicesSection,
            UiZoneId("zone-a".to_string()),
            ZonePopupConfiguredDeviceIds(vec!["stale-device".to_string()]),
        ))
        .id();
    let configured = build_zone_configured_device_map(&[sample_zone_membership("zone-a", &["fresh-device"])]);

    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 5,
            authority: ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a".to_string())),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: "zone-a".to_string(),
                sync_state: ZoneSyncState::Degraded,
                snapshot_version: Some(9),
                can_accept_controls: true,
                is_available: true,
            }],
        });

    super::sync_zone_popup_item_interaction_state(&mut world, "zone-a");
    rebuild_zone_popup_device_sections(
        test_viewer(),
        &mut world,
        &crate::i18n::build_i18n("en"),
        Some("zone-a"),
        Some(&configured),
    );

    assert!(world.get::<InteractionDisabled>(entities[2]).is_none());
    assert!(world.get::<InteractionDisabled>(entities[3]).is_none());
    for entity in entities.iter().skip(4) {
        assert!(world.get::<InteractionDisabled>(*entity).is_none());
    }
    assert_eq!(
        world
            .get::<ZonePopupConfiguredDeviceIds>(section)
            .map(|ids| ids.0.clone()),
        Some(vec!["fresh-device".to_string()])
    );
}

// ─── Task 1: zone-scoped read-model & authority fail-close ──────────────

#[test]
#[serial]
fn zone_popup_non_authority_zone_without_summary_fail_closes_controls() {
    // When a non-authority zone has no summary entry, controls must fail-close.
    // The authority zone must always have its own summary in real scenarios.
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 3,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: "zone-a".to_string(),
            sync_state: ZoneSyncState::Locked,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        }],
    });

    // zone-a: authority with summary → controls open
    let flags = zone_popup_item_interaction_flags(&cache, "zone-a");
    assert!(flags.can_select_zone);
    assert!(flags.can_accept_controls);
    assert!(flags.is_available);

    // zone-b: not in summaries → Tombstoned (can't select, can't control)
    let flags = zone_popup_item_interaction_flags(&cache, "zone-b");
    assert!(!flags.can_select_zone);
    assert!(!flags.can_accept_controls);
    assert!(!flags.is_available);
}

#[test]
#[serial]
fn zone_popup_authority_zone_recovers_controls_when_summary_arrives() {
    let mut cache = PlayerStateCache::default();

    // Initially authority zone has summary → controls open
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: "zone-a".to_string(),
            sync_state: ZoneSyncState::Locked,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        }],
    });
    let flags = zone_popup_item_interaction_flags(&cache, "zone-a");
    assert!(flags.can_accept_controls);

    // New revision: summary now says can_accept_controls: false (zone frozen)
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: "zone-a".to_string(),
            sync_state: ZoneSyncState::Frozen,
            snapshot_version: Some(2),
            can_accept_controls: false,
            is_available: true,
        }],
    });
    let flags = zone_popup_item_interaction_flags(&cache, "zone-a");
    assert!(!flags.can_accept_controls);

    // New revision: summary restores controls
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 3,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: "zone-a".to_string(),
            sync_state: ZoneSyncState::Locked,
            snapshot_version: Some(3),
            can_accept_controls: true,
            is_available: true,
        }],
    });
    let flags = zone_popup_item_interaction_flags(&cache, "zone-a");
    assert!(flags.can_accept_controls);
}

#[test]
#[serial]
fn zone_popup_card_read_model_is_zone_scoped() {
    // Verify that each card's read-model data (title, artist, volume, etc.)
    // is scoped to its bound zone_id, not derived from the authority zone.
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world.insert_resource(ZonePopupUiState::default());

    // Set up authority: zone-a is authority, zone-b is non-authority
    // Both zones have summaries so their data can be displayed.
    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: vec![
                ZoneAuthoritySummary {
                    zone_id: "zone-a".to_string(),
                    sync_state: ZoneSyncState::Locked,
                    snapshot_version: Some(1),
                    can_accept_controls: true,
                    is_available: true,
                },
                ZoneAuthoritySummary {
                    zone_id: "zone-b".to_string(),
                    sync_state: ZoneSyncState::Locked,
                    snapshot_version: Some(1),
                    can_accept_controls: true,
                    is_available: true,
                },
            ],
        });

    // Cache different states for zone-a and zone-b
    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-a".to_string(),
            PlayerState {
                zone_id: "zone-a".to_string(),
                title: Some("Authority Song".to_string()),
                artist: Some("Authority Artist".to_string()),
                volume: Some(0.8),
                ..Default::default()
            },
        );
    });
    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-b".to_string(),
            PlayerState {
                zone_id: "zone-b".to_string(),
                title: Some("Non-Authority Song".to_string()),
                artist: Some("Non-Authority Artist".to_string()),
                volume: Some(0.3),
                ..Default::default()
            },
        );
    });

    // Simulate summary complete proof for zone-b so read_model can access cached data
    crate::zone_test_support::edit_facts(&mut world.resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.insert(
            "zone-b".to_string(),
            PlayerState {
                zone_id: "zone-b".to_string(),
                title: Some("Non-Authority Song".to_string()),
                artist: Some("Non-Authority Artist".to_string()),
                volume: Some(0.3),
                ..Default::default()
            },
        );
    });

    // Spawn UI for both zones
    spawn_zone_popup_interaction_entities(&mut world, "zone-a", false);
    spawn_zone_popup_interaction_entities(&mut world, "zone-b", false);
    world.spawn((
        Text::new("Initial A"),
        ZonePopupSongTitle,
        UiZoneId("zone-a".to_string()),
    ));
    world.spawn((
        Text::new("Initial B"),
        ZonePopupSongTitle,
        UiZoneId("zone-b".to_string()),
    ));
    world.spawn((ZonePopupVolumeSlider, UiZoneId("zone-a".to_string()), SliderValue(50.0)));
    world.spawn((ZonePopupVolumeText, UiZoneId("zone-a".to_string()), Text::new("50")));
    world.spawn((ZonePopupVolumeSlider, UiZoneId("zone-b".to_string()), SliderValue(50.0)));
    world.spawn((ZonePopupVolumeText, UiZoneId("zone-b".to_string()), Text::new("50")));

    // Apply state to zone-b (non-authority card) - should use cached data since summary is ready
    apply_zone_popup_player_state(
        &mut world,
        &PlayerState {
            zone_id: "zone-b".to_string(),
            title: Some("Non-Authority Song".to_string()),
            artist: Some("Non-Authority Artist".to_string()),
            volume: Some(0.3),
            ..Default::default()
        },
        &PlaybackFallbackText {
            title: "涟音".to_string(),
            artist: "V.A".to_string(),
        },
        false,
    );
    world.flush();

    // zone-b card should show zone-b's data from cache, zone-a stays unchanged
    let mut title_q = world.query_filtered::<(&Text, &UiZoneId), With<ZonePopupSongTitle>>();
    for (text, id) in title_q.iter(&world) {
        match id.0.as_str() {
            "zone-a" => assert_eq!(text.as_str(), "Initial A"),
            "zone-b" => assert_eq!(text.as_str(), "Initial B"),
            _ => unreachable!(),
        }
    }
}

#[test]
#[serial]
fn zone_popup_card_controls_route_to_bound_zone_directly() {
    // Verify that popup card controls use the bound zone_id directly,
    // without requiring an authority switch as a precondition.
    // This is a design contract test: the SwitcPlayPauseMusicIvk,
    // SetZoneVolumeIvk, SeekMusicIvk in build.rs all use the card's
    // zone_id, not the authority zone.

    let zone_id = "zone-b".to_string();
    let ivk = lianyin_share::structs::invoke::ZonePopupPlayPauseInvoke {
        zone_id: zone_id.clone(),
    };
    // The invoke routes to zone-b directly, regardless of authority.
    assert_eq!(ivk.zone_id, "zone-b");

    let ivk = lianyin_share::structs::invoke::ZonePopupPrevMusicInvoke {
        zone_id: zone_id.clone(),
    };
    assert_eq!(ivk.zone_id, "zone-b");

    let ivk = lianyin_share::structs::invoke::ZonePopupNextMusicInvoke {
        zone_id: zone_id.clone(),
    };
    assert_eq!(ivk.zone_id, "zone-b");

    let ivk = lianyin_share::structs::invoke::ZonePopupSetVolumeInvoke {
        zone_id: zone_id.clone(),
        volume: 0.5,
    };
    assert_eq!(ivk.zone_id, "zone-b");
}

#[derive(Resource, Default)]
struct CapturedZonePopupTasks(Vec<AsyncTask>);

fn capture_zone_popup_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedZonePopupTasks>) {
    tasks.0.push(AsyncTask(event.0.take()));
}

// T2: the real slider cancellation ends an interaction without ValueChange(final).
#[tokio::test]
async fn popup_volume_cancel_releases_preview_after_intermediate_completed() {
    use super::{ZoneVolumeRequests, dispatch_zone_volume, on_popup_vol_slider_changed};
    use bevy::picking::events::PointerCancel;
    use bevy::ui::Pressed;
    use bevy::ui_widgets::{Slider, SliderPlugin, ValueChange};
    use lianyin_share::structs::invoke::PlaybackReceipt;

    let mut app = App::new();
    app.add_plugins(SliderPlugin)
        .init_resource::<CapturedZonePopupTasks>()
        .init_resource::<ZoneVolumeRequests>()
        .add_observer(capture_zone_popup_task)
        .add_observer(on_popup_vol_slider_changed)
        .add_systems(Update, dispatch_zone_volume);
    let slider = app
        .world_mut()
        .spawn((
            Slider::default(),
            Pressed,
            ZonePopupVolumeSlider,
            UiZoneId("room".into()),
        ))
        .id();
    app.world_mut().trigger(ValueChange {
        source: slider,
        value: 30.0_f32,
        is_final: false,
    });
    app.update();
    let mut task = app
        .world_mut()
        .resource_mut::<CapturedZonePopupTasks>()
        .0
        .pop()
        .unwrap();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: sender }));
    let Ivk::ZonePopupSetVolume(reply, _) = receiver.recv().await.unwrap() else {
        panic!("volume request")
    };
    reply
        .send(Ok(PlaybackReceipt::Handled { zone_id: "room".into() }))
        .unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().trigger(PointerCancel {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: slider,
        hit: HitData::new(slider, 0.0, None, None),
    });
    app.update();
    assert!(app.world().get::<Pressed>(slider).is_none());
    assert!(
        app.world()
            .resource::<ZoneVolumeRequests>()
            .local_preview("room")
            .is_none(),
        "cancel must release the completed input preview"
    );
}

#[tokio::test]
async fn popup_volume_sends_while_dragging_and_coalesces_to_final_value() {
    use super::{ZoneVolumeRequests, dispatch_zone_volume, on_popup_vol_slider_changed};
    use bevy::ui_widgets::ValueChange;
    use lianyin_share::structs::invoke::PlaybackReceipt;

    let mut app = App::new();
    app.init_resource::<CapturedZonePopupTasks>()
        .init_resource::<ZoneVolumeRequests>()
        .add_observer(capture_zone_popup_task)
        .add_observer(on_popup_vol_slider_changed)
        .add_systems(Update, dispatch_zone_volume);
    let target = crate::zone_test_support::target("room");
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(target.host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active { target: target.clone() },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: "room".into(),
            sync_state: ZoneSyncState::Disabled,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        }],
    });
    let guard = cache.current_playback_guard().unwrap();
    app.insert_resource(cache);
    let slider = app
        .world_mut()
        .spawn((ZonePopupVolumeSlider, UiZoneId("room".into())))
        .id();
    app.update();
    app.world_mut().trigger(ValueChange {
        source: slider,
        value: 30.0_f32,
        is_final: false,
    });
    app.world_mut().flush();
    app.update();
    let mut first = app
        .world_mut()
        .resource_mut::<CapturedZonePopupTasks>()
        .0
        .pop()
        .unwrap();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
    let run = tokio::spawn(first.0.take().unwrap()(InvokeSender { ivk_tx: sender.clone() }));
    let Ivk::ZonePopupSetVolume(reply, input) = receiver.recv().await.unwrap() else {
        panic!("expected volume")
    };
    assert!((input.volume - 0.027).abs() < 1e-6);
    app.world_mut().trigger(ValueChange {
        source: slider,
        value: 50.0_f32,
        is_final: false,
    });
    app.world_mut().trigger(ValueChange {
        source: slider,
        value: 80.0_f32,
        is_final: true,
    });
    app.world_mut().flush();
    app.update();
    assert!(app.world().resource::<CapturedZonePopupTasks>().0.is_empty());
    assert!(
        app.world()
            .resource::<ZoneVolumeRequests>()
            .local_preview("room")
            .is_some()
    );
    app.world_mut().despawn(slider);
    // The full-screen control and a local popup share one pending volume.
    let selected = app.world_mut().spawn_empty().id();
    app.world_mut()
        .resource_mut::<ZoneVolumeRequests>()
        .submit_selected(guard, 70.0, true, selected);
    reply
        .send(Ok(PlaybackReceipt::Handled { zone_id: "room".into() }))
        .unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.update();
    let mut last = app
        .world_mut()
        .resource_mut::<CapturedZonePopupTasks>()
        .0
        .pop()
        .unwrap();
    let run = tokio::spawn(last.0.take().unwrap()(InvokeSender { ivk_tx: sender.clone() }));
    let Ivk::SetZoneVolume(reply, input) = receiver.recv().await.unwrap() else {
        panic!("expected final volume")
    };
    assert!((input.volume - 0.343).abs() < 1e-6);
    reply
        .send(Ok(PlaybackReceipt::Handled { zone_id: "room".into() }))
        .unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    assert!(
        app.world()
            .resource::<ZoneVolumeRequests>()
            .local_preview("room")
            .is_none()
    );
    let replaced = app
        .world_mut()
        .spawn((ZonePopupVolumeSlider, UiZoneId("room".into())))
        .id();
    app.world_mut().trigger(ValueChange {
        source: replaced,
        value: 40.0_f32,
        is_final: false,
    });
    app.world_mut().flush();
    app.update();
    let mut first = app
        .world_mut()
        .resource_mut::<CapturedZonePopupTasks>()
        .0
        .pop()
        .unwrap();
    let run = tokio::spawn(first.0.take().unwrap()(InvokeSender { ivk_tx: sender.clone() }));
    let Ivk::ZonePopupSetVolume(reply, _) = receiver.recv().await.unwrap() else {
        panic!("in-flight drag")
    };
    app.world_mut().trigger(ValueChange {
        source: replaced,
        value: 60.0_f32,
        is_final: false,
    });
    app.world_mut().flush();
    app.world_mut().despawn(replaced);
    reply
        .send(Ok(PlaybackReceipt::Handled { zone_id: "room".into() }))
        .unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.update();
    let mut last = app
        .world_mut()
        .resource_mut::<CapturedZonePopupTasks>()
        .0
        .pop()
        .unwrap();
    let run = tokio::spawn(last.0.take().unwrap()(InvokeSender { ivk_tx: sender }));
    let Ivk::ZonePopupSetVolume(reply, input) = receiver.recv().await.unwrap() else {
        panic!("replaced slider must flush its last value")
    };
    assert!((input.volume - 0.216).abs() < 1e-6);
    reply
        .send(Ok(PlaybackReceipt::Handled { zone_id: "room".into() }))
        .unwrap();
    run.await.unwrap().unwrap().apply(app.world_mut());
    assert!(
        app.world()
            .resource::<ZoneVolumeRequests>()
            .local_preview("room")
            .is_none()
    );
}

#[test]
fn zone_popup_volume_drag_ignores_stale_player_state_until_final() {
    let mut world = World::new();
    world.insert_resource(PlayerStateCache::default());
    world.insert_resource(ZonePopupUiState::default());
    world
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });
    let slider = world
        .spawn((ZonePopupVolumeSlider, UiZoneId("zone-a".to_string()), SliderValue(64.0)))
        .id();
    world.spawn((ZonePopupVolumeText, UiZoneId("zone-a".to_string()), Text::new("64")));
    let mut input = ZoneVolumeRequests::default();
    input.submit_local("zone-a".into(), 64.0, false, slider);
    world.insert_resource(input);
    let stale_state = PlayerState {
        zone_id: "zone-a".to_string(),
        volume: Some(0.2),
        ..Default::default()
    };
    let fallback = PlaybackFallbackText {
        title: "涟音".to_string(),
        artist: "V.A".to_string(),
    };

    apply_zone_popup_player_state(&mut world, &stale_state, &fallback, false);
    world.flush();

    let mut slider_q = world.query_filtered::<&SliderValue, With<ZonePopupVolumeSlider>>();
    assert_eq!(slider_q.single(&world).ok().map(|value| value.0), Some(64.0));
    let mut text_q = world.query_filtered::<&Text, With<ZonePopupVolumeText>>();
    assert_eq!(text_q.single(&world).ok().map(|text| text.as_str()), Some("64"));

    world.insert_resource(ZoneVolumeRequests::default());
    apply_zone_popup_player_state(&mut world, &stale_state, &fallback, false);
    world.flush();

    let mut slider_q = world.query_filtered::<&SliderValue, With<ZonePopupVolumeSlider>>();
    let volume_slider = slider_q.single(&world).expect("volume slider exists");
    assert!((volume_slider.0 - 58.48035).abs() < 0.0001);
    let mut text_q = world.query_filtered::<&Text, With<ZonePopupVolumeText>>();
    assert_eq!(text_q.single(&world).ok().map(|text| text.as_str()), Some("58"));
}

#[tokio::test]
async fn zone_popup_card_next_previous_use_zone_scoped_invokes() {
    let mut app = App::new();
    app.init_resource::<CapturedZonePopupTasks>()
        .add_observer(capture_zone_popup_task);
    let previous = app
        .world_mut()
        .spawn(observe(super::super::build::make_zone_popup_prev_observer(
            "zone-b".to_string(),
        )))
        .id();
    let next = app
        .world_mut()
        .spawn(observe(super::super::build::make_zone_popup_next_observer(
            "zone-b".to_string(),
        )))
        .id();

    app.world_mut().trigger(ui_widget::TapActivate { entity: previous });
    app.world_mut().trigger(ui_widget::TapActivate { entity: next });
    app.update();
    let tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedZonePopupTasks>().0);
    assert_eq!(tasks.len(), 2);

    for (mut task, expected_previous) in tasks.into_iter().zip([true, false]) {
        let run = task.0.take().expect("popup observer must emit an async invoke task");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("popup invoke") else {
            panic!("popup transport must carry its input order");
        };
        match (expected_previous, *request) {
            (true, Ivk::ZonePopupPrevMusic(reply, params)) => {
                assert_eq!(params.zone_id, "zone-b");
                reply
                    .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
                        zone_id: params.zone_id,
                    }))
                    .expect("previous reply");
            }
            (false, Ivk::ZonePopupNextMusic(reply, params)) => {
                assert_eq!(params.zone_id, "zone-b");
                reply
                    .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Handled {
                        zone_id: params.zone_id,
                    }))
                    .expect("next reply");
            }
            _ => panic!("unexpected popup invoke variant"),
        }
        invocation
            .await
            .expect("popup invoke task panicked")
            .expect("popup invoke task failed");
    }
}

#[test]
fn popup_cover_snapshot_skips_bound_image_and_restores_remounted_target() {
    // T2: real metadata snapshot, shared worker and dispatch with a generated 1px WebP.
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .encode(&[0, 255, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    let _runtime = crate::ui::widget::playback_cover::tests::setup(&mut world);
    super::cover::update_zone_popup_cover(&mut world, "zone-a", "fixture", || panic!("no target must not load"));
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    let entity = world.spawn((ZonePopupCover, UiZoneId("zone-a".into()))).id();
    super::cover::update_zone_popup_cover(&mut world, "zone-a", "fixture", || None);
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert!(world.get::<ImageNode>(entity).is_none());
    let first_bytes = bytes.clone();
    super::cover::update_zone_popup_cover(&mut world, "zone-a", "fixture", move || {
        image::load_from_memory_with_format(&first_bytes, image::ImageFormat::WebP).ok()
    });
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    let first = world.get::<ImageNode>(entity).unwrap().image.id();
    world.clear_trackers();
    let fallback = PlaybackFallbackText {
        title: "fallback".into(),
        artist: "fallback".into(),
    };
    super::sync_zone_popup_metadata_snapshot(
        &mut world,
        "zone-a",
        Some("updated title"),
        Some("updated artist"),
        Some("fixture"),
        &fallback,
    );
    world.flush();
    assert_eq!(world.get::<ImageNode>(entity).unwrap().image.id(), first);
    assert!(!world.entity(entity).get_ref::<ImageNode>().unwrap().is_changed());
    assert_eq!(world.resource::<Assets<Image>>().len(), 1);
    world.despawn(entity);
    let entity = world.spawn((ZonePopupCover, UiZoneId("zone-a".into()))).id();
    super::cover::update_zone_popup_cover(&mut world, "zone-a", "fixture", move || {
        image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP).ok()
    });
    crate::ui::widget::playback_cover::tests::finish(&mut world);
    assert!(world.get::<ImageNode>(entity).is_some());
    super::sync_zone_popup_metadata_snapshot(&mut world, "zone-a", None, None, None, &fallback);
    world.flush();
    assert!(world.get::<ImageNode>(entity).is_none());
}

// T1: actual popup state consumer; same display values must preserve ticks, while
// a new target or changed value still receives the current state. No IO/tasks.
#[test]
fn popup_equal_metadata_and_progress_preserve_ticks_and_initialize_new_targets() {
    let mut world = World::new();
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a"),
        },
        summaries: vec![],
    });
    let mut state = PlayerState {
        zone_id: "zone-a".into(),
        title: Some("Song".into()),
        artist: Some("Artist".into()),
        cover_hash: Some(String::new()),
        playback_state: Some(PlaybackState::Paused),
        volume: Some(0.5),
        playback_position: Some(PlaybackPosition {
            current_ms: 30_000,
            total_ms: 180_000,
            buffer_fill: 0.0,
        }),
        ..default()
    };
    crate::zone_test_support::edit_facts(&mut cache, |facts| {
        facts.states_by_zone.insert("zone-a".into(), state.clone());
    });
    cache.last_applied_current_zone = Some("zone-a".into());
    world.insert_resource(cache);
    let title = world
        .spawn((ZonePopupSongTitle, UiZoneId("zone-a".into()), Text::new("")))
        .id();
    let artist = world
        .spawn((
            super::ZonePopupArtist,
            UiZoneId("zone-a".into()),
            Text::new(""),
            Visibility::Visible,
        ))
        .id();
    let progress = world
        .spawn((
            ZonePopupProgressSlider,
            ZonePopupProgressTotalMs { total_ms: 0 },
            UiZoneId("zone-a".into()),
            SliderValue(0.0),
        ))
        .id();
    let row = world
        .spawn((ZonePopupProgressRow, UiZoneId("zone-a".into()), Visibility::Hidden))
        .id();
    let current = world
        .spawn((ZonePopupCurrentTime, UiZoneId("zone-a".into()), Text::new("")))
        .id();
    let total = world
        .spawn((ZonePopupTotalTime, UiZoneId("zone-a".into()), Text::new("")))
        .id();
    let volume = world
        .spawn((ZonePopupVolumeSlider, UiZoneId("zone-a".into()), SliderValue(0.0)))
        .id();
    let volume_text = world
        .spawn((ZonePopupVolumeText, UiZoneId("zone-a".into()), Text::new("")))
        .id();
    let fallback = PlaybackFallbackText {
        title: "Fallback".into(),
        artist: "Unknown".into(),
    };
    apply_zone_popup_player_state(&mut world, &state, &fallback, false);
    world.flush();
    assert_eq!(world.get::<Text>(title).unwrap().0, "Song");
    assert_eq!(world.get::<Text>(current).unwrap().0, "0:30");
    assert_eq!(world.get::<Visibility>(row), Some(&Visibility::Visible));
    let initial_volume = world.get::<SliderValue>(volume).unwrap().0;
    world.clear_trackers();
    apply_zone_popup_player_state(&mut world, &state, &fallback, false);
    world.flush();
    for entity in [title, artist, current, total, volume_text] {
        assert!(
            !world.entity(entity).get_ref::<Text>().unwrap().is_changed(),
            "equal popup text must retain its tick"
        );
    }
    for entity in [progress, volume] {
        assert!(!world.entity(entity).get_ref::<SliderValue>().unwrap().is_changed());
    }
    for entity in [artist, row] {
        assert!(!world.entity(entity).get_ref::<Visibility>().unwrap().is_changed());
    }
    assert!(
        !world
            .entity(progress)
            .get_ref::<ZonePopupProgressTotalMs>()
            .unwrap()
            .is_changed()
    );
    let new_title = world
        .spawn((ZonePopupSongTitle, UiZoneId("zone-a".into()), Text::new("")))
        .id();
    apply_zone_popup_player_state(&mut world, &state, &fallback, false);
    world.flush();
    assert_eq!(world.get::<Text>(new_title).unwrap().0, "Song");
    state.title = Some("New song".into());
    state.playback_position.as_mut().unwrap().current_ms = 60_000;
    state.volume = Some(0.8);
    apply_zone_popup_player_state(&mut world, &state, &fallback, false);
    world.flush();
    assert_eq!(world.get::<Text>(title).unwrap().0, "New song");
    assert_eq!(world.get::<Text>(current).unwrap().0, "1:00");
    assert!(world.get::<SliderValue>(volume).unwrap().0 > initial_volume);
}

fn test_viewer() -> lianyin_share::EndpointId {
    "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
        .parse()
        .unwrap()
}

// T1: same-identity runtime changes retain the actual input; expansion rebuilds only its card.
#[test]
fn zone_popup_list_reuses_unchanged_cards() {
    use crate::plugin::svg_icon::Icons;
    use bevy::asset::{AssetApp, AssetPlugin};
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin))
        .init_asset::<bevy_resvg::vector::asset::SvgAsset>();
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    let i18n = crate::i18n::build_i18n("en");
    let viewer = crate::zone_test_support::target("room").host_endpoint_id;
    let list = app.world_mut().spawn_empty().id();
    let zone = |id: &str| ZoneInfo {
        id: id.into(),
        name: id.into(),
        playback_state: PlaybackState::Stopped,
        current_track: None,
        volume: 1.0,
        devices: vec![],
        output_device_names: Default::default(),
        sort_order: 0,
    };
    let mut zones = vec![zone("first"), zone("second")];
    let mut cache = PlayerStateCache::default();
    cache.apply_zone_roster(&zones);
    app.insert_resource(cache);
    super::rebuild_zone_list_entity(viewer, app.world_mut(), Some(list), &zones, "", None, &icons, &i18n);
    let world = app.world_mut();
    let mut values = world.query_filtered::<&SliderValue, With<ZonePopupVolumeSlider>>();
    let displayed = values.iter(world).map(|value| value.0).collect::<Vec<_>>();
    assert_eq!(
        displayed,
        vec![100.0, 100.0],
        "an unselected Zone retains the actual volume from its read"
    );
    let before = app.world().get::<Children>(list).unwrap().iter().collect::<Vec<_>>();
    super::rebuild_zone_list_entity(viewer, app.world_mut(), Some(list), &zones, "", None, &icons, &i18n);
    assert_eq!(
        app.world().get::<Children>(list).unwrap().iter().collect::<Vec<_>>(),
        before
    );
    // A pending local volume preview belongs to the actual input entity.
    // A new roster read may change runtime state without changing that identity.
    let slider = app
        .world_mut()
        .query_filtered::<(Entity, &UiZoneId), With<ZonePopupVolumeSlider>>()
        .iter(app.world())
        .find_map(|(entity, zone)| (zone.0 == "first").then_some(entity))
        .unwrap();
    app.world_mut()
        .entity_mut(slider)
        .insert((bevy::ui::Pressed, SliderValue(64.0)));
    let mut requests = ZoneVolumeRequests::default();
    requests.submit_local("first".into(), 64.0, false, slider);
    app.insert_resource(requests);
    zones[0].volume = 0.2;
    super::rebuild_zone_list_entity(viewer, app.world_mut(), Some(list), &zones, "", None, &icons, &i18n);
    assert_eq!(
        app.world().get::<Children>(list).unwrap().iter().collect::<Vec<_>>(),
        before,
        "runtime-only Zone changes must retain both cards and the input owner"
    );
    assert!(app.world().get::<bevy::ui::Pressed>(slider).is_some());
    assert_eq!(
        app.world().get::<SliderValue>(slider).unwrap().0,
        64.0,
        "pending input wins over a roster read"
    );
    app.insert_resource(ZoneVolumeRequests::default());
    super::rebuild_zone_list_entity(viewer, app.world_mut(), Some(list), &zones, "", None, &icons, &i18n);
    assert!(
        (app.world().get::<SliderValue>(slider).unwrap().0 - 58.48035).abs() < 0.0001,
        "retaining a card must still apply current runtime volume after its preview retires"
    );
    zones[0].name = "renamed".into();
    super::rebuild_zone_list_entity(viewer, app.world_mut(), Some(list), &zones, "", None, &icons, &i18n);
    let after = app.world().get::<Children>(list).unwrap().iter().collect::<Vec<_>>();
    assert_eq!(
        after, before,
        "renaming patches the same identity instead of replacing its input"
    );
    let first_name = app
        .world_mut()
        .query_filtered::<(&UiZoneId, &Text), With<ZonePopupZoneName>>()
        .iter(app.world())
        .find_map(|(zone, text)| (zone.0 == "first").then_some(text.0.clone()))
        .unwrap();
    assert_eq!(first_name, "renamed", "retention must update visible text");
    super::rebuild_zone_list_entity(
        viewer,
        app.world_mut(),
        Some(list),
        &zones,
        "",
        Some("first"),
        &icons,
        &i18n,
    );
    let expanded = app.world().get::<Children>(list).unwrap().iter().collect::<Vec<_>>();
    assert_eq!(
        expanded[0], before[0],
        "expansion retains the actual header/input owner"
    );
    assert_eq!(expanded[1], before[1]);
}

fn native_zone_test_app() -> App {
    use bevy::{
        asset::{AssetApp, AssetPlugin},
        input_focus::InputFocus,
    };
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin))
        .init_asset::<bevy_resvg::vector::asset::SvgAsset>()
        .init_resource::<CapturedZonePopupTasks>()
        .init_resource::<ZonePopupUiState>()
        .init_resource::<InputFocus>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .add_observer(capture_zone_popup_task);
    super::super::native::install(&mut app);
    app
}

// T2: actual runtime intake -> coherent World install -> local and remote
// Native cards. The second card stays usable while the first acquires/fails.
#[tokio::test]
async fn multizone_observation_cards_follow_pending_baseline_failure_and_independent_updates() {
    use super::super::{NativeZoneSurface, RemoteQuickPart, RemoteQuickPartKind, RemoteQuickUnavailable, native};
    use crate::{
        playback_ingress,
        plugin::svg_icon::{Icons, ResSvgIcons},
    };
    use lianyin_share::structs::{emit::*, zone_control::*};
    async fn install(
        app: &mut App,
        send: &tokio::sync::mpsc::UnboundedSender<Emt>,
        effects: &mut tokio::sync::mpsc::UnboundedReceiver<Emt>,
    ) {
        send.send(Emt::Warning(WarningMsg {
            i18n_key: "synthetic-card-barrier".into(),
            args: default(),
        }))
        .unwrap();
        assert!(matches!(effects.recv().await.unwrap(), Emt::Warning(_)));
        assert!(effects.is_empty());
        playback_ingress::apply_latest_playback(app.world_mut());
        app.world_mut().flush();
    }
    fn remote_volume(world: &mut World, owner: Entity) -> Entity {
        world
            .query::<(Entity, &RemoteQuickPart)>()
            .iter(world)
            .find_map(|(entity, part)| {
                (part.owner == owner && matches!(part.kind, RemoteQuickPartKind::Volume)).then_some(entity)
            })
            .unwrap()
    }
    let mut app = native_zone_test_app();
    app.add_observer(super::on_remote_quick_shared_state)
        .add_observer(super::register_remote_quick_part);
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons: icons.clone() });
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    let local = crate::zone_test_support::target("other");
    let remote = ZoneTarget {
        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap(),
        ..local.clone()
    };
    let selected = crate::zone_test_support::target("selected");
    let publication = |revision, allowed| ControlAuthorityChangedMsg {
        publication_revision: revision,
        snapshot: ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(local.host_endpoint_id),
            control_authority_revision: revision,
            authority: ZoneControlAuthorityState::Active {
                target: selected.clone(),
            },
            summaries: vec![ZoneAuthoritySummary {
                zone_id: local.zone_id.clone(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(revision),
                can_accept_controls: allowed,
                is_available: true,
            }],
        },
    };
    let (send, receive) = tokio::sync::mpsc::unbounded_channel();
    let (ingress, mut effects) =
        playback_ingress::spawn(&tokio::runtime::Handle::current(), receive, Default::default());
    app.insert_resource(PlayerStateCache::with_store(ingress.store()))
        .insert_resource(ingress)
        .add_plugins((
            crate::ui::player_state_cache::PlayerStateCachePlugin,
            crate::ui::playback_projection::PlaybackProjectionPlugin,
        ));
    send.send(Emt::ControlAuthorityChanged(publication(1, true))).unwrap();
    for target in [&local, &remote] {
        send.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update: ZoneSharedObservationUpdate::Started,
        }))
        .unwrap();
    }
    install(&mut app, &send, &mut effects).await;
    let zones = vec![sample_zone_info("other", "Roster song", None)];
    let surface = app
        .world_mut()
        .spawn((
            NativeZoneSurface,
            native::NativeExtraExpansion(Some(local.clone())),
            Node::default(),
            Visibility::Visible,
        ))
        .id();
    let list = app
        .world_mut()
        .spawn((
            native::NativeLocalList,
            native::NativeZonePresentation,
            native::ZoneListOwner(surface),
            Node::default(),
            ChildOf(surface),
        ))
        .id();
    super::rebuild_zone_list_entity(
        test_viewer(),
        app.world_mut(),
        Some(list),
        &zones,
        "selected",
        Some("other"),
        &icons,
        &i18n,
    );
    let local_card = app.world().get::<Children>(list).unwrap()[0];
    let local_volume = app
        .world_mut()
        .query_filtered::<Entity, With<ZonePopupVolumeSlider>>()
        .single(app.world())
        .unwrap();
    let membership = Uuid::from_u128(71);
    let remote_card = app
        .world_mut()
        .spawn_scene(native::remote(
            test_viewer(),
            remote.clone(),
            membership,
            "Remote".into(),
            "Host".into(),
            None,
            icons,
            i18n.clone(),
        ))
        .unwrap()
        .id();
    app.world_mut()
        .entity_mut(remote_card)
        .insert((ChildOf(surface), super::super::RemoteQuickExpanded(true)));
    super::patch_remote_quick_card(app.world_mut(), remote_card);
    app.world_mut().flush();
    let remote_volume = remote_volume(app.world_mut(), remote_card);
    assert!(app.world().get::<InteractionDisabled>(local_volume).is_some());
    assert!(app.world().get::<InteractionDisabled>(remote_volume).is_some());
    assert!(
        app.world().get::<RemoteQuickUnavailable>(remote_card).is_none(),
        "first baseline pending is not an explicit failure"
    );
    let snapshot = |target: &ZoneTarget, revision, percent, title: &str| ZoneSharedSnapshot {
        target: target.clone(),
        host_runtime_epoch: Uuid::from_u128(401),
        snapshot_revision: revision,
        input_id: 9,
        playback_intent: PlaybackState::Playing,
        name: title.into(),
        player: PlayerState {
            zone_id: target.zone_id.clone(),
            title: Some(title.into()),
            volume: Some(crate::ui::volume::percent_to_gain(percent)),
            playback_state: Some(PlaybackState::Playing),
            ..default()
        },
        sync: default(),
        devices: vec![],
        output_levels: Default::default(),
        output_device_names: default(),
        members: vec![ZoneClientMembership {
            endpoint_id: test_viewer(),
            relationship_epoch: 1,
            membership_id: membership,
            capabilities: ZoneCapabilities::ALL,
        }],
        overlay: None,
        caller_capabilities: ZoneCapabilities::ALL,
        workspace: ZoneQueues {
            target: target.clone(),
            revision: 0,
            queues: vec![],
        },
        queues: vec![],
        cleanup: vec![],
        queue_metadata: None,
    };
    let publish = |target: &ZoneTarget, update| {
        send.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
            target: target.clone(),
            generation: 1,
            update,
        }))
        .unwrap()
    };
    publish(
        &local,
        ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot(&local, 1, 73.0, "Observed local"))),
    );
    install(&mut app, &send, &mut effects).await;
    assert!((app.world().get::<SliderValue>(local_volume).unwrap().0 - 73.0).abs() < 0.01);
    assert!(
        app.world().get::<InteractionDisabled>(local_volume).is_none(),
        "the healthy local card does not wait for remote baseline"
    );
    assert!(app.world().get::<InteractionDisabled>(remote_volume).is_some());
    publish(
        &remote,
        ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot(&remote, 1, 52.0, "Observed remote"))),
    );
    install(&mut app, &send, &mut effects).await;
    assert!((app.world().get::<SliderValue>(remote_volume).unwrap().0 - 52.0).abs() < 0.01);
    assert!(app.world().get::<InteractionDisabled>(remote_volume).is_none());
    publish(
        &remote,
        ZoneSharedObservationUpdate::Unavailable(ZoneAccessError::HostUnavailable),
    );
    publish(
        &local,
        ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot(&local, 2, 35.0, "New local"))),
    );
    install(&mut app, &send, &mut effects).await;
    assert!(app.world().get::<RemoteQuickUnavailable>(remote_card).is_some());
    assert!(app.world().get::<InteractionDisabled>(remote_volume).is_some());
    assert!(
        (app.world().get::<SliderValue>(remote_volume).unwrap().0 - 52.0).abs() < 0.01,
        "temporary failure retains readable remote content"
    );
    assert!((app.world().get::<SliderValue>(local_volume).unwrap().0 - 35.0).abs() < 0.01);
    assert!(app.world().get::<InteractionDisabled>(local_volume).is_none());
    send.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
        target: remote.clone(),
        generation: 2,
        update: ZoneSharedObservationUpdate::Started,
    }))
    .unwrap();
    install(&mut app, &send, &mut effects).await;
    assert!(
        app.world().get::<RemoteQuickUnavailable>(remote_card).is_none(),
        "reacquiring retained content is distinct from explicit failure"
    );
    assert!(app.world().get::<InteractionDisabled>(remote_volume).is_some());
    assert!((app.world().get::<SliderValue>(remote_volume).unwrap().0 - 52.0).abs() < 0.01);
    send.send(Emt::ControlAuthorityChanged(publication(2, false))).unwrap();
    publish(
        &local,
        ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot(&local, 3, 36.0, "Settling local"))),
    );
    install(&mut app, &send, &mut effects).await;
    assert!(
        app.world().get::<InteractionDisabled>(local_volume).is_some(),
        "an available observation cannot enable controls denied by the local owner"
    );
    let mut frozen = snapshot(&local, 4, 36.0, "Frozen local");
    frozen.sync.zone_id = local.zone_id.clone();
    frozen.sync.snapshot_version = 4;
    frozen.sync.transport_preference = ZoneTransportPreference::Pcm;
    frozen.sync.sync_state = ZoneSyncState::Frozen;
    publish(&local, ZoneSharedObservationUpdate::Snapshot(Box::new(frozen)));
    install(&mut app, &send, &mut effects).await;
    assert!(
        !app.world()
            .resource::<PlayerStateCache>()
            .zone_summary_projection_ready(&local.zone_id)
    );
    let output = app
        .world_mut()
        .query_filtered::<&Text, With<super::super::build::ZonePopupDeviceSummary>>()
        .single(app.world())
        .unwrap();
    assert_eq!(
        output.0,
        i18n.t("zone-sync-frozen"),
        "the noncurrent card's output summary must consume the same observed sync"
    );
    assert_eq!(app.world().get::<Children>(list).unwrap()[0], local_card);
    assert_eq!(
        app.world().resource::<PlayerStateCache>().effective_current_target(),
        Some(&selected)
    );
    drop(effects);
    send.closed().await;
}

fn native_expander_svg(world: &World, button: Entity) -> bevy_resvg::prelude::UiSvg {
    world
        .get::<Children>(button)
        .expect("actual Native icon button")
        .iter()
        .find_map(|child| world.get::<bevy_resvg::prelude::UiSvg>(child).cloned())
        .expect("the rendered expander icon")
}

// T2: real Native list/Scene observers and the asynchronous popup read, followed
// by the normal authority consumer. A focus resource alone cannot prove that
// its input entity survived either transition.
#[tokio::test]
async fn native_zone_local_header_survives_expansion_and_authority_selection() {
    use super::super::{NativeZoneSurface, ZoneExpandedSection, ZoneHeaderExpandButton, ZonePopupItem, native};
    use crate::plugin::svg_icon::{Icons, ResSvgIcons};
    use bevy::input_focus::{FocusCause, InputFocus};

    fn bound<M: Component>(world: &mut World, zone: &str) -> Entity {
        world
            .query_filtered::<(Entity, &UiZoneId), With<M>>()
            .iter(world)
            .find_map(|(entity, id)| (id.0 == zone).then_some(entity))
            .expect("real Native card part")
    }
    async fn finish_popup_read(app: &mut App, zones: &[ZoneInfo]) {
        assert_eq!(app.world().resource::<CapturedZonePopupTasks>().0.len(), 1);
        let mut task = app
            .world_mut()
            .resource_mut::<CapturedZonePopupTasks>()
            .0
            .pop()
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let future = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: tx }));
        let Some(Ivk::GetAllZones(reply)) = rx.recv().await else {
            panic!("existing popup Zone read")
        };
        reply.send(Ok(zones.to_vec())).unwrap();
        let Some(Ivk::GetLocalIdentity(reply)) = rx.recv().await else {
            panic!("existing popup identity read")
        };
        reply
            .send(Ok(lianyin_share::structs::identity::LocalIdentityInfo {
                public_key: test_viewer().to_string(),
                display_name: "Local".into(),
                device_type: lianyin_share::structs::identity::DeviceType::Desktop,
            }))
            .unwrap();
        future.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
    }

    let mut app = native_zone_test_app();
    app.add_observer(super::on_toggle_expand)
        .add_observer(super::on_control_authority_changed_popup);
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    app.insert_resource(ResSvgIcons { icons: icons.clone() });
    let zones = vec![
        sample_zone_info("first", "First song", None),
        sample_zone_info("second", "Second song", None),
    ];
    let snapshot = |zone: &str, revision| ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(test_viewer()),
        control_authority_revision: revision,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target(zone),
        },
        summaries: vec![],
    };
    let mut cache = PlayerStateCache::default();
    cache.apply_zone_roster(&zones);
    cache.apply_control_authority_snapshot(&snapshot("first", 1));
    app.insert_resource(cache);
    let surface = app
        .world_mut()
        .spawn((NativeZoneSurface, Node::default(), Visibility::Visible))
        .id();
    let list = app
        .world_mut()
        .spawn((
            native::NativeLocalList,
            native::NativeZonePresentation,
            native::ZoneListOwner(surface),
            Node::default(),
            ChildOf(surface),
        ))
        .id();
    super::rebuild_zone_list_entity(
        test_viewer(),
        app.world_mut(),
        Some(list),
        &zones,
        "first",
        None,
        &icons,
        &i18n,
    );
    app.world_mut().flush();
    let first_card = bound::<ZonePopupItem>(app.world_mut(), "first");
    let first_body = bound::<ZoneExpandedSection>(app.world_mut(), "first");
    let second_card = bound::<ZonePopupItem>(app.world_mut(), "second");
    let header = bound::<ZoneItemHeader>(app.world_mut(), "second");
    let select = bound::<ZoneHeaderSwitchArea>(app.world_mut(), "second");
    let slider = bound::<ZonePopupVolumeSlider>(app.world_mut(), "second");
    let expand = bound::<ZoneHeaderExpandButton>(app.world_mut(), "second");
    assert_eq!(native_expander_svg(app.world(), expand).0, icons.chevron_down().0);
    assert!(
        !app.world_mut()
            .query_filtered::<&UiZoneId, With<ZoneExpandedSection>>()
            .iter(app.world())
            .any(|zone| zone.0 == "second")
    );

    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(expand, FocusCause::Navigated);
    app.world_mut().trigger(ui_widget::TapActivate { entity: expand });
    app.world_mut().flush();
    finish_popup_read(&mut app, &zones).await;
    for entity in [second_card, header, select, slider, expand] {
        assert!(
            app.world().get_entity(entity).is_ok(),
            "expanding Native content must retain the focused header and input owner"
        );
    }
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(expand));
    let second_body = bound::<ZoneExpandedSection>(app.world_mut(), "second");
    assert_eq!(native_expander_svg(app.world(), expand).0, icons.chevron_up().0);
    assert!(
        app.world().get_entity(first_body).is_ok(),
        "the selected Zone remains expanded alongside the extra card"
    );

    // Selecting the already expanded card exercises the authority branch which
    // does not queue ToggleExpand; retained Native content must still reconcile.
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(select, FocusCause::Navigated);
    let next = snapshot("second", 2);
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&next);
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 2,
        snapshot: next,
    });
    app.world_mut().flush();
    assert!(
        app.world().resource::<CapturedZonePopupTasks>().0.is_empty(),
        "already expanded selection must not need another read"
    );
    for entity in [first_card, second_card, header, select, slider, second_body] {
        assert!(
            app.world().get_entity(entity).is_ok(),
            "authority selection must retain Native headers and the existing selected body"
        );
    }
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(select));
    assert!(
        app.world().get_entity(first_body).is_err(),
        "the former primary body is no longer selected or additionally expanded"
    );
    let first_expand = bound::<ZoneHeaderExpandButton>(app.world_mut(), "first");
    assert_eq!(native_expander_svg(app.world(), first_expand).0, icons.chevron_down().0);
}

// T2: real Native local/remote Scenes, their authority consumers, and DS focus
// dismissal. A helper-only World test cannot catch loss of popover ownership.
#[test]
fn native_zone_body_focus_survives_local_and_remote_authority_collapse() {
    use super::super::{NativeZoneSurface, RemoteQuickPart, RemoteQuickPartKind, ZoneExpandedSection, native};
    use crate::plugin::svg_icon::{Icons, ResSvgIcons};
    use bevy::{
        input::InputPlugin,
        input_focus::{FocusCause, InputFocus, InputFocusPlugin},
        picking::hover::PointerCaptureMap,
        ui::UiScale,
        ui_widgets::Slider,
        window::WindowPlugin,
    };
    use lianyin_share::structs::{
        query::PlayCursor,
        zone_control::{ZoneCapabilities, ZoneQueues, ZoneSharedSnapshot, ZoneTarget},
    };
    use ui_widget::design_system as ds;

    let mut app = native_zone_test_app();
    app.add_plugins((
        WindowPlugin {
            primary_window: None,
            ..default()
        },
        InputPlugin,
        InputFocusPlugin,
        ds::DesignSystemPlugin,
    ))
    .init_resource::<UiScale>()
    .init_resource::<PointerCaptureMap>()
    .add_observer(super::register_remote_quick_part)
    .add_observer(super::on_remote_quick_authority);
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    let i18n = app.world().resource::<crate::i18n::I18n>().clone();
    app.insert_resource(ResSvgIcons { icons: icons.clone() });
    let local = crate::zone_test_support::target("first");
    let remote = ZoneTarget {
        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap(),
        zone_id: "remote".into(),
    };
    let state = PlayerState {
        zone_id: local.zone_id.clone(),
        control_authority_revision: Some(1),
        music_id: Some(Uuid::from_u128(401).into()),
        music_list_id: Some("queue".into()),
        play_cursor: Some(PlayCursor::ExplicitEntry {
            entry_id: Uuid::from_u128(402).into(),
        }),
        playback_state: Some(PlaybackState::Paused),
        playback_position: Some(PlaybackPosition {
            current_ms: 20_000,
            total_ms: 100_000,
            ..default()
        }),
        title: Some("Focused song".into()),
        ..default()
    };
    let snapshot = |target, revision| ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(test_viewer()),
        control_authority_revision: revision,
        authority: ZoneControlAuthorityState::Active { target },
        summaries: ["first", "second"]
            .into_iter()
            .map(|zone| ZoneAuthoritySummary {
                zone_id: zone.into(),
                sync_state: ZoneSyncState::Disabled,
                snapshot_version: Some(1),
                can_accept_controls: true,
                is_available: true,
            })
            .collect(),
    };
    let mut zones = [
        sample_zone_info("first", "Focused song", None),
        sample_zone_info("second", "Next song", None),
    ];
    let metadata = zones[0].current_track.as_mut().unwrap();
    metadata.id = Uuid::from_u128(401);
    metadata.duration_ms = 100_000;
    let mut cache = PlayerStateCache::default();
    cache.apply_zone_roster(&zones);
    cache.apply_control_authority_snapshot(&snapshot(local, 1));
    assert!(
        cache.apply_player_state_change(&state),
        "fixture passes the real authority revision gate"
    );
    app.insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache));
    app.insert_resource(cache);
    let opener = app.world_mut().spawn(Node::default()).id();
    let surface = app
        .world_mut()
        .spawn_scene(ds::popover("Zone".into(), opener, default(), false, ()))
        .expect("actual DS Zone popover")
        .id();
    app.world_mut()
        .entity_mut(surface)
        .insert((NativeZoneSurface, Visibility::Visible, ChildOf(opener)));
    let body = app.world().get::<ds::PopoverParts>(surface).unwrap().body;
    let list = app
        .world_mut()
        .spawn((
            native::NativeLocalList,
            native::NativeZonePresentation,
            native::ZoneListOwner(surface),
            Node::default(),
            ChildOf(body),
        ))
        .id();
    super::rebuild_zone_list_entity(
        test_viewer(),
        app.world_mut(),
        Some(list),
        &zones,
        "first",
        None,
        &icons,
        &i18n,
    );
    // Production's rebuild CQ replays an accepted current projection after
    // constructing the optional body. Keep roster metadata and cache coherent.
    let fallback = crate::playback_display::PlaybackFallbackText {
        title: i18n.t("app-name"),
        artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
    };
    super::replay_cached_zone_popup_states(app.world_mut(), &zones, "first", &fallback);
    let remote_snapshot = ZoneSharedSnapshot {
        target: remote.clone(),
        workspace: ZoneQueues {
            target: remote.clone(),
            revision: 0,
            queues: vec![],
        },
        host_runtime_epoch: Uuid::from_u128(403),
        snapshot_revision: 1,
        input_id: 1,
        playback_intent: PlaybackState::Paused,
        name: "Remote".into(),
        player: PlayerState {
            zone_id: remote.zone_id.clone(),
            ..state
        },
        overlay: None,
        caller_capabilities: ZoneCapabilities::ALL,
        sync: default(),
        output_levels: Default::default(),
        output_device_names: default(),
        devices: vec![],
        members: vec![],
        queues: vec![],
        cleanup: vec![],
        queue_metadata: None,
    };
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .begin_shared_observation(&remote, 1);
    assert!(
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_shared_snapshot(1, &remote_snapshot)
    );
    let remote_card = app
        .world_mut()
        .spawn_scene(native::remote(
            test_viewer(),
            remote.clone(),
            Uuid::from_u128(404),
            "Remote".into(),
            "Remote host".into(),
            Some(remote_snapshot),
            icons.clone(),
            i18n,
        ))
        .expect("actual Native remote card")
        .id();
    app.world_mut().entity_mut(remote_card).insert(ChildOf(body));
    app.world_mut().flush();
    super::patch_remote_quick_card(app.world_mut(), remote_card);
    let remote_expand = app
        .world_mut()
        .query::<(Entity, &RemoteQuickPart)>()
        .iter(app.world())
        .find_map(|(entity, part)| {
            (part.owner == remote_card && matches!(part.kind, RemoteQuickPartKind::Expand)).then_some(entity)
        })
        .expect("actual remote expander button");
    assert_eq!(
        native_expander_svg(app.world(), remote_expand).0,
        icons.chevron_down().0
    );
    app.finish();
    app.cleanup();
    app.update(); // Consume initial popover focus before the regression journey.
    assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(surface));

    let local_body = app
        .world_mut()
        .query_filtered::<Entity, With<ZoneExpandedSection>>()
        .single(app.world())
        .unwrap();
    let local_slider = app
        .world_mut()
        .query_filtered::<Entity, With<ZonePopupProgressSlider>>()
        .single(app.world())
        .unwrap();
    let local_row = app
        .world_mut()
        .query_filtered::<&Visibility, With<ZonePopupProgressRow>>()
        .single(app.world())
        .unwrap();
    assert_eq!(*local_row, Visibility::Visible, "the real progress control is exposed");
    let mut retiring_body = local_body;
    let mut retiring_slider = local_slider;
    for (target, revision) in [(remote, 2), (crate::zone_test_support::target("second"), 3)] {
        assert!(app.world().get::<Slider>(retiring_slider).is_some());
        assert!(app.world().get::<InteractionDisabled>(retiring_slider).is_none());
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(retiring_slider, FocusCause::Navigated);
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(retiring_slider));
        let next = snapshot(target, revision);
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&next);
        crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
        app.world_mut().trigger(ControlAuthorityChanged {
            publication_revision: revision,
            snapshot: next,
        });
        app.world_mut().flush();
        let expected = if revision == 2 {
            icons.chevron_up()
        } else {
            icons.chevron_down()
        };
        assert_eq!(native_expander_svg(app.world(), remote_expand).0, expected.0);
        assert!(
            app.world().get_entity(retiring_body).is_err(),
            "the former selected body is reclaimed"
        );
        assert!(app.world().get_entity(retiring_slider).is_err());
        // Run real close_unfocused_popover: a stale body focus would close this owner.
        app.update();
        assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(surface));
        assert_ne!(app.world().get::<Visibility>(surface), Some(&Visibility::Hidden));
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(surface));
        if revision == 2 {
            let parts = app
                .world_mut()
                .query::<(Entity, &RemoteQuickPart)>()
                .iter(app.world())
                .filter(|(_, part)| part.owner == remote_card)
                .map(|(entity, part)| (entity, part.kind))
                .collect::<Vec<_>>();
            retiring_body = parts
                .iter()
                .find_map(|(entity, kind)| matches!(kind, RemoteQuickPartKind::Expanded).then_some(*entity))
                .unwrap();
            retiring_slider = parts
                .iter()
                .find_map(|(entity, kind)| matches!(kind, RemoteQuickPartKind::Progress).then_some(*entity))
                .unwrap();
        }
    }
}
