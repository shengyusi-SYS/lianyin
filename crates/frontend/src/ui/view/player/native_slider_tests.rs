//! T2: native pointer observers -> shared slider -> real player consumers.
//! Direct final-value events would miss both pointer-termination regressions.
use super::super::{self as player, *};
use super::{Field, adjust};
use bevy::{
    asset::AssetPlugin,
    camera::NormalizedRenderTarget,
    input::InputPlugin,
    input_focus::InputFocusPlugin,
    picking::{
        backend::HitData,
        events::{Pointer, PointerDrag, PointerDragEnd, PointerDragStart, PointerPress, PointerRelease},
        hover::PointerCaptureMap,
        pointer::{Location, PointerButton, PointerId},
    },
    ui::{ComputedUiRenderTargetInfo, InteractionDisabled, UiGlobalTransform, UiScale},
    ui_widgets::{SliderDragState, SliderPlugin},
    window::WindowPlugin,
};
use lianyin_share::structs::{
    player_state::{
        PlayerState, ZoneAuthoritySummary, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneSyncState,
    },
    query::PlayCursor,
    settings::PlayerPreferences,
};
use player::tests::{CapturedPlayerPageTasks, capture_player_page_task};
use ui_widget::design_system::{self as ds, SliderOptions};

#[derive(Resource, Default)]
struct FinalValues(Vec<f32>);

// T2: the public slider scene and actual Bevy layout with a fractional thumb size.
// Synthetic ComputedNode values cannot expose position-dependent size rounding.
#[test]
fn native_and_legacy_slider_thumbs_keep_physical_size_while_advancing() {
    for legacy in [false, true] {
        let mut app = crate::router_setup::test_support::normal_ui_layout_app_with_native_widgets();
        let slider = if legacy {
            app.world_mut()
                .spawn(ui_widget::slider(
                    ui_widget::SliderProps {
                        max: 100.0,
                        ..default()
                    },
                    (),
                ))
                .id()
        } else {
            app.world_mut().spawn_scene(ds::slider(0.0, 0.0, 100.0)).unwrap().id()
        };
        app.world_mut().entity_mut(slider).insert(Node {
            width: px(160.0),
            height: px(30.0),
            ..default()
        });
        let thumb = app.world().get::<Children>(slider).unwrap().iter().last().unwrap();
        app.world_mut().entity_mut(thumb).insert(Node {
            position_type: PositionType::Absolute,
            width: px(10.5),
            height: px(10.5),
            ..default()
        });
        app.finish();
        app.cleanup();
        app.update();
        app.update();
        let mut widths = Vec::new();
        let mut centers = Vec::new();
        for value in 0..=80 {
            app.world_mut()
                .entity_mut(slider)
                .insert(SliderValue(value as f32 * 0.25));
            app.update();
            app.update();
            widths.push(app.world().get::<ComputedNode>(thumb).unwrap().size().x);
            centers.push(app.world().get::<UiGlobalTransform>(thumb).unwrap().translation.x);
        }
        let min = widths.iter().copied().fold(f32::INFINITY, f32::min);
        let max = widths.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(
            min > 0.0,
            "fixture must lay out a visible physical thumb, measured {min}..{max}"
        );
        assert!(
            max - min < 0.001,
            "legacy={legacy}: advancing changed physical thumb width: {min}..{max}"
        );
        assert!(
            centers.last().unwrap() - centers.first().unwrap() > 20.0,
            "progress must still move the thumb"
        );
    }
}

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        WindowPlugin {
            primary_window: None,
            ..default()
        },
        AssetPlugin::default(),
        bevy::scene::ScenePlugin,
        InputPlugin,
        InputFocusPlugin,
        SliderPlugin,
        ds::DesignSystemPlugin,
        ui_widget::CollapsiblePlugin,
    ))
    .init_resource::<UiScale>()
    .init_resource::<PointerCaptureMap>()
    .init_resource::<PlaybackDisplayClock>()
    .init_resource::<PlayerPageCoverCache>()
    .init_resource::<PlayerPageCoverState>()
    .init_resource::<CapturedPlayerPageTasks>()
    .init_resource::<FinalValues>()
    .insert_resource(preferences::Preferences::new(PlayerPreferences::default()))
    .add_observer(capture_player_page_task)
    .add_observer(chrome::on_progress_commit)
    .add_observer(chrome::on_progress_interaction_end)
    .add_observer(on_player_page_progress_drag_start)
    .add_observer(on_player_page_progress_drag_end)
    .add_observer(on_player_page_progress_slider_changed)
    .add_observer(adjust)
    .add_observer(|event: On<ValueChange<f32>>, mut values: ResMut<FinalValues>| {
        if event.is_final {
            values.0.push(event.value);
        }
    });
    let target = crate::zone_test_support::target("slider-zone");
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(target.host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active { target },
        summaries: vec![ZoneAuthoritySummary {
            zone_id: "slider-zone".into(),
            sync_state: ZoneSyncState::Disabled,
            snapshot_version: Some(1),
            can_accept_controls: true,
            is_available: true,
        }],
    });
    crate::zone_test_support::edit_facts(&mut cache, |facts| {
        facts.states_by_zone.insert(
            "slider-zone".into(),
            PlayerState {
                zone_id: "slider-zone".into(),
                music_id: Some(uuid::Uuid::from_u128(1).into()),
                music_list_id: Some("slider-queue".into()),
                play_cursor: Some(PlayCursor::ExplicitEntry {
                    entry_id: uuid::Uuid::from_u128(2).into(),
                }),
                playback_input_id: Some(1),
                playback_state: Some(PlaybackState::Paused),
                playback_position: Some(PlaybackPosition {
                    current_ms: 20_000,
                    total_ms: 100_000,
                    buffer_fill: 0.0,
                }),
                ..default()
            },
        );
    });
    assert!(
        PlaybackSeekGesture::capture(&cache, 100_000).is_some(),
        "fixture has a writable entry"
    );
    app.insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache))
        .insert_resource(cache);
    app.world_mut().spawn(PlayerPageRoot);
    app.finish();
    app.cleanup();
    app.update();
    app
}

