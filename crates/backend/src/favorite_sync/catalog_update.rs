//! One bounded catalog update, extending the existing favorite-sync runtime.

use std::{
    collections::{BTreeSet, HashSet},
    future::Future,
    sync::{Arc, Mutex, Weak},
};

use anyhow::{Result, anyhow, ensure};
use lianyin_share::structs::{
    catalog_metadata::{
        CatalogUpdateCounts, CatalogUpdateDecision, CatalogUpdateFailedScope, CatalogUpdateFailedScopeKind,
        CatalogUpdateFailure, CatalogUpdatePhase, CatalogUpdateTarget, CatalogUpdateView,
    },
    music::MusicId,
    music_list::SortField,
    query::MusicCursor,
    settings::CatalogUpdatePolicy,
    sharing::ContentSource,
};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::runtime::FavoriteSyncRuntime;
pub(crate) mod inventory;
use inventory::RetainedInventory;

const RETAINED_TERMINAL_OPERATIONS: usize = 16;

mod registry;
pub(crate) use registry::CatalogOperations;
use registry::CatalogTargetHandle;

/// At most 32 failed batches (each detail batch <= 200). Overflow becomes a
/// visible whole-target retry, never silently dropped work. No snapshot history.
const MAX_FAILED_RANGES: usize = 32;

#[derive(Clone)]
pub(crate) enum CatalogFailedWork {
    ExternalPath {
        href: String,
        file: bool,
    },
    Children {
        library_id: String,
        name: String,
    },
    Pages {
        library_id: String,
        name: String,
        cursor: Option<MusicCursor>,
        sort_by: SortField,
    },
    Details {
        ids: Vec<MusicId>,
        name: String,
    },
    WholeTarget,
}

#[derive(Clone)]
/// All unfinished ranges of a finished attempt, never a caller-selected subset.
/// Overflow is represented by WholeTarget, so no omitted work is lost.
pub(crate) struct CatalogRetryPlan {
    pub work: Vec<CatalogFailedWork>,
    pub musiclist_revision: Option<String>,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) enum CatalogOperationSource {
    Peer(ContentSource),
    External {
        root: String,
        revision: u64,
    },
    ZoneExact {
        endpoint_id: String,
        requested_ids: Vec<MusicId>,
    },
}
impl CatalogOperationSource {
    pub(crate) fn peer(&self) -> Result<&ContentSource> {
        match self {
            Self::Peer(source) => Ok(source),
            Self::External { .. } | Self::ZoneExact { .. } => Err(anyhow!("operation is not a peer subscription")),
        }
    }
    pub(super) fn endpoint_id(&self) -> Option<&str> {
        match self {
            Self::Peer(source) => Some(&source.origin_endpoint_id),
            Self::ZoneExact { endpoint_id, .. } => Some(endpoint_id),
            Self::External { .. } => None,
        }
    }

    fn same_identity(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Peer(a), Self::Peer(b)) => {
                a.origin_endpoint_id == b.origin_endpoint_id
                    && a.origin_id == b.origin_id
                    && a.mode == b.mode
                    && a.updated_at == b.updated_at
            }
            (Self::External { root: a, revision: ar }, Self::External { root: b, revision: br }) => a == b && ar == br,
            (Self::ZoneExact { endpoint_id: a, .. }, Self::ZoneExact { endpoint_id: b, .. }) => a == b,
            _ => false,
        }
    }
    fn projection(&self) -> lianyin_share::structs::catalog_metadata::CatalogUpdateSource {
        match self {
            Self::ZoneExact { endpoint_id, .. } => {
                lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer {
                    endpoint_id: endpoint_id.clone(),
                }
            }
            Self::Peer(source) => lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer {
                endpoint_id: source.origin_endpoint_id.clone(),
            },
            Self::External { root, .. } => lianyin_share::structs::catalog_metadata::CatalogUpdateSource::External {
                library_id: root.clone(),
            },
        }
    }
    fn settle(&self, db: &crate::db::AppDb, view: &CatalogUpdateView) -> Result<()> {
        match self {
            Self::Peer(source) => db.settle_catalog_update(source, view),
            // Exact adoption has no library membership or subscription state.
            Self::ZoneExact { .. } => Ok(()),
            Self::External { root, revision } => {
                ensure!(
                    db.external_root_revision(root)? == Some(*revision),
                    crate::db::CatalogSourceChanged
                );
                Ok(())
            }
        }
    }
}

enum CatalogInventory<'a> {
    External(&'a HashSet<String>),
    Library(&'a crate::db::CatalogLibraryInventory),
}

pub(crate) struct CatalogOperation {
    id: String,
    target: Arc<CatalogTargetHandle>,
    registry: Weak<CatalogOperations>,
    // Existing terminal observations cannot retire a newly admitted operation.
    transport_failure_floor: std::sync::OnceLock<u64>,
    pub source: CatalogOperationSource,
    pub background: bool,
    pub retry: Option<CatalogRetryPlan>,
    pub state: Mutex<CatalogOperationState>,
    pub cancelled: CancellationToken,
    changed: Notify,
}

pub(crate) struct CatalogOperationState {
    pub view: CatalogUpdateView,
    pub remaining_policy: Option<CatalogUpdateDecision>,
    pub failed_work: Vec<CatalogFailedWork>,
    pub musiclist_revision: Option<String>,
    pub inventory: RetainedInventory,
    pub changed_libraries: BTreeSet<String>,
    terminal_committed: bool,
}

pub(crate) enum CatalogDecisionRequest<'a> {
    Explicit {
        revision: u64,
        decision: &'a CatalogUpdateDecision,
    },
    Automatic,
    /// Refresh only unresolved groups, without installing or applying a policy.
    Recheck,
}

#[derive(Debug, thiserror::Error)]
#[error("catalog review changed; reload it before deciding")]
pub(crate) struct CatalogReviewChanged;

