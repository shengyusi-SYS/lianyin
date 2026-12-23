//! External enumeration uses the existing bounded catalog operation/task owner.
use super::{
    ExternalEntry, ExternalLibraryBinding, ExternalSourceProfile,
    continuity::ExternalMoveIndex,
    http::{ExternalReadTarget, ExternalSourceRead},
};
use crate::{
    favorite_sync::catalog_update::{
        CatalogFailedWork, CatalogOperation, CatalogOperationSource, inventory::RetainedInventory,
    },
    handler::Handler,
    music_player::http_range_reader::{DirectReadReaderCancelReason, HttpRangeReader, SourceWorkerTasks},
};
use anyhow::{Context, Result, ensure};
use lianyin_share::structs::{catalog_metadata::*, emit::Emt, external_source::*, invoke::*};
use std::collections::HashSet;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

mod webdav;

fn submitted_connection(
    mut connection: ExternalSourceConnection,
) -> Result<ExternalSourceConnection, ExternalSourceError> {
    connection.server_url = lianyin_share::user_text::normalize_external_source_url(&connection.server_url)
        .map_err(|_| ExternalSourceError::InvalidAddress)?;
    connection.server_url = super::base_url(&connection)?.to_string();
    Ok(connection)
}

async fn probe_connection(
    connection: &ExternalSourceConnection,
) -> Result<Vec<ExternalSourceScope>, ExternalSourceError> {
    match connection.kind {
        ExternalSourceKind::Navidrome => super::navidrome::check(connection).await,
        ExternalSourceKind::WebDav => {
            super::webdav::check(connection).await?;
            Ok(Vec::new())
        }
    }
}

impl Handler {
    pub(crate) fn external_scan_snapshot(
        &self,
        library: &lianyin_share::structs::library::Library,
    ) -> Result<lianyin_share::structs::library::RootLibraryScrapeStatsSnapshot> {
        let view = self
            .favorite_sync_runtime
            .latest_catalog_view(&CatalogUpdateTarget::Library(library.meta.id.clone()))?;
        let stats = self.db.get_root_scrape_stats(&library.meta.id)?;
        let total = stats.total_count;
        let is_busy = view
            .as_ref()
            .is_some_and(|view| matches!(view.phase, CatalogUpdatePhase::Fetching | CatalogUpdatePhase::Reviewing));
        Ok(lianyin_share::structs::library::RootLibraryScrapeStatsSnapshot {
            root_library_id: library.meta.id.clone(),
            total_count: total,
            direct_count: stats.direct_count,
            completed_count: view
                .as_ref()
                .map_or(total, |view| (view.counts.obtained as u64).min(total)),
            failed_count: view.as_ref().map_or(0, |view| view.counts.failed as u64),
            is_busy,
            can_manual_scan: !is_busy,
        })
    }

    pub(crate) fn publish_external_scan_progress(&self, root: &str) -> Result<()> {
        let Some(library) = self
            .db
            .get_list_library(Some(vec![root.to_owned()]), &ParentFilter::Any)?
            .into_iter()
            .next()
        else {
            return Ok(());
        };
        let snapshot = self.external_scan_snapshot(&library)?;
        if self
            .emit_sender
            .try_emit(Emt::LibScanProcess(vec![
                lianyin_share::structs::library::LibraryScanProcess {
                    library_id: root.to_owned(),
                    folder_count: library.stats.children_count,
                    music_count: snapshot.total_count,
                    total_size: library.stats.total_size,
                    is_scanning: snapshot.is_busy,
                    scan_scope: None,
                },
            ]))
            .is_err()
        {
            tracing::debug!("external scan UI consumer is absent");
        }
        if self
            .emit_sender
            .try_emit(Emt::LibraryScrapeStatsProgress(
                lianyin_share::structs::emit::LibraryScrapeStatsProgressMsg {
                    is_complete: !snapshot.is_busy,
                    snapshot,
                },
            ))
            .is_err()
        {
            tracing::debug!("external scrape progress UI consumer is absent");
        }
        Ok(())
    }

