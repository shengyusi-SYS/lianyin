//! # InvokeHandler - 前端调用分发器
//!
//! 接收前端 Invoke 消息，分发到 Handler 对应方法。
//! 所有分发逻辑由 `with_invoke_table!` 宏自动生成。

use std::time::Instant;

use futures_util::{FutureExt, future::BoxFuture};
use lianyin_share::structs::invoke::*;

use tokio::sync::{mpsc::Receiver, oneshot};
use tokio::task::{JoinError, JoinSet};
use tokio_util::sync::CancellationToken;
use tracing::Instrument;

use crate::handler::HandlerArc;

pub struct InvokeHandler;

impl InvokeHandler {
    #[cfg(test)]
    pub(crate) async fn run_for_test(ivk_rx: Receiver<Ivk>, handler: HandlerArc) {
        Self::run(ivk_rx, handler, CancellationToken::new(), CancellationToken::new()).await;
    }

    pub async fn run(
        ivk_rx: Receiver<Ivk>,
        handler: HandlerArc,
        stop_intake: CancellationToken,
        stop_disposable_reads: CancellationToken,
    ) {
        run_intake(ivk_rx, stop_intake, move |ivk, handlers| {
            let ivk = match ivk {
                Ivk::Sequenced { .. } => ivk,
                request => Ivk::Sequenced {
                    sequence: next_playback_request_id(),
                    request: Box::new(request),
                },
            };
            // Serialize only the control intake, never source preparation or its reply.
            let playback = ivk.orders_playback_intake();
            if playback {
                let (sender, admission) = tokio::sync::oneshot::channel();
                let mut scoped = (*handler).clone();
                scoped.music_player_controller = scoped.music_player_controller.with_dispatch_admission(sender);
                handlers.spawn(handle_invoke(ivk, std::sync::Arc::new(scoped)));
                Some(admission)
            } else {
                if is_disposable_read(&ivk) {
                    let cancel = stop_disposable_reads.clone();
                    let work = handle_invoke(ivk, handler.clone());
                    handlers.spawn(async move {
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {
                                tracing::debug!("Application shutdown cancelled a disposable read");
                            }
                            _ = work => {}
                        }
                    });
                } else {
                    handlers.spawn(handle_invoke(ivk, handler.clone()));
                }
                None
            }
        })
        .await;
    }
}

fn is_disposable_read(mut invoke: &Ivk) -> bool {
    while let Ivk::Sequenced { request, .. } = invoke {
        invoke = request;
    }
    matches!(invoke, Ivk::EnsureZoneEntryCover(..) | Ivk::GetZoneEntryLyrics(..))
}

/// Own dispatched tasks until they settle. An outstanding playback admission
/// blocks subsequent requests, but never intake closure or completed-task reaping.
async fn run_intake<Request>(
    mut requests: Receiver<Request>,
    stop_intake: CancellationToken,
    mut dispatch: impl FnMut(Request, &mut JoinSet<()>) -> Option<oneshot::Receiver<()>>,
) {
    let mut handlers = JoinSet::new();
    let mut admission: Option<oneshot::Receiver<()>> = None;
    loop {
        tokio::select! {
            biased;
            _ = stop_intake.cancelled(), if !requests.is_closed() => {
                requests.close();
            }
            _ = async {
                if let Some(pending) = &mut admission {
                    let _ = pending.await;
                }
            }, if admission.is_some() => {
                admission = None;
            }
            Some(result) = handlers.join_next(), if !handlers.is_empty() => {
                report_handler_completion(result);
            }
            request = requests.recv(), if admission.is_none() => {
                let Some(request) = request else { break };
                admission = dispatch(request, &mut handlers);
            }
        }
    }
    // Closing intake drains buffered requests; it never cancels accepted work.
    while let Some(result) = handlers.join_next().await {
        report_handler_completion(result);
    }
}

fn report_handler_completion(result: Result<(), JoinError>) {
    if let Err(error) = result {
        tracing::error!(%error, "invoke handler task failed");
    }
}

#[inline(never)]
fn invoke_span(name: &'static str) -> tracing::Span {
    tracing::debug_span!("invoke", name)
}

#[inline(never)]
fn report_slow_invoke(name: &'static str, started: Instant) {
    let elapsed_ms = started.elapsed().as_millis();
    if elapsed_ms > 100 {
        tracing::warn!(invoke = name, elapsed_ms = elapsed_ms as u64, "slow invoke");
    }
}

