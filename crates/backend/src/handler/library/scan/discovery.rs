mod scoped;
pub(super) use scoped::scan_files_scoped;

use crate::db::{AppDb, ScanPathGuard};
use anyhow::Result;
use lianyin_share::structs::{
    music::Music,
    resource::{ResourceFileVersion, ResourceObservation},
};
use std::collections::BTreeSet;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ScanOutcome {
    Completed(usize),
    Stopped,
}

#[derive(Debug, PartialEq, Eq)]
enum ExistingMusicScanAction {
    Skip,
    RebindAndSkip,
    RefreshMetadata,
}

fn existing_music_scan_action(
    existing_mtime: u64,
    current_mtime: u64,
    existing_size: u64,
    current_size: u64,
    existing_library_id: Option<&str>,
    resolved_library_id: Option<&str>,
) -> ExistingMusicScanAction {
    if current_mtime != existing_mtime || current_size != existing_size {
        ExistingMusicScanAction::RefreshMetadata
    } else if existing_library_id != resolved_library_id {
        ExistingMusicScanAction::RebindAndSkip
    } else {
        ExistingMusicScanAction::Skip
    }
}

// AppDb owns the batch transaction and its FTS effects. Counts describe committed
// rows; failed batches are returned to the scan owner, never reported as success.
fn commit_scan_batch(
    db: &AppDb,
    batch: &[(
        Music,
        ResourceFileVersion,
        Option<ResourceObservation>,
        Option<ScanPathGuard>,
    )],
    on_commit: &impl Fn(),
) -> Result<BTreeSet<String>> {
    let committed = db.observe_scan_page(batch)?;
    if committed.observed {
        on_commit();
    }
    Ok(committed.changed_libraries)
}

#[cfg(test)]
async fn scan_files(
    db: &AppDb,
    root: &lianyin_share::structs::library::Library,
    _endpoint: &str,
    changed: &mut std::collections::BTreeSet<lianyin_share::structs::music::MusicId>,
) -> Result<usize> {
    let (result, committed) = scan_files_scoped(
        db.clone(),
        root.clone(),
        None,
        tokio_util::sync::CancellationToken::new(),
        None,
        || {},
    )
    .await;
    changed.extend(committed.music_ids);
    result.map(|outcome| match outcome {
        ScanOutcome::Completed(count) => count,
        ScanOutcome::Stopped => 0,
    })
}

#[cfg(test)]
mod tests;
