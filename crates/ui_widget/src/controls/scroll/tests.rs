use super::{EnhancedScroll, ScrollPlugin, SmoothScroll};
use crate::{PooledListBundle, PooledListPlugin, ScrollPooledListToIndex};
use bevy::{
    input::{
        mouse::MouseScrollUnit,
        touch::{TouchInput, TouchPhase},
    },
    picking::{backend::HitData, hover::HoverMap, pointer::PointerId},
    prelude::*,
};

fn app() -> App {
    let mut app = App::new();
    app.init_resource::<Time>()
        .init_resource::<HoverMap>()
        .add_message::<TouchInput>()
        .add_plugins((ScrollPlugin, PooledListPlugin));
    app
}
fn list(app: &mut App, viewport: f32) -> Entity {
    app.world_mut()
        .spawn((
            PooledListBundle::new(50, 100., 0.),
            EnhancedScroll,
            Node {
                overflow: Overflow::scroll_y(),
                ..default()
            },
            ComputedNode {
                size: Vec2::new(320., viewport),
                content_size: Vec2::new(320., 5000.),
                inverse_scale_factor: 1.,
                ..default()
            },
        ))
        .id()
}
#[test]
fn resolved_virtual_index_takes_over_queued_wheel_motion() {
    let mut app = app();
    let list = list(&mut app, 200.);
    app.world_mut().entity_mut(list).insert(SmoothScroll);
    app.world_mut().trigger(crate::Scroll {
        entity: list,
        delta: Vec2::new(0., 60.),
        original_delta: Vec2::new(0., 60.),
        unit: MouseScrollUnit::Line,
        source: crate::ScrollSource::Wheel,
    });
    app.world_mut().flush();
    app.world_mut().trigger(ScrollPooledListToIndex {
        list_entity: list,
        index: 8,
    });
    app.world_mut().flush();
    app.update();
    app.world_mut()
        .resource_mut::<Time>()
        .advance_by(std::time::Duration::from_millis(300));
    app.update();
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 800.);
}
#[test]
fn touch_press_cancels_waiting_virtual_navigation_before_slop() {
    let mut app = app();
    let list = list(&mut app, 0.);
    app.world_mut().trigger(ScrollPooledListToIndex {
        list_entity: list,
        index: 8,
    });
    app.world_mut().flush();
    app.update();
    app.world_mut()
        .resource_mut::<HoverMap>()
        .entry(PointerId::Touch(4))
        .or_default()
        .insert(list, HitData::new(Entity::PLACEHOLDER, 0., None, None));
    app.world_mut().write_message(TouchInput {
        phase: TouchPhase::Started,
        position: Vec2::ZERO,
        window: Entity::PLACEHOLDER,
        force: None,
        id: 4,
    });
    app.update();
    app.world_mut().get_mut::<ComputedNode>(list).unwrap().size.y = 200.;
    app.update();
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 0.);
}

#[test]
fn self_owned_growth_navigation_waits_for_layout() {
    let mut app = app();
    app.init_resource::<bevy::text::RemSize>()
        .init_resource::<bevy::ui::UiRoots>()
        .init_resource::<bevy::transform::StaticTransformOptimizations>()
        .init_resource::<bevy::text::FontCx>()
        .add_systems(
            PostUpdate,
            (
                bevy::ui::clear_transient_dirty_flags,
                bevy::ui::update_ui_roots,
                bevy::ui::sync_taffy_styles_with_nodes,
                bevy::ui::mark_dirty_ui_trees,
                bevy::ui::ui_layout_system,
                bevy::ui::update_computed_nodes,
                bevy::ui::update_border_radius,
            )
                .chain()
                .in_set(bevy::ui::UiSystems::Layout),
        );
    let list = app
        .world_mut()
        .spawn((
            PooledListBundle::new(10, 100., 0.),
            EnhancedScroll,
            Node {
                width: Val::Px(320.),
                height: Val::Px(200.),
                overflow: Overflow::scroll(),
                scrollbar_width: 12.,
                ..default()
            },
        ))
        .id();
    app.update();
    app.update();
    app.world_mut().get_mut::<crate::PooledList>(list).unwrap().total_count = 20;
    app.world_mut().trigger(ScrollPooledListToIndex {
        list_entity: list,
        index: 14,
    });
    app.update();
    app.update();
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 1400.);
    assert_eq!(app.world().get::<ComputedNode>(list).unwrap().scroll_position.y, 1400.);
    app.world_mut().trigger(ScrollPooledListToIndex {
        list_entity: list,
        index: 19,
    });
    app.update();
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 1812.);
    assert_eq!(app.world().get::<ComputedNode>(list).unwrap().scroll_position.y, 1812.);
}

