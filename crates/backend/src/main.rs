#![recursion_limit = "256"]

// 这个二进制目标仅用于桌面平台的独立后端

use std::future::Future;

#[cfg(target_os = "windows")]
#[path = "platform/windows_headless_service.rs"]
mod windows_headless_service;

use anyhow::{Context, Result as AnyhowResult, anyhow};
use clap::Parser;
use lianyin_backend::cli::profile::ProfileArgs;
use lianyin_backend::cli::{
    dispatcher::CliDispatcher,
    host::{CliHost, CliHostControl},
    invoke_client::InvokeClient,
    transport::CliListener,
};
use lianyin_backend::lifecycle::activation_coordinator::{
    ActivationCoordinator, ActivationCoordinatorInput, ActivationOrigin, ActivationOutcome,
    ActivationRecoveryController, CommercialWarningPresentation, StartupRecoveryCommandEffect,
};
use lianyin_backend::lifecycle::control_socket::{ControlCommandHandler, spawn_control_socket_listener};
use lianyin_backend::lifecycle::instance::{
    ExistingInstancePolicy, FsInstanceLock, InstanceCoordinator, InstanceStartupDecision,
};
use lianyin_backend::lifecycle::{activated::ActivatedRuntime, bootstrap::BootstrapRunOutcome, platform_paths};
use lianyin_share::structs::{bootstrap::StartupRecoveryClient, emit::Emt, invoke::Ivk};
use tokio::sync::mpsc::{Receiver, UnboundedSender};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Parser)]
#[command(
    name = "lianyin-backend",
    version = lianyin_local_ipc::COMMAND_VERSION,
    about = "Run the 涟音LianYin backend without a graphical window"
)]
struct HeadlessArgs {
    #[command(flatten)]
    profile: ProfileArgs,
    /// Run under the named Windows service; its registered arguments must include --data-dir.
    #[cfg(target_os = "windows")]
    #[arg(
        long,
        value_name = "NAME",
        requires = "data_dir",
        conflicts_with = "configure_windows_service"
    )]
    windows_service: Option<String>,
    /// Configure an existing Windows service's shutdown budget and account logon right (administrator).
    #[cfg(target_os = "windows")]
    #[arg(long, value_name = "NAME", conflicts_with = "data_dir")]
    configure_windows_service: Option<String>,
}

fn main() -> AnyhowResult<()> {
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    // SAFETY: before worker threads and service dispatch.
    unsafe {
        lianyin_backend::installed_audio::configure()
    };
    let args = HeadlessArgs::parse();
    #[cfg(target_os = "windows")]
    if let Some(name) = &args.configure_windows_service {
        return windows_headless_service::configure(name);
    }
    #[cfg(target_os = "windows")]
    if let Some(name) = &args.windows_service {
        return windows_headless_service::dispatch(name);
    }
    run_process(args, async {
        wait_for_shutdown_signal()
            .await
            .context("Headless shutdown signal failed")
    })
}

fn run_process(
    args: HeadlessArgs,
    shutdown_signal: impl Future<Output = AnyhowResult<()>> + Send + 'static,
) -> AnyhowResult<()> {
    let explicit_profile = args.profile.data_dir.is_some();
    #[cfg(not(target_os = "android"))]
    lianyin_share::initialize_data_dir(args.profile.data_dir)?;
    let log_dir = if explicit_profile {
        lianyin_share::data_dir().join("log")
    } else {
        lianyin_share::log_dir()
    };
    let mut logging = match lianyin_logging::LogRuntime::start_with_preferences(
        log_dir,
        lianyin_share::data_dir().join("config/logging.json"),
    ) {
        Ok(runtime) => Some(runtime),
        Err(error) => {
            eprintln!("Process logging initialization failed: {error}");
            None
        }
    };
    lianyin_share::startup_diagnostics::enable_startup_tracing();
    let result = tokio::runtime::Runtime::new()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| {
            runtime.block_on(run_backend(
                logging.as_ref().map(lianyin_logging::LogRuntime::control),
                shutdown_signal,
            ))
        });
    if let Err(error) = &result {
        tracing::error!(%error, "Backend executable failed");
    }
    tracing::info!("Backend executable stopped");
    if let Some(logging) = logging.as_mut() {
        logging.shutdown();
    }
    result
}

struct StandaloneControlHandler;

impl ControlCommandHandler for StandaloneControlHandler {
    fn activate_window(&self) -> Result<(), String> {
        Err("standalone backend has no foreground window".to_string())
    }
}