fn slider(app: &mut App, progress: bool) -> Entity {
    let entity = app
        .world_mut()
        .spawn_scene(ds::slider_with_options(
            20.0,
            0.0,
            100.0,
            SliderOptions {
                label: "Slider regression".into(),
                step: 1.0,
                precision: 0,
            },
        ))
        .expect("public slider scene")
        .id();
    // Synthetic layout replaces the renderer only. Native slider math and events run unchanged.
    app.world_mut().entity_mut(entity).insert((
        ComputedNode {
            size: Vec2::new(100.0, 20.0),
            inverse_scale_factor: 1.0,
            ..default()
        },
        UiGlobalTransform::default(),
        ComputedUiRenderTargetInfo::default(),
    ));
    if progress {
        app.world_mut()
            .entity_mut(entity)
            .insert((PlayerPageProgress, PlayerPageProgressTotalMs { total_ms: 100_000 }));
    } else {
        app.world_mut()
            .entity_mut(entity)
            .insert((Field::Scale, super::fields::Preview::default()));
    }
    entity
}

fn pointer(x: f32) -> Pointer {
    Pointer::new(
        PointerId::Mouse,
        Location {
            target: NormalizedRenderTarget::None { width: 100, height: 20 },
            position: Vec2::new(x, 0.0),
        },
    )
}

fn hit(entity: Entity) -> HitData {
    HitData {
        camera: entity,
        depth: 0.0,
        position: None,
        normal: None,
        extra: None,
    }
}

fn press(app: &mut App, entity: Entity, x: f32) {
    app.world_mut().trigger(PointerPress {
        entity,
        pointer: pointer(x),
        button: PointerButton::Primary,
        hit: hit(entity),
        count: 1,
    });
    app.world_mut().flush();
}

fn release(app: &mut App, entity: Entity, x: f32) {
    app.world_mut().trigger(PointerRelease {
        entity,
        pointer: pointer(x),
        button: PointerButton::Primary,
        hit: hit(entity),
    });
    app.world_mut().flush();
}

