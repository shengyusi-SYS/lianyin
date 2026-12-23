#![cfg(feature = "dev")]
//! Versioned shared-design workbench; synthetic state, no application startup.
use anyhow::{Context, Result};
use bevy::{
    prelude::*,
    remote::{BrpResult, RemoteMethodSystemId, RemoteMethods},
    ui_widgets::{Activate, SliderValue},
};
use bevy_flair::{
    parser::{CssStyleLoaderErrorMode, CssStyleLoaderSetting},
    prelude::*,
};
use bevy_liquid_glass::{GlassBackdrop, GlassBackdropRefresh, GlassNode, GlassShape, GlassStyle, LiquidGlassPlugin};
use bevy_resvg::prelude::*;
// Source-level reuse of the BRP helper; no frontend crate dependency.
#[path = "../../frontend/src/ui_debug.rs"]
mod ui_debug;
#[path = "../../frontend/examples/support/workbench_assets.rs"]
mod workbench_assets;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, fs, path::Path};
use ui_debug::UiDebugPlugin;
use ui_widget::{
    PooledListPlugin, PooledListSystems,
    design_system::{
        self as ds, DesignSlider, DesignSurface, DesignSystemPlugin, SurfaceKind, TransportAction, TransportKind,
    },
};

mod effects;
#[cfg(feature = "profile")]
mod profile;
mod render_backend;
#[path = "scene.rs"]
mod stage;
#[path = "ui.rs"]
mod ui;

