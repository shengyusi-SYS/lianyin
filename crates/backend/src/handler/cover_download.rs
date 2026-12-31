use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Weak};

use futures_util::stream::FuturesUnordered;
use futures_util::{StreamExt, future::BoxFuture};
use tokio::sync::{mpsc, oneshot};
use tracing::debug;

use crate::emit_sender::EmitSenderArc;
use crate::endpoint_server::EndpointServer;
use lianyin_share::structs::emit::{CoverDemand, EmitSenderTrait, RemoteCoversDownloadedMsg};
use lianyin_share::structs::{
    invoke::{CoverTemporarilyUnavailable, RemoteSongCoverResult},
    music::MusicId,
};

type SongCoverJob = tokio::sync::OnceCell<Result<RemoteSongCoverResult, String>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DownloadOutcome {
    Published,
    Unavailable,
    Temporary,
}

// Direct browsing consumes an event. A retained reference needs the same
// result before its owner can answer a local or joined queue reader.
enum Batch {
    Browse(Vec<String>),
    Origin(String, oneshot::Sender<DownloadOutcome>),
}

struct CoverDownloadRequest {
    endpoint_server: Arc<EndpointServer>,
    batch: Batch,
    auth_epoch: u64,
}

pub struct CoverDownloadManager {
    pub(crate) auxiliary_slots: Arc<tokio::sync::Semaphore>,
    pub(super) scan_artwork_slot: Arc<tokio::sync::Semaphore>,
    song_covers: tokio::sync::Mutex<HashMap<(MusicId, String), Weak<SongCoverJob>>>,
    endpoints: tokio::sync::Mutex<HashMap<String, mpsc::Sender<CoverDownloadRequest>>>,
    pub(super) auth_epochs: Arc<tokio::sync::Mutex<HashMap<String, u64>>>,
    emit_sender: EmitSenderArc,
}

impl CoverDownloadManager {
    pub fn new(emit_sender: EmitSenderArc) -> Self {
        Self {
            auxiliary_slots: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT)),
            scan_artwork_slot: Arc::new(tokio::sync::Semaphore::new(1)),
            song_covers: Default::default(),
            endpoints: tokio::sync::Mutex::new(HashMap::new()),
            auth_epochs: Arc::new(tokio::sync::Mutex::new(HashMap::new())),
            emit_sender,
        }
    }

    pub(super) async fn song_cover_job(&self, music_id: &MusicId, hash: &str) -> Arc<SongCoverJob> {
        let mut jobs = self.song_covers.lock().await;
        jobs.retain(|_, job| job.strong_count() != 0);
        let job = jobs.entry((music_id.clone(), hash.to_owned())).or_default();
        if let Some(active) = job.upgrade() {
            return active;
        }
        let active = Arc::new(SongCoverJob::new());
        *job = Arc::downgrade(&active);
        active
    }

    pub async fn enqueue(&self, endpoint_server: Arc<EndpointServer>, endpoint_id: &str, hashes: Vec<String>) {
        self.submit(endpoint_server, endpoint_id, Batch::Browse(hashes)).await;
    }

    pub(super) async fn fetch_origin(
        &self,
        endpoint_server: Arc<EndpointServer>,
        endpoint_id: &str,
        hash: String,
    ) -> DownloadOutcome {
        let (tx, rx) = oneshot::channel();
        self.submit(endpoint_server, endpoint_id, Batch::Origin(hash, tx)).await;
        rx.await.unwrap_or(DownloadOutcome::Unavailable)
    }

    async fn submit(&self, endpoint_server: Arc<EndpointServer>, endpoint_id: &str, batch: Batch) {
        let auth_epoch = self.current_auth_epoch(endpoint_id).await;
        let tx = {
            let mut map = self.endpoints.lock().await;
            map.retain(|_, tx| !tx.is_closed());
            map.entry(endpoint_id.to_string())
                .or_insert_with(|| {
                    let (tx, rx) = mpsc::channel(8);
                    tokio::spawn(endpoint_download_worker(
                        endpoint_id.to_string(),
                        rx,
                        self.emit_sender.clone(),
                        self.auth_epochs.clone(),
                    ));
                    tx
                })
                .clone()
        };
        if let Err(error) = tx
            .send(CoverDownloadRequest {
                endpoint_server,
                batch,
                auth_epoch,
            })
            .await
            && let Batch::Browse(settled_hashes) = error.0.batch
        {
            self.emit_sender
                .remote_covers_downloaded(RemoteCoversDownloadedMsg {
                    settled_hashes,
                    ..Default::default()
                })
                .await;
        }
    }

    pub async fn invalidate_endpoint(&self, endpoint_id: &str) -> u64 {
        let epoch = {
            let mut epochs = self.auth_epochs.lock().await;
            let epoch = epochs.entry(endpoint_id.to_string()).or_insert(0);
            *epoch = epoch.saturating_add(1);
            *epoch
        };
        if let Some(sender) = self.endpoints.lock().await.remove(endpoint_id) {
            drop(sender);
        }
        epoch
    }

    pub async fn current_auth_epoch(&self, endpoint_id: &str) -> u64 {
        self.auth_epochs
            .lock()
            .await
            .get(endpoint_id)
            .copied()
            .unwrap_or_default()
    }
}

