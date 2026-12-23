use crate::ui::viewport::ViewportPlugin;
use bevy::{
    // dev_tools::picking_debug::{DebugPickingMode, DebugPickingPlugin},
    ecs::error::warn,
    log::LogPlugin,
    prelude::*,
    window::PrimaryWindow,
};

use crate::plugin::window_power::initial_winit_settings;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::plugin::window_power::{
    FrontendUpdateDiagnostics, initial_desktop_window_power_state, initial_desktop_window_power_timing,
    log_frontend_update_count_per_5s,
};
use lianyin_share::frontend_wake::FrontendWakeHandle;
use lianyin_share::startup_diagnostics::{
    StartupOutcomeClass, StartupPhase, enable_startup_tracing, startup_milestone, trace_startup_milestone,
};
use lianyin_share::structs::{
    bootstrap::{BootstrapClient, StartupRecoveryClient},
    emit::Emt,
    invoke::Ivk,
    lifecycle::{
        ActivationRuntimeFailureComponent, BlockingErrorOrigin, BlockingErrorStage, BlockingStartupError,
        BlockingStartupErrorKind, StartupRecoveryAction,
    },
};
use tokio::sync::mpsc::{Sender, UnboundedReceiver};

use crate::{emit_handler::EmitHandlerPlugin, invoke_sender::InvokeSender};

#[cfg(target_os = "android")]
use lianyin_share::structs::invoke::InvokeSenderTrait;

pub(crate) mod application_visibility;
mod display_invalidation;
pub mod emit_handler;
mod file_logging;
pub mod frontend_store;
pub mod i18n;

#[cfg(test)]
mod zone_test_support {
    /// Construct fixture facts without opening mutable access in the UI cache API.
    pub(crate) fn edit_facts(
        cache: &mut crate::ui::player_state_cache::PlayerStateCache,
        edit: impl FnOnce(&mut crate::playback_state::PlaybackFacts),
    ) {
        let mut facts = (*cache.facts_shared()).clone();
        edit(&mut facts);
        cache.install_facts(std::sync::Arc::new(facts));
    }

    pub(crate) fn target(zone_id: impl Into<String>) -> lianyin_share::structs::zone_control::ZoneTarget {
        lianyin_share::structs::zone_control::ZoneTarget {
            zone_id: zone_id.into(),
            host_endpoint_id: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                .parse()
                .unwrap(),
        }
    }
}
pub mod host_exit;
pub mod invoke_sender;
pub mod lifecycle;
pub(crate) mod playback_display;
pub(crate) mod playback_ingress;
pub(crate) mod playback_media;
pub(crate) mod playback_state;
pub mod plugin;
mod render_backend;
pub mod router_setup;
pub mod runtime_assets;
pub mod ui;
#[cfg(all(feature = "ui-debug", debug_assertions, not(target_os = "android")))]
pub mod ui_debug;
#[cfg(all(
    feature = "ui-debug",
    debug_assertions,
    not(any(target_os = "android", target_os = "ios"))
))]
pub mod ui_fixture;

/// BootstrapClient resource wrapper – only present during SetupHost.
///
/// The setup wizard frontend accesses this to communicate with
/// [`BootstrapLocal`](lianyin_backend::lifecycle::bootstrap::BootstrapLocal).
#[derive(Resource, Clone)]
pub struct BootstrapClientResource(pub BootstrapClient);

#[derive(Resource, Clone)]
pub struct StartupRecoveryClientResource(pub StartupRecoveryClient);

#[derive(Clone, Debug)]
pub enum FrontendStartupMode {
    SetupHost,
    StartupPending,
    Activated,
    BlockingError(BlockingStartupError),
}

#[derive(Resource, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrontendStartupOptions {
    pub from_autostart: bool,
    pub start_hidden: bool,
    /// Set by the application build, independent of the user's sharing preference.
    pub local_preview: bool,
}

pub(crate) fn local_preview(world: &World) -> bool {
    world
        .get_resource::<FrontendStartupOptions>()
        .is_some_and(|options| options.local_preview)
}

#[derive(Clone)]
pub struct FrontendStartupInput {
    pub exit: Option<crate::host_exit::ExitControl>,
    pub logging: Option<lianyin_logging::LogControl>,
    pub mode: FrontendStartupMode,
    pub bootstrap_client: Option<BootstrapClient>,
    pub startup_recovery_client: Option<StartupRecoveryClient>,
    pub foreground_activation_rx: Option<crossbeam_channel::Receiver<()>>,
    pub foreground_activation_wake: Option<FrontendWakeHandle>,
    pub startup_options: FrontendStartupOptions,
}

