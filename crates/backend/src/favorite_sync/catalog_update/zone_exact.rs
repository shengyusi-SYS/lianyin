//! Zone-host exact catalog adoption, owned by the existing catalog runtime.

use std::{
    collections::{BTreeMap, HashSet},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use lianyin_share::{
    EndpointId,
    structs::{
        catalog_metadata::{CatalogUpdateFailure, CatalogUpdatePhase, CatalogUpdateTarget, CatalogUpdateView},
        music::MusicId,
        permission::Permissions,
        zone_control::{ZoneAccessError, ZoneTarget},
    },
};

use super::{CatalogFailedWork, CatalogOperation, CatalogOperationSource};
use crate::handler::{Handler, remote_music::unique_music_ids_preserving_order};

impl Handler {
    pub(super) fn ensure_local_zone_catalog_target(&self, target: &ZoneTarget) -> Result<()> {
        ensure!(
            target.host_endpoint_id.to_string() == self.local_endpoint_id(),
            ZoneAccessError::InvalidRequest
        );
        ensure!(
            self.db.get_zone_config(target.zone_id.clone())?.is_some(),
            ZoneAccessError::ZoneGone
        );
        Ok(())
    }

    /// Waiting is owned by the caller, but the operation belongs to the original
    /// runtime. Dropping a network watch never declines an outstanding Ask page.
    #[tracing::instrument(skip_all)]
    pub(crate) async fn refresh_zone_catalog_metadata(
        &self,
        target: ZoneTarget,
        source_endpoint_id: EndpointId,
        music_ids: Vec<MusicId>,
    ) -> Result<()> {
        self.ensure_local_zone_catalog_target(&target)?;
        let requested_ids = unique_music_ids_preserving_order(&music_ids);
        if requested_ids.is_empty() {
            return Ok(());
        }
        loop {
            let (operation, created) = self.start_zone_exact_catalog_operation(
                target.clone(),
                source_endpoint_id,
                requested_ids.clone(),
                uuid::Uuid::now_v7().to_string(),
                true,
                None,
            )?;
            let view = operation.wait_for_terminal().await?;
            if !created {
                // An existing page may describe an older hint or another window.
                // Preserve its review, then fetch this caller's complete set.
                continue;
            }
            ensure!(
                view.phase == CatalogUpdatePhase::Finished && view.failure.is_none() && view.counts.failed == 0,
                "Zone metadata update did not finish successfully"
            );
            return Ok(());
        }
    }

    /// Called by Zone deletion after its owner commits removal. A watch closing
    /// is not deletion and must not use this operation cleanup boundary.
    pub(crate) fn cancel_zone_catalog_updates(&self, target: &ZoneTarget) -> Result<()> {
        let targets = self
            .favorite_sync_runtime
            .catalog
            .for_zone(target)?
            .into_iter()
            .map(|operation| operation.target.target.clone())
            .collect::<HashSet<_>>();
        for target in targets {
            self.cancel_catalog_updates_for_target(&target)?;
        }
        Ok(())
    }

    #[tracing::instrument(skip_all)]
    pub async fn get_zone_catalog_updates(&self, target: ZoneTarget) -> Result<Vec<CatalogUpdateView>> {
        self.ensure_local_zone_catalog_target(&target)?;
        let mut latest: BTreeMap<String, CatalogUpdateView> = BTreeMap::new();
        for operation in self.favorite_sync_runtime.catalog.for_zone(&target)? {
            let view = operation.view()?;
            let CatalogOperationSource::ZoneExact { endpoint_id, .. } = &operation.source else {
                continue;
            };
            let slot = latest.entry(endpoint_id.clone()).or_insert_with(|| view.clone());
            if view.operation_id > slot.operation_id {
                *slot = view;
            }
        }
        Ok(latest.into_values().collect())
    }

    pub(super) fn start_zone_exact_catalog_operation(
        &self,
        target: ZoneTarget,
        source_endpoint_id: EndpointId,
        requested_ids: Vec<MusicId>,
        request_id: String,
        background: bool,
        retry_of: Option<&str>,
    ) -> Result<(Arc<CatalogOperation>, bool)> {
        self.ensure_local_zone_catalog_target(&target)?;
        let endpoint_id = source_endpoint_id.to_string();
        self.check_permission(&endpoint_id, Permissions::LIB_READ_META)?;
        let transport_runtime = self.endpoint_or_err()?;
        let floor = transport_runtime
            .transport
            .snapshot(source_endpoint_id)
            .map_or(0, |snapshot| {
                if matches!(snapshot.state, iroh_h3_client::ConnectionState::Connecting) {
                    snapshot.entry_id.saturating_sub(1)
                } else {
                    snapshot.entry_id
                }
            });
        let zone = self
            .db
            .get_zone_config(target.zone_id.clone())?
            .context("Zone disappeared")?;
        let (operation, created) = self.favorite_sync_runtime.begin_catalog_operation(
            CatalogUpdateTarget::ZoneExact {
                target,
                source_endpoint_id,
            },
            zone.name,
            CatalogOperationSource::ZoneExact {
                endpoint_id,
                requested_ids,
            },
            request_id,
            background,
            self.db.get_backend_settings()?.catalog_update_policy,
            retry_of,
        )?;
        if created {
            let _ = operation.transport_failure_floor.set(floor);
            transport_runtime.schedule_catalog_failure_check(source_endpoint_id);
            let handler = self.clone();
            let worker = operation.clone();
            if let Err(error) = self.favorite_sync_runtime.spawn_catalog_task(&operation, async move {
                handler.run_catalog_operation(worker, None).await;
            }) {
                operation.abort(CatalogUpdateFailure::Cancelled)?;
                return Err(error);
            }
        }
        Ok((operation, created))
    }

    pub(super) async fn update_zone_exact_catalog(&self, operation: &CatalogOperation) -> Result<()> {
        let CatalogOperationSource::ZoneExact { requested_ids, .. } = &operation.source else {
            anyhow::bail!("exact catalog source required");
        };
        let retry_ids;
        let ids = match &operation.retry {
            Some(plan) if !matches!(plan.work.first(), Some(CatalogFailedWork::WholeTarget)) => {
                retry_ids = unique_music_ids_preserving_order(
                    &plan
                        .work
                        .iter()
                        .flat_map(|work| match work {
                            CatalogFailedWork::Details { ids, .. } => ids.clone(),
                            _ => Vec::new(),
                        })
                        .collect::<Vec<_>>(),
                );
                ensure!(
                    retry_ids.iter().all(|id| requested_ids.contains(id)),
                    "exact retry escaped its requested scope"
                );
                &retry_ids
            }
            _ => requested_ids,
        };
        let name = operation.view()?.display_name;
        for chunk in ids.chunks(200) {
            let mapped = self.fetch_catalog_details(operation, chunk, &name).await?;
            let ordered = chunk
                .iter()
                .filter_map(|id| mapped.get(id).cloned())
                .collect::<Vec<_>>();
            self.apply_catalog_page(operation, &ordered).await?;
        }
        operation.change(|state| {
            state.view.enumeration_complete = true;
            Ok(())
        })?;
        Ok(())
    }
}
