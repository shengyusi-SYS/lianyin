//! Local resource selection and actual opens shared by playback and media delivery.
//! Catalog display routing is never evidence that two files contain equal bytes.

use std::{fs::File, path::Path};

use anyhow::anyhow;
use lianyin_share::structs::{
    music::MusicId,
    resource::{FileContentKey, ResourceFileVersion, ResourceLocator, ResourceReadConstraint, ResourceReadVersion},
};

use crate::{db::AppDb, favorite_sync::catalog_update::diagnostics};

/// Inclusive byte bounds shared by audio range responders.
pub(crate) fn parse_single_range(header: &str, file_size: u64) -> Result<(u64, u64), ()> {
    let range_spec = header.strip_prefix("bytes=").ok_or(())?;
    if range_spec.contains(',') {
        return Err(());
    }

    let (start_str, end_str) = range_spec.split_once('-').ok_or(())?;
    if start_str.is_empty() {
        let suffix_len: u64 = end_str.parse().map_err(|_| ())?;
        if suffix_len == 0 || suffix_len > file_size {
            return Err(());
        }
        Ok((file_size - suffix_len, file_size - 1))
    } else {
        let start: u64 = start_str.parse().map_err(|_| ())?;
        if start >= file_size {
            return Err(());
        }
        let end = if end_str.is_empty() {
            file_size - 1
        } else {
            let parsed_end: u64 = end_str.parse().map_err(|_| ())?;
            parsed_end.min(file_size - 1)
        };
        if start > end {
            return Err(());
        }
        Ok((start, end))
    }
}

/// Retain the chosen instance across preparation and later opens. A background
/// hash completion may refine its observation without replacing the bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalResourceReadIdentity {
    pub(crate) origin: crate::db::FileOrigin,
    pub observation_revision: Option<u64>,
    pub requested_music_id: MusicId,
    pub instance_id: lianyin_share::structs::resource::ResourceInstanceId,
    pub content_key: Option<FileContentKey>,
    /// Captured from the opened file, independent of older database precision.
    pub file_version: Option<ResourceFileVersion>,
}

impl LocalResourceReadIdentity {
    pub(crate) fn playback_observation(&self) -> Option<lianyin_share::structs::resource::ResourceObservation> {
        Some(lianyin_share::structs::resource::ResourceObservation {
            instance_id: self.instance_id,
            revision: self.observation_revision?,
            file_version: self.file_version?,
        })
    }
    /// Mount timestamps still guard local reopens but cannot authorize merging
    /// two network responses. A confirmed content key remains valid.
    pub(crate) fn transfer_constraint(&self) -> ResourceReadConstraint {
        let mut constraint = self.constraint();
        if self.origin.network_mount {
            constraint.version = None;
        }
        constraint
    }

