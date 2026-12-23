//! Standard 2D components: shadcn visual reference, native input, no application backend.
use bevy::{
    input_focus::tab_navigation::{TabGroup, TabIndex},
    prelude::*,
    remote::{BrpResult, RemoteMethodSystemId, RemoteMethods},
    ui_widgets::SliderValue,
};
use bevy_flair::prelude::*;
use lianyin_frontend::ui_debug::UiDebugPlugin;
use lianyin_share::structs::settings::RenderBackend;
use serde::Deserialize;
use serde_json::{Value, json};
use ui_widget::design_system::{self as ds, DesignSystemPlugin};
#[path = "component_workbench/controls.rs"]
mod controls;
#[path = "component_workbench/interaction.rs"]
mod interaction;
#[path = "../src/render_backend.rs"]
mod render_backend;
#[path = "support/workbench_assets.rs"]
mod workbench_assets;

#[derive(Deserialize, Clone)]
struct Panel {
    id: String,
    title: String,
    description: String,
    choice: String,
    options: Vec<String>,
    slider: String,
    value: f32,
    action: String,
}
#[derive(Resource)]
struct Panels(Vec<Panel>);
#[derive(Resource, Default)]
struct ProbeState {
    light: bool,
    saved: [u32; 2],
}
#[derive(Component, Default, Clone)]
struct Root;
#[derive(Resource)]
struct Sheets {
    dark: Handle<StyleSheet>,
    light: Handle<StyleSheet>,
}

