use crate::ui::viewport::{ViewportPlugin, ViewportSize};
use bevy::asset::{AssetApp, AssetPlugin};
use bevy::ecs::system::{IntoSystem, System};
use bevy::state::app::StatesPlugin;
use bevy::ui_widgets::Button;
use lianyin_device_name::SafeAreaInsetPixels;
use lianyin_share::structs::bootstrap::BootstrapClient;
use std::sync::{Arc, Mutex};

use super::*;
use crate::plugin::{
    async_task::AsyncTaskPlugin,
    safe_area::{
        SafeAreaBottomSpacer, SafeAreaFrame, SafeAreaInsets, SafeAreaObservationGate, SafeAreaPlugin, SafeAreaProvider,
        SafeAreaTopSpacer,
    },
    svg_icon::{Icons, ResSvgIcons},
};
use crate::ui::layout::UiLayoutPlugin;

fn setup_test_app(insets: SafeAreaInsets) -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, StatesPlugin, AssetPlugin::default(), ViewportPlugin));
    let asset_server = app.world().resource::<AssetServer>().clone();
    app.init_asset::<bevy_resvg::vector::asset::SvgAsset>();
    app.world_mut().insert_resource(ResSvgIcons {
        icons: Icons::new(asset_server),
    });
    app.init_resource::<Assets<Image>>();
    app.insert_resource(crate::i18n::build_i18n("zh-CN"));
    app.insert_resource(insets);
    app.insert_resource(ViewportSize::Compact);
    app.add_plugins((crate::lifecycle::GuiLifecyclePlugin, SetupViewPlugin));
    app
}

fn setup_to_main_test_app(pixels: Arc<Mutex<SafeAreaInsetPixels>>) -> App {
    let mut app = setup_test_app(SafeAreaInsets::default());
    let provider_pixels = Arc::clone(&pixels);
    app.insert_resource(SafeAreaProvider::new(move || {
        *provider_pixels.lock().expect("safe area pixels")
    }));
    app.add_plugins((
        crate::router_setup::test_support::MainShellNavigationPlugin,
        SafeAreaPlugin,
        UiLayoutPlugin,
    ));
    crate::router_setup::test_support::register_page_fixture(&mut app, crate::router_setup::R_HOME, |world, _, _| {
        world
            .spawn(Node {
                width: percent(100),
                height: percent(100),
                overflow: Overflow::clip(),
                ..default()
            })
            .id()
    });
    app
}

fn direct_children(world: &mut World, entity: Entity) -> Vec<Entity> {
    let mut query = world.query::<&Children>();
    query.query(world).relationship_sources::<Children>(entity).collect()
}

#[test]
fn setup_workflow_reflows_from_numbered_rail_to_compact_progress() {
    let mut app = setup_test_app(SafeAreaInsets::default());
    let window = app
        .world_mut()
        .spawn((
            bevy::window::PrimaryWindow,
            Window {
                resolution: bevy::window::WindowResolution::new(1024, 720),
                ..default()
            },
        ))
        .id();
    app.update();
    let world = app.world_mut();
    let parent = world.spawn(Node::default()).id();
    let i18n = world.resource::<I18n>().clone();
    let setup = frame::spawn(world, parent, &i18n, frame::SetupStep::Identity);
    let shell = direct_children(world, setup.root)[0];
    let columns = direct_children(world, shell)[1];
    let rail = direct_children(world, columns)[0];
    let steps = direct_children(world, rail)[1];
    let first_step = direct_children(world, steps)[0];
    let step_children = direct_children(world, first_step);
    let (track, number) = (step_children[0], step_children[1]);
    app.update();
    let world = app.world_mut();
    assert_eq!(world.get::<Node>(shell).unwrap().max_width, Val::Px(888.0));
    assert_eq!(world.get::<Node>(columns).unwrap().flex_direction, FlexDirection::Row);
    assert_eq!(world.get::<Node>(track).unwrap().display, Display::None);
    assert_eq!(world.get::<Node>(number).unwrap().display, Display::Flex);

    world.get_mut::<Window>(window).unwrap().resolution.set(390.0, 720.0);
    app.update();
    let world = app.world();
    assert_eq!(world.get::<Node>(shell).unwrap().max_width, Val::Px(570.0));
    assert_eq!(
        world.get::<Node>(columns).unwrap().flex_direction,
        FlexDirection::Column
    );
    assert_eq!(world.get::<Node>(track).unwrap().display, Display::Flex);
    assert_eq!(world.get::<Node>(number).unwrap().display, Display::None);
}

fn single_entity<M: Component>(world: &mut World) -> Entity {
    let mut query = world.query_filtered::<Entity, With<M>>();
    query.single(world).expect("single entity")
}

fn count_entities<M: Component>(world: &mut World) -> usize {
    let mut query = world.query_filtered::<Entity, With<M>>();
    query.iter(world).count()
}

fn settle_setup_app(app: &mut App) {
    for _ in 0..4 {
        app.update();
    }
}

fn content_child_count(world: &mut World) -> usize {
    let content = single_entity::<SetupContentHost>(world);
    direct_children(world, content).len()
}

fn descendants(world: &mut World, entity: Entity) -> Vec<Entity> {
    let mut query = world.query::<&Children>();
    query.query(world).iter_descendants::<Children>(entity).collect()
}

fn find_button_with_text(world: &mut World, expected: &str) -> Entity {
    let buttons = world
        .query_filtered::<Entity, With<Button>>()
        .iter(world)
        .collect::<Vec<_>>();
    for button in buttons {
        let has_expected_text = descendants(world, button)
            .into_iter()
            .any(|entity| world.get::<Text>(entity).is_some_and(|text| text.0 == expected));
        if has_expected_text {
            return button;
        }
    }
    panic!("button with text {expected:?} not found");
}