    pub(crate) fn constraint(&self) -> ResourceReadConstraint {
        ResourceReadConstraint {
            version: self.file_version.map(ResourceReadVersion::LocalFile),
            instance_id: Some(self.instance_id),
            content_key: self.content_key.clone(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum LocalResourceReadError {
    #[error("selected local resource is no longer available")]
    Unavailable,
    #[error("could not open local resource: {0}")]
    Io(#[from] std::io::Error),
    #[error("could not resolve local resource: {0}")]
    Internal(#[source] anyhow::Error),
}

pub(crate) struct OpenedLocalResource {
    pub file: File,
    pub file_size: u64,
    pub path: String,
    pub identity: LocalResourceReadIdentity,
}

pub(crate) fn open_selected_file(
    db: &AppDb,
    path: &Path,
    identity: &LocalResourceReadIdentity,
) -> Result<File, LocalResourceReadError> {
    open_selected_file_with_version(db, path, identity).map(|(file, _)| file)
}

fn open_selected_file_with_version(
    db: &AppDb,
    path: &Path,
    identity: &LocalResourceReadIdentity,
) -> Result<(File, ResourceFileVersion), LocalResourceReadError> {
    let file = File::open(path)?;
    let opened_version = lianyin_media::file_identity::resource_file_version(&file.metadata()?)
        .map_err(|error| LocalResourceReadError::Internal(error.into()))?;
    if identity.file_version.is_some_and(|selected| selected != opened_version) {
        return Err(LocalResourceReadError::Unavailable);
    }
    let normalized_path = lianyin_share::normalize_path(path);
    let current = db
        .resolve_music_resources(&identity.requested_music_id)
        .map_err(LocalResourceReadError::Internal)?
        .into_iter()
        .find(|candidate| {
            candidate
                .observation
                .is_some_and(|observation| observation.instance_id == identity.instance_id)
                && matches!(&candidate.locator, ResourceLocator::LocalFile { path: current } if current == &normalized_path)
        })
        .ok_or(LocalResourceReadError::Unavailable)?;
    if current.retention == Some(lianyin_share::structs::resource::ResourceRetention::Cache) {
        file.lock_shared()?;
        let still_current = db
            .resolve_music_resources(&identity.requested_music_id)
            .map_err(LocalResourceReadError::Internal)?
            .into_iter()
            .any(|candidate| candidate.observation == current.observation && candidate.locator == current.locator);
        if !still_current {
            return Err(LocalResourceReadError::Unavailable);
        }
    }
    if identity
        .content_key
        .as_ref()
        .is_some_and(|key| current.content_key.as_ref() != Some(key))
    {
        return Err(LocalResourceReadError::Unavailable);
    }
    if current.content_key.is_some() {
        if current
            .observation
            .is_none_or(|observation| observation.file_version != opened_version)
        {
            return Err(LocalResourceReadError::Unavailable);
        }
    }
    // Unknown-key instances are usable through their explicit locator. Reopening
    // also retains the actual selected file version, independent of hash completion.
    Ok((file, opened_version))
}

/// Blocking filesystem work: async callers offload this to their existing runtime.
pub(crate) fn open_local_resource(
    db: &AppDb,
    requested_music_id: &MusicId,
    constraint: &ResourceReadConstraint,
) -> Result<Option<OpenedLocalResource>, LocalResourceReadError> {
    open_local_for(db, requested_music_id, constraint, |_| true)
}

#[cfg(not(feature = "local-preview"))]
/// A shared list can authorize a catalog entry, never its private cache.
pub(crate) fn open_shared_resource(
    db: &AppDb,
    requested_music_id: &MusicId,
    constraint: &ResourceReadConstraint,
) -> Result<Option<OpenedLocalResource>, LocalResourceReadError> {
    open_local_for(db, requested_music_id, constraint, |candidate| {
        candidate.retention != Some(lianyin_share::structs::resource::ResourceRetention::Cache)
    })
}

fn open_local_for(
    db: &AppDb,
    requested_music_id: &MusicId,
    constraint: &ResourceReadConstraint,
    eligible: impl Fn(&lianyin_share::structs::resource::ResourceReadCandidate) -> bool,
) -> Result<Option<OpenedLocalResource>, LocalResourceReadError> {
    let candidates = db
        .resolve_music_resources(requested_music_id)
        .map_err(LocalResourceReadError::Internal)?;
    let mut failure = None;
    for candidate in candidates.into_iter().filter(eligible) {
        let ResourceLocator::LocalFile { path } = candidate.locator else {
            continue;
        };
        if candidate
            .required_content_key
            .as_ref()
            .is_some_and(|key| candidate.content_key.as_ref() != Some(key))
        {
            continue;
        }
        let observation = candidate
            .observation
            .ok_or_else(|| LocalResourceReadError::Internal(anyhow!("local resource candidate has no observation")))?;
        if constraint.instance_id.is_some_and(|id| id != observation.instance_id) {
            continue;
        }
        let Some(origin) = db
            .playback_file_origins(&[observation.instance_id])
            .map_err(LocalResourceReadError::Internal)?
            .remove(&observation.instance_id)
        else {
            continue;
        };
        let mut identity = LocalResourceReadIdentity {
            origin,
            observation_revision: Some(observation.revision),
            requested_music_id: requested_music_id.clone(),
            instance_id: observation.instance_id,
            content_key: candidate.content_key,
            file_version: match constraint.version {
                Some(ResourceReadVersion::LocalFile(version)) => Some(version),
                Some(ResourceReadVersion::External { .. }) => continue,
                None => None,
            },
        };
        if !constraint.accepts(&identity.constraint()) {
            continue;
        }
        match open_selected_file_with_version(db, Path::new(&path), &identity) {
            Ok((file, version)) => {
                let file_size = version.size;
                identity.file_version = Some(version);
                return Ok(Some(OpenedLocalResource {
                    file,
                    file_size,
                    path,
                    identity,
                }));
            }
            Err(error @ LocalResourceReadError::Internal(_)) => return Err(error),
            Err(error) => failure = Some(error),
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(None),
    }
}

/// Origin serving and decoder preparation use the same current instance check.
pub(crate) async fn open_external_resource(
    db: &AppDb,
    music_id: &MusicId,
    constraint: &ResourceReadConstraint,
) -> anyhow::Result<Option<crate::external_source::http::ExternalReadTarget>> {
    prepare_external_resource(db, music_id, constraint, |target| async move { Ok(target) }).await
}

/// First-response preparation may try another eligible instance. Once a response
/// is returned its selected instance remains fixed for all subsequent requests.
#[tracing::instrument(name = "diagnostic_context", skip_all, fields(music_key = %diagnostics::item_key(music_id.as_ref())))]
pub(crate) async fn prepare_external_resource<T, F, Fut>(
    db: &AppDb,
    music_id: &MusicId,
    constraint: &ResourceReadConstraint,
    prepare: F,
) -> anyhow::Result<Option<T>>
where
    F: Fn(crate::external_source::http::ExternalReadTarget) -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<T>>,
{
    let mut failure = None;
    for candidate in db.resolve_music_resources(music_id)? {
        let ResourceLocator::External { instance_id, .. } = candidate.locator else {
            continue;
        };
        let actual = ResourceReadConstraint {
            version: candidate
                .external_revision
                .map(|revision| ResourceReadVersion::External { revision }),
            instance_id: Some(instance_id),
            content_key: candidate.content_key,
        };
        if !constraint.accepts(&actual)
            || candidate
                .required_content_key
                .as_ref()
                .is_some_and(|key| actual.content_key.as_ref() != Some(key))
        {
            continue;
        }
        let (stage, result) = match crate::external_source::http::ExternalReadTarget::open(
            db,
            music_id.clone(),
            instance_id,
            actual,
            candidate.external_revision,
        )
        .await
        {
            Ok(target) => ("prepare_response", prepare(target).await),
            Err(error) => ("open_external", Err(error)),
        };
        match result {
            Ok(value) => return Ok(Some(value)),
            Err(error) => {
                tracing::warn!(
                    stage,
                    resource_key = %diagnostics::item_key(&instance_id.to_string()),
                    reason = %diagnostics::failure_reason(&error),
                    "External resource candidate failed"
                );
                // DB/internal errors are not evidence that another source is a
                // safe substitute. Explicit instances never silently switch.
                if constraint.instance_id.is_some()
                    || error
                        .downcast_ref::<crate::external_source::ExternalSourceError>()
                        .is_none()
                {
                    return Err(error);
                }
                failure = Some(error);
            }
        }
    }
    match failure {
        Some(error) => Err(error),
        None => Ok(None),
    }
}
