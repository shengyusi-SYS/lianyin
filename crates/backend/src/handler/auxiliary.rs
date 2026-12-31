//! On-demand products use the existing resource and adoption owners; no scrape claims.
mod cover;
mod repair;

use super::{
    Handler,
    cover_download::{DownloadOutcome, MAX_CONCURRENT},
};
use crate::db::sqlite_store::MusicLyricsRow;
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream};
use lianyin_media::metadata::{AuxiliaryRequest, AuxiliaryResult};
use lianyin_share::structs::{
    emit::{CoverDemand, EmitSenderTrait, MusicMetadataUpdatedMsg, RemoteCoversDownloadedMsg},
    external_source::{ExternalSourceError, ExternalSourceKind},
    invoke::{CoverTemporarilyUnavailable, EnsureCoversInvoke},
    lyrics::{LyricsStatus, MusicLyrics},
    music::MusicId,
    resource::{ResourceLocator, ResourceReadCandidate},
};

struct Products {
    cover: AuxiliaryResult<Vec<u8>>,
    lyrics: Option<LyricsProduct>,
    peer_epoch: Option<(String, u64)>,
}

enum LyricsProduct {
    Adopt(MusicLyricsRow),
    // A service probe failed. The basic text is usable but must not close the upgrade path.
    Temporary(MusicLyricsRow),
}

#[derive(Clone, Copy)]
enum AuxiliarySources {
    All,
    NonPeer,
    Local,
}

enum CoverAcquisition {
    Available(String),
    NoImage,
    Unavailable,
}

impl Handler {
    pub async fn set_auxiliary_preference(
        &self,
        params: lianyin_share::structs::invoke::SetAuxiliaryPreferenceInvoke,
    ) -> Result<lianyin_share::structs::settings::BackendSettings> {
        self.db.update_backend_settings(|settings| {
            if let Some(value) = params.automatic_fetch {
                settings.automatic_auxiliary_fetch = value;
            }
            if let Some(value) = params.retain_referenced_covers {
                settings.retain_referenced_covers = value;
            }
            Ok(())
        })
    }

    pub async fn ensure_covers(&self, params: EnsureCoversInvoke) -> Result<()> {
        self.fill_covers(params).await.map(|_| ())
    }

    /// One job per requested reference, not per track sharing an album image.
    /// The exact-entry reader also needs to distinguish a temporary miss from
    /// absent artwork when replying to a joined device.
    pub(super) async fn fill_covers(&self, params: EnsureCoversInvoke) -> Result<bool> {
        let enabled = params.manual || self.db.get_backend_settings()?.automatic_auxiliary_fetch;
        let mut receipt = RemoteCoversDownloadedMsg {
            settled_hashes: params.cover_hashes,
            settled_music_ids: params.music_ids.clone(),
            ..Default::default()
        };
        let mut work = Vec::new();
        for hash in &receipt.settled_hashes {
            let ids = self.db.music_ids_for_auxiliary_covers(std::slice::from_ref(hash))?;
            receipt.settled_music_ids.extend(ids.iter().cloned());
            if lianyin_share::load_cover_from_disk(hash).is_some() {
                receipt.cover_hashes.push(hash.clone());
            } else if enabled {
                work.push((
                    CoverDemand::Hash {
                        hash: hash.clone(),
                        endpoint_id: None,
                    },
                    ids,
                ));
            }
        }
        if enabled {
            for id in params.music_ids {
                work.push((CoverDemand::Track(id.clone()), vec![id]));
            }
            for object in params.catalog_objects {
                let ids = self.db.auxiliary_catalog_candidates(&object)?;
                receipt.settled_music_ids.extend(ids.iter().cloned());
                work.push((CoverDemand::Catalog(object), ids));
            }
        }
        receipt.settled_music_ids.sort();
        receipt.settled_music_ids.dedup();

        let mut jobs = stream::iter(work.into_iter().map(|(demand, ids)| async move {
            let reference = match &demand {
                CoverDemand::Hash { hash, .. } => Some(hash.as_str()),
                _ => None,
            };
            let mut temporary = false;
            for id in ids {
                match self
                    .acquire_cover_from_sources(&id, AuxiliarySources::All, reference)
                    .await
                {
                    Ok(CoverAcquisition::Available(hash)) => return (demand, Some(hash), false),
                    Ok(_) => {}
                    Err(error) => {
                        temporary |= error.is::<CoverTemporarilyUnavailable>();
                        tracing::debug!(?error, "cover acquisition ended without content");
                        // Several tracks on the same album can name the same
                        // unavailable file. Let the visible binding retry once
                        // per reference rather than once per track.
                        if temporary && reference.is_some() {
                            break;
                        }
                    }
                }
            }
            (demand, None, temporary)
        }))
        .buffer_unordered(MAX_CONCURRENT);
        let mut missing = Vec::new();
        while let Some((demand, hash, temporary)) = jobs.next().await {
            if let Some(hash) = hash {
                receipt.cover_hashes.push(hash);
            } else if temporary {
                if !params.manual {
                    receipt.retryable.push(demand);
                }
            } else if let CoverDemand::Hash { hash, .. } = demand {
                missing.push(hash);
            }
        }
        // A retained collection reference may have only an origin endpoint.
        if !missing.is_empty()
            && let Some(endpoint) = self.endpoint()
        {
            let origins = self.db.find_endpoints_for_covers(&missing)?;
            let mut downloads = stream::iter(origins.into_iter().map(|(hash, source)| {
                let endpoint = endpoint.clone();
                async move {
                    let outcome = if self
                        .check_permission(
                            &source.endpoint_id,
                            lianyin_share::structs::permission::Permissions::LIB_READ_META,
                        )
                        .is_ok()
                    {
                        self.cover_download
                            .fetch_origin(endpoint, &source.endpoint_id, hash.clone())
                            .await
                    } else {
                        DownloadOutcome::Unavailable
                    };
                    (hash, outcome)
                }
            }))
            .buffer_unordered(MAX_CONCURRENT);
            while let Some((hash, outcome)) = downloads.next().await {
                match outcome {
                    DownloadOutcome::Published => receipt.cover_hashes.push(hash),
                    DownloadOutcome::Temporary if !params.manual => {
                        receipt.retryable.push(CoverDemand::Hash {
                            hash,
                            endpoint_id: None,
                        });
                    }
                    _ => {}
                }
            }
        }
        receipt.cover_hashes.sort();
        receipt.cover_hashes.dedup();
        let temporary = !receipt.retryable.is_empty();
        self.emit_sender.remote_covers_downloaded(receipt).await;
        Ok(temporary)
    }