pub(super) const MAX_CONCURRENT: usize = 4;
const MAX_LOW: usize = 30;

#[derive(Default)]
struct Pending {
    browse: bool,
    origins: Vec<oneshot::Sender<DownloadOutcome>>,
}

#[derive(Default)]
struct Downloads {
    high: VecDeque<String>,
    low: VecDeque<String>,
    pending: HashMap<String, Pending>,
}

impl Downloads {
    fn entry(&mut self, hash: String) -> &mut Pending {
        self.pending.entry(hash.clone()).or_insert_with(|| {
            self.high.push_back(hash);
            Pending::default()
        })
    }

    fn push(&mut self, batch: Batch) {
        self.low.append(&mut self.high);
        match batch {
            Batch::Browse(hashes) => {
                for hash in hashes {
                    self.entry(hash).browse = true;
                }
            }
            Batch::Origin(hash, reply) => self.entry(hash).origins.push(reply),
        }
    }

    fn finish(
        &mut self,
        endpoint_id: &str,
        hash: String,
        outcome: DownloadOutcome,
        receipt: &mut RemoteCoversDownloadedMsg,
    ) {
        let Some(pending) = self.pending.remove(&hash) else {
            return;
        };
        for reply in pending.origins {
            let _ = reply.send(outcome);
        }
        if pending.browse {
            match outcome {
                DownloadOutcome::Published => receipt.cover_hashes.push(hash.clone()),
                DownloadOutcome::Temporary => receipt.retryable.push(CoverDemand::Hash {
                    hash: hash.clone(),
                    endpoint_id: Some(endpoint_id.to_owned()),
                }),
                DownloadOutcome::Unavailable => {}
            }
            receipt.settled_hashes.push(hash);
        }
    }

    fn pop(&mut self) -> Option<String> {
        self.high.pop_front().or_else(|| self.low.pop_front())
    }
}