#[derive(Resource, Clone)]
pub struct ForegroundActivationReceiver(pub crossbeam_channel::Receiver<()>);

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(Resource)]
struct MobileUiWake(FrontendWakeHandle);

#[cfg(any(target_os = "android", target_os = "ios"))]
fn register_mobile_ui_wake(wake: Res<MobileUiWake>, proxy: Res<bevy::winit::EventLoopProxyWrapper>) {
    let proxy = std::ops::Deref::deref(&*proxy).clone();
    if let Err(error) = wake.0.register(move || {
        proxy
            .send_event(bevy::winit::WinitUserEvent::WakeUp)
            .map_err(|e| e.to_string())
    }) {
        warn!(%error, "mobile UI wake registration failed");
    }
}

fn should_start_window_hidden(options: FrontendStartupOptions, mode: &FrontendStartupMode) -> bool {
    options.start_hidden
        && options.from_autostart
        && matches!(
            mode,
            FrontendStartupMode::StartupPending | FrontendStartupMode::Activated
        )
}

fn startup_input_missing_bootstrap_client_error() -> BlockingStartupError {
    BlockingStartupError {
        origin: BlockingErrorOrigin::ProcessStartup,
        stage: BlockingErrorStage::ActivationRuntime,
        kind: BlockingStartupErrorKind::ActivationRuntimeFailed {
            component: ActivationRuntimeFailureComponent::Other {
                component: "frontend_startup_input".to_string(),
            },
        },
        technical_message: "SetupHost startup requested without BootstrapClient".to_string(),
        recovery_actions: vec![StartupRecoveryAction::Exit],
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn register_foreground_activation_wake(
    wake_bus: Option<Res<plugin::desktop_wake::DesktopWakeBus>>,
    event_loop_proxy: Option<Res<bevy::winit::EventLoopProxyWrapper>>,
) {
    let (Some(wake_bus), Some(event_loop_proxy)) = (wake_bus, event_loop_proxy) else {
        return;
    };
    let proxy = std::ops::Deref::deref(&*event_loop_proxy).clone();
    wake_bus.register_callback(move || {
        proxy
            .send_event(bevy::winit::WinitUserEvent::WakeUp)
            .map_err(|error| error.to_string())
    });
}

#[cfg(test)]
mod startup_visibility_tests {
    use super::*;

    #[test]
    fn start_hidden_applies_only_for_normal_startup_modes() {
        assert!(should_start_window_hidden(
            FrontendStartupOptions {
                from_autostart: true,
                start_hidden: true,
                ..default()
            },
            &FrontendStartupMode::StartupPending
        ));
        assert!(!should_start_window_hidden(
            FrontendStartupOptions {
                from_autostart: true,
                start_hidden: true,
                ..default()
            },
            &FrontendStartupMode::SetupHost
        ));
    }

    #[test]
    fn blocking_error_never_starts_hidden() {
        let error = startup_input_missing_bootstrap_client_error();

        assert!(!should_start_window_hidden(
            FrontendStartupOptions {
                from_autostart: true,
                start_hidden: true,
                ..default()
            },
            &FrontendStartupMode::BlockingError(error)
        ));
    }
}

#[derive(Resource)]
pub struct ResourceClientCtx {
    pub invoke_sender: InvokeSender,
    pub emt_rx: UnboundedReceiver<Emt>,
    pub rt: tokio::runtime::Handle,
}

/// 后端启动门控（Android 专用）：在 Startup system 中发送信号，通知后端 NDK context 已就绪
#[cfg(target_os = "android")]
#[derive(Resource)]
struct BackendGate(std::sync::Arc<std::sync::Mutex<Option<std::sync::mpsc::SyncSender<()>>>>);

#[cfg(target_os = "android")]
pub fn run(
    rt: tokio::runtime::Handle,
    ivk_tx: Sender<Ivk>,
    emt_rx: UnboundedReceiver<Emt>,
    backend_gate: Option<std::sync::Arc<std::sync::Mutex<Option<std::sync::mpsc::SyncSender<()>>>>>,
    startup: FrontendStartupInput,
) {
    run_inner(rt, ivk_tx, emt_rx, backend_gate, startup);
}

#[cfg(not(target_os = "android"))]
pub fn run(
    rt: tokio::runtime::Handle,
    ivk_tx: Sender<Ivk>,
    emt_rx: UnboundedReceiver<Emt>,
    startup: FrontendStartupInput,
) {
    #[cfg(all(feature = "ui-debug", debug_assertions, not(target_os = "ios")))]
    run_inner(rt, ivk_tx, emt_rx, startup, None);
    #[cfg(not(all(feature = "ui-debug", debug_assertions, not(target_os = "ios"))))]
    run_inner(rt, ivk_tx, emt_rx, startup);
}

fn run_inner(
    rt: tokio::runtime::Handle,
    ivk_tx: Sender<Ivk>,
    emt_rx: UnboundedReceiver<Emt>,
    #[cfg(target_os = "android")] backend_gate: Option<
        std::sync::Arc<std::sync::Mutex<Option<std::sync::mpsc::SyncSender<()>>>>,
    >,
    startup: FrontendStartupInput,
    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    fixture: Option<ui_fixture::PageFixture>,
) {
    #[cfg(any(
        target_os = "android",
        target_os = "windows",
        target_os = "linux",
        feature = "perf-probe"
    ))]
    {
        let default_minimum = match std::env::consts::OS {
            "android" | "windows" => 2048,
            "linux" => 1024,
            _ => 0,
        };
        let active = bevy::ecs::query::initialize_parallel_query_min_rows(default_minimum);
        #[cfg(feature = "perf-probe")]
        tracing::info!(target: "lianyin_frontend::plugin::runtime_profile", active_minimum_rows = active, "PERF_POWER_QUERY_POLICY");
        #[cfg(all(target_os = "ios", feature = "perf-probe"))]
        if std::env::var("LIANYIN_PERF_POWER").as_deref() == Ok("1") {
            eprintln!("PERF_POWER_QUERY_POLICY active_minimum_rows={active}");
        }
        #[cfg(not(feature = "perf-probe"))]
        let _ = active;
    }
    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    let is_fixture = fixture.is_some();
    #[cfg(not(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    )))]
    let is_fixture = false;
    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    let offscreen = fixture.as_ref().is_some_and(|fixture| fixture.offscreen);
    trace_startup_milestone(StartupPhase::FrontendRunEntered, StartupOutcomeClass::Ok);
    info!("Building endpoint client...");

    let invoke_sender = InvokeSender { ivk_tx };
    let view_interests = playback_ingress::interests::spawn(&rt, &invoke_sender);

    #[cfg(target_os = "ios")]
    let ios_media = plugin::ios_media::Runtime::new(rt.clone(), &invoke_sender);
    #[cfg(target_os = "ios")]
    let emt_rx = ios_media.bridge(emt_rx);

    // Android: 在 emt 通道和 Bevy 之间插入 bridge 任务，
    // 拦截 PlayerStateChanged 直接更新 MediaSession 通知，确保后台时也能同步。
    #[cfg(target_os = "android")]
    let emt_rx = {
        let (bridge_tx, bridge_rx) = tokio::sync::mpsc::unbounded_channel();
        rt.spawn(async move {
            let mut original = emt_rx;
            loop {
                tokio::select! {
                    biased;
                    _ = bridge_tx.closed() => break,
                    emt = original.recv() => {
                        let Some(emt) = emt else {
                            break;
                        };
                        match &emt {
                            Emt::ControlAuthorityChanged(snapshot) => {
                                plugin::android_media::sync_control_authority_background(snapshot);
                            }
                            Emt::ZoneSyncChanged(message) => {
                                plugin::android_media::sync_zone_sync_background(&message.snapshot);
                            }
                            Emt::ZoneSharedObservationChanged(observation) => {
                                plugin::android_media::sync_shared_observation_background(observation);
                            }
                            Emt::PlayerStateChanged(state) => {
                                plugin::android_media::sync_player_state_background(state);
                            }
                            Emt::MusicMetadataUpdated(musics) => {
                                plugin::android_media::sync_music_metadata_background(&musics.metas);
                            }
                            Emt::RemoteCoversDownloaded(msg) => {
                                plugin::android_media::sync_remote_covers_downloaded_background(msg);
                            }
                            _ => {}
                        }
                        if bridge_tx.send(emt).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        bridge_rx
    };

    let default_plugins = DefaultPlugins.build().disable::<LogPlugin>();
    #[cfg(feature = "perf-probe")]
    let runtime_profile = plugin::runtime_profile::RuntimeProfile::from_env();
    #[cfg(feature = "perf-probe")]
    let default_plugins = runtime_profile.configure_pools(default_plugins);

    // AssetPlugin.file_path：桌面走 runtime_assets::desktop_asset_root()（exe 旁 + debug 源码 fallback）；
    // Android 保留 AndroidAssetReader 默认（走 APK assets）。
    #[cfg(not(target_os = "android"))]
    let default_plugins = default_plugins.set(AssetPlugin {
        file_path: crate::runtime_assets::desktop_asset_root()
            .to_string_lossy()
            .into_owned(),
        ..default()
    });

    // 桌面端：TrayPlugin 接管窗口关闭行为，禁用默认 close_when_requested；
    // 同时设置 i18n 窗口标题（zh-CN → "涟音"，en → "LianYin"）。

    // 同步加载前端设置（主题等），避免启动时 UI 闪烁
    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    let frontend_store = fixture
        .as_ref()
        .map_or_else(frontend_store::FrontendStore::new, |fixture| {
            frontend_store::FrontendStore::in_config_dir(fixture.config_dir.clone())
        });
    #[cfg(not(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    )))]
    let frontend_store = frontend_store::FrontendStore::new();
    let frontend_settings = frontend_store.load_settings();
    let default_plugins = render_backend::configure(default_plugins, frontend_settings.render_backend);
    let appearance = ui::view::settings::theme::Appearance::from_settings(&frontend_settings);
    let initial_theme = appearance.theme();
    info!(theme = %frontend_settings.theme_id, "Loaded frontend settings");

    // 同步构建 i18n（重启生效模式，全生命周期不变）
    let locale = crate::i18n::resolve_effective_locale(&frontend_settings);
    let i18n = crate::i18n::build_i18n(&locale);

    // 启动期资源完整性校验（缺失时保留错误对象，由 UiPlugin 进入最小错误态）
    let fatal_asset_error = crate::runtime_assets::validate_startup_assets().err();
    if let Some(e) = &fatal_asset_error {
        tracing::error!(
            reason = %e.reason,
            missing_count = e.missing.len(),
            "fatal: startup asset validation failed"
        );
    }

    let FrontendStartupInput {
        exit,
        logging,
        mode,
        bootstrap_client,
        startup_recovery_client,
        foreground_activation_rx,
        foreground_activation_wake,
        startup_options,
    } = startup;
    let start_hidden = should_start_window_hidden(startup_options, &mode);
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let initial_gui_lifecycle_state = match &mode {
        FrontendStartupMode::SetupHost if bootstrap_client.is_some() => lifecycle::GuiLifecycleState::SetupHost,
        FrontendStartupMode::SetupHost | FrontendStartupMode::BlockingError(_) => {
            lifecycle::GuiLifecycleState::BlockingErrorHost
        }
        FrontendStartupMode::StartupPending => lifecycle::GuiLifecycleState::StartupPending,
        FrontendStartupMode::Activated => lifecycle::GuiLifecycleState::Activated,
    };

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let desktop_wake_bus =
        plugin::desktop_wake::DesktopWakeBus::new(foreground_activation_wake.clone().unwrap_or_default());
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let terminal_exit_wake_handle = desktop_wake_bus.handle();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let desktop_wake_context = plugin::desktop_wake::DesktopWakeContextStore::default();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    if fatal_asset_error.is_some() {
        desktop_wake_context.update_snapshot(
            plugin::desktop_wake::DesktopWakeContextSnapshot::fatal_asset_short_circuit(
                start_hidden,
                startup_options.from_autostart,
                initial_gui_lifecycle_state.clone(),
            ),
        );
    } else {
        desktop_wake_context.update_snapshot(plugin::desktop_wake::DesktopWakeContextSnapshot::startup_boundary(
            start_hidden,
            startup_options.from_autostart,
            initial_gui_lifecycle_state.clone(),
        ));
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let desktop_emit_bridge_health = plugin::desktop_wake::DesktopEmitBridgeHealthShared::default();

    #[cfg(any(target_os = "android", target_os = "ios"))]
    let mobile_ui_wake = foreground_activation_wake.unwrap_or_default();
    let (playback_ingress, emt_rx) = playback_ingress::spawn(
        &rt,
        emt_rx,
        playback_ingress::RuntimeInputs {
            backend: Some(invoke_sender.ivk_tx.downgrade()),
            interests: Some(view_interests.clone()),
            visibility: None,
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            ui_wake: None,
            #[cfg(any(target_os = "android", target_os = "ios"))]
            ui_wake: Some(mobile_ui_wake.clone()),
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            wake: Some(plugin::desktop_wake::LatestPlaybackWake::new(
                desktop_wake_bus.handle(),
                view_interests.clone(),
            )),
        },
    );
    let player_state_cache = ui::player_state_cache::PlayerStateCache::with_store(playback_ingress.store());
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let emt_rx = plugin::desktop_wake::spawn_desktop_emit_bridge(
        &rt,
        emt_rx,
        desktop_wake_bus.handle(),
        desktop_wake_context.reader(),
        desktop_emit_bridge_health.clone(),
    );

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let default_plugins = {
        let window_title = i18n.t("app-name");
        #[cfg(feature = "perf-probe")]
        let replay = runtime_profile.has_scroll_replay();
        #[cfg(not(feature = "perf-probe"))]
        let replay = false;
        info!(locale = %locale, title = %window_title, start_hidden, "Starting frontend app...");
        default_plugins.set(bevy::window::WindowPlugin {
            primary_window: Some(bevy::window::Window {
                title: window_title.into(),
                visible: !start_hidden,
                focused: !replay,
                mode: plugin::display_mode::window_mode(frontend_settings.display_mode),
                ..default()
            }),
            primary_cursor_options: Some(bevy::window::CursorOptions {
                hit_test: !replay,
                ..default()
            }),
            close_when_requested: is_fixture,
            ..default()
        })
    };

    // Match the locked Bevy mobile host: a windowed default supplies desktop
    // dimensions to UIKit instead of allowing it to use the screen bounds.
    #[cfg(target_os = "ios")]
    let default_plugins = default_plugins.set(bevy::window::WindowPlugin {
        primary_window: Some(bevy::window::Window {
            title: i18n.t("app-name").into(),
            resizable: false,
            mode: bevy::window::WindowMode::BorderlessFullscreen(bevy::window::MonitorSelection::Primary),
            ..default()
        }),
        ..default()
    });

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let default_plugins = default_plugins
        .build()
        .disable::<bevy::app::TerminalCtrlCHandlerPlugin>();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let default_plugins = if is_fixture {
        default_plugins.disable::<bevy::gilrs::GilrsPlugin>()
    } else {
        default_plugins
    };

    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    let default_plugins = if offscreen {
        ui_fixture::offscreen_plugins(default_plugins)
    } else {
        default_plugins
    };

    let mut binding = App::new();
    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    if let Some(fixture) = fixture {
        ui_fixture::install(&mut binding, fixture);
    }
    let app = binding
        .set_error_handler(warn)
        .insert_resource(player_state_cache)
        .insert_resource(playback_ingress)
        .insert_resource(view_interests.clone())
        .insert_resource(initial_winit_settings(start_hidden))
        .insert_resource(ResourceClientCtx {
            invoke_sender,
            emt_rx,
            rt: rt.clone(),
        })
        // .insert_resource(DebugPickingMode::Normal)
        .insert_resource(startup_options)
        .insert_resource(i18n);
    if let Some(exit) = exit {
        app.insert_resource(exit);
    }
    if let Some(logging) = logging {
        if let Some(files) = logging.files() {
            app.insert_resource(file_logging::LogFiles(files));
        }
        app.insert_resource(file_logging::ProcessLogControl(logging));
    }
    if let Some(client) = bootstrap_client.clone() {
        app.insert_resource(BootstrapClientResource(client));
    }
    if let Some(client) = startup_recovery_client {
        app.insert_resource(StartupRecoveryClientResource(client));
    }
    if let Some(rx) = foreground_activation_rx {
        app.insert_resource(ForegroundActivationReceiver(rx));
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    app.insert_resource(MobileUiWake(mobile_ui_wake))
        .add_systems(Startup, register_mobile_ui_wake);
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        app.insert_resource(initial_desktop_window_power_state(start_hidden));
        app.insert_resource(initial_desktop_window_power_timing(start_hidden));
        app.insert_resource(desktop_wake_bus);
        app.insert_resource(desktop_wake_context);
        app.insert_resource(desktop_emit_bridge_health);
        plugin::desktop_wake::install_desktop_wake_systems(app);
        app.init_resource::<FrontendUpdateDiagnostics>()
            .add_systems(Startup, register_foreground_activation_wake)
            .add_systems(Update, log_frontend_update_count_per_5s);
    }
    app.add_plugins(default_plugins)
        .add_plugins(plugin::frame_rate_limit::FrameRateLimitPlugin(
            frontend_settings.frame_rate_limit,
        ))
        .insert_resource(ui::view::musiclists::MusiclistRows(frontend_settings.musiclist_rows))
        .insert_resource(ui::view::home::HomeShortcutsOpen(frontend_settings.home_shortcuts_open))
        .insert_resource(ui::view::player::preferences::Preferences::from_settings(
            &frontend_settings,
        ))
        .insert_resource(plugin::display_mode::DisplayPreferences::from(&frontend_settings))
        .insert_resource(plugin::update_check::UpdateCheckState::new(
            frontend_settings.check_updates && !is_fixture,
        ))
        .add_plugins(plugin::update_check::UpdateCheckPlugin)
        .insert_resource(UiScale(frontend_settings.ui_scale.factor()))
        // .add_plugins(DebugPickingPlugin)
        .add_plugins(EmitHandlerPlugin)
        .add_plugins(ViewportPlugin)
        .add_plugins(plugin::safe_area::SafeAreaPlugin)
        .add_plugins(lifecycle::GuiLifecyclePlugin);

    app.add_plugins(plugin::display_mode::DisplayModePlugin);

    #[cfg(all(feature = "ui-debug", debug_assertions, not(target_os = "android")))]
    app.add_plugins(ui_debug::UiDebugPlugin);

    #[cfg(all(
        feature = "ui-debug",
        debug_assertions,
        not(any(target_os = "android", target_os = "ios"))
    ))]
    if offscreen {
        ui_fixture::install_offscreen(app);
    }

    match mode {
        FrontendStartupMode::SetupHost => {
            if bootstrap_client.is_some() {
                app.insert_state(lifecycle::GuiLifecycleState::SetupHost);
            } else {
                tracing::error!("SetupHost startup requested without BootstrapClient");
                app.insert_resource(lifecycle::BlockingStartupErrorResource {
                    error: startup_input_missing_bootstrap_client_error(),
                });
                app.insert_state(lifecycle::GuiLifecycleState::BlockingErrorHost);
            }
        }
        FrontendStartupMode::StartupPending => {
            app.insert_state(lifecycle::GuiLifecycleState::StartupPending);
        }
        FrontendStartupMode::Activated => {
            app.insert_state(lifecycle::GuiLifecycleState::Activated);
        }
        FrontendStartupMode::BlockingError(error) => {
            app.insert_resource(lifecycle::BlockingStartupErrorResource { error });
            app.insert_state(lifecycle::GuiLifecycleState::BlockingErrorHost);
        }
    }

    // 资源致命缺失：在 UiPlugin 挂载前同步注入 Resource，让 UiPlugin 短路。
    if let Some(err) = fatal_asset_error {
        app.insert_resource(err)
            .insert_resource(crate::runtime_assets::FatalAssetShortCircuit);
    }

    if !app
        .world()
        .contains_resource::<runtime_assets::FatalAssetShortCircuit>()
    {
        ui::view::player::scene::install(app);
        ui::view::player::panels::install(app);
        ui::view::player::install_typography(app);
    }

    app.add_plugins(ui::UiPlugin)
        .add_plugins(plugin::debug::DebugPlugin)
        .add_plugins(plugin::async_task::AsyncTaskPlugin)
        .add_plugins(plugin::ui_redraw_burst::UiRedrawBurstPlugin)
        .add_plugins(plugin::font_manager::FontManagerPlugin)
        // .add_plugins(bevy::dev_tools::fps_overlay::FpsOverlayPlugin {
        //     config: bevy::dev_tools::fps_overlay::FpsOverlayConfig {
        //         text_config: bevy::text::TextFont {
        //             font_size: 16.0,
        //             ..Default::default()
        //         },
        //         ..Default::default()
        //     },
        // })
        // 覆盖 UiWidgetPlugin 的默认主题，使用用户保存的主题
        .insert_resource(initial_theme)
        .insert_resource(appearance)
        .insert_resource(frontend_store)
        .add_systems(PreStartup, enable_startup_tracing)
        .add_systems(Startup, (spawn_main_ui_camera, name_primary_window))
        .add_systems(PostStartup, trace_named_startup_entities)
        .add_systems(Update, trace_frontend_first_update.run_if(run_once));
    ui::view::settings::theme::install(app);

    // Install the design system after UiPlugin's tab-navigation plugin. Render
    // hosts own these GPU plugins; PlayerViewPlugin also runs in headless tests.
    if !app
        .world()
        .contains_resource::<runtime_assets::FatalAssetShortCircuit>()
    {
        app.add_plugins((
            ui_widget::design_system::DesignSystemPlugin,
            bevy_liquid_glass::LiquidGlassPlugin,
        ));
    }

    #[cfg(target_os = "ios")]
    plugin::ios_media::install(app, ios_media);
    #[cfg(target_os = "ios")]
    app.add_systems(Update, plugin::ios::sync_appearance);

    // Android: 注入门控 Resource，在 Startup 中发送信号通知后端 NDK context 已就绪
    #[cfg(target_os = "android")]
    {
        app.add_plugins(plugin::android_system_bars::AndroidSystemBarsPlugin);
        app.add_plugins(plugin::android_media::AndroidMediaPlugin);
        app.add_systems(Startup, || {
            if let Some(android_app) = bevy::android::ANDROID_APP.get() {
                lianyin_device_name::init_android_runtime_context(
                    android_app.vm_as_ptr(),
                    android_app.activity_as_ptr(),
                );
                info!("Android runtime context registered for startup recovery");
            } else {
                error!("Android runtime context unavailable for startup recovery");
            }
        });
        // 首帧 Update 时关闭 Android 原生 Splash Screen
        app.add_systems(
            Update,
            (|| {
                plugin::android_media::dismiss_splash();
                info!("Android splash screen dismissed");
            })
            .run_if(run_once),
        );
        if let Some(gate) = backend_gate {
            app.insert_resource(BackendGate(gate));
            app.add_systems(Startup, |gate: Res<BackendGate>| {
                if let Some(android_app) = bevy::android::ANDROID_APP.get() {
                    lianyin_device_name::init_android_runtime_context(
                        android_app.vm_as_ptr(),
                        android_app.activity_as_ptr(),
                    );
                }
                if let Ok(mut lock) = gate.0.lock() {
                    if let Some(sender) = lock.take() {
                        let _ = sender.send(());
                        info!("Backend gate opened: NDK context ready");
                    }
                }
            });
        }
    }

    // 桌面端：系统托盘（关闭→隐藏 / 最小化拦截）+ 窗口图标
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        if !is_fixture {
            app.add_plugins(plugin::terminal_exit::TerminalExitWakePlugin::new(
                terminal_exit_wake_handle,
            ));
            app.add_plugins((plugin::tray::TrayPlugin, plugin::desktop_media::DesktopMediaPlugin));
            app.add_plugins(plugin::window_icon::WindowIconPlugin);
        }
    }

    trace_startup_milestone(StartupPhase::FrontendAppAssembled, StartupOutcomeClass::Ok);
    #[cfg(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos",
        target_os = "android",
        target_os = "ios"
    ))]
    plugin::schedule_execution::install(app);
    #[cfg(feature = "perf-probe")]
    runtime_profile.install(app);
    info!("Running frontend app...");
    app.run();
    view_interests.clear();
}

