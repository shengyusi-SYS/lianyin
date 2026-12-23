//! Storage finalization shared by activated and startup-recovery exits.

use anyhow::{Context, Result};
use tracing::info;

use super::storage::StorageOwner;

/// Apply a pending reset after writers have finished, and checkpoint the WAL.
/// A failed reset leaves its existing marker for the next open to retry.
pub fn finish_storage(storage: &StorageOwner) -> Result<()> {
    let db = storage.app_db();
    let reset = db.complete_factory_reset();
    let flush = db.flush_storage();
    reset.context("completing pending reset")?;
    flush.context("checkpointing storage at shutdown")?;
    info!("SQLite WAL checkpoint complete");
    Ok(())
}