// GUI and CLI share this boundary. Mixed settings still go through their
// normal Handler so that local options can be read and saved.
#[cfg(feature = "local-preview")]
fn local_preview_invoke(invoke: Ivk) -> Option<Ivk> {
    fn unavailable<T>(reply: oneshot::Sender<anyhow::Result<T>>) {
        let _ = reply.send(Err(anyhow::anyhow!("Peer sharing is unavailable in the local preview")));
    }
    match invoke {
        // Local output and zone views also request these lists. The full
        // handlers can create policy files and reconcile stored memberships.
        Ivk::GetDiscoveredClients(reply) => {
            let _ = reply.send(Ok(Vec::new()));
        }
        Ivk::GetJoinedZones(reply) => {
            let _ = reply.send(Ok(Vec::new()));
        }
        Ivk::SetEnhancedScan(reply, _) => unavailable(reply),
        Ivk::SetAssistedActivationReceiving(reply, _) => unavailable(reply),
        // Claim/release change the persisted sharing intent, not audio routing.
        Ivk::ForceReleaseDevice(reply, _)
        | Ivk::SetDeviceAutoRestore(reply, _)
        | Ivk::ForceRevokeDeviceSharing(reply, _) => unavailable(reply),
        Ivk::ClaimDevice(reply, _)
        | Ivk::ReleaseDevice(reply, _)
        | Ivk::SetClaimAutoApprove(reply, _)
        | Ivk::UpdateSharingSettings(reply, _)
        | Ivk::UpdateNetworkPolicy(reply, _)
        | Ivk::SetZonePeerPolicy(reply, _) => unavailable(reply),
        Ivk::GetSharingSettings(reply) => unavailable(reply),
        Ivk::GetNetworkPolicy(reply) => unavailable(reply),
        Ivk::GetZonePeerPolicy(reply, _) => unavailable(reply),
        Ivk::GetDeviceZoneJoinPolicy(reply, _) | Ivk::SetDeviceZoneJoinPolicy(reply, _) => unavailable(reply),
        other => return Some(other),
    }
    None
}

// Build the concrete handler and send its typed reply inside the boxed task.
// The shared dispatcher only polls a single erased task and never holds all
// handler construction temporaries in its poll stack frame.
macro_rules! boxed_invoke_handler {
    ($method:ident $(, $param:ident: $param_type:ty)?; $reply_type:ty) => {
        #[inline(never)]
        pub(super) fn $method(
            handler: HandlerArc,
            reply: oneshot::Sender<anyhow::Result<$reply_type>>,
            $($param: $param_type,)?
        ) -> BoxFuture<'static, ()> {
            let name = stringify!($method);
            let started = Instant::now();
            let span = invoke_span(name);
            async move {
                let result = async move { handler.$method($($param)?).await }.instrument(span).await;
                report_slow_invoke(name, started);
                let _ = reply.send(result);
            }
            .boxed()
        }
    };
}

macro_rules! gen_invoke_dispatch {
    (
        @with_params { $( [$fn_p:ident, $var_p:ident, $param_p:ty, $ret_p:ty] ),* $(,)? }
        @no_params { $( [$fn_n:ident, $var_n:ident, $ret_n:ty] ),* $(,)? }
    ) => {
        mod boxed_handlers {
            use super::*;
            $(boxed_invoke_handler!($fn_p, params: $param_p; $ret_p);)*
            $(boxed_invoke_handler!($fn_n; $ret_n);)*
        }

        async fn handle_invoke(
            mut ivk: Ivk,
            mut handler: HandlerArc,
        ) {
            let mut sequence = None;
            while let Ivk::Sequenced { sequence: id, request } = ivk {
                sequence = Some(id);
                ivk = *request;
            }
            #[cfg(feature = "local-preview")]
            let Some(ivk) = local_preview_invoke(ivk) else { return };
            let mut scoped = (*handler).clone();
            scoped.music_player_controller = scoped.music_player_controller.with_request_sequence(
                sequence.unwrap_or_else(next_playback_request_id));
            handler = std::sync::Arc::new(scoped);
            let task = match ivk {
                Ivk::Sequenced { .. } => unreachable!("request envelope removed before dispatch"),
                $(Ivk::$var_p(sender, params) => boxed_handlers::$fn_p(handler.clone(), sender, params),)*
                $(Ivk::$var_n(sender) => boxed_handlers::$fn_n(handler.clone(), sender),)*
            };
            task.await;
            // A rejection before dispatch also releases the next intake turn.
            handler.music_player_controller.finish_dispatch_admission();
        }
    };
}