#[test]
fn player_native_slider_track_click_commits_seek_and_preferences_once() {
    for progress in [true, false] {
        let mut app = app();
        let entity = slider(&mut app, progress);
        // Center-origin layout: x=25 is 75% of the 100px track. There is no movement.
        press(&mut app, entity, 25.0);
        assert_eq!(app.world().get::<SliderValue>(entity).unwrap().0, 75.0);
        assert!(
            app.world().resource::<CapturedPlayerPageTasks>().0.is_empty(),
            "press only previews"
        );
        release(&mut app, entity, 25.0);
        app.update();
        assert_eq!(
            app.world().resource::<FinalValues>().0,
            vec![75.0],
            "one final event on release, progress={progress}"
        );
        assert_eq!(
            app.world().resource::<CapturedPlayerPageTasks>().0.len(),
            1,
            "production consumer submits once, progress={progress}"
        );
        if progress {
            assert_eq!(
                app.world()
                    .resource::<PlaybackDisplayClock>()
                    .cached_effective_position()
                    .unwrap()
                    .current_ms,
                75_000
            );
        } else {
            assert_eq!(
                app.world()
                    .resource::<preferences::Preferences>()
                    .value
                    .effects
                    .resolution_percent,
                75
            );
        }
        app.update();
        assert_eq!(
            app.world().resource::<CapturedPlayerPageTasks>().0.len(),
            1,
            "later frames do not recommit"
        );
    }

    let mut app = app();
    let entity = slider(&mut app, true);
    press(&mut app, entity, 25.0);
    crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.get_mut("slider-zone").unwrap().play_cursor = Some(PlayCursor::ExplicitEntry {
            entry_id: uuid::Uuid::from_u128(3).into(),
        });
    });
    release(&mut app, entity, 25.0);
    app.update();
    assert!(
        app.world().resource::<CapturedPlayerPageTasks>().0.is_empty(),
        "release must retain the entry captured by the first preview"
    );
    assert!(app.world().get::<PlaybackSeekGesture>(entity).is_none());
}

#[test]
fn shell_glass_panels_keep_optics_separate_and_share_blur() {
    let mut app = app();
    let i18n = crate::i18n::build_i18n("zh-CN");
    app.init_asset::<bevy_resvg::vector::asset::SvgAsset>()
        .insert_resource(i18n.clone())
        .add_observer(super::disclosure_changed)
        .add_observer(super::fields::disclosure_changed)
        .add_observer(super::reset)
        .add_systems(Update, super::sync);
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons: icons.clone() });

    super::mount_shell_glass(
        &mut app
            .world_mut()
            .spawn((Node::default(), super::ParameterGroup::default())),
        crate::ui::layout::ShellGlassPane::Playback,
        &icons,
        &i18n,
    );
    app.update();
    let activate = |app: &mut App, expected: &str| {
        let entity = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == expected).then_some(entity))
            .unwrap();
        app.world_mut().trigger(bevy::ui_widgets::Activate { entity });
        app.world_mut().flush();
        app.update();
    };
    activate(&mut app, "shell-playback-glass-disclosure-toggle");
    activate(&mut app, "player-parameter-opacity-disclosure-toggle");
    let slider = app
        .world_mut()
        .query::<(Entity, &Field)>()
        .iter(app.world())
        .find_map(|(entity, field)| matches!(field, Field::Glass(..)).then_some(entity))
        .unwrap();

    let previous = app.world().resource::<preferences::Preferences>();
    let navigation = previous.shell_glass.navigation;
    let fullscreen = previous.value.glass;
    let playback = previous.shell_glass.playback;
    app.world_mut().trigger(ValueChange {
        source: slider,
        value: 0.8f32,
        is_final: true,
    });
    app.world_mut().flush();
    let changed = app.world().resource::<preferences::Preferences>();
    assert_eq!(changed.shell_glass.playback.opacity, 0.8);
    assert_eq!(changed.shell_glass.navigation, navigation);
    assert_eq!(changed.value.glass, fullscreen);

    let reset = app
        .world_mut()
        .query::<(Entity, &super::Reset)>()
        .single(app.world())
        .unwrap()
        .0;
    app.world_mut().trigger(ui_widget::TapActivate { entity: reset });
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<preferences::Preferences>().shell_glass.playback,
        playback
    );

    activate(&mut app, "player-parameter-shared-blur-disclosure-toggle");
    let playback_blur = app
        .world_mut()
        .query::<(Entity, &Field)>()
        .iter(app.world())
        .find_map(|(entity, field)| matches!(field, Field::ShellBlur).then_some(entity))
        .unwrap();
    super::mount_shell_glass(
        &mut app
            .world_mut()
            .spawn((Node::default(), super::ParameterGroup::default())),
        crate::ui::layout::ShellGlassPane::Navigation,
        &icons,
        &i18n,
    );
    app.update();
    activate(&mut app, "shell-navigation-glass-disclosure-toggle");
    app.world_mut().trigger(ValueChange {
        source: playback_blur,
        value: 24.0f32,
        is_final: true,
    });
    app.world_mut().flush();
    app.update();
    let values = app
        .world_mut()
        .query::<(&super::ValueLabel, &Text)>()
        .iter(app.world())
        .filter_map(|(label, text)| matches!(label.0, Field::ShellBlur).then_some(text.0.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(values, ["24", "24"]);
    assert_eq!(
        app.world().resource::<preferences::Preferences>().value.glass,
        fullscreen
    );
    app.world_mut().trigger(ui_widget::TapActivate { entity: reset });
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<preferences::Preferences>().shell_glass.blur,
        12.0
    );
}

