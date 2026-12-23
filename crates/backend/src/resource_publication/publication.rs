//! Complete-file handoff, durable receipts and lifecycle-owned publication.
use super::*;
use crate::db::AcquiredFileFacts;
use anyhow::{Context, Result, ensure};
use lianyin_share::structs::resource::ResourceObservation;
use lianyin_share::structs::{
    invoke::ParentFilter,
    resource::{MusicIdentityRedirect, ResourceFileVersion, ResourceInstanceId},
};
use serde::{Deserialize, Serialize};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom};
mod placement;
mod promotion;
pub(crate) use promotion::save_to_library;
mod work;
pub(crate) use work::{PublicationSender, PublicationWork};

fn receipt_dir(db: &AppDb) -> PathBuf {
    db.audio_cache_dir().join(".publications")
}
fn receipts_exist(db: &AppDb) -> bool {
    std::fs::read_dir(receipt_dir(db)).is_ok_and(|mut entries| {
        entries.any(|entry| entry.is_ok_and(|entry| entry.path().extension().is_some_and(|ext| ext == "json")))
    })
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    music_id: MusicId,
    // Earlier receipts lack source facts. Never treat their computed digest as
    // independent evidence that the original response covered the whole file.
    #[serde(default)]
    facts: Option<AcquiredFileFacts>,
    #[serde(default)]
    skip_lossy_upscales: bool,
    #[serde(default)]
    promoting: Option<ResourceObservation>,
    library_id: Option<String>,
    retention: ResourceRetention,
    library_dir: PathBuf,
    part_path: PathBuf,
    final_path: Option<PathBuf>,
    file_version: ResourceFileVersion,
    #[serde(default)]
    final_version: Option<ResourceFileVersion>,
    expected_key: Option<FileContentKey>,
    content_key: Option<FileContentKey>,
    external: Option<(ResourceInstanceId, u64, crate::external_source::ExternalVersion)>,
    // Persist redirects before notification; retrying after a committed merge
    // must still refresh raw IDs retained by players and query consumers.
    confirmation: Option<(MusicId, Vec<MusicIdentityRedirect>)>,
}

#[cfg(any(target_os = "ios", test))]
impl Receipt {
    fn relocate(&mut self, paths: &crate::platform::ios_container_paths::ManagedContainerPaths) -> bool {
        let mut changed = false;
        for path in [&mut self.library_dir, &mut self.part_path]
            .into_iter()
            .chain(self.final_path.iter_mut())
        {
            if let Some(relocated) = paths.relocated(path) {
                *path = relocated;
                changed = true;
            }
        }
        changed
    }
}

#[cfg(any(target_os = "ios", test))]
fn relocate_receipt(
    path: &Path,
    receipt: &mut Receipt,
    paths: &crate::platform::ios_container_paths::ManagedContainerPaths,
) -> Result<()> {
    // The publisher owns the receipt lock; persist before any missing-file check.
    if receipt.relocate(paths) {
        save_receipt(path, receipt)?;
    }
    Ok(())
}
fn save_receipt(path: &Path, receipt: &Receipt) -> Result<()> {
    let mut file = NamedTempFile::new_in(path.parent().context("receipt directory missing")?)?;
    serde_json::to_writer(&mut file, receipt)?;
    file.flush()?;
    file.as_file().sync_all()?;
    file.persist(path).map_err(|e| e.error)?;
    Ok(())
}

pub(super) fn persist_and_publish(writer: &mut CacheWriter) -> Result<Option<PathBuf>> {
    let (file, receipt_path) = persist_completion(writer)?;
    // Shared handle survives the rename, SQL and notification handoff.
    let result = advance(
        &writer.db,
        &receipt_path,
        writer.finalize_notifier.as_ref(),
        Some(writer),
    );
    drop(file);
    result
}

