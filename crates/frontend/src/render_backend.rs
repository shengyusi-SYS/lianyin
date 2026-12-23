//! 本机渲染后端选择。平台选项对应当前 Bevy/wgpu 编译能力，不代表驱动可用性。

use bevy::{
    app::PluginGroupBuilder,
    render::{
        RenderPlugin,
        settings::{Backends, MemoryHints, WgpuSettings},
    },
};
use lianyin_share::structs::settings::RenderBackend;

// Normal platform choices remain Vulkan/DX12/Metal. Native GLES is an opt-in
// for WSL development, selected through WGPU_BACKEND rather than this settings UI.
fn platform_backends() -> Backends {
    if cfg!(target_os = "windows") {
        Backends::VULKAN | Backends::DX12
    } else if cfg!(target_vendor = "apple") {
        Backends::METAL
    } else if cfg!(any(target_os = "linux", target_os = "android")) {
        Backends::VULKAN
    } else {
        Backends::empty()
    }
}

fn backend_flag(preference: RenderBackend) -> Backends {
    match preference {
        RenderBackend::Auto => Backends::empty(),
        RenderBackend::Vulkan => Backends::VULKAN,
        RenderBackend::Dx12 => Backends::DX12,
        RenderBackend::Metal => Backends::METAL,
    }
}

pub(crate) fn choices() -> impl Iterator<Item = RenderBackend> {
    [
        RenderBackend::Auto,
        RenderBackend::Vulkan,
        RenderBackend::Dx12,
        RenderBackend::Metal,
    ]
    .into_iter()
    .filter(|&backend| platform_backends().contains(backend_flag(backend)))
}

pub(crate) fn value(backend: RenderBackend) -> &'static str {
    match backend {
        RenderBackend::Auto => "Auto",
        RenderBackend::Vulkan => "Vulkan",
        RenderBackend::Dx12 => "DX12",
        RenderBackend::Metal => "Metal",
    }
}

pub(crate) fn supported_preference(preference: RenderBackend) -> RenderBackend {
    choices().find(|&backend| backend == preference).unwrap_or_default()
}

pub(crate) fn configure(plugins: PluginGroupBuilder, preference: RenderBackend) -> PluginGroupBuilder {
    let renderer = plugin(preference);
    #[cfg(all(target_os = "linux", feature = "gles"))]
    if let bevy::render::settings::RenderCreation::Automatic(settings) = &renderer.render_creation
        && settings
            .backends
            .is_some_and(|backends| backends.contains(Backends::GL))
    {
        return plugins
            .disable::<RenderPlugin>()
            .add_after::<bevy::winit::WinitPlugin>(WindowDisplayRenderPlugin(settings.as_ref().clone()));
    }
    plugins.set(renderer)
}

#[cfg(all(target_os = "linux", feature = "gles"))]
struct WindowDisplayRenderPlugin(WgpuSettings);

#[cfg(all(target_os = "linux", feature = "gles"))]
impl bevy::app::Plugin for WindowDisplayRenderPlugin {
    fn build(&self, app: &mut bevy::app::App) {
        let mut settings = self.0.clone();
        let display = app.world().resource::<bevy::winit::DisplayHandleWrapper>().0.clone();
        settings.instance_display_handle = Some(std::sync::Arc::new(display));
        // Keep Bevy responsible for adapter selection, device features and limits.
        app.add_plugins(RenderPlugin {
            render_creation: settings.into(),
            ..Default::default()
        });
    }
}

pub(crate) fn plugin(preference: RenderBackend) -> RenderPlugin {
    let mut settings = WgpuSettings::default();
    // Use smaller GPU allocation blocks on Windows for both DX12 and Vulkan.
    if cfg!(target_os = "windows") {
        settings.memory_hints = MemoryHints::MemoryUsage;
    }
    // Keep Bevy's environment override as a diagnostic/recovery escape hatch.
    settings.backends = resolve_backends(preference, Backends::from_env(), platform_backends(), settings.backends);
    #[cfg(all(target_os = "linux", feature = "gles"))]
    if settings.backends == Some(Backends::GL) {
        use bevy::render::settings::{WgpuLimits, WgpuSettingsPriority, settings_priority_from_env};
        // Match the already validated scene host: native GLES cannot reliably
        // run all PBR compute pipelines exposed by Mesa's feature set. Explicit
        // functionality/webgpu priorities remain diagnostic overrides.
        if settings_priority_from_env().is_none() {
            settings.priority = WgpuSettingsPriority::WebGL2;
            settings.limits = WgpuLimits::downlevel_webgl2_defaults();
        }
        if matches!(settings.priority, WgpuSettingsPriority::WebGL2) {
            settings.limits.max_texture_dimension_2d = WgpuLimits::default().max_texture_dimension_2d;
            #[cfg(feature = "perf-probe")]
            if std::env::var("LIANYIN_PERF_GPU").is_ok_and(|value| value == "1") {
                use bevy::render::settings::WgpuFeatures;
                // Negotiate timestamps from the adapter without enabling other
                // native features or raising the validated GLES limits.
                let timing = WgpuFeatures::TIMESTAMP_QUERY
                    | WgpuFeatures::TIMESTAMP_QUERY_INSIDE_ENCODERS
                    | WgpuFeatures::TIMESTAMP_QUERY_INSIDE_PASSES;
                settings.disabled_features = Some(WgpuFeatures::all() & !(settings.features | timing));
                settings.constrained_limits = Some(settings.limits.clone());
                settings.priority = WgpuSettingsPriority::Functionality;
            }
        }
    }
    RenderPlugin {
        render_creation: settings.into(),
        ..Default::default()
    }
}

fn resolve_backends(
    preference: RenderBackend,
    environment: Option<Backends>,
    supported: Backends,
    default: Option<Backends>,
) -> Option<Backends> {
    if environment.is_some() {
        return environment;
    }
    let selected = backend_flag(preference);
    if selected.is_empty() || !supported.contains(selected) {
        default
    } else {
        Some(selected)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_choice_selects_only_that_backend_and_environment_can_override() {
        let windows = Backends::VULKAN | Backends::DX12;
        assert_eq!(
            resolve_backends(RenderBackend::Dx12, None, windows, Some(windows)),
            Some(Backends::DX12)
        );
        assert_eq!(
            resolve_backends(RenderBackend::Dx12, Some(Backends::VULKAN), windows, Some(windows)),
            Some(Backends::VULKAN)
        );
    }

    #[test]
    fn windows_auto_keeps_engine_defaults_without_overriding_explicit_choice_or_environment() {
        let windows = Backends::VULKAN | Backends::DX12;
        for preference in [RenderBackend::Auto, RenderBackend::Metal] {
            assert_eq!(
                resolve_backends(preference, None, windows, Some(Backends::all())),
                Some(Backends::all())
            );
        }
        assert_eq!(
            resolve_backends(RenderBackend::Vulkan, None, windows, Some(Backends::all())),
            Some(Backends::VULKAN)
        );
        assert_eq!(
            resolve_backends(
                RenderBackend::Auto,
                Some(Backends::VULKAN),
                windows,
                Some(Backends::all())
            ),
            Some(Backends::VULKAN)
        );
    }

    #[test]
    fn automatic_and_foreign_platform_preferences_keep_engine_defaults() {
        for preference in [RenderBackend::Auto, RenderBackend::Dx12, RenderBackend::Metal] {
            assert_eq!(
                resolve_backends(preference, None, Backends::VULKAN, Some(Backends::all())),
                Some(Backends::all())
            );
        }
    }
}
