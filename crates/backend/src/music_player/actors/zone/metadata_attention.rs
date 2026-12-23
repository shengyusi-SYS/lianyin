//! Exact source attention owned by the Zone's existing observation lifetime.
//! Hints ask the catalog owner to refresh; they never change playback state.
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Weak},
    time::Duration,
};

use futures_util::{
    StreamExt,
    stream::{BoxStream, select_all},
};
use lianyin_share::{
    EndpointId,
    structs::{
        music::MusicId,
        sharing::{MusicOrigin, RemoteSource},
        zone_control::ZoneTarget,
    },
};
use tokio_util::task::AbortOnDropHandle;

use super::ZoneState;
use crate::endpoint_server::EndpointServer;

#[derive(Default)]
pub(super) struct MetadataAttention {
    requested: BTreeSet<MusicId>,
    revision: u64,
    requested_sources: BTreeMap<EndpointId, BTreeSet<MusicId>>,
    endpoint: Weak<EndpointServer>,
    sources: BTreeMap<EndpointId, SourceAttention>,
}

struct SourceAttention {
    ids: Vec<MusicId>,
    task: AbortOnDropHandle<()>,
}

impl MetadataAttention {
    pub(super) fn reconcile(
        &mut self,
        state: &ZoneState,
        requested: BTreeSet<MusicId>,
        direct_sources: Vec<RemoteSource>,
    ) {
        let Some(endpoint) = state
            .endpoint_server
            .as_ref()
            .filter(|endpoint| endpoint.zone_observation_handler_ready())
        else {
            self.sources.clear();
            self.endpoint = Weak::new();
            return;
        };
        let same_endpoint = self
            .endpoint
            .upgrade()
            .is_some_and(|previous| Arc::ptr_eq(&previous, endpoint));
        let db = crate::db::AppDb::get();
        let revision = db.metadata_publication_revision();
        let mut sources = BTreeMap::<EndpointId, BTreeSet<MusicId>>::new();
        for source in direct_sources {
            if let Ok(id) = source.endpoint_id.parse::<EndpointId>()
                && id != endpoint.endpoint.id()
            {
                sources.entry(id).or_default().insert(source.remote_id);
            }
        }
        if same_endpoint
            && requested == self.requested
            && sources == self.requested_sources
            && self.revision == revision
            && self.sources.values().all(|source| !source.task.is_finished())
        {
            return;
        }
        let requested_sources = sources.clone();
        let musics = match if requested.is_empty() {
            Ok(Vec::new())
        } else {
            db.get_list_music(requested.iter().cloned().collect())
        } {
            Ok(musics) => musics,
            Err(error) => {
                tracing::debug!(%error, "Zone metadata attention cannot resolve current entries");
                return;
            }
        };
        for music in musics {
            // Preserve the existing origin ordering used by remote scraping.
            // A local metadata ID is never forwarded as a remote source ID.
            if let MusicOrigin::Remote { endpoints } = music.private.origin
                && let Some(source) = endpoints.first()
                && let Ok(id) = source.endpoint_id.parse::<EndpointId>()
                && id != endpoint.endpoint.id()
            {
                sources.entry(id).or_default().insert(source.remote_id.clone());
            }
        }
        if !same_endpoint {
            self.sources.clear();
        }
        self.sources
            .retain(|source, run| sources.get(source).is_some_and(|ids| ids.iter().eq(run.ids.iter())));
        let target = ZoneTarget {
            host_endpoint_id: endpoint.endpoint.id(),
            zone_id: state.zone_id.clone(),
        };
        for (source, ids) in sources {
            if self.sources.get(&source).is_some_and(|run| !run.task.is_finished()) {
                continue;
            }
            let ids: Vec<_> = ids.into_iter().collect();
            let task = AbortOnDropHandle::new(tokio::spawn(observe_source(
                endpoint.clone(),
                target.clone(),
                state.myself.clone(),
                source,
                ids.clone(),
            )));
            self.sources.insert(source, SourceAttention { ids, task });
        }
        self.requested_sources = requested_sources;
        self.requested = requested;
        self.revision = revision;
        self.endpoint = Arc::downgrade(endpoint);
    }
}

async fn observe_source(
    endpoint: Arc<EndpointServer>,
    target: ZoneTarget,
    owner: ractor::ActorRef<crate::music_player::types::ZoneMessage>,
    source: EndpointId,
    ids: Vec<MusicId>,
) {
    let mut changes = endpoint.transport.subscribe();
    loop {
        let result = async {
            let mut streams: Vec<BoxStream<'static, anyhow::Result<()>>> = Vec::new();
            for chunk in ids.chunks(256) {
                let stream = endpoint
                    .request_api()
                    .zone_music_metadata_events(source, chunk.to_vec())
                    .await?;
                // select_all normally hides one stream ending. Treat that as
                // a reconnect so a closed chunk cannot silently lose attention.
                streams.push(
                    stream
                        .chain(futures_util::stream::once(async {
                            Err(anyhow::anyhow!("metadata source stream closed"))
                        }))
                        .boxed(),
                );
            }
            let mut hints = select_all(streams);
            // Each registered source stream starts with a refresh hint. Thus
            // entry/reconnect reads cannot miss an update during registration.
            loop {
                tokio::select! {
                    hint = hints.next() => {
                        let Some(hint) = hint else { break };
                        hint?;
                        let _ = owner.cast(crate::music_player::types::ZoneMessage::SourceLyricsInvalidated { source });
                        if let Err(error) = endpoint.refresh_zone_catalog_metadata(target.clone(), source, ids.clone()).await {
                            // Catalog failure/Stop belongs to its existing UI
                            // and retry action, not transport reconnection.
                            tracing::debug!(%source, zone_id = %target.zone_id, %error, "Zone metadata adoption did not complete");
                        }
                    },
                    event = changes.recv() => match event {
                        Ok(snapshot) if snapshot.peer_id != source => {},
                        Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            anyhow::ensure!(endpoint.is_peer_connected(source), "metadata source disconnected");
                        },
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return anyhow::Ok(()),
                    },
                }
            }
            anyhow::Ok(())
        }
        .await;
        if let Err(error) = result {
            tracing::debug!(%source, zone_id = %target.zone_id, %error, "Zone metadata source observation ended");
        }
        // Same cancellable reconnect cadence as the existing Zone state stream.
        // Dropping the owner aborts this task and drops its HTTP response streams.
        let delay = tokio::time::sleep(Duration::from_secs(1));
        tokio::pin!(delay);
        loop {
            tokio::select! {
                _ = &mut delay => break,
                event = changes.recv() => match event {
                    Ok(snapshot) if snapshot.peer_id == source => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    _ => {},
                }
            }
        }
    }
}

impl super::Zone {
    pub(super) fn current_lyrics_uses_source(state: &ZoneState, source: EndpointId) -> bool {
        let Some(id) = state
            .current_index
            .and_then(|index| Self::active_music_id_at(state, index))
        else {
            return false;
        };
        crate::db::AppDb::get()
            .get_list_music(vec![id])
            .ok()
            .and_then(|musics| musics.into_iter().next())
            .is_some_and(|music| match music.private.origin {
                MusicOrigin::Remote { endpoints } => endpoints
                    .iter()
                    .any(|candidate| candidate.endpoint_id == source.to_string()),
                _ => false,
            })
    }
}