    #[tracing::instrument(skip_all, fields(kind = ?params.connection.kind), err)]
    pub async fn check_external_source(&self, params: CheckExternalSourceInvoke) -> Result<CheckExternalSourceReturn> {
        let connection = submitted_connection(params.connection)?;
        let scopes = probe_connection(&connection).await?;
        Ok(CheckExternalSourceReturn { scopes })
    }

    pub async fn get_external_sources(&self) -> Result<Vec<ExternalSourceSummary>> {
        self.db.saved_external_sources()
    }

    #[tracing::instrument(skip_all)]
    pub async fn save_external_source(&self, params: SaveExternalSourceInvoke) -> Result<ExternalSourceSummary> {
        let name = lianyin_share::user_text::normalize_required_name(&params.name)?;
        let mut connection = submitted_connection(params.connection)?;
        connection.music_folder_id = None;
        probe_connection(&connection).await?;
        let id = uuid::Uuid::now_v7().to_string();
        let profile = ExternalSourceProfile { name, connection };
        let summary = profile.summary(&id);
        self.db.save_external_connection(&id, profile)?;
        Ok(summary)
    }

    #[tracing::instrument(skip_all)]
    pub async fn browse_external_source(
        &self,
        params: BrowseExternalSourceInvoke,
    ) -> Result<BrowseExternalSourceReturn> {
        let (profile, bound_scope_ids) = self.db.external_browse_context(&params.source_id)?;
        let connection = &profile.connection;
        match connection.kind {
            ExternalSourceKind::Navidrome => {
                ensure!(params.path.is_none(), ExternalSourceError::InvalidAddress);
                Ok(BrowseExternalSourceReturn {
                    bound_scope_ids,
                    current_path: String::new(),
                    parent_path: None,
                    entries: super::navidrome::check(connection).await?,
                })
            }
            ExternalSourceKind::WebDav => {
                let base = super::base_url(connection)?;
                let path = params.path.as_deref().unwrap_or(base.path());
                let current = super::webdav::href_url(connection, path)?;
                ensure!(current.path().ends_with('/'), ExternalSourceError::InvalidAddress);
                let page = super::webdav::directory(connection, current.path()).await?;
                ensure!(
                    page.is_directory && !page.partial && page.failed_hrefs.is_empty(),
                    ExternalSourceError::Protocol
                );
                let parent = current.join("../").map_err(|_| ExternalSourceError::InvalidAddress)?;
                let parent_path = (current.path() != base.path() && parent.path().starts_with(base.path()))
                    .then(|| parent.path().to_owned());
                let mut entries = page
                    .directories
                    .into_iter()
                    .map(|path| {
                        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
                        Ok(ExternalSourceScope {
                            name: super::webdav::decode_name(name)?,
                            id: path,
                        })
                    })
                    .collect::<Result<Vec<_>>>()?;
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                Ok(BrowseExternalSourceReturn {
                    bound_scope_ids,
                    current_path: current.path().to_owned(),
                    parent_path,
                    entries,
                })
            }
        }
    }

