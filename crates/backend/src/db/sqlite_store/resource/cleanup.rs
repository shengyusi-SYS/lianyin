//! Physical effects stay behind the SQLite writer barrier and exact observation.
use super::{SqliteStore, nonnegative_integer};
use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    invoke::*,
    music::MusicId,
    resource::{ResourceFileVersion, ResourceObservation},
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::{
    fs::{File, OpenOptions, TryLockError},
    io::ErrorKind,
    path::{Path, PathBuf},
};

pub(super) fn remove_locked(path: &Path, expected: Option<ResourceFileVersion>) -> (ResourceFileDeleteOutcome, u64) {
    use ResourceFileDeleteOutcome::*;
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Err(error) if error.kind() == ErrorKind::NotFound => return (AlreadyMissing, 0),
        _ => return (Failed, 0),
    }
    let file = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return (AlreadyMissing, 0),
        Err(_) => return (Failed, 0),
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return (Busy, 0),
        Err(_) => return (Failed, 0),
    }
    let version = match file
        .metadata()
        .map_err(anyhow::Error::from)
        .and_then(|m| lianyin_media::file_identity::resource_file_version(&m).map_err(Into::into))
    {
        Ok(version) => version,
        Err(_) => return (Failed, 0),
    };
    if expected.is_some_and(|expected| expected != version) {
        return (Changed, 0);
    }
    // Recheck the name as well as the opened inode before unlinking.
    if std::fs::metadata(path)
        .ok()
        .and_then(|m| lianyin_media::file_identity::resource_file_version(&m).ok())
        != Some(version)
    {
        return (Changed, 0);
    }
    let size = if expected.is_none() && is_audio_part(path) {
        crate::resource_publication::partial::recorded_bytes(path, version)
    } else {
        version.size
    };
    match std::fs::remove_file(path) {
        Ok(()) => (Deleted, size),
        Err(error) if error.kind() == ErrorKind::NotFound => (AlreadyMissing, 0),
        Err(_) => (Failed, 0),
    }
}
pub(super) fn account(
    result: &mut ClearAudioCacheReturn,
    outcome: ResourceFileDeleteOutcome,
    bytes: u64,
    deleted: bool,
) {
    if deleted {
        result.deleted_files += 1;
        result.deleted_bytes += bytes;
    }
    use ResourceFileDeleteOutcome::*;
    match outcome {
        Deleted => {}
        AlreadyMissing => result.missing += 1,
        Changed => result.changed += 1,
        Busy => result.busy += 1,
        Failed => result.failed += 1,
    }
}
fn observed_file(path: &Path) -> Result<ResourceFileVersion> {
    Ok(lianyin_media::file_identity::resource_file_version(
        &std::fs::metadata(path)?,
    )?)
}

fn cache_source(
    tx: &Connection,
    observation: ResourceObservation,
    key: &lianyin_share::structs::resource::FileContentKey,
) -> Result<Option<PathBuf>> {
    tx.query_row(
        "SELECT local_path FROM music_resource_instance WHERE id=?1 AND retention='cache'
             AND observation_revision=?2 AND content_digest=?3",
        params![
            observation.instance_id,
            i64::try_from(observation.revision)?,
            key.digest()
        ],
        |row| row.get::<_, String>(0).map(PathBuf::from),
    )
    .optional()
    .map_err(Into::into)
}

fn is_audio_part(path: &Path) -> bool {
    path.file_name().and_then(|name| name.to_str()).is_some_and(|name| {
        name.strip_prefix("resource-")
            .and_then(|name| name.strip_suffix(".part"))
            .is_some_and(|name| !name.is_empty())
    }) || relay_lease(path).is_some()
}

/// The decoder removes its downloadbuffer file on normal close. Its six
/// substituted characters are owned by GStreamer, not an audio version.
fn relay_lease(path: &Path) -> Option<PathBuf> {
    let (lease, random) = path.file_name()?.to_str()?.rsplit_once("-relay-")?;
    (lease.starts_with("resource-") && lease.ends_with(".part") && random.len() == 6)
        .then(|| path.with_file_name(lease))
}

fn audio_part_directories(conn: &Connection, cache: &Path) -> Result<Vec<PathBuf>> {
    let mut directories = vec![cache.join(".tmp")];
    let mut statement = conn.prepare_cached(
        "SELECT path FROM library WHERE is_default=1 AND enabled=1 AND parent_id IS NULL \
         AND source IS NULL AND path<>'' AND NOT EXISTS(SELECT 1 FROM external_source_root e WHERE e.library_id=library.id)"
    )?;
    for path in statement.query_map([], |row| row.get::<_, String>(0))? {
        let directory = Path::new(&path?).join(".tmp");
        if !directories.contains(&directory) {
            directories.push(directory);
        }
    }
    Ok(directories)
}

