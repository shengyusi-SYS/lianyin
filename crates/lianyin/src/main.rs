// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(all(target_os = "windows", not(debug_assertions)), windows_subsystem = "windows")]
// Desktop startup recovery composes the backend activation futures beyond the
// default query depth. Android includes this file as a module, not a crate root.
#![cfg_attr(not(target_os = "android"), recursion_limit = "256")]

#[cfg(target_os = "ios")]
mod ios;

use std::time::Duration;

use bevy::prelude::*;
use lianyin_backend::cli::gui_host::GuiCliHost;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use lianyin_backend::cli::{invoke_client::InvokeClient, transport::CliListener};
use lianyin_backend::lifecycle::startup_error;
use lianyin_backend::lifecycle::{
    activated::ActivatedRuntime,
    activation_coordinator::{
        ActivationCoordinator, ActivationCoordinatorInput, ActivationOrigin, ActivationOutcome,
        ActivationRecoveryController, AndroidBackendGate, CommercialWarningPresentation, StartupRecoveryCommandEffect,
    },
    control_socket::{ForegroundActivationSender, spawn_control_socket_listener},
    instance::{ExistingInstancePolicy, InstanceStartupDecision},
    platform_paths,
    shutdown::finish_storage,
    storage::StorageOwner,
};
use lianyin_frontend::host_exit::{ExitControl, Progress, Stage};
use lianyin_frontend::{FrontendStartupInput, FrontendStartupMode, FrontendStartupOptions};
use lianyin_share::frontend_wake::FrontendWakeHandle;
use lianyin_share::startup_diagnostics::{
    StartupFailureClass, StartupOutcomeClass, StartupPhase, eprintln_startup_milestone, initialize_startup_diagnostics,
};
use lianyin_share::structs::{
    bootstrap::{StartupRecoveryClient, StartupRecoveryCommand, StartupRecoveryEnvelope, StartupRecoveryResult},
    emit::Emt,
    invoke::Ivk,
    lifecycle::{
        ActivationRuntimeFailureComponent, AppLifecycle, BlockingErrorOrigin, BlockingErrorStage, BlockingStartupError,
        BlockingStartupErrorKind,
    },
};
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{Receiver, Sender, UnboundedReceiver, UnboundedSender};

#[cfg(feature = "tracy")]
#[global_allocator]
static ALLOC: tracy_client::ProfiledAllocator<std::alloc::System> =
    tracy_client::ProfiledAllocator::new(std::alloc::System, 100);

#[cfg(target_os = "windows")]
const UNPACKAGED_WINDOWS_APP_USER_MODEL_ID: &str = "EZTools.Lianyin";

#[cfg(target_os = "windows")]
const WINDOWS_RUNTIME_MUTEX_NAME: &str = r"Local\EZTools.Lianyin.Runtime";

#[cfg(target_os = "windows")]
#[derive(Debug)]
struct WindowsRuntimeMutexGuard {
    handle: windows::Win32::Foundation::HANDLE,
    close: fn(windows::Win32::Foundation::HANDLE),
}

#[cfg(target_os = "windows")]
impl Drop for WindowsRuntimeMutexGuard {
    fn drop(&mut self) {
        (self.close)(self.handle);
    }
}

#[cfg(target_os = "windows")]
fn acquire_windows_runtime_mutex_with(
    create: impl FnOnce(&str) -> windows::core::Result<windows::Win32::Foundation::HANDLE>,
    close: fn(windows::Win32::Foundation::HANDLE),
) -> anyhow::Result<WindowsRuntimeMutexGuard> {
    let handle = create(WINDOWS_RUNTIME_MUTEX_NAME).map_err(anyhow::Error::from)?;
    Ok(WindowsRuntimeMutexGuard { handle, close })
}

#[cfg(target_os = "windows")]
fn acquire_windows_runtime_mutex() -> anyhow::Result<WindowsRuntimeMutexGuard> {
    acquire_windows_runtime_mutex_with(
        |name| {
            let name = windows::core::HSTRING::from(name);
            // SAFETY: `name` owns a valid, NUL-terminated UTF-16 buffer for the
            // duration of the call; default security and non-owned acquisition
            // are intentional because this mutex is an installation presence signal.
            unsafe { windows::Win32::System::Threading::CreateMutexW(None, false, &name) }
        },
        |handle| {
            // SAFETY: the guard owns the handle returned by `CreateMutexW` and
            // invokes this callback exactly once when the guard is dropped.
            let _ = unsafe { windows::Win32::Foundation::CloseHandle(handle) };
        },
    )
}

#[cfg(target_os = "windows")]
fn windows_runtime_mutex_startup_error(error: anyhow::Error) -> BlockingStartupError {
    startup_error::instance_lock_io_failed(format!("Windows runtime mutex creation failed: {error}"))
}

#[cfg(target_os = "windows")]
fn apply_unpacked_windows_identity(
    setter: impl FnOnce(&str) -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    setter(UNPACKAGED_WINDOWS_APP_USER_MODEL_ID)
}