impl CatalogOperation {
    /// Stop, retirement and one already prepared commit share the target gate.
    /// Keep source I/O, notifications and interactive review outside it.
    pub(crate) fn commit_prepared<T>(&self, commit: impl FnOnce() -> Result<T>) -> Result<T> {
        let _target = self.target.lock()?;
        ensure!(!self.cancelled.is_cancelled(), "catalog update cancelled");
        commit()
    }

    pub(crate) fn record_library_changes(&self, changed: impl IntoIterator<Item = String>) -> Result<()> {
        self.state
            .lock()
            .map_err(|_| anyhow!("catalog state poisoned"))?
            .changed_libraries
            .extend(changed);
        Ok(())
    }

    pub(crate) fn take_library_changes(&self) -> Result<BTreeSet<String>> {
        Ok(std::mem::take(
            &mut self
                .state
                .lock()
                .map_err(|_| anyhow!("catalog state poisoned"))?
                .changed_libraries,
        ))
    }

    pub fn record_failure(&self, mut work: CatalogFailedWork, count: usize) -> Result<()> {
        ensure!(!self.cancelled.is_cancelled(), "catalog update cancelled");
        // Bound retained remote names and opaque continuation values as well as
        // batch count. Oversize ranges remain visible via a whole-target retry.
        match &mut work {
            CatalogFailedWork::Children { name, .. }
            | CatalogFailedWork::Pages { name, .. }
            | CatalogFailedWork::Details { name, .. } => {
                *name = name.chars().take(64).collect();
            }
            CatalogFailedWork::WholeTarget | CatalogFailedWork::ExternalPath { .. } => {}
        }
        if matches!(&work, CatalogFailedWork::Details { ids, .. } if ids.len() > 200)
            || matches!(&work, CatalogFailedWork::Pages { cursor: Some(cursor), .. } if cursor.sort_value.len() > 4096)
            || matches!(&work, CatalogFailedWork::ExternalPath { href, .. } if href.len() > 4096)
        {
            work = CatalogFailedWork::WholeTarget;
        }
        self.change(|state| {
            state.view.counts.failed += count;
            state.view.failure = Some(CatalogUpdateFailure::FetchFailed);
            if !matches!(state.failed_work.first(), Some(CatalogFailedWork::WholeTarget)) {
                if state.failed_work.len() >= MAX_FAILED_RANGES || matches!(work, CatalogFailedWork::WholeTarget) {
                    state.failed_work = vec![CatalogFailedWork::WholeTarget];
                } else {
                    state.failed_work.push(work);
                }
            }
            state.view.failed_scopes = state
                .failed_work
                .iter()
                .map(|work| {
                    let (kind, name, count) = match work {
                        CatalogFailedWork::ExternalPath { href, file } => (
                            if *file {
                                CatalogUpdateFailedScopeKind::Details
                            } else {
                                CatalogUpdateFailedScopeKind::Children
                            },
                            href,
                            1,
                        ),
                        CatalogFailedWork::Children { name, .. } => (CatalogUpdateFailedScopeKind::Children, name, 1),
                        CatalogFailedWork::Pages { name, .. } => (CatalogUpdateFailedScopeKind::Pages, name, 1),
                        CatalogFailedWork::Details { ids, name } => {
                            (CatalogUpdateFailedScopeKind::Details, name, ids.len())
                        }
                        CatalogFailedWork::WholeTarget => {
                            (CatalogUpdateFailedScopeKind::WholeTarget, &state.view.display_name, 1)
                        }
                    };
                    CatalogUpdateFailedScope {
                        kind,
                        display_name: name
                            .chars()
                            .filter(|c| {
                                !c.is_control() && !matches!(*c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                            })
                            .take(64)
                            .collect(),
                        count,
                    }
                })
                .collect();
            Ok(())
        })?;
        Ok(())
    }

    pub(crate) fn retained_inventory(&self) -> Result<RetainedInventory> {
        Ok(self
            .state
            .lock()
            .map_err(|_| anyhow!("catalog operation lock poisoned"))?
            .inventory
            .clone())
    }

    pub fn view(&self) -> Result<CatalogUpdateView> {
        Ok(self
            .state
            .lock()
            .map_err(|_| anyhow!("catalog operation lock poisoned"))?
            .view
            .clone())
    }

    pub fn change(&self, update: impl FnOnce(&mut CatalogOperationState) -> Result<()>) -> Result<CatalogUpdateView> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("catalog operation lock poisoned"))?;
        ensure!(!terminal(state.view.phase), "catalog operation has ended");
        update(&mut state)?;
        state.view.revision += 1;
        let view = state.view.clone();
        drop(state);
        if terminal(view.phase) {
            self.record_terminal()?;
            self.changed.notify_waiters();
        }
        Ok(view)
    }

    fn record_terminal(&self) -> Result<()> {
        if let Some(registry) = self.registry.upgrade() {
            registry.record_terminal(self)?;
        }
        Ok(())
    }

    pub fn abort(&self, failure: CatalogUpdateFailure) -> Result<CatalogUpdateView> {
        self.cancelled.cancel();
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("catalog operation lock poisoned"))?;
        if !terminal(state.view.phase) {
            state.view.phase = CatalogUpdatePhase::Aborted;
            state.view.failure = Some(failure);
            state.view.differences.clear();
            state.view.revision += 1;
        }
        let view = state.view.clone();
        drop(state);
        self.record_terminal()?;
        self.changed.notify_waiters();
        Ok(view)
    }

    // Caller holds the target gate. A cancellation commits before recovery;
    // the worker's delayed completion must not publish the old failure again.
    fn commit_terminal(&self, db: &crate::db::AppDb) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("catalog operation lock poisoned"))?;
        if !state.terminal_committed {
            self.source.settle(db, &state.view)?;
            state.terminal_committed = true;
        }
        Ok(())
    }

    /// Validate, commit and install one decision under the target and operation locks. The
    /// DB transaction still owns metadata protection and stale recomparison.
    /// An automatic call with no current policy/page is a read-only no-op.
    pub(crate) fn decide(
        &self,
        request: CatalogDecisionRequest<'_>,
        commit: impl FnOnce(&CatalogUpdateView, &CatalogUpdateDecision) -> Result<crate::db::CatalogReviewCommit>,
    ) -> Result<Option<(CatalogUpdateView, crate::db::CatalogReviewCommit)>> {
        let _target = self.target.lock()?;
        let mut state = self
            .state
            .lock()
            .map_err(|_| anyhow!("catalog operation lock poisoned"))?;
        ensure!(!self.cancelled.is_cancelled(), "catalog update cancelled");
        let recheck = matches!(&request, CatalogDecisionRequest::Recheck);
        let (decision, explicit) = match request {
            CatalogDecisionRequest::Explicit { revision, decision } => {
                ensure!(
                    state.view.phase == CatalogUpdatePhase::Reviewing && state.view.revision == revision,
                    CatalogReviewChanged
                );
                (decision.clone(), true)
            }
            CatalogDecisionRequest::Recheck => {
                if state.view.phase != CatalogUpdatePhase::Reviewing {
                    return Ok(None);
                }
                (CatalogUpdateDecision::Groups(Vec::new()), false)
            }
            CatalogDecisionRequest::Automatic => {
                if state.view.phase != CatalogUpdatePhase::Reviewing {
                    return Ok(None);
                }
                let Some(decision) = state.remaining_policy.clone() else {
                    return Ok(None);
                };
                (decision, false)
            }
        };
        // All fallible validation precedes state changes; change() is not a
        // rollback transaction. No policy is installed when the DB rejects it.
        let mut result = commit(&state.view, &decision)?;
        if recheck {
            // A stale DB comparison can reconstruct the full incoming candidate.
            // Never reopen groups already decided in this operation.
            for difference in &mut result.differences {
                difference.groups.retain(|group| {
                    state.view.differences.iter().any(|previous| {
                        previous.music_id == difference.music_id
                            && previous.remote_music_id == difference.remote_music_id
                            && previous.groups.iter().any(|old| old.group == group.group)
                    })
                });
            }
            result.differences.retain(|difference| !difference.groups.is_empty());
            if result.differences == state.view.differences
                && result.updated_metas.is_empty()
                && result.redirects.is_empty()
            {
                return Ok(None);
            }
        }
        if explicit && !result.stale && !matches!(decision, CatalogUpdateDecision::Groups(_)) {
            state.remaining_policy = Some(decision);
        }
        state.view.differences = std::mem::take(&mut result.differences);
        state.view.counts.accepted_groups += result.counts.accepted_groups;
        state.view.counts.kept_groups += result.counts.kept_groups;
        state.view.counts.protected_groups += result.counts.protected_groups;
        if state.view.differences.is_empty() {
            state.view.phase = CatalogUpdatePhase::Fetching;
        }
        state.view.revision += 1;
        // The view owns remaining candidates; return the commit's publication
        // and stale facts without cloning the bounded metadata page again.
        Ok(Some((state.view.clone(), result)))
    }

    pub fn wake(&self) {
        self.changed.notify_waiters();
    }

    pub(super) async fn wait_for_terminal(&self) -> Result<CatalogUpdateView> {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let view = self.view()?;
            if terminal(view.phase) {
                return Ok(view);
            }
            notified.await;
        }
    }

    pub async fn wait_for_review(&self) -> Result<()> {
        loop {
            let notified = self.changed.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            {
                let state = self
                    .state
                    .lock()
                    .map_err(|_| anyhow!("catalog operation lock poisoned"))?;
                if state.view.phase != CatalogUpdatePhase::Reviewing {
                    return Ok(());
                }
            }
            tokio::select! {
                biased;
                _ = self.cancelled.cancelled() => return Err(anyhow!("catalog operation cancelled")),
                _ = notified => {},
            }
        }
    }
}