    pub async fn remove_external_source(&self, params: RemoveExternalSourceInvoke) -> Result<()> {
        self.db.remove_external_connection(&params.source_id)
    }
    #[tracing::instrument(skip_all)]
    pub async fn add_external_library(&self, params: AddExternalLibraryInvoke) -> Result<AddExternalLibraryReturn> {
        let profile = self.db.external_connection(&params.source_id)?;
        let mut connection = profile.connection;
        let scope = match params.scope {
            ExternalLibraryScope::WebDav { path } => {
                ensure!(
                    connection.kind == ExternalSourceKind::WebDav,
                    ExternalSourceError::InvalidAddress
                );
                let url = super::webdav::href_url(&connection, &path)?;
                ensure!(url.path().ends_with('/'), ExternalSourceError::InvalidAddress);
                let path = url.path().to_owned();
                connection.server_url = url.to_string();
                ExternalLibraryScope::WebDav { path }
            }
            ExternalLibraryScope::Navidrome { music_folder_id } => {
                ensure!(
                    connection.kind == ExternalSourceKind::Navidrome,
                    ExternalSourceError::InvalidAddress
                );
                connection.music_folder_id = music_folder_id.clone();
                ExternalLibraryScope::Navidrome { music_folder_id }
            }
        };
        let default_name = match &scope {
            ExternalLibraryScope::WebDav { path } => {
                super::webdav::decode_name(path.trim_end_matches('/').rsplit('/').next().unwrap_or_default())?
            }
            ExternalLibraryScope::Navidrome { .. } => profile.name,
        };
        let name = lianyin_share::user_text::normalize_required_name(if params.name.trim().is_empty() {
            if default_name.is_empty() {
                "WebDAV"
            } else {
                &default_name
            }
        } else {
            &params.name
        })?;
        probe_connection(&connection).await?;
        let id = uuid::Uuid::now_v7().to_string();
        let mut library = lianyin_share::structs::library::Library::empty(id.clone());
        library.meta.name = name;
        let bound = self.db.bind_external_library(
            &library,
            ExternalLibraryBinding {
                source_id: params.source_id,
                scope,
                auto_update: params.auto_update,
            },
        )?;
        if bound != id {
            return Ok(AddExternalLibraryReturn {
                library_id: bound,
                update: None,
                update_start_failed: false,
            });
        }
        let update = self.start_external_catalog_update(&id, uuid::Uuid::now_v7().to_string(), false, None);
        let failed = update.is_err();
        Ok(AddExternalLibraryReturn {
            library_id: id,
            update: update.ok(),
            update_start_failed: failed,
        })
    }
    #[tracing::instrument(skip_all)]
    pub async fn update_external_source_auth(&self, params: UpdateExternalSourceAuthInvoke) -> Result<()> {
        let mut connection = self.db.external_connection(&params.source_id)?.connection;
        connection.password = params.password.clone();
        probe_connection(&connection).await?;
        self.db
            .update_external_source_password(&params.source_id, params.password)
    }