#[cfg(target_os = "windows")]
fn set_unpacked_windows_process_identity() -> windows::core::Result<()> {
    apply_unpacked_windows_identity(|app_user_model_id| {
        let app_user_model_id = windows::core::HSTRING::from(app_user_model_id);

        // SAFETY: `app_user_model_id` owns a valid, NUL-terminated UTF-16 buffer
        // that remains alive for the duration of the Windows API call.
        unsafe { windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID(&app_user_model_id) }
    })
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct StartupLaunchOptions {
    from_autostart: bool,
    start_hidden: bool,
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    test_profile: bool,
}

impl StartupLaunchOptions {
    fn parse_env() -> Self {
        Self::parse_from(std::env::args())
    }

    fn parse_from<I, S>(args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut options = Self::default();
        for arg in args.into_iter().skip(1) {
            match arg.as_ref() {
                "--from-autostart" => options.from_autostart = true,
                "--start-hidden" => options.start_hidden = true,
                #[cfg(not(any(target_os = "android", target_os = "ios")))]
                "--test-profile" => options.test_profile = true,
                _ => {}
            }
        }
        options
    }

    fn frontend_options(self) -> FrontendStartupOptions {
        FrontendStartupOptions {
            from_autostart: self.from_autostart,
            start_hidden: self.start_hidden,
            local_preview: cfg!(feature = "local-preview"),
        }
    }
}

#[cfg(not(target_os = "android"))]
fn foreground_activation_wake_for_frontend(handle: &FrontendWakeHandle) -> Option<FrontendWakeHandle> {
    Some(handle.clone())
}

#[cfg(target_os = "android")]
fn foreground_activation_wake_for_frontend(_handle: &FrontendWakeHandle) -> Option<FrontendWakeHandle> {
    None
}

// 使用 bevy_main 宏自动处理 Android 入口点
#[bevy_main]
pub fn main() {
    let launch_options = StartupLaunchOptions::parse_env();
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    // SAFETY: before creating the Bevy app, Tokio runtime, or backend threads.
    unsafe {
        lianyin_backend::installed_audio::configure()
    };
    #[cfg(target_os = "ios")]
    let initial_data_dir = Some(ios::data_dir());
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let initial_data_dir = launch_options
        .test_profile
        .then(|| lianyin_share::resolve_data_dir(None).with_file_name("lianyin-test"));
    #[cfg(not(target_os = "android"))]
    if let Err(error) = lianyin_share::initialize_data_dir(initial_data_dir) {
        show_native_blocking_error(&startup_error::storage_open_failed(error.to_string()));
        return;
    }
    #[cfg(target_os = "ios")]
    if let Err(error) = ios::prepare_media_directory() {
        show_native_blocking_error(&startup_error::storage_open_failed(error.to_string()));
        return;
    }
    initialize_startup_diagnostics();
    lianyin_share::startup_diagnostics::trace_startup_milestone(StartupPhase::ProcessEntry, StartupOutcomeClass::Ok);

    #[cfg(target_os = "windows")]
    if let Err(error) = set_unpacked_windows_process_identity() {
        eprintln!(
            "[init] Failed to set Windows unpackaged process identity (HRESULT=0x{:08X})",
            error.code().0 as u32
        );
    }

    // Android: 在最早时机设置数据目录（ANDROID_APP 由 bevy_main 宏在调用 main() 前初始化）
    #[cfg(target_os = "android")]
    {
        if let Some(app) = bevy::android::ANDROID_APP.get() {
            if let Some(data_path) = app.internal_data_path() {
                eprintln!("[init] Android private data directory ready");
                lianyin_share::set_android_data_dir(data_path);
            } else {
                eprintln!("[init] Failed to get Android internal_data_path, using fallback");
            }
        }
    }

    let mut logging = match lianyin_logging::LogRuntime::start_with_preferences(
        lianyin_share::log_dir(),
        lianyin_share::data_dir().join("config/logging.json"),
    ) {
        Ok(runtime) => Some(runtime),
        Err(error) => {
            eprintln!("Process logging initialization failed: {error}");
            None
        }
    };
    lianyin_share::startup_diagnostics::enable_startup_tracing();
    info!(
        version = env!("CARGO_PKG_VERSION"),
        revision = env!("LIANYIN_BUILD_REVISION"),
        "Starting LianYin"
    );

    // 在单独的线程中创建和运行 tokio runtime
    // 显式接收退出请求，结清 CLI 与 Invoke 再关闭后端运行期
    let (tx, rx) = crossbeam_channel::bounded(0);
    let (startup_tx, startup_rx) = crossbeam_channel::bounded::<FrontendStartupInput>(1);
    let (backend_done_tx, backend_done_rx) = crossbeam_channel::bounded::<()>(1);

    let (ivk_tx, ivk_rx) = tokio::sync::mpsc::channel::<Ivk>(32); // UI -> Background
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let cli_invoke = InvokeClient::new(ivk_tx.clone());
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let (cli_frontend_closed_tx, cli_frontend_closed_rx) = tokio::sync::oneshot::channel::<()>();
    let (emt_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel::<Emt>(); // Background -> UI
    let (foreground_activation_tx, foreground_activation_rx) = crossbeam_channel::unbounded::<()>();
    let frontend_wake_handle = FrontendWakeHandle::default();
    let (startup_recovery_tx, mut startup_recovery_rx) = tokio::sync::mpsc::channel::<StartupRecoveryEnvelope>(16);
    let startup_recovery_client = StartupRecoveryClient::new(startup_recovery_tx);

    #[cfg(target_os = "windows")]
    let _windows_runtime_mutex_guard = if launch_options.test_profile {
        None
    } else {
        match acquire_windows_runtime_mutex() {
            Ok(guard) => Some(guard),
            Err(error) => {
                run_blocking_error_frontend_or_native(
                    &mut logging,
                    windows_runtime_mutex_startup_error(error),
                    ivk_tx,
                    emt_rx,
                    foreground_activation_rx,
                    foreground_activation_wake_for_frontend(&frontend_wake_handle),
                    launch_options,
                );
                return;
            }
        }
    };

    // Step 3: 单实例协调 —— 获取 InstanceOwnerToken
    // 桌面端使用 FsInstanceLock（fslock-guard 跨进程文件锁）；
    // Android 使用 AndroidInstanceLock（Android 按包隔离，无需跨进程文件锁）。
    #[cfg(not(target_os = "android"))]
    let mut instance_lock = {
        if let Err(error) = lianyin_backend::lifecycle::platform_paths::prepare_runtime_dir() {
            run_blocking_error_frontend_or_native(
                &mut logging,
                startup_error::instance_lock_io_failed(format!(
                    "I/O error preparing instance runtime directory: {error}"
                )),
                ivk_tx,
                emt_rx,
                foreground_activation_rx,
                foreground_activation_wake_for_frontend(&frontend_wake_handle),
                launch_options,
            );
            return;
        }
        let lock_path = lianyin_backend::lifecycle::platform_paths::lock_file_path();
        if let Some(parent) = lock_path.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            run_blocking_error_frontend_or_native(
                &mut logging,
                startup_error::instance_lock_io_failed(format!("I/O error preparing instance lock directory: {error}")),
                ivk_tx,
                emt_rx,
                foreground_activation_rx,
                foreground_activation_wake_for_frontend(&frontend_wake_handle),
                launch_options,
            );
            return;
        }
        lianyin_backend::lifecycle::instance::FsInstanceLock::new(lock_path)
    };
    #[cfg(target_os = "android")]
    let mut instance_lock = lianyin_backend::lifecycle::instance::AndroidInstanceLock::default();
    #[cfg(target_os = "ios")]
    let socket_path = String::new();
    #[cfg(not(target_os = "ios"))]
    let socket_path = match lianyin_backend::lifecycle::platform_paths::control_socket_path() {
        Ok(path) => path.to_string_lossy().to_string(),
        Err(error) => {
            run_blocking_error_frontend_or_native(
                &mut logging,
                startup_error::control_socket_unavailable(error.to_string()),
                ivk_tx,
                emt_rx,
                foreground_activation_rx,
                foreground_activation_wake_for_frontend(&frontend_wake_handle),
                launch_options,
            );
            return;
        }
    };
    let existing_instance_policy = if launch_options.from_autostart && launch_options.start_hidden {
        ExistingInstancePolicy::NoActivate
    } else {
        ExistingInstancePolicy::ActivateWindow
    };
    let coordinator =
        match lianyin_backend::lifecycle::instance::InstanceCoordinator::try_acquire_or_activate_with_policy(
            &mut instance_lock,
            &socket_path,
            existing_instance_policy,
        ) {
            InstanceStartupDecision::Owner(coordinator) => coordinator,
            InstanceStartupDecision::ExistingInstanceActivated => return,
            InstanceStartupDecision::BlockingError(error) => {
                run_blocking_error_frontend_or_native(
                    &mut logging,
                    error,
                    ivk_tx,
                    emt_rx,
                    foreground_activation_rx,
                    foreground_activation_wake_for_frontend(&frontend_wake_handle),
                    launch_options,
                );
                return;
            }
        };

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    let control_socket_listener = match spawn_control_socket_listener(
        coordinator.owner_token(),
        socket_path,
        ForegroundActivationSender::with_wake(foreground_activation_tx, frontend_wake_handle.clone()),
    ) {
        Ok(listener) => listener,
        Err(error) => {
            run_blocking_error_frontend_or_native(
                &mut logging,
                startup_error::control_socket_unavailable(error.to_string()),
                ivk_tx,
                emt_rx,
                foreground_activation_rx,
                foreground_activation_wake_for_frontend(&frontend_wake_handle),
                launch_options,
            );
            return;
        }
    };
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let _ = foreground_activation_tx;

    let exit = ExitControl::new(frontend_wake_handle.clone());
    let backend_exit = exit.clone();
    let frontend_foreground_activation_rx = foreground_activation_rx.clone();
    let frontend_startup_wake_handle = frontend_wake_handle.clone();

    // Android 上需要等待 winit/NDK context 初始化完成后才启动后端
    // （cpal/oboe 需要 ndk-context，由 android-activity 在 winit 启动时初始化）
    #[cfg(target_os = "android")]
    let (backend_gate, gate_rx) = {
        // Capacity 1 lets frontend publish the one-shot NDK-ready signal during
        // Startup even if backend is still serving the setup wizard.
        let (gate_tx, gate_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let gate = std::sync::Arc::new(std::sync::Mutex::new(Some(gate_tx)));
        (gate, gate_rx)
    };

    let log_control = logging.as_ref().map(lianyin_logging::LogRuntime::control);
    if let Some(control) = &log_control {
        if let Err(error) = control.cleanup() {
            warn!(%error, "Log retention cleanup failed");
        }
    }
    let backend_thread = std::thread::spawn(move || {
        // Process logging is installed before the backend thread starts.
        info!("[backend] thread started");
        eprintln_startup_milestone(StartupPhase::BackendThreadStarted, StartupOutcomeClass::Ok);

        // 先创建 Runtime 并发送 Handle 给主线程，再等待 Android gate
        // 如果 gate 在 Runtime::new() 之后，会导致死锁：
        // Backend 等 gate（需要前端发信号）→ Main 等 handle（需要 Backend 创建 RT）→ 前端无法启动
        let rt = tokio::runtime::Runtime::new().unwrap();
        eprintln_startup_milestone(StartupPhase::TokioRuntimeReady, StartupOutcomeClass::Ok);
        tx.send(rt.handle().clone()).unwrap();

        rt.block_on(async {
            let publish_startup_failure = |error| {
                let _ = startup_tx.send(FrontendStartupInput {
                    logging: log_control.clone(),
                    exit: Some(backend_exit.clone()),
                    mode: FrontendStartupMode::BlockingError(error),
                    bootstrap_client: None,
                    startup_recovery_client: None,
                    foreground_activation_rx: Some(frontend_foreground_activation_rx.clone()),
                    foreground_activation_wake: foreground_activation_wake_for_frontend(&frontend_startup_wake_handle),
                    startup_options: launch_options.frontend_options(),
                });
            };
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            let mut cli = {
                let listener = platform_paths::cli_socket_path()
                    .map_err(anyhow::Error::from)
                    .and_then(|path| CliListener::bind(&path));
                let listener = match listener {
                    Ok(listener) => listener,
                    Err(error) => {
                        publish_startup_failure(startup_error::control_socket_unavailable(error.to_string()));
                        return;
                    }
                };
                Some(GuiCliHost::start(
                    listener,
                    platform_paths::profile_hash(),
                    log_control.clone(),
                    cli_invoke,
                    emt_tx.clone(),
                    cli_frontend_closed_rx,
                ))
            };
            #[cfg(any(target_os = "android", target_os = "ios"))]
            let mut cli: Option<GuiCliHost> = None;

            // Keep the CLI diagnostic listener alive across early startup
            // failure; the existing body still owns storage and runtime cleanup.
            async {
                // StorageOwner constructs AppDb
                let storage =
                    match lianyin_backend::lifecycle::storage::StorageOwner::open_default(coordinator.owner_token()) {
                        Ok(s) => s,
                        Err(e) => {
                            eprintln_startup_milestone(
                                StartupPhase::StorageOpened,
                                StartupOutcomeClass::Failed(StartupFailureClass::StorageOpen),
                            );
                            error!("[backend] FATAL: StorageOwner::open_default failed: {e:?}");
                            let error = startup_error::storage_open_failed(e.to_string());
                            if let Some(cli) = &cli {
                                cli.dispatcher().set_failed(error.clone()).await;
                            }
                            publish_startup_failure(error);
                            return;
                        }
                    };
                eprintln_startup_milestone(StartupPhase::StorageOpened, StartupOutcomeClass::Ok);

                let requires_setup = match storage.requires_setup() {
                    Ok(required) => required,
                    Err(error) => {
                        let error = startup_error::storage_open_failed(format!("Cannot read setup state: {error}"));
                        if let Some(cli) = &cli {
                            cli.dispatcher().set_failed(error.clone()).await;
                        }
                        publish_startup_failure(error);
                        return;
                    }
                };
                eprintln_startup_milestone(
                    StartupPhase::SetupStateRead,
                    if cfg!(feature = "local-preview") {
                        StartupOutcomeClass::Skipped
                    } else {
                        StartupOutcomeClass::Ok
                    },
                );
                info!(requires_setup, "[backend] startup path selected");

                if !requires_setup {
                    // ── Activated path ──
                    // Send None before waiting for Android gate so frontend can start and release it.
                    let startup_pending_outcome = startup_tx.send(FrontendStartupInput {
                        logging: log_control.clone(),
                        exit: Some(backend_exit.clone()),
                        mode: FrontendStartupMode::StartupPending,
                        bootstrap_client: None,
                        startup_recovery_client: Some(startup_recovery_client),
                        foreground_activation_rx: Some(frontend_foreground_activation_rx.clone()),
                        foreground_activation_wake: foreground_activation_wake_for_frontend(
                            &frontend_startup_wake_handle,
                        ),
                        startup_options: launch_options.frontend_options(),
                    });
                    eprintln_startup_milestone(
                        StartupPhase::StartupPendingInputSent,
                        if startup_pending_outcome.is_ok() {
                            StartupOutcomeClass::Ok
                        } else {
                            StartupOutcomeClass::Failed(StartupFailureClass::StartupChannel)
                        },
                    );
                    #[cfg(target_os = "android")]
                    let android_gate = Some(gate_rx);
                    #[cfg(not(target_os = "android"))]
                    let android_gate = None;
                    run_activation_via_coordinator(
                        storage,
                        emt_tx,
                        ivk_rx,
                        android_gate,
                        1,
                        ActivationOrigin::CompletedSetup,
                        startup_recovery_rx,
                        cli.as_mut(),
                        &backend_exit,
                    )
                    .await;
                } else {
                    // ── Bootstrap path ──
                    let emt_notify = emt_tx.clone();
                    let _ = emt_notify.send(Emt::AppLifecycleChanged(AppLifecycle::SetupHost));
                    info!("[backend] SetupHost emitted – waiting for frontend to complete setup");

                    let handle = lianyin_backend::run_bootstrap(storage);
                    if let Some(cli) = &cli {
                        cli.dispatcher().set_bootstrap(handle.client.clone()).await;
                    }
                    // BootstrapClient will be passed to frontend via startup input channel
                    let bootstrap_client = handle.client.clone();

                    // Send BootstrapClient to main thread for frontend
                    let _ = startup_tx.send(FrontendStartupInput {
                        logging: log_control.clone(),
                        exit: Some(backend_exit.clone()),
                        mode: FrontendStartupMode::SetupHost,
                        bootstrap_client: Some(bootstrap_client),
                        startup_recovery_client: Some(startup_recovery_client),
                        foreground_activation_rx: Some(frontend_foreground_activation_rx.clone()),
                        foreground_activation_wake: foreground_activation_wake_for_frontend(
                            &frontend_startup_wake_handle,
                        ),
                        startup_options: launch_options.frontend_options(),
                    });

                    let bootstrap_join = handle.join();
                    tokio::pin!(bootstrap_join);
                    let bootstrap_outcome = loop {
                        tokio::select! {
                            outcome = &mut bootstrap_join => break outcome,
                            Some((command, reply)) = startup_recovery_rx.recv() => {
                                match command {
                                    StartupRecoveryCommand::Exit => {
                                        let _ = reply.send(Ok(StartupRecoveryResult::Exiting));
                                        let _ = emt_notify.send(Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown));
                                    }
                                    other => {
                                        let _ = reply.send(Err(anyhow::anyhow!(
                                            "startup recovery command is not supported during setup: {other:?}"
                                        )));
                                    }
                                }
                            }
                        }
                    };

                    match bootstrap_outcome {
                        Ok(lianyin_backend::lifecycle::bootstrap::BootstrapRunOutcome::Activate { storage }) => {
                            info!("[backend] Bootstrap complete – activating");
                            #[cfg(target_os = "android")]
                            let android_gate = Some(gate_rx);
                            #[cfg(not(target_os = "android"))]
                            let android_gate = None;
                            run_activation_via_coordinator(
                                storage,
                                emt_tx,
                                ivk_rx,
                                android_gate,
                                1,
                                ActivationOrigin::Setup,
                                startup_recovery_rx,
                                cli.as_mut(),
                                &backend_exit,
                            )
                            .await;
                        }
                        Ok(lianyin_backend::lifecycle::bootstrap::BootstrapRunOutcome::Reset { .. }) => {
                            info!("[backend] Bootstrap handed off factory reset, exiting");
                            let _ = emt_notify.send(Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown));
                        }
                        Ok(lianyin_backend::lifecycle::bootstrap::BootstrapRunOutcome::ChannelClosed { .. }) => {
                            info!("[backend] Bootstrap channel closed without activation, exiting");
                            let _ = emt_notify.send(Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown));
                        }
                        Err(e) => {
                            error!("[backend] FATAL: Bootstrap task panicked: {e:?}");
                            let _ = emt_notify.send(Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown));
                        }
                    }
                }
            }
            .await;
            if let Some(cli) = cli {
                if let Err(error) = cli.finish().await {
                    warn!(%error, "GUI CLI host shutdown failed");
                }
            }
        });
        drop(rt);
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        control_socket_listener.shutdown();
        drop(instance_lock);
        info!("[backend] thread exiting, runtime shut down");
        let _ = backend_done_tx.send(());
        backend_exit.complete();
    });

    let rt = rx.recv().unwrap();
    info!("[main] received tokio runtime handle");

    info!("Waiting for frontend startup input from backend");
    let startup = match startup_rx.recv() {
        Ok(startup) => startup,
        Err(error) => {
            show_native_blocking_error(&frontend_startup_input_closed_error(error.to_string()));
            #[cfg(not(any(target_os = "android", target_os = "ios")))]
            drop(cli_frontend_closed_tx);
            let _ = wait_for_backend_shutdown(backend_thread, backend_done_rx);
            #[cfg(not(target_os = "android"))]
            {
                shutdown_process_logging(&mut logging);
                std::process::exit(1);
            }
            #[cfg(target_os = "android")]
            {
                finish_android_host();
                return;
            }
        }
    };
    info!("Received frontend startup input");

    // UIKit's UIApplicationMain does not return after Bevy AppExit. End the
    // iOS process separately once the backend and its instance lock are done.
    #[cfg(target_os = "ios")]
    std::thread::spawn(move || {
        let received = backend_done_rx.recv().is_ok();
        let joined = backend_thread.join().is_ok();
        shutdown_process_logging(&mut logging);
        std::process::exit(if received && joined { 0 } else { 1 });
    });

    info!("[main] calling lianyin_frontend::run()...");
    // 在主线程中启动 frontend，此时主线程没有被 tokio 初始化过 COM
    #[cfg(target_os = "android")]
    lianyin_frontend::run(rt.clone(), ivk_tx, emt_rx, Some(backend_gate), startup);

    #[cfg(not(target_os = "android"))]
    lianyin_frontend::run(rt.clone(), ivk_tx, emt_rx, startup);
    info!("[main] lianyin_frontend::run() returned");
    exit.request();
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    drop(cli_frontend_closed_tx);

    // 等待后端完成 graceful shutdown
    #[cfg(not(target_os = "ios"))]
    {
        #[cfg(not(target_os = "android"))]
        if matches!(exit.progress(), Progress::ForceRequested) {
            warn!("[main] User requested immediate process exit during shutdown");
            shutdown_process_logging(&mut logging);
            std::process::exit(0);
        }
        let outcome = wait_for_backend_shutdown(backend_thread, backend_done_rx);
        #[cfg(not(target_os = "android"))]
        shutdown_process_logging(&mut logging);
        match outcome {
            BackendShutdownOutcome::Completed => {}
            #[cfg(not(target_os = "android"))]
            BackendShutdownOutcome::TimedOut => std::process::exit(0),
            #[cfg(not(target_os = "android"))]
            BackendShutdownOutcome::Failed => std::process::exit(1),
            #[cfg(target_os = "android")]
            BackendShutdownOutcome::TimedOut | BackendShutdownOutcome::Failed => {}
        }
        #[cfg(target_os = "android")]
        {
            finish_android_host();
            shutdown_process_logging(&mut logging);
        }
    }
}

