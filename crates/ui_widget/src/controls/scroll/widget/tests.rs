use super::*;
use bevy::{
    app::{HierarchyPropagatePlugin, PostUpdate, PropagateSet, TaskPoolPlugin},
    camera::{ComputedCameraValues, NormalizedRenderTarget, RenderTargetInfo},
    picking::{
        Pickable,
        backend::HitData,
        events::{Pointer, PointerDrag, PointerDragStart},
        pointer::{Location, PointerButton, PointerId},
    },
    prelude::*,
    text::{FontCx, ScaleCx, TextPipeline},
    ui::{UiRoots, UiSystems, update::propagate_ui_target_cameras},
    ui_widgets::ScrollbarPlugin,
    window::WindowRef,
};

// Run real UI layout and the upstream thumb layout without a window, GPU or user data.
fn layout_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        TaskPoolPlugin::default(),
        HierarchyPropagatePlugin::<ComputedUiTargetCamera>::new(PostUpdate),
        HierarchyPropagatePlugin::<ComputedUiRenderTargetInfo>::new(PostUpdate),
        ScrollbarPlugin,
    ))
    .init_resource::<UiScale>()
    .init_resource::<UiRoots>()
    .init_resource::<bevy::transform::StaticTransformOptimizations>()
    .init_resource::<bevy::text::RemSize>()
    .init_resource::<TextPipeline>()
    .init_resource::<FontCx>()
    .init_resource::<ScaleCx>()
    .add_systems(PostUpdate, propagate_ui_target_cameras.before(UiSystems::Layout))
    .add_systems(
        PostUpdate,
        super::super::show_overflow_scrollbars.after(UiSystems::Layout),
    )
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
    )
    .configure_sets(
        PostUpdate,
        (
            PropagateSet::<ComputedUiTargetCamera>::default(),
            PropagateSet::<ComputedUiRenderTargetInfo>::default(),
        )
            .after(propagate_ui_target_cameras)
            .before(UiSystems::Layout),
    );
    app.world_mut().spawn((
        Camera2d,
        Camera {
            computed: ComputedCameraValues {
                target_info: Some(RenderTargetInfo {
                    physical_size: UVec2::new(100, 200),
                    scale_factor: 1.0,
                }),
                ..default()
            },
            ..default()
        },
    ));
    app
}

#[test]
fn wide_thumb_expands_drag_hit_without_widening_visible_bar_or_track() {
    let mut app = layout_app();
    let frame = app.world_mut().spawn(scroll_viewport_frame()).id();
    app.world_mut().get_mut::<Node>(frame).unwrap().height = Val::Px(200.0);
    let target = app
        .world_mut()
        .spawn((
            ChildOf(frame),
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                overflow: Overflow::scroll_y(),
                ..default()
            },
            ScrollPosition::default(),
            children![Node {
                width: Val::Percent(100.0),
                height: Val::Px(1000.0),
                flex_shrink: 0.0,
                ..default()
            }],
        ))
        .id();
    let bar = app.world_mut().spawn((ChildOf(frame), scrollbar(target))).id();
    app.update();
    app.update();

    let world = app.world_mut();
    assert_eq!(world.get::<Visibility>(bar), Some(&Visibility::Inherited));
    let (thumb, thumb_node, thumb_transform) = world
        .query_filtered::<(Entity, &ComputedNode, &UiGlobalTransform), With<ScrollbarThumb>>()
        .single(world)
        .unwrap();
    assert_eq!(world.get::<ComputedNode>(target).unwrap().size().x, 100.0);
    assert_eq!(thumb_node.size(), Vec2::new(24.0, 40.0));
    // The visible bar stays at x=90..97, while its drag target extends to x=73.
    let visible = thumb_node.padding_box();
    assert_eq!(visible.size().x, 7.0);
    assert_eq!(thumb_transform.affine().transform_point2(visible.min).x, 90.0);
    assert_eq!(thumb_transform.affine().transform_point2(visible.max).x, 97.0);
    assert!(thumb_node.contains_point(*thumb_transform, Vec2::new(80.0, 20.0)));
    assert!(!thumb_node.contains_point(*thumb_transform, Vec2::new(72.0, 20.0)));
    assert!(!thumb_node.contains_point(*thumb_transform, Vec2::new(80.0, 100.0)));
    // The wide frame must not intercept the list beside the thumb.
    assert_eq!(*world.get::<Pickable>(bar).unwrap(), Pickable::IGNORE);
    let mut tracks = world.query_filtered::<(Entity, &ComputedNode, &UiGlobalTransform), With<Scrollbar>>();
    let (_, track, transform) = tracks.iter(world).find(|(entity, _, _)| *entity != bar).unwrap();
    assert!(!track.contains_point(*transform, Vec2::new(80.0, 100.0)));
    assert!(track.contains_point(*transform, Vec2::new(94.0, 100.0)));

    let window = world.spawn_empty().id();
    let location = Location {
        target: NormalizedRenderTarget::Window(WindowRef::Entity(window).normalize(None).unwrap()),
        position: Vec2::new(80.0, 20.0),
    };
    world.trigger(PointerDragStart {
        pointer: Pointer::new(PointerId::Touch(1), location.clone()),
        entity: thumb,
        button: PointerButton::Primary,
        hit: HitData::new(window, 0.0, None, None),
    });
    world.trigger(PointerDrag {
        pointer: Pointer::new(PointerId::Touch(1), location),
        entity: thumb,
        button: PointerButton::Primary,
        distance: Vec2::new(0.0, 20.0),
        delta: Vec2::new(0.0, 20.0),
    });
    assert_eq!(world.get::<ScrollPosition>(target).unwrap().y, 100.0);
}

#[test]
fn scrollbar_follows_overflow_as_content_changes() {
    let mut app = layout_app();
    let target = app
        .world_mut()
        .spawn(Node {
            width: Val::Px(100.0),
            height: Val::Px(200.0),
            overflow: Overflow::scroll_y(),
            ..default()
        })
        .id();
    let content = app
        .world_mut()
        .spawn((
            ChildOf(target),
            Node {
                width: Val::Percent(100.0),
                flex_shrink: 0.0,
                height: Val::Px(200.0),
                ..default()
            },
        ))
        .id();
    let bar = app.world_mut().spawn(scrollbar(target)).id();
    for (height, expected) in [
        (200.0, Visibility::Hidden),
        (240.0, Visibility::Inherited),
        (180.0, Visibility::Hidden),
    ] {
        app.world_mut().get_mut::<Node>(content).unwrap().height = Val::Px(height);
        app.update();
        assert_eq!(
            app.world().get::<ComputedNode>(target).unwrap().content_size().y,
            height
        );
        assert_eq!(app.world().get::<Visibility>(bar), Some(&expected));
    }
}