    #[tracing::instrument(skip_all)]
    pub async fn update_external_library_auth(&self, params: UpdateExternalLibraryAuthInvoke) -> Result<()> {
        let mut config = self
            .db
            .external_source_config(&params.library_id)?
            .context("external library unavailable")?;
        config.connection.password = params.password.clone();
        probe_connection(&config.connection).await?;
        self.db.update_external_password(&params.library_id, params.password)
    }
    pub(crate) fn start_external_catalog_update(
        &self,
        root: &str,
        request_id: String,
        background: bool,
        retry_of: Option<&str>,
    ) -> Result<CatalogUpdateView> {
        self.start_external_catalog_update_observed(
            root,
            request_id,
            background,
            retry_of,
            #[cfg(test)]
            None,
        )
    }
    pub(crate) fn start_external_catalog_update_observed(
        &self,
        root: &str,
        request_id: String,
        background: bool,
        retry_of: Option<&str>,
        #[cfg(test)] observer: Option<Arc<super::tests::ExtractionObserver>>,
    ) -> Result<CatalogUpdateView> {
        let config = self
            .db
            .external_source_config(root)?
            .context("external library unavailable")?;
        ensure!(!background || config.auto_update, "automatic external update disabled");
        let revision = self
            .db
            .external_root_revision(root)?
            .context("external root unavailable")?;
        let library = self
            .db
            .get_list_library(Some(vec![root.to_owned()]), &ParentFilter::Any)?
            .into_iter()
            .next()
            .context("external library unavailable")?;
        let (operation, created) = self.favorite_sync_runtime.begin_catalog_operation(
            CatalogUpdateTarget::Library(root.to_owned()),
            library.meta.name,
            CatalogOperationSource::External {
                root: root.to_owned(),
                revision,
            },
            request_id,
            background,
            self.db.get_backend_settings()?.catalog_update_policy,
            retry_of,
        )?;
        if created {
            if let Err(error) = operation.commit_prepared(|| {
                ensure!(
                    self.db.external_root_revision(root)? == Some(revision),
                    crate::db::CatalogSourceChanged
                );
                Ok(())
            }) {
                operation.abort(CatalogUpdateFailure::SourceChanged)?;
                return Err(error);
            }
            if let Some(previous_id) = retry_of {
                if let Some(previous) = self.favorite_sync_runtime.catalog_operation(previous_id)? {
                    let completed = previous.view()?.counts.obtained;
                    operation.change(|state| {
                        state.view.counts.obtained = completed;
                        Ok(())
                    })?;
                }
            }
            self.publish_catalog_view(&operation, operation.view()?);
            let worker = operation.clone();
            let handler = self.clone();
            if let Err(error) = self.favorite_sync_runtime.spawn_catalog_task(&operation, async move {
                let result = handler
                    .run_external_catalog(
                        &worker,
                        #[cfg(test)]
                        observer,
                    )
                    .await;
                let (inventory, failure) = match result {
                    Ok(inventory) => (inventory, None),
                    Err(error) => {
                        worker.report_work_failure("scan", None, &error);
                        (
                            None,
                            Some(if error.is::<crate::db::CatalogSourceChanged>() {
                                CatalogUpdateFailure::SourceChanged
                            } else if worker.cancelled.is_cancelled() {
                                CatalogUpdateFailure::Cancelled
                            } else {
                                CatalogUpdateFailure::FetchFailed
                            }),
                        )
                    }
                };
                let settled = handler
                    .favorite_sync_runtime
                    .settle_external_catalog_operation(&worker, &handler.db, failure, inventory.as_ref())
                    .or_else(|error| {
                        worker.report_failure("settlement", None, &error);
                        worker.abort(if error.is::<crate::db::CatalogSourceChanged>() {
                            CatalogUpdateFailure::SourceChanged
                        } else {
                            CatalogUpdateFailure::PublishFailed
                        })
                    });
                match worker.take_library_changes() {
                    Ok(changed) => handler.publish_library_member_changes(changed).await,
                    Err(error) => worker.report_failure("subscriber_publication", None, &error),
                }
                match settled {
                    Ok(view) => {
                        tracing::info!(operation_id = %view.operation_id, phase = ?view.phase,
                            failure = ?view.failure, obtained = view.counts.obtained,
                            failed = view.counts.failed, "External catalog update settled");
                        handler.publish_catalog_scope(&worker, None);
                        handler.publish_catalog_view(&worker, view);
                    }
                    Err(error) => worker.report_failure("abort", None, &error),
                }
                // Keep acquisition in this registered task, after the catalog is
                // available and its operation has settled. No metadata requeue.
                if !worker.cancelled.is_cancelled()
                    && let CatalogOperationSource::External { root, .. } = &worker.source
                    && let Err(error) = handler
                        .repair_library_cover_files(root, true, Some(&worker.cancelled), None)
                        .await
                {
                    worker.report_work_failure("artwork_repair", None, &error);
                }
            }) {
                let view = operation.abort(CatalogUpdateFailure::Cancelled)?;
                self.publish_catalog_view(&operation, view);
                return Err(error);
            }
        }
        operation.view()
    }
    #[tracing::instrument(name = "diagnostic_context", skip_all, fields(operation_id = %op.diagnostic_id(), music_id = %resource.music_id, instance_id = %resource.instance_id, stage = "metadata"))]
    async fn extract_external_metadata(
        &self,
        op: &CatalogOperation,
        resource: crate::db::ExternalResource,
        name: String,
        observed: Option<super::ExternalVersion>,
        cancelled: &CancellationToken,
        #[cfg(test)] observer: Option<Arc<super::tests::ExtractionObserver>>,
    ) -> Result<(lianyin_media::metadata::ExternalMusicMetadata, super::ExternalVersion)> {
        let instance = resource.instance_id;
        let revision = resource.revision;
        let was_available = self
            .db
            .external_resource(instance)?
            .is_some_and(|current| current.revision == revision);
        let result = async {
        let _permit = tokio::select! {
            biased;
            _ = cancelled.cancelled() => anyhow::bail!("external extraction cancelled"),
            permit = self.catalog_permit(op) => permit?,
        };
        // Opening the target has no blocking owner yet and can be dropped.
        let target = tokio::select! {
            biased;
            _ = cancelled.cancelled() => anyhow::bail!("external extraction cancelled"),
            target = ExternalReadTarget::open_with_observation(
                &self.db, resource.music_id, resource.instance_id, Default::default(), Some(resource.revision), observed
            ) => target?,
        };
        let size = target.file_size;
        let version = target.version.clone();
        let workers = SourceWorkerTasks::default();
        // Retain the permit until the blocking scraper and reader workers exit.
        let reader =
            HttpRangeReader::new_external(self.db.clone(), target, cancelled.clone(), Some(&workers), false).await;
        let extracted = self
            .finish_external_extraction(
                cancelled,
                reader,
                workers,
                name,
                size,
                #[cfg(test)]
                observer,
            )
            .await?;
        Ok((extracted, version))
        }.await;
        if was_available && result.is_err() {
            op.record_library_changes(self.db.missing_external_library(instance, revision)?)?;
        }
        result
    }