#[cfg(target_os = "android")]
fn finish_android_host() {
    use jni::{jni_sig, jni_str, objects::JObject, vm::JavaVM};

    let result = (|| -> anyhow::Result<()> {
        let app = bevy::android::ANDROID_APP
            .get()
            .ok_or_else(|| anyhow::anyhow!("Android activity is unavailable at host exit"))?;
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr() as *mut _) };
        vm.attach_current_thread(|env| -> jni::errors::Result<()> {
            let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr() as jni::sys::jobject) };
            env.call_method(
                &activity,
                jni_str!("finishApplicationAfterRustShutdown"),
                jni_sig!(() -> void),
                &[],
            )?;
            Ok(())
        })?;
        Ok(())
    })();
    if let Err(error) = result {
        warn!("[main] Android application exit request failed: {error:#}");
    }
}

enum BackendShutdownOutcome {
    Completed,
    TimedOut,
    Failed,
}

fn wait_for_backend_shutdown(
    backend_thread: std::thread::JoinHandle<()>,
    backend_done_rx: crossbeam_channel::Receiver<()>,
) -> BackendShutdownOutcome {
    #[cfg(target_os = "android")]
    let timeout = Duration::from_secs(2);
    #[cfg(not(target_os = "android"))]
    // CLI requests can retain Invoke senders for their entire drain interval.
    // Preserve the existing cleanup allowance after those senders are released.
    let timeout = lianyin_backend::cli::host::REQUEST_DRAIN_TIMEOUT + Duration::from_secs(30);

    match backend_done_rx.recv_timeout(timeout) {
        Ok(()) => {}
        Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
            warn!(
                "[main] backend did not finish graceful shutdown within {}s; {}",
                timeout.as_secs(),
                if cfg!(target_os = "android") {
                    "closing application through Android host"
                } else {
                    "forcing process exit"
                },
            );
            return BackendShutdownOutcome::TimedOut;
        }
        Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
            match backend_thread.join() {
                Ok(()) => warn!("[main] backend exited without reporting shutdown completion"),
                Err(error) => error!("[main] backend thread panicked during shutdown: {error:?}"),
            }
            return BackendShutdownOutcome::Failed;
        }
    }

    if let Err(error) = backend_thread.join() {
        error!("[main] backend thread panicked during shutdown: {error:?}");
        return BackendShutdownOutcome::Failed;
    }
    BackendShutdownOutcome::Completed
}

