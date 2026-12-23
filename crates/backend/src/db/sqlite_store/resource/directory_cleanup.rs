//! Folder-scoped audio cleanup shares the ordinary resource deletion settlement.
use super::cleanup::{account, remove_locked};
use super::{SqliteStore, nonnegative_integer};
use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    invoke::*,
    resource::{ResourceFileVersion, ResourceObservation},
};
use rusqlite::{OptionalExtension, TransactionBehavior};
use std::path::Path;

pub(super) fn audio_files(directory: &Path) -> impl Iterator<Item = walkdir::Result<walkdir::DirEntry>> {
    walkdir::WalkDir::new(directory)
        .min_depth(1)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| entry.file_name() != ".tmp")
        .filter(|entry| {
            entry.as_ref().map_or(true, |entry| {
                entry.file_type().is_file() && lianyin_media::metadata::is_audio_file(entry.path())
            })
        })
}

impl SqliteStore {
    pub(crate) fn main_library_audio_stats(&self) -> Result<AudioCacheStats> {
        let mut stats = AudioCacheStats::default();
        if let Some(library) = self.find_default_library()? {
            let directory = Path::new(&library.meta.path);
            if !directory.exists() {
                return Ok(stats);
            }
            for entry in audio_files(directory) {
                let metadata = entry?.metadata()?;
                stats.files += 1;
                stats.bytes += metadata.len();
            }
        }
        Ok(stats)
    }

    pub(crate) fn clear_main_library_audio(&self) -> Result<ClearAudioCacheReturn> {
        let mut result = ClearAudioCacheReturn::default();
        if let Some(library) = self.find_default_library()? {
            self.clear_audio_directory(Path::new(&library.meta.path), false, &mut result)?;
        }
        Ok(result)
    }

    pub(super) fn clear_unregistered_audio_directory(
        &self,
        directory: &Path,
        result: &mut ClearAudioCacheReturn,
    ) -> Result<()> {
        self.clear_audio_directory(directory, true, result)
    }

    fn clear_audio_directory(
        &self,
        directory: &Path,
        unregistered_only: bool,
        result: &mut ClearAudioCacheReturn,
    ) -> Result<()> {
        if !directory.exists() {
            return Ok(());
        }
        for entry in audio_files(directory) {
            let entry = match entry {
                Ok(entry) => entry,
                Err(_) => {
                    result.failed += 1;
                    continue;
                }
            };
            let effect = (|| -> Result<_> {
                let mut conn = self
                    .conn
                    .lock()
                    .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                let observation = tx.query_row(
                    "SELECT id, observation_revision, observed_size, modified_ns FROM music_resource_instance WHERE local_path=?1",
                    [lianyin_share::normalize_path(entry.path())],
                    |row| Ok(ResourceObservation { instance_id: row.get(0)?, revision: nonnegative_integer(row, 1)?, file_version: ResourceFileVersion { size: nonnegative_integer(row, 2)?, modified_ns: row.get::<_, Option<i64>>(3)?.map(|n| n as u64) } }),
                ).optional()?;
                if let Some(observation) = observation {
                    drop(tx);
                    drop(conn);
                    if unregistered_only {
                        return Ok(None);
                    }
                    return self
                        .remove_resource_file(observation, false)
                        .map(|(outcome, bytes, _, deleted)| Some((outcome, bytes, deleted)));
                }
                // Reset can leave ordinary files with no database registration.
                // Hold the same writer barrier as publication while removing them.
                let (outcome, bytes) = remove_locked(entry.path(), None);
                if matches!(
                    outcome,
                    ResourceFileDeleteOutcome::Deleted | ResourceFileDeleteOutcome::AlreadyMissing
                ) {
                    self.invalidate_scan_path(&lianyin_share::normalize_path(entry.path()));
                    crate::resource_publication::forget_removed_file(&self.audio_cache_dir, entry.path());
                }
                Ok(Some((outcome, bytes, outcome == ResourceFileDeleteOutcome::Deleted)))
            })();
            match effect {
                Ok(Some((outcome, bytes, deleted))) => account(result, outcome, bytes, deleted),
                Ok(None) => {}
                Err(_) => result.failed += 1,
            }
        }
        Ok(())
    }
}