#[test]
fn player_control_panel_exposes_page_scale_and_lazy_glass_disclosure() {
    // T2: actual panel Scene, Native disclosure and pointer -> preferences.
    // No renderer, backend, external resources or real frame waiting.
    let mut app = app();
    app.init_asset::<bevy_resvg::vector::asset::SvgAsset>()
        .insert_resource(crate::i18n::build_i18n("zh-CN"))
        .add_observer(super::disclosure_changed)
        .add_observer(super::fields::disclosure_changed)
        .add_systems(Update, super::sync);
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons });
    let opener = app.world_mut().spawn(Node::default()).id();
    app.world_mut().spawn((super::AppearanceAnchor, Node::default()));
    super::open(
        app.world_mut(),
        chrome::PanelRequested {
            opener,
            action: chrome::Action::Appearance,
        },
        false,
    );
    app.update();
    let named = |app: &mut App, expected: &str| {
        app.world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == expected).then_some(entity))
    };
    let effects = named(&mut app, "player-effects-disclosure-toggle").unwrap();
    assert!(named(&mut app, "player-parameter-resolution").is_none());
    app.world_mut().trigger(bevy::ui_widgets::Activate { entity: effects });
    app.world_mut().flush();
    app.update();
    assert!(named(&mut app, "player-parameter-resolution-disclosure-toggle").is_some());
    assert!(named(&mut app, "player-parameter-portrait-scale-disclosure-toggle").is_some());
    assert!(named(&mut app, "player-parameter-resolution").is_none());
    let fps_row = named(&mut app, "player-parameter-fps-disclosure-toggle").unwrap();
    app.world_mut().trigger(bevy::ui_widgets::Activate { entity: fps_row });
    app.world_mut().flush();
    app.update();
    let fps = named(&mut app, "player-parameter-fps").unwrap();
    assert!(app.world().get::<InteractionDisabled>(fps).is_some());
    app.world_mut().trigger(bevy::ui_widgets::Activate { entity: effects });
    app.world_mut().flush();
    app.update();
    assert!(named(&mut app, "player-parameter-portrait-scale-disclosure-toggle").is_none());
    assert!(named(&mut app, "player-parameter-fps").is_none());
    let disclosure = named(&mut app, "player-glass-disclosure").unwrap();
    assert!(
        !app.world()
            .get::<ui_widget::CollapsiblePanel>(disclosure)
            .unwrap()
            .expanded
    );
    assert!(
        named(&mut app, "player-parameter-thickness").is_none(),
        "collapsed controls are not mounted"
    );
    let header = named(&mut app, "player-glass-disclosure-toggle").unwrap();
    let first = app.world().get::<Children>(header).unwrap()[0];
    assert!(
        app.world().get::<ui_widget::CollapsibleChevron>(first).is_some(),
        "arrow comes before the label"
    );
    app.world_mut().trigger(bevy::ui_widgets::Activate { entity: header });
    app.world_mut().flush();
    app.update();
    assert!(named(&mut app, "player-parameter-thickness").is_none());
    let thickness = named(&mut app, "player-parameter-thickness-disclosure-toggle").unwrap();
    app.world_mut()
        .trigger(bevy::ui_widgets::Activate { entity: thickness });
    app.world_mut().flush();
    app.update();
    assert!(named(&mut app, "player-parameter-thickness").is_some());
    app.world_mut().trigger(bevy::ui_widgets::Activate { entity: effects });
    app.world_mut().flush();
    app.update();
    assert!(named(&mut app, "player-parameter-portrait-scale").is_none());
    assert!(named(&mut app, "player-parameter-landscape-scale").is_none());
    let landscape = named(&mut app, "player-parameter-landscape-scale-disclosure-toggle").unwrap();
    app.world_mut()
        .trigger(bevy::ui_widgets::Activate { entity: landscape });
    app.world_mut().flush();
    app.update();
    assert!(named(&mut app, "player-parameter-thickness").is_none());
    app.world_mut().trigger(bevy::ui_widgets::Activate { entity: header });
    app.world_mut().flush();
    app.update();
    assert!(named(&mut app, "player-parameter-thickness-disclosure-toggle").is_none());
    // The real control's native pointer path previews, then saves once.
    let scale = named(&mut app, "player-parameter-landscape-scale").unwrap();
    assert_eq!(app.world().get::<SliderValue>(scale).unwrap().0, 100.0);
    app.world_mut().resource_mut::<preferences::Preferences>().value.toolbar =
        lianyin_share::structs::settings::PlayerToolbarStyle::Simple;
    app.update();
    assert!(app.world().get::<InteractionDisabled>(scale).is_none());
    app.world_mut().entity_mut(scale).insert((
        ComputedNode {
            size: Vec2::new(100.0, 20.0),
            inverse_scale_factor: 1.0,
            ..default()
        },
        UiGlobalTransform::default(),
        ComputedUiRenderTargetInfo::default(),
    ));
    // Native Snap produces 88 at the midpoint of 50..125; this consumer
    // exposes and persists the requested 5-percent grid instead.
    press(&mut app, scale, 0.0);
    let saved = serde_json::to_value(app.world().resource::<preferences::Preferences>().value).unwrap();
    assert_eq!(saved["landscape_scale_percent"], 90);
    assert_eq!(saved["portrait_scale_percent"], 100);
    assert!(app.world().resource::<CapturedPlayerPageTasks>().0.is_empty());
    app.update();
    assert_eq!(app.world().get::<SliderValue>(scale).unwrap().0, 90.0);
    let assert_visual_tick = |app: &mut App, tick: f32| {
        // Observe the rendered geometry after this single update, not only the
        // model value: an early visual projection used to show the raw tick
        // for one frame, then snap back to the normalized preference.
        let world = app.world_mut();
        let descendants = world
            .query::<&Children>()
            .query(world)
            .iter_descendants(scale)
            .collect::<Vec<_>>();
        let thumb = descendants
            .iter()
            .find(|&&entity| world.get::<bevy::ui_widgets::SliderThumb>(entity).is_some())
            .and_then(|&entity| world.get::<Node>(entity))
            .unwrap();
        let Val::Px(left) = thumb.left else {
            panic!("native thumb has a pixel position")
        };
        assert!((left - (tick - 50.0) / 75.0 * 100.0).abs() < 0.01);
        let fill = descendants
            .iter()
            .find(|&&entity| world.get::<ds::SliderFill>(entity).is_some())
            .and_then(|&entity| world.get::<Node>(entity))
            .unwrap();
        let Val::Percent(width) = fill.width else {
            panic!("slider fill has a percentage width")
        };
        assert!((width - (tick - 50.0) / 75.0 * 100.0).abs() < 0.01);
    };
    assert_visual_tick(&mut app, 90.0);
    app.world_mut().trigger(PointerDragStart {
        entity: scale,
        pointer: pointer(0.0),
        button: PointerButton::Primary,
        hit: hit(scale),
    });
    app.world_mut().trigger(PointerDrag {
        entity: scale,
        pointer: pointer(4.0),
        button: PointerButton::Primary,
        distance: Vec2::new(4.0, 0.0),
        delta: Vec2::new(4.0, 0.0),
    });
    app.world_mut().flush();
    app.update();
    assert_eq!(
        app.world()
            .resource::<preferences::Preferences>()
            .value
            .landscape_scale_percent,
        95
    );
    assert_eq!(
        app.world().get::<SliderValue>(scale).unwrap().0,
        95.0,
        "drag thumb matches the selected tick"
    );
    assert_visual_tick(&mut app, 95.0);
    release(&mut app, scale, 4.0);
    app.world_mut().trigger(PointerDragEnd {
        entity: scale,
        pointer: pointer(4.0),
        button: PointerButton::Primary,
        distance: Vec2::new(4.0, 0.0),
    });
    app.world_mut().flush();
    app.update();
    assert_eq!(app.world().resource::<CapturedPlayerPageTasks>().0.len(), 1);
    // A plain Snap click gets its final event from the shared pointer adapter.
    // Its release frame must not restore the raw 88 over the canonical 90.
    let finals = app.world().resource::<FinalValues>().0.len();
    press(&mut app, scale, 0.0);
    app.update();
    release(&mut app, scale, 0.0);
    app.update();
    assert_eq!(app.world().resource::<FinalValues>().0.len(), finals + 1);
    assert_eq!(app.world().get::<SliderValue>(scale).unwrap().0, 90.0);
    assert_visual_tick(&mut app, 90.0);
}