async fn run_activation_via_coordinator(
    storage: StorageOwner,
    emt_tx: UnboundedSender<Emt>,
    ivk_rx: Receiver<Ivk>,
    android_gate: Option<AndroidBackendGate>,
    generation: u64,
    origin: ActivationOrigin,
    startup_recovery_rx: Receiver<StartupRecoveryEnvelope>,
    mut cli: Option<&mut GuiCliHost>,
    exit: &ExitControl,
) {
    if cli.as_ref().is_some_and(|host| host.is_stopping()) {
        drop(ivk_rx);
        shutdown_recovery_resources(Some(storage));
        return;
    }
    if let Some(cli) = &cli {
        cli.dispatcher().set_starting().await;
    }
    let coordinator = ActivationCoordinator::default();
    let emt_notify = emt_tx.clone();
    match coordinator
        .activate(ActivationCoordinatorInput {
            storage: Some(storage),
            ivk_rx: Some(ivk_rx),
            emit_tx: emt_tx,
            android_gate,
            generation,
            origin,
            commercial_warning_presentation: CommercialWarningPresentation::Gui,
        })
        .await
    {
        ActivationOutcome::Activated { runtime } => {
            if let Some(cli) = &mut cli {
                cli.set_activated().await;
            }
            drop(startup_recovery_rx);
            shutdown_activated_runtime(runtime, emt_notify, cli, exit).await;
        }
        ActivationOutcome::BlockingError {
            error,
            storage,
            ivk_rx,
            retry_reopen_required,
        } => {
            if let Some(cli) = &cli {
                cli.dispatcher().set_failed(error.clone()).await;
            }
            error!(
                ?error,
                retry_reopen_required,
                storage_retryable = storage.is_some(),
                invoke_rx_retryable = ivk_rx.is_some(),
                "Backend activation blocked"
            );
            if storage.is_some() && ivk_rx.is_some() && !retry_reopen_required {
                let recovery = ActivationRecoveryController::new(
                    coordinator,
                    storage,
                    ivk_rx,
                    emt_notify.clone(),
                    generation,
                    origin,
                    CommercialWarningPresentation::Gui,
                );
                run_activation_recovery_loop(recovery, startup_recovery_rx, emt_notify, error, cli, exit).await;
            }
        }
    }
}

