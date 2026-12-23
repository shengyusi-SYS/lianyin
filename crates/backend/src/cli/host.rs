use std::{future::Future, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use interprocess::local_socket::tokio::Stream;
use tokio::{sync::oneshot, task::JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};

use super::{dispatcher::CliDispatcher, transport::CliListener};

/// Maximum time accepted CLI requests may hold Invoke senders during shutdown.
/// Hosts must reserve their runtime cleanup budget after this drain interval.
pub const REQUEST_DRAIN_TIMEOUT: Duration = Duration::from_secs(30);

struct RequestTaskSet {
    tasks: JoinSet<()>,
}

impl RequestTaskSet {
    fn new() -> Self {
        Self { tasks: JoinSet::new() }
    }

    fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    fn spawn(&mut self, task: impl Future<Output = ()> + Send + 'static) {
        self.tasks.spawn(task);
    }

    fn serve(&mut self, stream: Stream, dispatcher: Arc<CliDispatcher>) {
        self.spawn(async move {
            if let Err(error) =
                super::transport::serve_connection(stream, |request| async move { dispatcher.dispatch(request).await })
                    .await
            {
                debug!(error = %error, "CLI connection ended with an error");
            }
        });
    }

    async fn reap_next(&mut self) {
        if let Some(Err(error)) = self.tasks.join_next().await {
            warn!(error = %error, "CLI request task failed");
        }
    }

    async fn drain(&mut self) {
        while !self.tasks.is_empty() {
            self.reap_next().await;
        }
    }

    fn abort_all(&mut self) {
        self.tasks.abort_all();
    }
}

/// Host-side shutdown handoff: release accepted business requests first, keep
/// status available while the runtime closes, then close the listener.
pub struct CliHostControl {
    drained: Option<oneshot::Receiver<()>>,
    close: CancellationToken,
}

impl CliHostControl {
    pub async fn wait_for_drain(&mut self) -> Result<()> {
        if let Some(drained) = &mut self.drained {
            let result = drained.await.context("CLI host ended before request drain completed");
            self.drained = None;
            return result;
        }
        Ok(())
    }

    pub fn close(&self) {
        self.close.cancel();
    }
}

impl Drop for CliHostControl {
    fn drop(&mut self) {
        self.close.cancel();
    }
}

pub struct CliHost {
    listener: CliListener,
    dispatcher: Arc<CliDispatcher>,
    shutdown: CancellationToken,
    close: CancellationToken,
    drained: oneshot::Sender<()>,
}

impl CliHost {
    pub fn new(
        listener: CliListener,
        dispatcher: Arc<CliDispatcher>,
        shutdown: CancellationToken,
    ) -> (Self, CliHostControl) {
        let (drained_tx, drained_rx) = oneshot::channel();
        let close = CancellationToken::new();
        (
            Self {
                listener,
                dispatcher,
                shutdown,
                close: close.clone(),
                drained: drained_tx,
            },
            CliHostControl {
                drained: Some(drained_rx),
                close,
            },
        )
    }

    pub async fn run(self) -> Result<()> {
        let Self {
            listener,
            dispatcher,
            shutdown,
            close,
            drained,
        } = self;
        let mut requests = RequestTaskSet::new();
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                _ = close.cancelled() => break,
                _ = requests.reap_next(), if !requests.is_empty() => {},
                accepted = listener.accept() => match accepted {
                    Ok(stream) => requests.serve(stream, dispatcher.clone()),
                    Err(error) => warn!(error = %error, "Failed to accept CLI connection"),
                },
            }
        }

        // No new business request can acquire an InvokeClient from here.
        dispatcher.begin_draining().await;
        let draining = async move {
            if tokio::time::timeout(REQUEST_DRAIN_TIMEOUT, requests.drain())
                .await
                .is_err()
            {
                warn!("CLI request drain exceeded timeout; aborting remaining adapter tasks");
                requests.abort_all();
                requests.drain().await;
            }
            let _ = drained.send(());
        };
        tokio::pin!(draining);
        let mut drain_complete = false;
        let mut diagnostics = RequestTaskSet::new();
        loop {
            tokio::select! {
                _ = close.cancelled() => break,
                _ = &mut draining, if !drain_complete => drain_complete = true,
                _ = diagnostics.reap_next(), if !diagnostics.is_empty() => {},
                accepted = listener.accept() => match accepted {
                    Ok(stream) => diagnostics.serve(stream, dispatcher.clone()),
                    Err(error) => warn!(error = %error, "Failed to accept CLI status connection"),
                },
            }
        }
        // Only diagnostics/rejections remain; an idle status connection must
        // not keep an otherwise stopped runtime and its instance lock alive.
        diagnostics.abort_all();
        diagnostics.drain().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::invoke::Ivk;
    use tokio::sync::mpsc;
    use uuid::Uuid;

    use super::*;
    use crate::cli::{
        contract::{CLI_SCHEMA_VERSION, CliCommand, CliRequest, LibraryCommand, LibraryListScope, ServiceCommand},
        invoke_client::InvokeClient,
        test_support::socket_path,
        transport::send_request,
    };

    fn request(command: CliCommand) -> CliRequest {
        CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "profile-a".to_string(),
            request_id: Uuid::now_v7().to_string(),
            command,
        }
    }

    #[tokio::test]
    async fn completed_request_tasks_are_reaped_without_waiting_for_shutdown() {
        let mut requests = RequestTaskSet::new();
        for _ in 0..128 {
            requests.spawn(async {});
        }

        tokio::time::timeout(Duration::from_secs(1), requests.drain())
            .await
            .expect("completed request tasks are reaped promptly");
        assert!(requests.is_empty());
    }

    #[tokio::test]
    async fn new_status_connection_observes_draining_while_a_request_is_pending() {
        let (_directory, path) = socket_path();
        let listener = CliListener::bind(&path).expect("bind");
        let shutdown = CancellationToken::new();
        let (invoke_tx, mut invokes) = mpsc::channel(1);
        let dispatcher = Arc::new(CliDispatcher::activated(
            "profile-a",
            InvokeClient::new(invoke_tx),
            shutdown.clone(),
        ));
        let (host_service, mut host_control) = CliHost::new(listener, dispatcher.clone(), shutdown);
        let host = tokio::spawn(host_service.run());
        let slow_path = path.clone();
        let slow = tokio::spawn(async move {
            send_request(
                &slow_path,
                &request(CliCommand::Library(LibraryCommand::List {
                    ids: Vec::new(),
                    scope: LibraryListScope::Any,
                    cursor: None,
                    limit: 50,
                })),
                Duration::from_secs(5),
            )
            .await
        });
        let Ivk::GetLibraryPage(reply, _) = invokes.recv().await.expect("accepted business request") else {
            panic!("unexpected invoke");
        };
        let stop = send_request(
            &path,
            &request(CliCommand::Service(ServiceCommand::Stop)),
            Duration::from_secs(1),
        )
        .await
        .expect("stop reply");
        assert!(stop.ok);
        let status = send_request(
            &path,
            &request(CliCommand::Service(ServiceCommand::Status)),
            Duration::from_secs(1),
        )
        .await;
        reply
            .send(Ok(Default::default()))
            .expect("finish accepted business request");
        assert!(slow.await.expect("client join").expect("response").ok);
        host_control.wait_for_drain().await.expect("business requests drained");
        // The host remains available while its caller closes the runtime.
        let after_drain = send_request(
            &path,
            &request(CliCommand::Service(ServiceCommand::Status)),
            Duration::from_secs(1),
        )
        .await
        .expect("status during runtime shutdown");
        assert_eq!(after_drain.data.expect("status")["phase"], "draining");
        let rejected = send_request(
            &path,
            &request(CliCommand::Node(crate::cli::contract::NodeCommand::Identity)),
            Duration::from_secs(1),
        )
        .await
        .expect("business rejection");
        assert_eq!(
            rejected.error.expect("unavailable").code,
            crate::cli::contract::CliErrorCode::Unavailable
        );
        assert!(
            tokio::time::timeout(Duration::from_secs(1), invokes.recv())
                .await
                .expect("invoke ingress closes after drain")
                .is_none(),
            "drain releases the last invoke sender"
        );
        host_control.close();
        host.await.expect("host join").expect("host stopped");
        assert!(crate::cli::transport::connect(&path).await.is_err());
        let data = status
            .expect("a new connection must get draining without waiting for the slow request")
            .data
            .expect("status data");
        assert_eq!(data["phase"], "draining");
        assert_eq!(data["ready"], false);
    }

    #[tokio::test]
    async fn slow_request_does_not_block_second_request() {
        let (_directory, path) = socket_path();
        let listener = CliListener::bind(&path).expect("bind host test socket");
        let shutdown = CancellationToken::new();
        let (invoke_tx, mut invokes) = mpsc::channel(1);
        let dispatcher = Arc::new(CliDispatcher::activated(
            "profile-a",
            InvokeClient::new(invoke_tx),
            shutdown.clone(),
        ));
        let (host_service, mut host_control) = CliHost::new(listener, dispatcher.clone(), shutdown);
        let host = tokio::spawn(host_service.run());

        let slow_path = path.clone();
        let slow = tokio::spawn(async move {
            send_request(
                &slow_path,
                &request(CliCommand::Library(LibraryCommand::List {
                    ids: Vec::new(),
                    scope: LibraryListScope::Any,
                    cursor: None,
                    limit: 50,
                })),
                Duration::from_secs(2),
            )
            .await
        });
        let Ivk::GetLibraryPage(reply, _) = invokes.recv().await.expect("receive slow invoke") else {
            panic!("unexpected invoke variant");
        };

        let status = send_request(
            &path,
            &request(CliCommand::Service(ServiceCommand::Status)),
            Duration::from_secs(1),
        )
        .await
        .expect("second request is not blocked");
        assert!(status.ok);

        reply.send(Ok(Default::default())).expect("finish slow invoke");
        assert!(slow.await.expect("slow client task").expect("slow response").ok);
        dispatcher.begin_draining().await;
        host_control.wait_for_drain().await.expect("drained");
        host_control.close();
        host.await.expect("host task join").expect("host exits cleanly");
    }
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[tokio::test]
    async fn service_status_checks_business_phase_and_distinguishes_occupied_profile() {
        use crate::cli::contract::CliErrorCode;
        use crate::lifecycle::{
            instance::{FsInstanceLock, InstanceLock},
            platform_paths,
        };
        use lianyin_local_ipc::client::service_status_at;
        use std::sync::Arc;
        use tokio_util::sync::CancellationToken;

        let dir = tempfile::tempdir().expect("isolated directory");
        #[cfg(not(target_os = "windows"))]
        let socket_path = dir.path().join("cli.sock");
        #[cfg(target_os = "windows")]
        let socket_path = std::path::PathBuf::from(format!(r"\\.\pipe\lianyinctl-status-{}", Uuid::now_v7()));
        let lock_path = dir.path().join("instance.lock");
        let status = service_status_at(Uuid::now_v7().to_string(), &socket_path, &lock_path).await;
        assert_eq!(status.data.expect("stopped status")["phase"], "stopped");
        assert!(!lock_path.exists(), "status must not create a new profile lock");

        let mut owner = FsInstanceLock::new(lock_path.clone());
        owner.try_acquire().expect("own isolated instance");
        let status = service_status_at(Uuid::now_v7().to_string(), &socket_path, &lock_path).await;
        assert_eq!(
            status.error.expect("occupied but unreachable").code,
            CliErrorCode::Unavailable
        );

        let shutdown = CancellationToken::new();
        let dispatcher = Arc::new(CliDispatcher::starting(
            platform_paths::profile_hash(),
            shutdown.clone(),
        ));
        let (host_service, mut host_control) = CliHost::new(
            CliListener::bind(&socket_path).expect("bind"),
            dispatcher.clone(),
            shutdown.clone(),
        );
        let host = tokio::spawn(host_service.run());
        let status = service_status_at(Uuid::now_v7().to_string(), &socket_path, &lock_path).await;
        let data = status.data.expect("host status");
        assert_eq!(data["phase"], "starting");
        assert_eq!(data["ready"], false);
        dispatcher
            .set_failed(crate::lifecycle::startup_error::storage_open_failed(
                "isolated failure".into(),
            ))
            .await;
        let status = service_status_at(Uuid::now_v7().to_string(), &socket_path, &lock_path).await;
        assert_eq!(status.data.expect("failure status")["phase"], "startup_failed");
        dispatcher.begin_draining().await;
        host_control.wait_for_drain().await.expect("business requests drained");
        let status = service_status_at(Uuid::now_v7().to_string(), &socket_path, &lock_path).await;
        assert_eq!(status.data.expect("runtime shutdown status")["phase"], "draining");
        host_control.close();
        host.await.expect("join host").expect("host shutdown");
        drop(owner);
        let status = service_status_at(Uuid::now_v7().to_string(), &socket_path, &lock_path).await;
        assert_eq!(status.data.expect("stopped after release")["phase"], "stopped");
    }
}