#[test]
fn player_native_slider_disabled_during_drag_releases_owner_and_resumes_projection() {
    // The valid baseline catches duplicate commits introduced by completion repair.
    for disabled in [false, true] {
        let mut app = app();
        let entity = slider(&mut app, true);
        let time_label = app.world_mut().spawn((PlayerPageCurrentTime, Text::new("0:20"))).id();
        press(&mut app, entity, -30.0);
        app.world_mut().trigger(PointerDragStart {
            entity,
            pointer: pointer(-30.0),
            button: PointerButton::Primary,
            hit: hit(entity),
        });
        app.world_mut().flush();
        assert!(app.world().get::<PlayerPageProgressDragging>(entity).is_some());
        assert!(app.world().get::<PlaybackSeekGesture>(entity).is_some());
        app.world_mut().trigger(PointerDrag {
            entity,
            pointer: pointer(10.0),
            button: PointerButton::Primary,
            distance: Vec2::new(40.0, 0.0),
            delta: Vec2::new(40.0, 0.0),
        });
        app.world_mut().flush();
        assert_eq!(app.world().get::<SliderValue>(entity).unwrap().0, 60.0);
        if disabled {
            app.world_mut().entity_mut(entity).insert(InteractionDisabled);
        }
        release(&mut app, entity, 10.0);
        // Picking emits DragEnd here because this gesture did move.
        app.world_mut().trigger(PointerDragEnd {
            entity,
            pointer: pointer(10.0),
            button: PointerButton::Primary,
            distance: Vec2::new(40.0, 0.0),
        });
        app.world_mut().flush();
        app.update();
        assert!(!app.world().get::<SliderDragState>(entity).unwrap().dragging);
        assert_eq!(
            app.world().resource::<CapturedPlayerPageTasks>().0.len(),
            usize::from(!disabled),
            "one normal drag commit; none after disable"
        );
        assert_eq!(
            app.world().resource::<FinalValues>().0,
            if disabled { vec![] } else { vec![60.0] },
            "no duplicate drag final from the shared adapter"
        );
        assert!(
            app.world().get::<PlayerPageProgressDragging>(entity).is_none(),
            "page must release drag ownership even without a native final value"
        );
        assert!(app.world().get::<PlaybackSeekGesture>(entity).is_none());
        if disabled {
            app.world_mut()
                .run_system_cached(player::sync_player_page)
                .expect("real page projection consumer");
            app.world_mut().flush();
            assert_eq!(app.world().get::<SliderValue>(entity).unwrap().0, 20.0);
            assert_eq!(app.world().get::<Text>(time_label).unwrap().0, "0:20");
        }
    }
}

