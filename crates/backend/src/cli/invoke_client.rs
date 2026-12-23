use anyhow::Result;
use lianyin_share::structs::invoke::*;
use tokio::sync::{mpsc::Sender, oneshot};

#[derive(Clone)]
pub struct InvokeClient {
    ivk_tx: Sender<Ivk>,
    playback_sequence: Option<u64>,
}

impl InvokeClient {
    pub fn new(ivk_tx: Sender<Ivk>) -> Self {
        Self {
            ivk_tx,
            playback_sequence: None,
        }
    }

    pub(crate) fn with_playback_sequence(&self, sequence: u64) -> Self {
        let mut scoped = self.clone();
        scoped.playback_sequence = Some(sequence);
        scoped
    }

    async fn request<R, F>(&self, build: F) -> Result<R>
    where
        F: FnOnce(oneshot::Sender<R>) -> Ivk,
    {
        let (reply_tx, reply_rx) = oneshot::channel();
        let request = build(reply_tx);
        let request = match self.playback_sequence.filter(|_| request.orders_playback_intake()) {
            Some(sequence) => Ivk::Sequenced {
                sequence,
                request: Box::new(request),
            },
            None => request,
        };
        self.ivk_tx.send(request).await?;
        Ok(reply_rx.await?)
    }
}

macro_rules! gen_invoke_client_impl {
    (
        @with_params { $( [$fn_p:ident, $var_p:ident, $param_p:ty, $ret_p:ty] ),* $(,)? }
        @no_params { $( [$fn_n:ident, $var_n:ident, $ret_n:ty] ),* $(,)? }
    ) => {
        #[async_trait::async_trait]
        impl InvokeSenderTrait for InvokeClient {
            $(
                async fn $fn_p(&self, params: $param_p) -> Result<$ret_p> {
                    self.request(|reply| Ivk::$var_p(reply, params)).await?
                }
            )*
            $(
                async fn $fn_n(&self) -> Result<$ret_n> {
                    self.request(|reply| Ivk::$var_n(reply)).await?
                }
            )*
        }
    };
}

lianyin_share::with_invoke_table!(gen_invoke_client_impl);

#[cfg(test)]
mod tests {
    use lianyin_share::structs::invoke::{InvokeSenderTrait, Ivk, RescanLibraryInvoke};

    use super::InvokeClient;

    #[tokio::test]
    async fn invoke_client_sends_generated_invoke_and_returns_reply() {
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let client = InvokeClient::new(ivk_tx);

        let backend = tokio::spawn(async move {
            let Ivk::RescanLibrary(reply, params) = ivk_rx.recv().await.expect("receive invoke") else {
                panic!("unexpected invoke variant");
            };
            assert_eq!(params.id, "library-a");
            reply
                .send(Ok(lianyin_share::structs::invoke::LibraryScanSubmission::Local {
                    activity_id: "scan-a".into(),
                }))
                .expect("return invoke result");
        });

        client
            .rescan_library(RescanLibraryInvoke {
                id: "library-a".to_string(),
            })
            .await
            .expect("invoke succeeds");
        backend.await.expect("backend task succeeds");
    }
}