fn has_button_with_text(world: &mut World, expected: &str) -> bool {
    world
        .query_filtered::<Entity, With<Button>>()
        .iter(world)
        .collect::<Vec<_>>()
        .into_iter()
        .any(|button| {
            descendants(world, button)
                .into_iter()
                .any(|entity| world.get::<Text>(entity).is_some_and(|text| text.0 == expected))
        })
}

#[test]
fn license_sharing_page_combines_privacy_and_explicit_acceptance() {
    let mut app = setup_test_app(SafeAreaInsets::default());
    settle_setup_app(&mut app);

    let privacy_label = app.world().resource::<I18n>().t("setup-docs-privacy");
    assert!(has_button_with_text(app.world_mut(), &privacy_label));
    assert!(has_button_with_text(app.world_mut(), "使用条款"));
    assert!(has_button_with_text(app.world_mut(), "同意条款并继续"));
}

#[test]
fn identity_scroll_content_reserves_focus_ring_space_at_both_widths() {
    let mut app = setup_test_app(SafeAreaInsets::default());
    let window = app
        .world_mut()
        .spawn((
            bevy::window::PrimaryWindow,
            Window {
                resolution: bevy::window::WindowResolution::new(1024, 720),
                ..default()
            },
        ))
        .id();
    settle_setup_app(&mut app);
    for (width, right_padding, direction) in [(1024.0, 8.0, FlexDirection::Row), (320.0, 4.0, FlexDirection::Column)] {
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set(width, 480.0);
        app.update();
        let world = app.world_mut();
        let fields = world
            .query::<(Entity, &Name)>()
            .iter(world)
            .find_map(|(entity, name)| (name.as_str() == "setup_identity_fields").then_some(entity))
            .unwrap();
        let scroll = world.get::<ChildOf>(fields).unwrap().parent();
        let scroll = world.get::<Node>(scroll).unwrap();
        assert_eq!(scroll.overflow.y, OverflowAxis::Scroll);
        assert_eq!(
            scroll.padding,
            UiRect {
                right: px(right_padding),
                ..UiRect::all(px(4))
            }
        );
        assert_eq!(world.get::<Node>(fields).unwrap().padding.bottom, px(4));
        let input_row = world
            .query::<(&Name, &Node)>()
            .iter(world)
            .find_map(|(name, node)| (name.as_str() == "setup_identity_input_row").then_some(node))
            .unwrap();
        assert_eq!(input_row.flex_direction, direction);
    }
}

fn open_privacy_doc_modal(app: &mut App) -> Entity {
    settle_setup_app(app);
    let privacy_label = app.world().resource::<I18n>().t("setup-docs-privacy");
    let privacy_button = find_button_with_text(app.world_mut(), &privacy_label);
    app.world_mut().trigger(TapActivate { entity: privacy_button });
    app.update();
    single_entity::<SetupDocModalOverlay>(app.world_mut())
}

fn child_with_component<M: Component>(world: &mut World, entity: Entity) -> Entity {
    descendants(world, entity)
        .into_iter()
        .find(|child| world.get::<M>(*child).is_some())
        .expect("descendant component")
}

#[test]
fn setup_safe_frame_helper_uses_initial_safe_area_contract() {
    let mut app = App::new();
    let frame = app
        .world_mut()
        .spawn(setup_safe_frame(SafeAreaInsets {
            structural_top: 10.0,
            structural_right: 20.0,
            structural_bottom: 30.0,
            structural_left: 40.0,
            generation: 7,
            initialized: true,
            ..default()
        }))
        .id();

    let entity = app.world().entity(frame);
    assert!(entity.contains::<SetupSafeFrame>());
    assert!(entity.contains::<SafeAreaFrame>());
    assert!(entity.contains::<SafeAreaObservationGate>());
    let node = entity.get::<Node>().expect("node");
    assert_eq!(node.width, Val::Percent(100.0));
    assert_eq!(node.flex_grow, 1.0);
    assert_eq!(node.min_height, Val::Px(0.0));
    assert_eq!(node.padding.left, Val::Px(40.0));
    assert_eq!(node.padding.right, Val::Px(20.0));
    assert_eq!(node.padding.top, Val::Px(0.0));
    assert_eq!(node.padding.bottom, Val::Px(0.0));
    assert_eq!(entity.get::<Visibility>().copied(), Some(Visibility::Visible));
}

#[test]
fn setup_safe_frame_uses_structural_sides_after_safe_area_updater() {
    let mut app = setup_test_app(SafeAreaInsets::default());
    app.insert_resource(SafeAreaProvider::new(|| SafeAreaInsetPixels {
        structural_right: 20.0,
        structural_bottom: 7.0,
        structural_left: 40.0,
        navigation_right: 88.0,
        navigation_bottom: 48.0,
        navigation_left: 99.0,
        generation: 1,
        observed: true,
        ..Default::default()
    }));
    app.add_plugins(SafeAreaPlugin);

    settle_setup_app(&mut app);

    let frame = single_entity::<SetupSafeFrame>(app.world_mut());
    let node = app.world().get::<Node>(frame).expect("setup safe frame node");
    assert_eq!(node.padding.left, Val::Px(40.0));
    assert_eq!(node.padding.right, Val::Px(20.0));
    assert_eq!(node.padding.top, Val::Px(0.0));
    assert_eq!(node.padding.bottom, Val::Px(0.0));
}

