use anyhow::Result;

use lianyin_share::structs::invoke::*;
use tokio::sync::{mpsc::Sender, oneshot};

/// One ticket per UI transport interaction. Only its first channel send is
/// ordered; waiting for the result never blocks the next interaction.
pub(crate) struct PlaybackDispatchTicket {
    pub id: u64,
    previous: Option<oneshot::Receiver<()>>,
    release: std::sync::Arc<std::sync::Mutex<Option<oneshot::Sender<()>>>>,
}

pub(crate) fn reserve_playback_request() -> PlaybackDispatchTicket {
    static LAST: std::sync::Mutex<Option<oneshot::Receiver<()>>> = std::sync::Mutex::new(None);
    let (release, next) = oneshot::channel();
    let mut last = LAST.lock().unwrap_or_else(|error| error.into_inner());
    let previous = last.replace(next);
    let id = next_playback_request_id();
    PlaybackDispatchTicket {
        id,
        previous,
        release: std::sync::Arc::new(std::sync::Mutex::new(Some(release))),
    }
}

struct PlaybackRequestContext {
    id: u64,
    release: std::sync::Arc<std::sync::Mutex<Option<oneshot::Sender<()>>>>,
}

tokio::task_local! { static PLAYBACK_REQUEST: PlaybackRequestContext; }

pub(crate) async fn ordered_playback<F: std::future::Future>(ticket: PlaybackDispatchTicket, future: F) -> F::Output {
    if let Some(previous) = ticket.previous {
        let _ = previous.await;
    }
    PLAYBACK_REQUEST
        .scope(
            PlaybackRequestContext {
                id: ticket.id,
                release: ticket.release,
            },
            future,
        )
        .await
}

#[derive(Clone)]
pub struct InvokeSender {
    pub ivk_tx: Sender<Ivk>,
}

impl InvokeSender {
    pub async fn request<R, F>(&self, f: F) -> Result<R>
    where
        F: FnOnce(oneshot::Sender<R>) -> Ivk,
    {
        let (tx, rx) = oneshot::channel();
        let request = f(tx);
        let request = match PLAYBACK_REQUEST.try_with(|context| context.id).ok() {
            Some(sequence) => Ivk::Sequenced {
                sequence,
                request: Box::new(request),
            },
            None => request,
        };
        let playback = request.orders_playback_intake();
        self.ivk_tx.send(request).await?;
        if playback {
            let _ = PLAYBACK_REQUEST.try_with(|context| {
                // Dropping the sender also releases a ticket whose task was cancelled.
                context.release.lock().unwrap_or_else(|error| error.into_inner()).take();
            });
        }
        let res = rx.await?;
        Ok(res)
    }
}

/// 自动生成 InvokeSenderTrait 实现
/// 由 `with_invoke_table!` 宏驱动，无需手动维护
macro_rules! gen_invoke_sender_impl {
    (
        @with_params { $( [$fn_p:ident, $var_p:ident, $param_p:ty, $ret_p:ty] ),* $(,)? }
        @no_params { $( [$fn_n:ident, $var_n:ident, $ret_n:ty] ),* $(,)? }
    ) => {
        #[async_trait::async_trait]
        impl InvokeSenderTrait for InvokeSender {
            $(
                async fn $fn_p(&self, params: $param_p) -> Result<$ret_p> {
                    self.request(|tx| Ivk::$var_p(tx, params)).await?
                }
            )*
            $(
                async fn $fn_n(&self) -> Result<$ret_n> {
                    self.request(|tx| Ivk::$var_n(tx)).await?
                }
            )*
        }
    };
}

lianyin_share::with_invoke_table!(gen_invoke_sender_impl);
