//! T3 UI style/material probe. Synthetic state; no backend or application startup.
//! Run the explicit command recorded in the UI style validation report.
use bevy::{
    input_focus::{
        FocusCause, InputFocus,
        tab_navigation::{TabIndex, TabNavigationPlugin},
    },
    prelude::*,
    remote::{BrpResult, RemoteMethodSystemId, RemoteMethods},
    text::{EditableText, TextCursorStyle},
    ui::Checked,
    ui_widgets::{
        Activate, Checkbox, ModalDialog, ModalDialogBarrier, RequestClose, Slider, SliderRange, SliderThumb,
        SliderValue, TextInput, checkbox_self_update, slider_self_update,
    },
};
use bevy_flair::{
    core::{CssPropertyRegistry, ReflectStructPropertyRefExt, RegisterComponentPropertiesExt},
    parser::{CssStyleLoaderErrorMode, CssStyleLoaderSetting},
    prelude::*,
};
use bevy_liquid_glass::{GlassBackdrop, GlassNode, GlassShape, GlassStyle, LiquidGlassPlugin};
use bevy_resvg::prelude::*;
use lianyin_frontend::ui_debug::UiDebugPlugin;
use lianyin_share::structs::settings::RenderBackend;
use serde_json::{Value, json};
use ui_widget::{NeedBuild, NeedRebind, PooledListBundle, PooledListItem, PooledListPlugin, PooledListSystems};

#[path = "../src/render_backend.rs"]
mod render_backend;
#[path = "support/workbench_assets.rs"]
mod workbench_assets;

#[path = "probes/icons.rs"]
mod icons;

