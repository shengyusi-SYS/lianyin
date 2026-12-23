//! Opt-in measurement controls, never installed by the normal scene entry.
//! Uses Bevy diagnostics and the application's existing frame limiter.
use super::*;
use bevy::{
    diagnostic::{DiagnosticsStore, FrameTimeDiagnosticsPlugin},
    render::{diagnostic::RenderDiagnosticsPlugin, renderer::RenderDevice},
};
use bevy_framepace::{FramepacePlugin, FramepaceSettings, Limiter};

#[derive(Resource)]
pub(super) struct Controls {
    pub water: bool,
    pub reflection: bool,
}
pub(super) struct ProfilePlugin;
impl Plugin for ProfilePlugin {
    fn build(&self, app: &mut App) {
        app.insert_resource(Controls {
            water: true,
            reflection: true,
        })
        .add_plugins((
            FramepacePlugin,
            FrameTimeDiagnosticsPlugin::new(1200),
            RenderDiagnosticsPlugin,
        ))
        .insert_resource(FramepaceSettings::default().with_limiter(Limiter::from_framerate(30.0)));
        if app.world().contains_resource::<RemoteMethods>() {
            let method = app.world_mut().register_system(probe);
            app.world_mut()
                .resource_mut::<RemoteMethods>()
                .insert("design/profile", RemoteMethodSystemId::Instant(method));
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    water: Option<bool>,
    reflection: Option<bool>,
    frame_fps: Option<f64>,
    effect_fps: Option<f32>,
    scale: Option<f32>,
    dynamic: Option<bool>,
    /// Observe production-style reactive scheduling without removing BRP.
    reactive: Option<bool>,
    blur: Option<f32>,
    #[serde(default)]
    reset: bool,
}
fn probe(In(params): In<Option<Value>>, world: &mut World) -> BrpResult {
    let request: Request =
        serde_json::from_value(params.unwrap_or(json!({}))).map_err(|error| bevy::remote::BrpError {
            code: -32602,
            message: error.to_string(),
            data: None,
        })?;
    if let Some(reactive) = request.reactive {
        if reactive {
            world.insert_resource(ui_debug::UiDebugReactive);
        } else {
            world.remove_resource::<ui_debug::UiDebugReactive>();
        }
        let mode = if reactive {
            bevy_winit::UpdateMode::reactive(std::time::Duration::from_secs_f64(1.0 / 30.0))
        } else {
            bevy_winit::UpdateMode::Continuous
        };
        // The workbench may lack OS focus during BRP measurement. Do not leave
        // its unfocused debug mode Continuous and accidentally bypass the probe.
        *world.resource_mut::<bevy_winit::WinitSettings>() = bevy_winit::WinitSettings {
            focused_mode: mode,
            unfocused_mode: mode,
        };
    }
    if let Some(fps) = request.frame_fps {
        world.resource_mut::<FramepaceSettings>().limiter = if fps <= 0.0 {
            Limiter::Off
        } else {
            Limiter::from_framerate(fps.clamp(1.0, 240.0))
        };
    }
    {
        let mut settings = world.resource_mut::<effects::Settings>();
        if let Some(fps) = request.effect_fps {
            settings.adaptive = fps <= 0.0;
            if fps > 0.0 {
                settings.manual_fps = fps.clamp(1.0, 120.0);
            }
        }
        if let Some(scale) = request.scale {
            settings.render_scale = scale.clamp(0.1, 1.0);
        }
        if let Some(dynamic) = request.dynamic {
            settings.dynamic = dynamic;
        }
    }
    {
        let mut controls = world.resource_mut::<Controls>();
        if let Some(water) = request.water {
            controls.water = water;
        }
        if let Some(reflection) = request.reflection {
            controls.reflection = reflection;
        }
    }
    if let Some(blur) = request.blur {
        for mut backdrop in world.query::<&mut GlassBackdrop>().iter_mut(world) {
            if backdrop.blur_radius != blur {
                backdrop.blur_radius = blur.clamp(0.0, 24.0);
            }
        }
    }
    if request.water.is_some() || request.reflection.is_some() {
        // A frozen preview still needs one redraw after changing layer visibility.
        stage::invalidate_environment(world);
    }
    if request.reset {
        for diagnostic in world.resource_mut::<DiagnosticsStore>().iter_mut() {
            diagnostic.clear_history();
        }
    }
    let controls = world.resource::<Controls>();
    let activity = world.resource::<lianyin_player_scene::SceneActivity>();
    let diagnostics = world
        .resource::<DiagnosticsStore>()
        .iter()
        .map(|diagnostic| {
            (
                diagnostic.path().to_string(),
                json!({"mean":diagnostic.average(),"samples":diagnostic.values().copied().collect::<Vec<_>>()}),
            )
        })
        .collect::<BTreeMap<_, _>>();
    Ok(
        json!({"diagnostics":diagnostics,"water":controls.water,"reflection":controls.reflection,
        "deviceFeatures":format!("{:?}",world.resource::<RenderDevice>().features()),
        "sceneRedraw":activity.needs_redraw,
        "focusedMode":format!("{:?}",world.resource::<bevy_winit::WinitSettings>().focused_mode),
        "mainLimiter":format!("{}",world.resource::<FramepaceSettings>().limiter)}),
    )
}