#[test]
fn setup_host_enter_creates_stable_shell_and_renders_current_step() {
    let mut app = setup_test_app(SafeAreaInsets {
        structural_top: 11.0,
        structural_right: 22.0,
        structural_bottom: 33.0,
        structural_left: 44.0,
        generation: 1,
        initialized: true,
        ..default()
    });

    settle_setup_app(&mut app);

    assert_eq!(count_entities::<SetupContainer>(app.world_mut()), 1);
    assert_eq!(count_entities::<SetupSafeFrame>(app.world_mut()), 1);
    assert_eq!(count_entities::<SetupContentHost>(app.world_mut()), 1);
    assert_eq!(count_entities::<SetupOverlayHost>(app.world_mut()), 1);

    let container = single_entity::<SetupContainer>(app.world_mut());
    let children = direct_children(app.world_mut(), container);
    assert_eq!(children.len(), 4);
    assert!(app.world().get::<SafeAreaTopSpacer>(children[0]).is_some());
    assert!(app.world().get::<SetupSafeFrame>(children[1]).is_some());
    assert!(app.world().get::<SafeAreaFrame>(children[1]).is_some());
    assert!(app.world().get::<SafeAreaObservationGate>(children[1]).is_some());
    assert!(app.world().get::<SafeAreaBottomSpacer>(children[2]).is_some());
    assert!(app.world().get::<SetupOverlayHost>(children[3]).is_some());

    let top_node = app.world().get::<Node>(children[0]).expect("top spacer node");
    assert_eq!(top_node.height, Val::Px(11.0));
    assert_eq!(
        app.world()
            .get::<ui_widget::ThemeBackgroundColor>(children[0])
            .map(|token| token.0.0.as_str()),
        Some(ui_widget::tokens::SYSTEM_BAR_SAFE_AREA_TOP_BG.0.as_str())
    );
    let frame_node = app.world().get::<Node>(children[1]).expect("safe frame node");
    assert_eq!(frame_node.padding.left, Val::Px(44.0));
    assert_eq!(frame_node.padding.right, Val::Px(22.0));
    let bottom_node = app.world().get::<Node>(children[2]).expect("bottom spacer node");
    assert_eq!(bottom_node.height, Val::Px(33.0));
    assert_eq!(
        app.world()
            .get::<ui_widget::ThemeBackgroundColor>(children[2])
            .map(|token| token.0.0.as_str()),
        Some(ui_widget::tokens::BG_SECONDARY.0.as_str())
    );

    let frame_children = direct_children(app.world_mut(), children[1]);
    assert_eq!(frame_children.len(), 1);
    assert!(app.world().get::<SetupContentHost>(frame_children[0]).is_some());
    assert!(content_child_count(app.world_mut()) > 0);
}

#[test]
fn setup_locale_changes_only_replace_content_host_subtree() {
    let mut app = setup_test_app(SafeAreaInsets {
        initialized: true,
        ..default()
    });
    settle_setup_app(&mut app);

    let container = single_entity::<SetupContainer>(app.world_mut());
    let shell_before = direct_children(app.world_mut(), container);
    let content = single_entity::<SetupContentHost>(app.world_mut());
    let first_content_children = direct_children(app.world_mut(), content);
    assert!(!first_content_children.is_empty());

    app.world_mut().resource_mut::<SetupWizardState>().language = Some("en".to_string());
    settle_setup_app(&mut app);

    assert_eq!(single_entity::<SetupContainer>(app.world_mut()), container);
    assert_eq!(direct_children(app.world_mut(), container), shell_before);
    assert_eq!(single_entity::<SetupContentHost>(app.world_mut()), content);
    assert_eq!(count_entities::<SetupOverlayHost>(app.world_mut()), 1);
    let second_content_children = direct_children(app.world_mut(), content);
    assert!(!second_content_children.is_empty());
    assert_ne!(second_content_children, first_content_children);
}

#[test]
fn shell_rebuild_does_not_let_local_key_skip_content_rebuild() {
    let mut app = setup_test_app(SafeAreaInsets {
        initialized: true,
        ..default()
    });
    settle_setup_app(&mut app);
    assert!(content_child_count(app.world_mut()) > 0);

    let old_container = single_entity::<SetupContainer>(app.world_mut());
    let old_children = direct_children(app.world_mut(), old_container);
    app.world_mut().entity_mut(old_children[3]).despawn();
    app.world_mut()
        .resource_mut::<NextState<GuiLifecycleState>>()
        .set(GuiLifecycleState::Activated);
    settle_setup_app(&mut app);
    app.world_mut()
        .resource_mut::<NextState<GuiLifecycleState>>()
        .set(GuiLifecycleState::SetupHost);
    settle_setup_app(&mut app);

    assert_eq!(count_entities::<SetupContainer>(app.world_mut()), 1);
    assert!(content_child_count(app.world_mut()) > 0);
}

#[test]
fn setup_host_enter_rebuilds_duplicate_or_malformed_shell() {
    let mut app = setup_test_app(SafeAreaInsets {
        initialized: true,
        ..default()
    });
    let malformed = app
        .world_mut()
        .spawn((SetupContainer, Name::new("malformed_setup_shell")))
        .id();
    let duplicate = app
        .world_mut()
        .spawn((SetupContainer, Name::new("duplicate_setup_shell")))
        .id();

    settle_setup_app(&mut app);

    assert!(app.world().get_entity(malformed).is_err());
    assert!(app.world().get_entity(duplicate).is_err());
    assert_eq!(count_entities::<SetupContainer>(app.world_mut()), 1);
    assert_eq!(count_entities::<SetupContentHost>(app.world_mut()), 1);
    assert_eq!(count_entities::<SetupOverlayHost>(app.world_mut()), 1);
    assert!(content_child_count(app.world_mut()) > 0);
}