#[tracing::instrument(skip_all, fields(endpoint_id = %endpoint_id))]
async fn endpoint_download_worker(
    endpoint_id: String,
    mut rx: mpsc::Receiver<CoverDownloadRequest>,
    emit_sender: EmitSenderArc,
    auth_epochs: Arc<tokio::sync::Mutex<HashMap<String, u64>>>,
) {
    let mut downloads = Downloads::default();
    let mut in_flight: FuturesUnordered<BoxFuture<'_, (String, DownloadOutcome)>> = FuturesUnordered::new();
    let mut source = None;
    let mut closing = false;

    loop {
        let mut receipt = RemoteCoversDownloadedMsg::default();
        tokio::select! {
            biased;
            msg = rx.recv(), if !closing => match msg {
                Some(req) => {
                    if req.auth_epoch == current_epoch(&auth_epochs, &endpoint_id).await {
                        source = Some((req.endpoint_server, req.auth_epoch));
                        downloads.push(req.batch);
                        while downloads.low.len() > MAX_LOW {
                            let hash = downloads.low.pop_front().unwrap();
                            downloads.finish(&endpoint_id, hash, DownloadOutcome::Temporary, &mut receipt);
                        }
                    } else if let Batch::Browse(hashes) = req.batch {
                        receipt.settled_hashes = hashes;
                    }
                }
                None => {
                    source = None;
                    closing = true;
                }
            },
            Some((hash, outcome)) = in_flight.next(), if !in_flight.is_empty() => {
                downloads.finish(&endpoint_id, hash, outcome, &mut receipt);
                if let Some((_, epoch)) = source.as_ref()
                    && *epoch != current_epoch(&auth_epochs, &endpoint_id).await
                {
                    source = None;
                }
            }
            else => break,
        }
        if let Some((server, epoch)) = &source {
            while in_flight.len() < MAX_CONCURRENT {
                let Some(hash) = downloads.pop() else { break };
                in_flight.push(Box::pin(download(
                    server.clone(),
                    &endpoint_id,
                    hash,
                    *epoch,
                    &auth_epochs,
                )));
            }
        } else {
            while let Some(hash) = downloads.pop() {
                downloads.finish(&endpoint_id, hash, DownloadOutcome::Unavailable, &mut receipt);
            }
        }
        if in_flight.is_empty() {
            source = None;
        }
        if !receipt.settled_hashes.is_empty() {
            emit_sender.remote_covers_downloaded(receipt).await;
        }
    }
}

async fn download(
    server: Arc<EndpointServer>,
    endpoint_id: &str,
    hash: String,
    observed_epoch: u64,
    auth_epochs: &tokio::sync::Mutex<HashMap<String, u64>>,
) -> (String, DownloadOutcome) {
    let result = server.request_api().get_cover(endpoint_id, hash.clone()).await;
    let epochs = auth_epochs.lock().await;
    let outcome = if epochs.get(endpoint_id).copied().unwrap_or_default() != observed_epoch {
        DownloadOutcome::Unavailable
    } else {
        match result {
            Ok(data) => match lianyin_share::save_cover_to_disk(&hash, &data) {
                Ok(()) => DownloadOutcome::Published,
                Err(error) => {
                    debug!(%error, "cover publication failed");
                    DownloadOutcome::Unavailable
                }
            },
            Err(error) => {
                debug!(%error, "cover download failed");
                if error.is::<CoverTemporarilyUnavailable>() {
                    DownloadOutcome::Temporary
                } else {
                    DownloadOutcome::Unavailable
                }
            }
        }
    };
    (hash, outcome)
}

async fn current_epoch(auth_epochs: &tokio::sync::Mutex<HashMap<String, u64>>, endpoint_id: &str) -> u64 {
    auth_epochs.lock().await.get(endpoint_id).copied().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_download_shares_inflight_result_without_losing_origin_reader() {
        let mut downloads = Downloads::default();
        downloads.push(Batch::Browse(vec!["album".into()]));
        let hash = downloads.pop().unwrap();
        let (tx, mut rx) = oneshot::channel();
        downloads.push(Batch::Origin("album".into(), tx));
        assert!(downloads.pop().is_none());
        let mut receipt = RemoteCoversDownloadedMsg::default();
        downloads.finish("peer", hash, DownloadOutcome::Temporary, &mut receipt);
        assert_eq!(rx.try_recv().unwrap(), DownloadOutcome::Temporary);
        assert_eq!(
            receipt.retryable,
            [CoverDemand::Hash {
                hash: "album".into(),
                endpoint_id: Some("peer".into())
            }]
        );
    }
}
