//! Short-lived lookup and admission; never wait for an operation or the DB here.
use super::{CatalogOperation, CatalogOperationSource};
use anyhow::{Result, anyhow, ensure};
use lianyin_share::structs::catalog_metadata::CatalogUpdateTarget;
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex, MutexGuard, Weak},
};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
pub(crate) struct CatalogOperations {
    registry: Mutex<CatalogRegistry>,
    pub(super) shutdown: CancellationToken,
    pub(super) tasks: Mutex<JoinSet<()>>,
}

#[derive(Default)]
pub(super) struct CatalogRegistry {
    pub(super) operations: HashMap<String, Arc<CatalogOperation>>,
    pub(super) stopped: HashMap<CatalogUpdateTarget, CatalogOperationSource>,
    targets: HashMap<CatalogUpdateTarget, Weak<CatalogTargetHandle>>,
    // Retention index only. The operation state remains the sole phase owner.
    terminal_ids: BTreeSet<String>,
}

pub(super) struct CatalogTargetHandle {
    pub(super) target: CatalogUpdateTarget,
    serial: Mutex<()>,
}

impl CatalogTargetHandle {
    pub(super) fn lock(&self) -> Result<MutexGuard<'_, ()>> {
        self.serial.lock().map_err(|_| anyhow!("catalog target lock poisoned"))
    }
}

impl CatalogOperations {
    pub(super) fn lock(&self) -> Result<MutexGuard<'_, CatalogRegistry>> {
        self.registry
            .lock()
            .map_err(|_| anyhow!("catalog runtime lock poisoned"))
    }

    pub(super) fn target(&self, target: &CatalogUpdateTarget) -> Result<Arc<CatalogTargetHandle>> {
        let mut registry = self.lock()?;
        if let Some(handle) = registry.targets.get(target).and_then(Weak::upgrade) {
            return Ok(handle);
        }
        registry.targets.retain(|_, handle| handle.strong_count() != 0);
        let handle = Arc::new(CatalogTargetHandle {
            target: target.clone(),
            serial: Mutex::new(()),
        });
        registry.targets.insert(target.clone(), Arc::downgrade(&handle));
        Ok(handle)
    }

    pub(super) fn for_target(&self, target: &CatalogUpdateTarget) -> Result<Vec<Arc<CatalogOperation>>> {
        Ok(self
            .lock()?
            .operations
            .values()
            .filter(|op| &op.target.target == target)
            .cloned()
            .collect())
    }

    pub(super) fn for_endpoint(&self, endpoint: &str) -> Result<Vec<Arc<CatalogOperation>>> {
        Ok(self
            .lock()?
            .operations
            .values()
            .filter(|op| op.source.endpoint_id() == Some(endpoint))
            .cloned()
            .collect())
    }

    pub(super) fn for_zone(
        &self,
        target: &lianyin_share::structs::zone_control::ZoneTarget,
    ) -> Result<Vec<Arc<CatalogOperation>>> {
        Ok(self
            .lock()?
            .operations
            .values()
            .filter(
                |op| matches!(&op.target.target, CatalogUpdateTarget::ZoneExact { target: zone, .. } if zone == target),
            )
            .cloned()
            .collect())
    }

    /// Caller holds this operation's target gate through the subsequent commit.
    pub(super) fn is_current(&self, operation: &CatalogOperation) -> Result<bool> {
        let registry = self.lock()?;
        Ok(registry
            .operations
            .get(&operation.id)
            .is_some_and(|registered| std::ptr::eq(registered.as_ref(), operation))
            && !registry
                .operations
                .values()
                .any(|other| other.id > operation.id && other.target.target == operation.target.target))
    }

    pub(super) fn register(&self, operation: Arc<CatalogOperation>) -> Result<()> {
        let mut registry = self.lock()?;
        ensure!(!self.shutdown.is_cancelled(), "catalog runtime is stopping");
        while registry.terminal_ids.len() > super::RETAINED_TERMINAL_OPERATIONS {
            if let Some(id) = registry.terminal_ids.pop_first() {
                registry.operations.remove(&id);
            }
        }
        registry.operations.insert(operation.id.clone(), operation);
        Ok(())
    }

    /// Called only after dropping the state guard. A live worker retains its
    /// target gate even after the registry evicts this terminal view.
    pub(super) fn record_terminal(&self, operation: &CatalogOperation) -> Result<()> {
        let mut registry = self.lock()?;
        if registry
            .operations
            .get(&operation.id)
            .is_some_and(|registered| std::ptr::eq(registered.as_ref(), operation))
        {
            registry.terminal_ids.insert(operation.id.clone());
        }
        Ok(())
    }
}
