//! Standalone tool: Bevy owns backend/adapter selection, with an environment
//! override. GLES needs winit's display handle before RenderPlugin starts.
use bevy::{
    app::PluginGroupBuilder,
    prelude::*,
    render::{
        RenderPlugin,
        settings::{Backends, WgpuSettings},
    },
};
#[cfg(all(target_os = "linux", feature = "gles"))]
mod gles_log;
pub fn configure(plugins: PluginGroupBuilder) -> PluginGroupBuilder {
    let mut settings = WgpuSettings::default();
    settings.backends = Backends::from_env().or(settings.backends);
    #[cfg(all(target_os = "linux", feature = "gles"))]
    if settings.backends.is_some_and(|b| b.contains(Backends::GL)) {
        use bevy::render::settings::{WgpuLimits, WgpuSettingsPriority, settings_priority_from_env};
        if settings.backends == Some(Backends::GL) {
            // Native GL needs a conservative feature set, but its window is not
            // limited to WebGL2's portable 2048px texture budget.
            if settings_priority_from_env().is_none() {
                settings.priority = WgpuSettingsPriority::WebGL2;
                settings.limits = WgpuLimits::downlevel_webgl2_defaults();
            }
            if matches!(settings.priority, WgpuSettingsPriority::WebGL2) {
                settings.limits.max_texture_dimension_2d = WgpuLimits::default().max_texture_dimension_2d;
            }
        }
        return plugins
            .set(bevy::log::LogPlugin {
                fmt_layer: gles_log::fmt_layer,
                ..default()
            })
            .disable::<RenderPlugin>()
            .add_after::<bevy::winit::WinitPlugin>(DisplayRenderer(settings));
    }
    plugins.set(RenderPlugin {
        render_creation: settings.into(),
        ..default()
    })
}
#[cfg(all(target_os = "linux", feature = "gles"))]
struct DisplayRenderer(WgpuSettings);
#[cfg(all(target_os = "linux", feature = "gles"))]
impl Plugin for DisplayRenderer {
    fn build(&self, app: &mut App) {
        let mut settings = self.0.clone();
        settings.instance_display_handle = Some(std::sync::Arc::new(
            app.world().resource::<bevy::winit::DisplayHandleWrapper>().0.clone(),
        ));
        app.add_plugins(RenderPlugin {
            render_creation: settings.into(),
            ..default()
        });
    }
}
