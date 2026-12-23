//! T2/default: packaged SVG -> actual dependency loader/raster queue -> ImageNode.
//! Physical UI geometry is supplied at this boundary; no window, GPU or user files.
use bevy::{prelude::*, ui::ComputedNode};
use bevy_resvg::prelude::*;
use std::time::{Duration, Instant};

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin {
            file_path: concat!(env!("CARGO_MANIFEST_DIR"), "/assets").into(),
            ..default()
        },
        SvgPlugin,
    ))
    .init_asset::<Image>();
    app.finish();
    app.cleanup();
    app
}

fn load(app: &mut App, file: &str) -> Handle<SvgAsset> {
    let handle = app
        .world()
        .resource::<AssetServer>()
        .load_builder()
        .with_settings::<SvgAssetLoaderSettings>(|settings| {
            settings.options.style_sheet = Some("svg { color: white; }".into());
        })
        .load(format!("icons/{file}"));
    until(app, |world| world.resource::<Assets<SvgAsset>>().contains(&handle));
    handle
}

fn icon(app: &mut App, handle: Handle<SvgAsset>, size: f32) -> Entity {
    app.world_mut()
        .spawn((
            UiSvg(handle),
            SvgSize::auto(),
            SvgColor(Color::WHITE),
            Node {
                width: px(size),
                height: px(size),
                ..default()
            },
            ComputedNode {
                size: Vec2::splat(size),
                ..default()
            },
            InheritedVisibility::VISIBLE,
        ))
        .id()
}

fn until(app: &mut App, ready: impl Fn(&World) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !ready(app.world()) {
        app.update();
        assert!(
            Instant::now() < deadline,
            "SVG loader/raster did not reach the required image state"
        );
        std::thread::yield_now();
    }
}

fn image(world: &World, entity: Entity) -> Option<&Image> {
    world
        .resource::<Assets<Image>>()
        .get(&world.get::<ImageNode>(entity)?.image)
}

#[test]
fn svg_renderer_auto_matches_physical_ui_geometry() {
    let mut app = app();
    let handle = load(&mut app, "heart.svg");
    let icons = [12., 24., 48., 96.].map(|size| (icon(&mut app, handle.clone(), size), size as u32));
    until(&mut app, |world| {
        icons
            .iter()
            .all(|(entity, size)| image(world, *entity).is_some_and(|image| image.width() == *size))
    });
    let resized = icons[3].0;
    app.world_mut().get_mut::<ComputedNode>(resized).unwrap().size = Vec2::splat(15.);
    until(&mut app, |world| {
        image(world, resized).is_some_and(|image| image.width() == 15)
    });
    app.world_mut()
        .entity_mut(resized)
        .insert(UiGlobalTransform::from_scale(Vec2::splat(2.)));
    until(&mut app, |world| {
        image(world, resized).is_some_and(|image| image.width() == 30)
    });
}

#[test]
fn svg_renderer_loads_every_registered_icon_with_visible_content() {
    let mut app = app();
    let handles = super::REGISTERED_ICON_FILENAMES
        .iter()
        .map(|file| {
            ui_widget::icon::load(
                app.world().resource::<AssetServer>().load_builder(),
                format!("icons/{file}"),
            )
        })
        .collect::<Vec<_>>();
    let icons = handles
        .into_iter()
        .map(|handle| icon(&mut app, handle, 24.))
        .collect::<Vec<_>>();
    until(&mut app, |world| {
        icons.iter().all(|entity| image(world, *entity).is_some())
    });
    for (entity, file) in icons.into_iter().zip(super::REGISTERED_ICON_FILENAMES) {
        let image = image(app.world(), entity).unwrap();
        assert!(
            image.data.as_ref().unwrap().chunks_exact(4).any(|pixel| pixel[3] > 0),
            "{file} must contain visible SVG geometry"
        );
    }
}

#[test]
fn svg_renderer_preserves_horizontal_and_vertical_strokes() {
    let mut app = app();
    let handle = load(&mut app, "arrows-up-from-line.svg");
    let entity = icon(&mut app, handle, 24.);
    until(&mut app, |world| image(world, entity).is_some());
    let data = image(app.world(), entity).unwrap().data.as_ref().unwrap();
    assert!(
        data[(7 * 24 + 10) * 4 + 3] > 200,
        "the customized sequential-play icon must retain its horizontal shaft"
    );
}

