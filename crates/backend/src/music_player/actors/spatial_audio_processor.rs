// SpatialAudioProcessor - Spatial Audio Processor Actor
// 预留：用于空间音频处理（AudioNimbus/Steam Audio 集成）

#![allow(dead_code)]

use anyhow::Result;
use ractor::{Actor, ActorProcessingErr, ActorRef};

use crate::music_player::types::{SpatialAudioConfig, SpatialAudioMessage};

/// SpatialAudioProcessor State
pub struct SpatialAudioProcessorState {
    config: Option<SpatialAudioConfig>,
}

impl Default for SpatialAudioProcessorState {
    fn default() -> Self {
        Self { config: None }
    }
}

/// SpatialAudioProcessor Actor
pub struct SpatialAudioProcessor;

#[ractor::async_trait]
impl Actor for SpatialAudioProcessor {
    type Msg = SpatialAudioMessage;
    type State = SpatialAudioProcessorState;
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::info!("SpatialAudioProcessor: starting");
        Ok(SpatialAudioProcessorState::default())
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            SpatialAudioMessage::Initialize { config } => {
                tracing::info!("SpatialAudioProcessor: Initialize");
                state.config = Some(config);
                // TODO: 初始化空间音频引擎
            }

            SpatialAudioMessage::Shutdown => {
                tracing::info!("SpatialAudioProcessor: Shutdown");
                state.config = None;
                // TODO: 清理空间音频引擎资源
            }
        }
        Ok(())
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        tracing::info!("SpatialAudioProcessor stopped");
        Ok(())
    }
}