fn main() -> anyhow::Result<()> {
    let panels: Vec<Panel> = serde_json::from_str(include_str!("../workbench-assets/design-system/panels.json"))?;
    let plugins = render_backend::configure(DefaultPlugins.build(), RenderBackend::Auto)
        .set(AssetPlugin {
            file_path: concat!(env!("CARGO_MANIFEST_DIR"), "/assets").into(),
            watch_for_changes_override: Some(true),
            ..default()
        })
        .set(WindowPlugin {
            primary_window: Some(Window {
                title: "LianYin · component workbench".into(),
                resolution: (1200, 800).into(),
                ..default()
            }),
            ..default()
        });
    let mut app = App::new();
    workbench_assets::register(&mut app, env!("CARGO_MANIFEST_DIR"));
    let interaction: interaction::Fixture =
        serde_json::from_str(include_str!("../workbench-assets/design-system/interaction.json"))?;
    app.insert_resource(interaction);
    app.add_plugins(plugins)
        .add_plugins((
            DesignSystemPlugin,
            ui_widget::ThemeTextInputPlugin,
            UiDebugPlugin,
            controls::ControlsPlugin,
            interaction::InteractionPlugin,
        ))
        .insert_resource(Panels(panels))
        .init_resource::<ui_widget::UiTheme>()
        .init_resource::<ProbeState>()
        .add_systems(Startup, setup)
        .add_systems(Update, theme);
    let inspect = app.world_mut().register_system(inspect);
    app.world_mut()
        .resource_mut::<RemoteMethods>()
        .insert("components/state", RemoteMethodSystemId::Instant(inspect));
    app.run();
    Ok(())
}
fn setup(mut commands: Commands, assets: Res<AssetServer>, panels: Res<Panels>, fixture: Res<interaction::Fixture>) {
    let dark = assets.load("preview://workbench-assets/component_workbench/dark.css");
    let light = assets.load("preview://workbench-assets/component_workbench/light.css");
    commands.insert_resource(Sheets {
        dark: dark.clone(),
        light,
    });
    commands.spawn((Camera2d, bevy::camera::CompositingSpace::Srgb));
    if std::env::args().any(|arg| arg == "--interaction") {
        commands
            .spawn_scene(interaction::view(fixture.clone()))
            .insert(Styled::new(dark));
        return;
    }
    let scenes = panels
        .0
        .iter()
        .enumerate()
        .map(|(id, p)| controls::settings_panel(p.clone(), id))
        .collect::<Vec<_>>();
    let styled = Styled::new(dark);
    commands
        .spawn_scene(bsn! {
            Root TabGroup::default() Node::default() ClassList::new("app") Name::new("probe-root")
            Children [
                Node::default() ClassList::new("content")
                Children [
                    Node::default() ClassList::new("header")
                    Children [
                        @controls::label("涟音 · 标准组件".into(),"title")
                        --
                        @controls::label("shadcn/ui + Base UI · 页面与展台共用组件".into(),"muted")
                        --
                        @controls::button("切换主题".into(),controls::Action::Theme,"theme-toggle".into(),true)
                    ]
                    --
                    Node::default() ClassList::new("panels") Children [{scenes}]
                ]
            ]
        })
        .insert(styled);
}
fn theme(state: Res<ProbeState>, sheets: Res<Sheets>, mut roots: Query<&mut Styled, With<Root>>) {
    if state.is_changed() {
        for mut style in &mut roots {
            let target = if state.light { &sheets.light } else { &sheets.dark };
            if !matches!(&*style, Styled::StyleSheet(current) if current == target) {
                *style = Styled::new(target.clone());
            }
        }
    }
}
fn inspect(_: In<Option<Value>>, world: &mut World) -> BrpResult {
    let focus = world
        .resource::<bevy::input_focus::InputFocus>()
        .get()
        .map(Entity::to_bits);
    let state = world.resource::<ProbeState>();
    let state = json!({"light":state.light,"saved":state.saved});
    let choices = world
        .query::<(&controls::PanelId, &controls::Choice)>()
        .iter(world)
        .map(|(id, choice)| json!({"id":id.0,"index":choice.index}))
        .collect::<Vec<_>>();
    let sliders = world
        .query_filtered::<(&controls::PanelId, &SliderValue), With<ds::DesignSlider>>()
        .iter(world)
        .map(|(id, value)| json!({"id":id.0,"value":value.0}))
        .collect::<Vec<_>>();
    let dialogs = world
        .query_filtered::<Entity, With<bevy::ui_widgets::ModalDialog>>()
        .iter(world)
        .count();
    let menus = world
        .query_filtered::<&Visibility, With<bevy::ui_widgets::MenuPopup>>()
        .iter(world)
        .filter(|visibility| **visibility == Visibility::Visible)
        .count();
    let geometry = world
        .query::<(&Name, &ComputedNode)>()
        .iter(world)
        .filter(|(n, _)| {
            n.ends_with("-card") || n.ends_with("-select") || n.ends_with("-apply") || n.ends_with("-slider")
        })
        .map(|(name, node)| json!({"name":name.as_str(),"size":node.size().to_array()}))
        .collect::<Vec<_>>();
    let assets = world.resource::<AssetServer>().clone();
    let fonts = world
        .query::<(&Text, &TextFont)>()
        .iter(world)
        .map(|(text, font)| {
            let path = match &font.font {
                bevy::text::FontSource::Handle(handle) => assets.get_path(handle.id()).map(|p| p.to_string()),
                _ => None,
            };
            json!({"text":text.0,"weight":font.weight.0,"path":path})
        })
        .collect::<Vec<_>>();
    let appearance = world.query::<(&Name, &BackgroundColor, Option<&bevy::picking::hover::Hovered>)>()
        .iter(world).filter(|(name, _, _)| name.ends_with("-select") || name.ends_with("-apply") || name.as_str() == "theme-toggle")
        .map(|(name, background, hovered)| {
            let color = background.0.to_srgba();
            json!({"name":name.as_str(),"hovered":hovered.is_some_and(|h|h.0),"background":[color.red,color.green,color.blue,color.alpha]})
        }).collect::<Vec<_>>();
    Ok(
        json!({"appearance":appearance,"fonts":fonts,"state":state,"choices":choices,"sliders":sliders,"dialogs":dialogs,"menus":menus,"geometry":geometry,"focus":focus}),
    )
}
