//! File outputs keep their asynchronous pacing on a shared thread where each DSP graph stays local.
use std::sync::{Arc, OnceLock, atomic::AtomicBool};

use anyhow::{Context, Result};
use tokio::{
    sync::{mpsc, oneshot},
    task::JoinHandle,
};

use crate::music_player::{
    audio_input::buffered::BufferedInput,
    types::{AttachedPcmStreamRuntime, FileSupplyInput, PreciseExecutionMapping, RendererOutputScope},
};

#[derive(Clone, Default)]
pub(crate) struct FileFeedExecutor(Arc<OnceLock<mpsc::UnboundedSender<Job>>>);

struct Job {
    input: BufferedInput,
    identity: FileSupplyInput,
    binding: RendererOutputScope,
    mapping: PreciseExecutionMapping,
    runtime: Arc<AttachedPcmStreamRuntime>,
    stop: Arc<AtomicBool>,
    started: oneshot::Sender<JoinHandle<()>>,
}

impl FileFeedExecutor {
    pub(crate) async fn spawn(
        &self,
        input: BufferedInput,
        identity: FileSupplyInput,
        binding: RendererOutputScope,
        mapping: PreciseExecutionMapping,
        runtime: Arc<AttachedPcmStreamRuntime>,
        stop: Arc<AtomicBool>,
    ) -> Result<JoinHandle<()>> {
        let requests = self.0.get_or_init(start);
        let (started, handle) = oneshot::channel();
        requests
            .send(Job {
                input,
                identity,
                binding,
                mapping,
                runtime,
                stop,
                started,
            })
            .map_err(|_| anyhow::anyhow!("file output worker stopped"))?;
        handle.await.context("file output worker stopped")
    }
}

fn start() -> mpsc::UnboundedSender<Job> {
    let (requests, mut incoming) = mpsc::unbounded_channel::<Job>();
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let local = tokio::task::LocalSet::new();
        runtime.block_on(local.run_until(async move {
            while let Some(Job {
                input,
                identity,
                binding,
                mapping,
                runtime,
                stop,
                started,
            }) = incoming.recv().await
            {
                let feeder = tokio::task::spawn_local(super::feed(input, identity, binding, mapping, runtime, stop));
                if let Err(feeder) = started.send(feeder) {
                    feeder.abort();
                }
            }
        }));
    });
    requests
}
