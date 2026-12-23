#[cfg(test)]
use crate::handler::remote_music::unique_music_ids_preserving_order;
use std::{
    collections::{HashMap, HashSet},
    future::Future,
};

use anyhow::Result;
use sha2::{Digest, Sha256};
use tracing::{debug, info, warn};

use crate::favorite_sync::{
    persist::persist_then_emit_favorited_content_update,
    snapshot::{parse_remote_snapshot_track_ids, track_resolution_summary},
};
use crate::handler::Handler;
use crate::handler::sharing::peer_display_name;
use lianyin_share::structs::{
    catalog_metadata::CatalogUpdateTarget,
    emit::{EmitSenderTrait, FavoriteContentUpdateKind, FavoritedContentUpdatedMsg},
    invoke::*,
    library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    music::MusicId,
    music_list::{ListKind, MusicList, MusicListId, SortField, SortOrder, SourceType},
    musiclist_display::MusicListDisplayMeta,
    permission::Permissions,
    request::{
        RemoteMusicSnapshot, SharedMusicSummary, SharedMusiclistSnapshotRequest, SharedMusiclistSnapshotResponse,
    },
    sharing::{
        ContentSource, ContentSyncState, FavoritedSyncMetaDto, SharedContentMode, SharedContentType, SubscriptionState,
        SyncErrorKind, TrackResolutionSummary,
    },
};

use crate::db::RemoteMusicLocalizationInput;
use crate::handler::remote_music::{
    bind_summaries as bind_remote_music_localization_inputs,
    map_available_summaries as map_available_remote_musics_by_requested_ids,
    map_complete_summaries as map_remote_musics_by_requested_ids,
};

#[async_trait::async_trait]
trait RemoteMusicSummaryFetcher {
    async fn get_musics_by_ids(&self, endpoint_id: &str, music_ids: Vec<MusicId>) -> Result<Vec<SharedMusicSummary>>;
}

#[async_trait::async_trait]
impl RemoteMusicSummaryFetcher for std::sync::Arc<crate::endpoint_server::EndpointServer> {
    async fn get_musics_by_ids(&self, endpoint_id: &str, music_ids: Vec<MusicId>) -> Result<Vec<SharedMusicSummary>> {
        self.request_api()
            .get_musics_by_ids(endpoint_id, music_ids)
            .await
            .map_err(Into::into)
    }
}

#[derive(Debug)]
pub(crate) struct DedupOutcome {
    pub(crate) local_music_ids: Vec<MusicId>,
    pub(crate) sync_error: Option<SyncErrorKind>,
}

#[derive(Debug)]
struct RemoteMusicLocalizationPreparation {
    requested_music_ids: Vec<MusicId>,
    local_slots: Vec<Option<MusicId>>,
    inputs: Vec<RemoteMusicLocalizationInput>,
    sync_error: Option<SyncErrorKind>,
}

impl RemoteMusicLocalizationPreparation {
    fn empty() -> Self {
        Self {
            requested_music_ids: Vec::new(),
            local_slots: Vec::new(),
            inputs: Vec::new(),
            sync_error: None,
        }
    }

    fn resolved_count(&self) -> usize {
        let input_requested_ids = self
            .inputs
            .iter()
            .map(|input| input.requested_music_id.as_str())
            .collect::<HashSet<_>>();
        self.requested_music_ids
            .iter()
            .zip(&self.local_slots)
            .filter(|(requested_id, local_id)| {
                local_id.is_some() || input_requested_ids.contains(requested_id.as_str())
            })
            .count()
    }

    fn is_complete(&self) -> bool {
        self.sync_error.is_none() && self.resolved_count() == self.requested_music_ids.len()
    }
}

impl DedupOutcome {
    #[cfg(test)]
    fn complete(local_music_ids: Vec<MusicId>) -> Self {
        Self {
            local_music_ids,
            sync_error: None,
        }
    }
}

fn map_single_remote_music_response(
    remote_id: &MusicId,
    musics: &[SharedMusicSummary],
) -> Result<Option<SharedMusicSummary>> {
    if musics.is_empty() {
        return Ok(None);
    }

    let mut mapped = map_remote_musics_by_requested_ids(std::slice::from_ref(remote_id), musics)?;
    Ok(mapped.remove(remote_id))
}

fn merge_favorite_music_id_slots(
    remote_music_ids: &[MusicId],
    local_slots: Vec<Option<MusicId>>,
    resolved_missing: &HashMap<MusicId, MusicId>,
) -> Vec<MusicId> {
    remote_music_ids
        .iter()
        .zip(local_slots)
        .filter_map(|(remote_id, local_slot)| local_slot.or_else(|| resolved_missing.get(remote_id).cloned()))
        .collect()
}

fn remote_musiclist_snapshot_local_id(endpoint_id: &str, musiclist_id: &str) -> MusicListId {
    let mut hasher = Sha256::new();
    hasher.update(b"lianyin.remote_musiclist_snapshot.v1\0");
    hasher.update(endpoint_id.as_bytes());
    hasher.update(b"\0");
    hasher.update(musiclist_id.as_bytes());
    format!("{:x}", hasher.finalize())
}

fn require_complete_musiclist_localization(expected_count: usize, outcome: DedupOutcome) -> Result<Vec<MusicId>> {
    if outcome.sync_error.is_some() || outcome.local_music_ids.len() != expected_count {
        anyhow::bail!(
            "musiclist localization incomplete: expected {}, resolved {}",
            expected_count,
            outcome.local_music_ids.len()
        );
    }
    Ok(outcome.local_music_ids)
}

fn persist_complete_musiclist(
    db: &crate::db::AppDb,
    list: &MusicList,
    tracks: &[RemoteMusicSnapshot],
    outcome: DedupOutcome,
) -> Result<()> {
    let ids = require_complete_musiclist_localization(tracks.len(), outcome)?;
    db.store_snapshot(
        list,
        &ids.into_iter()
            .zip(tracks.iter().map(|t| t.origin.clone()))
            .collect::<Vec<_>>(),
    )
}