fn terminal(phase: CatalogUpdatePhase) -> bool {
    matches!(phase, CatalogUpdatePhase::Finished | CatalogUpdatePhase::Aborted)
}

impl FavoriteSyncRuntime {
    pub(super) fn begin_catalog_update(
        &self,
        target: CatalogUpdateTarget,
        display_name: String,
        source: ContentSource,
        request_id: String,
        background: bool,
        policy: CatalogUpdatePolicy,
        retry_of: Option<&str>,
    ) -> Result<(Arc<CatalogOperation>, bool)> {
        self.begin_catalog_operation(
            target,
            display_name,
            CatalogOperationSource::Peer(source),
            request_id,
            background,
            policy,
            retry_of,
        )
    }
    pub(crate) fn begin_catalog_operation(
        &self,
        target: CatalogUpdateTarget,
        display_name: String,
        source: CatalogOperationSource,
        request_id: String,
        background: bool,
        policy: CatalogUpdatePolicy,
        retry_of: Option<&str>,
    ) -> Result<(Arc<CatalogOperation>, bool)> {
        ensure!(!self.catalog.shutdown.is_cancelled(), "catalog runtime is stopping");
        let target_handle = self.catalog.target(&target)?;
        let _target = target_handle.lock()?;
        {
            let mut registry = self.catalog.lock()?;
            ensure!(
                !background
                    || registry
                        .stopped
                        .get(&target)
                        .is_none_or(|old| !old.same_identity(&source)),
                "automatic catalog update was stopped for this source version"
            );
            registry.stopped.remove(&target);
        }
        // Resolve by immutable identity before touching any operation state.
        let operations = self.catalog.for_target(&target)?;
        let (retry, retained_inventory) = if let Some(old_id) = retry_of {
            let previous = operations
                .iter()
                .find(|op| op.id == old_id)
                .ok_or_else(|| anyhow!("catalog retry expired; start a full update"))?;
            let state = previous
                .state
                .lock()
                .map_err(|_| anyhow!("catalog operation lock poisoned"))?;
            ensure!(
                state.view.target == target
                    && state.view.phase == CatalogUpdatePhase::Finished
                    && !state.failed_work.is_empty(),
                "catalog operation has no retryable work"
            );
            ensure!(
                previous.source.same_identity(&source),
                "catalog source changed; start a full update"
            );
            // A later operation owns this target. Active work may be joined, but
            // a superseded terminal result must never launch another retry.
            for other in &operations {
                if other.id.as_str() > old_id {
                    let view = other.view()?;
                    if view.target == target {
                        ensure!(!terminal(view.phase), "catalog retry superseded; start a full update");
                    }
                }
            }
            (
                Some(CatalogRetryPlan {
                    work: state.failed_work.clone(),
                    musiclist_revision: state.musiclist_revision.clone(),
                }),
                state.inventory.clone(),
            )
        } else {
            (None, RetainedInventory::None)
        };
        for operation in &operations {
            let view = operation.view()?;
            if view.target == target && !terminal(view.phase) {
                if operation.source.same_identity(&source) {
                    return Ok((operation.clone(), false));
                }
                operation.abort(CatalogUpdateFailure::SourceChanged)?;
            }
        }
        // Only the current attempt needs enumeration evidence. Retained older
        // views keep counts/failures, not a succession of full member sets.
        for operation in &operations {
            let mut state = operation
                .state
                .lock()
                .map_err(|_| anyhow!("catalog operation lock poisoned"))?;
            if state.view.target == target && terminal(state.view.phase) {
                state.inventory = RetainedInventory::None;
            }
        }
        let id = uuid::Uuid::now_v7().to_string();
        let operation = Arc::new(CatalogOperation {
            id: id.clone(),
            target: target_handle.clone(),
            registry: Arc::downgrade(&self.catalog),
            transport_failure_floor: std::sync::OnceLock::new(),
            source: source.clone(),
            background,
            retry,
            state: Mutex::new(CatalogOperationState {
                view: CatalogUpdateView {
                    operation_id: id.clone(),
                    request_id,
                    target,
                    display_name,
                    source: source.projection(),
                    revision: 1,
                    phase: CatalogUpdatePhase::Fetching,
                    counts: CatalogUpdateCounts::default(),
                    enumeration_complete: false,
                    failure: None,
                    differences: Vec::new(),
                    failed_scopes: Vec::new(),
                },
                remaining_policy: match policy {
                    CatalogUpdatePolicy::AcceptSource => Some(CatalogUpdateDecision::AcceptRemaining),
                    CatalogUpdatePolicy::KeepLocal => Some(CatalogUpdateDecision::KeepRemaining),
                    CatalogUpdatePolicy::Ask => None,
                },
                failed_work: Vec::new(),
                musiclist_revision: None,
                inventory: retained_inventory,
                changed_libraries: BTreeSet::new(),
                terminal_committed: false,
            }),
            cancelled: self.catalog.shutdown.child_token(),
            changed: Notify::new(),
        });
        self.catalog.register(operation.clone())?;
        Ok((operation, true))
    }

