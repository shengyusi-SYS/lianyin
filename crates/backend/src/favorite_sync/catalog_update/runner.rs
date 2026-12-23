use std::{
    collections::{HashMap, HashSet, VecDeque},
    future::Future,
    sync::Arc,
};

use anyhow::{Context, Result, anyhow, ensure};
use lianyin_share::structs::{
    catalog_metadata::{CatalogUpdateFailure, CatalogUpdatePhase, CatalogUpdateTarget, CatalogUpdateView},
    emit::{EmitSenderTrait, Emt, FavoriteContentUpdateKind, FavoritedContentUpdatedMsg, MusicMetadataUpdatedMsg},
    invoke::{
        CancelCatalogUpdateInvoke, CancelCatalogUpdateReturn, DecideCatalogUpdateInvoke, GetCatalogUpdateInvoke,
        ListCatalogUpdatesInvoke, ListCatalogUpdatesReturn, ParentFilter, RetryCatalogUpdateInvoke,
        SetCatalogSubscriptionAutoUpdateInvoke, StartCatalogUpdateInvoke,
    },
    music::MusicId,
    music_list::{SortField, SortOrder},
    musiclist_display::MusicListDisplayMeta,
    permission::Permissions,
    query::GetLibraryMusicsQuery,
    request::{
        BatchCheckMusiclistRevisionRequest, MusiclistRevisionCheckItem, SharedMusicSummary,
        SharedMusiclistSnapshotRequest, SharedMusiclistSnapshotResponse,
    },
    sharing::{ContentSyncState, FavoritedSyncMetaDto, SharedContentMode, SharedContentType},
};

use crate::{
    db::{
        CatalogSourceChanged,
        sqlite_store::{FavoritedMusiclistSnapshotInput, GuardedFavoriteSnapshotPersist},
    },
    endpoint_client::SharedReadRequestError,
    endpoint_server::RequestKind,
    favorite_sync::{
        runner::{RevisionCheckDecision, apply_revision_check_outcome},
        snapshot::{parse_remote_snapshot_track_ids, track_resolution_summary},
    },
    handler::{
        Handler,
        remote_music::{library_detail, library_summary, map_available_summaries, unique_music_ids_preserving_order},
    },
};

use super::{
    CatalogDecisionRequest, CatalogFailedWork, CatalogOperation, CatalogOperationSource, CatalogReviewChanged,
};

impl CatalogOperation {
    fn request_kind(&self) -> RequestKind {
        if self.background || matches!(self.source, CatalogOperationSource::ZoneExact { .. }) {
            RequestKind::BackgroundSync
        } else {
            RequestKind::UserDirectedRead
        }
    }
}

impl Handler {
    pub async fn list_catalog_updates(&self, _: ListCatalogUpdatesInvoke) -> Result<ListCatalogUpdatesReturn> {
        self.favorite_sync_runtime
            .catalog_operations()?
            .into_iter()
            .map(|operation| operation.view())
            .collect()
    }

    /// Target entry points may reopen the current operation; this is not a start.
    pub async fn get_catalog_update(&self, params: GetCatalogUpdateInvoke) -> Result<Option<CatalogUpdateView>> {
        let exists = match &params.target {
            CatalogUpdateTarget::Library(id) => !self
                .db
                .get_list_library(Some(vec![id.clone()]), &ParentFilter::Any)?
                .is_empty(),
            CatalogUpdateTarget::Musiclist(id) => self.db.get_music_list(id)?.is_some(),
            CatalogUpdateTarget::ZoneExact { target, .. } => {
                self.ensure_local_zone_catalog_target(target)?;
                true
            }
        };
        if !exists {
            return Ok(None);
        }
        let view = self.favorite_sync_runtime.latest_catalog_view(&params.target)?;
        if let Some(view) = &view
            && let Some(operation) = self.favorite_sync_runtime.catalog_operation(&view.operation_id)?
            && let CatalogOperationSource::Peer(previous) = &operation.source
            && let Some(current) = self.db.get_catalog_update_source(&params.target)?
            && current.updated_at != previous.updated_at
            && super::terminal(view.phase)
        {
            return Ok(None);
        }
        Ok(view)
    }

    pub(crate) fn begin_initial_catalog_library_update(&self, library_id: &str) -> Result<CatalogUpdateView> {
        self.start_catalog_update_internal(
            CatalogUpdateTarget::Library(library_id.to_string()),
            uuid::Uuid::now_v7().to_string(),
            false,
        )
    }

    pub(crate) fn cancel_catalog_updates_for_target(&self, target: &CatalogUpdateTarget) -> Result<()> {
        for view in self.favorite_sync_runtime.cancel_catalog_target(target)? {
            if self.emit_sender.try_emit(Emt::CatalogUpdateChanged(view)).is_err() {
                tracing::debug!("catalog consumer closed while target was retired");
            }
        }
        Ok(())
    }

    pub(crate) fn settle_catalog_transport_failure(
        &self,
        runtime: &Arc<crate::endpoint_server::EndpointServer>,
        observation: &iroh_h3_client::ConnectionSnapshot,
    ) -> Result<bool> {
        let current = || {
            self.endpoint().is_some_and(|endpoint| Arc::ptr_eq(&endpoint, runtime))
                && runtime.current_setup_failure(observation)
        };
        for view in
            self.favorite_sync_runtime
                .cancel_catalog_endpoint_if(&observation.peer_id.to_string(), &self.db, |op| {
                    let eligible = current()
                        && op
                            .transport_failure_floor
                            .get()
                            .is_some_and(|floor| observation.entry_id > *floor);
                    tracing::trace!(entry_id = observation.entry_id, floor = ?op.transport_failure_floor.get(), eligible, "catalog transport failure checked");
                    eligible
                })?
        {
            let _ = self.emit_sender.try_emit(Emt::CatalogUpdateChanged(view));
        }
        let can_expire = current()
            && !self
                .favorite_sync_runtime
                .has_active_catalog_endpoint(&observation.peer_id.to_string());
        tracing::trace!(
            entry_id = observation.entry_id,
            can_expire,
            "catalog transport failure settled"
        );
        Ok(can_expire)
    }