fn remote_musiclist_snapshot_display_name(db: &crate::db::AppDb, endpoint_id: &str) -> Result<String> {
    let peers = db.get_peers()?;
    Ok(peer_display_name(
        peers.iter().find(|peer| peer.public_key.to_string() == endpoint_id),
        endpoint_id,
    ))
}

fn build_remote_musiclist_snapshot_record(
    local_musiclist_id: MusicListId,
    endpoint_id: &str,
    remote_musiclist_id: &str,
    display_name: String,
    snapshot: SharedMusiclistSnapshotResponse,
    music_count: usize,
) -> MusicList {
    let resolved_cover_hash = snapshot.resolved_cover_hash.filter(|cover| !cover.is_empty());
    let mut local_musiclist: MusicList = snapshot.musiclist.music_list.into();
    if local_musiclist.cover.is_empty()
        && let Some(resolved_cover_hash) = resolved_cover_hash
    {
        local_musiclist.cover = resolved_cover_hash;
    }
    local_musiclist.id = local_musiclist_id;
    local_musiclist.kind = ListKind::Collection;
    local_musiclist.source_type = SourceType::RemoteMusiclistSnapshot;
    local_musiclist.source_filter = Some(serde_json::json!({
        "endpoint_id": endpoint_id,
        "musiclist_id": remote_musiclist_id,
        "origin_display_name": display_name,
        "revision_id": snapshot.revision_id,
    }));
    local_musiclist.sort_by = SortField::SortOrder;
    local_musiclist.sort_order = SortOrder::Asc;
    local_musiclist.shared = false;
    local_musiclist.source_mode = None;
    local_musiclist.source_data = None;
    local_musiclist.music_count = music_count as i64;
    local_musiclist.is_visible = false;
    local_musiclist
}

fn build_local_shared_musiclist(new_id: String, remote_ml: &MusicList, source: Option<ContentSource>) -> MusicList {
    let source_mode = source.as_ref().map(|source| match source.mode {
        SharedContentMode::Cloned => "Cloned".to_string(),
        SharedContentMode::Favorited => "Favorited".to_string(),
    });

    MusicList {
        id: new_id,
        kind: ListKind::Collection,
        name: remote_ml.name.clone(),
        description: remote_ml.description.clone(),
        cover: remote_ml.cover.clone(),
        creator: remote_ml.creator.clone(),
        source_type: SourceType::Explicit,
        shared: false,
        source_mode,
        source_data: source,
        music_count: remote_ml.music_count,
        ..Default::default()
    }
}

fn build_independent_local_musiclist(new_id: String, source_ml: &MusicList) -> MusicList {
    build_local_shared_musiclist(new_id, source_ml, None)
}

fn select_initial_favorite_error(
    subscribe_error: Option<SyncErrorKind>,
    track_error: Option<SyncErrorKind>,
) -> Option<SyncErrorKind> {
    subscribe_error.or(track_error)
}

fn initial_track_sync_error(track_resolution: &TrackResolutionSummary) -> Option<SyncErrorKind> {
    (track_resolution.unavailable_count > 0).then_some(SyncErrorKind::TransportFailed { retryable: true })
}

fn initial_retry_marker_after(now: chrono::DateTime<chrono::Utc>) -> chrono::DateTime<chrono::Utc> {
    // This is only a future marker for the sync-state field, not a product backoff policy.
    now + chrono::Duration::nanoseconds(1)
}

fn initial_retry_after(
    error: &Option<SyncErrorKind>,
    now: chrono::DateTime<chrono::Utc>,
) -> Option<chrono::DateTime<chrono::Utc>> {
    error.as_ref().map(|_| initial_retry_marker_after(now))
}

fn build_initial_favorited_musiclist_source(
    origin_endpoint_id: String,
    origin_id: String,
    origin_display_name: String,
    snapshot: &SharedMusiclistSnapshotResponse,
    subscribe_result: Result<(), SyncErrorKind>,
    track_resolution: TrackResolutionSummary,
    track_sync_error: Option<SyncErrorKind>,
    now: chrono::DateTime<chrono::Utc>,
) -> ContentSource {
    let (subscription_state, subscribe_error) = match subscribe_result {
        Ok(()) => (SubscriptionState::Subscribed, None),
        Err(error) => (SubscriptionState::PendingSubscribe, Some(error)),
    };
    let is_track_resolution_complete = track_sync_error.is_none();
    let last_sync_error = select_initial_favorite_error(subscribe_error, track_sync_error);

    ContentSource {
        auto_update: true,
        origin_endpoint_id,
        origin_id,
        origin_display_name,
        mode: SharedContentMode::Favorited,
        resolved_cover_hash_snapshot: snapshot.resolved_cover_hash.clone(),
        last_synced: None,
        updated_at: now,
        subscription_state,
        content_sync_state: if is_track_resolution_complete {
            ContentSyncState::Dirty
        } else {
            ContentSyncState::SyncFailed
        },
        availability_state: Default::default(),
        source_state: Default::default(),
        access_state: Default::default(),
        last_seen_revision_id: Some(snapshot.revision_id.clone()),
        last_sync_error: last_sync_error.clone(),
        last_sync_attempt_at: Some(now),
        last_successful_sync_at: None,
        next_auto_sync_after: initial_retry_after(&last_sync_error, now),
        last_track_resolution: Some(track_resolution),
    }
}

