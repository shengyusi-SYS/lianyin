//! Owns the native capture endpoint. Zones subscribe and stop independently.
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use lianyin_share::structs::request::PlaybackSourceOutcome;
use tokio::{sync::oneshot, task::JoinHandle};

use super::{
    buffered::{InputCancellation, unobserved_failure},
    format::MIX_FORMAT,
    live::{LiveFeed, LiveInput},
};

#[cfg(any(target_os = "windows", target_os = "macos"))]
mod cpal_input;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;

#[derive(Clone, Copy)]
pub(crate) enum CaptureAction {
    Enable,
    Disable,
    Read,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum NativeCaptureError {
    #[cfg(target_os = "linux")]
    #[error("Open a PipeWire audio session to capture system sound.")]
    AudioSession,
    #[cfg(target_os = "windows")]
    #[error("Enable Steam Streaming Speakers or install VB-CABLE.")]
    VirtualOutput,
    #[cfg(target_os = "macos")]
    #[error("Allow system audio recording in macOS settings.")]
    Permission,
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    #[error("System audio capture is unavailable on this backend.")]
    Unsupported,
}

impl NativeCaptureError {
    pub(crate) fn status(&self) -> lianyin_share::structs::audio_input::LocalCaptureStatus {
        use lianyin_share::structs::audio_input::LocalCaptureStatus;
        match self {
            #[cfg(target_os = "linux")]
            Self::AudioSession => LocalCaptureStatus::NeedsAudioSession,
            #[cfg(target_os = "windows")]
            Self::VirtualOutput => LocalCaptureStatus::NeedsVirtualOutput,
            #[cfg(target_os = "macos")]
            Self::Permission => LocalCaptureStatus::NeedsPermission,
            #[cfg(not(any(target_os = "linux", target_os = "windows")))]
            Self::Unsupported => LocalCaptureStatus::Unsupported,
        }
    }
}

type Registered = oneshot::Sender<Result<()>>;

pub(crate) struct LocalCapture {
    pub(crate) source: Arc<LiveInput>,
    worker: Option<JoinHandle<Result<()>>>,
}

impl LocalCapture {
    pub(crate) async fn open() -> Result<Self> {
        let (feed, input) = LiveInput::clocked(MIX_FORMAT)?;
        let source = Arc::new(input);
        let stop = source.cancellation();
        let (ready, registered) = oneshot::channel();
        let worker = tokio::task::spawn_blocking(move || {
            let result = run(&feed, &stop, ready);
            feed.finish(if stop.is_cancelled() {
                PlaybackSourceOutcome::Cancelled
            } else {
                unobserved_failure()
            });
            result
        });
        let mut capture = Self {
            source,
            worker: Some(worker),
        };
        match registered.await {
            Ok(Ok(())) => Ok(capture),
            Ok(Err(error)) => {
                capture.close().await;
                Err(error)
            }
            Err(_) => {
                capture.join().await?;
                Err(anyhow!("Audio capture stopped before the system output was ready."))
            }
        }
    }

    pub(crate) fn is_running(&self) -> bool {
        self.worker.as_ref().is_some_and(|worker| !worker.is_finished())
    }

    async fn join(&mut self) -> Result<()> {
        if let Some(worker) = self.worker.take() {
            worker.await.context("audio capture worker")??;
        }
        Ok(())
    }

    pub(crate) async fn close(mut self) {
        self.source.cancellation().cancel();
        if let Err(error) = self.join().await {
            tracing::debug!(%error, "audio capture closed");
        }
    }
}

impl Drop for LocalCapture {
    fn drop(&mut self) {
        self.source.cancellation().cancel();
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::is_capture_output;
#[cfg(target_os = "linux")]
use linux::run;

#[cfg(target_os = "macos")]
use macos::run;
#[cfg(target_os = "windows")]
pub(crate) use windows::is_capture_output;
#[cfg(target_os = "windows")]
use windows::run;
#[cfg(all(test, target_os = "windows"))]
pub(crate) use windows::virtual_render_endpoint;

#[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
fn run(_: &LiveFeed, _: &InputCancellation, _: Registered) -> Result<()> {
    Err(NativeCaptureError::Unsupported.into())
}