#[derive(Component)]
struct ProbeRoot;
#[derive(Component)]
struct MaterialPanel;
#[derive(Component)]
struct CloseAfterFrame(u32);
#[derive(Component)]
struct ProbeAction(&'static str);
#[derive(Resource)]
struct ThemeSheets {
    dark: Handle<StyleSheet>,
    light: Handle<StyleSheet>,
}
#[derive(Resource, Default, Reflect)]
#[reflect(Resource)]
struct ProbeState {
    light: bool,
    glass: bool,
    activations: u32,
}

// Consumer-side extension: the independent glass library depends on neither Flair nor this probe.
#[derive(Component, ComponentProperties, Reflect, Clone, Debug)]
struct SurfaceAppearance {
    glare: f32,
    radius: f32,
}
impl Default for SurfaceAppearance {
    fn default() -> Self {
        Self {
            glare: 0.13,
            radius: 20.0,
        }
    }
}

fn main() {
    if std::env::var_os("LIANYIN_ICON_PROBE").is_some() {
        icons::run();
        return;
    }
    let plugins = render_backend::configure(DefaultPlugins.build(), RenderBackend::Auto)
        .set(AssetPlugin {
            file_path: concat!(env!("CARGO_MANIFEST_DIR"), "/assets").into(),
            watch_for_changes_override: Some(true),
            ..default()
        })
        .set(WindowPlugin {
            primary_window: Some(Window {
                title: "LianYin · UI style probe".into(),
                resolution: (1200, 800).into(),
                ..default()
            }),
            ..default()
        });
    let mut app = App::new();
    workbench_assets::register(&mut app, env!("CARGO_MANIFEST_DIR"));
    app.add_plugins(plugins)
        .add_plugins((
            FlairPlugin,
            LiquidGlassPlugin,
            SvgPlugin,
            ui_widget::icon::IconColorPlugin,
            UiDebugPlugin,
            TabNavigationPlugin,
            PooledListPlugin,
        ))
        .init_resource::<ProbeState>()
        .register_type::<ProbeState>()
        .register_type::<SurfaceAppearance>()
        .register_type::<SliderValue>()
        .add_observer(on_action)
        .add_observer(on_close_dialog)
        .add_observer(checkbox_self_update)
        .add_observer(slider_self_update)
        .add_systems(Startup, setup)
        .add_systems(
            Update,
            (
                build_slots.in_set(PooledListSystems::Build),
                bind_slots.in_set(PooledListSystems::Bind),
                sync_material,
                sync_slider_thumb,
                finish_close,
            ),
        );
    app.register_component_properties::<SurfaceAppearance>();
    let registry = app.world().resource::<CssPropertyRegistry>();
    registry.register_property("-probe-glare", SurfaceAppearance::property_field_ref("glare"));
    registry.register_property("-probe-radius", SurfaceAppearance::property_field_ref("radius"));
    let inspection = app.world_mut().register_system(inspect);
    app.world_mut()
        .resource_mut::<RemoteMethods>()
        .insert("probe/state", RemoteMethodSystemId::Instant(inspection));
    app.run();
}

fn inspect(_: In<Option<Value>>, world: &mut World) -> BrpResult {
    let focus = world.resource::<InputFocus>().get().map(Entity::to_bits);
    let input = world
        .query::<(Entity, &Name, &EditableText)>()
        .iter(world)
        .find(|(_, name, _)| name.as_str() == "probe-input")
        .map(|(entity, _, editor)| json!({"entity": entity.to_bits(), "value": editor.value().to_string()}));
    let list = world
        .query::<(Entity, &Name, &ScrollPosition)>()
        .iter(world)
        .find(|(_, name, _)| name.as_str() == "probe-list")
        .map(|(entity, _, scroll)| json!({"entity": entity.to_bits(), "y": scroll.y}));
    let panel = world
        .query::<(
            Entity,
            &SurfaceAppearance,
            Option<&GlassNode>,
            &ComputedNode,
            Option<&BackgroundColor>,
        )>()
        .iter(world)
        .next()
        .map(|(entity, style, glass, node, color)| {
            json!({
                "entity": entity.to_bits(), "width": node.size().x, "height": node.size().y,
                "css_glare": style.glare, "glass_glare": glass.map(|glass| glass.style.glare_strength),
                "color": color.map(|color| color.0.to_srgba().to_f32_array()),
            })
        });
    let slots = world
        .query::<(Entity, &PooledListItem)>()
        .iter(world)
        .map(|(entity, item)| json!({"entity": entity.to_bits(), "index": item.data_index}))
        .collect::<Vec<_>>();
    let dialogs = world
        .query_filtered::<Entity, With<ModalDialog>>()
        .iter(world)
        .map(Entity::to_bits)
        .collect::<Vec<_>>();
    let slider = world.query::<&SliderValue>().iter(world).next().map(|value| value.0);
    let checked = world
        .query_filtered::<Entity, With<Checkbox>>()
        .iter(world)
        .any(|entity| world.get::<Checked>(entity).is_some());
    let activations = world.resource::<ProbeState>().activations;
    Ok(
        json!({"focus": focus, "input": input, "list": list, "panel": panel, "slots": slots,
        "dialogs": dialogs, "slider": slider, "checked": checked, "activations": activations}),
    )
}

fn text(label: impl Into<String>, class: &'static str) -> impl Bundle {
    (Text::new(label), ClassList::new(class))
}
fn action(label: &'static str, key: &'static str) -> impl Bundle {
    (
        bevy::ui_widgets::Button,
        Node::default(),
        TabIndex(0),
        ProbeAction(key),
        Name::new(format!("probe-{key}")),
        ClassList::new("button"),
        children![text(label, "button-label")],
    )
}
fn setup(mut commands: Commands, assets: Res<AssetServer>) {
    let load = |path: &'static str| {
        assets
            .load_builder()
            .with_settings(|s: &mut CssStyleLoaderSetting| {
                s.error_mode = CssStyleLoaderErrorMode::ReturnError;
            })
            .load(path)
    };
    let dark = load("preview://workbench-assets/ui_style_probe_dark.css");
    let light = load("preview://workbench-assets/ui_style_probe_light.css");
    commands.insert_resource(ThemeSheets {
        dark: dark.clone(),
        light,
    });
    commands.spawn((
        Camera2d,
        Name::new("probe-camera"),
        GlassBackdrop {
            blur_radius: 5.0,
            ..default()
        },
    ));
    commands.spawn((
        ProbeRoot,
        Name::new("probe-root"),
        Node::default(),
        Styled::new(dark),
        ClassList::new("app"),
        children![
            (
                Node::default(),
                ClassList::new("header"),
                children![
                    text("Style foundation / 样式底座", "title"),
                    text("Flair · native widgets · fixed rows · optional glass", "muted"),
                ]
            ),
            (
                Node::default(),
                ClassList::new("toolbar"),
                children![
                    action("Switch theme", "theme"),
                    action("Switch material", "material"),
                    action("Open dialog", "dialog"),
                    action("Count action", "count"),
                ]
            ),
            (
                Node::default(),
                ClassList::new("body"),
                children![
                    (
                        MaterialPanel,
                        SurfaceAppearance::default(),
                        Name::new("probe-panel"),
                        Node::default(),
                        ClassList::new("panel"),
                        children![
                            text("Control panel", "section-title"),
                            text("Edit this field, focus it, then change CSS on disk.", "muted"),
                            (
                                TextInput,
                                Name::new("probe-input"),
                                Node::default(),
                                EditableText {
                                    allow_newlines: false,
                                    visible_lines: Some(1.0),
                                    ..EditableText::new("")
                                },
                                TextCursorStyle::default(),
                                TabIndex(0),
                                ClassList::new("input")
                            ),
                            text("Volume / 音量", "label"),
                            (
                                Slider {
                                    track_click: bevy::ui_widgets::TrackClick::Snap,
                                    ..default()
                                },
                                Name::new("probe-slider"),
                                SliderValue(40.0),
                                SliderRange::new(0.0, 100.0),
                                TabIndex(0),
                                Node::default(),
                                ClassList::new("slider"),
                                children![(SliderThumb, Node::default(), ClassList::new("thumb"))]
                            ),
                            (
                                Checkbox,
                                Name::new("probe-checkbox"),
                                TabIndex(0),
                                Node::default(),
                                ClassList::new("checkbox"),
                                children![text("Mute / 静音", "label")]
                            ),
                            (
                                Node::default(),
                                ClassList::new("transport"),
                                children![
                                    action("Previous", "previous"),
                                    (
                                        bevy::ui_widgets::Button,
                                        Node::default(),
                                        Name::new("probe-play"),
                                        ProbeAction("count"),
                                        TabIndex(0),
                                        ClassList::new("button play"),
                                        children![
                                            (
                                                UiSvg(ui_widget::icon::load(assets.load_builder(), "icons/play.svg")),
                                                SvgColor(Color::WHITE),
                                                Node {
                                                    width: px(20),
                                                    height: px(20),
                                                    ..default()
                                                },
                                                bevy::picking::Pickable::IGNORE
                                            ),
                                            text("Play", "button-label")
                                        ]
                                    ),
                                    action("Next", "next"),
                                ]
                            ),
                            text("The same entities render both surface variants.", "muted"),
                        ]
                    ),
                    (
                        Node::default(),
                        ClassList::new("playlist-panel"),
                        children![
                            text("Playlist · 200 synthetic rows", "section-title"),
                            text("Fixed 48px rows; the production pool owns their geometry.", "muted"),
                            (
                                Name::new("probe-list"),
                                Node {
                                    height: px(360),
                                    overflow: Overflow::scroll_y(),
                                    min_height: px(0),
                                    ..default()
                                },
                                PooledListBundle::new(200, 48.0, 4.0),
                                bevy::ui_widgets::ScrollArea,
                                ClassList::new("playlist")
                            ),
                        ]
                    ),
                ]
            ),
            (
                Name::new("probe-status"),
                text("Ready · independent development probe", "status")
            ),
        ],
    ));
}

