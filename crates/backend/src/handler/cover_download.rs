use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::sync::mpsc;
use tracing::debug;

use crate::emit_sender::EmitSenderArc;
use crate::endpoint_server::EndpointServer;
use lianyin_share::structs::emit::{EmitSenderTrait, RemoteCoversDownloadedMsg};
use lianyin_share::structs::{invoke::RemoteSongCoverResult, music::MusicId};

type SongCoverJob = tokio::sync::OnceCell<Result<RemoteSongCoverResult, String>>;

struct CoverDownloadRequest {
    endpoint_server: Arc<EndpointServer>,
    hashes: Vec<String>,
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
        let settled = hashes.clone();
        if tx
            .send(CoverDownloadRequest {
                endpoint_server,
                hashes,
                auth_epoch,
            })
            .await
            .is_err()
        {
            self.emit_sender
                .remote_covers_downloaded(RemoteCoversDownloadedMsg {
                    settled_hashes: settled,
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

const MAX_CONCURRENT: usize = 4;
const MAX_LOW: usize = 30;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(10);

type DownloadFuture = Pin<Box<dyn Future<Output = (String, u64, Result<Vec<u8>, anyhow::Error>)> + Send>>;

#[tracing::instrument(skip_all, fields(endpoint_id = %endpoint_id))]
async fn endpoint_download_worker(
    endpoint_id: String,
    mut rx: mpsc::Receiver<CoverDownloadRequest>,
    emit_sender: EmitSenderArc,
    auth_epochs: Arc<tokio::sync::Mutex<HashMap<String, u64>>>,
) {
    let mut high: VecDeque<String> = VecDeque::new();
    let mut low: VecDeque<String> = VecDeque::new();
    let mut in_flight: FuturesUnordered<DownloadFuture> = FuturesUnordered::new();
    let mut endpoint_server: Option<Arc<EndpointServer>> = None;
    let mut all_hashes: HashSet<String> = HashSet::new();
    let mut queued_epoch = 0;

    loop {
        tokio::select! {
            biased;

            msg = rx.recv() => {
                match msg {
                    Some(req) => {
                        if req.auth_epoch != current_epoch(&auth_epochs, &endpoint_id).await {
                            emit_sender.remote_covers_downloaded(RemoteCoversDownloadedMsg { settled_hashes: req.hashes, ..Default::default() }).await;
                            continue;
                        }
                        queued_epoch = req.auth_epoch;
                        low.extend(high.drain(..));
                        for h in req.hashes {
                            if all_hashes.insert(h.clone()) {
                                high.push_back(h);
                            }
                        }
                        while low.len() > MAX_LOW {
                            if let Some(dropped) = low.pop_front() {
                                all_hashes.remove(&dropped);
                                emit_sender.remote_covers_downloaded(RemoteCoversDownloadedMsg { settled_hashes: vec![dropped], ..Default::default() }).await;
                            }
                        }
                        endpoint_server = Some(req.endpoint_server);
                        fill_slots(
                            &mut high, &mut low, &mut in_flight,
                            endpoint_server.as_ref().unwrap(),
                            &endpoint_id,
                            req.auth_epoch,
                            DOWNLOAD_TIMEOUT,
                        );
                    }
                    None => {
                        emit_sender.remote_covers_downloaded(RemoteCoversDownloadedMsg { settled_hashes: high.drain(..).chain(low.drain(..)).collect(), ..Default::default() }).await;
                        while let Some((hash, auth_epoch, result)) = in_flight.next().await {
                            handle_download_result(&endpoint_id, &hash, auth_epoch, result, &emit_sender, &auth_epochs).await;
                        }
                        break;
                    }
                }
            }

            Some((hash, auth_epoch, result)) = in_flight.next(), if !in_flight.is_empty() => {
                all_hashes.remove(&hash);
                handle_download_result(&endpoint_id, &hash, auth_epoch, result, &emit_sender, &auth_epochs).await;
                if let Some(endpoint_server) = endpoint_server.as_ref() {
                    if current_epoch(&auth_epochs, &endpoint_id).await != queued_epoch {
                        let settled_hashes: Vec<_> = high.drain(..).chain(low.drain(..)).collect();
                        for hash in &settled_hashes { all_hashes.remove(hash); }
                        emit_sender.remote_covers_downloaded(RemoteCoversDownloadedMsg { settled_hashes, ..Default::default() }).await;
                        continue;
                    }
                    fill_slots(
                        &mut high,
                        &mut low,
                        &mut in_flight,
                        endpoint_server,
                        &endpoint_id,
                        queued_epoch,
                        DOWNLOAD_TIMEOUT,
                    );
                }
            }
        }
    }

    debug!("cover download worker exited");
}

fn fill_slots(
    high: &mut VecDeque<String>,
    low: &mut VecDeque<String>,
    in_flight: &mut FuturesUnordered<DownloadFuture>,
    endpoint_server: &Arc<EndpointServer>,
    endpoint_id: &str,
    auth_epoch: u64,
    timeout: Duration,
) {
    while in_flight.len() < MAX_CONCURRENT {
        let hash = high.pop_front().or_else(|| low.pop_front());
        let Some(hash) = hash else { break };
        let endpoint_server = endpoint_server.clone();
        let endpoint_id = endpoint_id.to_string();
        in_flight.push(Box::pin(async move {
            let result = tokio::time::timeout(
                timeout,
                endpoint_server.request_api().get_cover(&endpoint_id, hash.clone()),
            )
            .await
            .map_err(|_| anyhow::anyhow!("cover download timeout after 10s"))
            .and_then(|r| r);
            (hash, auth_epoch, result)
        }));
    }
}

async fn handle_download_result(
    endpoint_id: &str,
    hash: &str,
    observed_epoch: u64,
    result: Result<Vec<u8>, anyhow::Error>,
    emit_sender: &EmitSenderArc,
    auth_epochs: &Arc<tokio::sync::Mutex<HashMap<String, u64>>>,
) {
    let succeeded = {
        let epochs = auth_epochs.lock().await;
        if epochs.get(endpoint_id).copied().unwrap_or_default() != observed_epoch {
            false
        } else {
            match result {
                Ok(data) => match lianyin_share::save_cover_to_disk(hash, &data) {
                    Ok(()) => true,
                    Err(error) => {
                        debug!(%error, "cover publication failed");
                        false
                    }
                },
                Err(error) => {
                    debug!(%error, "cover download failed");
                    false
                }
            }
        }
    };
    emit_sender
        .remote_covers_downloaded(RemoteCoversDownloadedMsg {
            cover_hashes: if succeeded { vec![hash.to_owned()] } else { Vec::new() },
            settled_hashes: vec![hash.to_owned()],
            ..Default::default()
        })
        .await;
}

async fn current_epoch(auth_epochs: &Arc<tokio::sync::Mutex<HashMap<String, u64>>>, endpoint_id: &str) -> u64 {
    auth_epochs.lock().await.get(endpoint_id).copied().unwrap_or_default()
}