pub(crate) fn trace_startup_entity(phase: StartupPhase, entity: Entity, entity_name: &str, entity_kind: &'static str) {
    let milestone = startup_milestone(phase, StartupOutcomeClass::Ok);
    tracing::info!(
        target: "startup",
        startup_run = milestone.startup_run,
        phase = milestone.phase.as_str(),
        elapsed_ms = milestone.elapsed_ms,
        outcome_class = milestone.outcome.as_str(),
        entity = ?entity,
        entity_name,
        entity_kind,
        "startup entity milestone"
    );
}

fn spawn_main_ui_camera(mut commands: Commands) {
    commands.spawn((
        Camera2d,
        // Native UI uses the single-sample attachment. The player's scene
        // cameras configure their own antialiasing independently.
        Msaa::Off,
        IsDefaultUiCamera,
        bevy::camera::CompositingSpace::Srgb,
        ui::view::player::scene::PlayerUiCamera,
        Name::new("main_ui_camera"),
    ));
}

fn name_primary_window(mut commands: Commands, windows: Query<(Entity, Option<&Name>), With<PrimaryWindow>>) {
    let Ok((entity, name)) = windows.single() else {
        return;
    };
    if name.is_none() {
        commands.entity(entity).insert(Name::new("primary_window"));
    }
}