fn on_action(
    event: On<Activate>,
    actions: Query<&ProbeAction>,
    sheets: Res<ThemeSheets>,
    mut state: ResMut<ProbeState>,
    mut roots: Query<(Entity, &mut Styled), With<ProbeRoot>>,
    mut panels: Query<&mut ClassList, With<MaterialPanel>>,
    mut commands: Commands,
    mut labels: Query<(&Name, &mut Text)>,
    dialogs: Query<(), With<ModalDialogBarrier>>,
) {
    let Ok(requested_action) = actions.get(event.entity) else {
        return;
    };
    match requested_action.0 {
        "theme" => {
            state.light = !state.light;
            for (_, mut style) in &mut roots {
                *style = Styled::new(if state.light {
                    sheets.light.clone()
                } else {
                    sheets.dark.clone()
                });
            }
        }
        "material" => {
            state.glass = !state.glass;
            for mut classes in &mut panels {
                *classes = ClassList::new(if state.glass { "panel glass" } else { "panel" });
            }
        }
        "dialog" if dialogs.is_empty() => {
            let Ok((root, _)) = roots.single_mut() else { return };
            commands.spawn((
                ChildOf(root),
                ModalDialogBarrier,
                Node::default(),
                Name::new("probe-barrier"),
                ClassList::new("barrier"),
                children![(
                    ModalDialog,
                    Node::default(),
                    ClassList::new("dialog"),
                    Name::new("probe-modal"),
                    children![
                        text("Native modal / 原生弹窗", "section-title"),
                        text("Tab remains inside. CSS reload should preserve this dialog.", "label"),
                        action("Close dialog", "close"),
                        action("Dialog action", "count"),
                    ]
                )],
            ));
        }
        "close" => {
            // Route through the same close request as Escape and outside press.
            commands.trigger(RequestClose { source: event.entity });
        }
        _ => state.activations += 1,
    }
    for (name, mut label) in &mut labels {
        if name.as_str() == "probe-status" {
            label.0 = format!(
                "Theme: {} · Material: {} · Actions: {}",
                if state.light { "light" } else { "dark" },
                if state.glass { "glass" } else { "plain" },
                state.activations
            );
        }
    }
}