lianyin_share::with_invoke_table!(gen_invoke_dispatch);

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use futures_util::FutureExt;
    use tokio::sync::{mpsc, oneshot};
    use tokio_util::sync::CancellationToken;

    use super::run_intake;

    #[cfg(feature = "local-preview")]
    #[test]
    fn local_preview_declines_peer_preferences_before_dispatch_but_preserves_local_reads() {
        use lianyin_share::structs::invoke::{Ivk, SetDeviceZoneJoinPolicyInvoke};

        let (reply, mut result) = oneshot::channel();
        let change = Ivk::SetDeviceZoneJoinPolicy(
            reply,
            SetDeviceZoneJoinPolicyInvoke {
                device_id: "local-output".into(),
                enabled: true,
            },
        );
        assert!(super::local_preview_invoke(change).is_none());
        assert!(result.try_recv().unwrap().is_err());
        let (reply, mut result) = oneshot::channel();
        assert!(super::local_preview_invoke(Ivk::GetDiscoveredClients(reply)).is_none());
        assert!(result.try_recv().unwrap().unwrap().is_empty());
        let (reply, mut result) = oneshot::channel();
        assert!(super::local_preview_invoke(Ivk::GetJoinedZones(reply)).is_none());
        assert!(result.try_recv().unwrap().unwrap().is_empty());
        let (reply, _result) = oneshot::channel();
        assert!(matches!(
            super::local_preview_invoke(Ivk::GetBackendSettings(reply)),
            Some(Ivk::GetBackendSettings(_))
        ));
    }

    // T1: exercise the production receiver/task lifecycle with controlled
    // admission and task settlement; no Handler, global DB or playback devices.
    #[tokio::test]
    async fn explicit_stop_closes_during_admission_then_drains_and_joins() {
        struct Request {
            id: u8,
            admission: Option<oneshot::Receiver<()>>,
            finish: oneshot::Receiver<()>,
        }

        tokio::time::timeout(Duration::from_secs(2), async {
            let (sender, receiver) = mpsc::channel(2);
            let stop = CancellationToken::new();
            let (admit, admission) = oneshot::channel();
            let (finish_first, first_finish) = oneshot::channel();
            let (finish_second, second_finish) = oneshot::channel();
            let (started, mut starts) = mpsc::unbounded_channel();
            let (settled, mut settlements) = mpsc::unbounded_channel();
            sender
                .send(Request {
                    id: 1,
                    admission: Some(admission),
                    finish: first_finish,
                })
                .await
                .unwrap();
            sender
                .send(Request {
                    id: 2,
                    admission: None,
                    finish: second_finish,
                })
                .await
                .unwrap();

            let intake = run_intake(receiver, stop.clone(), move |request: Request, handlers| {
                let started = started.clone();
                let settled = settled.clone();
                handlers.spawn(async move {
                    started.send(request.id).unwrap();
                    request.finish.await.unwrap();
                    settled.send(request.id).unwrap();
                });
                request.admission
            });
            tokio::pin!(intake);

            tokio::select! {
                biased;
                _ = &mut intake => panic!("intake returned before the first request settled"),
                id = starts.recv() => assert_eq!(id, Some(1)),
            }
            stop.cancel();
            tokio::select! {
                biased;
                _ = &mut intake => panic!("stop discarded accepted work"),
                _ = sender.closed() => {}
            }
            assert!(sender.is_closed(), "close must not wait for playback admission");
            assert!(
                matches!(starts.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
                "the queued request must still wait for the original admission"
            );

            admit.send(()).unwrap();
            tokio::select! {
                biased;
                _ = &mut intake => panic!("intake returned without draining the queued request"),
                id = starts.recv() => assert_eq!(id, Some(2)),
            }
            assert!(
                intake.as_mut().now_or_never().is_none(),
                "accepted tasks are still pending"
            );

            finish_first.send(()).unwrap();
            tokio::select! {
                biased;
                _ = &mut intake => panic!("intake returned while the second request was pending"),
                id = settlements.recv() => assert_eq!(id, Some(1)),
            }
            assert!(
                intake.as_mut().now_or_never().is_none(),
                "the second task must be joined too"
            );
            finish_second.send(()).unwrap();
            intake.await;
            assert_eq!(settlements.recv().await, Some(2));
            // Keep the original sender alive through completion: shutdown must
            // not depend on every frontend/CLI sender being dropped.
            drop(sender);
        })
        .await
        .expect("explicit intake shutdown and accepted-task settlement must finish");
    }
}