    /// Registration and terminal DB writes share the same target gate.
    /// Registry snapshots never wait for target, operation state or DB locks.
    pub(crate) fn settle_catalog_operation(
        &self,
        operation: &CatalogOperation,
        db: &crate::db::AppDb,
        failure: Option<CatalogUpdateFailure>,
    ) -> Result<CatalogUpdateView> {
        self.settle_catalog_operation_with_inventory(operation, db, failure, None)
    }

    /// External enumeration hands its optional full-root observation to the same
    /// target -> state -> DB gate as every other terminal catalog write.
    pub(crate) fn settle_external_catalog_operation(
        &self,
        operation: &CatalogOperation,
        db: &crate::db::AppDb,
        failure: Option<CatalogUpdateFailure>,
        inventory: Option<&HashSet<String>>,
    ) -> Result<CatalogUpdateView> {
        ensure!(
            matches!(operation.source, CatalogOperationSource::External { .. }),
            "external operation required"
        );
        self.settle_catalog_operation_with_inventory(operation, db, failure, inventory.map(CatalogInventory::External))
    }

    pub(crate) fn settle_peer_catalog_operation(
        &self,
        operation: &CatalogOperation,
        db: &crate::db::AppDb,
        failure: Option<CatalogUpdateFailure>,
        inventory: Option<&crate::db::CatalogLibraryInventory>,
    ) -> Result<CatalogUpdateView> {
        ensure!(
            matches!(operation.source, CatalogOperationSource::Peer(_)),
            "peer operation required"
        );
        match inventory {
            Some(seen) => self.settle_catalog_operation_with_inventory(
                operation,
                db,
                failure,
                Some(CatalogInventory::Library(seen)),
            ),
            None => self.settle_catalog_operation(operation, db, failure),
        }
    }

    fn settle_catalog_operation_with_inventory(
        &self,
        operation: &CatalogOperation,
        db: &crate::db::AppDb,
        failure: Option<CatalogUpdateFailure>,
        inventory: Option<CatalogInventory<'_>>,
    ) -> Result<CatalogUpdateView> {
        let _target = operation.target.lock()?;
        let current = self.catalog.is_current(operation)?;
        let current_view = operation.view()?;
        if let Some(failure) = failure {
            let view = operation.abort(failure)?;
            if current {
                operation.commit_terminal(db)?;
            }
            return Ok(view);
        }
        if terminal(current_view.phase) {
            if current {
                operation.commit_terminal(db)?;
            }
            return Ok(current_view);
        }
        operation.change(|state| {
            ensure!(
                state.view.differences.is_empty(),
                "catalog update still has unresolved differences"
            );
            let mut finished = state.view.clone();
            finished.phase = CatalogUpdatePhase::Finished;
            if current {
                let complete = finished.enumeration_complete && !operation.cancelled.is_cancelled();
                let already_reconciled = matches!(state.inventory, RetainedInventory::Reconciled);
                if matches!(finished.target, CatalogUpdateTarget::Library(_))
                    && inventory.is_none()
                    && !already_reconciled
                {
                    finished.enumeration_complete = false;
                }
                match (&operation.source, inventory) {
                    (CatalogOperationSource::Peer(source), Some(CatalogInventory::Library(seen))) if complete => {
                        if db.settle_catalog_update_with_inventory(source, &finished, Some(seen))?
                            && let CatalogUpdateTarget::Library(id) = &finished.target
                        {
                            state.changed_libraries.insert(id.clone());
                        }
                        state.inventory = RetainedInventory::Reconciled;
                    }
                    (CatalogOperationSource::External { root, revision }, Some(CatalogInventory::External(seen)))
                        if complete =>
                    {
                        operation.source.settle(db, &finished)?;
                        state
                            .changed_libraries
                            .extend(db.reconcile_external_inventory(root, *revision, seen)?);
                        state.inventory = RetainedInventory::Reconciled;
                    }
                    _ => operation.source.settle(db, &finished)?,
                }
            }
            state.view.enumeration_complete = finished.enumeration_complete;
            state.view.phase = CatalogUpdatePhase::Finished;
            state.terminal_committed = true;
            Ok(())
        })
    }

