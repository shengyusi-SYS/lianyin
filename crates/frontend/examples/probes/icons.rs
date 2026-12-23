//! SVG quality probe using only packaged icons, native UI and the existing BRP.
use bevy::{
    prelude::*,
    remote::{BrpResult, RemoteMethodSystemId, RemoteMethods},
};
use bevy_resvg::prelude as candidate;

use serde_json::{Value, json};

pub(super) fn run() {
    let mut app = App::new();
    app.add_plugins(
        super::render_backend::configure(
            DefaultPlugins.build(),
            lianyin_share::structs::settings::RenderBackend::Auto,
        )
        .set(AssetPlugin {
            file_path: concat!(env!("CARGO_MANIFEST_DIR"), "/assets").into(),
            ..default()
        })
        .set(WindowPlugin {
            primary_window: Some(Window {
                title: "LianYin SVG quality".into(),
                resolution: (1440, 1000).into(),
                ..default()
            }),
            ..default()
        }),
    )
    .add_plugins(lianyin_frontend::ui_debug::UiDebugPlugin)
    .add_systems(Startup, setup);
    app.add_plugins((candidate::SvgPlugin, ui_widget::icon::IconColorPlugin));
    let inspect = app.world_mut().register_system(inspect);
    app.world_mut()
        .resource_mut::<RemoteMethods>()
        .insert("probe/icons", RemoteMethodSystemId::Instant(inspect));
    app.run();
}

fn setup(mut commands: Commands, server: Res<AssetServer>) {
    commands.spawn(Camera2d);
    commands
        .spawn((
            Node {
                width: percent(100),
                height: percent(100),
                flex_direction: FlexDirection::Column,
                row_gap: px(22),
                padding: UiRect::all(px(24)),
                ..default()
            },
            BackgroundColor(Color::srgb(0.07, 0.07, 0.08)),
        ))
        .with_children(|root| {
            root.spawn((
                Text::new("bevy_resvg — 12 / 16 / 20 / 24 / 32 / 48 / 96 px"),
                TextFont {
                    font_size: bevy::text::FontSize::Px(20.),
                    ..default()
                },
            ));
            for file in [
                "heart.svg",
                "search.svg",
                "arrows-up-from-line.svg",
                "arrow-down-wide-narrow.svg",
                "lianyin-icon.svg",
            ] {
                root.spawn(Node {
                    flex_direction: FlexDirection::Row,
                    align_items: AlignItems::Center,
                    column_gap: px(30),
                    height: px(125),
                    ..default()
                })
                .with_children(|row| {
                    row.spawn((
                        Text::new(file),
                        Node {
                            width: px(230),
                            ..default()
                        },
                        TextFont {
                            font_size: bevy::text::FontSize::Px(14.),
                            ..default()
                        },
                    ));
                    for size in [12., 16., 20., 24., 32., 48., 96.] {
                        let mut icon = row.spawn((
                            Name::new(format!("{file}-{size}")),
                            Node {
                                width: px(size),
                                height: px(size),
                                flex_shrink: 0.,
                                ..default()
                            },
                        ));
                        let handle = if file == "lianyin-icon.svg" {
                            server.load(format!("icons/{file}"))
                        } else {
                            ui_widget::icon::load(server.load_builder(), format!("icons/{file}"))
                        };
                        icon.insert((candidate::UiSvg(handle), candidate::SvgColor(Color::WHITE)));
                    }
                });
            }
        });
}

fn inspect(In(params): In<Option<Value>>, world: &mut World) -> BrpResult {
    if let Some(scale) = params.as_ref().and_then(|p| p.get("scale")).and_then(Value::as_f64) {
        world.resource_mut::<UiScale>().0 = scale as f32;
    }
    if let Some(dpi) = params.as_ref().and_then(|p| p.get("dpi")).and_then(Value::as_f64) {
        for mut window in world.query::<&mut Window>().iter_mut(world) {
            window.resolution.set_scale_factor_override(Some(dpi as f32));
        }
    }
    let tint = params.as_ref().and_then(|p| p.get("color")).and_then(Value::as_str);
    if let Some(tint) = tint {
        let color = if tint == "cyan" {
            Color::srgb(0.1, 0.8, 1.)
        } else {
            Color::WHITE
        };
        for (_, mut icon) in world.query::<(&Name, &mut candidate::SvgColor)>().iter_mut(world) {
            icon.0 = color;
        }
    }
    // Query state construction is confined to this explicit diagnostic request.
    let mut icons = world.query::<(&Name, &ComputedNode, &ImageNode, &ViewVisibility, &UiGlobalTransform)>();
    let rows = icons.iter(world).map(|(name, node, image, visible, transform)| json!({"name": name.as_str(), "node": node.size().to_array(), "magnification": [transform.matrix2.x_axis.length(), transform.matrix2.y_axis.length()], "image_id": format!("{:?}",image.image.id()), "image": world.resource::<Assets<Image>>().get(&image.image).map(Image::size).map(|s| s.to_array()), "tint": image.color.to_srgba().to_f32_array(), "view_visible": visible.get()})).collect::<Vec<_>>();
    Ok(json!({"icons": rows}))
}