async fn run_activation_recovery_loop(
    mut recovery: ActivationRecoveryController,
    mut startup_recovery_rx: Receiver<StartupRecoveryEnvelope>,
    emt_tx: UnboundedSender<Emt>,
    mut last_error: BlockingStartupError,
    mut cli: Option<&mut GuiCliHost>,
    exit: &ExitControl,
) {
    loop {
        // A closed frontend channel is the same cleanup request as its Exit
        // action. No backend-owned recovery sender remains to keep it open.
        let (mut command, reply) = match startup_recovery_rx.recv().await {
            Some((command, reply)) => (command, Some(reply)),
            None => (StartupRecoveryCommand::Exit, None),
        };
        if let Some(cli) = &cli {
            if cli.is_stopping() {
                command = StartupRecoveryCommand::Exit;
            }
            if matches!(command, StartupRecoveryCommand::Exit) {
                cli.dispatcher().begin_draining().await;
            } else {
                cli.dispatcher().set_starting().await;
            }
        }
        match recovery.handle_command(command).await {
            Ok(StartupRecoveryCommandEffect::Blocked { error, reply: result }) => {
                if let Some(cli) = &cli {
                    cli.dispatcher().set_failed(error.clone()).await;
                }
                last_error = error;
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(result));
                }
            }
            Ok(StartupRecoveryCommandEffect::Activated { runtime, reply: result }) => {
                if let Some(cli) = &mut cli {
                    cli.set_activated().await;
                }
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(result));
                }
                shutdown_activated_runtime(runtime, emt_tx, cli, exit).await;
                return;
            }
            Ok(StartupRecoveryCommandEffect::Exiting {
                storage,
                ivk_rx,
                reply: result,
            }) => {
                drop(ivk_rx);
                shutdown_recovery_resources(storage);
                if let Some(reply) = reply {
                    let _ = reply.send(Ok(result));
                }
                return;
            }
            Err(error) => {
                if let Some(cli) = &cli {
                    cli.dispatcher().set_failed(last_error.clone()).await;
                }
                if let Some(reply) = reply {
                    let _ = reply.send(Err(error));
                }
            }
        }
    }
}