    pub(crate) fn catalog_operation(&self, operation_id: &str) -> Result<Option<Arc<CatalogOperation>>> {
        Ok(self.catalog.lock()?.operations.get(operation_id).cloned())
    }

    /// Release the registry before reading individual operation state.
    pub(crate) fn catalog_operations(&self) -> Result<Vec<Arc<CatalogOperation>>> {
        let mut operations: Vec<_> = self.catalog.lock()?.operations.values().cloned().collect();
        operations.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(operations)
    }

    /// Project only the latest matching operation; unrelated commits cannot delay lookup.
    pub(crate) fn latest_catalog_view(&self, target: &CatalogUpdateTarget) -> Result<Option<CatalogUpdateView>> {
        self.catalog
            .for_target(target)?
            .into_iter()
            .max_by(|a, b| a.id.cmp(&b.id))
            .map(|operation| operation.view())
            .transpose()
    }

    pub(crate) fn spawn_catalog_task(
        &self,
        operation: &CatalogOperation,
        work: impl Future<Output = ()> + Send + 'static,
    ) -> Result<()> {
        // Registration and shutdown use the same boundary: shutdown cannot
        // miss a task spawned after it collected the current operation handles.
        let _registry = self.catalog.lock()?;
        ensure!(!self.catalog.shutdown.is_cancelled(), "catalog runtime is stopping");
        ensure!(!operation.cancelled.is_cancelled(), "catalog operation was cancelled");
        let mut tasks = self
            .catalog
            .tasks
            .lock()
            .map_err(|_| anyhow!("catalog task set lock poisoned"))?;
        while let Some(result) = tasks.try_join_next() {
            if let Err(error) = result {
                tracing::warn!(error = %error, "catalog worker failed");
            }
        }
        tasks.spawn(work);
        Ok(())
    }

    pub(crate) fn stop_catalog_operation(&self, operation_id: &str) -> Result<Option<CatalogUpdateView>> {
        let Some(operation) = self.catalog_operation(operation_id)? else {
            return Ok(None);
        };
        let _target = operation.target.lock()?;
        let view = operation.view()?;
        if terminal(view.phase) {
            return Ok(Some(view));
        }
        self.catalog
            .lock()?
            .stopped
            .insert(view.target, operation.source.clone());
        Ok(Some(operation.abort(CatalogUpdateFailure::Cancelled)?))
    }

    pub(crate) fn cancel_catalog_target(&self, target: &CatalogUpdateTarget) -> Result<Vec<CatalogUpdateView>> {
        self.retire_catalog_target(target, || Ok(((), true)))
            .map(|(_, views)| views)
    }

    pub(crate) fn retire_catalog_target<T>(
        &self,
        target: &CatalogUpdateTarget,
        commit: impl FnOnce() -> Result<(T, bool)>,
    ) -> Result<(T, Vec<CatalogUpdateView>)> {
        let handle = self.catalog.target(target)?;
        let _target = handle.lock()?;
        let operations = self.catalog.for_target(target)?;
        let (result, retired) = commit()?;
        let mut views = Vec::new();
        if retired {
            self.catalog.lock()?.stopped.remove(target);
            for operation in operations {
                if terminal(operation.view()?.phase) {
                    operation.cancelled.cancel();
                } else {
                    views.push(operation.abort(CatalogUpdateFailure::SourceChanged)?);
                }
            }
        }
        Ok((result, views))
    }

    pub(crate) fn observe_catalog_source_reachable_if(
        &self,
        target: &CatalogUpdateTarget,
        source: &ContentSource,
        db: &crate::db::AppDb,
        current: impl Fn() -> bool,
    ) -> Result<bool> {
        let handle = self.catalog.target(target)?;
        let _target = handle.lock()?;
        if !current() {
            return Ok(false);
        }
        db.observe_catalog_source_reachable(target, source)?;
        Ok(true)
    }

    pub(crate) fn has_active_catalog_endpoint(&self, endpoint_id: &str) -> bool {
        self.catalog.for_endpoint(endpoint_id).is_ok_and(|operations| {
            operations
                .into_iter()
                .any(|op| op.view().is_ok_and(|view| !terminal(view.phase)))
        })
    }

    /// Publication must never wait for an operation currently committing to DB.
    /// None asks its caller to release the publication lock before waiting.
    pub(crate) fn try_has_active_catalog_endpoint(&self, endpoint_id: &str) -> Result<Option<bool>> {
        let mut busy = false;
        for op in self.catalog.for_endpoint(endpoint_id)? {
            match op.state.try_lock() {
                Ok(state) if !terminal(state.view.phase) => return Ok(Some(true)),
                Ok(_) => {}
                Err(std::sync::TryLockError::WouldBlock) => busy = true,
                Err(std::sync::TryLockError::Poisoned(_)) => return Err(anyhow!("catalog operation lock poisoned")),
            }
        }
        Ok((!busy).then_some(false))
    }