fn trace_named_startup_entities(
    windows: Query<(Entity, &Name), With<PrimaryWindow>>,
    cameras: Query<(Entity, &Name), With<Camera2d>>,
) {
    if let Ok((entity, name)) = windows.single() {
        trace_startup_entity(
            StartupPhase::FrontendPrimaryWindowReady,
            entity,
            name.as_str(),
            "primary_window",
        );
    }
    for (entity, name) in &cameras {
        if name.as_str() == "main_ui_camera" {
            trace_startup_entity(
                StartupPhase::FrontendMainCameraReady,
                entity,
                "main_ui_camera",
                "camera",
            );
        }
    }
}

fn trace_frontend_first_update() {
    trace_startup_milestone(StartupPhase::FrontendFirstUpdate, StartupOutcomeClass::Ok);
}

#[cfg(test)]
#[test]
fn startup_entities_receive_semantic_names_without_overwriting_existing_name() {
    let mut app = App::new();
    let unnamed_window = app.world_mut().spawn(PrimaryWindow).id();
    app.add_systems(Startup, (spawn_main_ui_camera, name_primary_window));

    app.update();

    assert_eq!(
        app.world().get::<Name>(unnamed_window).map(Name::as_str),
        Some("primary_window")
    );
    let camera_names = app
        .world_mut()
        .query_filtered::<&Name, With<Camera2d>>()
        .iter(app.world())
        .map(Name::as_str)
        .collect::<Vec<_>>();
    assert_eq!(camera_names, vec!["main_ui_camera"]);

    let mut app_with_named_window = App::new();
    let named_window = app_with_named_window
        .world_mut()
        .spawn((PrimaryWindow, Name::new("existing_primary_window")))
        .id();
    app_with_named_window.add_systems(Startup, name_primary_window);
    app_with_named_window.update();
    assert_eq!(
        app_with_named_window
            .world()
            .get::<Name>(named_window)
            .map(Name::as_str),
        Some("existing_primary_window")
    );
}