impl SqliteStore {
    pub(crate) fn cleanup_incomplete_audio_parts(&self, protected: &[PathBuf]) -> Result<()> {
        self.cleanup_incomplete_audio_parts_with_observer(protected, |_| {})
    }

    // Observe enumeration only after the directory snapshot has released SQLite.
    pub(super) fn cleanup_incomplete_audio_parts_with_observer(
        &self,
        protected: &[PathBuf],
        mut before_enumerate: impl FnMut(&Path),
    ) -> Result<()> {
        let directories = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
            audio_part_directories(&conn, &self.audio_cache_dir)?
        };
        for directory in directories {
            before_enumerate(&directory);
            let entries = match std::fs::read_dir(directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            for entry in entries {
                let entry = entry?;
                let path = entry.path();
                if !is_audio_part(&path)
                    || protected.contains(&path)
                    || !entry.file_type()?.is_file()
                    || path.with_extension("ranges").try_exists()?
                {
                    continue;
                }
                if let Some((ResourceFileDeleteOutcome::Failed, _)) = self.remove_unregistered_audio_part(&path)? {
                    tracing::warn!("incomplete acquisition startup cleanup failed");
                }
            }
        }
        Ok(())
    }

    fn remove_unregistered_audio_part(&self, path: &Path) -> Result<Option<(ResourceFileDeleteOutcome, u64)>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(lease) = relay_lease(path) {
            if lease.parent() != Some(self.audio_cache_dir.join(".tmp").as_path()) {
                return Ok(None);
            }
            // Opening and locking the lease uses the same writer barrier.
            // A live decoder is counted once by its lease, not once per buffer.
            match File::open(lease) {
                Ok(file) => match file.try_lock_shared() {
                    Ok(()) => {}
                    Err(TryLockError::WouldBlock) => return Ok(None),
                    Err(TryLockError::Error(error)) => return Err(error.into()),
                },
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let registered: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE local_path=?1)",
            params![lianyin_share::normalize_path(path)],
            |row| row.get(0),
        )?;
        // Keep the progress removal in the same barrier as opening that version.
        let result = (!registered).then(|| remove_locked(path, None));
        if matches!(
            result,
            Some((
                ResourceFileDeleteOutcome::Deleted | ResourceFileDeleteOutcome::AlreadyMissing,
                _
            ))
        ) {
            crate::resource_publication::partial::forget(path);
            crate::resource_publication::forget_removed_file(&self.audio_cache_dir, path);
        }
        Ok(result)
    }

    pub(crate) fn open_versioned_audio_part(&self, key: blake3::Hash) -> Result<tempfile::NamedTempFile> {
        let path = crate::resource_publication::partial::versioned_path(&self.audio_cache_dir, key);
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // The publication owner retires the index before releasing its file lock.
        // Without an index only a new, empty part can be claimed here.
        let existing = path.try_exists()?;
        if !existing {
            crate::resource_publication::partial::forget(&path);
        } else if !path.with_extension("ranges").try_exists()? {
            anyhow::bail!("audio part owned by publisher or pending cleanup");
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(!existing)
            .open(&path)?;
        file.try_lock()?;
        let mut part = tempfile::NamedTempFile::from_parts(file, tempfile::TempPath::try_from_path(path)?);
        part.disable_cleanup(existing);
        tx.commit()?;
        Ok(part)
    }

    pub(crate) fn create_locked_audio_part(&self, directory: &Path) -> Result<tempfile::NamedTempFile> {
        self.create_locked_audio_part_with_observer(directory, |_| {})
    }

    // The observer is a deterministic test seam at the otherwise unobservable
    // visible-but-not-yet-locked boundary; production always passes a no-op.
    pub(super) fn create_locked_audio_part_with_observer(
        &self,
        directory: &Path,
        after_create: impl FnOnce(&Path),
    ) -> Result<tempfile::NamedTempFile> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let file = tempfile::Builder::new()
            .prefix("resource-")
            .suffix(".part")
            .tempfile_in(directory)?;
        after_create(file.path());
        // Windows shared locks prohibit writes even through the owning handle.
        file.as_file().lock()?;
        tx.commit()?;
        Ok(file)
    }

    /// The completed writer keeps its actual handle; the database writer barrier
    /// excludes cache/part cleanup across the exclusive-to-shared lock gap.
    pub(crate) fn prepare_completed_audio_for_publication(&self, file: &File) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        file.unlock()?;
        file.lock_shared()?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn audio_cache_stats(&self) -> Result<AudioCacheStats> {
        // Only materialize the cache index. A library with millions of tracks
        // must not duplicate every local path to count temporary storage.
        let cache = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
            conn.prepare_cached("SELECT local_path FROM music_resource_instance WHERE retention='cache'")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<std::collections::HashSet<_>>>()?
        };
        let mut stats = AudioCacheStats::default();
        for path in &cache {
            match File::open(path).and_then(|file| file.metadata()) {
                Ok(metadata) if metadata.is_file() => {
                    stats.files += 1;
                    stats.bytes += metadata.len();
                }
                Ok(_) => {}
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        if self.audio_cache_dir.exists() {
            for entry in super::directory_cleanup::audio_files(&self.audio_cache_dir) {
                let entry = entry?;
                let path = lianyin_share::normalize_path(entry.path());
                if cache.contains(&path) {
                    continue;
                }
                // An untracked file can be cleaned, a non-cache owner cannot.
                let registered: bool = self
                    .conn
                    .lock()
                    .map_err(|_| anyhow!("SQLite connection lock poisoned"))?
                    .prepare_cached("SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE local_path=?1)")?
                    .query_row([path], |row| row.get(0))?;
                if !registered {
                    stats.files += 1;
                    stats.bytes += entry.metadata()?.len();
                }
            }
        }
        let directory = self.audio_cache_dir.join(".tmp");
        match std::fs::read_dir(directory) {
            Ok(entries) => {
                for entry in entries {
                    let entry = entry?;
                    if !is_audio_part(&entry.path()) {
                        continue;
                    }
                    let metadata = match entry.metadata() {
                        Ok(metadata) if metadata.is_file() => metadata,
                        Ok(_) => continue,
                        Err(error) if error.kind() == ErrorKind::NotFound => continue,
                        Err(error) => return Err(error.into()),
                    };
                    let version = lianyin_media::file_identity::resource_file_version(&metadata)?;
                    stats.bytes += crate::resource_publication::partial::recorded_bytes(&entry.path(), version);
                }
            }
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(stats)
    }
    /// Recovery can undo its own placement only while the original cache
    /// observation still owns the bytes and no scanner has adopted the target.
    pub(crate) fn discard_unregistered_promotion(
        &self,
        source: ResourceObservation,
        key: &lianyin_share::structs::resource::FileContentKey,
        target: &Path,
        version: ResourceFileVersion,
    ) -> Result<bool> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let Some(original) = cache_source(&tx, source, key)? else {
            return Ok(false);
        };
        let registered: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE local_path=?1)",
            [lianyin_share::normalize_path(target)],
            |row| row.get(0),
        )?;
        if registered
            || !original.try_exists()?
            || observed_file(&original)? != source.file_version
            || observed_file(target)? != version
        {
            return Ok(false);
        }
        std::fs::remove_file(target)?;
        Ok(true)
    }

    /// A saved replacement already owns these bytes. Retire only the original
    /// cache name. Current readers keep their open handles across the unlink.
    pub(crate) fn retire_promoted_cache(
        &self,
        observation: ResourceObservation,
        key: &lianyin_share::structs::resource::FileContentKey,
        saved: &Path,
    ) -> Result<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let source = cache_source(&tx, observation, key)?;
        let Some(source) = source else { return Ok(()) };
        let target: ResourceFileVersion = tx.query_row(
            "SELECT observed_size, modified_ns FROM music_resource_instance
             WHERE local_path=?1 AND content_digest=?2 AND retention<>'cache' AND library_id IS NOT NULL",
            params![lianyin_share::normalize_path(saved), key.digest()],
            |row| {
                Ok(ResourceFileVersion {
                    size: nonnegative_integer(row, 0)?,
                    modified_ns: row.get::<_, Option<i64>>(1)?.map(|v| v as u64),
                })
            },
        )?;
        anyhow::ensure!(
            observed_file(saved)? == target,
            "saved audio changed before cache retirement"
        );
        let source = source.as_path();
        if source.try_exists()? {
            anyhow::ensure!(
                source.parent() == Some(self.audio_cache_dir.as_path())
                    && observed_file(source)? == observation.file_version,
                "promoted cache changed"
            );
            std::fs::remove_file(source)?;
        }
        tx.execute(
            "DELETE FROM music_resource_instance WHERE id=?1",
            [observation.instance_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn remove_resource_file(
        &self,
        observation: ResourceObservation,
        cache_only: bool,
    ) -> Result<(ResourceFileDeleteOutcome, u64, Option<MusicId>, bool)> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx.query_row("SELECT local_path, music_id, library_id, observation_revision, observed_size, modified_ns, retention FROM music_resource_instance WHERE id=?1", [observation.instance_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<MusicId>>(1)?, row.get::<_, Option<String>>(2)?, nonnegative_integer(row,3)?, ResourceFileVersion { size: nonnegative_integer(row,4)?, modified_ns: row.get::<_, Option<i64>>(5)?.map(|n| n as u64) }, row.get::<_, String>(6)?))).optional()?;
        let Some((path, owner, library, revision, version, retention)) = row else {
            return Ok((ResourceFileDeleteOutcome::AlreadyMissing, 0, None, false));
        };
        if revision != observation.revision
            || version != observation.file_version
            || (cache_only && retention != "cache")
        {
            return Ok((ResourceFileDeleteOutcome::Changed, 0, owner, false));
        }
        let (outcome, bytes) = remove_locked(Path::new(&path), Some(version));
        let deleted = outcome == ResourceFileDeleteOutcome::Deleted;
        if matches!(
            outcome,
            ResourceFileDeleteOutcome::Deleted | ResourceFileDeleteOutcome::AlreadyMissing
        ) {
            self.invalidate_scan_path(&lianyin_share::normalize_path_string(&path));
            crate::resource_publication::forget_removed_file(&self.audio_cache_dir, Path::new(&path));
            let settlement = (|| -> Result<()> {
                tx.execute(
                    "DELETE FROM music_resource_instance WHERE id=?1",
                    [observation.instance_id],
                )?;
                if let Some(library) = library {
                    super::recompute_library_stats(&tx, &library)?;
                }
                tx.commit()?;
                Ok(())
            })();
            if let Err(error) = settlement {
                tracing::warn!(%error, "resource deletion bookkeeping failed; retain actual filesystem result");
                return Ok((ResourceFileDeleteOutcome::Failed, bytes, owner, deleted));
            }
        }
        Ok((outcome, bytes, owner, deleted))
    }
    pub(crate) fn delete_music_resource_file(
        &self,
        observation: ResourceObservation,
    ) -> Result<DeleteMusicResourceFileReturn> {
        let (mut outcome, deleted_bytes, owner, _) = self.remove_resource_file(observation, false)?;
        let detail = match owner
            .map(|id| self.get_music_resource_detail(&MusicFileDetailTarget::Music(id)))
            .transpose()
        {
            Ok(detail) => detail.flatten(),
            Err(error) => {
                tracing::warn!(%error, "resource deletion detail refresh failed");
                outcome = ResourceFileDeleteOutcome::Failed;
                None
            }
        };
        Ok(DeleteMusicResourceFileReturn {
            outcome,
            deleted_bytes,
            detail,
        })
    }
    pub(crate) fn clear_audio_cache(&self) -> Result<ClearAudioCacheReturn> {
        let (observations, directories) = {
            let conn = self
                .conn
                .lock()
                .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
            let observations = conn.prepare_cached("SELECT id, observation_revision, observed_size, modified_ns FROM music_resource_instance WHERE retention='cache' ORDER BY id")?.query_map([], |row| super::observation_from_row(row,0,1))?.collect::<rusqlite::Result<Vec<_>>>()?;
            let directories = audio_part_directories(&conn, &self.audio_cache_dir)?;
            (observations, directories)
        };
        let mut result = ClearAudioCacheReturn::default();
        for observation in observations {
            match self.remove_resource_file(observation, true) {
                Ok((outcome, bytes, _, deleted)) => account(&mut result, outcome, bytes, deleted),
                Err(_) => result.failed += 1,
            }
        }
        self.clear_unregistered_audio_directory(&self.audio_cache_dir, &mut result)?;
        for directory in directories {
            let entries = match std::fs::read_dir(directory) {
                Ok(entries) => entries,
                Err(error) if error.kind() == ErrorKind::NotFound => continue,
                Err(_) => {
                    result.failed += 1;
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(_) => {
                        result.failed += 1;
                        continue;
                    }
                };
                if !is_audio_part(&entry.path()) || !entry.file_type().is_ok_and(|kind| kind.is_file()) {
                    continue;
                }
                let effect = self.remove_unregistered_audio_part(&entry.path());
                match effect {
                    Ok(Some((outcome, bytes))) => account(
                        &mut result,
                        outcome,
                        bytes,
                        outcome == ResourceFileDeleteOutcome::Deleted,
                    ),
                    Ok(None) => {}
                    Err(_) => result.failed += 1,
                }
            }
        }
        Ok(result)
    }
}