async fn shutdown_activated_runtime(
    mut runtime: ActivatedRuntime,
    emt_tx: UnboundedSender<Emt>,
    mut cli: Option<&mut GuiCliHost>,
    exit: &ExitControl,
) {
    tokio::select! {
        _ = exit.requested() => {}
        _ = runtime.wait_for_shutdown_request() => {}
        _ = async {
            match cli.as_deref() {
                Some(cli) => cli.wait_for_stop().await,
                None => std::future::pending::<()>().await,
            }
        } => {}
    }
    exit.request();
    info!("Application exit requested; settling accepted requests");
    let _ = emt_tx.send(Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown));

    runtime.cancel_disposable_invokes();
    if let Some(cli) = &mut cli
        && let Err(error) = cli.drain().await
    {
        warn!(%error, "GUI CLI request drain handoff failed");
    }

    exit.advance(Stage::Runtime);
    info!("Closing Invoke intake and runtime services");
    let storage = runtime.shutdown().await;
    exit.advance(Stage::Storage);
    info!("Finalizing storage after runtime shutdown");
    shutdown_recovery_resources(Some(storage));
}

fn shutdown_recovery_resources(storage: Option<StorageOwner>) {
    if let Some(storage) = storage
        && let Err(error) = finish_storage(&storage)
    {
        error!(%error, "Application storage shutdown failed");
    }
}