async fn run_backend(
    logging: Option<lianyin_logging::LogControl>,
    shutdown_signal: impl Future<Output = AnyhowResult<()>> + Send + 'static,
) -> AnyhowResult<()> {
    tracing::info!(
        version = lianyin_local_ipc::APP_VERSION,
        revision = option_env!("LIANYIN_BUILD_REVISION"),
        "Starting LianYin backend executable"
    );

    // Step 3: 单实例协调 — desktop uses real fslock-guard
    platform_paths::prepare_runtime_dir()
        .map_err(|error| anyhow!("Failed to prepare backend runtime directory: {error}"))?;
    let lock_path = platform_paths::lock_file_path();
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| anyhow!("Failed to prepare backend instance lock directory: {error}"))?;
    }
    let mut instance_lock = FsInstanceLock::new(lock_path);
    let socket_path = platform_paths::control_socket_path()?.to_string_lossy().to_string();
    let coordinator = match InstanceCoordinator::try_acquire_or_activate_with_policy(
        &mut instance_lock,
        &socket_path,
        ExistingInstancePolicy::NoActivate,
    ) {
        InstanceStartupDecision::Owner(coordinator) => coordinator,
        InstanceStartupDecision::ExistingInstanceActivated => {
            return Err(anyhow!(
                "This data directory already has a running host; manage it with lianyinctl or stop it before starting another host"
            ));
        }
        InstanceStartupDecision::BlockingError(error) => {
            tracing::error!(?error, "Backend instance coordination blocked");
            return Err(anyhow!("Backend instance coordination blocked: {error:?}"));
        }
    };
    if let Some(logging) = &logging {
        if let Err(error) = logging.cleanup() {
            tracing::warn!(%error, "Log retention cleanup failed");
        }
    }
    let control_socket_listener =
        spawn_control_socket_listener(coordinator.owner_token(), socket_path, StandaloneControlHandler)
            .map_err(|error| anyhow!("Backend control socket unavailable: {error}"))?;

    let shutdown = CancellationToken::new();
    let dispatcher = std::sync::Arc::new(
        CliDispatcher::starting(platform_paths::profile_hash(), shutdown.clone())
            .with_host_kind(if std::env::var_os("LIANYIN_CONTAINER").is_some() {
                "container"
            } else {
                "headless"
            })
            .with_logging(logging.clone()),
    );
    let (host, mut host_control) = match start_cli_host(dispatcher.clone(), shutdown.clone()) {
        Ok(host) => host,
        Err(error) => {
            control_socket_listener.shutdown();
            return Err(error);
        }
    };
    let signal_dispatcher = dispatcher.clone();
    let signal_shutdown = shutdown.clone();
    let signal_task = tokio::spawn(async move {
        tokio::select! {
            result = shutdown_signal => {
                signal_dispatcher.begin_draining().await;
                result
            }
            _ = signal_shutdown.cancelled() => Ok(()),
        }
    });
    let (emt_tx, mut emt_rx) = tokio::sync::mpsc::unbounded_channel::<Emt>();
    let mut emit_drain = tokio::spawn(async move { while emt_rx.recv().await.is_some() {} });

    // The CLI host precedes storage/activation, so a reachable process never
    // implies that setup or the business runtime is ready.
    let prepared = prepare_headless_runtime(coordinator.owner_token(), &dispatcher, &shutdown, emt_tx.clone()).await;
    let runtime = match prepared {
        Ok(Some(runtime)) => {
            shutdown.cancelled().await;
            Some(runtime)
        }
        Ok(None) => None,
        Err(error) => {
            tracing::error!(
                ?error,
                "Headless startup failed; query service status, then stop and restart after repair"
            );
            dispatcher.set_failed(error.clone()).await;
            // Keep the existing local host available for diagnostics and stop.
            // No second storage writer or automatic activation retry is started.
            shutdown.cancelled().await;
            // This is an explicit stop, not another startup attempt. Exit cleanly
            // so a service manager does not restart it under Restart=on-failure.
            None
        }
    };
    dispatcher.begin_draining().await;
    if let Err(error) = host_control.wait_for_drain().await {
        tracing::warn!(error = %error, "CLI request drain handoff failed");
    }
    if let Some(runtime) = runtime {
        let _storage = runtime.shutdown().await;
    }
    let signal_result = signal_task.await;
    control_socket_listener.shutdown();
    drop(emt_tx);
    if tokio::time::timeout(std::time::Duration::from_secs(2), &mut emit_drain)
        .await
        .is_err()
    {
        tracing::warn!("Headless emit sink did not stop within two seconds; aborting");
        emit_drain.abort();
        let _ = emit_drain.await;
    }
    host_control.close();
    await_cli_host(host).await;
    signal_result.context("Headless signal task failed")?
}

