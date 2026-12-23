// AudioRouter - Audio Router Actor
// 预留：用于声道路由功能

#![allow(dead_code)]

use anyhow::Result;
use ractor::{Actor, ActorProcessingErr, ActorRef};
use std::collections::HashMap;

use crate::music_player::types::{AudioRouterMessage, ChannelRouting, ZoneId};

/// AudioRouter State
pub struct AudioRouterState {
    zone_routings: HashMap<ZoneId, ChannelRouting>,
}

impl Default for AudioRouterState {
    fn default() -> Self {
        Self {
            zone_routings: HashMap::new(),
        }
    }
}

/// AudioRouter Actor
pub struct AudioRouter;

#[ractor::async_trait]
impl Actor for AudioRouter {
    type Msg = AudioRouterMessage;
    type State = AudioRouterState;
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::info!("AudioRouter: starting");
        Ok(AudioRouterState::default())
    }

    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            AudioRouterMessage::SetChannelRouting { zone_id, routing } => {
                tracing::info!(zone_id, "SetChannelRouting");
                state.zone_routings.insert(zone_id, routing);
            }

            AudioRouterMessage::MapChannels {
                input,
                mapping: _,
                reply,
            } => {
                tracing::debug!("AudioRouter: MapChannels");
                // TODO: 实现声道映射
                // 当前仅透传
                let _ = reply.send(input);
            }
        }
        Ok(())
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        tracing::info!("AudioRouter stopped");
        Ok(())
    }
}
