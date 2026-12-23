use std::sync::Arc;

use anyhow::{Context, Result};
use lianyin_share::structs::{emit::Emt, lifecycle::AppLifecycle};
use tokio::{
    sync::{mpsc::UnboundedSender, oneshot},
    task::JoinHandle,
};
use tokio_util::sync::CancellationToken;

use super::{
    dispatcher::CliDispatcher,
    host::{CliHost, CliHostControl},
    invoke_client::InvokeClient,
    transport::CliListener,
};

/// Owns the GUI's local CLI listener and its handoff to the existing GUI exit
/// path. Business phases remain owned by CliDispatcher and the GUI lifecycle.
pub struct GuiCliHost {
    dispatcher: Arc<CliDispatcher>,
    control: CliHostControl,
    host: JoinHandle<Result<()>>,
    frontend_exit: JoinHandle<()>,
    pending_invoke: Option<InvokeClient>,
    shutdown: CancellationToken,
}

impl GuiCliHost {
    pub fn start(
        listener: CliListener,
        profile_hash: impl Into<Arc<str>>,
        logging: Option<lianyin_logging::LogControl>,
        invoke: InvokeClient,
        emit_tx: UnboundedSender<Emt>,
        frontend_closed: oneshot::Receiver<()>,
    ) -> Self {
        let shutdown = CancellationToken::new();
        let dispatcher = Arc::new(
            CliDispatcher::starting(profile_hash, shutdown.clone())
                .with_host_kind("gui")
                .with_logging(logging),
        );
        let (service, control) = CliHost::new(listener, dispatcher.clone(), shutdown.clone());
        let host = tokio::spawn(service.run());
        let exit_dispatcher = dispatcher.clone();
        let exit_shutdown = shutdown.clone();
        let frontend_exit = tokio::spawn(async move {
            let mut frontend_closed = frontend_closed;
            tokio::select! {
                _ = &mut frontend_closed => {}
                _ = exit_shutdown.cancelled() => {
                    // Ask the GUI to begin exit. The activated host drives
                    // cleanup independently of whether its window has closed.
                    let _ = emit_tx.send(Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown));
                }
            }
            exit_dispatcher.begin_draining().await;
        });
        Self {
            dispatcher,
            control,
            host,
            frontend_exit,
            pending_invoke: Some(invoke),
            shutdown,
        }
    }

    pub fn dispatcher(&self) -> &CliDispatcher {
        &self.dispatcher
    }

    pub fn is_stopping(&self) -> bool {
        self.shutdown.is_cancelled()
    }

    pub async fn wait_for_stop(&self) {
        self.shutdown.cancelled().await;
    }

    pub async fn drain(&mut self) -> Result<()> {
        drop(self.pending_invoke.take());
        self.dispatcher.begin_draining().await;
        self.control.wait_for_drain().await
    }

    /// Publish a successful real activation and transfer the pending sender.
    /// A concurrent stop still wins in CliDispatcher and releases this sender.
    pub async fn set_activated(&mut self) {
        if let Some(client) = self.pending_invoke.take() {
            self.dispatcher.set_activated(client).await;
        }
    }

    /// Keep diagnostics available until shutdown starts and backend work ends.
    /// A startup failure can reach this method with the error window still open.
    pub async fn finish(mut self) -> Result<()> {
        let frontend_result = (&mut self.frontend_exit).await;
        let drain_result = self.drain().await;
        self.control.close();
        let host_result = self.host.await;
        frontend_result.context("GUI CLI exit handoff failed")?;
        drain_result?;
        host_result.context("GUI CLI host task failed")?
    }
}

#[cfg(test)]
mod tests {
    use std::{path::PathBuf, time::Duration};

    use lianyin_share::structs::{bootstrap::BootstrapClient, lifecycle::AppLifecycle};
    use tokio::sync::{Mutex, mpsc};
    use uuid::Uuid;

    use super::*;
    use crate::cli::{
        contract::{CLI_SCHEMA_VERSION, CliCommand, CliRequest, ServiceCommand},
        invoke_client::InvokeClient,
        transport::{connect, send_request},
    };

