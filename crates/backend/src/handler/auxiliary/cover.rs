//! Cover-specific delivery and opportunistic scan publication.
use super::{AuxiliarySources, CoverAcquisition, Handler};
use crate::{endpoint_client::CoverResponse, favorite_sync::catalog_update::CatalogOperation};
use anyhow::{Result, ensure};
use lianyin_share::structs::{
    emit::MusicMetadataUpdatedMsg,
    invoke::{GetRemoteSongCoverInvoke, RemoteSongCoverResult},
    music::MusicId,
    permission::Permissions,
    resource::ResourceLocator,
};
use std::sync::Arc;

impl Handler {
    pub(crate) fn queue_scanned_cover(
        &self,
        op: &Arc<CatalogOperation>,
        observed: &crate::db::ExternalResource,
        raw: Box<[u8]>,
    ) {
        let Ok(scan_slot) = self.cover_download.scan_artwork_slot.clone().try_acquire_owned() else {
            return;
        };
        let Ok(slot) = self.cover_download.auxiliary_slots.clone().try_acquire_owned() else {
            return;
        };
        let observed = observed.clone();
        let db = self.db.clone();
        let covers = self.cover_download.clone();
        let scheduler = self.scrape_scheduler.clone();
        let operation = op.clone();
        let _ = self.favorite_sync_runtime.spawn_catalog_task(op, async move {
            // The tag commit may have reassigned the observed instance. Share the
            // optional work only under the committed identity and exact version.
            let Some(resource) = db.external_resource(observed.instance_id).ok().flatten() else {
                return;
            };
            if resource.revision != observed.revision || resource.version != observed.version {
                return;
            }
            let job = covers.song_cover_job(&resource.music_id, "").await;
            let _ = job.get_or_try_init(|| async move {
                let work = tokio::task::spawn_blocking(move || -> Result<_> {
                    let (_scan_slot, _slot) = (scan_slot, slot);
                    if operation.cancelled.is_cancelled() || !db.get_backend_settings()?.automatic_auxiliary_fetch {
                        return Ok(None);
                    }
                    let Some(current) = db.get_music_file_detail(&resource.music_id)? else {
                        return Ok(None);
                    };
                    if !current.meta.cover_hash.is_empty() || !current.meta.album_cover_hash.is_empty() {
                        // Scan repair owns existing references and their file-ready notifications.
                        return Ok(None);
                    }
                    let Some(candidate) = db.resolve_music_resources(&resource.music_id)?.into_iter().find(|candidate| {
                        matches!(candidate.locator, ResourceLocator::External { instance_id, .. } if instance_id == resource.instance_id)
                            && candidate.external_revision == Some(resource.revision)
                    }) else {
                        return Ok(None);
                    };
                    let cover = lianyin_media::metadata::convert_cover_to_webp(&raw)?;
                    let hash = format!("{:X}", md5::compute(&cover));
                    let published = operation.commit_prepared(|| db.commit_auxiliary(&candidate, Some((&hash, &cover)), None, true))?;
                    Ok(published.filter(|meta| meta.cover_hash == hash))
                }).await;
                let meta = match work {
                    Ok(Ok(Some(meta))) => meta,
                    Ok(Ok(None)) => return Err(()),
                    Ok(Err(error)) => {
                        tracing::debug!(%error, "scan cover was not saved");
                        return Err(());
                    }
                    Err(error) => {
                        tracing::debug!(%error, "scan cover worker ended");
                        return Err(());
                    }
                };
                let hash = meta.cover_hash.clone();
                scheduler.publish_metadata_updated(MusicMetadataUpdatedMsg::covers(vec![meta])).await;
                Ok(Ok(RemoteSongCoverResult::Available(hash)))
            }).await;
        });
    }

    pub async fn get_remote_song_cover(&self, params: GetRemoteSongCoverInvoke) -> Result<RemoteSongCoverResult> {
        use RemoteSongCoverResult::{Available, NoImage, Unavailable};

        if !params.cover_hash.is_empty() && lianyin_share::load_cover_from_disk(&params.cover_hash).is_some() {
            return Ok(Available(params.cover_hash));
        }
        if !params.manual && !self.db.get_backend_settings()?.automatic_auxiliary_fetch {
            return Ok(Unavailable);
        }
        self.check_permission(&params.endpoint_id, Permissions::LIB_READ_META)?;
        let epoch = self.cover_download.current_auth_epoch(&params.endpoint_id).await;
        let response = self
            .endpoint_or_err()?
            .request_api()
            .get_remote_song_cover(&params.endpoint_id, params.music_id.clone(), params.cover_hash.clone())
            .await?;
        let epochs = self.cover_download.auth_epochs.lock().await;
        ensure!(
            epochs.get(&params.endpoint_id).copied().unwrap_or_default() == epoch,
            "cover permission changed"
        );
        self.check_permission(&params.endpoint_id, Permissions::LIB_READ_META)?;
        match response {
            CoverResponse::Image { hash, bytes } => {
                let hash = match hash {
                    Some(hash) if params.cover_hash.is_empty() || params.cover_hash == hash => hash,
                    None if !params.cover_hash.is_empty() => params.cover_hash,
                    _ => return Ok(Unavailable),
                };
                let db = self.db.clone();
                let actual_hash = hash.clone();
                let adopted = tokio::task::spawn_blocking(move || {
                    db.save_remote_song_cover(&params.endpoint_id, &params.music_id, &actual_hash, &bytes)
                })
                .await??;
                drop(epochs);
                if let Some(meta) = adopted {
                    self.scrape_scheduler
                        .publish_metadata_updated(MusicMetadataUpdatedMsg::covers(vec![meta]))
                        .await;
                }
                Ok(Available(hash))
            }
            CoverResponse::Missing { confirmed: true } if params.cover_hash.is_empty() => Ok(NoImage),
            CoverResponse::Missing { .. } => Ok(Unavailable),
        }
    }

    pub(crate) async fn acquire_local_cover_reference(&self, id: &MusicId, hash: &str) -> Result<Option<String>> {
        Ok(match self.resolve_shared_cover(id, hash).await? {
            RemoteSongCoverResult::Available(hash) => Some(hash),
            RemoteSongCoverResult::NoImage | RemoteSongCoverResult::Unavailable => None,
        })
    }

    pub(crate) async fn resolve_shared_cover(&self, id: &MusicId, hash: &str) -> Result<RemoteSongCoverResult> {
        let job = self.cover_download.song_cover_job(id, hash).await;
        job.get_or_init(|| async {
            self.acquire_local_cover(id, hash)
                .await
                .map(|result| match result {
                    CoverAcquisition::Available(hash) => RemoteSongCoverResult::Available(hash),
                    CoverAcquisition::NoImage => RemoteSongCoverResult::NoImage,
                    CoverAcquisition::Unavailable => RemoteSongCoverResult::Unavailable,
                })
                .map_err(|error| format!("{error:#}"))
        })
        .await
        .clone()
        .map_err(anyhow::Error::msg)
    }

    async fn acquire_local_cover(&self, id: &MusicId, hash: &str) -> Result<CoverAcquisition> {
        self.acquire_cover_from_sources(id, AuxiliarySources::NonPeer, (!hash.is_empty()).then_some(hash))
            .await
    }
}