    #[cfg(test)]
    pub(crate) fn cancel_catalog_updates_for_endpoint(&self, endpoint_id: &str) -> Result<()> {
        for view in self
            .favorite_sync_runtime
            .cancel_catalog_endpoint(endpoint_id, &self.db)?
        {
            if self.emit_sender.try_emit(Emt::CatalogUpdateChanged(view)).is_err() {
                tracing::debug!("catalog consumer closed after source became unavailable");
            }
        }
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    pub async fn start_catalog_update(&self, params: StartCatalogUpdateInvoke) -> Result<CatalogUpdateView> {
        self.start_catalog_update_internal(params.target, params.request_id, false)
    }

    pub(crate) fn start_catalog_update_internal(
        &self,
        target: CatalogUpdateTarget,
        request_id: String,
        background: bool,
    ) -> Result<CatalogUpdateView> {
        self.start_catalog_update_with_snapshot(target, request_id, background, None)
    }

    #[tracing::instrument(skip_all)]
    pub async fn retry_catalog_update(&self, params: RetryCatalogUpdateInvoke) -> Result<CatalogUpdateView> {
        let previous = self
            .favorite_sync_runtime
            .catalog_operation(&params.operation_id)?
            .context("catalog retry expired; start a full update")?;
        self.start_catalog_update_work(
            previous.view()?.target,
            params.request_id,
            false,
            None,
            Some(&params.operation_id),
        )
    }

    pub(crate) fn start_catalog_update_with_snapshot(
        &self,
        target: CatalogUpdateTarget,
        request_id: String,
        background: bool,
        initial_snapshot: Option<SharedMusiclistSnapshotResponse>,
    ) -> Result<CatalogUpdateView> {
        self.start_catalog_update_work(target, request_id, background, initial_snapshot, None)
    }

    pub(crate) fn start_catalog_update_work(
        &self,
        target: CatalogUpdateTarget,
        request_id: String,
        background: bool,
        initial_snapshot: Option<SharedMusiclistSnapshotResponse>,
        retry_of: Option<&str>,
    ) -> Result<CatalogUpdateView> {
        if let CatalogUpdateTarget::ZoneExact {
            target: zone,
            source_endpoint_id,
        } = &target
        {
            let previous = if let Some(id) = retry_of {
                self.favorite_sync_runtime.catalog_operation(id)?
            } else {
                self.favorite_sync_runtime
                    .latest_catalog_view(&target)?
                    .map(|view| self.favorite_sync_runtime.catalog_operation(&view.operation_id))
                    .transpose()?
                    .flatten()
            }
            .context("exact catalog scope is no longer retained; refresh the Zone view")?;
            let CatalogOperationSource::ZoneExact { requested_ids, .. } = &previous.source else {
                anyhow::bail!("exact catalog source required");
            };
            return self
                .start_zone_exact_catalog_operation(
                    zone.clone(),
                    *source_endpoint_id,
                    requested_ids.clone(),
                    request_id,
                    background,
                    retry_of,
                )?
                .0
                .view();
        }
        if let CatalogUpdateTarget::Library(root) = &target {
            if self.db.external_root_revision(root)?.is_some() {
                return self.start_external_catalog_update(root, request_id, background, retry_of);
            }
        }
        let source = self
            .db
            .get_catalog_update_source(&target)?
            .ok_or(CatalogSourceChanged)?;
        if background {
            ensure!(
                source.mode == SharedContentMode::Favorited && source.auto_update,
                "automatic catalog update is disabled"
            );
        }
        ensure!(
            source.source_state != lianyin_share::structs::sharing::FavoriteSourceState::SourceDeleted,
            "subscription source was deleted"
        );
        let transport_runtime = self.endpoint_or_err()?;
        let source_peer = source.origin_endpoint_id.parse::<iroh::EndpointId>()?;
        let transport_floor = transport_runtime.transport.snapshot(source_peer).map_or(0, |snapshot| {
            if matches!(snapshot.state, iroh_h3_client::ConnectionState::Connecting) {
                snapshot.entry_id.saturating_sub(1)
            } else {
                snapshot.entry_id
            }
        });
        self.check_permission(&source.origin_endpoint_id, Permissions::LIB_READ_META)?;
        let display_name = match &target {
            CatalogUpdateTarget::ZoneExact { .. } => anyhow::bail!("Zone metadata is not a subscription"),
            CatalogUpdateTarget::Library(id) => {
                self.db
                    .get_list_library(Some(vec![id.clone()]), &ParentFilter::Any)?
                    .into_iter()
                    .next()
                    .context("catalog library disappeared")?
                    .meta
                    .name
            }
            CatalogUpdateTarget::Musiclist(id) => {
                self.db
                    .get_music_list(id)?
                    .context("catalog musiclist disappeared")?
                    .name
            }
        };
        let (operation, created) = self.favorite_sync_runtime.begin_catalog_update(
            target.clone(),
            display_name,
            source.clone(),
            request_id,
            background,
            self.db.get_backend_settings()?.catalog_update_policy,
            retry_of,
        )?;
        if created {
            let _ = operation.transport_failure_floor.set(transport_floor);
            transport_runtime.schedule_catalog_failure_check(source_peer);
            if let Err(error) = operation.commit_prepared(|| self.db.mark_catalog_update_attempt(&target, &source)) {
                operation.abort(CatalogUpdateFailure::SourceChanged)?;
                return Err(error);
            }
            let handler = self.clone();
            let worker = operation.clone();
            if let Err(error) = self.favorite_sync_runtime.spawn_catalog_task(&operation, async move {
                handler.run_catalog_operation(worker, initial_snapshot).await;
            }) {
                operation.abort(CatalogUpdateFailure::Cancelled)?;
                return Err(error);
            }
        }
        operation.view()
    }

    #[tracing::instrument(skip_all)]
    pub async fn decide_catalog_update(&self, params: DecideCatalogUpdateInvoke) -> Result<CatalogUpdateView> {
        let operation = self
            .favorite_sync_runtime
            .catalog_operation(&params.operation_id)?
            .context("catalog operation no longer exists")?;
        if let Some(endpoint_id) = operation.source.endpoint_id()
            && self.check_permission(endpoint_id, Permissions::LIB_READ_META).is_err()
        {
            let aborted = operation.abort(CatalogUpdateFailure::SourceChanged)?;
            self.publish_catalog_view(&operation, aborted.clone());
            return Ok(aborted);
        }
        let affected: HashSet<_> = operation
            .view()?
            .differences
            .into_iter()
            .map(|difference| difference.music_id)
            .collect();
        let (view, stale) = self
            .apply_catalog_decision(
                &operation,
                CatalogDecisionRequest::Explicit {
                    revision: params.view_revision,
                    decision: &params.decision,
                },
            )
            .await?
            .context("catalog review has no decision")?;
        // The submitted decision has already committed. A different operation's
        // refresh failure must not turn that success into an apparent rollback.
        if let Err(error) = self
            .recheck_related_catalog_reviews(&params.operation_id, &affected)
            .await
        {
            tracing::warn!(error = %error, "related catalog review refresh failed");
        }
        ensure!(!stale, CatalogReviewChanged);
        Ok(view)
    }

    async fn recheck_related_catalog_reviews(&self, decided: &str, affected: &HashSet<MusicId>) -> Result<()> {
        for operation in self.favorite_sync_runtime.catalog_operations()? {
            let view = operation.view()?;
            if view.operation_id == decided
                || view.phase != CatalogUpdatePhase::Reviewing
                || !view
                    .differences
                    .iter()
                    .any(|difference| affected.contains(&difference.music_id))
            {
                continue;
            }
            if let Some(endpoint_id) = operation.source.endpoint_id()
                && self.check_permission(endpoint_id, Permissions::LIB_READ_META).is_err()
            {
                let aborted = operation.abort(CatalogUpdateFailure::SourceChanged)?;
                self.publish_catalog_view(&operation, aborted);
                continue;
            }
            if let Err(error) = self
                .apply_catalog_decision(&operation, CatalogDecisionRequest::Recheck)
                .await
            {
                tracing::warn!(error = %error, "catalog review refresh failed");
            }
        }
        Ok(())
    }

    async fn apply_catalog_decision(
        &self,
        operation: &CatalogOperation,
        request: CatalogDecisionRequest<'_>,
    ) -> Result<Option<(CatalogUpdateView, bool)>> {
        let committed = operation.decide(request, |view, decision| match &operation.source {
            CatalogOperationSource::ZoneExact { endpoint_id, .. } => {
                let CatalogUpdateTarget::ZoneExact { target, .. } = &view.target else {
                    anyhow::bail!("exact catalog target required");
                };
                self.ensure_local_zone_catalog_target(target)?;
                self.check_permission(endpoint_id, Permissions::LIB_READ_META)?;
                self.db
                    .decide_exact_catalog_update_page(endpoint_id, &view.differences, decision)
            }
            CatalogOperationSource::Peer(source) => {
                self.db
                    .decide_catalog_update_page(&view.target, source, &view.differences, decision)
            }
            CatalogOperationSource::External { root, revision } => {
                self.db
                    .decide_external_metadata(root, *revision, &view.differences, decision)
            }
        });
        let (view, committed) = match committed {
            Ok(Some(result)) => result,
            Ok(None) => return Ok(None),
            Err(error)
                if error.is::<CatalogSourceChanged>()
                    || matches!(
                        error.downcast_ref::<lianyin_share::structs::zone_control::ZoneAccessError>(),
                        Some(lianyin_share::structs::zone_control::ZoneAccessError::ZoneGone)
                    ) =>
            {
                let aborted = operation.abort(CatalogUpdateFailure::SourceChanged)?;
                self.publish_catalog_view(operation, aborted.clone());
                return Ok(Some((aborted, false)));
            }
            Err(error) => return Err(error),
        };
        if !self
            .scrape_scheduler
            .publish_metadata_updated(MusicMetadataUpdatedMsg {
                metas: committed.updated_metas,
                redirects: committed.redirects,
                ..Default::default()
            })
            .await
        {
            let aborted = operation.abort(CatalogUpdateFailure::PublishFailed)?;
            self.publish_catalog_view(operation, aborted.clone());
            return Ok(Some((aborted, false)));
        }
        operation.wake();
        self.publish_catalog_view(operation, view.clone());
        Ok(Some((view, committed.stale)))
    }

    pub(crate) async fn apply_catalog_policy(&self, operation: &CatalogOperation) -> Result<CatalogUpdateView> {
        loop {
            let Some((view, stale)) = self
                .apply_catalog_decision(operation, CatalogDecisionRequest::Automatic)
                .await?
            else {
                let view = operation.view()?;
                self.publish_catalog_view(operation, view.clone());
                return Ok(view);
            };
            if !stale || view.phase != CatalogUpdatePhase::Reviewing {
                return Ok(view);
            }
            // Re-read the current operation policy under its lock next round;
            // a concurrent manual choice or cancellation must take effect.
            tokio::task::yield_now().await;
        }
    }

    pub async fn cancel_catalog_update(&self, params: CancelCatalogUpdateInvoke) -> Result<CancelCatalogUpdateReturn> {
        let Some(operation) = self.favorite_sync_runtime.catalog_operation(&params.operation_id)? else {
            return Ok(None);
        };
        let Some(view) = self
            .favorite_sync_runtime
            .stop_catalog_operation(&params.operation_id)?
        else {
            return Ok(None);
        };
        self.emit_catalog_view(&operation, view.clone());
        if matches!(&operation.source, CatalogOperationSource::External { .. }) {
            let handler = self.clone();
            tokio::spawn(async move { handler.publish_catalog_progress(&operation) });
        }
        Ok(Some(view))
    }

    pub async fn set_catalog_subscription_auto_update(
        &self,
        params: SetCatalogSubscriptionAutoUpdateInvoke,
    ) -> Result<()> {
        if let CatalogUpdateTarget::Library(root) = &params.target {
            if self.db.external_root_revision(root)?.is_some() {
                return self.db.set_external_auto_update(root, params.enabled);
            }
        }
        self.db
            .set_catalog_subscription_auto_update(&params.target, params.enabled)?;
        if let Err(error) = self.publish_catalog_subscription_state(&params.target) {
            tracing::debug!(error = %error, "saved subscription setting could not be published");
        }
        Ok(())
    }

    pub(crate) fn publish_catalog_subscription_state(&self, target: &CatalogUpdateTarget) -> Result<()> {
        self.publish_catalog_subscription_change(target, FavoriteContentUpdateKind::SyncMetaChanged)
    }

    pub(crate) fn publish_catalog_subscription_change(
        &self,
        target: &CatalogUpdateTarget,
        update_kind: FavoriteContentUpdateKind,
    ) -> Result<()> {
        let Some(source) = self.db.get_catalog_update_source(target)? else {
            return Ok(());
        };
        if source.mode != SharedContentMode::Favorited {
            return Ok(());
        }
        let (content_type, local_musiclist_id) = match target {
            CatalogUpdateTarget::ZoneExact { .. } => anyhow::bail!("Zone metadata is not a subscription"),
            CatalogUpdateTarget::Library(_) => (SharedContentType::Library, None),
            CatalogUpdateTarget::Musiclist(id) => (SharedContentType::Musiclist, Some(id.clone())),
        };
        if self
            .emit_sender
            .try_emit(Emt::FavoritedContentUpdated(FavoritedContentUpdatedMsg {
                update_kind,
                content_type,
                local_musiclist_id,
                origin_endpoint_id: source.origin_endpoint_id.clone(),
                origin_id: source.origin_id.clone(),
                favorite: None,
                sync_meta: FavoritedSyncMetaDto::from_source(&source),
                track_resolution: source.last_track_resolution.clone(),
            }))
            .is_err()
        {
            tracing::debug!("catalog subscription UI consumer is absent");
        }
        Ok(())
    }

    pub(crate) fn begin_automatic_catalog_update(&self, target: CatalogUpdateTarget) {
        if let CatalogUpdateTarget::Library(root) = &target {
            if self
                .db
                .external_source_config(root)
                .ok()
                .flatten()
                .is_some_and(|config| config.auto_update)
            {
                if let Err(error) =
                    self.start_external_catalog_update(root, uuid::Uuid::now_v7().to_string(), true, None)
                {
                    tracing::warn!(reason = %super::diagnostics::failure_reason(&error), "Automatic external update could not start");
                }
                return;
            }
        }
        let enabled = self
            .db
            .get_catalog_update_source(&target)
            .ok()
            .flatten()
            .is_some_and(|source| source.mode == SharedContentMode::Favorited && source.auto_update);
        if enabled {
            if let Err(error) = self.start_catalog_update_internal(target, uuid::Uuid::now_v7().to_string(), true) {
                tracing::debug!(error = %error, "automatic catalog update could not start");
            }
        }
    }

    pub(crate) fn publish_catalog_view(&self, operation: &CatalogOperation, view: CatalogUpdateView) {
        self.publish_catalog_progress(operation);
        self.emit_catalog_view(operation, view);
    }

    fn emit_catalog_view(&self, operation: &CatalogOperation, view: CatalogUpdateView) {
        if self.emit_sender.try_emit(Emt::CatalogUpdateChanged(view)).is_err() {
            tracing::debug!(operation_id = %operation.diagnostic_id(), "catalog UI consumer is absent");
        }
    }

    fn publish_catalog_progress(&self, operation: &CatalogOperation) {
        if let super::CatalogOperationSource::External { root, .. } = &operation.source
            && let Err(error) = self.publish_external_scan_progress(root)
        {
            tracing::warn!(%error, library_id = root, "external library statistics refresh failed");
        }
    }

    pub(crate) fn publish_catalog_scope(&self, operation: &CatalogOperation, library_id: Option<String>) {
        if self
            .emit_sender
            .try_emit(Emt::CatalogScopeChanged(
                lianyin_share::structs::emit::CatalogScopeChangedMsg {
                    library_id,
                    ..Default::default()
                },
            ))
            .is_err()
        {
            tracing::debug!(operation_id = %operation.diagnostic_id(), "catalog scope UI consumer is absent");
        }
    }

    pub(crate) async fn catalog_request<T>(
        &self,
        operation: &CatalogOperation,
        request: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let permit = self.catalog_permit(operation).await?;
        let result = tokio::select! {
            biased;
            _ = operation.cancelled.cancelled() => Err(anyhow!("catalog update cancelled")),
            result = request => result,
        };
        drop(permit);
        result
    }

    // Work with blocking owners must retain this permit through cancellation
    // cleanup rather than putting that cleanup inside a droppable request.
    pub(crate) async fn catalog_permit(
        &self,
        operation: &CatalogOperation,
    ) -> Result<tokio::sync::OwnedSemaphorePermit> {
        let permit = tokio::select! {
            biased;
            _ = operation.cancelled.cancelled() => return Err(anyhow!("catalog update cancelled")),
            permit = self.favorite_sync_runtime.semaphore.clone().acquire_owned() => permit.context("catalog network gate closed")?,
        };
        Ok(permit)
    }

    #[tracing::instrument(name = "diagnostic_context", skip_all, fields(operation_id = %operation.diagnostic_id(), stage = "peer_update"))]
    pub(super) async fn run_catalog_operation(
        &self,
        operation: Arc<CatalogOperation>,
        initial_snapshot: Option<SharedMusiclistSnapshotResponse>,
    ) {
        let work = async {
            let target = operation.view()?.target;
            if let CatalogOperationSource::Peer(source) = &operation.source
                && source.mode == SharedContentMode::Favorited
            {
                let endpoint = self.endpoint_or_err()?;
                let api = endpoint.request_api();
                let content_type = match &target {
                    CatalogUpdateTarget::ZoneExact { .. } => anyhow::bail!("Zone metadata is not a subscription"),
                    CatalogUpdateTarget::Library(_) => SharedContentType::Library,
                    CatalogUpdateTarget::Musiclist(_) => SharedContentType::Musiclist,
                };
                self.catalog_request(
                    &operation,
                    api.subscribe_content(
                        &operation.source.peer()?.origin_endpoint_id,
                        content_type,
                        &operation.source.peer()?.origin_id,
                    ),
                )
                .await?;
                self.db
                    .confirm_catalog_subscription(&target, operation.source.peer()?)?;
                self.publish_catalog_subscription_state(&target)?;
            }
            match target {
                CatalogUpdateTarget::ZoneExact { .. } => self.update_zone_exact_catalog(&operation).await.map(|_| None),
                CatalogUpdateTarget::Library(_) => self.update_catalog_library(&operation).await,
                CatalogUpdateTarget::Musiclist(id) => self
                    .update_catalog_musiclist(&operation, &id, initial_snapshot)
                    .await
                    .map(|_| None),
            }
        };
        let result = tokio::select! {
            biased;
            _ = operation.cancelled.cancelled() => Err(anyhow!("catalog update cancelled")),
            result = work => result,
        };
        let (inventory, failure) = match result {
            Ok(inventory) => (inventory, None),
            Err(error) => {
                let failure = if error.is::<CatalogSourceChanged>() {
                    CatalogUpdateFailure::SourceChanged
                } else if operation.cancelled.is_cancelled() {
                    CatalogUpdateFailure::Cancelled
                } else {
                    CatalogUpdateFailure::FetchFailed
                };
                operation.report_work_failure("peer_update", None, &error);
                (None, Some(failure))
            }
        };
        let outcome = if matches!(operation.source, CatalogOperationSource::ZoneExact { .. }) {
            self.favorite_sync_runtime
                .settle_catalog_operation(&operation, &self.db, failure)
        } else {
            self.favorite_sync_runtime
                .settle_peer_catalog_operation(&operation, &self.db, failure, inventory.as_ref())
        };
        let outcome = outcome.or_else(|error| {
            tracing::warn!(error = %error, "catalog update could not persist its terminal state");
            operation.abort(if error.is::<CatalogSourceChanged>() {
                CatalogUpdateFailure::SourceChanged
            } else {
                CatalogUpdateFailure::PublishFailed
            })
        });
        match operation.take_library_changes() {
            Ok(changed) => self.publish_library_member_changes(changed).await,
            Err(error) => tracing::warn!(%error, "committed catalog subscriber publication unavailable"),
        }
        match outcome {
            Ok(view) => {
                tracing::info!(operation_id = %view.operation_id, phase = ?view.phase,
                    failure = ?view.failure, obtained = view.counts.obtained,
                    failed = view.counts.failed, "Peer catalog update settled");
                if view.phase == CatalogUpdatePhase::Finished
                    && let CatalogUpdateTarget::Library(id) = &view.target
                {
                    self.emit_sender
                        .catalog_scope_changed(lianyin_share::structs::emit::CatalogScopeChangedMsg {
                            library_id: Some(id.clone()),
                            ..Default::default()
                        })
                        .await;
                }
                if matches!(operation.source, CatalogOperationSource::Peer(_)) {
                    if let Err(error) = self.publish_catalog_subscription_state(&view.target) {
                        operation.report_failure("subscription_notification", None, &error);
                    }
                }
                let source_unavailable = view.failure == Some(CatalogUpdateFailure::SourceUnavailable);
                self.publish_catalog_view(&operation, view);
                // Ready may have arrived while this worker still owned its
                // terminal settlement. Recheck the existing owner after release.
                if source_unavailable
                    && let CatalogOperationSource::Peer(source) = &operation.source
                    && let Some(runtime) = self.endpoint()
                    && source
                        .origin_endpoint_id
                        .parse()
                        .is_ok_and(|peer| runtime.is_peer_connected(peer))
                {
                    if let Ok(peer) = source.origin_endpoint_id.parse() {
                        runtime.schedule_catalog_transport_work(peer);
                    }
                }
            }
            Err(error) => tracing::warn!(error = %error, "catalog update could not settle"),
        }
    }

    pub(super) async fn apply_catalog_page(
        &self,
        operation: &CatalogOperation,
        summaries: &[SharedMusicSummary],
    ) -> Result<(Vec<MusicId>, Vec<i64>)> {
        ensure!(!operation.cancelled.is_cancelled(), "catalog update cancelled");
        let target = operation.view()?.target;
        let (committed, view) = operation.commit_prepared(|| {
            let mut committed = match &operation.source {
                CatalogOperationSource::ZoneExact { endpoint_id, .. } => {
                    let CatalogUpdateTarget::ZoneExact { target, .. } = &target else {
                        anyhow::bail!("exact catalog target required");
                    };
                    self.ensure_local_zone_catalog_target(target)?;
                    self.check_permission(endpoint_id, Permissions::LIB_READ_META)?;
                    self.db.prepare_exact_catalog_update_page(endpoint_id, summaries)?
                }
                _ => self
                    .db
                    .prepare_catalog_update_page(&target, operation.source.peer()?, summaries)?,
            };
            if !committed.localization.stale_requested_ids.is_empty() {
                operation.report_incomplete(
                    "stale_peer_details",
                    &CatalogFailedWork::WholeTarget,
                    committed.localization.stale_requested_ids.len(),
                );
                operation.record_failure(
                    CatalogFailedWork::Details {
                        ids: committed.localization.stale_requested_ids.clone(),
                        name: operation.view()?.display_name,
                    },
                    committed.localization.stale_requested_ids.len(),
                )?;
            }
            let view = operation.change(|state| {
                state.view.counts.obtained += summaries.len();
                state.view.differences = std::mem::take(&mut committed.differences);
                state.view.phase = if state.view.differences.is_empty() {
                    CatalogUpdatePhase::Fetching
                } else {
                    CatalogUpdatePhase::Reviewing
                };
                Ok(())
            })?;
            if committed.library_members_changed
                && let CatalogUpdateTarget::Library(id) = &target
            {
                operation.record_library_changes([id.clone()])?;
            }
            Ok((committed, view))
        })?;
        if committed.library_members_changed {
            if let CatalogUpdateTarget::Library(library_id) = &target {
                self.publish_catalog_scope(operation, Some(library_id.clone()));
            }
        }
        let ids = committed.localization.local_music_ids;
        ensure!(
            self.scrape_scheduler
                .publish_metadata_updated(MusicMetadataUpdatedMsg {
                    metas: committed.localization.updated_metas,
                    redirects: committed.localization.identity_redirects,
                    ..Default::default()
                })
                .await,
            "catalog metadata publication failed"
        );
        ensure!(!operation.cancelled.is_cancelled(), "catalog update cancelled");
        if view.phase == CatalogUpdatePhase::Reviewing {
            self.apply_catalog_policy(operation).await?;
            // Network permits have already been released. Only this target
            // waits; playback and other subscriptions keep progressing.
            operation.wait_for_review().await?;
        } else {
            self.publish_catalog_view(operation, view);
        }
        ensure!(!operation.cancelled.is_cancelled(), "catalog update cancelled");
        Ok((ids, committed.position_links))
    }

    async fn update_catalog_library(
        &self,
        operation: &CatalogOperation,
    ) -> Result<Option<crate::db::CatalogLibraryInventory>> {
        use super::inventory::RetainedInventory;
        let endpoint = self.endpoint_or_err()?;
        let api = endpoint.request_api();
        let source = operation.source.peer()?;
        let origin = &source.origin_endpoint_id;
        let root_name = operation.view()?.display_name;
        let root_work = || {
            vec![
                CatalogFailedWork::Children {
                    library_id: source.origin_id.clone(),
                    name: root_name.clone(),
                },
                CatalogFailedWork::Pages {
                    library_id: source.origin_id.clone(),
                    name: root_name.clone(),
                    cursor: None,
                    sort_by: SortField::DateAdded,
                },
            ]
        };
        let full_root = operation
            .retry
            .as_ref()
            .is_none_or(|plan| matches!(plan.work.first(), Some(CatalogFailedWork::WholeTarget)));
        let prior = operation.retained_inventory()?;
        let mut seen = match &prior {
            RetainedInventory::Library(seen) if !full_root => seen.as_ref().clone(),
            _ => Default::default(),
        };
        let already_reconciled = !full_root && matches!(prior, RetainedInventory::Reconciled);
        let mut pending = VecDeque::from(match &operation.retry {
            Some(plan) if !matches!(plan.work.first(), Some(CatalogFailedWork::WholeTarget)) => plan.work.clone(),
            _ => root_work(),
        });
        let mut visited_children = HashSet::new();
        let mut visited_pages = HashSet::new();
        let mut legacy_order = false;
        // A retry contains every outstanding range of its finished predecessor.
        // Enumeration is complete only when none of those reads fail again.
        let mut enumerated = true;
        while let Some(work) = pending.pop_front() {
            match work {
                CatalogFailedWork::Children { library_id, name } => {
                    if !visited_children.insert(library_id.clone()) {
                        continue;
                    }
                    match self
                        .catalog_request(
                            operation,
                            api.get_catalog_library_children(origin, library_id.clone(), operation.request_kind()),
                        )
                        .await
                    {
                        Ok(children) => {
                            for child in children {
                                if child.stats.children_count != 0 {
                                    pending.push_back(CatalogFailedWork::Children {
                                        library_id: child.meta.id.clone(),
                                        name: child.meta.name.clone(),
                                    });
                                }
                                pending.push_back(CatalogFailedWork::Pages {
                                    library_id: child.meta.id,
                                    name: child.meta.name,
                                    cursor: None,
                                    sort_by: SortField::DateAdded,
                                });
                            }
                        }
                        Err(error) => {
                            enumerated = false;
                            self.record_catalog_failure(
                                operation,
                                CatalogFailedWork::Children { library_id, name },
                                1,
                                &error,
                            )?;
                        }
                    }
                }
                CatalogFailedWork::Pages {
                    library_id,
                    name,
                    mut cursor,
                    mut sort_by,
                } => {
                    if !visited_pages.insert(library_id.clone()) {
                        continue;
                    }
                    if cursor.is_none() && legacy_order {
                        sort_by = SortField::Title;
                    }
                    loop {
                        let page = match self
                            .catalog_request(
                                operation,
                                api.get_catalog_library_page(
                                    origin,
                                    GetLibraryMusicsQuery {
                                        personal: false,
                                        library_id: library_id.clone(),
                                        cursor: cursor.clone(),
                                        limit: 200,
                                        sort_by,
                                        sort_order: SortOrder::Asc,
                                        has_file: false,
                                        include_total: false,
                                    },
                                    operation.request_kind(),
                                ),
                            )
                            .await
                        {
                            Ok(page) => page,
                            Err(error)
                                if sort_by == SortField::DateAdded
                                    && cursor.is_none()
                                    && error
                                        .downcast_ref::<SharedReadRequestError>()
                                        .and_then(SharedReadRequestError::status_code)
                                        == Some(http::StatusCode::BAD_REQUEST) =>
                            {
                                // A released sharing peer may accept only the original view sorts.
                                // Pick one order before reading a range and keep it with the retry cursor.
                                legacy_order = true;
                                sort_by = SortField::Title;
                                continue;
                            }
                            Err(error) => {
                                enumerated = false;
                                self.record_catalog_failure(
                                    operation,
                                    CatalogFailedWork::Pages {
                                        library_id: library_id.clone(),
                                        name: name.clone(),
                                        cursor: cursor.clone(),
                                        sort_by,
                                    },
                                    1,
                                    &error,
                                )?;
                                break;
                            }
                        };
                        let requested = page.items.iter().map(|meta| meta.id.clone()).collect::<Vec<_>>();
                        let mut mapped = self.fetch_catalog_details(operation, &requested, &name).await?;
                        // Successfully read public page metadata remains useful even
                        // if details fail. The missing IDs are retained for retry.
                        let ordered = page
                            .items
                            .iter()
                            .map(|meta| library_summary(meta, mapped.remove(&meta.id)))
                            .collect::<Vec<_>>();
                        let (ids, links) = self.apply_catalog_page(operation, &ordered).await?;
                        seen.music_ids.extend(ids);
                        seen.position_links.extend(links);
                        if !page.has_more {
                            break;
                        }
                        cursor = page.next_cursor;
                    }
                }
                CatalogFailedWork::Details { ids, name } => {
                    let mut mapped = self.fetch_catalog_details(operation, &ids, &name).await?;
                    if mapped.is_empty() {
                        continue;
                    }
                    let CatalogUpdateTarget::Library(library) = operation.view()?.target else {
                        anyhow::bail!("expected a library update");
                    };
                    let admitted = self.db.catalog_retry_origins(&library, origin, &ids)?;
                    let ordered = ids
                        .iter()
                        .filter_map(|id| {
                            mapped
                                .remove(id)
                                .map(|detail| library_detail(detail, admitted.get(id).into_iter().flatten()))
                        })
                        .collect::<Vec<_>>();
                    let (ids, links) = self.apply_catalog_page(operation, &ordered).await?;
                    seen.music_ids.extend(ids);
                    seen.position_links.extend(links);
                }
                CatalogFailedWork::WholeTarget => unreachable!("whole target expanded before execution"),
                CatalogFailedWork::ExternalPath { .. } => anyhow::bail!("external retry work in peer operation"),
            }
        }
        operation.change(|state| {
            state.view.enumeration_complete = enumerated;
            if !enumerated {
                state.inventory = RetainedInventory::Library(Arc::new(seen.clone()));
            }
            Ok(())
        })?;
        Ok((enumerated && !already_reconciled).then_some(seen))
    }

    pub(super) async fn fetch_catalog_details(
        &self,
        operation: &CatalogOperation,
        requested: &[MusicId],
        name: &str,
    ) -> Result<HashMap<MusicId, SharedMusicSummary>> {
        if requested.is_empty() {
            return Ok(HashMap::new());
        }
        let endpoint = self.endpoint_or_err()?;
        let api = endpoint.request_api();
        let result = self
            .catalog_request(
                operation,
                api.get_catalog_metadata_by_ids(
                    operation.source.endpoint_id().context("catalog source is not a peer")?,
                    requested.to_vec(),
                    operation.request_kind(),
                ),
            )
            .await;
        let mapped = match result.and_then(|summaries| map_available_summaries(requested, &summaries)) {
            Ok(mapped) => mapped,
            Err(error) => {
                self.record_catalog_failure(
                    operation,
                    CatalogFailedWork::Details {
                        ids: requested.to_vec(),
                        name: name.to_string(),
                    },
                    requested.len(),
                    &error,
                )?;
                return Ok(HashMap::new());
            }
        };
        let missing = requested
            .iter()
            .filter(|id| !mapped.contains_key(*id))
            .cloned()
            .collect::<Vec<_>>();
        if !missing.is_empty() {
            let count = missing.len();
            operation.report_incomplete("missing_peer_details", &CatalogFailedWork::WholeTarget, count);
            operation.record_failure(
                CatalogFailedWork::Details {
                    ids: missing,
                    name: name.to_string(),
                },
                count,
            )?;
        }
        Ok(mapped)
    }

    fn record_catalog_failure(
        &self,
        operation: &CatalogOperation,
        work: CatalogFailedWork,
        count: usize,
        error: &anyhow::Error,
    ) -> Result<()> {
        ensure!(!operation.cancelled.is_cancelled(), "catalog update cancelled");
        let (stage, item) = match &work {
            CatalogFailedWork::Children { library_id, .. } => ("peer_children", Some(library_id.as_str())),
            CatalogFailedWork::Pages { library_id, .. } => ("peer_page", Some(library_id.as_str())),
            _ => ("peer_details", None),
        };
        operation.report_work_failure(stage, item, error);
        operation.record_failure(work, count)
    }

    async fn update_catalog_musiclist(
        &self,
        operation: &CatalogOperation,
        local_id: &str,
        initial_snapshot: Option<SharedMusiclistSnapshotResponse>,
    ) -> Result<()> {
        let endpoint = self.endpoint_or_err()?;
        let api = endpoint.request_api();
        let mut local = self
            .db
            .get_music_list(local_id)?
            .context("catalog musiclist disappeared")?;
        let mut source = self
            .db
            .get_catalog_update_source(&CatalogUpdateTarget::Musiclist(local_id.to_string()))?
            .ok_or(CatalogSourceChanged)?;
        let snapshot = if let Some(snapshot) = initial_snapshot {
            ensure!(
                snapshot.musiclist.music_list.id == source.origin_id,
                "initial catalog snapshot target changed"
            );
            snapshot
        } else {
            let check = BatchCheckMusiclistRevisionRequest {
                items: vec![MusiclistRevisionCheckItem {
                    musiclist_id: source.origin_id.clone(),
                }],
            };
            let response = self
                .catalog_request(operation, async {
                    if operation.background {
                        api.batch_check_musiclist_revisions_background(&source.origin_endpoint_id, check)
                            .await
                    } else {
                        api.batch_check_musiclist_revisions_manual(&source.origin_endpoint_id, check)
                            .await
                    }
                })
                .await?;
            let outcome = response
                .results
                .into_iter()
                .find(|result| result.musiclist_id == source.origin_id)
                .context("catalog revision check omitted the requested musiclist")?;
            let revision = match apply_revision_check_outcome(&mut source, outcome.outcome, chrono::Utc::now()) {
                RevisionCheckDecision::Continue { revision_id } => revision_id,
                RevisionCheckDecision::Finish => {
                    self.persist_and_emit_favorite_sync_meta_changed(&mut local, source, operation.source.peer()?)
                        .await?;
                    return Err(anyhow!("catalog source is unavailable"));
                }
            };
            if let Some(plan) = &operation.retry {
                ensure!(
                    plan.musiclist_revision.as_deref() == Some(revision.as_str()),
                    CatalogSourceChanged
                );
            }
            let request = SharedMusiclistSnapshotRequest {
                musiclist_id: source.origin_id.clone(),
                expected_revision_id: Some(revision.clone()),
            };
            let snapshot = self
                .catalog_request(operation, async {
                    if operation.background {
                        api.get_shared_musiclist_snapshot_background(&source.origin_endpoint_id, request)
                            .await
                    } else {
                        api.get_shared_musiclist_snapshot_manual(&source.origin_endpoint_id, request)
                            .await
                    }
                })
                .await
                .map_err(|error| {
                    if error
                        .downcast_ref::<SharedReadRequestError>()
                        .and_then(SharedReadRequestError::status_code)
                        == Some(http::StatusCode::CONFLICT)
                    {
                        CatalogSourceChanged.into()
                    } else {
                        error
                    }
                })?;
            ensure!(snapshot.revision_id == revision, CatalogSourceChanged);
            snapshot
        };
        let revision = snapshot.revision_id.clone();
        if let Some(plan) = &operation.retry {
            ensure!(
                plan.musiclist_revision.as_deref() == Some(revision.as_str()),
                CatalogSourceChanged
            );
        }
        operation.change(|state| {
            state.musiclist_revision = Some(revision.clone());
            Ok(())
        })?;
        let parsed = parse_remote_snapshot_track_ids(&snapshot.tracks);
        let remote_ids = unique_music_ids_preserving_order(&parsed.remote_music_ids);
        let refs = remote_ids.iter().map(|id| id.as_str()).collect::<Vec<_>>();
        let mut mapping = self.db.get_local_ids_by_remote_ids(&source.origin_endpoint_id, &refs)?;
        if parsed.invalid_count > 0 {
            operation.report_incomplete(
                "invalid_snapshot_ids",
                &CatalogFailedWork::WholeTarget,
                parsed.invalid_count,
            );
            operation.record_failure(CatalogFailedWork::WholeTarget, parsed.invalid_count)?;
        }
        let retry_ids;
        let requested_ids = match &operation.retry {
            Some(plan) if !matches!(plan.work.first(), Some(CatalogFailedWork::WholeTarget)) => {
                retry_ids = plan
                    .work
                    .iter()
                    .flat_map(|work| match work {
                        CatalogFailedWork::Details { ids, .. } => ids.clone(),
                        _ => Vec::new(),
                    })
                    .collect::<Vec<_>>();
                &retry_ids
            }
            _ => &remote_ids,
        };
        for chunk in requested_ids.chunks(200) {
            let mapped = self.fetch_catalog_details(operation, chunk, &local.name).await?;
            let ordered = chunk
                .iter()
                .filter_map(|id| mapped.get(id).cloned())
                .collect::<Vec<_>>();
            let (local_ids, _) = self.apply_catalog_page(operation, &ordered).await?;
            for (summary, id) in ordered.iter().zip(local_ids) {
                mapping.insert(summary.requested_music_id.to_string(), id);
            }
        }
        let local_ids = parsed
            .remote_music_ids
            .iter()
            .filter_map(|id| mapping.get(id.as_str()).cloned())
            .collect::<Vec<_>>();
        // A failed page must not withdraw previously confirmed occurrences.
        if local_ids.len() != snapshot.tracks.len() || operation.view()?.counts.failed != 0 {
            operation.change(|state| {
                state.view.enumeration_complete = true;
                Ok(())
            })?;
            return Ok(());
        }
        let same_complete_members = operation.source.peer()?.last_seen_revision_id.as_deref()
            == Some(revision.as_str())
            && operation
                .source
                .peer()?
                .last_track_resolution
                .as_ref()
                .is_some_and(|r| r.unavailable_count == 0);
        if !same_complete_members {
            local.name = snapshot.musiclist.music_list.name;
            local.description = snapshot.musiclist.music_list.description;
            local.cover = snapshot.musiclist.music_list.cover;
            local.creator = snapshot.musiclist.music_list.creator;
            local.sort_by = snapshot.musiclist.music_list.sort_by;
            local.sort_order = snapshot.musiclist.music_list.sort_order;
            source.content_sync_state = ContentSyncState::Dirty;
            source.last_seen_revision_id = Some(revision);
            source.last_track_resolution = Some(track_resolution_summary(snapshot.tracks.len(), local_ids.len()));
            local.source_data = Some(source.clone());
            let persisted =
                self.db
                    .replace_favorited_musiclist_snapshot_guarded_tx(&GuardedFavoriteSnapshotPersist {
                        input: FavoritedMusiclistSnapshotInput {
                            musiclist: local.clone(),
                            tracks: local_ids
                                .into_iter()
                                .zip(snapshot.tracks.into_iter().map(|t| t.origin))
                                .collect(),
                        },
                        attempt_baseline_source: operation.source.peer()?.clone(),
                    })?;
            self.emit_sender
                .favorited_content_updated(FavoritedContentUpdatedMsg {
                    update_kind: FavoriteContentUpdateKind::SnapshotUpdated,
                    content_type: SharedContentType::Musiclist,
                    local_musiclist_id: Some(local.id.clone()),
                    origin_endpoint_id: persisted.origin_endpoint_id.clone(),
                    origin_id: persisted.origin_id.clone(),
                    favorite: Some(MusicListDisplayMeta {
                        music_list: local,
                        resolved_cover_hash: snapshot.musiclist.resolved_cover_hash,
                    }),
                    sync_meta: FavoritedSyncMetaDto::from_source(&persisted),
                    track_resolution: persisted.last_track_resolution.clone(),
                })
                .await;
        }
        operation.change(|state| {
            state.view.enumeration_complete = true;
            Ok(())
        })?;
        Ok(())
    }
}