fn volume_slider(app: &mut App) -> Entity {
    use crate::plugin::svg_icon::{Icons, ResSvgIcons};
    use crate::ui::widget::zone_volume::ZoneVolumeRequests;
    use bevy::asset::AssetApp;

    app.init_asset::<bevy_resvg::vector::asset::SvgAsset>()
        .init_resource::<ZoneVolumeRequests>()
        .insert_resource(crate::i18n::build_i18n("en"));
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    player::volume_panel::install(app);
    let opener = app.world_mut().spawn(Node::default()).id();
    app.world_mut().trigger(chrome::PanelRequested {
        opener,
        action: chrome::Action::Volume,
    });
    app.world_mut().flush();
    let entity = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find_map(|(entity, name)| (name.as_str() == "player-volume-slider").then_some(entity))
        .expect("real volume panel slider");
    app.world_mut().entity_mut(entity).insert((
        ComputedNode {
            size: Vec2::new(100.0, 20.0),
            inverse_scale_factor: 1.0,
            ..default()
        },
        UiGlobalTransform::default(),
        ComputedUiRenderTargetInfo::default(),
    ));
    entity
}

#[test]
fn native_slider_cancel_restores_canonical_volume_without_final_value() {
    use bevy::picking::events::PointerCancel;
    let mut app = app();
    crate::ui::widget::zone_volume::register(&mut app);
    crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
        facts.states_by_zone.get_mut("slider-zone").unwrap().volume = Some(1.0);
    });
    let slider = volume_slider(&mut app);
    press(&mut app, slider, -30.0);
    app.world_mut().trigger(PointerDragStart {
        entity: slider,
        pointer: pointer(-30.0),
        button: PointerButton::Primary,
        hit: hit(slider),
    });
    app.world_mut().trigger(PointerDrag {
        entity: slider,
        pointer: pointer(10.0),
        button: PointerButton::Primary,
        distance: Vec2::new(40.0, 0.0),
        delta: Vec2::new(40.0, 0.0),
    });
    app.world_mut().flush();
    assert!(app.world().get::<SliderDragState>(slider).unwrap().dragging);
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 60.0);
    assert!(
        app.world()
            .resource::<PointerCaptureMap>()
            .is_captured(&PointerId::Mouse)
    );

    app.world_mut().trigger(PointerCancel {
        entity: slider,
        pointer: pointer(10.0),
        hit: hit(slider),
    });
    app.world_mut().flush();
    assert!(!app.world().get::<SliderDragState>(slider).unwrap().dragging);
    assert!(
        !app.world()
            .resource::<PointerCaptureMap>()
            .is_captured(&PointerId::Mouse)
    );
    app.update();
    app.update();
    assert_eq!(app.world().get::<SliderValue>(slider).unwrap().0, 100.0);
    assert!(app.world().resource::<FinalValues>().0.is_empty());
    assert!(app.world().resource::<CapturedPlayerPageTasks>().0.is_empty());
}