// T2: public slider scene + native slider observers + raw touch Scroll input.
// Layout/hit testing is supplied in memory; value and scroll consumers are real.
#[cfg(feature = "design-system")]
#[test]
fn design_slider_captures_touch_without_scrolling_its_parent_and_releases_it() {
    use crate::design_system::{self as ds, DesignSystemPlugin};
    use bevy::{
        asset::AssetPlugin,
        camera::NormalizedRenderTarget,
        input::InputPlugin,
        input_focus::InputFocusPlugin,
        picking::{
            events::{Pointer, PointerDrag, PointerDragEnd, PointerDragStart, PointerPress},
            pointer::{Location, PointerButton},
        },
        ui::{ComputedUiRenderTargetInfo, UiGlobalTransform},
        ui_widgets::{SliderPlugin, SliderValue},
        window::WindowPlugin,
    };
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
        DesignSystemPlugin,
        ScrollPlugin,
    ))
    .init_resource::<HoverMap>()
    .init_resource::<bevy::ui::UiScale>()
    .init_resource::<bevy::picking::hover::PointerCaptureMap>();
    let parent = list(&mut app, 200.);
    let slider = app.world_mut().spawn_scene(ds::slider(20., 0., 100.)).unwrap().id();
    app.world_mut().entity_mut(slider).insert((
        ChildOf(parent),
        ComputedNode {
            size: Vec2::new(100., 20.),
            inverse_scale_factor: 1.,
            ..default()
        },
        UiGlobalTransform::default(),
        ComputedUiRenderTargetInfo::default(),
    ));
    let pointer = |pos| {
        Pointer::new(
            PointerId::Touch(4),
            Location {
                target: NormalizedRenderTarget::None {
                    width: 320,
                    height: 200,
                },
                position: pos,
            },
        )
    };
    let hit = || HitData::new(parent, 0., None, None);
    let touch = |phase, pos| TouchInput {
        phase,
        position: pos,
        window: Entity::PLACEHOLDER,
        force: None,
        id: 4,
    };
    app.finish();
    app.cleanup();
    app.update();
    app.world_mut()
        .resource_mut::<HoverMap>()
        .entry(PointerId::Touch(4))
        .or_default()
        .insert(slider, hit());
    app.world_mut().trigger(PointerPress {
        entity: slider,
        pointer: pointer(Vec2::ZERO),
        button: PointerButton::Primary,
        hit: hit(),
        count: 1,
    });
    app.world_mut().flush();
    app.world_mut().write_message(touch(TouchPhase::Started, Vec2::ZERO));
    app.update();
    let distance = Vec2::new(20., -80.);
    app.world_mut().trigger(PointerDragStart {
        entity: slider,
        pointer: pointer(distance),
        button: PointerButton::Primary,
        hit: hit(),
    });
    app.world_mut().trigger(PointerDrag {
        entity: slider,
        pointer: pointer(distance),
        button: PointerButton::Primary,
        distance,
        delta: distance,
    });
    app.world_mut().flush();
    app.world_mut().write_message(touch(TouchPhase::Moved, distance));
    app.update();
    assert_ne!(
        app.world().get::<SliderValue>(slider).unwrap().0,
        20.,
        "native value must actually change"
    );
    assert_eq!(
        app.world().get::<ScrollPosition>(parent).unwrap().y,
        0.,
        "slider must own its touch"
    );
    app.world_mut().trigger(PointerDragEnd {
        entity: slider,
        pointer: pointer(distance),
        button: PointerButton::Primary,
        distance,
    });
    app.world_mut().flush();
    app.world_mut().write_message(touch(TouchPhase::Ended, distance));
    app.update();
    app.world_mut()
        .resource_mut::<HoverMap>()
        .entry(PointerId::Touch(4))
        .or_default()
        .clear();
    app.world_mut()
        .resource_mut::<HoverMap>()
        .entry(PointerId::Touch(4))
        .or_default()
        .insert(parent, hit());
    app.world_mut().write_message(touch(TouchPhase::Started, Vec2::ZERO));
    app.update();
    app.world_mut()
        .write_message(touch(TouchPhase::Moved, Vec2::new(0., -80.)));
    app.update();
    assert!(
        app.world().get::<ScrollPosition>(parent).unwrap().y > 0.,
        "ordinary scrolling resumes"
    );
}