async fn prepare_headless_runtime(
    owner: &lianyin_backend::lifecycle::instance::InstanceOwnerToken,
    dispatcher: &CliDispatcher,
    shutdown: &CancellationToken,
    emit_tx: UnboundedSender<Emt>,
) -> Result<Option<ActivatedRuntime>, lianyin_share::structs::lifecycle::BlockingStartupError> {
    use lianyin_backend::lifecycle::{startup_error, storage::StorageOwner};
    use lianyin_share::structs::lifecycle::ActivationRuntimeFailureComponent;

    let storage =
        StorageOwner::open_default(owner).map_err(|error| startup_error::storage_open_failed(format!("{error:#}")))?;
    let requires_setup = storage
        .requires_setup()
        .map_err(|error| startup_error::storage_open_failed(format!("Cannot read setup state: {error:#}")))?;
    let (storage, origin) = if !requires_setup {
        (storage, ActivationOrigin::CompletedSetup)
    } else {
        let handle = lianyin_backend::run_bootstrap(storage);
        dispatcher.set_bootstrap(handle.client.clone()).await;
        match handle.join().await.map_err(|error| {
            startup_error::activation_runtime_failed(
                ActivationOrigin::Setup,
                1,
                ActivationRuntimeFailureComponent::Other {
                    component: "BootstrapLocal".to_string(),
                },
                format!("{error:#}"),
            )
        })? {
            BootstrapRunOutcome::Activate { storage } => (storage, ActivationOrigin::Setup),
            BootstrapRunOutcome::Reset { .. } | BootstrapRunOutcome::ChannelClosed { .. } => return Ok(None),
        }
    };
    dispatcher.set_starting().await;
    if shutdown.is_cancelled() {
        return Ok(None);
    }
    let (ivk_tx, ivk_rx) = tokio::sync::mpsc::channel::<Ivk>(32);
    activate_backend(
        storage,
        emit_tx,
        ivk_rx,
        origin,
        dispatcher,
        shutdown,
        InvokeClient::new(ivk_tx),
    )
    .await
}

fn start_cli_host(
    dispatcher: std::sync::Arc<CliDispatcher>,
    shutdown: CancellationToken,
) -> AnyhowResult<(tokio::task::JoinHandle<AnyhowResult<()>>, CliHostControl)> {
    let socket_path = platform_paths::cli_socket_path()?;
    let listener = CliListener::bind(&socket_path)?;
    tracing::info!("CLI socket ready");
    let (host, control) = CliHost::new(listener, dispatcher, shutdown);
    Ok((tokio::spawn(host.run()), control))
}

async fn await_cli_host(host: tokio::task::JoinHandle<AnyhowResult<()>>) {
    match host.await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(error = %error, "CLI host stopped with an error"),
        Err(error) => tracing::warn!(error = %error, "CLI host task failed"),
    }
}

#[cfg(unix)]
async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => result,
        _ = terminate.recv() => Ok(()),
    }
}

#[cfg(not(unix))]
async fn wait_for_shutdown_signal() -> std::io::Result<()> {
    tokio::signal::ctrl_c().await
}

async fn activate_backend(
    storage: lianyin_backend::lifecycle::storage::StorageOwner,
    emit_tx: UnboundedSender<Emt>,
    ivk_rx: Receiver<Ivk>,
    origin: ActivationOrigin,
    dispatcher: &CliDispatcher,
    shutdown: &CancellationToken,
    invoke_client: InvokeClient,
) -> Result<Option<ActivatedRuntime>, lianyin_share::structs::lifecycle::BlockingStartupError> {
    let coordinator = ActivationCoordinator::default();
    let outcome = coordinator
        .activate(ActivationCoordinatorInput {
            storage: Some(storage),
            ivk_rx: Some(ivk_rx),
            emit_tx: emit_tx.clone(),
            android_gate: None,
            generation: 1,
            origin,
            commercial_warning_presentation: CommercialWarningPresentation::Silent,
        })
        .await;

    let (mut last_error, mut recovery) = match outcome {
        ActivationOutcome::Activated { runtime } => {
            dispatcher.set_activated(invoke_client).await;
            return Ok(Some(runtime));
        }
        ActivationOutcome::BlockingError {
            error,
            storage,
            ivk_rx,
            retry_reopen_required,
        } => {
            if retry_reopen_required || storage.is_none() || ivk_rx.is_none() {
                return Err(error);
            }
            let recovery = ActivationRecoveryController::new(
                coordinator,
                storage,
                ivk_rx,
                emit_tx,
                1,
                origin,
                CommercialWarningPresentation::Silent,
            );
            (error, recovery)
        }
    };
    let (tx, mut commands) = tokio::sync::mpsc::channel(1);
    let client = StartupRecoveryClient::new(tx);
    dispatcher
        .set_recoverable_failure(last_error.clone(), client.clone())
        .await;
    loop {
        let (command, reply) = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return Ok(None),
            command = commands.recv() => match command {
                Some(command) => command,
                None => return Ok(None),
            },
        };
        if shutdown.is_cancelled() {
            return Ok(None);
        }
        match recovery.handle_command(command).await {
            Ok(StartupRecoveryCommandEffect::Activated { runtime, reply: result }) => {
                // Publish the usable ingress before replying. set_activated
                // preserves a stop accepted while activation was finishing.
                dispatcher.set_activated(invoke_client).await;
                let _ = reply.send(Ok(result));
                return Ok(Some(runtime));
            }
            Ok(StartupRecoveryCommandEffect::Blocked { error, .. }) => {
                last_error = error;
                dispatcher
                    .set_recoverable_failure(last_error.clone(), client.clone())
                    .await;
                let _ = reply.send(Err(anyhow!(last_error.technical_message.clone())));
            }
            Ok(StartupRecoveryCommandEffect::Exiting { reply: result, .. }) => {
                let _ = reply.send(Ok(result));
                return Ok(None);
            }
            Err(error) => {
                dispatcher
                    .set_recoverable_failure(last_error.clone(), client.clone())
                    .await;
                let _ = reply.send(Err(error));
            }
        }
    }
}