fn persist_completion(writer: &mut CacheWriter) -> Result<(NamedTempFile, PathBuf)> {
    let policy = writer.policy.as_ref().context("presentation missing")?;
    let (library_id, library_dir, retention) = policy.destination(&writer.db);
    let file = writer.temp_file.as_mut().context("complete file missing")?;
    // Every error after completion retains bytes. The receipt is persisted before
    // changing any filename; an interrupted rename can be recovered from either name.
    file.disable_cleanup(true);
    file.flush()?;
    file.as_file().sync_all()?;
    writer.db.prepare_completed_audio_for_publication(file.as_file())?;
    let version = lianyin_media::file_identity::resource_file_version(&file.as_file().metadata()?)?;
    let directory = receipt_dir(&writer.db);
    std::fs::create_dir_all(&directory)?;
    let id = writer.acquisition_id.unwrap_or_else(uuid::Uuid::now_v7);
    let receipt_path = directory.join(format!("{id}.json"));
    let receipt = Receipt {
        music_id: writer.current_music_id.clone(),
        library_id,
        retention,
        library_dir,
        facts: Some(writer.facts.clone()),
        skip_lossy_upscales: policy.skip_lossy_upscales,
        promoting: None,
        part_path: file.path().to_owned(),
        final_path: None,
        file_version: version,
        final_version: None,
        expected_key: writer.expected_key.clone(),
        content_key: writer.sequential.then(|| {
            FileContentKey::from_blake3_hex(writer.hasher.finalize().to_hex().as_str())
                .expect("BLAKE3 emits a 256-bit digest")
        }),
        external: writer
            .external
            .as_ref()
            .map(|target| (target.instance_id, target.revision, target.version.clone())),
        confirmation: None,
    };
    save_receipt(&receipt_path, &receipt)?;
    super::partial::forget(file.path());
    Ok((
        writer.temp_file.take().context("persisted complete file missing")?,
        receipt_path,
    ))
}

#[cfg(test)]
pub(crate) fn recover_pending(db: &AppDb) -> bool {
    recover_pending_with_reporting(db, true)
}

fn recover_pending_with_reporting(db: &AppDb, report_failure: bool) -> bool {
    let entries = match std::fs::read_dir(receipt_dir(db)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return false,
        Err(error) => {
            if report_failure {
                warn!(%error, "complete-copy receipts unavailable");
            }
            return true;
        }
    };
    for entry in entries.flatten() {
        if entry.path().extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        if let Err(error) = advance(db, &entry.path(), &DefaultPublicationNotifier, None) {
            if report_failure {
                warn!(%error, "complete-copy recovery deferred");
            } else {
                debug!(%error, "complete-copy recovery still deferred");
            }
        }
    }
    receipts_exist(db)
}

fn advance(
    db: &AppDb,
    path: &Path,
    notifier: &dyn ResourcePublicationNotifier,
    writer: Option<&CacheWriter>,
) -> Result<Option<PathBuf>> {
    let _lock = publication_lock(path)?;
    advance_locked(db, path, notifier, writer)
}

fn publication_lock(path: &Path) -> Result<File> {
    // Stable lock name, separate from atomically replaced JSON.
    let lock_path = path.parent().context("receipt directory absent")?.join(".lock");
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;
    // Publication runs on a blocking worker and enters without a DB lock.
    // Wait for another publisher rather than reporting an unfinished handoff.
    // Cleanup must keep try_lock: it can already hold the SQLite writer barrier.
    lock.lock()?;
    Ok(lock)
}