fn run_blocking_error_frontend_or_native(
    logging: &mut Option<lianyin_logging::LogRuntime>,
    error: BlockingStartupError,
    ivk_tx: Sender<Ivk>,
    emt_rx: UnboundedReceiver<Emt>,
    foreground_activation_rx: crossbeam_channel::Receiver<()>,
    foreground_activation_wake: Option<FrontendWakeHandle>,
    launch_options: StartupLaunchOptions,
) {
    error!(stage = ?error.stage, origin = ?error.origin, "Application startup blocked");
    let Ok(rt) = Runtime::new() else {
        show_native_blocking_error(&error);
        #[cfg(not(target_os = "android"))]
        {
            shutdown_process_logging(logging);
            std::process::exit(1);
        }
        #[cfg(target_os = "android")]
        {
            finish_android_host();
            return;
        }
    };
    let startup = FrontendStartupInput {
        logging: logging.as_ref().map(lianyin_logging::LogRuntime::control),
        exit: None,
        mode: FrontendStartupMode::BlockingError(error),
        bootstrap_client: None,
        startup_recovery_client: None,
        foreground_activation_rx: Some(foreground_activation_rx),
        foreground_activation_wake,
        startup_options: launch_options.frontend_options(),
    };
    #[cfg(target_os = "android")]
    lianyin_frontend::run(rt.handle().clone(), ivk_tx, emt_rx, None, startup);
    #[cfg(not(target_os = "android"))]
    lianyin_frontend::run(rt.handle().clone(), ivk_tx, emt_rx, startup);
    drop(rt);
    #[cfg(not(target_os = "android"))]
    {
        shutdown_process_logging(logging);
        std::process::exit(1);
    }
    #[cfg(target_os = "android")]
    finish_android_host();
}