#[cfg(test)]
#[test]
fn pooled_card_grid_external_refreshes_after_expand() {
    crate::ui::widget::pooled_card_grid::tests::pooled_card_grid_external_refreshes_after_expand();
}

#[cfg(test)]
#[test]
fn pooled_card_grid_external_recomputes_on_geometry_change() {
    crate::ui::widget::pooled_card_grid::tests::pooled_card_grid_external_recomputes_on_geometry_change();
}

#[cfg(test)]
#[test]
fn pooled_card_grid_self_owned_path_still_reuses_visible_range() {
    crate::ui::widget::pooled_card_grid::tests::pooled_card_grid_self_owned_path_still_reuses_visible_range();
}

#[cfg(test)]
#[test]
fn widget_lib_item_skips_cover_load_when_hash_empty() {
    crate::ui::widget::pooled_card_grid::tests::widget_lib_item_skips_cover_load_when_hash_empty();
}

#[cfg(test)]
#[test]
fn app_winit_settings_use_unified_power_baseline() {
    let settings = crate::plugin::window_power::desktop_winit_settings();

    assert_eq!(
        settings.focused_mode,
        bevy::winit::UpdateMode::reactive(std::time::Duration::from_secs_f32(1.0 / 30.0))
    );
    assert_eq!(
        settings.unfocused_mode,
        bevy::winit::UpdateMode::reactive_low_power(std::time::Duration::from_secs(60))
    );
}