async fn persist_initial_favorited_musiclist_from_snapshot(
    db: &crate::db::AppDb,
    emit_sender: &crate::emit_sender::EmitSenderArc,
    origin_endpoint_id: String,
    origin_id: String,
    origin_display_name: String,
    snapshot: SharedMusiclistSnapshotResponse,
    subscribe_result: Result<(), SyncErrorKind>,
    dedup_outcome: DedupOutcome,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<MusicListId> {
    let remote_ml: MusicList = snapshot.musiclist.music_list.clone().into();
    let track_resolution = track_resolution_summary(snapshot.tracks.len(), dedup_outcome.local_music_ids.len());
    let track_sync_error = dedup_outcome
        .sync_error
        .clone()
        .or_else(|| initial_track_sync_error(&track_resolution));
    let new_id = uuid::Uuid::now_v7().to_string();
    let source = build_initial_favorited_musiclist_source(
        origin_endpoint_id.clone(),
        origin_id.clone(),
        origin_display_name,
        &snapshot,
        subscribe_result,
        track_resolution.clone(),
        track_sync_error,
        now,
    );
    let mut local_ml = build_local_shared_musiclist(new_id.clone(), &remote_ml, Some(source.clone()));
    local_ml.music_count = dedup_outcome.local_music_ids.len() as i64;
    let persisted_source = persist_then_emit_favorited_content_update(
        |(musiclist, music_ids): (MusicList, Vec<MusicId>)| {
            // Old snapshots do not identify positions. A partial initial
            // localization cannot be zipped to unrelated occurrences.
            if music_ids.len() == snapshot.tracks.len() {
                db.store_snapshot(
                    &musiclist,
                    &music_ids
                        .into_iter()
                        .zip(snapshot.tracks.iter().map(|t| t.origin.clone()))
                        .collect::<Vec<_>>(),
                )?;
            } else {
                db.create_music_list_tx(&musiclist, &music_ids)?;
            }
            db.get_music_list(&musiclist.id)?
                .and_then(|persisted| persisted.source_data)
                .filter(|persisted_source| persisted_source.mode == SharedContentMode::Favorited)
                .ok_or_else(|| anyhow::anyhow!("created favorite musiclist missing persisted source_data"))
        },
        emit_sender,
        (local_ml.clone(), dedup_outcome.local_music_ids),
        |persisted_source| {
            build_favorited_musiclist_created_msg(
                &local_ml,
                snapshot.musiclist.resolved_cover_hash.clone(),
                persisted_source,
            )
        },
    )
    .await?;

    info!(
        new_id = %new_id,
        endpoint_id = %origin_endpoint_id,
        origin_id = %origin_id,
        revision_id = %snapshot.revision_id,
        total_count = track_resolution.total_count,
        resolved_count = track_resolution.resolved_count,
        unavailable_count = track_resolution.unavailable_count,
        retryable_error = matches!(
            persisted_source.last_sync_error,
            Some(SyncErrorKind::TransportFailed { retryable: true })
        ),
        "musiclist favorited"
    );
    Ok(new_id)
}

fn build_favorited_musiclist_created_msg(
    local_musiclist: &MusicList,
    resolved_cover_hash: String,
    persisted_source: &ContentSource,
) -> FavoritedContentUpdatedMsg {
    let mut emitted_musiclist = local_musiclist.clone();
    emitted_musiclist.source_data = Some(persisted_source.clone());
    FavoritedContentUpdatedMsg {
        update_kind: FavoriteContentUpdateKind::Created,
        content_type: SharedContentType::Musiclist,
        local_musiclist_id: Some(emitted_musiclist.id.clone()),
        origin_endpoint_id: persisted_source.origin_endpoint_id.clone(),
        origin_id: persisted_source.origin_id.clone(),
        favorite: Some(MusicListDisplayMeta {
            music_list: emitted_musiclist,
            resolved_cover_hash,
        }),
        sync_meta: FavoritedSyncMetaDto::from_source(persisted_source),
        track_resolution: persisted_source.last_track_resolution.clone(),
    }
}

#[cfg(test)]
fn build_initial_favorited_musiclist_source_for_test(
    snapshot: &SharedMusiclistSnapshotResponse,
    subscribe_result: Result<(), SyncErrorKind>,
    track_resolution: TrackResolutionSummary,
    now: chrono::DateTime<chrono::Utc>,
) -> ContentSource {
    let track_sync_error = initial_track_sync_error(&track_resolution);
    build_initial_favorited_musiclist_source(
        "endpoint-a".to_string(),
        snapshot.musiclist.music_list.id.clone(),
        "Remote Host".to_string(),
        snapshot,
        subscribe_result,
        track_resolution,
        track_sync_error,
        now,
    )
}

#[cfg(test)]
fn select_initial_favorite_error_for_test(
    subscribe_error: Option<SyncErrorKind>,
    track_error: Option<SyncErrorKind>,
) -> Option<SyncErrorKind> {
    select_initial_favorite_error(subscribe_error, track_error)
}

#[cfg(test)]
async fn favorite_remote_musiclist_after_snapshot_for_test(
    db: &crate::db::AppDb,
    emit_sender: crate::emit_sender::EmitSenderArc,
    snapshot_result: Result<SharedMusiclistSnapshotResponse>,
    subscribe_result: Result<(), SyncErrorKind>,
    dedup_outcome: DedupOutcome,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<MusicListId> {
    let snapshot = snapshot_result?;
    let origin_id = snapshot.musiclist.music_list.id.clone();
    persist_initial_favorited_musiclist_from_snapshot(
        db,
        &emit_sender,
        "endpoint-a".to_string(),
        origin_id,
        "Remote Host".to_string(),
        snapshot,
        subscribe_result,
        dedup_outcome,
        now,
    )
    .await
}

impl Handler {
    async fn fetch_remote_library_by_id(&self, endpoint_id: &str, library_id: &str) -> Result<Library> {
        let remote_libraries = self
            .get_remote_library(GetRemoteLibraryInvoke {
                endpoint_id: Some(endpoint_id.to_string()),
                ids: Some(vec![library_id.to_string()]),
                parent_filter: ParentFilter::Any,
            })
            .await?;

        let mut saw_successful_endpoint = false;
        for (returned_endpoint_id, libraries) in remote_libraries {
            if returned_endpoint_id != endpoint_id {
                continue;
            }
            saw_successful_endpoint = true;
            if let Some(library) = libraries.into_iter().find(|library| library.meta.id == library_id) {
                return Ok(library);
            }
        }

        if saw_successful_endpoint {
            anyhow::bail!("remote library not found: {}", library_id);
        }
        anyhow::bail!("remote library request failed");
    }

    /// Both public library actions persist and enter the same admission owner.
    fn create_catalog_library_from_meta(
        &self,
        remote_lib: Library,
        source: ContentSource,
    ) -> Result<CatalogLibraryCreated> {
        let new_id = uuid::Uuid::now_v7().to_string();
        let local_library = Library {
            meta: LibraryMeta {
                id: new_id.clone(),
                path: format!("remote://{}/{}", source.origin_endpoint_id, remote_lib.meta.name),
                name: remote_lib.meta.name,
                cover_hash: remote_lib.meta.cover_hash,
            },
            stats: LibraryStats::default(),
            parent_id: None,
            private: LibraryPrivate {
                scan_policy: Default::default(),
                external: None,
                enabled: false,
                is_scanning: false,
                scrape_ready: true,
                last_scanned: None,
                shared: false,
                source: Some(source),
                is_default: false,
            },
        };
        if local_library
            .private
            .source
            .as_ref()
            .is_some_and(|source| source.mode == SharedContentMode::Favorited)
        {
            let (saved, created) = self.db.create_or_get_subscribed_library(&local_library)?;
            if !created {
                return self.existing_catalog_library(saved.meta.id);
            }
        } else {
            self.db.update_library(new_id.clone(), |_| Ok(local_library.clone()))?;
        }
        // Saving the subscription is independent of whether its first update
        // starts or whether the initiating browser control still exists.
        if let Err(error) = self
            .emit_sender
            .try_emit(lianyin_share::structs::emit::Emt::CatalogScopeChanged(
                lianyin_share::structs::emit::CatalogScopeChangedMsg {
                    library_id: Some(new_id.clone()),
                    ..Default::default()
                },
            ))
        {
            tracing::debug!(%error, "created catalog scope notification unavailable");
        }
        let initial_update = match self.begin_initial_catalog_library_update(&new_id) {
            Ok(view) => CatalogInitialUpdate::Started(view),
            Err(error) => {
                warn!(error = %error, "catalog library created but initial update could not start");
                CatalogInitialUpdate::StartFailed
            }
        };
        Ok(CatalogLibraryCreated {
            library_id: new_id,
            initial_update,
        })
    }

    fn existing_catalog_library(&self, library_id: String) -> Result<CatalogLibraryCreated> {
        let initial_update = self
            .favorite_sync_runtime
            .latest_catalog_view(&CatalogUpdateTarget::Library(library_id.clone()))?
            .map(CatalogInitialUpdate::Started)
            .unwrap_or(CatalogInitialUpdate::Existing);
        Ok(CatalogLibraryCreated {
            library_id,
            initial_update,
        })
    }

    async fn clone_remote_library_from_meta(
        &self,
        params: CloneRemoteLibraryInvoke,
        display_name: String,
        remote_lib: Library,
    ) -> Result<CatalogLibraryCreated> {
        self.create_catalog_library_from_meta(
            remote_lib,
            ContentSource {
                origin_endpoint_id: params.endpoint_id,
                origin_id: params.library_id,
                origin_display_name: display_name,
                mode: SharedContentMode::Cloned,
                content_sync_state: ContentSyncState::Dirty,
                updated_at: chrono::Utc::now(),
                ..Default::default()
            },
        )
    }

    async fn favorite_remote_library_from_meta(
        &self,
        params: FavoriteRemoteLibraryInvoke,
        display_name: String,
        remote_lib: Library,
        subscribe_result: Result<()>,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<CatalogLibraryCreated> {
        let (subscription_state, last_sync_error) = match subscribe_result {
            Ok(()) => (SubscriptionState::Subscribed, None),
            Err(error) => {
                warn!(endpoint_id = %params.endpoint_id, library_id = %params.library_id, error = %error,
                    "subscribe_content failed after library metadata fetch; keeping local favorite as pending");
                (
                    SubscriptionState::PendingSubscribe,
                    Some(SyncErrorKind::SubscribeFailed),
                )
            }
        };
        self.create_catalog_library_from_meta(
            remote_lib,
            ContentSource {
                origin_endpoint_id: params.endpoint_id,
                origin_id: params.library_id,
                origin_display_name: display_name,
                mode: SharedContentMode::Favorited,
                updated_at: now,
                subscription_state,
                content_sync_state: ContentSyncState::Dirty,
                last_sync_error,
                last_sync_attempt_at: Some(now),
                ..Default::default()
            },
        )
    }

    #[tracing::instrument(skip_all, fields(endpoint_id = %params.endpoint_id, musiclist_id = %params.musiclist_id))]
    pub async fn clone_remote_musiclist(&self, params: CloneRemoteMusiclistInvoke) -> Result<MusicListId> {
        self.check_permission(
            &params.endpoint_id,
            Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL,
        )?;
        let resp = self
            .endpoint_or_err()?
            .request_api()
            .get_shared_musiclist_snapshot_manual(
                &params.endpoint_id,
                SharedMusiclistSnapshotRequest {
                    musiclist_id: params.musiclist_id.clone(),
                    expected_revision_id: None,
                },
            )
            .await?;
        let remote_ml: MusicList = resp.musiclist.music_list.into();
        let remote_music_ids = parse_remote_snapshot_track_ids(&resp.tracks).remote_music_ids;
        anyhow::ensure!(
            remote_music_ids.len() == resp.tracks.len(),
            "invalid musiclist snapshot"
        );

        let new_id = uuid::Uuid::now_v7().to_string();

        let localized = self
            .localize_complete_music_ids(&params.endpoint_id, &remote_music_ids)
            .await?;

        let local_ml = build_independent_local_musiclist(new_id.clone(), &remote_ml);

        persist_complete_musiclist(&self.db, &local_ml, &resp.tracks, localized)?;

        info!(new_id = %new_id, "musiclist cloned");
        Ok(new_id)
    }

    #[tracing::instrument(skip_all, fields(endpoint_id = %params.endpoint_id, musiclist_id = %params.musiclist_id))]
    pub async fn materialize_remote_musiclist_snapshot(
        &self,
        params: MaterializeRemoteMusiclistSnapshotInvoke,
    ) -> Result<MaterializeRemoteMusiclistSnapshotReturn> {
        self.check_permission(
            &params.endpoint_id,
            Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL,
        )?;
        let display_name = remote_musiclist_snapshot_display_name(&self.db, &params.endpoint_id)?;
        let mut snapshot = self
            .endpoint_or_err()?
            .request_api()
            .get_shared_musiclist_snapshot_manual(
                &params.endpoint_id,
                SharedMusiclistSnapshotRequest {
                    musiclist_id: params.musiclist_id.clone(),
                    expected_revision_id: None,
                },
            )
            .await
            .map_err(|error| {
                use crate::endpoint_client::SharedReadRequestError;
                let unavailable = error.downcast_ref::<SharedReadRequestError>().is_some_and(|error| {
                    error.access_denied() || error.status_code() == Some(http::StatusCode::NOT_FOUND)
                });
                if unavailable {
                    RemoteMusiclistUnavailable.into()
                } else {
                    error
                }
            })?;
        let parsed_tracks = parse_remote_snapshot_track_ids(&snapshot.tracks);
        let expected_count = snapshot.tracks.len();
        if parsed_tracks.invalid_count != 0 {
            anyhow::bail!(
                "remote musiclist snapshot contains {} invalid track ids",
                parsed_tracks.invalid_count
            );
        }
        let localized = self
            .localize_complete_music_ids(&params.endpoint_id, &parsed_tracks.remote_music_ids)
            .await?;

        let local_musiclist_id = remote_musiclist_snapshot_local_id(&params.endpoint_id, &params.musiclist_id);
        let tracks = std::mem::take(&mut snapshot.tracks);
        let local_musiclist = build_remote_musiclist_snapshot_record(
            local_musiclist_id.clone(),
            &params.endpoint_id,
            &params.musiclist_id,
            display_name,
            snapshot,
            expected_count,
        );
        persist_complete_musiclist(&self.db, &local_musiclist, &tracks, localized)?;

        info!(
            local_musiclist_id = %local_musiclist_id,
            music_count = expected_count,
            "materialized remote musiclist snapshot"
        );
        Ok(MaterializeRemoteMusiclistSnapshotReturn { local_musiclist_id })
    }

    #[tracing::instrument(skip_all, fields(endpoint_id = %params.endpoint_id, library_id = %params.library_id))]
    pub async fn clone_remote_library(&self, params: CloneRemoteLibraryInvoke) -> Result<CatalogLibraryCreated> {
        self.check_permission(&params.endpoint_id, Permissions::LIB_READ_META)?;
        let peers = self.db.get_peers().unwrap_or_default();
        let display_name = peer_display_name(
            peers
                .iter()
                .find(|peer| peer.public_key.to_string() == params.endpoint_id),
            &params.endpoint_id,
        );

        let remote_lib = self
            .fetch_remote_library_by_id(&params.endpoint_id, &params.library_id)
            .await?;

        self.clone_remote_library_from_meta(params, display_name, remote_lib)
            .await
    }

    #[tracing::instrument(skip_all, fields(musiclist_id = %params.musiclist_id))]
    pub async fn clone_from_favorite(&self, params: CloneFromFavoriteInvoke) -> Result<MusicListId> {
        let source_ml = self
            .db
            .get_music_list(&params.musiclist_id)?
            .ok_or_else(|| anyhow::anyhow!("musiclist not found: {}", params.musiclist_id))?;

        let new_id = uuid::Uuid::now_v7().to_string();

        // Copy music_ids from source list's junction table
        let music_ids = self.db.get_list_music_ids(&params.musiclist_id)?;

        let local_ml = build_independent_local_musiclist(new_id.clone(), &source_ml);

        self.db.create_music_list(&local_ml)?;
        self.db.list_music_replace_all(&new_id, &music_ids)?;

        info!(new_id = %new_id, "cloned from favorite");
        Ok(new_id)
    }

    async fn favorite_remote_musiclist_with_snapshot_future<Fut>(
        &self,
        endpoint_id: String,
        musiclist_id: String,
        display_name: String,
        snapshot_future: Fut,
    ) -> Result<CatalogMusiclistCreated>
    where
        Fut: Future<Output = Result<SharedMusiclistSnapshotResponse>>,
    {
        let snapshot = snapshot_future.await?;
        let parsed_tracks = parse_remote_snapshot_track_ids(&snapshot.tracks);
        let remote_music_ids = parsed_tracks.remote_music_ids;
        let remote_refs = remote_music_ids.iter().map(|id| id.as_str()).collect::<Vec<_>>();
        let existing = self.db.get_local_ids_by_remote_ids(&endpoint_id, &remote_refs)?;
        let local_music_ids = if snapshot.tracks.iter().any(|t| t.origin.is_some()) {
            Vec::new()
        } else {
            remote_music_ids
                .iter()
                .filter_map(|id| existing.get(id.as_str()).cloned())
                .collect()
        };
        let dedup_outcome = DedupOutcome {
            sync_error: (local_music_ids.len() != snapshot.tracks.len()).then_some(SyncErrorKind::SnapshotFailed),
            local_music_ids,
        };
        let initial_snapshot = snapshot.clone();

        let now = chrono::Utc::now();
        let subscribe_result = if let Some(endpoint_server) = self.endpoint() {
            endpoint_server
                .request_api()
                .subscribe_content(&endpoint_id, SharedContentType::Musiclist, &musiclist_id)
                .await
        } else {
            Err(anyhow::anyhow!("network unavailable before subscribe_content"))
        };
        let subscribe_result = match subscribe_result {
            Ok(()) => Ok(()),
            Err(error) => {
                warn!(
                    endpoint_id = %endpoint_id,
                    musiclist_id = %musiclist_id,
                    error = %error,
                    "subscribe_content failed after snapshot; keeping local favorite as pending"
                );
                Err(SyncErrorKind::SubscribeFailed)
            }
        };
        let id = persist_initial_favorited_musiclist_from_snapshot(
            &self.db,
            &self.emit_sender,
            endpoint_id,
            musiclist_id,
            display_name,
            snapshot,
            subscribe_result,
            dedup_outcome,
            now,
        )
        .await?;
        let initial_update = match self.start_catalog_update_with_snapshot(
            CatalogUpdateTarget::Musiclist(id.clone()),
            uuid::Uuid::now_v7().to_string(),
            false,
            Some(initial_snapshot),
        ) {
            Ok(view) => CatalogInitialUpdate::Started(view),
            Err(error) => {
                warn!(error = %error, "catalog musiclist saved but initial update could not start");
                CatalogInitialUpdate::StartFailed
            }
        };
        Ok(CatalogMusiclistCreated {
            musiclist_id: id,
            initial_update,
        })
    }

    #[cfg(test)]
    async fn favorite_remote_musiclist_with_snapshot_fetcher_for_test<F, Fut>(
        &self,
        endpoint_id: String,
        musiclist_id: String,
        display_name: String,
        fetch_snapshot: F,
    ) -> Result<CatalogMusiclistCreated>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<SharedMusiclistSnapshotResponse>>,
    {
        self.favorite_remote_musiclist_with_snapshot_future(endpoint_id, musiclist_id, display_name, fetch_snapshot())
            .await
    }

    #[tracing::instrument(skip_all, fields(endpoint_id = %params.endpoint_id, musiclist_id = %params.musiclist_id))]
    pub async fn favorite_remote_musiclist(
        &self,
        params: FavoriteRemoteMusiclistInvoke,
    ) -> Result<CatalogMusiclistCreated> {
        self.check_permission(
            &params.endpoint_id,
            Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL,
        )?;
        if self.is_musiclist_favorited(&params.endpoint_id, &params.musiclist_id)? {
            anyhow::bail!("already favorited: {}", params.musiclist_id);
        }

        let peers = self.db.get_peers().unwrap_or_default();
        let display_name = peer_display_name(
            peers
                .iter()
                .find(|peer| peer.public_key.to_string() == params.endpoint_id),
            &params.endpoint_id,
        );

        let request_api = self.endpoint_or_err()?.request_api();
        let snapshot_future = request_api.get_shared_musiclist_snapshot_manual(
            &params.endpoint_id,
            SharedMusiclistSnapshotRequest {
                musiclist_id: params.musiclist_id.clone(),
                expected_revision_id: None,
            },
        );
        self.favorite_remote_musiclist_with_snapshot_future(
            params.endpoint_id.clone(),
            params.musiclist_id.clone(),
            display_name,
            snapshot_future,
        )
        .await
    }

    #[tracing::instrument(skip_all, fields(endpoint_id = %params.endpoint_id, library_id = %params.library_id))]
    pub async fn favorite_remote_library(&self, params: FavoriteRemoteLibraryInvoke) -> Result<CatalogLibraryCreated> {
        if let Some(existing) = self
            .db
            .find_subscribed_library(&params.endpoint_id, &params.library_id)?
        {
            return self.existing_catalog_library(existing.meta.id);
        }
        self.check_permission(&params.endpoint_id, Permissions::LIB_READ_META)?;

        let peers = self.db.get_peers().unwrap_or_default();
        let display_name = peer_display_name(
            peers
                .iter()
                .find(|peer| peer.public_key.to_string() == params.endpoint_id),
            &params.endpoint_id,
        );

        let remote_lib = self
            .fetch_remote_library_by_id(&params.endpoint_id, &params.library_id)
            .await?;
        let now = chrono::Utc::now();
        let subscribe_result = if let Some(endpoint_server) = self.endpoint() {
            endpoint_server
                .request_api()
                .subscribe_content(&params.endpoint_id, SharedContentType::Library, &params.library_id)
                .await
        } else {
            Err(anyhow::anyhow!("network unavailable before subscribe_content"))
        };
        self.favorite_remote_library_from_meta(params, display_name, remote_lib, subscribe_result, now)
            .await
    }

    #[tracing::instrument(skip_all, fields(musiclist_id = %params.musiclist_id))]
    pub async fn unfavorite_musiclist(&self, params: UnfavoriteMusiclistInvoke) -> Result<()> {
        self.cancel_catalog_updates_for_target(&CatalogUpdateTarget::Musiclist(params.musiclist_id.clone()))?;
        let ml = self
            .db
            .get_music_list(&params.musiclist_id)?
            .ok_or_else(|| anyhow::anyhow!("musiclist not found: {}", params.musiclist_id))?;

        let source = ml
            .source_data
            .clone()
            .filter(|source| source.mode == SharedContentMode::Favorited)
            .ok_or_else(|| anyhow::anyhow!("musiclist is not a favorited remote musiclist: {}", params.musiclist_id))?;

        self.db.delete_favorited_musiclist_tx(&params.musiclist_id, &source)?;
        self.emit_sender
            .favorited_content_updated(FavoritedContentUpdatedMsg {
                update_kind: FavoriteContentUpdateKind::Unfavorited,
                content_type: SharedContentType::Musiclist,
                local_musiclist_id: Some(params.musiclist_id.clone()),
                origin_endpoint_id: source.origin_endpoint_id.clone(),
                origin_id: source.origin_id.clone(),
                favorite: None,
                sync_meta: None,
                track_resolution: None,
            })
            .await;
        // Local commit and notification are the success point. Remote cleanup
        // is best effort and must not delay closing the local action.
        if let Some(endpoint) = self.endpoint() {
            tokio::spawn(async move {
                if let Err(error) = endpoint
                    .request_api()
                    .unsubscribe_content(
                        &source.origin_endpoint_id,
                        SharedContentType::Musiclist,
                        &source.origin_id,
                    )
                    .await
                {
                    debug!(error = %error, "remote unsubscribe was not delivered");
                }
            });
        }
        info!("musiclist unfavorited");
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(library_id = %params.library_id))]
    pub async fn unfavorite_library(&self, params: UnfavoriteLibraryInvoke) -> Result<()> {
        if let Some(library) = self
            .db
            .get_list_library(Some(vec![params.library_id.clone()]), &ParentFilter::Any)?
            .into_iter()
            .next()
        {
            anyhow::ensure!(
                library
                    .private
                    .source
                    .is_some_and(|source| source.mode == SharedContentMode::Favorited),
                "library is not a Lianyin subscription"
            );
        }
        match self
            .remove_library(RemoveLibraryInvoke { id: params.library_id })
            .await?
        {
            RemoveLibraryReturn::Removed | RemoveLibraryReturn::Rejected(RemoveLibraryRejection::NotFound) => Ok(()),
            RemoveLibraryReturn::Rejected(RemoveLibraryRejection::RootBusy) => {
                anyhow::bail!("library update is still running")
            }
        }
    }

    /// 检查歌单是否已被收藏（同源同 ID）
    fn is_musiclist_favorited(&self, endpoint_id: &str, musiclist_id: &str) -> Result<bool> {
        let collections = self.db.get_collections()?;
        for ml in &collections {
            if let Some(source) = &ml.source_data {
                if source.origin_endpoint_id == endpoint_id
                    && source.origin_id == musiclist_id
                    && source.mode == SharedContentMode::Favorited
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    async fn prepare_music_ids_preserving_local_hits(
        &self,
        endpoint_id: &str,
        remote_music_ids: &[MusicId],
    ) -> Result<RemoteMusicLocalizationPreparation> {
        if remote_music_ids.is_empty() {
            return Ok(RemoteMusicLocalizationPreparation::empty());
        }

        let remote_id_refs: Vec<&str> = remote_music_ids.iter().map(|id| id.as_str()).collect();
        let local_map = self.db.get_local_ids_by_remote_ids(endpoint_id, &remote_id_refs)?;
        let mut local_slots = Vec::with_capacity(remote_music_ids.len());
        let mut missing_remote_ids = Vec::new();
        let mut seen_missing_remote_ids = HashSet::new();

        for remote_id in remote_music_ids {
            if let Some(local_id) = local_map.get(remote_id.as_str()) {
                local_slots.push(Some(local_id.clone()));
            } else {
                local_slots.push(None);
                if seen_missing_remote_ids.insert(remote_id.clone()) {
                    missing_remote_ids.push(remote_id.clone());
                }
            }
        }

        if missing_remote_ids.is_empty() {
            return Ok(RemoteMusicLocalizationPreparation {
                requested_music_ids: remote_music_ids.to_vec(),
                local_slots,
                inputs: Vec::new(),
                sync_error: None,
            });
        }

        let (inputs, sync_error) = self
            .fetch_remote_music_localization_inputs(endpoint_id, &missing_remote_ids, false)
            .await?;

        Ok(RemoteMusicLocalizationPreparation {
            requested_music_ids: remote_music_ids.to_vec(),
            local_slots,
            inputs,
            sync_error,
        })
    }

    async fn fetch_remote_music_localization_inputs(
        &self,
        endpoint_id: &str,
        missing_remote_ids: &[MusicId],
        retry_incomplete_individually: bool,
    ) -> Result<(Vec<RemoteMusicLocalizationInput>, Option<SyncErrorKind>)> {
        let Some(endpoint_server) = self.endpoint() else {
            warn!(
                endpoint_id,
                "cannot fetch missing remote music summaries because network is unavailable"
            );
            return Ok((Vec::new(), Some(SyncErrorKind::TransportFailed { retryable: true })));
        };

        self.fetch_remote_music_localization_inputs_with(
            endpoint_id,
            missing_remote_ids,
            retry_incomplete_individually,
            &endpoint_server,
        )
        .await
    }

    async fn fetch_remote_music_localization_inputs_with<F>(
        &self,
        endpoint_id: &str,
        missing_remote_ids: &[MusicId],
        retry_incomplete_individually: bool,
        fetcher: &F,
    ) -> Result<(Vec<RemoteMusicLocalizationInput>, Option<SyncErrorKind>)>
    where
        F: RemoteMusicSummaryFetcher + Sync + ?Sized,
    {
        let mut sync_error = None;
        let remote_musics = match fetcher
            .get_musics_by_ids(endpoint_id, missing_remote_ids.to_vec())
            .await
        {
            Ok(remote_musics) => remote_musics,
            Err(error) => {
                warn!(endpoint_id, error = %error, "failed to fetch missing favorite music ids");
                if !retry_incomplete_individually {
                    sync_error = Some(SyncErrorKind::TransportFailed { retryable: true });
                }
                Vec::new()
            }
        };

        let remote_music_map = if retry_incomplete_individually {
            match map_remote_musics_by_requested_ids(missing_remote_ids, &remote_musics) {
                Ok(mapped) => mapped,
                Err(error) => {
                    warn!(
                        endpoint_id,
                        expected = missing_remote_ids.len(),
                        actual = remote_musics.len(),
                        error = %error,
                        "remote music summary response incomplete; retrying individual items"
                    );
                    let mut rebuilt_map = HashMap::new();
                    for remote_id in missing_remote_ids {
                        match fetcher.get_musics_by_ids(endpoint_id, vec![remote_id.clone()]).await {
                            Ok(musics) => match map_single_remote_music_response(remote_id, &musics) {
                                Ok(Some(music)) => {
                                    rebuilt_map.insert(remote_id.clone(), music);
                                }
                                Ok(None) => {
                                    warn!(remote_id = %remote_id, "remote music not found in single-item response");
                                }
                                Err(map_error) => {
                                    warn!(remote_id = %remote_id, error = %map_error, "remote music single-item response did not match request");
                                }
                            },
                            Err(single_error) => {
                                sync_error = Some(SyncErrorKind::TransportFailed { retryable: true });
                                warn!(remote_id = %remote_id, error = %single_error, "failed to fetch remote music by id");
                            }
                        }
                    }
                    rebuilt_map
                }
            }
        } else {
            map_available_remote_musics_by_requested_ids(missing_remote_ids, &remote_musics)?
        };
        let inputs = bind_remote_music_localization_inputs(missing_remote_ids, &remote_music_map);
        if inputs.len() < missing_remote_ids.len() && sync_error.is_none() {
            sync_error = Some(SyncErrorKind::TransportFailed { retryable: true });
        }

        Ok((inputs, sync_error))
    }

    #[cfg(test)]
    fn prepare_remote_music_map_entries(
        &self,
        remote_music_ids: &[MusicId],
        remote_music_map: &HashMap<MusicId, SharedMusicSummary>,
        mut sync_error: Option<SyncErrorKind>,
    ) -> (Vec<RemoteMusicLocalizationInput>, Option<SyncErrorKind>) {
        let inputs = bind_remote_music_localization_inputs(remote_music_ids, remote_music_map);
        if inputs.len() < remote_music_ids.len() && sync_error.is_none() {
            sync_error = Some(SyncErrorKind::TransportFailed { retryable: true });
        }

        (inputs, sync_error)
    }

    async fn commit_remote_music_localization_preparation(
        &self,
        endpoint_id: &str,
        preparation: RemoteMusicLocalizationPreparation,
    ) -> Result<DedupOutcome> {
        let localized = self.db.localize_remote_music_batch(endpoint_id, &preparation.inputs)?;
        anyhow::ensure!(
            localized.local_music_ids.len() == preparation.inputs.len(),
            "remote music localization returned an incomplete ordered mapping"
        );
        if !localized.updated_metas.is_empty() {
            self.scrape_scheduler
                .publish_metadata_updated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                    metas: localized.updated_metas,
                    redirects: localized.identity_redirects,
                    ..Default::default()
                })
                .await;
        }
        let localized_by_requested = preparation
            .inputs
            .iter()
            .zip(localized.local_music_ids)
            .map(|(input, local_id)| (input.requested_music_id.clone(), local_id))
            .collect::<HashMap<_, _>>();
        let local_music_ids = merge_favorite_music_id_slots(
            &preparation.requested_music_ids,
            preparation.local_slots,
            &localized_by_requested,
        );
        let sync_error =
            if local_music_ids.len() < preparation.requested_music_ids.len() && preparation.sync_error.is_none() {
                Some(SyncErrorKind::TransportFailed { retryable: true })
            } else {
                preparation.sync_error
            };

        Ok(DedupOutcome {
            local_music_ids,
            sync_error,
        })
    }

    async fn localize_complete_music_ids(
        &self,
        endpoint_id: &str,
        remote_music_ids: &[MusicId],
    ) -> Result<DedupOutcome> {
        let preparation = self
            .prepare_music_ids_preserving_local_hits(endpoint_id, remote_music_ids)
            .await?;
        self.commit_complete_musiclist_preparation(endpoint_id, remote_music_ids.len(), preparation)
            .await
    }

    async fn commit_complete_musiclist_preparation(
        &self,
        endpoint_id: &str,
        expected_count: usize,
        preparation: RemoteMusicLocalizationPreparation,
    ) -> Result<DedupOutcome> {
        anyhow::ensure!(
            preparation.requested_music_ids.len() == expected_count && preparation.is_complete(),
            "musiclist localization incomplete: expected {}, resolved {}",
            expected_count,
            preparation.resolved_count()
        );
        self.commit_remote_music_localization_preparation(endpoint_id, preparation)
            .await
    }

    #[cfg(test)]
    async fn dedup_remote_music_map(
        &self,
        endpoint_id: &str,
        remote_music_ids: &[MusicId],
        remote_music_map: &HashMap<MusicId, SharedMusicSummary>,
        sync_error: Option<SyncErrorKind>,
    ) -> Result<DedupOutcome> {
        let (inputs, sync_error) =
            self.prepare_remote_music_map_entries(remote_music_ids, remote_music_map, sync_error);
        self.commit_remote_music_localization_preparation(
            endpoint_id,
            RemoteMusicLocalizationPreparation {
                requested_music_ids: remote_music_ids.to_vec(),
                local_slots: vec![None; remote_music_ids.len()],
                inputs,
                sync_error,
            },
        )
        .await
    }

    #[cfg(test)]
    /// Music 去重：将远端 music_ids 映射为本地 music_ids
    pub(crate) async fn dedup_music_ids(
        &self,
        endpoint_id: &str,
        remote_music_ids: &[MusicId],
    ) -> Result<DedupOutcome> {
        if remote_music_ids.is_empty() {
            return Ok(DedupOutcome::complete(Vec::new()));
        }
        if let Some(endpoint_server) = self.endpoint() {
            return self
                .dedup_music_ids_with_fetcher(endpoint_id, remote_music_ids, &endpoint_server)
                .await;
        }
        let unique_remote_music_ids = unique_music_ids_preserving_order(remote_music_ids);
        let (inputs, sync_error) = self
            .fetch_remote_music_localization_inputs(endpoint_id, &unique_remote_music_ids, true)
            .await?;
        self.commit_remote_music_localization_preparation(
            endpoint_id,
            RemoteMusicLocalizationPreparation {
                requested_music_ids: remote_music_ids.to_vec(),
                local_slots: vec![None; remote_music_ids.len()],
                inputs,
                sync_error,
            },
        )
        .await
    }

    #[cfg(test)]
    async fn dedup_music_ids_with_fetcher<F>(
        &self,
        endpoint_id: &str,
        remote_music_ids: &[MusicId],
        fetcher: &F,
    ) -> Result<DedupOutcome>
    where
        F: RemoteMusicSummaryFetcher + Sync + ?Sized,
    {
        let unique_remote_music_ids = unique_music_ids_preserving_order(remote_music_ids);
        let (inputs, sync_error) = self
            .fetch_remote_music_localization_inputs_with(endpoint_id, &unique_remote_music_ids, true, fetcher)
            .await?;
        self.commit_remote_music_localization_preparation(
            endpoint_id,
            RemoteMusicLocalizationPreparation {
                requested_music_ids: remote_music_ids.to_vec(),
                local_slots: vec![None; remote_music_ids.len()],
                inputs,
                sync_error,
            },
        )
        .await
    }

    #[tracing::instrument(skip_all, fields(musiclist_id = %params.musiclist_id))]
    pub async fn sync_favorited_musiclist(
        &self,
        params: SyncFavoritedMusiclistInvoke,
    ) -> Result<SyncFavoritedMusiclistReturn> {
        self.run_manual_favorite_sync(&params.musiclist_id).await
    }
}

#[cfg(test)]
mod tests {
    include!("clone_favorite/tests.rs");
}
