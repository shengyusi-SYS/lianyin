//! Android output facts have no control-Zone routing context.
use crate::invoke_sender::InvokeSender;
use lianyin_share::structs::invoke::InvokeSenderTrait;

#[derive(Clone, Copy)]
pub(crate) enum AndroidAudioOutputEvent {
    #[cfg(target_os = "android")]
    TopologyChanged,
    BecomingNoisy,
}

pub(crate) async fn dispatch_audio_output_event(
    sender: &InvokeSender,
    event: AndroidAudioOutputEvent,
) -> anyhow::Result<()> {
    match event {
        #[cfg(target_os = "android")]
        AndroidAudioOutputEvent::TopologyChanged => sender.refresh_devices().await,
        AndroidAudioOutputEvent::BecomingNoisy => sender.audio_output_became_noisy().await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::invoke::Ivk;

    #[tokio::test]
    async fn output_route_ux_noisy_dispatch_is_local_fact_without_control_zone() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let sender = InvokeSender { ivk_tx: tx };
        let dispatch =
            tokio::spawn(
                async move { dispatch_audio_output_event(&sender, AndroidAudioOutputEvent::BecomingNoisy).await },
            );
        let request = rx.recv().await.expect("output fact");
        let Ivk::AudioOutputBecameNoisy(reply) = request else {
            panic!("NOISY must not dispatch media transport or Zone Pause");
        };
        reply.send(Ok(())).expect("request active");
        dispatch.await.expect("dispatcher").expect("local fact delivered");
    }
}
