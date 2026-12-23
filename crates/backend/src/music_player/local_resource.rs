//! Playback adaptation of the shared resource reader; no independent file selection.

use std::{fs::File, path::Path};

use anyhow::Result;
use lianyin_share::structs::{
    music::MusicId,
    request::{PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage},
    resource::ResourceReadConstraint,
};

use super::{
    source_outcome::io_failure,
    types::{LoadSource, LocalResourceReadIdentity},
};
use crate::{
    db::AppDb,
    resource_reader::{self, LocalResourceReadError},
};

fn playback_read_error(error: LocalResourceReadError) -> anyhow::Error {
    match error {
        LocalResourceReadError::Unavailable => PlaybackSourceFailure {
            stage: PlaybackSourceStage::Preparation,
            scope: PlaybackSourceScope::LocalFileOpen,
            cause: PlaybackSourceCause::SourceResolutionUnavailable,
        }
        .into(),
        LocalResourceReadError::Io(error) => {
            let failure = io_failure(
                error.kind(),
                PlaybackSourceStage::Preparation,
                PlaybackSourceScope::LocalFileOpen,
            );
            anyhow::Error::new(error).context(failure)
        }
        LocalResourceReadError::Internal(error) => error,
    }
}

fn open_selected_file(db: &AppDb, path: &Path, identity: &LocalResourceReadIdentity) -> Result<File> {
    match resource_reader::open_selected_file(db, path, identity) {
        Ok(file) => Ok(file),
        // A local renderer may be rebuilt after promotion has removed the old
        // name. Reopen the exact bytes only. Never redirect explicit paths.
        Err(error)
            if identity.origin.retention == Some(lianyin_share::structs::resource::ResourceRetention::Cache)
                && identity.content_key.is_some()
                && matches!(&error, LocalResourceReadError::Io(e) if e.kind() == std::io::ErrorKind::NotFound) =>
        {
            let exact = ResourceReadConstraint {
                content_key: identity.content_key.clone(),
                ..Default::default()
            };
            resource_reader::open_local_resource(db, &identity.requested_music_id, &exact)
                .map_err(playback_read_error)?
                .map(|opened| opened.file)
                .ok_or_else(|| playback_read_error(error))
        }
        Err(error) => Err(playback_read_error(error)),
    }
}

pub(crate) fn open_local_file(path: &Path, resource: Option<&LocalResourceReadIdentity>) -> Result<File> {
    match resource {
        Some(identity) => open_selected_file(&AppDb::get(), path, identity),
        None => File::open(path).map_err(|error| playback_read_error(error.into())),
    }
}

pub(crate) async fn resolve_local_source(
    db: AppDb,
    requested_music_id: MusicId,
    constraint: ResourceReadConstraint,
) -> Result<Option<LoadSource>> {
    let file_db = db.clone();
    let file_id = requested_music_id.clone();
    let file_constraint = constraint.clone();
    let local = tokio::task::spawn_blocking(move || -> Result<Option<LoadSource>> {
        Ok(
            resource_reader::open_local_resource(&file_db, &file_id, &file_constraint)
                .map_err(playback_read_error)?
                .map(|opened| LoadSource::LocalFile {
                    path: opened.path,
                    music_id: Some(file_id),
                    acquisition: super::file_range::PlaybackFileDownload::retained_cache(
                        &opened.identity,
                        opened.file,
                        opened.file_size,
                    ),
                    resource: Some(opened.identity),
                }),
        )
    })
    .await??;
    if local.is_some() {
        return Ok(local);
    }
    Ok(
        resource_reader::open_external_resource(&db, &requested_music_id, &constraint)
            .await?
            .map(|target| LoadSource::External {
                target,
                acquisition: None,
            }),
    )
}

#[cfg(test)]
mod tests {
    use std::io::Read;

    use super::*;
    use lianyin_media::file_identity::{FileIdentityCheck, hash_file_for_observation, resource_file_version};
    use lianyin_share::structs::music::Music;

    // T2: the selected unconfirmed file remains readable when the background
    // hash fills its precision/key; a later changed file cannot reuse that key.
    #[tokio::test]
    async fn catalog_resource_local_reopen_accepts_hash_completion_and_rejects_changed_bytes() {
        let directory = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        let path = directory.path().join("original.bin");
        std::fs::write(&path, b"original").unwrap();
        let mut music = Music::default();
        music.meta.id = MusicId::new();
        music.private.local_path = lianyin_share::normalize_path(&path);
        db.batch_insert_music(vec![music.clone()]).unwrap();
        let LoadSource::LocalFile {
            resource: Some(identity),
            ..
        } = resolve_local_source(db.clone(), music.meta.id.clone(), Default::default())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("expected observed local instance");
        };
        assert!(identity.content_key.is_none());
        assert_eq!(
            identity.file_version,
            Some(resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap())
        );
        let claimed = db.claim_next_resource_hash().unwrap().unwrap();
        let version = resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
        let task = db.prepare_resource_hash(&claimed, version).unwrap().unwrap();
        let FileIdentityCheck::Verified { content_key, .. } = hash_file_for_observation(&path, version).unwrap() else {
            panic!("unchanged bytes must be hashable");
        };
        db.confirm_resource_content(task.observation, &content_key).unwrap();
        assert_eq!(
            db.resolve_music_resources(&music.meta.id).unwrap()[0]
                .content_key
                .as_ref(),
            Some(&content_key)
        );
        let mut reopened = open_selected_file(&db, &path, &identity).unwrap();
        let mut actual = Vec::new();
        reopened.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, b"original");
        drop(reopened);
        std::fs::write(&path, b"changed bytes are longer").unwrap();
        let error = open_selected_file(&db, &path, &identity).unwrap_err();
        assert_eq!(
            super::super::source_outcome::failure_from_error(&error),
            Some(PlaybackSourceFailure {
                stage: PlaybackSourceStage::Preparation,
                scope: PlaybackSourceScope::LocalFileOpen,
                cause: PlaybackSourceCause::SourceResolutionUnavailable,
            })
        );
        assert!(
            resolve_local_source(db.clone(), music.meta.id.clone(), Default::default())
                .await
                .is_err()
        );
        // Discovery keeps this source's catalog/UUID while withdrawing its old key.
        let changed = resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
        let changed_observation = db.observe_local_resources(&[(music.clone(), changed)]).unwrap()[0];
        assert_eq!(changed_observation.instance_id, identity.instance_id);
        let LoadSource::LocalFile {
            resource: Some(unknown),
            ..
        } = resolve_local_source(db.clone(), music.meta.id.clone(), Default::default())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("current unknown-key observation remains readable");
        };
        assert!(unknown.content_key.is_none());
        assert_eq!(unknown.requested_music_id, music.meta.id);
        assert_eq!(unknown.instance_id, identity.instance_id);
        std::fs::write(&path, b"a third observation with different original bytes").unwrap();
        let next = resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
        let next_observation = db.observe_local_resources(&[(music.clone(), next)]).unwrap()[0];
        assert_eq!(next_observation.instance_id, unknown.instance_id);
        assert!(
            open_selected_file(&db, &path, &unknown).is_err(),
            "an unknown-key descriptor cannot reopen the next observation of the same catalog/UUID"
        );
        assert!(
            resolve_local_source(db, music.meta.id, Default::default())
                .await
                .unwrap()
                .is_some()
        );
    }
}
