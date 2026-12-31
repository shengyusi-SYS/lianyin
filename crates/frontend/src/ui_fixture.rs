//! Explicit windowed and offscreen entry for real pages with a synthetic Invoke responder.
//! Only available in desktop debug builds with `ui-debug` enabled.

use std::path::PathBuf;

use bevy::{
    camera::RenderTarget,
    picking::{
        PickingSystems,
        pointer::{PointerInput, PointerLocation},
    },
    prelude::*,
    render::{
        pipelined_rendering::PipelinedRenderingPlugin,
        render_resource::{Extent3d, TextureFormat, TextureUsages},
    },
    window::PrimaryWindow,
};
use lianyin_share::structs::{emit::Emt, invoke::Ivk};
use tokio::sync::mpsc::{Sender, UnboundedReceiver, UnboundedSender};

use crate::{FrontendStartupInput, FrontendStartupMode, FrontendStartupOptions, ui_debug::OffscreenTarget};

/// Runtime resources for temporary configuration and explicit supplemental fonts.
#[derive(Resource)]
pub struct PageFixture {
    pub config_dir: PathBuf,
    pub font_paths: Vec<PathBuf>,
    pub offscreen: bool,
    pub watch_assets: bool,
    pub touch: bool,
    pub setup_locale: Option<String>,
    pub blocked_network_permission: bool,
    pub exit_waiting: bool,
    pub post_setup_guide: bool,
}

pub(crate) fn install(app: &mut App, fixture: PageFixture) {
    // Override only the fixture's debounce. AssetPlugin still decides whether
    // to watch, and the preview uses exactly the same root as the desktop app.
    use bevy::asset::io::{AssetSource, AssetSourceBuilder, AssetSourceId};
    if fixture.watch_assets {
        let root = crate::runtime_assets::desktop_asset_root().to_string_lossy();
        app.register_asset_source(
            AssetSourceId::Default,
            AssetSourceBuilder::platform_default(&root, None).with_watcher(AssetSource::get_default_watcher(
                root.into_owned(),
                std::time::Duration::from_millis(50),
            )),
        );
    }

    if fixture.post_setup_guide {
        app.insert_resource(crate::ui::view::post_activation_guide::PostActivationGuideRequested {
            activation_generation: crate::lifecycle::SetupPhaseResource::default().generation,
        });
    }
    if fixture.touch {
        app.init_resource::<crate::ui::viewport::TouchControls>();
    }
    app.insert_resource(fixture);
}

/// Keep Window in ECS for viewport policy and input. The renderer uses an image
/// target and the app advances without a Winit event loop or swapchain.
pub(crate) fn offscreen_plugins(plugins: bevy::app::PluginGroupBuilder) -> bevy::app::PluginGroupBuilder {
    plugins
        .disable::<bevy_winit::WinitPlugin>()
        .disable::<PipelinedRenderingPlugin>()
}

pub(crate) fn install_offscreen(app: &mut App) {
    if app.world().resource::<AssetServer>().watching_for_changes() {
        eprintln!(
            "preview_assets={}",
            crate::runtime_assets::desktop_asset_root().display()
        );
    }
    app.add_plugins(bevy::app::ScheduleRunnerPlugin::run_loop(
        std::time::Duration::from_millis(16),
    ))
    .add_systems(PostStartup, attach_target)
    .add_systems(First, map_pointer_target.in_set(PickingSystems::PostInput))
    .add_systems(PostUpdate, resize_target.before(bevy::ui::UiSystems::Prepare));
}

fn target_size(window: &Window) -> Extent3d {
    Extent3d {
        width: window.physical_width(),
        height: window.physical_height(),
        depth_or_array_layers: 1,
    }
}

fn attach_target(
    mut commands: Commands,
    window: Single<&Window, With<PrimaryWindow>>,
    camera: Single<Entity, With<IsDefaultUiCamera>>,
    mut images: ResMut<Assets<Image>>,
) {
    let size = target_size(&window);
    let mut image = Image::new_target_texture(size.width, size.height, TextureFormat::Bgra8UnormSrgb, None);
    image.texture_descriptor.usage |= TextureUsages::COPY_SRC;
    let target = images.add(image);
    commands
        .entity(*camera)
        .insert(RenderTarget::Image(target.clone().into()));
    commands.insert_resource(OffscreenTarget(target));
}

fn map_pointer_target(
    target: Res<OffscreenTarget>,
    window: Single<Entity, With<PrimaryWindow>>,
    mut pointers: MessageMutator<PointerInput>,
    mut new_locations: Query<&mut PointerLocation, Added<PointerLocation>>,
) {
    use bevy::camera::NormalizedRenderTarget;
    let image = RenderTarget::Image(target.0.clone().into()).normalize(None).unwrap();
    // Touch starts with a location on the Window before its first move.
    for mut pointer in &mut new_locations {
        if let Some(location) = pointer.location.as_mut()
            && matches!(&location.target, NormalizedRenderTarget::Window(source) if source.entity() == *window)
        {
            location.target = image.clone();
        }
    }
    for pointer in pointers.read() {
        if matches!(&pointer.location.target, NormalizedRenderTarget::Window(source) if source.entity() == *window) {
            pointer.location.target = image.clone();
        }
    }
}