#[test]
fn svg_renderer_outputs_straight_srgb_antialiased_edges() {
    use bevy::render::render_resource::TextureFormat;
    let mut app = app();
    let handle = load(&mut app, "heart.svg");
    let entity = icon(&mut app, handle, 24.);
    until(&mut app, |world| image(world, entity).is_some());
    let image = image(app.world(), entity).unwrap();
    assert_eq!(image.texture_descriptor.format, TextureFormat::Rgba8UnormSrgb);
    let edge = image
        .data
        .as_ref()
        .unwrap()
        .chunks_exact(4)
        .find(|p| p[3] > 0 && p[3] < 255)
        .unwrap();
    assert_eq!(
        &edge[..3],
        &[255, 255, 255],
        "ImageNode expects straight alpha, not coverage multiplied into RGB twice"
    );
}

#[test]
fn svg_renderer_landing_uses_latest_tint_and_hot_color_reuses_image() {
    let mut app = app();
    let handle = load(&mut app, "heart.svg");
    let entity = icon(&mut app, handle, 24.);
    app.world_mut().run_schedule(PostUpdate);
    assert!(
        app.world().get::<ImageNode>(entity).is_none(),
        "the first post-layout pass queues work after the apply stage"
    );
    let cyan = Color::srgb(0.1, 0.8, 1.);
    app.world_mut().get_mut::<SvgColor>(entity).unwrap().0 = cyan;
    // Complete the already queued work without another Update color-sync pass.
    let deadline = Instant::now() + Duration::from_secs(2);
    while image(app.world(), entity).is_none() {
        app.world_mut().run_schedule(PostUpdate);
        assert!(Instant::now() < deadline, "initial SVG raster must complete");
        std::thread::yield_now();
    }
    let node = app.world().get::<ImageNode>(entity).unwrap();
    assert_eq!(
        node.color, cyan,
        "an async raster must not restore its captured old color"
    );
    let handle = node.image.clone();
    app.world_mut().get_mut::<SvgColor>(entity).unwrap().0 = Color::WHITE;
    app.update();
    let node = app.world().get::<ImageNode>(entity).unwrap();
    assert_eq!(node.color, Color::WHITE);
    assert_eq!(
        node.image, handle,
        "hot color changes must not re-rasterize or replace the texture"
    );
}

fn has_plus_stroke(world: &World, entity: Entity) -> bool {
    image(world, entity)
        .and_then(|image| image.data.as_ref())
        .is_some_and(|data| data[(6 * 24 + 12) * 4 + 3] > 200)
}

#[test]
fn svg_renderer_same_size_handle_change_replaces_visible_pixels() {
    let mut app = app();
    let minus = load(&mut app, "minus.svg");
    let plus = load(&mut app, "plus.svg");
    let entity = icon(&mut app, minus, 24.);
    until(&mut app, |world| image(world, entity).is_some());
    assert!(!has_plus_stroke(app.world(), entity));
    app.world_mut().get_mut::<UiSvg>(entity).unwrap().0 = plus;
    until(&mut app, |world| has_plus_stroke(world, entity));
}

#[test]
fn svg_renderer_modified_asset_before_initial_landing_keeps_latest_pixels() {
    let mut app = app();
    let minus = load(&mut app, "minus.svg");
    let plus = load(&mut app, "plus.svg");
    let entity = icon(&mut app, minus.clone(), 24.);
    // Apply runs before UI requests: this pass queues the old tree without
    // installing it, even if the worker finishes immediately.
    app.world_mut().run_schedule(PostUpdate);
    assert!(app.world().get::<ImageNode>(entity).is_none());
    let replacement = app
        .world_mut()
        .resource_mut::<Assets<SvgAsset>>()
        .remove(plus.id())
        .unwrap();
    app.world_mut()
        .resource_mut::<Assets<SvgAsset>>()
        .insert(minus.id(), replacement)
        .unwrap();
    app.world_mut()
        .write_message(AssetEvent::<SvgAsset>::Modified { id: minus.id() });
    app.world_mut().run_schedule(Update);
    // The update notification has been consumed before ImageNode exists.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !has_plus_stroke(app.world(), entity) {
        app.world_mut().run_schedule(PostUpdate);
        assert!(
            Instant::now() < deadline,
            "a stale initial raster must not consume the content update"
        );
        std::thread::yield_now();
    }
}