fn advance_locked(
    db: &AppDb,
    path: &Path,
    notifier: &dyn ResourcePublicationNotifier,
    writer: Option<&CacheWriter>,
) -> Result<Option<PathBuf>> {
    let acquisition_id = receipt_id(path);
    let mut receipt: Receipt = match File::open(path) {
        Ok(file) => serde_json::from_reader(file)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    #[cfg(target_os = "ios")]
    relocate_receipt(
        path,
        &mut receipt,
        &crate::platform::ios_container_paths::ManagedContainerPaths::for_profile(
            db.audio_cache_dir()
                .parent()
                .context("audio-cache profile is missing")?,
        )?,
    )?;
    if receipt.confirmation.is_some()
        && let Some(saved) = &receipt.final_path
        && !saved.try_exists()?
    {
        // Registration already committed. A removed destination is terminal,
        // even when a promotion had not yet retired its private source.
        std::fs::remove_file(path)?;
        return Ok(None);
    }
    let existing = receipt
        .final_path
        .as_ref()
        .filter(|p| p.is_file())
        .unwrap_or(&receipt.part_path)
        .clone();
    let file = match File::open(&existing) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            // Explicit cleanup owns removal. A receipt never recreates bytes.
            debug!(acquisition_id, "publication skipped after file removal");
            std::fs::remove_file(path)?;
            return Ok(None);
        }
        Err(error) => return Err(error.into()),
    };
    file.try_lock_shared()?;
    let version = lianyin_media::file_identity::resource_file_version(&file.metadata()?)?;
    let expected_version = if receipt.final_path.as_ref() == Some(&existing) {
        receipt.final_version.unwrap_or(receipt.file_version)
    } else {
        receipt.file_version
    };
    if version != expected_version {
        return hold_for_review(path, "file observation changed");
    }
    if existing == receipt.part_path && receipt.promoting.is_none() {
        // A crash can occur between persisting the receipt and retiring its index.
        super::partial::forget(&existing);
    }
    if let Some((music_id, _)) = receipt.confirmation.clone() {
        deliver_confirmation(
            db,
            path,
            notifier,
            &mut receipt,
            ResourceContentConfirmation::Confirmed {
                music_id,
                redirects: Vec::new(),
            },
        )?;
        return Ok(Some(existing));
    }
    // If SQLite committed but the receipt did not, resume only notification.
    // Never relocate an already registered, user-owned file after a setting change.
    if receipt.final_path.as_ref() == Some(&existing)
        && let Some(key) = &receipt.content_key
        && let Some(candidate) = db.local_resources_for_content_key(key)?.into_iter().find(|candidate| {
            matches!(&candidate.locator, ResourceLocator::LocalFile { path } if Path::new(path) == existing)
                && candidate.observation.is_some_and(|obs| obs.file_version == version)
                && candidate.retention == Some(receipt.retention)
        })
    {
        let confirmation = db.resource_publication_confirmation(&candidate.music_id)?;
        deliver_confirmation(db, path, notifier, &mut receipt, confirmation)?;
        log_registration(acquisition_id, &receipt, candidate.retention, false);
        return Ok(Some(existing));
    }
    let acquisition = receipt.promoting.is_none() && receipt.facts.is_some();
    if receipt.facts.is_none() {
        if receipt.expected_key.is_none() {
            return hold_for_review(path, "legacy completion lacks independent proof");
        }
        receipt.content_key = None;
        receipt.facts = Some(AcquiredFileFacts::default());
    }
    let content_key = if let Some(key) = receipt.content_key.clone() {
        key
    } else {
        use lianyin_media::file_identity::{FileIdentityCheck, hash_file_for_observation};
        let FileIdentityCheck::Verified { content_key, .. } = hash_file_for_observation(&existing, version)? else {
            return hold_for_review(path, "observation changed during verification");
        };
        receipt.content_key = Some(content_key.clone());
        save_receipt(path, &receipt)?;
        content_key
    };
    if receipt
        .expected_key
        .as_ref()
        .is_some_and(|expected| expected != &content_key)
    {
        if let Some(writer) = writer {
            let _ = writer.verification.set(Verification::Mismatch);
        }
        warn!(
            acquisition_id,
            "acquired content differs from selected file, discarding invalid acquisition"
        );
        if receipt.promoting.is_none()
            && existing == receipt.part_path
            && existing
                .parent()
                .is_some_and(|p| p == db.audio_cache_dir().join(".tmp"))
        {
            drop(file);
            if let Err(error) = std::fs::remove_file(&existing) {
                warn!(%error, "invalid acquisition left to temporary-file cleanup");
            }
        }
        std::fs::remove_file(path)?;
        return Ok(None);
    }
    if let Some(writer) = writer {
        let _ = writer.verification.set(Verification::Verified(content_key.clone()));
    }
    let facts = receipt.facts.get_or_insert_default();
    facts.derivation = facts.derivation.merged(db.file_derivation(&content_key)?);
    let filtered = receipt.skip_lossy_upscales && facts.derivation.is_lossy_upscale();
    if acquisition {
        facts
            .filtered_on_acquisition
            .get_or_insert(receipt.retention == ResourceRetention::Solidified && filtered);
    }
    // Independent copy registration must not depend on the source still being
    // online. Updating the original observation remains strictly version guarded.
    if let Some((instance_id, revision, version)) = receipt.external.clone() {
        let target = crate::external_source::http::ExternalReadTarget {
            music_id: receipt.music_id.clone(),
            instance_id,
            revision,
            version,
            file_size: receipt.file_version.size,
            resource: Default::default(),
        };
        match db.confirm_external_content(&target, &content_key) {
            Ok(confirmation) => notifier.resource_published(confirmation),
            Err(error) => {
                debug!(%error, "original source observation no longer confirmable; publishing independent copy")
            }
        }
    }
    if receipt.retention == ResourceRetention::Solidified && (filtered || !placement::eligible(db, &receipt)?) {
        if let Some(source) = receipt.promoting {
            if receipt.final_path.as_ref() == Some(&existing)
                && !db.discard_unregistered_promotion(source, &content_key, &existing, version)?
            {
                return hold_for_review(path, "interrupted promotion no longer owns both files");
            }
            std::fs::remove_file(path)?;
            anyhow::bail!("main library no longer available for promotion");
        }
        debug!(
            acquisition_id,
            filtered, "automatic save unavailable, retaining private cache"
        );
        placement::downgrade(db, path, &mut receipt, &existing, version)?;
    }

    if receipt.final_path.is_none() {
        if let Some((reused, confirmation, retention)) = placement::reuse_complete_file(db, &receipt, &content_key)? {
            receipt.final_path = Some(reused.clone());
            receipt.final_version = Some(lianyin_media::file_identity::resource_file_version(
                &std::fs::metadata(&reused)?,
            )?);
            deliver_confirmation(db, path, notifier, &mut receipt, confirmation)?;
            log_registration(acquisition_id, &receipt, retention, true);
            return Ok(Some(reused));
        }
    }
    let hint = writer.and_then(|w| w.format_hint.as_deref());
    let copied = match placement::place(db, path, &mut receipt, &existing, &file, hint) {
        Err(error)
            if receipt.retention == ResourceRetention::Solidified
                && receipt.promoting.is_none()
                && existing == receipt.part_path
                && existing.is_file() =>
        {
            warn!(acquisition_id, %error, "main library placement failed, retaining a private cache");
            placement::downgrade(db, path, &mut receipt, &existing, version)?;
            placement::place(db, path, &mut receipt, &existing, &file, hint)?
        }
        result => result?,
    };
    let final_path = receipt.final_path.clone().context("publication filename absent")?;
    let input = crate::db::AcquiredMusicResourceInput {
        music_id: receipt.music_id.clone(),
        library_id: receipt.library_id.clone(),
        retention: receipt.retention,
        local_path: lianyin_share::normalize_path(&final_path),
        file_version: receipt.final_version.unwrap_or(receipt.file_version),
        content_key,
    };
    let confirmation = match db.register_acquired_music_resource_with_facts(
        &input,
        receipt.facts.as_ref().context("missing source facts")?,
        receipt.promoting,
    ) {
        Ok(confirmation) => confirmation,
        Err(error) => {
            // The original remains accessible until a promotion commits.
            db.compensate_failed_resource_publication(&input, &receipt.part_path)?;
            return Err(error);
        }
    };
    deliver_confirmation(db, path, notifier, &mut receipt, confirmation)?;
    log_registration(acquisition_id, &receipt, Some(receipt.retention), false);
    drop(copied);
    Ok(Some(final_path))
}

