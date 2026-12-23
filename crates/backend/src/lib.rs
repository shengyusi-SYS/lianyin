use anyhow::Result;

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub mod installed_audio;

use lianyin_share::structs::{emit::Emt, invoke::Ivk};

use tokio::sync::mpsc::{Receiver, UnboundedSender};

// pub mod _api;
mod audio_transfer;
pub mod cli;
#[cfg_attr(feature = "local-preview", path = "commercial_local.rs")]
pub mod commercial_authorization;
pub mod db;
mod device_access;
pub mod emit_sender;
#[cfg(not(feature = "local-preview"))]
use lianyin_peer_transport as endpoint;
#[cfg_attr(feature = "local-preview", path = "endpoint_types.rs")]
pub mod endpoint_client;
#[cfg_attr(feature = "local-preview", path = "endpoint_local.rs")]
mod endpoint_server;
pub(crate) mod favorite_sync;
#[cfg(not(feature = "local-preview"))]
pub mod firewall;
pub mod handler;
mod invoke_handler;
pub mod library_path;
pub mod lifecycle;
mod local_audio_http;
mod local_audio_stream;
mod local_read_limits;
mod lyrics_scrape;
mod music_player;
#[cfg(not(feature = "local-preview"))]
mod pairing_reducer;
#[cfg(not(feature = "local-preview"))]
pub mod pending_requests;
#[cfg(feature = "local-preview")]
pub mod pending_requests {
    #[derive(Clone, Default)]
    pub struct PendingRequestStore;

    impl PendingRequestStore {
        pub fn new() -> Self {
            Self
        }
    }
}
pub(crate) mod platform;
mod playlist_import;
pub mod queue_working_order;
#[cfg(not(feature = "local-preview"))]
mod relationship_transition;
#[cfg(not(feature = "local-preview"))]
mod request_handler;
mod resource_reader;
pub mod search;
#[cfg(feature = "sync-gate0-probe")]
pub mod sync_gate0_probe;
#[cfg(not(feature = "local-preview"))]
pub use lianyin_peer_transport::tcp_discovery;

#[cfg(test)]
pub mod test_harness;

#[cfg(all(test, not(feature = "local-preview")))]
mod remote_recovery_tests;

// ━━ Bootstrap and Activated entry points ━━━━━━━━━━━━━━━━━━━━

/// Bootstrap 运行句柄 — setup 阶段持有。
///
/// Holds the [`BootstrapClient`] for the setup wizard frontend and the
/// background task that runs [`BootstrapLocal::run`].
/// After `FinishAndActivate`, the task resolves to [`BootstrapRunOutcome::Activate`]
/// containing the [`StorageOwner`].
pub struct BootstrapHandle {
    /// 前端 setup 页面通过此 client 发送向导命令。
    pub client: lianyin_share::structs::bootstrap::BootstrapClient,
    /// 后端 task handle，FinishAndActivate 后 join 获取 BootstrapRunOutcome。
    task: tokio::task::JoinHandle<crate::lifecycle::bootstrap::BootstrapRunOutcome>,
}

impl BootstrapHandle {
    /// 等待 bootstrap 完成，返回 BootstrapRunOutcome。
    ///
    /// 调用方 match outcome 决定下一步：Activate → 启动完整后端，
    /// Reset → 退出，ChannelClosed → 退出。
    pub async fn join(self) -> Result<crate::lifecycle::bootstrap::BootstrapRunOutcome> {
        let BootstrapHandle { client, task } = self;
        drop(client); // 释放 sender → rx.recv() 返回 None → run() 退出
        task.await
            .map_err(|e| anyhow::anyhow!("BootstrapLocal task panicked: {e}"))
    }
}

/// 启动 setup-only 后端（无播放、无网络、无 actor）。
///
/// 返回 [`BootstrapHandle`]，调用方持有 client 用于向导交互，
/// 并在 FinishAndActivate 后通过 `handle.join().await` 获取 BootstrapRunOutcome。
/// 注意：`run_bootstrap()` 不接收 `emt_tx`/`ivk_rx` —— bootstrap 阶段
/// 无播放/网络/handler，不需要 Invoke/Emit 通道。
pub fn run_bootstrap(storage: crate::lifecycle::storage::StorageOwner) -> BootstrapHandle {
    let (bootstrap, client) = crate::lifecycle::bootstrap::BootstrapLocal::new(storage);
    let task = tokio::spawn(async move { bootstrap.run().await });
    BootstrapHandle { client, task }
}

/// 启动已激活运行时（完整播放 + 网络 + handler）。
///
/// 内部构造 `ActivatedPhase` token（`pub(crate)` 不可跨 crate 调用），
/// main.rs 只需传入 storage + channel + generation。
pub async fn run_activated(
    storage: crate::lifecycle::storage::StorageOwner,
    emit_tx: UnboundedSender<Emt>,
    ivk_rx: Receiver<Ivk>,
    commercial_warning_presentation: crate::lifecycle::activation_coordinator::CommercialWarningPresentation,
    activation_generation: u64,
) -> std::result::Result<
    crate::lifecycle::activated::ActivatedRuntimeStart,
    crate::lifecycle::activated::ActivatedRuntimeStartError,
> {
    let input = crate::lifecycle::activated::ActivatedRuntimeInput {
        storage,
        phase: crate::lifecycle::activated::ActivatedPhase::new(),
        emit_tx,
        ivk_rx,
        commercial_warning_presentation,
        activation_generation,
    };
    crate::lifecycle::activated::ActivatedRuntime::start(input).await
}

pub(crate) mod external_source;

pub(crate) mod resource_publication;