fn on_close_dialog(
    event: On<RequestClose>,
    barriers: Query<Entity, With<ModalDialogBarrier>>,
    actions: Query<(Entity, &ProbeAction)>,
    mut focus: ResMut<InputFocus>,
    frame: Res<bevy::diagnostic::FrameCount>,
    mut commands: Commands,
) {
    // This probe has one modal owner. Focus restoration belongs to the consumer adapter.
    if barriers.contains(event.source) || actions.get(event.source).is_ok_and(|(_, action)| action.0 == "close") {
        for barrier in &barriers {
            commands
                .entity(barrier)
                .insert((Visibility::Hidden, CloseAfterFrame(frame.0)));
        }
        if let Some((entity, _)) = actions.iter().find(|(_, action)| action.0 == "dialog") {
            focus.set(entity, FocusCause::Navigated);
        }
    }
}

fn finish_close(
    frame: Res<bevy::diagnostic::FrameCount>,
    closing: Query<(Entity, &CloseAfterFrame)>,
    mut commands: Commands,
) {
    for (entity, requested) in &closing {
        if frame.0 != requested.0 {
            commands.entity(entity).despawn();
        }
    }
}

fn sync_material(
    mut commands: Commands,
    state: Res<ProbeState>,
    surfaces: Query<(Entity, &SurfaceAppearance, Option<&GlassNode>), With<MaterialPanel>>,
) {
    // Runs on the frame after Flair applies a new CSS value; then ordinary glass synchronization runs.
    for (entity, appearance, existing) in &surfaces {
        if state.glass {
            let node = GlassNode {
                shape: GlassShape {
                    corner_radius: appearance.radius,
                    ..default()
                },
                style: GlassStyle {
                    refraction_thickness: 5.0,
                    refraction_distance: 0.15,
                    refractive_index: 1.2,
                    dispersion: 4.0,
                    fresnel_strength: 0.0,
                    glare_strength: appearance.glare,
                    ..default()
                },
            };
            if existing.is_none_or(|old| old.shape != node.shape || old.style != node.style) {
                commands.entity(entity).insert(node);
            }
        } else if existing.is_some() {
            commands.entity(entity).remove::<GlassNode>();
        }
    }
}

// The upstream slider supplies behavior; its consumer owns thumb presentation.
fn sync_slider_thumb(
    sliders: Query<(&SliderValue, &SliderRange, &ComputedNode, &Children), With<Slider>>,
    mut thumbs: Query<(&ComputedNode, &mut Node), With<SliderThumb>>,
) {
    for (value, range, track, children) in &sliders {
        for child in children.iter() {
            if let Ok((thumb, mut node)) = thumbs.get_mut(child) {
                let available = (track.size().x - thumb.size().x) * track.inverse_scale_factor;
                let left = px(available * (value.0 - range.start()) / range.span());
                if node.left != left {
                    node.left = left;
                }
            }
        }
    }
}

fn build_slots(mut commands: Commands, slots: Query<Entity, With<NeedBuild>>) {
    for entity in &slots {
        commands
            .entity(entity)
            .insert(ClassList::new("playlist-row"))
            .with_child(text("", "track-label"))
            .remove::<NeedBuild>();
    }
}
fn bind_slots(
    mut commands: Commands,
    slots: Query<(Entity, &NeedRebind, &Children), With<PooledListItem>>,
    mut texts: Query<&mut Text>,
) {
    for (entity, bind, children) in &slots {
        for child in children.iter() {
            if let Ok(mut text) = texts.get_mut(child) {
                text.0 = format!("{:03}   Synthetic track / 合成曲目", bind.target_index + 1);
            }
        }
        commands.entity(entity).remove::<NeedRebind>();
    }
}