    /// Both local reads and authorized peer reads can fill gaps from the source.
    pub(crate) async fn refresh_lyrics_if_needed(
        &self,
        id: &MusicId,
        cached: &MusicLyrics,
    ) -> Result<Option<MusicLyrics>> {
        if matches!(cached.status, LyricsStatus::Synced | LyricsStatus::Plain) {
            return Ok(None);
        }
        let mut last_error = None;
        for candidate in self.db.resolve_music_resources(id)? {
            if matches!(candidate.locator, ResourceLocator::PeerMusic { .. }) {
                continue;
            }
            let request = AuxiliaryRequest {
                cover: false,
                lyrics: true,
            };
            let (row, persist) = match self.acquire_candidate(&candidate, request, "").await {
                Ok(products) => match products.lyrics {
                    Some(LyricsProduct::Adopt(row)) => (row, true),
                    Some(LyricsProduct::Temporary(row)) => (row, false),
                    None => continue,
                },
                Err(error) => {
                    last_error = Some(error);
                    continue;
                }
            };
            // The existing transaction checks identity, availability and revision
            // even when there is no product to persist.
            if let Some(meta) = self
                .db
                .commit_auxiliary(&candidate, None, persist.then_some(&row), false)?
            {
                self.scrape_scheduler
                    .publish_metadata_updated(MusicMetadataUpdatedMsg::from(vec![meta]))
                    .await;
            }
            if !persist {
                return Ok(Some(
                    row.project_music_lyrics(cached.requested_music_id.clone(), id.clone()),
                ));
            }
            return self
                .get_music_lyrics_local_only(lianyin_share::structs::invoke::GetMusicLyricsInvoke {
                    music_id: cached.requested_music_id.clone(),
                })
                .map(Some);
        }
        last_error.map_or(Ok(None), Err)
    }

