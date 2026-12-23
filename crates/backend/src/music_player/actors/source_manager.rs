//! Local source acquisition and file metadata. Each Zone owns its own subscription.

use crate::music_player::{audio_input::live::LiveInput, http_range_reader::SourceWorkerTasks};
use anyhow::{Context, Result};
use ractor::{Actor, ActorProcessingErr, ActorRef};
use std::fs::File;
use std::path::PathBuf;
use std::{
    collections::HashMap,
    sync::{Arc, Weak},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::music_player::audio_input::capture::{CaptureAction, LocalCapture};
use crate::music_player::types::{AudioFormatInfo, BitDepth, SourceManagerMessage, TrackInfo};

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
            SourceManagerMessage::GetTrackInfo { file_path, reply } => {
                tracing::debug!(?file_path, "获取音轨信息");
                let result = Self::get_track_info(&PathBuf::from(&file_path));
                let _ = reply.send(result);
            }

            SourceManagerMessage::GetAudioFormat { file_path, reply } => {
                tracing::debug!(?file_path, "获取音频格式");
                let result = Self::get_audio_format(&PathBuf::from(&file_path));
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

impl SourceManager {
    /// 获取音频文件的完整元数据
    ///
    /// 使用 symphonia 探测文件格式并提取音轨信息：
    /// - 标题（从文件名提取）
    /// - 采样率
    /// - 声道数
    /// - 位深度
    /// - 时长
    fn get_track_info(file_path: &PathBuf) -> Result<TrackInfo> {
        use symphonia::core::codecs::CODEC_TYPE_NULL;
        use symphonia::core::formats::FormatOptions;
        use symphonia::core::io::MediaSourceStream;
        use symphonia::core::meta::MetadataOptions;
        use symphonia::core::probe::Hint;

        let file = File::open(file_path).with_context(|| format!("无法打开音频文件: {}", file_path.display()))?;
        let mss = MediaSourceStream::new(Box::new(file), Default::default());

        let mut hint = Hint::new();
        if let Some(ext) = file_path.extension().and_then(|e| e.to_str()) {
            hint.with_extension(ext);
        }

        let probed = symphonia::default::get_probe()
            .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
            .context("不支持的音频格式")?;

        let track = probed
            .format
            .tracks()
            .iter()
            .find(|track| track.codec_params.codec != CODEC_TYPE_NULL)
            .or_else(|| probed.format.default_track())
            .context("找不到音频轨道")?;

        let codec_params = &track.codec_params;
        let sample_rate = codec_params.sample_rate.unwrap_or(44100);
        let channels = codec_params.channels.map(|c| c.count()).unwrap_or(2) as u8;
        let bit_depth = codec_params
            .bits_per_sample
            .map(|b| match b {
                16 => BitDepth::Bit16,
                24 => BitDepth::Bit24,
                32 => BitDepth::Bit32,
                _ => BitDepth::Float32,
            })
            .unwrap_or(BitDepth::Float32);

        let duration_ms = if let Some(n_frames) = codec_params.n_frames {
            (n_frames as u64 * 1000) / sample_rate as u64
        } else {
            0
        };

        Ok(TrackInfo {
            id: uuid::Uuid::new_v4(),
            title: String::new(),
            artist: None,
            album: None,
            duration_ms,
            sample_rate,
            bit_depth,
            channels,
        })
    }

    /// 获取音频文件的格式信息
    fn get_audio_format(file_path: &PathBuf) -> Result<AudioFormatInfo> {
        let track_info = Self::get_track_info(file_path)?;
        Ok(AudioFormatInfo {
            sample_rate: track_info.sample_rate,
            channels: track_info.channels,
            bit_depth: track_info.bit_depth,
            duration_ms: track_info.duration_ms,
        })
    }
}