// Link a recovered publication to its acquisition without logging any media path.
fn receipt_id(path: &Path) -> &str {
    path.file_stem().and_then(std::ffi::OsStr::to_str).unwrap_or_default()
}

fn log_registration(acquisition_id: &str, receipt: &Receipt, retention: Option<ResourceRetention>, reused: bool) {
    debug!(
        acquisition_id,
        verification = if receipt.expected_key.is_some() {
            "matched"
        } else {
            "computed"
        },
        registered = receipt.confirmation.is_some(),
        ?retention,
        reused,
        "complete audio publication settled"
    );
}

fn hold_for_review(path: &Path, reason: &str) -> Result<Option<PathBuf>> {
    warn!(
        acquisition_id = receipt_id(path),
        reason, "holding unverified file for manual review"
    );
    std::fs::rename(path, path.with_extension("review"))?;
    Ok(None)
}

fn current_confirmation(db: &AppDb, confirmation: ResourceContentConfirmation) -> Result<ResourceContentConfirmation> {
    match confirmation {
        ResourceContentConfirmation::Confirmed { music_id, .. } => db.resource_publication_confirmation(&music_id),
        stale => Ok(stale),
    }
}

fn deliver_confirmation(
    db: &AppDb,
    path: &Path,
    notifier: &dyn ResourcePublicationNotifier,
    receipt: &mut Receipt,
    confirmation: ResourceContentConfirmation,
) -> Result<()> {
    let confirmation = current_confirmation(db, confirmation)?;
    match &confirmation {
        ResourceContentConfirmation::Confirmed { music_id, redirects } => {
            receipt.confirmation = Some((music_id.clone(), redirects.clone()));
            // Commit the reused path and its receipt together. A crash must
            // never re-register another library's original as a private cache.
            save_receipt(path, receipt)?;
            placement::retire_source(db, receipt)?;
            notifier.publication_committed(confirmation, path.to_owned());
        }
        ResourceContentConfirmation::StaleObservation => {
            // Catalog deletion is terminal; never resurrect an old audience.
            std::fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Cleanup holds its existing DB/file barrier. Never wait for a publisher here:
/// it may be waiting for that same DB barrier. Missing bytes remain terminal even
/// if a busy receipt must be discarded by the next recovery pass.
pub(crate) fn forget_removed_file(cache_dir: &Path, removed: &Path) {
    let Ok(entries) = std::fs::read_dir(cache_dir.join(".publications")) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json" && ext != "review") {
            continue;
        }
        let Ok(lock) = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(cache_dir.join(".publications/.lock"))
        else {
            continue;
        };
        if lock.try_lock().is_err() {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let Ok(receipt) = serde_json::from_reader::<_, Receipt>(file) else {
            continue;
        };
        if receipt.part_path == removed || receipt.final_path.as_deref() == Some(removed) {
            if let Err(error) = std::fs::remove_file(path) {
                warn!(%error, "removed complete-copy receipt cleanup failed");
            }
        }
    }
}

fn protected_parts(db: &AppDb) -> Result<Vec<PathBuf>> {
    Ok(pending_parts(db.audio_cache_dir())?
        .into_iter()
        .map(|(path, _)| path)
        .collect())
}

/// The receipt is the only proof of coverage after a complete part loses its range index.
pub(super) fn pending_parts(cache_dir: &Path) -> Result<Vec<(PathBuf, ResourceFileVersion)>> {
    let entries = match std::fs::read_dir(cache_dir.join(".publications")) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error.into()),
    };
    let mut parts = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|ext| ext != "json" && ext != "review") {
            continue;
        }
        // An incomplete protection set is not evidence that a part is abandoned.
        // The caller skips all automatic cleanup if any receipt is unreadable.
        let receipt: Receipt = serde_json::from_reader(File::open(path)?)?;
        #[cfg(target_os = "ios")]
        let receipt = {
            let mut receipt = receipt;
            // A failed atomic receipt rewrite must not expose its retained part
            // to orphan cleanup. Protect the current path without writing here.
            receipt.relocate(
                &crate::platform::ios_container_paths::ManagedContainerPaths::for_profile(
                    cache_dir.parent().context("audio-cache profile is missing")?,
                )?,
            );
            receipt
        };
        parts.push((receipt.part_path, receipt.file_version));
    }
    Ok(parts)
}

#[cfg(test)]
#[path = "publication_tests.rs"]
mod tests;