    async fn acquire_cover_from_sources(
        &self,
        id: &MusicId,
        sources: AuxiliarySources,
        reference: Option<&str>,
    ) -> Result<CoverAcquisition> {
        let music = self
            .db
            .get_music_file_detail(id)?
            .context("auxiliary catalog missing")?;
        let expected_hash = reference.unwrap_or(&music.meta.cover_hash).to_owned();
        if !expected_hash.is_empty() && lianyin_share::load_cover_from_disk(&expected_hash).is_some() {
            return Ok(CoverAcquisition::Available(expected_hash));
        }
        let mut last_error = None;
        let mut transient = None;
        let mut checked_empty = false;
        for candidate in self.db.resolve_music_resources(&music.meta.id)? {
            let allowed = match candidate.locator {
                ResourceLocator::PeerMusic { .. } => matches!(sources, AuxiliarySources::All),
                ResourceLocator::External { .. } => !matches!(sources, AuxiliarySources::Local),
                ResourceLocator::LocalFile { .. } => true,
            };
            if !allowed {
                continue;
            }
            match self
                .acquire_candidate(
                    &candidate,
                    AuxiliaryRequest {
                        cover: true,
                        lyrics: false,
                    },
                    &expected_hash,
                )
                .await
            {
                Ok(products) => {
                    let (hash, bytes) = match products.cover {
                        AuxiliaryResult::Ready(bytes) => {
                            let hash = if matches!(candidate.locator, ResourceLocator::PeerMusic { .. })
                                && !expected_hash.is_empty()
                            {
                                expected_hash.clone()
                            } else {
                                format!("{:X}", md5::compute(&bytes))
                            };
                            if !expected_hash.is_empty() && hash != expected_hash {
                                last_error = Some(anyhow::anyhow!("source cover no longer matches adopted reference"));
                                continue;
                            }
                            (hash, bytes)
                        }
                        AuxiliaryResult::Failed(error) => {
                            last_error = Some(anyhow::anyhow!(error));
                            continue;
                        }
                        AuxiliaryResult::Empty => {
                            checked_empty = true;
                            continue;
                        }
                        AuxiliaryResult::NotRequested => continue,
                    };
                    let epochs = if products.peer_epoch.is_some() {
                        Some(self.cover_download.auth_epochs.lock().await)
                    } else {
                        None
                    };
                    if let Some((endpoint, expected)) = &products.peer_epoch {
                        ensure!(
                            epochs.as_ref().unwrap().get(endpoint).copied().unwrap_or_default() == *expected,
                            "peer cover authorization changed before commit"
                        );
                        self.check_permission(
                            endpoint,
                            lianyin_share::structs::permission::Permissions::LIB_READ_META,
                        )?;
                    }
                    let meta =
                        self.db
                            .commit_auxiliary(&candidate, Some((&hash, &bytes)), None, expected_hash.is_empty())?;
                    drop(epochs);
                    let adopted = meta.as_ref().map(|meta| meta.cover_hash.clone());
                    if let Some(meta) = meta {
                        self.scrape_scheduler
                            .publish_metadata_updated(MusicMetadataUpdatedMsg::covers(vec![meta]))
                            .await;
                    }
                    return Ok(
                        if expected_hash.is_empty() && adopted.as_deref() != Some(hash.as_str()) {
                            CoverAcquisition::Unavailable
                        } else {
                            CoverAcquisition::Available(hash)
                        },
                    );
                }
                Err(error) => {
                    if error.is::<CoverTemporarilyUnavailable>() {
                        transient = Some(error);
                    } else if matches!(
                        error.downcast_ref::<ExternalSourceError>(),
                        Some(
                            ExternalSourceError::Connection
                                | ExternalSourceError::Timeout
                                | ExternalSourceError::Transport
                                | ExternalSourceError::HttpStatus(408 | 429 | 500 | 502..=504)
                        )
                    ) {
                        transient = Some(error.context(CoverTemporarilyUnavailable));
                    } else {
                        last_error = Some(error);
                    }
                }
            }
        }
        if let Some(error) = transient.or(last_error) {
            return Err(error);
        }
        Ok(if checked_empty {
            CoverAcquisition::NoImage
        } else {
            CoverAcquisition::Unavailable
        })
    }