    #[tracing::instrument(name = "diagnostic_context", skip_all, fields(operation_id = %op.diagnostic_id(), item_key = %crate::favorite_sync::catalog_update::diagnostics::item_key(&entry.native_id), stage = "move_discovery"))]
    async fn extract_external_discovery(
        &self,
        op: &CatalogOperation,
        root: &str,
        revision: u64,
        entry: &ExternalEntry,
        cancelled: &CancellationToken,
        #[cfg(test)] observer: Option<Arc<super::tests::ExtractionObserver>>,
    ) -> Result<(lianyin_media::metadata::ExternalMusicMetadata, super::ExternalVersion)> {
        let _permit = tokio::select! {
            biased;
            _ = cancelled.cancelled() => anyhow::bail!("external extraction cancelled"),
            permit = self.catalog_permit(op) => permit?,
        };
        let target = tokio::select! {
            biased;
            _ = cancelled.cancelled() => anyhow::bail!("external extraction cancelled"),
            target = ExternalSourceRead::open(&self.db, root, revision, &entry.native_id) => target?,
        };
        let size = target.file_size;
        let version = target.version.clone();
        let workers = SourceWorkerTasks::default();
        let reader =
            HttpRangeReader::new_external_discovery(self.db.clone(), target, cancelled.clone(), &workers).await;
        let extracted = self
            .finish_external_extraction(
                cancelled,
                reader,
                workers,
                entry.music.meta.file_name.clone(),
                size,
                #[cfg(test)]
                observer,
            )
            .await?;
        Ok((extracted, version))
    }

