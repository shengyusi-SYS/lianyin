use std::{future::Future, path::Path, time::Duration};

pub use crate::local_socket::{LocalListener as CliListener, connect};
use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use interprocess::local_socket::tokio::Stream;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

use super::contract::{CliError, CliErrorCode, CliRequest, CliResponse};

pub const MAX_CLI_FRAME_LENGTH: usize = 64 * 1024;
pub const CLI_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum CliTransportError {
    #[error("{0:#}")]
    Internal(#[source] anyhow::Error),
    #[error("{0:#}")]
    Unavailable(#[source] anyhow::Error),
    #[error("request may have been submitted: {0:#}")]
    Submitted(#[source] anyhow::Error),
}

fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder()
        .big_endian()
        .length_field_length(4)
        .max_frame_length(MAX_CLI_FRAME_LENGTH)
        .new_codec()
}

pub async fn send_request(
    path: &Path,
    request: &CliRequest,
    timeout: Duration,
) -> std::result::Result<CliResponse, CliTransportError> {
    let payload = serde_json::to_vec(request)
        .context("failed to serialize CLI request")
        .map_err(CliTransportError::Internal)?;
    let deadline = tokio::time::Instant::now() + timeout;
    let stream = tokio::time::timeout_at(deadline, connect(path))
        .await
        .map_err(|_| {
            CliTransportError::Unavailable(anyhow::anyhow!("CLI connect exceeded {} seconds", timeout.as_secs()))
        })?
        .map_err(CliTransportError::Unavailable)?;
    let mut framed = Framed::new(stream, codec());
    tokio::time::timeout_at(deadline, framed.send(payload.into()))
        .await
        .map_err(|_| CliTransportError::Submitted(anyhow::anyhow!("CLI send exceeded {} seconds", timeout.as_secs())))?
        .context("failed to send CLI request")
        .map_err(CliTransportError::Submitted)?;

    let payload = tokio::time::timeout_at(deadline, framed.next())
        .await
        .map_err(|_| {
            CliTransportError::Submitted(anyhow::anyhow!("CLI response exceeded {} seconds", timeout.as_secs()))
        })?
        .ok_or_else(|| CliTransportError::Submitted(anyhow::anyhow!("CLI socket closed before returning a response")))?
        .context("failed to read CLI response frame")
        .map_err(CliTransportError::Submitted)?;
    serde_json::from_slice(&payload)
        .context("failed to deserialize CLI response")
        .map_err(CliTransportError::Submitted)
}

pub async fn serve_connection<F, Fut>(stream: Stream, handler: F) -> Result<()>
where
    F: FnOnce(CliRequest) -> Fut,
    Fut: Future<Output = CliResponse>,
{
    let mut framed = Framed::new(stream, codec());
    let payload = framed
        .next()
        .await
        .ok_or_else(|| anyhow::anyhow!("CLI client closed before sending a request"))?
        .context("failed to read CLI request frame")?;
    let request = serde_json::from_slice::<CliRequest>(&payload).context("failed to deserialize CLI request")?;
    let is_mutation = request.command.is_mutation();
    let response = if is_mutation {
        // Once submitted, mutations finish against the backend even when the
        // client deadline expires. The caller receives `indeterminate` and
        // recovers through a query command.
        handler(request).await
    } else {
        let response = handler(request);
        tokio::pin!(response);
        tokio::select! {
            biased;
            response = &mut response => response,
            _ = framed.next() => return Err(anyhow::anyhow!("CLI client disconnected before the read-only response completed")),
        }
    };
    let mut payload = serde_json::to_vec(&response).context("failed to serialize CLI response")?;
    if payload.len() > MAX_CLI_FRAME_LENGTH {
        let error = match response.error {
            Some(error) => CliError::new(
                error.code,
                "command returned an error whose details exceed the response budget; query the current state",
            ),
            None if is_mutation => CliError::new(
                CliErrorCode::Indeterminate,
                "command ran but its result exceeds the response budget; query the current state before deciding whether to retry",
            ),
            None => CliError::new(
                CliErrorCode::ResponseTooLarge,
                "result exceeds the 64 KiB response budget; request a smaller page or narrower scope",
            ),
        };
        payload = serde_json::to_vec(&CliResponse::failure(response.request_id, error))
            .context("failed to serialize CLI response budget error")?;
    }
    framed
        .send(payload.into())
        .await
        .context("failed to send CLI response")?;
    framed.close().await.context("failed to close CLI response stream")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use futures_util::{SinkExt, StreamExt};
    use uuid::Uuid;

    use super::*;
    use crate::{
        contract::{CLI_SCHEMA_VERSION, CliCommand, ServiceCommand},
        test_support::socket_path,
    };

    fn request() -> CliRequest {
        CliRequest {
            schema_version: CLI_SCHEMA_VERSION,
            profile_hash: "profile-a".to_string(),
            request_id: Uuid::now_v7().to_string(),
            command: CliCommand::Service(ServiceCommand::Status),
        }
    }

    #[tokio::test]
    async fn uds_transport_closes_after_one_response() {
        let (_directory, path) = socket_path();
        let listener = CliListener::bind(&path).expect("bind test CLI socket");
        let server = tokio::spawn(async move {
            let stream = listener.accept().await.expect("accept test client");
            serve_connection(stream, |request| async move {
                CliResponse::success(request.request_id, serde_json::json!({ "running": true }))
            })
            .await
            .expect("serve one request");
        });

        let stream = connect(&path).await.expect("connect test client");
        let mut framed = Framed::new(stream, codec());
        framed
            .send(serde_json::to_vec(&request()).expect("encode request").into())
            .await
            .expect("send request");
        let response = framed.next().await.expect("response frame").expect("read response");
        let response: CliResponse = serde_json::from_slice(&response).expect("decode response");
        assert!(response.ok);
        assert!(framed.next().await.is_none(), "server must close after one response");
        server.await.expect("server task succeeds");
    }

    #[tokio::test]
    async fn cli_release_response_budget_returns_whole_boundary_or_explicit_error() {
        // T1: the real framing/socket boundary must carry the error as a valid
        // response. A serializer-only check would miss the current disconnect.
        for (extra, mutation) in [(0, false), (1, false), (1, true)] {
            let (_directory, path) = socket_path();
            let listener = CliListener::bind(&path).unwrap();
            let mut request = request();
            if mutation {
                request.command = CliCommand::Service(ServiceCommand::Stop);
            }
            let mut response = CliResponse::success(&request.request_id, serde_json::json!({"text": "曲\"\n"}));
            let base = serde_json::to_vec(&response).unwrap().len();
            response.data.as_mut().unwrap()["text"] = format!("曲\"\n{}", "x".repeat(65_536 - base + extra)).into();
            assert_eq!(serde_json::to_vec(&response).unwrap().len(), 65_536 + extra);
            let expected = response.clone();
            let server = tokio::spawn(async move {
                let stream = listener.accept().await.unwrap();
                serve_connection(stream, |_| async move { response }).await
            });
            let actual = send_request(&path, &request, Duration::from_secs(5)).await;
            let served = server.await.unwrap();
            assert!(served.is_ok(), "response must not end in a framing failure: {served:?}");
            let actual = actual.expect("oversized response must still return a valid error envelope");
            if extra == 0 {
                assert_eq!(actual, expected, "an exact-boundary response remains complete");
            } else {
                assert!(!actual.ok);
                assert!(actual.data.is_none());
                assert_eq!(actual.request_id, request.request_id);
                assert_eq!(
                    serde_json::to_value(actual.error.unwrap().code).unwrap(),
                    if mutation {
                        "indeterminate"
                    } else {
                        "response_too_large"
                    }
                );
            }
        }
    }

    #[tokio::test]
    async fn uds_transport_rejects_oversized_frame() {
        use tokio::io::AsyncWriteExt;

        let (_directory, path) = socket_path();
        let listener = CliListener::bind(&path).expect("bind test CLI socket");
        let server = tokio::spawn(async move {
            let stream = listener.accept().await.expect("accept test client");
            serve_connection(stream, |request| async move {
                CliResponse::success(request.request_id, serde_json::json!({}))
            })
            .await
        });

        let mut stream = connect(&path).await.expect("connect test client");
        // The length header is sufficient for rejection. Sending an entire
        // invalid body races the peer closing and can legitimately BrokenPipe.
        stream
            .write_all(&65_537u32.to_be_bytes())
            .await
            .expect("send oversized length header");

        assert!(
            tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .expect("reject the header without waiting for a body")
                .expect("server task join")
                .is_err()
        );
    }

    #[tokio::test]
    async fn read_only_disconnect_cancels_the_adapter_request() {
        let (_directory, path) = socket_path();
        let listener = CliListener::bind(&path).expect("bind test CLI socket");
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let stream = listener.accept().await.expect("accept test client");
            serve_connection(stream, |_| async move {
                let _ = started_tx.send(());
                std::future::pending::<CliResponse>().await
            })
            .await
        });

        let stream = connect(&path).await.expect("connect test client");
        let mut framed = Framed::new(stream, codec());
        framed
            .send(serde_json::to_vec(&request()).expect("encode request").into())
            .await
            .expect("send request");
        started_rx.await.expect("handler started");
        drop(framed);

        let result = tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .expect("read-only adapter must be cancelled after disconnect")
            .expect("server task join");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn mutation_disconnect_remains_inflight_until_backend_reply() {
        let (_directory, path) = socket_path();
        let listener = CliListener::bind(&path).expect("bind test CLI socket");
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let stream = listener.accept().await.expect("accept test client");
            serve_connection(stream, |request| async move {
                let _ = started_tx.send(());
                let _ = release_rx.await;
                CliResponse::success(request.request_id, serde_json::json!({ "updated": true }))
            })
            .await
        });

        let mut mutation = request();
        mutation.command = CliCommand::Setup(crate::contract::SetupCommand::SetName {
            name: "test".to_string(),
        });
        let stream = connect(&path).await.expect("connect test client");
        let mut framed = Framed::new(stream, codec());
        framed
            .send(serde_json::to_vec(&mutation).expect("encode request").into())
            .await
            .expect("send mutation");
        started_rx.await.expect("handler started");
        drop(framed);
        tokio::task::yield_now().await;
        assert!(!server.is_finished(), "mutation adapter must remain in flight");

        release_tx.send(()).expect("release backend reply");
        let _ = tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .expect("mutation adapter finishes after backend reply")
            .expect("server task join");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uds_socket_has_mode_0600() {
        use std::os::unix::fs::PermissionsExt;

        let (_directory, path) = socket_path();
        let _listener = CliListener::bind(&path).expect("bind test CLI socket");
        let mode = path.metadata().expect("socket metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn uds_socket_replaces_stale_path_and_removes_it_on_drop() {
        let (_directory, path) = socket_path();
        std::fs::write(&path, b"stale").expect("create stale socket placeholder");

        let listener = CliListener::bind(&path).expect("replace stale socket path");
        assert!(path.exists());
        drop(listener);

        assert!(!path.exists(), "normal listener drop removes the socket path");
    }
}