fn frontend_startup_input_closed_error(technical_message: String) -> BlockingStartupError {
    BlockingStartupError {
        origin: BlockingErrorOrigin::ProcessStartup,
        stage: BlockingErrorStage::ActivationRuntime,
        kind: BlockingStartupErrorKind::ActivationRuntimeFailed {
            component: ActivationRuntimeFailureComponent::Other {
                component: "frontend_startup_input".to_string(),
            },
        },
        technical_message,
        recovery_actions: vec![],
    }
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn show_native_blocking_error(error: &BlockingStartupError) {
    let i18n = lianyin_frontend::i18n::build_i18n(lianyin_frontend::i18n::FALLBACK_LOCALE);
    let title = i18n.t("startup-error-title");
    let body = i18n.t("startup-error-generic");
    let description = if error.technical_message.is_empty() {
        body
    } else {
        format!("{body}\n\n{}", error.technical_message)
    };

    let _ = rfd::MessageDialog::new()
        .set_level(rfd::MessageLevel::Error)
        .set_title(title)
        .set_description(description)
        .set_buttons(rfd::MessageButtons::Ok)
        .show();
}

#[cfg(any(target_os = "android", target_os = "ios"))]
fn show_native_blocking_error(error: &BlockingStartupError) {
    error!(
        ?error,
        "Native blocking error fallback is reserved for mobile/headless and is not implemented"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_launch_options_parse_autostart_hidden_flags() {
        let options = StartupLaunchOptions::parse_from(["lianyin", "--from-autostart", "--start-hidden"]);

        assert!(options.from_autostart);
        assert!(options.start_hidden);
    }

    #[test]
    fn startup_launch_options_ignore_unknown_args() {
        let options = StartupLaunchOptions::parse_from(["lianyin", "--some-future-flag"]);

        assert!(!options.from_autostart);
        assert!(!options.start_hidden);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_unpacked_app_identity_uses_stable_aumid() {
        let mut captured_app_user_model_id = None;

        apply_unpacked_windows_identity(|app_user_model_id| {
            captured_app_user_model_id = Some(app_user_model_id.to_owned());
            Ok(())
        })
        .unwrap();

        assert_eq!(captured_app_user_model_id.as_deref(), Some("EZTools.Lianyin"));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_unpacked_app_identity_propagates_setter_error() {
        let expected_hresult = windows::core::HRESULT(0x8000_4005_u32 as i32);

        let error =
            apply_unpacked_windows_identity(|_| Err(windows::core::Error::from_hresult(expected_hresult))).unwrap_err();

        assert_eq!(error.code(), expected_hresult);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_runtime_mutex_uses_stable_name_and_holds_guard() {
        use std::sync::atomic::{AtomicBool, Ordering};

        static CLOSED: AtomicBool = AtomicBool::new(false);
        CLOSED.store(false, Ordering::SeqCst);
        let mut captured_name = None;
        let guard = acquire_windows_runtime_mutex_with(
            |name| {
                captured_name = Some(name.to_owned());
                Ok(windows::Win32::Foundation::HANDLE(7usize as *mut _))
            },
            |_| CLOSED.store(true, Ordering::SeqCst),
        )
        .expect("fake mutex creation should succeed");

        assert_eq!(captured_name.as_deref(), Some(r"Local\EZTools.Lianyin.Runtime"));
        assert!(!CLOSED.load(Ordering::SeqCst));
        drop(guard);
        assert!(CLOSED.load(Ordering::SeqCst));
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_runtime_mutex_creation_failure_is_blocking() {
        let error = acquire_windows_runtime_mutex_with(
            |_| {
                Err(windows::core::Error::from_hresult(windows::core::HRESULT(
                    0x8000_4005_u32 as i32,
                )))
            },
            |_| {},
        )
        .map_err(windows_runtime_mutex_startup_error)
        .unwrap_err();

        assert_eq!(error.stage, BlockingErrorStage::InstanceCoordination);
        assert_eq!(error.kind, BlockingStartupErrorKind::InstanceLockIoFailed);
    }
}

fn shutdown_process_logging(logging: &mut Option<lianyin_logging::LogRuntime>) {
    if let Some(logging) = logging.as_mut() {
        logging.shutdown();
    }
}
