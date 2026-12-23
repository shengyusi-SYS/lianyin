//! Manual save and automatic replay use the same exact, already verified file.
//! No source lookup or connection is needed. Publication owns filesystem changes.
use super::*;

pub(super) struct Request {
    pub(super) db: AppDb,
    pub(super) key: VerificationResult,
    pub(super) selected: Option<ResourceObservation>,
    pub(super) policy: RetentionPolicy,
}

impl Request {
    pub(super) fn run(self) -> Result<()> {
        // This can follow a failed publication for the same shared acquisition.
        let Some(Verification::Verified(key)) = self.key.get() else {
            return Ok(());
        };
        promote(&self.db, key, self.selected, None, self.policy)
    }
}

/// A detail action can add a second original to bytes that are already
/// in the main library. A legacy or display-only association is insufficient.
pub(crate) fn save_to_library(
    db: &AppDb,
    request: lianyin_share::structs::invoke::SaveToLibraryInvoke,
) -> Result<lianyin_share::structs::invoke::SaveToLibraryReturn> {
    use lianyin_share::structs::invoke::{
        CatalogEditOutcome::{Applied, Stale},
        SaveToLibraryInvoke,
    };
    let (original, key, selection) = match request {
        SaveToLibraryInvoke::Cache(file) => {
            save_cached_file(db, &file.content_key, file.observation, &file.original_id)?;
            return Ok(Applied);
        }
        SaveToLibraryInvoke::Existing {
            original_id,
            content_key,
            selection,
        } => (original_id, content_key, selection),
    };
    let target = db
        .find_default_library()?
        .and_then(super::super::retention::MainLibrary::active)
        .context("main library unavailable")?;
    for candidate in placement::copies_for_destination(db, &key, Some(&target.id))? {
        let (ResourceLocator::LocalFile { path }, Some(observation)) = (candidate.locator, candidate.observation)
        else {
            continue;
        };
        let _reader = match open_copy(db, &key, &candidate.music_id, &path, observation) {
            Ok(file) => file,
            Err(crate::resource_reader::LocalResourceReadError::Internal(error)) => return Err(error),
            Err(_) => continue,
        };
        let confirmation = db.adopt_readable_resource_with_facts(
            &original,
            observation,
            &key,
            crate::db::CopyPurpose::AddOriginal(selection.as_ref()),
        )?;
        if matches!(confirmation, ResourceContentConfirmation::Confirmed { .. }) {
            DefaultPublicationNotifier.resource_published(confirmation);
            return Ok(Applied);
        }
    }
    Ok(Stale)
}

/// Blocking file operation. A caller requesting an explicit save already chose
/// the exact key. The playback filter does not participate.
pub(crate) fn save_cached_file(
    db: &AppDb,
    key: &FileContentKey,
    selected: ResourceObservation,
    original: &MusicId,
) -> Result<()> {
    let target = db
        .find_default_library()?
        .and_then(super::super::retention::MainLibrary::active)
        .context("main library unavailable")?;
    promote(
        db,
        key,
        Some(selected),
        Some(original),
        RetentionPolicy {
            target: Some(target),
            skip_lossy_upscales: false,
        },
    )
}

fn promote(
    db: &AppDb,
    key: &FileContentKey,
    selected: Option<ResourceObservation>,
    original: Option<&MusicId>,
    policy: RetentionPolicy,
) -> Result<()> {
    let directory = receipt_dir(db);
    std::fs::create_dir_all(&directory)?;
    let path = directory.join(format!("{}.json", uuid::Uuid::now_v7()));
    let _lock = publication_lock(&path)?;
    let (library_id, library_dir, retention) = policy.destination(db);
    ensure!(library_id.is_some(), "main library missing");
    let candidates = db.local_resources_for_content_key(key)?;
    let source = candidates.iter().find(|candidate| {
        candidate.retention == Some(ResourceRetention::Cache)
            && candidate.observation.is_some()
            && (selected.is_none() || candidate.observation == selected)
    });
    let Some(source) = source else {
        // Another save may have completed before this request reached the lock.
        // Check the exact membership; an unrelated merged catalog is insufficient.
        for candidate in placement::copies_for_destination(db, key, library_id.as_deref())? {
            let Some(observation) = candidate.observation else {
                continue;
            };
            let ResourceLocator::LocalFile { path } = &candidate.locator else {
                continue;
            };
            let Ok(_file) = open_copy(db, key, &candidate.music_id, path, observation) else {
                continue;
            };
            if original.is_none_or(|id| id == &candidate.music_id)
                || db
                    .acquired_file_facts(observation.instance_id, key)?
                    .iter()
                    .any(|(id, _)| Some(id) == original)
            {
                return Ok(());
            }
        }
        anyhow::bail!("selected cache no longer available");
    };
    let ResourceLocator::LocalFile { path: file_path } = &source.locator else {
        anyhow::bail!("cache path missing")
    };
    let observation = source.observation.context("cache observation missing")?;
    let _source = open_copy(db, key, &source.music_id, file_path, observation)?;
    let (music_id, mut facts) = db
        .acquired_file_facts(observation.instance_id, key)?
        .into_iter()
        .next()
        .context("cache original association unavailable")?;
    ensure!(
        original.is_none_or(|id| id == &music_id),
        "selected cache association changed"
    );
    facts.derivation = facts.derivation.merged(db.file_derivation(key)?);
    if policy.skip_lossy_upscales && facts.derivation.is_lossy_upscale() {
        return Ok(());
    }
    let receipt = Receipt {
        music_id,
        library_id,
        retention,
        library_dir,
        facts: Some(facts),
        skip_lossy_upscales: policy.skip_lossy_upscales,
        promoting: Some(observation),
        part_path: PathBuf::from(file_path),
        final_path: None,
        file_version: observation.file_version,
        final_version: None,
        expected_key: Some(key.clone()),
        content_key: Some(key.clone()),
        external: None,
        confirmation: None,
    };
    ensure!(placement::eligible(db, &receipt)?, "main library unavailable");
    save_receipt(&path, &receipt)?;
    let result = advance_locked(db, &path, &DefaultPublicationNotifier, None);
    if result.is_err()
        && let Ok(file) = File::open(&path)
        && let Ok(saved) = serde_json::from_reader::<_, Receipt>(file)
        && saved.final_path.as_ref().is_none_or(|target| !target.exists())
    {
        // Placement failed before the destination was created. Keep the source
        // and let the user retry. A moved/committed destination remains recoverable.
        std::fs::remove_file(&path)?;
    }
    result?.context("cache unavailable during promotion")?;
    Ok(())
}

pub(super) fn open_copy(
    db: &AppDb,
    key: &FileContentKey,
    owner: &MusicId,
    path: &str,
    observation: ResourceObservation,
) -> Result<File, crate::resource_reader::LocalResourceReadError> {
    let identity = crate::resource_reader::LocalResourceReadIdentity {
        origin: Default::default(),
        observation_revision: Some(observation.revision),
        requested_music_id: owner.clone(),
        instance_id: observation.instance_id,
        content_key: Some(key.clone()),
        file_version: Some(observation.file_version),
    };
    crate::resource_reader::open_selected_file(db, Path::new(path), &identity)
}