#[cfg(test)]
#[test]
fn library_folder_card_requests_remote_cover_only_with_source() {
    crate::ui::widget::pooled_card_grid::tests::library_folder_card_requests_remote_cover_only_with_source();
}

// App-specific projection supplied to the shared development BRP helper.
#[cfg(all(feature = "ui-debug", debug_assertions, not(target_os = "android")))]
fn debug_page_snapshot(world: &bevy::prelude::World) -> Option<serde_json::Value> {
    world
        .get_resource::<router_setup::PageNavigationState>()
        .map(|navigation| {
            serde_json::json!({"route":navigation.current().map(|page|page.route_id.as_str()),
            "instance":navigation.current().and_then(|page|page.instance()).map(bevy::prelude::Entity::to_bits),
            "depth":navigation.depth(),"pending":navigation.has_pending(),
            "player_scene": world.get_resource::<lianyin_player_scene::SceneActivity>().map(|activity| {
                serde_json::json!({"needs_redraw": activity.needs_redraw,
                    "offscreen_cameras": world.iter_entities().filter_map(|entity| {
                        let camera = entity.get::<bevy::prelude::Camera>()?;
                        let target = entity.get::<bevy::camera::RenderTarget>()?;
                        matches!(target, bevy::camera::RenderTarget::Image(_)).then(|| {
                            serde_json::json!({"entity":entity.id().to_bits(), "active":camera.is_active})
                        })
                    }).collect::<Vec<_>>()})
            })})
        })
}
