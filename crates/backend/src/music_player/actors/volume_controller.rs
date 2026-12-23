// VolumeController - Volume Controller Actor
// 负责全局和区域音量控制

#![allow(dead_code)]

use anyhow::Result;
use ractor::{Actor, ActorProcessingErr, ActorRef};
use std::collections::HashMap;

use crate::music_player::types::{DeviceId, VolumeMessage, VolumeType, ZoneId};

/// VolumeController State
pub struct VolumeControllerState {
    master_volume: f32,
    zone_volumes: HashMap<ZoneId, f32>,
    device_volumes: HashMap<DeviceId, (f32, VolumeType)>,
    loudness_normalization_enabled: bool,
    target_loudness: f32,
}

impl Default for VolumeControllerState {
    fn default() -> Self {
        Self {
            master_volume: 100.0,
            zone_volumes: HashMap::new(),
            device_volumes: HashMap::new(),
            loudness_normalization_enabled: false,
            target_loudness: -14.0, // Default LUFS
        }
    }
}

/// VolumeController Actor
pub struct VolumeController;

#[ractor::async_trait]
impl Actor for VolumeController {
    type Msg = VolumeMessage;
    type State = VolumeControllerState;
    type Arguments = ();

    async fn pre_start(
        &self,
        _myself: ActorRef<Self::Msg>,
        _args: Self::Arguments,
    ) -> Result<Self::State, ActorProcessingErr> {
        tracing::debug!("VolumeController: starting");
        Ok(VolumeControllerState::default())
    }

    #[tracing::instrument(skip_all, name = "volume_controller")]
    async fn handle(
        &self,
        _myself: ActorRef<Self::Msg>,
        message: Self::Msg,
        state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        match message {
            VolumeMessage::SetMasterVolume(volume) => {
                tracing::debug!(volume, "SetMasterVolume");
                state.master_volume = volume.clamp(0.0, 100.0);
            }

            VolumeMessage::SetZoneVolume { zone_id, volume } => {
                tracing::debug!(zone_id, volume, "SetZoneVolume");
                state.zone_volumes.insert(zone_id, volume.clamp(0.0, 100.0));
            }

            VolumeMessage::SetDeviceVolume { device_id, volume } => {
                tracing::debug!(device_id, volume, "SetDeviceVolume");
                state
                    .device_volumes
                    .insert(device_id, (volume.clamp(0.0, 100.0), VolumeType::Level));
            }

            VolumeMessage::EnableLoudnessNormalization(enabled) => {
                tracing::debug!(enabled, "EnableLoudnessNormalization");
                state.loudness_normalization_enabled = enabled;
            }

            VolumeMessage::SetTargetLoudness(lufs) => {
                tracing::debug!(lufs, "SetTargetLoudness");
                state.target_loudness = lufs;
            }

            VolumeMessage::GetMasterVolume(reply) => {
                let _ = reply.send(state.master_volume);
            }

            VolumeMessage::GetZoneVolume { zone_id, reply } => {
                let volume = state.zone_volumes.get(&zone_id).copied().unwrap_or(100.0);
                let _ = reply.send(volume);
            }
        }
        Ok(())
    }

    async fn post_stop(
        &self,
        _myself: ActorRef<Self::Msg>,
        _state: &mut Self::State,
    ) -> Result<(), ActorProcessingErr> {
        tracing::debug!("VolumeController stopped");
        Ok(())
    }
}