#[test]
fn closing_volume_popover_cancels_capture_and_unsent_volume() {
    use bevy::ui_widgets::RequestClose;
    let mut app = app();
    let slider = volume_slider(&mut app);
    press(&mut app, slider, -30.0);
    app.world_mut().trigger(PointerDragStart {
        entity: slider,
        pointer: pointer(-30.0),
        button: PointerButton::Primary,
        hit: hit(slider),
    });
    app.world_mut().trigger(PointerDrag {
        entity: slider,
        pointer: pointer(0.0),
        button: PointerButton::Primary,
        distance: Vec2::new(30.0, 0.0),
        delta: Vec2::new(30.0, 0.0),
    });
    app.world_mut().flush();
    assert!(
        app.world()
            .resource::<PointerCaptureMap>()
            .is_captured(&PointerId::Mouse)
    );
    let panel = std::iter::successors(Some(slider), |entity| {
        app.world().get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .find(|entity| app.world().get::<ds::DismissiblePopover>(*entity).is_some())
    .unwrap();
    app.world_mut().trigger(RequestClose { source: panel });
    app.world_mut().flush();
    assert!(
        !app.world()
            .resource::<PointerCaptureMap>()
            .is_captured(&PointerId::Mouse),
        "close must release the actual pointer capture"
    );
    assert!(!app.world().get::<SliderDragState>(slider).unwrap().dragging);
    app.add_systems(Update, crate::ui::widget::zone_volume::dispatch_zone_volume);
    app.update();
    app.update();
    assert!(
        app.world().resource::<CapturedPlayerPageTasks>().0.is_empty(),
        "close must not submit the unsent preview"
    );
    assert_eq!(
        app.world()
            .resource::<crate::ui::widget::zone_volume::ZoneVolumeRequests>()
            .local_preview("slider-zone"),
        None
    );
}

fn select_volume_target(app: &mut App, zone: &str, revision: u64) {
    let target = crate::zone_test_support::target(zone);
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(target.host_endpoint_id),
            control_authority_revision: revision,
            authority: ZoneControlAuthorityState::Active { target },
            summaries: ["slider-zone", "other-zone"]
                .map(|zone| ZoneAuthoritySummary {
                    zone_id: zone.into(),
                    sync_state: ZoneSyncState::Disabled,
                    snapshot_version: Some(1),
                    can_accept_controls: true,
                    is_available: true,
                })
                .to_vec(),
        });
}

fn keyboard_step(app: &mut App, entity: Entity) {
    use bevy::{
        input::{
            ButtonState,
            keyboard::{Key, KeyboardInput},
        },
        input_focus::FocusedInput,
    };
    app.world_mut().trigger(FocusedInput::new(
        entity,
        KeyboardInput {
            key_code: KeyCode::ArrowRight,
            logical_key: Key::ArrowRight,
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window: entity,
        },
        entity,
    ));
    app.world_mut().flush();
}