    #[cfg(test)]
    pub(crate) fn cancel_catalog_endpoint(
        &self,
        endpoint_id: &str,
        db: &crate::db::AppDb,
    ) -> Result<Vec<CatalogUpdateView>> {
        self.cancel_catalog_endpoint_if(endpoint_id, db, |_| true)
    }

    pub(crate) fn cancel_catalog_endpoint_if(
        &self,
        endpoint_id: &str,
        db: &crate::db::AppDb,
        current: impl Fn(&CatalogOperation) -> bool,
    ) -> Result<Vec<CatalogUpdateView>> {
        let mut views = Vec::new();
        for op in self.catalog.for_endpoint(endpoint_id)? {
            let _target = op.target.lock()?;
            if !terminal(op.view()?.phase) && current(&op) {
                // abort makes the view eligible for history eviction. Keep the
                // currentness checked under this target gate for its DB commit.
                let is_current = self.catalog.is_current(&op)?;
                let view = op.abort(CatalogUpdateFailure::SourceUnavailable)?;
                if is_current {
                    op.commit_terminal(db)?;
                }
                views.push(view);
            }
        }
        Ok(views)
    }

    pub(crate) async fn shutdown_catalog_updates(&self) {
        self.catalog.shutdown.cancel();
        let operations = match self.catalog.lock() {
            Ok(registry) => registry.operations.values().cloned().collect::<Vec<_>>(),
            Err(_) => {
                tracing::warn!("catalog runtime lock poisoned during shutdown");
                return;
            }
        };
        for operation in operations {
            if let Err(error) = operation.abort(CatalogUpdateFailure::Cancelled) {
                tracing::warn!(error = %error, "catalog operation could not settle during shutdown");
            }
        }
        let mut tasks = match self.catalog.tasks.lock() {
            Ok(mut tasks) => std::mem::take(&mut *tasks),
            Err(_) => {
                tracing::warn!("catalog task set lock poisoned during shutdown");
                return;
            }
        };
        // JoinSet also aborts its owned tasks if the host's existing shutdown
        // budget expires and this waiter is dropped.
        while let Some(result) = tasks.join_next().await {
            if let Err(error) = result {
                tracing::warn!(error = %error, "catalog worker failed during shutdown");
            }
        }
    }
}

pub(crate) mod diagnostics;
mod runner;
mod zone_exact;