#[test]
fn queued_rebuild_noops_when_language_is_superseded_before_deferred() {
    let mut app = setup_test_app(SafeAreaInsets {
        initialized: true,
        ..default()
    });
    settle_setup_app(&mut app);
    let content_host = single_entity::<SetupContentHost>(app.world_mut());
    let original_children = direct_children(app.world_mut(), content_host);
    app.world_mut().resource_mut::<SetupWizardState>().language = Some("en".to_string());

    let mut system = IntoSystem::into_system(sync_setup_step_ui);
    system.initialize(app.world_mut());
    system
        .run_without_applying_deferred((), app.world_mut())
        .expect("run sync_setup_step_ui without applying deferred");
    {
        let mut state = app.world_mut().resource_mut::<SetupWizardState>();
        state.language = Some("zh-CN".to_string());
    }
    system.apply_deferred(app.world_mut());

    assert_eq!(
        app.world().resource::<SetupWizardState>().language.as_deref(),
        Some("zh-CN")
    );
    assert_eq!(direct_children(app.world_mut(), content_host), original_children);
}

#[test]
fn queued_rebuild_noops_when_host_is_stale() {
    let mut app = setup_test_app(SafeAreaInsets {
        initialized: true,
        ..default()
    });
    settle_setup_app(&mut app);

    let content_host = single_entity::<SetupContentHost>(app.world_mut());
    let overlay_host = single_entity::<SetupOverlayHost>(app.world_mut());
    let overlay_sentinel = app
        .world_mut()
        .spawn((ChildOf(overlay_host), Name::new("overlay_sentinel")))
        .id();
    app.world_mut().resource_mut::<SetupWizardState>().language = Some("en".to_string());

    let mut system = IntoSystem::into_system(sync_setup_step_ui);
    system.initialize(app.world_mut());
    system
        .run_without_applying_deferred((), app.world_mut())
        .expect("run sync_setup_step_ui without applying deferred");
    if let Ok(entity) = app.world_mut().get_entity_mut(content_host) {
        entity.despawn();
    }
    system.apply_deferred(app.world_mut());

    assert!(app.world().get_entity(content_host).is_err());
    assert!(
        app.world().get_entity(overlay_sentinel).is_ok(),
        "stale queued rebuild must no-op before clearing overlay host"
    );
}

#[test]
fn doc_modal_opens_under_setup_overlay_host_with_safe_frame_contract() {
    let mut app = setup_test_app(SafeAreaInsets {
        structural_top: 12.0,
        structural_right: 24.0,
        structural_bottom: 36.0,
        structural_left: 48.0,
        generation: 1,
        initialized: true,
        ..default()
    });
    settle_setup_app(&mut app);

    let overlay = open_privacy_doc_modal(&mut app);
    let overlay_host = single_entity::<SetupOverlayHost>(app.world_mut());
    assert_eq!(
        app.world().get::<ChildOf>(overlay).map(ChildOf::parent),
        Some(overlay_host)
    );
    assert!(app.world().entity(overlay).contains::<Button>());
    assert!(app.world().entity(overlay).contains::<SetupDocModalOverlay>());
    assert!(app.world().entity(overlay).contains::<Pickable>());
    assert!(!app.world().entity(overlay).contains::<ui_widget::DialogOverlay>());

    let overlay_node = app.world().get::<Node>(overlay).expect("overlay node");
    assert_eq!(overlay_node.position_type, PositionType::Absolute);
    assert_eq!(overlay_node.left, Val::Px(0.0));
    assert_eq!(overlay_node.right, Val::Px(0.0));
    assert_eq!(overlay_node.top, Val::Px(0.0));
    assert_eq!(overlay_node.bottom, Val::Px(0.0));
    assert_eq!(overlay_node.width, Val::Percent(100.0));
    assert_eq!(overlay_node.height, Val::Percent(100.0));

    let safe_frame = child_with_component::<SetupOverlaySafeFrame>(app.world_mut(), overlay);
    assert!(!app.world().entity(safe_frame).contains::<SafeAreaFrame>());
    assert!(app.world().entity(safe_frame).contains::<SafeAreaObservationGate>());
    assert_eq!(
        app.world().get::<Visibility>(safe_frame).copied(),
        Some(Visibility::Visible)
    );
    assert_eq!(
        app.world().entity(safe_frame).get::<Pickable>(),
        Some(&Pickable::IGNORE)
    );
    let safe_node = app.world().get::<Node>(safe_frame).expect("safe frame node");
    assert_eq!(safe_node.position_type, PositionType::Absolute);
    assert_eq!(safe_node.left, Val::Px(0.0));
    assert_eq!(safe_node.right, Val::Px(0.0));
    assert_eq!(safe_node.top, Val::Px(0.0));
    assert_eq!(safe_node.bottom, Val::Px(0.0));
    assert_eq!(safe_node.padding.left, Val::Px(72.0));
    assert_eq!(safe_node.padding.right, Val::Px(48.0));
    assert_eq!(safe_node.padding.top, Val::Px(36.0));
    assert_eq!(safe_node.padding.bottom, Val::Px(60.0));

    let card = child_with_component::<ui_widget::DialogContainer>(app.world_mut(), safe_frame);
    let card_node = app.world().get::<Node>(card).expect("card node");
    assert_eq!(card_node.max_height, Val::Percent(100.0));
    assert_eq!(card_node.min_height, Val::Px(0.0));
    assert_eq!(card_node.overflow, Overflow::clip());

    let body = descendants(app.world_mut(), card)
        .into_iter()
        .find(|entity| {
            app.world()
                .get::<Name>(*entity)
                .is_some_and(|name| name.as_str() == "doc_modal_body")
        })
        .expect("doc modal body");
    let body_node = app.world().get::<Node>(body).expect("body node");
    assert_eq!(body_node.flex_grow, 1.0);
    assert_eq!(body_node.min_height, Val::Px(0.0));
    assert_eq!(body_node.overflow.y, OverflowAxis::Scroll);
}

