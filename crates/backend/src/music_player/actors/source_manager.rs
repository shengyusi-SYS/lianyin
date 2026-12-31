//! Live source acquisition and shared file input. Each Zone owns its own subscription.

use crate::music_player::{audio_input::live::LiveInput, http_range_reader::SourceWorkerTasks};
use anyhow::Result;
use ractor::{Actor, ActorProcessingErr, ActorRef};
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::music_player::audio_input::capture::{CaptureAction, LocalCapture};
use crate::music_player::types::SourceManagerMessage;

#[derive(Default)]
pub struct SourceManagerState {
    capture: Option<LocalCapture>,
    networks: HashMap<(Uuid, String), Weak<LiveInput>>,
    tasks: SourceWorkerTasks,
    shutdown: CancellationToken,
}

/// SourceManager Actor
pub struct SourceManager;

#[ractor::async_trait]
impl Actor for SourceManager {
    type Msg = SourceManagerMessage;
    type State = SourceManagerState;
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::info!("SourceManager: 启动");
        Ok(SourceManagerState::default())
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            #[cfg(not(feature = "local-preview"))]
            SourceManagerMessage::SubscribeRemoteSource {
                source,
                clock,
                client,
                reply,
            } => {
                state.tasks.join(false).await;
                let result = source.start(clock, client, state.shutdown.child_token(), &state.tasks);
                let _ = reply.send(result);
            }
            SourceManagerMessage::OpenSavedNetwork { id, url, reply } => {
                state.tasks.join(false).await;
                let _ = reply.send(state.open_network(id, url));
            }
            #[cfg(not(feature = "local-preview"))]
            SourceManagerMessage::OpenSharedFile {
                id,
                name,
                path,
                position_ms,
                reply,
            } => {
                state.tasks.join(false).await;
                let tasks = state.tasks.clone();
                let lifetime = state.shutdown.child_token();
                state.tasks.register(tokio::spawn(async move {
                    let read = crate::music_player::audio_input::decode::open_file_reader(
                        path,
                        id,
                        name,
                        position_ms,
                        lifetime,
                        &tasks,
                    )
                    .await;
                    let _ = reply.send(read);
                }));
            }
            SourceManagerMessage::LocalCapture { action, reply } => {
                let result = state.local_capture(action).await;
                let _ = reply.send(result);
            }
        }
        Ok(())
    }

    async fn post_stop(&self, _myself: ActorRef<Self::Msg>, state: &mut Self::State) -> Result<(), ActorProcessingErr> {
        state.shutdown.cancel();
        for origin in state.networks.values().filter_map(Weak::upgrade) {
            origin.cancellation().cancel();
        }
        state.tasks.join(true).await;
        if let Some(capture) = state.capture.take() {
            capture.close().await;
        }
        tracing::info!("SourceManager: 停止");
        Ok(())
    }
}

impl SourceManagerState {
    fn open_network(&mut self, id: Uuid, url: String) -> Result<Arc<LiveInput>> {
        #[cfg(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android",
            target_os = "ios"
        ))]
        {
            self.networks.retain(|_, input| input.strong_count() != 0);
            let key = (id, url);
            if let Some(input) = self
                .networks
                .get(&key)
                .and_then(Weak::upgrade)
                .filter(|input| input.is_running())
            {
                return Ok(input);
            }
            let input = Arc::new(crate::music_player::audio_input::network::open(id, &key.1, &self.tasks));
            self.networks.insert(key, Arc::downgrade(&input));
            Ok(input)
        }
        #[cfg(not(any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android",
            target_os = "ios"
        )))]
        {
            let _ = (id, url);
            anyhow::bail!("Network audio sources are unavailable on this device.")
        }
    }

    async fn local_capture(
        &mut self,
        action: CaptureAction,
    ) -> Result<Option<std::sync::Arc<crate::music_player::audio_input::live::LiveInput>>> {
        if self.capture.as_ref().is_some_and(|capture| !capture.is_running())
            || matches!(action, CaptureAction::Disable)
        {
            if let Some(capture) = self.capture.take() {
                capture.close().await;
            }
        }
        if self.capture.is_none() && matches!(action, CaptureAction::Enable) {
            self.capture = Some(LocalCapture::open().await?);
        }
        Ok(self.capture.as_ref().map(|capture| capture.source.clone()))
    }
}