    // Default desktop T2: the listener, transport, dispatcher and exit bridge
    // are real and isolated. The window boundary is a oneshot/Emit receiver;
    // these tests do not start Bevy, an ActivatedRuntime or a real user profile.
    fn listener() -> (tempfile::TempDir, PathBuf, CliListener) {
        let (dir, path) = crate::cli::test_support::socket_path();
        let listener = CliListener::bind(&path).expect("isolated CLI listener");
        (dir, path, listener)
    }

    fn request(command: ServiceCommand) -> CliRequest {
        CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "profile-a".to_owned(),
            request_id: Uuid::now_v7().to_string(),
            command: CliCommand::Service(command),
        }
    }

    #[tokio::test]
    async fn cli_release_gui_close_releases_bootstrap_and_keeps_shutdown_status() {
        let (_dir, path, listener) = listener();
        let (emit_tx, _emits) = mpsc::unbounded_channel();
        let (closed_tx, closed_rx) = oneshot::channel();
        let (invoke_tx, _invokes) = mpsc::channel(1);
        let host = GuiCliHost::start(
            listener,
            "profile-a",
            None,
            InvokeClient::new(invoke_tx),
            emit_tx,
            closed_rx,
        );
        let (bootstrap_tx, mut bootstrap_rx) = mpsc::channel(1);
        host.dispatcher()
            .set_bootstrap(BootstrapClient::new(bootstrap_tx, Arc::new(Mutex::new(false))))
            .await;

        drop(closed_tx);
        assert!(
            tokio::time::timeout(Duration::from_secs(1), bootstrap_rx.recv())
                .await
                .expect("GUI close releases CLI's bootstrap sender")
                .is_none()
        );
        let status = send_request(&path, &request(ServiceCommand::Status), Duration::from_secs(1))
            .await
            .expect("status remains available during backend cleanup");
        assert_eq!(status.data.expect("status")["phase"], "draining");
        host.finish().await.expect("finish after backend cleanup");
        assert!(connect(&path).await.is_err());
    }

    #[tokio::test]
    async fn gui_service_stop_can_finish_while_the_window_still_has_an_invoke_sender() {
        for activated_before_stop in [false, true] {
            let (_dir, path, listener) = listener();
            let (emit_tx, mut emits) = mpsc::unbounded_channel();
            let (closed_tx, closed_rx) = oneshot::channel();
            let (invoke_tx, mut invokes) = mpsc::channel(1);
            let frontend_invoke = invoke_tx.clone();
            let mut host = GuiCliHost::start(
                listener,
                "profile-a",
                None,
                InvokeClient::new(invoke_tx),
                emit_tx,
                closed_rx,
            );
            if activated_before_stop {
                host.set_activated().await;
            }

            let stop = send_request(&path, &request(ServiceCommand::Stop), Duration::from_secs(1))
                .await
                .expect("CLI stop reply");
            assert!(stop.ok);
            // A pending activation completing after stop must release its sender
            // without restoring Ready. An already-published sender is consumed once.
            host.set_activated().await;
            let exit = tokio::time::timeout(Duration::from_secs(1), emits.recv())
                .await
                .expect("CLI stop asks GUI to exit")
                .expect("lifecycle event");
            assert!(matches!(exit, Emt::AppLifecycleChanged(AppLifecycle::ShuttingDown)));
            let status = send_request(&path, &request(ServiceCommand::Status), Duration::from_secs(1))
                .await
                .expect("listener remains open during backend cleanup");
            assert_eq!(status.data.expect("status")["phase"], "draining");

            // The window waits for this completion before ending its run loop.
            // Neither its sender nor its return signal has been dropped yet.
            tokio::time::timeout(Duration::from_secs(1), host.finish())
                .await
                .expect("host must finish without waiting for the GUI to return")
                .expect("finish after backend cleanup");
            assert!(connect(&path).await.is_err());
            drop(frontend_invoke);
            drop(closed_tx);
            assert!(
                tokio::time::timeout(Duration::from_secs(1), invokes.recv())
                    .await
                    .expect("GUI and CLI release invoke senders")
                    .is_none()
            );
        }
    }
}
