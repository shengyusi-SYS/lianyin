//! Keep the source readable until the destination has an independent owner.
use super::*;

pub(super) fn eligible(db: &AppDb, receipt: &Receipt) -> Result<bool> {
    let Some(id) = &receipt.library_id else {
        return Ok(false);
    };
    Ok(db
        .get_list_library(Some(vec![id.clone()]), &ParentFilter::Any)?
        .into_iter()
        .filter_map(super::super::retention::MainLibrary::active)
        .any(|root| root.path == receipt.library_dir && root.path.is_dir()))
}

pub(super) fn downgrade(
    db: &AppDb,
    path: &Path,
    receipt: &mut Receipt,
    existing: &Path,
    version: ResourceFileVersion,
) -> Result<()> {
    receipt.library_id = None;
    receipt.retention = ResourceRetention::Cache;
    receipt.library_dir = db.audio_cache_dir().to_owned();
    receipt.part_path = existing.to_owned();
    receipt.file_version = version;
    receipt.final_path = None;
    receipt.final_version = None;
    save_receipt(path, receipt)
}

/// Reuse only an independent copy. For a save the destination is the owning
/// root; a cache's remembered source is not its storage location.
pub(super) fn copies_for_destination(
    db: &AppDb,
    key: &FileContentKey,
    main: Option<&str>,
) -> Result<Vec<lianyin_share::structs::resource::ResourceReadCandidate>> {
    let mut candidates = db.local_resources_for_content_key(key)?;
    let instances = candidates
        .iter()
        .filter_map(|c| c.observation.map(|o| o.instance_id))
        .collect::<Vec<_>>();
    let origins = db.playback_file_origins(&instances)?;
    candidates.retain(|c| {
        c.observation
            .and_then(|o| origins.get(&o.instance_id))
            .is_some_and(|file| match main {
                Some(id) => file.main_library && file.root.as_deref() == Some(id),
                None => file.independent() || file.retention == Some(ResourceRetention::Cache),
            })
    });
    Ok(candidates)
}

pub(super) fn reuse_complete_file(
    db: &AppDb,
    receipt: &Receipt,
    key: &FileContentKey,
) -> Result<Option<(PathBuf, ResourceContentConfirmation, Option<ResourceRetention>)>> {
    if receipt.promoting.is_none()
        && db
            .music_resource_content_key(&receipt.music_id)?
            .as_ref()
            .is_some_and(|current| current != key)
    {
        // Reusing bytes must not adopt their old key into a changed catalog.
        // Registration owns independent admission and same-key convergence.
        return Ok(None);
    }
    for candidate in copies_for_destination(db, key, receipt.library_id.as_deref())? {
        let (ResourceLocator::LocalFile { path }, Some(observation)) = (candidate.locator, candidate.observation)
        else {
            continue;
        };
        let _opened = match super::promotion::open_copy(db, key, &candidate.music_id, &path, observation) {
            Ok(file) => file,
            Err(crate::resource_reader::LocalResourceReadError::Internal(error)) => return Err(error),
            Err(_) => continue,
        };
        let confirmed = db.adopt_readable_resource_with_facts(
            &receipt.music_id,
            observation,
            key,
            crate::db::CopyPurpose::Acquisition {
                destination: receipt.retention,
                facts: receipt.facts.as_ref().context("source facts missing")?,
                promoting: receipt.promoting,
            },
        )?;
        if matches!(confirmed, ResourceContentConfirmation::Confirmed { .. }) {
            return Ok(Some((PathBuf::from(path), confirmed, candidate.retention)));
        }
    }
    Ok(None)
}

pub(super) fn place(
    db: &AppDb,
    path: &Path,
    receipt: &mut Receipt,
    existing: &Path,
    file: &File,
    hint: Option<&str>,
) -> Result<Option<File>> {
    if receipt.final_path.is_none() {
        let format = probe_preferred_audio_extension(existing)?.context("complete-copy container not recognized")?;
        if let Some(format_hint) = hint.and_then(lianyin_media::normalize_audio_format)
            && format_hint != format
        {
            debug!(
                format,
                format_hint, "complete-copy container differs from metadata hint"
            );
        }
        std::fs::create_dir_all(&receipt.library_dir)?;
        receipt.final_path = Some(receipt.library_dir.join(format!("{}.{}", uuid::Uuid::now_v7(), format)));
        save_receipt(path, receipt)?;
    }
    let final_path = receipt.final_path.as_ref().context("publication filename absent")?;
    if existing == final_path {
        return Ok(None);
    }
    if receipt.promoting.is_some() {
        if std::fs::hard_link(existing, final_path).is_ok() {
            receipt.final_version = Some(receipt.file_version);
            return Ok(None);
        }
    } else {
        match std::fs::rename(existing, final_path) {
            Ok(()) => {
                receipt.final_version = Some(receipt.file_version);
                return Ok(None);
            }
            Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {}
            Err(error) => return Err(error.into()),
        }
    }
    let temporary = receipt.library_dir.join(".tmp");
    std::fs::create_dir_all(&temporary)?;
    let mut copy = db.create_locked_audio_part(&temporary)?;
    let mut source = file;
    source.seek(SeekFrom::Start(0))?;
    std::io::copy(&mut source, &mut copy)?;
    copy.flush()?;
    copy.as_file().sync_all()?;
    db.prepare_completed_audio_for_publication(copy.as_file())?;
    let version = lianyin_media::file_identity::resource_file_version(&copy.as_file().metadata()?)?;
    ensure!(
        version.size == receipt.file_version.size,
        "complete-copy relocation truncated"
    );
    receipt.final_version = Some(version);
    save_receipt(path, receipt)?;
    Ok(Some(copy.persist_noclobber(final_path).map_err(|error| error.error)?))
}

pub(super) fn retire_source(db: &AppDb, receipt: &Receipt) -> Result<()> {
    if receipt.retention == ResourceRetention::Solidified {
        let key = receipt.content_key.as_ref().context("promotion key absent")?;
        let saved = receipt.final_path.as_deref().context("promotion target absent")?;
        if let Some(source) = receipt.promoting {
            db.retire_promoted_cache(source, key, saved)?;
            return Ok(());
        }
        // Different origins can prove the same content only after hashing.
        // Finish the cache-to-main transition even in that order.
        for copy in db.local_resources_for_content_key(key)? {
            if copy.retention == Some(ResourceRetention::Cache)
                && let Some(source) = copy.observation
            {
                db.retire_promoted_cache(source, key, saved)?;
            }
        }
    }
    if receipt.final_path.as_ref() != Some(&receipt.part_path)
        && receipt
            .part_path
            .parent()
            .is_some_and(|p| p == db.audio_cache_dir().join(".tmp"))
    {
        if let Ok(metadata) = std::fs::metadata(&receipt.part_path)
            && lianyin_media::file_identity::resource_file_version(&metadata)? != receipt.file_version
        {
            // The same version may have been opened in a later session.
            return Ok(());
        }
        match std::fs::remove_file(&receipt.part_path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
    }
    Ok(())
}