    async fn finish_external_extraction(
        &self,
        cancelled: &CancellationToken,
        reader: std::io::Result<HttpRangeReader>,
        workers: SourceWorkerTasks,
        name: String,
        size: u64,
        #[cfg(test)] observer: Option<Arc<super::tests::ExtractionObserver>>,
    ) -> Result<lianyin_media::metadata::ExternalMusicMetadata> {
        let capture_cover = self
            .db
            .get_backend_settings()
            .is_ok_and(|settings| settings.automatic_auxiliary_fetch);
        let result = match reader {
            Err(error) => Err(error.into()),
            Ok(reader) => {
                let cancel = reader.cancel_handle();
                #[cfg(test)]
                let extraction_observer = observer.clone();
                let span = tracing::Span::current();
                let mut task = tokio::task::spawn_blocking(move || {
                    let _entered = span.enter();
                    #[cfg(test)]
                    if let Some(observer) = &extraction_observer {
                        observer.started.notify_one();
                    }
                    let result = lianyin_media::metadata::scrape_external_music_metadata(
                        Box::new(reader),
                        name,
                        size,
                        capture_cover,
                    );
                    #[cfg(test)]
                    if let Some(observer) = extraction_observer {
                        observer.extracted.notify_one();
                        let _ = observer.release.lock().unwrap().recv();
                        observer.exited.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    result
                });
                tokio::select! {
                    result = &mut task => result.context("external extraction worker failed").and_then(|result| result),
                    _ = cancelled.cancelled() => {
                        cancel.cancel(DirectReadReaderCancelReason::Stop);
                        let _ = task.await;
                        Err(anyhow::anyhow!("external extraction cancelled"))
                    }
                }
            }
        };
        workers.join(true).await;
        #[cfg(test)]
        if let Some(observer) = observer {
            observer
                .reader_workers_joined
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        ensure!(!cancelled.is_cancelled(), "external extraction cancelled");
        result
    }

    #[tracing::instrument(name = "diagnostic_context", skip_all, fields(operation_id = %op.diagnostic_id(), stage = "external_scan"))]
    async fn run_external_catalog(
        &self,
        op: &Arc<CatalogOperation>,
        #[cfg(test)] observer: Option<Arc<super::tests::ExtractionObserver>>,
    ) -> Result<Option<HashSet<String>>> {
        let CatalogOperationSource::External { root, revision } = &op.source else {
            anyhow::bail!("external operation required")
        };
        let config = self
            .db
            .external_source_config(root)?
            .context("external library unavailable")?;
        let retained_inventory = op.retained_inventory()?;
        let mut inventory = match &retained_inventory {
            RetainedInventory::External(seen) => seen.as_ref().clone(),
            _ => HashSet::new(),
        };
        let mut enumerated = true;
        let mut moves = ExternalMoveIndex::load(&self.db, root)?;
        let mut full_root = true;
        match config.connection.kind {
            ExternalSourceKind::Navidrome => {
                // search3 supplies mutable offsets, not a stable continuation.
                // A retry re-enumerates the source; already admitted rows remain.
                let mut offset = 0;
                inventory.clear();

                loop {
                    let page = self
                        .catalog_request(op, async {
                            Ok(super::navidrome::page(&config.connection, root, offset).await?)
                        })
                        .await;
                    let page = match page {
                        Ok(page) => page,
                        Err(error) => {
                            enumerated = false;
                            op.report_work_failure("navidrome_page", None, &error);
                            op.record_failure(CatalogFailedWork::WholeTarget, 1)?;
                            break;
                        }
                    };
                    if page.is_empty() {
                        break;
                    }
                    ensure!(
                        page.iter().all(|e| inventory.insert(e.native_id.clone())),
                        "external pagination did not advance"
                    );
                    offset += page.len();
                    self.apply_navidrome_entries(op, root, *revision, &page, &mut moves)
                        .await?;
                    // A short page is not an end marker; only a legal empty page finishes traversal.
                }
            }
            ExternalSourceKind::WebDav => {
                (enumerated, full_root) = self
                    .run_webdav_catalog(
                        op,
                        root,
                        *revision,
                        &config.connection,
                        &mut inventory,
                        &mut moves,
                        #[cfg(test)]
                        observer.clone(),
                    )
                    .await?;
            }
        }
        let already_reconciled = !full_root && matches!(retained_inventory, RetainedInventory::Reconciled);
        // A successful retry of a child cannot certify an incomplete parent
        // listing. Individual complete directories already settle in place.
        let enumerated = (enumerated && full_root) || already_reconciled;
        op.change(|state| {
            state.view.enumeration_complete = enumerated;
            if !enumerated {
                state.inventory = RetainedInventory::External(Arc::new(inventory.clone()));
            }
            Ok(())
        })?;
        if enumerated && !already_reconciled {
            // Enumeration and tag extraction can settle independently. Only
            // old locations with failed move evidence need to stay eligible.
            moves.exclude_unconfirmed_from_removal(&mut inventory);
        }
        Ok((enumerated && !already_reconciled).then_some(inventory))
    }
    async fn apply_navidrome_entries(
        &self,
        op: &CatalogOperation,
        root: &str,
        revision: u64,
        entries: &[ExternalEntry],
        moves: &mut ExternalMoveIndex,
    ) -> Result<()> {
        ensure!(!op.cancelled.is_cancelled(), "external update cancelled");
        let mut refreshed = entries.to_vec();
        // Names-only discovery does not supersede a previous byte observation.
        // Refresh known versions through the existing update owner before the
        // reader's strict pin check; new files still enter the catalog first.
        let config = self
            .db
            .external_source_config(root)?
            .context("external library unavailable")?;
        let mut failed = HashSet::new();
        let mut moved_music_ids = HashSet::new();
        for entry in &mut refreshed {
            if let Some(id) = self.db.external_instance_for_native(root, &entry.native_id)? {
                if let Some(resource) = self
                    .db
                    .external_resource_for_refresh(id)?
                    .filter(|resource| resource.version.etag.is_some() || resource.version.last_modified.is_some())
                {
                    match self
                        .catalog_request(op, async {
                            ExternalReadTarget::observe(&config.connection, &entry.native_id).await
                        })
                        .await
                    {
                        Ok(version) => entry.version = version,
                        Err(error) => {
                            op.report_work_failure("observe_version", Some(&entry.native_id), &error);
                            if matches!(
                                error.downcast_ref::<super::ExternalSourceError>(),
                                Some(super::ExternalSourceError::Missing)
                            ) {
                                op.commit_prepared(|| {
                                    op.record_library_changes(self.db.mark_external_missing(
                                        id,
                                        resource.revision,
                                        &resource.version,
                                    )?)
                                })?;
                            }
                            failed.insert(entry.native_id.clone());
                            op.record_failure(CatalogFailedWork::WholeTarget, 1)?;
                        }
                    }
                }
                if !failed.contains(&entry.native_id) {
                    moves.observed(id);
                }
            } else if !moves.is_empty() {
                let candidates = moves.candidates(entry);
                let result = async {
                    if !candidates.is_empty() {
                        entry.version = self
                            .catalog_request(op, ExternalReadTarget::observe(&config.connection, &entry.native_id))
                            .await?;
                    }
                    let missing = self.observe_external_move_sources(op, root, &candidates).await?;
                    self.commit_external_move(op, root, revision, moves, entry, missing)
                }
                .await;
                match result {
                    Ok(Some(id)) => {
                        moved_music_ids.insert(id);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        moves.preserve_unconfirmed(&candidates);
                        op.report_work_failure("move_discovery", Some(&entry.native_id), &error);
                        failed.insert(entry.native_id.clone());
                        op.record_failure(CatalogFailedWork::WholeTarget, 1)?;
                    }
                }
            }
        }
        refreshed.retain(|entry| !failed.contains(&entry.native_id));
        let entries = refreshed.as_slice();
        let admission = op.commit_prepared(|| {
            let admission = self.db.admit_external_entries(root, revision, entries)?;
            op.record_library_changes(admission.changed_libraries.iter().cloned())?;
            Ok(admission)
        })?;
        let resources = admission.resources;
        for library in admission.changed_libraries {
            self.publish_catalog_scope(op, Some(library));
        }
        self.publish_catalog_view(op, op.view()?);
        let mut descriptions = Vec::new();
        for (resource, entry) in resources.iter().zip(entries) {
            ensure!(!op.cancelled.is_cancelled(), "external update cancelled");
            let mut metadata = CatalogMetadata::from(&entry.music);
            metadata.meta.id = resource.music_id.clone();
            descriptions.push((resource.clone(), metadata));
        }
        self.commit_external_metadata(op, root, revision, &descriptions, false, moved_music_ids)
            .await
    }

    async fn commit_external_metadata(
        &self,
        op: &CatalogOperation,
        root: &str,
        revision: u64,
        descriptions: &[(crate::db::ExternalResource, CatalogMetadata)],
        file: bool,
        moved_music_ids: HashSet<lianyin_share::structs::music::MusicId>,
    ) -> Result<()> {
        let (mut result, view) = op.commit_prepared(|| {
            let mut result = self.db.external_metadata_page(root, revision, descriptions, file)?;
            let view = op.change(|state| {
                state.view.counts.obtained += descriptions.len();
                state.view.differences = std::mem::take(&mut result.differences);
                state.view.phase = if state.view.differences.is_empty() {
                    CatalogUpdatePhase::Fetching
                } else {
                    CatalogUpdatePhase::Reviewing
                };
                Ok(())
            })?;
            Ok((result, view))
        })?;
        for id in moved_music_ids {
            if let Some(music) = self.db.get_music_file_detail(&id)?
                && !result.updated_metas.iter().any(|meta| meta.id == music.meta.id)
            {
                // Identical tags still need to publish the new resource observation.
                result.updated_metas.push(music.meta);
            }
        }
        ensure!(
            self.scrape_scheduler
                .publish_metadata_updated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                    metas: result.updated_metas,
                    redirects: result.redirects,
                    ..Default::default()
                })
                .await,
            "external metadata publication failed"
        );
        if op.cancelled.is_cancelled() {
            return Ok(());
        }
        if view.phase == CatalogUpdatePhase::Reviewing {
            self.apply_catalog_policy(op).await?;
            op.wait_for_review().await?;
        } else if !file {
            // The WebDAV directory/file coordinator coalesces ongoing progress.
            self.publish_catalog_view(op, view);
        }
        Ok(())
    }
}