#[cfg(all(test, not(feature = "local-preview")))]
#[path = "catalog_update/private_tests/flow_tests.rs"]
mod flow_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::{catalog_metadata::CatalogMetadataDifference, music::MusicId};
    use std::{
        sync::atomic::{AtomicBool, Ordering},
        time::Duration,
    };

    fn begin(runtime: &FavoriteSyncRuntime, target: CatalogUpdateTarget) -> Arc<CatalogOperation> {
        runtime
            .begin_catalog_update(
                target,
                "Scope".into(),
                ContentSource {
                    origin_endpoint_id: "peer".into(),
                    origin_id: "remote".into(),
                    ..Default::default()
                },
                "request".into(),
                false,
                CatalogUpdatePolicy::Ask,
                None,
            )
            .unwrap()
            .0
    }

    #[test]
    fn catalog_recheck_preserves_decided_groups_and_current_policy() {
        // T0: stale DB output may include an already decided title. The runtime
        // must keep only the still-pending artist, with the newly compared value.
        use lianyin_share::structs::catalog_metadata::{CatalogGroupDifference, MetadataGroup};
        let runtime = FavoriteSyncRuntime::default();
        let operation = begin(&runtime, CatalogUpdateTarget::Library("local".into()));
        let pending = CatalogMetadataDifference {
            music_id: lianyin_share::structs::music::MusicId::new(),
            remote_music_id: lianyin_share::structs::music::MusicId::new(),
            current: Default::default(),
            incoming: Default::default(),
            known_empty_groups: vec![],
            groups: vec![CatalogGroupDifference {
                group: MetadataGroup::Artist,
                protected: false,
            }],
        };
        operation
            .change(|state| {
                state.view.phase = CatalogUpdatePhase::Reviewing;
                state.view.differences = vec![pending.clone()];
                state.remaining_policy = Some(CatalogUpdateDecision::KeepRemaining);
                Ok(())
            })
            .unwrap();
        let before = operation.view().unwrap();
        let mut recomputed = pending;
        recomputed.groups[0].protected = true;
        recomputed.groups.push(CatalogGroupDifference {
            group: MetadataGroup::Title,
            protected: false,
        });
        let (after, _) = operation
            .decide(CatalogDecisionRequest::Recheck, |_, decision| {
                assert_eq!(decision, &CatalogUpdateDecision::Groups(vec![]));
                Ok(crate::db::CatalogReviewCommit {
                    stale: true,
                    differences: vec![recomputed],
                    ..Default::default()
                })
            })
            .unwrap()
            .unwrap();
        assert_eq!(
            after.differences[0].groups,
            vec![CatalogGroupDifference {
                group: MetadataGroup::Artist,
                protected: true,
            }]
        );
        assert_eq!(after.revision, before.revision + 1);
        assert_eq!(after.phase, CatalogUpdatePhase::Reviewing);
        assert_eq!(after.counts, before.counts);
        assert_eq!(
            operation.state.lock().unwrap().remaining_policy,
            Some(CatalogUpdateDecision::KeepRemaining)
        );
    }

    #[test]
    fn catalog_update_failure_is_visible_at_warn_with_safe_correlation() {
        // T1: a local log sink verifies the real operation reporter at normal severity.
        use std::io::{Read, Seek, SeekFrom};
        let runtime = FavoriteSyncRuntime::default();
        let operation = begin(&runtime, CatalogUpdateTarget::Library("local".into()));
        let mut log = tempfile::tempfile().unwrap();
        let subscriber = tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::WARN)
            .with_writer(log.try_clone().unwrap())
            .finish();
        tracing::subscriber::with_default(subscriber, || {
            let error = anyhow::Error::new(lianyin_share::structs::external_source::ExternalSourceError::Timeout)
                .context("https://private.invalid/secret?password=credential");
            operation.report_work_failure("metadata", Some("/private-track.flac"), &error);
            operation.cancelled.cancel();
            operation.report_work_failure("metadata", Some("/private-track.flac"), &error);
        });
        log.seek(SeekFrom::Start(0)).unwrap();
        let mut text = String::new();
        log.read_to_string(&mut text).unwrap();
        assert_eq!(text.matches("Catalog work failed").count(), 1, "{text}");
        assert!(text.contains(&operation.diagnostic_id()), "{text}");
        assert!(text.contains("metadata") && text.contains("timed out"), "{text}");
        assert!(text.contains(&diagnostics::item_key("/private-track.flac")), "{text}");
        assert!(!text.contains("private") && !text.contains("credential"), "{text}");
    }

    #[test]
    fn catalog_update_cancellation_does_not_record_a_fetch_failure() {
        let runtime = FavoriteSyncRuntime::default();
        let operation = begin(&runtime, CatalogUpdateTarget::Library("local".into()));
        operation.cancelled.cancel();
        assert!(operation.record_failure(CatalogFailedWork::WholeTarget, 1).is_err());
        let view = operation.view().unwrap();
        assert_eq!(view.counts.failed, 0);
        assert!(view.failure.is_none());
    }

    #[test]
    fn catalog_update_target_dedup_and_old_cancellation_do_not_affect_new_operation() {
        let runtime = FavoriteSyncRuntime::default();
        let target = CatalogUpdateTarget::Library("local".into());
        let first = begin(&runtime, target.clone());
        assert!(Arc::ptr_eq(&first, &begin(&runtime, target.clone())));
        let musiclist = begin(&runtime, CatalogUpdateTarget::Musiclist("local".into()));
        assert_ne!(
            first.view().unwrap().operation_id,
            musiclist.view().unwrap().operation_id
        );
        let old_id = first.view().unwrap().operation_id;
        first.abort(CatalogUpdateFailure::Cancelled).unwrap();
        let next = begin(&runtime, target);
        runtime
            .catalog_operation(&old_id)
            .unwrap()
            .unwrap()
            .abort(CatalogUpdateFailure::Cancelled)
            .unwrap();
        assert_eq!(next.view().unwrap().phase, CatalogUpdatePhase::Fetching);
        assert!(!next.cancelled.is_cancelled());
    }

    #[test]
    fn catalog_update_endpoint_loss_discards_only_pending_choices_and_keeps_committed_counts() {
        let runtime = FavoriteSyncRuntime::default();
        let operation = runtime
            .begin_catalog_update(
                CatalogUpdateTarget::Library("local".into()),
                "Saved library".into(),
                ContentSource {
                    origin_endpoint_id: "peer".into(),
                    origin_id: "remote".into(),
                    mode: lianyin_share::structs::sharing::SharedContentMode::Favorited,
                    auto_update: false,
                    ..Default::default()
                },
                "update".into(),
                false,
                CatalogUpdatePolicy::Ask,
                None,
            )
            .unwrap()
            .0;
        let reviewing = operation
            .change(|state| {
                state.view.phase = CatalogUpdatePhase::Reviewing;
                state.view.counts.obtained = 5;
                state.view.counts.accepted_groups = 2;
                state.view.differences.push(CatalogMetadataDifference {
                    music_id: MusicId::new(),
                    remote_music_id: MusicId::new(),
                    current: Default::default(),
                    incoming: Default::default(),
                    known_empty_groups: Vec::new(),
                    groups: Vec::new(),
                });
                Ok(())
            })
            .unwrap();
        let directory = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(directory.path()).unwrap();
        let mut library = lianyin_share::structs::library::Library::empty("local".into());
        library.meta.path = "remote://peer/remote".into();
        library.private.source = Some(operation.source.peer().unwrap().clone());
        db.create_library(&library).unwrap();
        let aborted = runtime.cancel_catalog_endpoint("peer", &db).unwrap().remove(0);
        assert_eq!(aborted.phase, CatalogUpdatePhase::Aborted);
        assert_eq!(aborted.failure, Some(CatalogUpdateFailure::SourceUnavailable));
        assert!(aborted.differences.is_empty());
        assert_eq!(aborted.counts.obtained, 5);
        assert_eq!(aborted.counts.accepted_groups, 2);
        assert_eq!(aborted.counts.kept_groups, 0);
        assert!(aborted.revision > reviewing.revision);
        // Auto-update disabled: recovery does not create a newer operation.
        // Deliver the cancelled worker's result last and keep the newer fact.
        let target = CatalogUpdateTarget::Library("local".into());
        let source = operation.source.peer().unwrap();
        assert_eq!(
            db.get_catalog_update_source(&target)
                .unwrap()
                .unwrap()
                .availability_state,
            lianyin_share::structs::sharing::AvailabilityState::SourceOffline
        );
        db.observe_catalog_source_reachable(&target, source).unwrap();
        runtime
            .settle_catalog_operation(&operation, &db, Some(CatalogUpdateFailure::Cancelled))
            .unwrap();
        assert_eq!(
            db.get_catalog_update_source(&target)
                .unwrap()
                .unwrap()
                .availability_state,
            lianyin_share::structs::sharing::AvailabilityState::Reachable
        );
    }

    #[test]
    fn catalog_update_explicit_stop_survives_history_eviction_until_new_intent() {
        let runtime = FavoriteSyncRuntime::default();
        let target = CatalogUpdateTarget::Library("stopped".into());
        let stopped = begin(&runtime, target.clone());
        let source = stopped.source.peer().unwrap().clone();
        let id = stopped.view().unwrap().operation_id;
        runtime.stop_catalog_operation(&id).unwrap();
        for index in 0..RETAINED_TERMINAL_OPERATIONS + 2 {
            begin(&runtime, CatalogUpdateTarget::Library(format!("other-{index}")))
                .abort(CatalogUpdateFailure::Cancelled)
                .unwrap();
        }
        assert!(runtime.catalog_operation(&id).unwrap().is_none());
        let attempt = |background, source: ContentSource| {
            runtime.begin_catalog_update(
                target.clone(),
                "Stopped".into(),
                source,
                uuid::Uuid::now_v7().to_string(),
                background,
                CatalogUpdatePolicy::Ask,
                None,
            )
        };
        assert!(
            attempt(true, source.clone()).is_err(),
            "recovery must respect explicit Stop"
        );
        let manual = attempt(false, source.clone()).unwrap().0;
        runtime
            .stop_catalog_operation(&manual.view().unwrap().operation_id)
            .unwrap();
        let mut changed = source;
        changed.updated_at += chrono::Duration::seconds(1);
        assert!(
            attempt(true, changed).is_ok(),
            "a new source version permits automatic work"
        );
    }

    #[tokio::test]
    async fn catalog_update_shutdown_joins_its_registered_worker_and_releases_review() {
        // T1: the production runtime owns a Tokio task, with no actors/network.
        let runtime = FavoriteSyncRuntime::default();
        let operation = begin(&runtime, CatalogUpdateTarget::Library("local".into()));
        operation
            .change(|state| {
                state.view.phase = CatalogUpdatePhase::Reviewing;
                Ok(())
            })
            .unwrap();
        let released = Arc::new(AtomicBool::new(false));
        let signal = released.clone();
        let worker = operation.clone();
        runtime
            .spawn_catalog_task(&operation, async move {
                worker.cancelled.cancelled().await;
                signal.store(true, Ordering::SeqCst);
            })
            .unwrap();
        runtime.shutdown_catalog_updates().await;
        assert!(released.load(Ordering::SeqCst));
        assert_eq!(operation.view().unwrap().phase, CatalogUpdatePhase::Aborted);
        assert!(runtime.spawn_catalog_task(&operation, async {}).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn cli_release_update_review_waits_without_claim_until_decision_or_shutdown() {
        // T1: virtual time exercises the real waiting owner, without a UI,
        // network, or a production clock abstraction introduced for this test.
        // Real Handler decisions are covered by the peer H3 journey.
        let runtime = FavoriteSyncRuntime::default();
        let operation = begin(&runtime, CatalogUpdateTarget::Library("detached".into()));
        operation
            .change(|state| {
                state.view.phase = CatalogUpdatePhase::Reviewing;
                Ok(())
            })
            .unwrap();
        let mut waiting = std::pin::pin!(operation.wait_for_review());
        assert!(futures_util::poll!(&mut waiting).is_pending());
        tokio::time::advance(Duration::from_secs(31)).await;
        assert!(
            futures_util::poll!(&mut waiting).is_pending(),
            "absent UI must not end review"
        );
        assert_eq!(operation.view().unwrap().phase, CatalogUpdatePhase::Reviewing);
        operation
            .change(|state| {
                state.view.phase = CatalogUpdatePhase::Fetching;
                Ok(())
            })
            .unwrap();
        operation.wake();
        waiting.await.unwrap();

        operation
            .change(|state| {
                state.view.phase = CatalogUpdatePhase::Reviewing;
                Ok(())
            })
            .unwrap();
        let mut waiting = std::pin::pin!(operation.wait_for_review());
        assert!(futures_util::poll!(&mut waiting).is_pending());
        runtime.shutdown_catalog_updates().await;
        assert!(waiting.await.is_err());
        assert_eq!(operation.view().unwrap().phase, CatalogUpdatePhase::Aborted);
    }
    #[test]
    fn catalog_update_superseded_terminal_cannot_overwrite_new_sqlite_settlement() {
        // T1: deterministic owner handoff with a real isolated SQLite source;
        // no scheduling race or worker hook is needed to deliver the old result last.
        let directory = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(directory.path()).unwrap();
        let runtime = FavoriteSyncRuntime::default();
        let target = CatalogUpdateTarget::Library("settlement-library".into());
        let source = ContentSource {
            origin_endpoint_id: "peer".into(),
            origin_id: "remote".into(),
            mode: lianyin_share::structs::sharing::SharedContentMode::Cloned,
            ..Default::default()
        };
        let mut library = lianyin_share::structs::library::Library::empty("settlement-library".into());
        library.meta.path = "remote://peer/remote".into();
        library.private.source = Some(source.clone());
        db.create_library(&library).unwrap();
        let old = runtime
            .begin_catalog_update(
                target.clone(),
                "Scope".into(),
                source.clone(),
                "old".into(),
                false,
                CatalogUpdatePolicy::Ask,
                None,
            )
            .unwrap()
            .0;
        old.abort(CatalogUpdateFailure::Cancelled).unwrap();
        let new = runtime
            .begin_catalog_update(
                target.clone(),
                "Scope".into(),
                source,
                "new".into(),
                false,
                CatalogUpdatePolicy::Ask,
                None,
            )
            .unwrap()
            .0;
        new.change(|state| {
            state.view.enumeration_complete = true;
            Ok(())
        })
        .unwrap();
        runtime
            .settle_peer_catalog_operation(&new, &db, None, Some(&Default::default()))
            .unwrap();
        let settled = db.get_catalog_update_source(&target).unwrap().unwrap();
        assert_eq!(
            settled.content_sync_state,
            lianyin_share::structs::sharing::ContentSyncState::Synced
        );
        runtime
            .settle_catalog_operation(&old, &db, Some(CatalogUpdateFailure::FetchFailed))
            .unwrap();
        runtime.settle_catalog_operation(&old, &db, None).unwrap();
        assert_eq!(db.get_catalog_update_source(&target).unwrap().unwrap(), settled);
    }
}