// T2: Native pointer -> production volume observer -> shared request owner.
// A pure final event cannot reproduce a retained thumb crossing authority revisions.
#[test]
fn player_native_volume_gesture_rejects_selection_change_and_return_to_original_target() {
    use crate::ui::widget::zone_volume::ZoneVolumeRequests;
    for return_to_original in [false, true] {
        let mut app = app();
        let entity = volume_slider(&mut app);
        press(&mut app, entity, -30.0);
        assert_eq!(
            app.world()
                .resource::<ZoneVolumeRequests>()
                .local_preview("slider-zone"),
            Some(20.0)
        );
        app.world_mut().trigger(PointerDragStart {
            entity,
            pointer: pointer(-30.0),
            button: PointerButton::Primary,
            hit: hit(entity),
        });
        app.world_mut().flush();
        select_volume_target(&mut app, "other-zone", 2);
        if return_to_original {
            select_volume_target(&mut app, "slider-zone", 3);
        }
        app.world_mut().trigger(PointerDrag {
            entity,
            pointer: pointer(10.0),
            button: PointerButton::Primary,
            distance: Vec2::new(40.0, 0.0),
            delta: Vec2::new(40.0, 0.0),
        });
        app.world_mut().flush();
        let requests = app.world().resource::<ZoneVolumeRequests>();
        assert_eq!(
            requests.local_preview("other-zone"),
            None,
            "old drag must not modify newly selected Zone"
        );
        assert_eq!(
            requests.local_preview("slider-zone"),
            Some(20.0),
            "returning to A cannot revive the old authority revision"
        );
        release(&mut app, entity, 10.0);
        app.world_mut().trigger(PointerDragEnd {
            entity,
            pointer: pointer(10.0),
            button: PointerButton::Primary,
            distance: Vec2::new(40.0, 0.0),
        });
        app.world_mut().flush();
        app.update();
        assert_eq!(
            app.world().resource::<ZoneVolumeRequests>().local_preview("other-zone"),
            None
        );
        assert_eq!(
            app.world()
                .resource::<ZoneVolumeRequests>()
                .local_preview("slider-zone"),
            Some(20.0)
        );
    }
}

#[test]
fn player_native_volume_end_releases_binding_for_keyboard_and_next_pointer() {
    use crate::ui::widget::zone_volume::ZoneVolumeRequests;
    use bevy::picking::events::PointerCancel;
    for termination in ["release", "cancel", "disabled"] {
        let mut app = app();
        let entity = volume_slider(&mut app);
        press(&mut app, entity, -30.0);
        select_volume_target(&mut app, "other-zone", 2);
        match termination {
            "cancel" => app.world_mut().trigger(PointerCancel {
                entity,
                pointer: pointer(-30.0),
                hit: hit(entity),
            }),
            "disabled" => {
                app.world_mut().entity_mut(entity).insert(InteractionDisabled);
                release(&mut app, entity, -30.0);
            }
            _ => release(&mut app, entity, -30.0),
        }
        app.update();
        assert_eq!(
            app.world().resource::<ZoneVolumeRequests>().local_preview("other-zone"),
            None,
            "stale pointer termination must not become a new activation"
        );
        app.world_mut().entity_mut(entity).remove::<InteractionDisabled>();
        let keyboard_value = app.world().get::<SliderValue>(entity).unwrap().0 + 1.0;
        keyboard_step(&mut app, entity);
        assert_eq!(
            app.world().resource::<ZoneVolumeRequests>().local_preview("other-zone"),
            Some(keyboard_value),
            "keyboard activates current target after {termination}"
        );
        press(&mut app, entity, 25.0);
        release(&mut app, entity, 25.0);
        app.update();
        assert_eq!(
            app.world().resource::<ZoneVolumeRequests>().local_preview("other-zone"),
            Some(75.0),
            "next pointer gesture captures fresh authority"
        );
    }
}

#[test]
fn player_native_volume_failed_capture_stays_invalid_until_end() {
    use crate::ui::widget::zone_volume::ZoneVolumeRequests;
    let mut app = app();
    let entity = volume_slider(&mut app);
    let mut denied = app
        .world()
        .resource::<PlayerStateCache>()
        .control_authority_snapshot
        .clone()
        .unwrap();
    denied.control_authority_revision = 2;
    denied.summaries[0].can_accept_controls = false;
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_snapshot(&denied);
    // Authority may change before the rendered disabled state catches up.
    press(&mut app, entity, 25.0);
    select_volume_target(&mut app, "other-zone", 3);
    release(&mut app, entity, 25.0);
    app.update();
    assert_eq!(
        app.world().resource::<ZoneVolumeRequests>().local_preview("other-zone"),
        None
    );
    keyboard_step(&mut app, entity);
    assert!(
        app.world()
            .resource::<ZoneVolumeRequests>()
            .local_preview("other-zone")
            .is_some()
    );
}