    async fn acquire_candidate(
        &self,
        candidate: &ResourceReadCandidate,
        request: AuxiliaryRequest,
        expected_hash: &str,
    ) -> Result<Products> {
        match &candidate.locator {
            ResourceLocator::LocalFile { path } => {
                let slot = self.cover_download.auxiliary_slots.clone().acquire_owned().await?;
                let path = path.clone();
                let id = candidate.music_id.clone();
                let expected = candidate
                    .observation
                    .context("auxiliary observation missing")?
                    .file_version;
                tokio::task::spawn_blocking(move || {
                    let _slot = slot;
                    let path = std::path::Path::new(&path);
                    let file = std::fs::File::open(path)?;
                    let before = lianyin_media::file_identity::resource_file_version(&file.metadata()?)?;
                    ensure!(before == expected, "auxiliary file changed");
                    let parsed = lianyin_media::metadata::extract_auxiliary(
                        Box::new(file),
                        String::new(),
                        before.size,
                        request,
                    )?;
                    let lyrics = if request.lyrics {
                        crate::lyrics_scrape::build_music_lyrics_row_for_path(id, path, parsed.embedded_lyrics)?
                    } else {
                        None
                    };
                    let after = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(path)?)?;
                    ensure!(after == expected, "auxiliary file changed while reading");
                    Ok(Products {
                        cover: parsed.cover,
                        lyrics: lyrics.map(LyricsProduct::Adopt),
                        peer_epoch: None,
                    })
                })
                .await?
            }
            ResourceLocator::External { instance_id, .. } => {
                let resource = self
                    .db
                    .external_resource(*instance_id)?
                    .context("auxiliary source unavailable")?;
                ensure!(
                    Some(resource.revision) == candidate.external_revision,
                    "auxiliary source changed"
                );
                let config = self
                    .db
                    .external_source_config(&resource.root_id)?
                    .context("auxiliary source unavailable")?;
                match config.connection.kind {
                    ExternalSourceKind::Navidrome => {
                        let _slot = self.cover_download.auxiliary_slots.acquire().await?;
                        let cover = if request.cover {
                            match crate::external_source::navidrome::auxiliary_cover(
                                &config.connection,
                                &resource.native_id,
                            )
                            .await?
                            {
                                Some(bytes) => AuxiliaryResult::Ready(bytes),
                                None => AuxiliaryResult::Empty,
                            }
                        } else {
                            AuxiliaryResult::NotRequested
                        };
                        let lyrics = if request.lyrics {
                            let response = crate::external_source::navidrome::auxiliary_lyrics(
                                &config.connection,
                                &resource.native_id,
                            )
                            .await?;
                            response
                                .lyrics
                                .filter(|lyrics| matches!(lyrics.status, LyricsStatus::Synced | LyricsStatus::Plain))
                                .map(|lyrics| {
                                    let row = crate::lyrics_scrape::build_music_lyrics_row(
                                        candidate.music_id.clone(),
                                        lyrics,
                                    );
                                    if response.capabilities_known {
                                        LyricsProduct::Adopt(row)
                                    } else {
                                        LyricsProduct::Temporary(row)
                                    }
                                })
                        } else {
                            None
                        };
                        Ok(Products {
                            cover,
                            lyrics,
                            peer_epoch: None,
                        })
                    }
                    ExternalSourceKind::WebDav => {
                        let source_id = self
                            .db
                            .external_source_id_for_root(&resource.root_id)?
                            .context("WebDAV connection is unavailable")?;
                        let slots = self.favorite_sync_runtime.webdav_scan_slots(&source_id);
                        let auxiliary = slots.auxiliary.clone().acquire_owned().await?;
                        let source = slots.source.clone().acquire_owned().await?;
                        let slot = self.cover_download.auxiliary_slots.clone().acquire_owned().await?;
                        let target = crate::external_source::http::ExternalReadTarget::open(
                            &self.db,
                            candidate.music_id.clone(),
                            *instance_id,
                            Default::default(),
                            candidate.external_revision,
                        )
                        .await?;
                        let size = target.file_size;
                        let reader = crate::music_player::http_range_reader::HttpRangeReader::new_external(
                            self.db.clone(),
                            target,
                            tokio_util::sync::CancellationToken::new(),
                            None,
                            false,
                        )
                        .await?;
                        let id = candidate.music_id.clone();
                        tokio::task::spawn_blocking(move || {
                            let (_source_slots, _auxiliary, _source, _slot) = (slots, auxiliary, source, slot);
                            let parsed = lianyin_media::metadata::extract_auxiliary(
                                Box::new(reader),
                                String::new(),
                                size,
                                request,
                            )?;
                            let lyrics = parsed
                                .embedded_lyrics
                                .map(|doc| crate::lyrics_scrape::build_music_lyrics_row(id, doc));
                            Ok(Products {
                                cover: parsed.cover,
                                lyrics: lyrics.map(LyricsProduct::Adopt),
                                peer_epoch: None,
                            })
                        })
                        .await?
                    }
                }
            }
            ResourceLocator::PeerMusic { endpoint_id, music_id } => {
                self.check_permission(
                    endpoint_id,
                    lianyin_share::structs::permission::Permissions::LIB_READ_META,
                )?;
                let epoch = self.cover_download.current_auth_epoch(endpoint_id).await;
                let bytes = self
                    .endpoint_or_err()?
                    .request_api()
                    .get_auxiliary_cover(endpoint_id, music_id.clone(), expected_hash.to_owned())
                    .await?;
                ensure!(
                    epoch == self.cover_download.current_auth_epoch(endpoint_id).await,
                    "peer cover authorization changed"
                );
                self.check_permission(
                    endpoint_id,
                    lianyin_share::structs::permission::Permissions::LIB_READ_META,
                )?;
                Ok(Products {
                    cover: bytes.map_or(AuxiliaryResult::Empty, AuxiliaryResult::Ready),
                    lyrics: None,
                    peer_epoch: Some((endpoint_id.clone(), epoch)),
                })
            }
        }
    }
}