#[test]
fn setup_overlay_safe_frame_padding_updates_after_modal_is_open() {
    let mut app = setup_test_app(SafeAreaInsets {
        structural_top: 1.0,
        structural_right: 2.0,
        structural_bottom: 3.0,
        structural_left: 4.0,
        generation: 1,
        initialized: true,
        ..default()
    });
    settle_setup_app(&mut app);
    let overlay = open_privacy_doc_modal(&mut app);
    let safe_frame = child_with_component::<SetupOverlaySafeFrame>(app.world_mut(), overlay);

    *app.world_mut().resource_mut::<SafeAreaInsets>() = SafeAreaInsets {
        structural_top: 10.0,
        structural_right: 20.0,
        structural_bottom: 30.0,
        structural_left: 40.0,
        generation: 2,
        initialized: true,
        ..default()
    };
    let mut system = IntoSystem::into_system(apply_setup_overlay_safe_frames);
    system.initialize(app.world_mut());
    system.run((), app.world_mut()).expect("run overlay safe frame updater");
    system.apply_deferred(app.world_mut());

    let node = app.world().get::<Node>(safe_frame).expect("safe frame node");
    assert_eq!(node.padding.left, Val::Px(64.0));
    assert_eq!(node.padding.right, Val::Px(44.0));
    assert_eq!(node.padding.top, Val::Px(34.0));
    assert_eq!(node.padding.bottom, Val::Px(54.0));
}

#[test]
fn setup_overlay_safe_frame_hides_during_safe_area_reobservation() {
    let mut app = setup_test_app(SafeAreaInsets::default());
    let pixels = Arc::new(Mutex::new(SafeAreaInsetPixels {
        structural_top: 1.0,
        structural_right: 2.0,
        structural_bottom: 3.0,
        structural_left: 4.0,
        generation: 1,
        observed: true,
        ..default()
    }));
    let provider_pixels = Arc::clone(&pixels);
    app.insert_resource(SafeAreaProvider::new(move || {
        *provider_pixels.lock().expect("safe area pixels")
    }));
    app.add_plugins(SafeAreaPlugin);
    settle_setup_app(&mut app);

    let overlay = open_privacy_doc_modal(&mut app);
    let safe_frame = child_with_component::<SetupOverlaySafeFrame>(app.world_mut(), overlay);
    assert_eq!(
        app.world().get::<Visibility>(safe_frame).copied(),
        Some(Visibility::Inherited)
    );

    *pixels.lock().expect("safe area pixels") = SafeAreaInsetPixels {
        generation: 2,
        observed: false,
        ..default()
    };
    settle_setup_app(&mut app);
    assert_eq!(
        app.world().get::<Visibility>(safe_frame).copied(),
        Some(Visibility::Hidden)
    );

    *pixels.lock().expect("safe area pixels") = SafeAreaInsetPixels {
        structural_top: 10.0,
        structural_right: 20.0,
        structural_bottom: 30.0,
        structural_left: 40.0,
        generation: 2,
        observed: true,
        ..default()
    };
    settle_setup_app(&mut app);
    assert_eq!(
        app.world().get::<Visibility>(safe_frame).copied(),
        Some(Visibility::Inherited)
    );
    let node = app.world().get::<Node>(safe_frame).expect("overlay safe frame");
    assert_eq!(node.padding.left, Val::Px(64.0));
    assert_eq!(node.padding.right, Val::Px(44.0));
    assert_eq!(node.padding.top, Val::Px(34.0));
    assert_eq!(node.padding.bottom, Val::Px(54.0));
}

#[derive(Resource, Default)]
struct CloseDialogCount(usize);

#[test]
fn doc_modal_close_paths_hide_then_deferred_despawn_without_close_dialog() {
    let mut app = setup_test_app(SafeAreaInsets {
        initialized: true,
        ..default()
    });
    app.add_plugins((ui_widget::DragGuardPlugin, AsyncTaskPlugin));
    app.insert_resource(CloseDialogCount::default());
    app.add_observer(
        |_ev: On<ui_widget::RequestDialogClose>, mut count: ResMut<CloseDialogCount>| {
            count.0 += 1;
        },
    );
    settle_setup_app(&mut app);

    let overlay = open_privacy_doc_modal(&mut app);
    app.world_mut().trigger(Activate { entity: overlay });
    app.update();
    assert_eq!(
        app.world().entity(overlay).get::<Visibility>().copied(),
        Some(Visibility::Hidden)
    );
    assert!(app.world().get_entity(overlay).is_ok());
    app.update();
    assert!(app.world().get_entity(overlay).is_err());

    let overlay = open_privacy_doc_modal(&mut app);
    let close_button = descendants(app.world_mut(), overlay)
        .into_iter()
        .find(|entity| app.world().entity(*entity).contains::<Button>())
        .expect("modal close button");
    app.world_mut().trigger(Activate { entity: close_button });
    app.update();
    assert_eq!(
        app.world().entity(overlay).get::<Visibility>().copied(),
        Some(Visibility::Hidden)
    );
    app.update();
    assert!(app.world().get_entity(overlay).is_err());
    assert_eq!(app.world().resource::<CloseDialogCount>().0, 0);
}