fn resize_target(
    target: Res<OffscreenTarget>,
    window: Single<Ref<Window>, With<PrimaryWindow>>,
    mut images: ResMut<Assets<Image>>,
) {
    if !window.is_changed() {
        return;
    }
    let size = target_size(&window);
    if images
        .get(&target.0)
        .is_some_and(|image| image.texture_descriptor.size != size)
        && let Some(mut image) = images.get_mut(&target.0)
    {
        image.resize(size);
    }
}

pub fn run(
    rt: tokio::runtime::Handle,
    ivk_tx: Sender<Ivk>,
    emt_tx: UnboundedSender<Emt>,
    emt_rx: UnboundedReceiver<Emt>,
    fixture: PageFixture,
) {
    let bootstrap_client = fixture.setup_locale.clone().map(|locale| {
        use lianyin_share::structs::bootstrap::{BootstrapClient, BootstrapCommand, BootstrapResponse, SetupSnapshot};
        use tokio::sync::{Mutex, mpsc};

        let (send, mut receive) = mpsc::channel(4);
        let client = BootstrapClient::new(send, std::sync::Arc::new(Mutex::new(false)));
        rt.spawn(async move {
            while let Some((command, reply)) = receive.recv().await {
                let result = match command {
                    BootstrapCommand::LoadSnapshot => Ok(BootstrapResponse::Snapshot(SetupSnapshot {
                        setup_session_id: "ui-fixture".into(),
                        setup_state: Default::default(),
                        language: Some(locale.clone()),
                        display_name: String::new(),
                        display_name_source: Default::default(),
                        permissions: Vec::new(),
                        sharing_enabled: true,
                        listen_port: 12121,
                        listen_port_auto: false,
                    })),
                    BootstrapCommand::SetDisplayName { .. }
                    | BootstrapCommand::SetLanguage { .. }
                    | BootstrapCommand::SaveSharingPreference { .. } => Ok(BootstrapResponse::Unit),
                    BootstrapCommand::SavePermissionDecision { .. } => Ok(BootstrapResponse::PermissionSaved),
                    BootstrapCommand::FinishAndActivate {
                        accepted_license_version: Some(version),
                    } if !version.is_empty() => Ok(BootstrapResponse::ActivationSubmitted),
                    _ => Err(anyhow::anyhow!("Unsupported setup fixture command")),
                };
                let activated = matches!(&result, Ok(BootstrapResponse::ActivationSubmitted));
                let _ = reply.send(result);
                if activated {
                    use lianyin_share::structs::lifecycle::AppLifecycle;
                    let _ = emt_tx.send(Emt::AppLifecycleChanged(AppLifecycle::Activated));
                }
            }
        });
        client
    });
    let (mode, startup_recovery_client) = if fixture.blocked_network_permission {
        use lianyin_share::structs::{
            bootstrap::{SetupPermissionKind, StartupRecoveryClient, StartupRecoveryEnvelope},
            lifecycle::{
                BlockingErrorOrigin, BlockingErrorStage, BlockingStartupError, BlockingStartupErrorKind,
                StartupRecoveryAction,
            },
        };

        let (send, receive) = tokio::sync::mpsc::channel::<StartupRecoveryEnvelope>(1);
        // The confirmation journey cancels before any system permission request.
        rt.spawn(async move {
            let mut receive = receive;
            while let Some((_, reply)) = receive.recv().await {
                let _ = reply.send(Err(anyhow::anyhow!(
                    "No OS permission actions in the offscreen fixture"
                )));
            }
        });
        (
            FrontendStartupMode::BlockingError(BlockingStartupError {
                origin: BlockingErrorOrigin::ProcessStartup,
                stage: BlockingErrorStage::RuntimePermissionCheck,
                kind: BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                    missing: vec![SetupPermissionKind::LocalNetwork],
                },
                technical_message: String::new(),
                recovery_actions: vec![
                    StartupRecoveryAction::RequestPermission,
                    StartupRecoveryAction::IgnoreLocalNetworkPermission,
                    StartupRecoveryAction::Exit,
                ],
            }),
            Some(StartupRecoveryClient::new(send)),
        )
    } else if bootstrap_client.is_some() {
        (FrontendStartupMode::SetupHost, None)
    } else {
        (FrontendStartupMode::Activated, None)
    };
    let exit = fixture
        .exit_waiting
        .then(|| crate::host_exit::ExitControl::new(Default::default()));
    if let Some(exit) = &exit {
        exit.request();
        exit.advance(crate::host_exit::Stage::Runtime);
    }
    let mut logging = lianyin_logging::LogRuntime::start(fixture.config_dir.join("log")).ok();
    crate::run_inner(
        rt,
        ivk_tx,
        emt_rx,
        FrontendStartupInput {
            exit,
            logging: logging.as_ref().map(lianyin_logging::LogRuntime::control),
            mode,
            bootstrap_client,
            startup_recovery_client,
            foreground: None,
            startup_options: FrontendStartupOptions::default(),
        },
        Some(fixture),
    );
    if let Some(logging) = logging.as_mut() {
        logging.shutdown();
    }
}