const ASSETS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../frontend/assets");
#[derive(Deserialize)]
struct Tokens {
    themes: BTreeMap<String, BTreeMap<String, String>>,
    list: ListMetrics,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListMetrics {
    row_height: f32,
    gap: f32,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    title: String,
    description: String,
    track_title: String,
    artist: String,
    cover: String,
    icon: String,
    volume: f32,
    alternate: PreviewTrack,
    rows: Vec<Row>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct PreviewTrack {
    cover: String,
}
#[derive(Deserialize)]
struct Row {
    title: String,
}
#[derive(Deserialize)]
struct SceneConfig {
    glass: GlassConfig,
    water: WaterConfig,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct WaterConfig {}
#[derive(Deserialize)]
struct GlassConfig {
    radius: f32,
    thickness: f32,
    distance: f32,
    dispersion: f32,
    ior: f32,
    fresnel: f32,
    glare: f32,
    blur: f32,
}
#[derive(Resource)]
struct Design {
    tokens: Tokens,
    fixture: Fixture,
    scene: SceneConfig,
    revision: String,
    reference: SceneReference,
}
#[derive(Resource)]
struct Sheets {
    dark: Handle<StyleSheet>,
    light: Handle<StyleSheet>,
}
#[derive(Resource, Default)]
struct WorkbenchState {
    light: bool,
    glass: bool,
    playing: bool,
    elapsed: f32,
    actions: u32,
    preview: usize,
    hide_text: bool,
    effects: bool,
}
#[derive(Component, Default, Clone)]
struct Root;
#[derive(Component, Default, Clone)]
struct VolumeLabel;
#[derive(Component, Default, Clone)]
struct Status;
#[derive(Component, Default, Clone)]
struct Action(&'static str);
#[derive(Component, Default, Clone)]
struct Panel;
#[derive(Component)]
struct PlayIcon;

fn read<T: serde::de::DeserializeOwned>(name: &str) -> Result<T> {
    let path = Path::new(ASSETS)
        .with_file_name("workbench-assets")
        .join("design-system")
        .join(name);
    let bytes = Context::with_context(fs::read(&path), || format!("read {}", path.display()))?;
    Context::with_context(serde_json::from_slice(&bytes), || format!("parse {}", path.display()))
}
/// Compatibility composition entry, including its explicit --effects switch.
pub fn run() -> Result<()> {
    run_mode(std::env::args().any(|arg| arg == "--effects"))
}
/// Standalone renderer entry; no application startup or data environment.
pub fn run_scene() -> Result<()> {
    run_mode(true)
}
fn run_mode(effects: bool) -> Result<()> {
    let snapshot: Value = read("snapshot.json")?;
    let design = Design {
        tokens: read("tokens.json")?,
        fixture: read("fixture.json")?,
        scene: read("scene.json")?,
        reference: read("scene-reference.json")?,
        revision: Context::context(snapshot["packageSha256"].as_str(), "snapshot has no package hash")?.into(),
    };
    let plugins = render_backend::configure(DefaultPlugins.build())
        .set(AssetPlugin {
            file_path: ASSETS.into(),
            watch_for_changes_override: Some(true),
            ..default()
        })
        .set(WindowPlugin {
            primary_window: Some(Window {
                title: if effects {
                    "涟音 · 场景调试"
                } else {
                    "涟音 · 组件合成对照"
                }
                .into(),
                resolution: (1200, 800).into(),
                ..default()
            }),
            ..default()
        });
    let mut app = App::new();
    workbench_assets::register(&mut app, concat!(env!("CARGO_MANIFEST_DIR"), "/../frontend"));
    app.add_plugins(plugins)
        .add_plugins((
            DesignSystemPlugin,
            SvgPlugin,
            ui_widget::icon::IconColorPlugin,
            LiquidGlassPlugin,
            PooledListPlugin,
            stage::StagePlugin,
        ))
        .init_resource::<effects::Settings>()
        .insert_resource(stage::load_appearance()?)
        .insert_resource(design)
        .insert_resource(WorkbenchState { effects, ..default() })
        .add_systems(Startup, setup)
        .add_observer(activate)
        .add_systems(
            Update,
            (
                reload_style_tokens,
                ui::build_slots.in_set(PooledListSystems::Build),
                ui::bind_slots.in_set(PooledListSystems::Bind),
                sync_controls,
            ),
        );
    if !std::env::args().any(|arg| arg == "--no-debug") {
        app.add_plugins(UiDebugPlugin);
        let inspect = app.world_mut().register_system(inspect);
        app.world_mut()
            .resource_mut::<RemoteMethods>()
            .insert("design/state", RemoteMethodSystemId::Instant(inspect));
    }
    if std::env::args().any(|arg| arg == "--no-debug") {
        app.insert_resource(bevy_winit::WinitSettings::desktop_app());
    }
    app.add_plugins(effects::EffectsPlugin);
    #[cfg(feature = "profile")]
    if std::env::args().any(|arg| arg == "--profile") {
        app.add_plugins(profile::ProfilePlugin);
    }
    app.run();
    Ok(())
}
fn setup(world: &mut World) -> bevy::ecs::error::Result {
    let effects = world.resource::<WorkbenchState>().effects;
    let assets = world.resource::<AssetServer>();
    let load = |path: &'static str| {
        assets
            .load_builder()
            .with_settings(|s: &mut CssStyleLoaderSetting| s.error_mode = CssStyleLoaderErrorMode::ReturnError)
            .load(path)
    };
    let sheets = Sheets {
        dark: load(if effects {
            "preview://workbench-assets/design_workbench/effects_dark.css"
        } else {
            "preview://assets/native-ui/design-system/dark.css"
        }),
        light: load(if effects {
            "preview://workbench-assets/design_workbench/effects_light.css"
        } else {
            "preview://workbench-assets/design-system/light.css"
        }),
    };
    world.insert_resource(sheets);
    world.resource_mut::<WorkbenchState>().glass = effects;
    world.resource_mut::<WorkbenchState>().light = effects;
    world.resource_mut::<WorkbenchState>().effects = effects;
    let target = stage::setup(world)?;
    let blur = world.resource::<Design>().scene.glass.blur;
    world.spawn((
        Camera2d,
        Camera { order: 1, ..default() },
        GlassBackdrop {
            // Capture the already-composited UI backdrop. The library owns this
            // pass, so clipping/scrolling of the stage cannot desync refraction.
            source: None,
            blur_radius: blur,
            refresh: if effects {
                GlassBackdropRefresh::OnDemand
            } else {
                GlassBackdropRefresh::EveryFrame
            },
            ..default()
        },
        Name::new("design-ui-camera"),
    ));
    ui::setup(world, target)?;
    if effects {
        let light = world.resource::<Sheets>().light.clone();
        for mut root in world.query_filtered::<&mut Styled, With<Root>>().iter_mut(world) {
            *root = Styled::new(light.clone());
        }
    }
    Ok(())
}
fn activate(
    event: On<Activate>,
    actions: Query<&Action>,
    transports: Query<&TransportAction>,
    mut state: ResMut<WorkbenchState>,
    sheets: Res<Sheets>,
    mut roots: Query<&mut Styled, With<Root>>,
    mut panels: Query<&mut DesignSurface, With<Panel>>,
) {
    if let Ok(action) = actions.get(event.entity) {
        match action.0 {
            "theme" => {
                state.light = !state.light;
                for mut style in &mut roots {
                    *style = Styled::new(if state.light {
                        sheets.light.clone()
                    } else {
                        sheets.dark.clone()
                    });
                }
            }
            "preview" => state.preview = 1 - state.preview,
            "words" => state.hide_text = !state.hide_text,
            "material" => {
                state.glass = !state.glass;
                for mut surface in &mut panels {
                    surface.0 = if state.glass {
                        SurfaceKind::Glass
                    } else {
                        SurfaceKind::Plain
                    };
                }
            }
            _ => {}
        }
    }
    if let Ok(action) = transports.get(event.entity) {
        if action.0 == TransportKind::Toggle {
            state.playing = !state.playing;
        }
        state.actions += 1;
    }
}
fn theme_color(design: &Design, light: bool, name: &str) -> Color {
    let theme = if light { "light" } else { "dark" };
    Color::Srgba(Srgba::hex(&design.tokens.themes[theme][name]).expect("importer validates required design colors"))
}

// File watching and CSS dependency reloads belong to Bevy/Flair. Only refresh
// the consumer's color projection when those actual stylesheet assets change.
fn reload_style_tokens(
    mut events: MessageReader<AssetEvent<StyleSheet>>,
    mut design: ResMut<Design>,
) -> bevy::ecs::error::Result {
    if events.read().any(|event| matches!(event, AssetEvent::Modified { .. })) {
        let snapshot: Value = read("snapshot.json")?;
        if let Some(revision) = snapshot["packageSha256"].as_str()
            && revision != design.revision
        {
            let tokens: Tokens = read("tokens.json")?;
            design.tokens = tokens;
            design.revision = revision.into();
        }
    }
    Ok(())
}
fn sync_controls(
    mut commands: Commands,
    design: Res<Design>,
    state: Res<WorkbenchState>,
    panels: Query<(Entity, &DesignSurface, Option<&GlassNode>), With<Panel>>,
    sliders: Query<&SliderValue, (With<DesignSlider>, Without<effects::Control>)>,
    texts: Query<(Entity, Option<&VolumeLabel>, Option<&Status>, Option<&ChildOf>), With<Text>>,
    transports: Query<&TransportAction>,
    mut values: Query<&mut Text>,
    mut icons: Query<&mut SvgColor, With<PlayIcon>>,
) {
    let c = &design.scene.glass;
    for (entity, surface, glass) in &panels {
        if surface.0 == SurfaceKind::Glass {
            let next = GlassNode {
                shape: GlassShape {
                    corner_radius: c.radius,
                    ..default()
                },
                style: GlassStyle {
                    refraction_thickness: c.thickness,
                    refraction_distance: c.distance,
                    dispersion: c.dispersion,
                    refractive_index: c.ior,
                    fresnel_strength: c.fresnel,
                    glare_strength: c.glare,
                    tint: if state.effects {
                        let p = &design.reference.presets[state.preview * 2 + usize::from(!state.light)].palette;
                        Color::srgb(p.accent[0], p.accent[1], p.accent[2]).with_alpha(if state.light {
                            0.04
                        } else {
                            0.025
                        })
                    } else {
                        theme_color(&design, state.light, "--ly-surface").with_alpha(if state.light {
                            0.72
                        } else {
                            0.58
                        })
                    },
                    ..default()
                },
            };
            if glass.is_none_or(|old| old.shape != next.shape || old.style != next.style) {
                commands.entity(entity).insert(next);
            }
        } else if glass.is_some() {
            commands.entity(entity).remove::<GlassNode>();
        }
    }
    let volume = sliders.iter().next().map_or(0.0, |v| v.0);
    for (entity, volume_label, status, parent) in &texts {
        let next = if volume_label.is_some() {
            Some(format!("音量 {volume:.0}%"))
        } else if status.is_some() {
            Some(format!(
                "{} · {} · {} · {} · {:.0}%",
                if state.light { "light" } else { "dark" },
                if state.glass { "glass" } else { "plain" },
                if state.playing { "playing" } else { "paused" },
                if state.effects { "sea" } else { "composition" },
                volume
            ))
        } else if parent
            .and_then(|p| transports.get(p.parent()).ok())
            .is_some_and(|a| a.0 == TransportKind::Toggle)
        {
            Some(if state.playing { "暂停" } else { "播放" }.into())
        } else {
            None
        };
        if let Some(next) = next
            && let Ok(mut text) = values.get_mut(entity)
            && text.0 != next
        {
            text.0 = next;
        }
    }
    let color = SvgColor(theme_color(&design, state.light, "--ly-on-accent"));
    for mut existing in &mut icons {
        if *existing != color {
            *existing = color.clone();
        }
    }
}
fn inspect(_: In<Option<Value>>, world: &mut World) -> BrpResult {
    let s = world.resource::<WorkbenchState>();
    let state = json!({"light":s.light,"glass":s.glass,"playing":s.playing,"elapsed":s.elapsed,"actions":s.actions,"effect":"sea","preview":s.preview,"background":"auto"});
    let panel = world
        .query_filtered::<(Entity, &ComputedNode, Option<&GlassNode>), With<Panel>>()
        .iter(world)
        .next()
        .map(|(e, n, g)| json!({"entity":e.to_bits(),"width":n.size().x,"height":n.size().y,"glass":g.is_some()}));
    let volume = world
        .query_filtered::<(Entity, &SliderValue), (With<DesignSlider>, Without<effects::Control>)>()
        .iter(world)
        .next()
        .map(|(e, v)| json!({"entity":e.to_bits(),"value":v.0}));
    let rows = world
        .query::<(Entity, &ui_widget::PooledListItem, &ComputedNode)>()
        .iter(world)
        .map(|(e, i, n)| json!({"entity":e.to_bits(),"index":i.data_index,"height":n.size().y*n.inverse_scale_factor}))
        .collect::<Vec<_>>();
    let scene = stage::inspect(world);
    Ok(
        json!({"scene":scene,"state":state,"panel":panel,"volume":volume,"rows":rows,"revision":world.resource::<Design>().revision,"target":world.resource::<stage::StageTarget>().size.to_array()}),
    )
}

#[derive(Deserialize)]
struct SceneReference {
    width: f32,
    height: f32,
    presets: [ScenePreset; 4],
}
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct ScenePreset {
    theme: String,
    title: String,
    lyric: String,
    next_lyric: String,
    cover: SceneRect,
    texts: [SceneText; 5],
    palette: ScenePalette,
}
#[derive(Deserialize, Clone)]
struct SceneRect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct SceneText {
    text: String,
    rect: SceneRect,
    size: f32,
    serif: bool,
    letter_spacing: f32,
    color: [f32; 3],
}
#[derive(Deserialize, Clone)]
struct ScenePalette {
    base: [f32; 3],
    accent: [f32; 3],
    second: [f32; 3],
    ink: [f32; 3],
}

fn debug_page_snapshot(_: &World) -> Option<Value> {
    None
}