#[test]
fn initialized_false_shell_and_open_modal_update_when_safe_area_becomes_observed() {
    let mut app = setup_test_app(SafeAreaInsets {
        initialized: false,
        ..default()
    });
    let pixels = Arc::new(Mutex::new(SafeAreaInsetPixels {
        generation: 0,
        observed: false,
        ..default()
    }));
    let provider_pixels = Arc::clone(&pixels);
    app.insert_resource(SafeAreaProvider::new(move || {
        *provider_pixels.lock().expect("safe area pixels")
    }));
    app.add_plugins(SafeAreaPlugin);
    settle_setup_app(&mut app);

    let frame = single_entity::<SetupSafeFrame>(app.world_mut());
    assert_eq!(
        app.world().entity(frame).get::<Visibility>().copied(),
        Some(Visibility::Hidden)
    );
    let overlay = open_privacy_doc_modal(&mut app);
    let safe_frame = child_with_component::<SetupOverlaySafeFrame>(app.world_mut(), overlay);
    assert_eq!(
        app.world().get::<Visibility>(safe_frame).copied(),
        Some(Visibility::Hidden)
    );

    *pixels.lock().expect("safe area pixels") = SafeAreaInsetPixels {
        structural_top: 12.0,
        structural_right: 24.0,
        structural_bottom: 36.0,
        structural_left: 48.0,
        generation: 1,
        observed: true,
        ..default()
    };
    settle_setup_app(&mut app);

    assert_eq!(
        app.world().entity(frame).get::<Visibility>().copied(),
        Some(Visibility::Inherited)
    );
    let container = single_entity::<SetupContainer>(app.world_mut());
    let children = direct_children(app.world_mut(), container);
    assert_eq!(
        app.world().get::<Node>(children[0]).expect("top spacer").height,
        Val::Px(12.0)
    );
    assert_eq!(
        app.world().get::<Node>(children[1]).expect("safe frame").padding.left,
        Val::Px(48.0)
    );
    assert_eq!(
        app.world().get::<Node>(children[1]).expect("safe frame").padding.right,
        Val::Px(24.0)
    );
    assert_eq!(
        app.world().get::<Node>(children[2]).expect("bottom spacer").height,
        Val::Px(36.0)
    );
    let safe_node = app.world().get::<Node>(safe_frame).expect("overlay safe frame");
    assert_eq!(
        app.world().get::<Visibility>(safe_frame).copied(),
        Some(Visibility::Inherited)
    );
    assert_eq!(safe_node.padding.left, Val::Px(72.0));
    assert_eq!(safe_node.padding.right, Val::Px(48.0));
    assert_eq!(safe_node.padding.top, Val::Px(36.0));
    assert_eq!(safe_node.padding.bottom, Val::Px(60.0));
}

#[test]
fn setup_to_activated_uses_same_safe_area_and_cleans_setup_shell() {
    let pixels = Arc::new(Mutex::new(SafeAreaInsetPixels {
        generation: 0,
        observed: false,
        ..default()
    }));
    let mut app = setup_to_main_test_app(Arc::clone(&pixels));

    settle_setup_app(&mut app);
    let setup_frame = single_entity::<SetupSafeFrame>(app.world_mut());
    assert_eq!(
        app.world().entity(setup_frame).get::<Visibility>().copied(),
        Some(Visibility::Hidden)
    );

    *pixels.lock().expect("safe area pixels") = SafeAreaInsetPixels {
        structural_top: 12.0,
        structural_right: 24.0,
        structural_bottom: 36.0,
        structural_left: 48.0,
        generation: 1,
        observed: true,
        ..default()
    };
    settle_setup_app(&mut app);

    assert_eq!(
        app.world().entity(setup_frame).get::<Visibility>().copied(),
        Some(Visibility::Inherited)
    );
    let setup_container = single_entity::<SetupContainer>(app.world_mut());
    let setup_children = direct_children(app.world_mut(), setup_container);
    assert_eq!(
        app.world()
            .get::<Node>(setup_children[0])
            .expect("setup top spacer")
            .height,
        Val::Px(12.0)
    );
    assert_eq!(
        app.world()
            .get::<Node>(setup_children[1])
            .expect("setup safe frame")
            .padding
            .left,
        Val::Px(48.0)
    );
    assert_eq!(
        app.world()
            .get::<Node>(setup_children[1])
            .expect("setup safe frame")
            .padding
            .right,
        Val::Px(24.0)
    );
    assert_eq!(
        app.world()
            .get::<Node>(setup_children[2])
            .expect("setup bottom spacer")
            .height,
        Val::Px(36.0)
    );

    let overlay = open_privacy_doc_modal(&mut app);
    assert!(app.world().get::<SetupDocModalOverlay>(overlay).is_some());

    app.world_mut()
        .resource_mut::<NextState<GuiLifecycleState>>()
        .set(GuiLifecycleState::Activated);
    app.update();

    assert_eq!(
        app.world().resource::<State<GuiLifecycleState>>().get(),
        &GuiLifecycleState::Activated
    );
    assert_eq!(count_entities::<SetupContainer>(app.world_mut()), 0);
    assert_eq!(count_entities::<SetupOverlayHost>(app.world_mut()), 0);
    assert_eq!(count_entities::<SetupDocModalOverlay>(app.world_mut()), 0);

    // Main content now mounts through the router; the lifecycle owns setup cleanup.
    crate::router_setup::test_support::push_page_fixture(app.world_mut(), crate::router_setup::R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let frame = single_entity::<crate::ui::layout::ShellSafeAreaFrame>(app.world_mut());
    let root = app
        .world()
        .get::<ChildOf>(frame)
        .expect("main safe frame belongs to its shell")
        .parent();
    let root_children = direct_children(app.world_mut(), root);

    let top = root_children
        .iter()
        .copied()
        .find(|entity| app.world().get::<SafeAreaTopSpacer>(*entity).is_some())
        .expect("main top spacer");
    let frame = root_children
        .iter()
        .copied()
        .find(|entity| app.world().get::<SafeAreaFrame>(*entity).is_some())
        .expect("main safe frame");
    let bottom = root_children
        .iter()
        .copied()
        .find(|entity| app.world().get::<SafeAreaBottomSpacer>(*entity).is_some())
        .expect("main bottom spacer");
    assert!(app.world().get::<SafeAreaTopSpacer>(top).is_some());
    assert!(app.world().get::<SafeAreaFrame>(frame).is_some());
    assert!(app.world().get::<SafeAreaBottomSpacer>(bottom).is_some());
    assert_eq!(
        app.world().get::<Node>(top).expect("main top spacer").height,
        Val::Px(12.0)
    );
    let frame_node = app.world().get::<Node>(frame).expect("main safe frame");
    assert_eq!(frame_node.padding.left, Val::Px(48.0));
    assert_eq!(frame_node.padding.right, Val::Px(24.0));
    assert_eq!(
        app.world().get::<Visibility>(frame).copied(),
        Some(Visibility::Inherited)
    );
    assert_eq!(
        app.world().get::<Node>(bottom).expect("main bottom spacer").height,
        Val::Px(36.0)
    );
}

#[test]
fn system_name_read_uses_platform_permission_requirements() {
    let mut state = SetupWizardState::default();

    assert!(bluetooth_name_read_enabled(&state));

    let mut record = SetupPermissionState::new(SetupPermissionKind::BluetoothConnect, "test-session".to_string());
    record.user_intent = SetupPermissionIntent::Allow;
    record.platform_status = SetupPlatformPermissionStatus::Granted;
    record.effective_status = SetupPermissionEffectiveStatus::Satisfied;
    state
        .permission_records
        .insert(SetupPermissionKind::BluetoothConnect, record);

    assert!(bluetooth_name_read_enabled(&state));
}

#[test]
fn applying_identity_name_overwrites_current_input_value() {
    let mut app = App::new();
    let input = app
        .world_mut()
        .spawn((IdentityNameInput, TextInputValue("old name".to_string())))
        .id();

    apply_identity_name_to_inputs(app.world_mut(), "new name".to_string());

    assert_eq!(app.world().entity(input).get::<TextInputValue>().unwrap().0, "new name");
}

#[test]
fn setup_breakpoint_change_keeps_the_name_field_and_open_document() {
    let mut app = setup_test_app(SafeAreaInsets::default());
    settle_setup_app(&mut app);
    let input = single_entity::<IdentityNameInput>(app.world_mut());
    app.world_mut().get_mut::<TextInputValue>(input).unwrap().0 = "Room draft".into();
    let overlay = open_privacy_doc_modal(&mut app);

    app.insert_resource(ViewportSize::Large);
    settle_setup_app(&mut app);

    assert_eq!(single_entity::<IdentityNameInput>(app.world_mut()), input);
    assert_eq!(app.world().get::<TextInputValue>(input).unwrap().0, "Room draft");
    assert_eq!(single_entity::<SetupDocModalOverlay>(app.world_mut()), overlay);
}

#[test]
fn license_terms_open_and_close_without_submitting_setup() {
    let mut app = setup_test_app(SafeAreaInsets::default());
    // The production dismiss path defers destruction to AsyncTaskPlugin's next frame.
    app.add_plugins(AsyncTaskPlugin);
    settle_setup_app(&mut app);
    app.world_mut().resource_mut::<SetupWizardState>().language = Some("zh-CN".into());
    settle_setup_app(&mut app);
    let button = find_button_with_text(app.world_mut(), "使用条款");
    app.world_mut().trigger(TapActivate { entity: button });
    settle_setup_app(&mut app);
    assert_eq!(count_entities::<SetupDocModalOverlay>(app.world_mut()), 1);
    let overlay = single_entity::<SetupDocModalOverlay>(app.world_mut());
    assert!(descendants(app.world_mut(), overlay).into_iter().any(|entity| {
        app.world()
            .get::<Text>(entity)
            .is_some_and(|text| text.0.contains("本版本的新限制不追溯缩减"))
    }));
    app.world_mut().trigger(DismissSetupDocModal);
    settle_setup_app(&mut app);
    assert_eq!(count_entities::<SetupDocModalOverlay>(app.world_mut()), 0);
    assert!(matches!(
        app.world().resource::<SetupPhaseResource>().phase,
        SetupPhase::Ready
    ));
    assert!(!app.world().resource::<SetupSubmissionGate>().in_flight);
}

#[derive(Resource, Default)]
struct CapturedLicenseTasks(Vec<crate::plugin::AsyncTask>);

#[tokio::test]
async fn license_consent_submits_one_valid_name_and_agreement() {
    use lianyin_share::structs::bootstrap::{BootstrapCommand, BootstrapResponse};

    let mut app = setup_test_app(SafeAreaInsets::default());
    app.init_resource::<CapturedLicenseTasks>().add_observer(
        |mut event: On<AsyncTask>, mut tasks: ResMut<CapturedLicenseTasks>| {
            if let Some(task) = event.0.take() {
                tasks.0.push(AsyncTask(Some(task)));
            }
        },
    );
    app.world_mut().resource_mut::<SetupWizardState>().language = Some("zh-CN".into());
    settle_setup_app(&mut app);
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    app.insert_resource(BootstrapClientResource(BootstrapClient::new(tx, Arc::default())));
    let input = single_entity::<IdentityNameInput>(app.world_mut());
    app.world_mut().get_mut::<TextInputValue>(input).unwrap().0 = "Living room".into();
    let button = single_entity::<SaveContinueMarker>(app.world_mut());
    for _ in 0..2 {
        app.world_mut().trigger(TapActivate { entity: button });
    }
    app.world_mut().flush();
    let mut captured = std::mem::take(&mut app.world_mut().resource_mut::<CapturedLicenseTasks>().0);
    assert_eq!(captured.len(), 1);
    let task = captured.pop().unwrap().0.take().unwrap();
    let responder = tokio::spawn(async move {
        let (command, reply) = rx.recv().await.unwrap();
        assert!(matches!(command, BootstrapCommand::SetDisplayName { name } if name == "Living room"));
        reply.send(Ok(BootstrapResponse::Unit)).unwrap();
        let (command, reply) = rx.recv().await.unwrap();
        assert!(matches!(command, BootstrapCommand::SetLanguage { lang } if lang == "zh-CN"));
        reply.send(Ok(BootstrapResponse::Unit)).unwrap();
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        {
            let (command, reply) = rx.recv().await.unwrap();
            assert!(matches!(
                command,
                BootstrapCommand::SavePermissionDecision {
                    kind: SetupPermissionKind::LocalNetwork,
                    ..
                }
            ));
            reply.send(Ok(BootstrapResponse::PermissionSaved)).unwrap();
        }
        let (command, reply) = rx.recv().await.unwrap();
        assert!(matches!(
            command,
            BootstrapCommand::SaveSharingPreference { enabled: true }
        ));
        reply.send(Ok(BootstrapResponse::Unit)).unwrap();
        let (command, reply) = rx.recv().await.unwrap();
        assert!(
            matches!(command, BootstrapCommand::FinishAndActivate { accepted_license_version: Some(version) }
            if version == lianyin_share::license::LICENSE_VERSION)
        );
        reply.send(Ok(BootstrapResponse::ActivationSubmitted)).unwrap();
    });
    let (ivk_tx, _unused) = tokio::sync::mpsc::channel(1);
    let mut queue = task(crate::invoke_sender::InvokeSender { ivk_tx }).await.unwrap();
    responder.await.unwrap();
    queue.apply(app.world_mut());
    assert_eq!(
        app.world().resource::<SetupPhaseResource>().phase,
        SetupPhase::Activating
    );
    assert_eq!(
        app.world().resource::<SetupPhaseResource>().generation,
        app.world()
            .resource::<crate::ui::view::post_activation_guide::PostActivationGuideRequested>()
            .activation_generation,
    );
}

#[test]
fn identity_name_suggestion_preserves_edits_and_departed_pages() {
    for (edited, departed) in [(false, false), (true, false), (false, true)] {
        let mut world = World::new();
        let input = world.spawn((IdentityNameInput, TextInputValue("default".into()))).id();
        world.insert_resource(SetupWizardState {
            display_name: "default".into(),
            pending_identity_name: Some((input, "default".into())),
            ..default()
        });
        if edited {
            world.get_mut::<TextInputValue>(input).unwrap().0 = "My name".into();
        }
        if departed {
            world.despawn(input);
        }
        apply_identity_name_suggestion(&mut world, "System name".into());
        let expected = if edited {
            "My name"
        } else if departed {
            "default"
        } else {
            "System name"
        };
        assert_eq!(
            world.resource::<SetupWizardState>().display_name,
            if edited || departed { "default" } else { expected }
        );
        if !departed {
            assert_eq!(world.get::<TextInputValue>(input).unwrap().0, expected);
        }
        assert!(world.resource::<SetupWizardState>().pending_identity_name.is_none());
    }
}

#[cfg(not(target_os = "android"))]
#[test]
fn identity_automatic_name_is_once_per_session_and_keeps_existing_names() {
    let mut state = SetupWizardState::default();
    let mut permission = SetupPermissionState::new(SetupPermissionKind::BluetoothConnect, "test".into());
    permission.effective_status = SetupPermissionEffectiveStatus::Satisfied;
    state
        .permission_records
        .insert(SetupPermissionKind::BluetoothConnect, permission);
    assert!(begin_automatic_identity_name(&mut state));
    assert!(!begin_automatic_identity_name(&mut state));
    state.identity_name_attempted = false;
    state.display_name = "My speaker".into();
    assert!(!begin_automatic_identity_name(&mut state));
    state.display_name = lianyin_share::default_setup_display_name();
    state.snapshot = Some(lianyin_share::structs::bootstrap::SetupSnapshot {
        setup_session_id: "test".into(),
        setup_state: Default::default(),
        language: None,
        display_name: state.display_name.clone(),
        display_name_source: lianyin_share::structs::identity::DisplayNameSource::UserDefined,
        permissions: vec![],
        sharing_enabled: false,
        listen_port: 0,
        listen_port_auto: true,
    });
    assert!(
        !begin_automatic_identity_name(&mut state),
        "user can choose even the default text"
    );
    state.snapshot.as_mut().unwrap().display_name_source =
        lianyin_share::structs::identity::DisplayNameSource::Bootstrap;
    assert!(
        begin_automatic_identity_name(&mut state),
        "nonempty bootstrap default is replaced"
    );
}
