//! Register an acquired file without changing the catalog's adopted metadata.

use std::path::Path;

use anyhow::{Result, anyhow, ensure};
use lianyin_share::structs::{
    library::LibraryId,
    music::{Music, MusicId},
    resource::{
        FileContentKey, MusicIdentityRedirect, ResourceContentConfirmation, ResourceFileVersion, ResourceRetention,
    },
};
use rusqlite::{OptionalExtension, TransactionBehavior, params};

use super::{
    SqliteStore, admit_local_location, content_key_in_conn, identity, observation_for_path, resolve_identity_in_conn,
};

#[derive(Debug, Clone)]
pub(crate) struct AcquiredMusicResourceInput {
    pub music_id: MusicId,
    pub library_id: Option<LibraryId>,
    pub retention: ResourceRetention,
    pub local_path: String,
    pub file_version: ResourceFileVersion,
    pub content_key: FileContentKey,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourcePublicationCompensation {
    ReturnedToPart,
    Retained,
}

impl SqliteStore {
    /// Reconstruct the current notification audience from committed routes.
    /// Publication replay must include aliases merged before its own SQL commit.
    pub(crate) fn resource_publication_confirmation(&self, music_id: &MusicId) -> Result<ResourceContentConfirmation> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let Some(effective) = resolve_identity_in_conn(&tx, music_id)? else {
            return Ok(ResourceContentConfirmation::StaleObservation);
        };
        let redirects = tx
            .prepare_cached(
                "SELECT previous_id FROM music_identity_redirect WHERE effective_id=?1 ORDER BY previous_id",
            )?
            .query_map([&effective], |row| {
                Ok(MusicIdentityRedirect {
                    previous_id: row.get(0)?,
                    effective_id: effective.clone(),
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        identity::confirmed_result_in_tx(&tx, effective, redirects)
    }

    #[cfg(test)]
    pub(crate) fn register_acquired_music_resource(
        &self,
        input: &AcquiredMusicResourceInput,
    ) -> Result<ResourceContentConfirmation> {
        self.register_acquired_music_resource_with_facts(input, &Default::default(), None)
    }

    /// The caller owns a freshly published, complete file and its observed version.
    /// Registration and full stream identity commit together; adopted tags stay unchanged.
    pub(crate) fn register_acquired_music_resource_with_facts(
        &self,
        input: &AcquiredMusicResourceInput,
        facts: &crate::db::AcquiredFileFacts,
        promoting: Option<lianyin_share::structs::resource::ResourceObservation>,
    ) -> Result<ResourceContentConfirmation> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        ensure!(
            resolve_identity_in_conn(&tx, &input.music_id)?.is_some(),
            "publication catalog no longer exists"
        );
        ensure!(
            matches!(
                input.retention,
                ResourceRetention::Cache | ResourceRetention::Solidified
            ),
            "invalid acquisition retention"
        );
        ensure!(
            (input.retention == ResourceRetention::Cache && input.library_id.is_none())
                || (input.retention == ResourceRetention::Solidified && input.library_id.is_some()),
            "acquisition target does not match retention"
        );
        let owner = super::cached_files::acquisition_owner(&tx, &input.music_id, &input.content_key, promoting)?;
        let effective =
            resolve_identity_in_conn(&tx, &owner)?.ok_or_else(|| anyhow!("publication catalog disappeared"))?;
        // The selected catalog may have adopted another content identity while
        // acquisition was in flight. Confirm the independent file through the
        // ordinary changed-resource path; never route that catalog back to it.
        let input_changed = content_key_in_conn(&tx, &effective)?
            .as_ref()
            .is_some_and(|key| key != &input.content_key);
        let path = lianyin_share::normalize_path_string(&input.local_path);
        let existing = tx
            .query_row(
                "SELECT music_id, continuity_pending, source_retired, availability, content_digest \
                 FROM music_resource_instance WHERE local_path = ?1",
                [&path],
                |row| {
                    Ok((
                        row.get::<_, Option<MusicId>>(0)?,
                        row.get::<_, bool>(1)?,
                        row.get::<_, bool>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?;
        let mut redirects = Vec::new();
        if let Some((binding, pending, retired, availability, digest)) = existing {
            // The scan can win after rename. Check its observation BEFORE admit,
            // which would otherwise replace that evidence with the writer's version.
            ensure!(
                observation_for_path(&tx, &path)?.file_version == input.file_version,
                "publication file observation changed"
            );
            ensure!(
                !pending && !retired && matches!(availability.as_str(), "available" | "unknown"),
                "publication location is no longer eligible"
            );
            ensure!(
                digest
                    .as_deref()
                    .is_none_or(|digest| digest == input.content_key.digest()),
                "publication location has different complete content"
            );
            if let Some(binding) = binding {
                let effective = resolve_identity_in_conn(&tx, &binding)?
                    .ok_or_else(|| anyhow!("publication location catalog disappeared"))?;
                ensure!(
                    content_key_in_conn(&tx, &effective)?
                        .as_ref()
                        .is_none_or(|key| key == &input.content_key),
                    "publication location catalog has different complete content"
                );
                // Adopt into the existing key owner, not whichever raw ID happened
                // to win the scan. Both sets of redirects must reach consumers.
                if !input_changed {
                    identity::adopt_catalog_key_in_tx(&tx, &owner, &input.content_key, &mut redirects)?;
                }
            }
        }
        let actual = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path)?)?;
        ensure!(
            actual == input.file_version,
            "published file changed before registration"
        );
        let mut resource_input = Music::default();
        resource_input.meta.id = owner.clone();
        super::super::music::adoption::initialize(&tx, &resource_input, false, false)?;
        resource_input.meta.size = input.file_version.size;
        resource_input.private.local_path = path;
        // Keep the publication's actual target; do not guess a new library if
        // the default changed. The FK rejects a target removed while publishing.
        resource_input.private.library_id = input.library_id.clone();
        let observation = admit_local_location(&tx, &resource_input, Some(input.file_version))?;
        tx.execute(
            "UPDATE music_resource_instance SET retention = ?2, \
             hash_state = CASE WHEN hash_state = 'failed' THEN 'pending' ELSE hash_state END WHERE id = ?1",
            params![
                observation.instance_id,
                if input.retention == ResourceRetention::Cache {
                    "cache"
                } else {
                    "solidified"
                }
            ],
        )?;
        let confirmed = identity::confirm_resource_content_in_tx(&tx, observation, &input.content_key)?;
        let ResourceContentConfirmation::Confirmed {
            music_id,
            redirects: confirmed_redirects,
        } = confirmed
        else {
            return Err(anyhow!("publication observation changed before content confirmation"));
        };
        redirects.extend(confirmed_redirects);
        if input_changed {
            ensure!(
                resolve_identity_in_conn(&tx, &owner)?.as_ref() == Some(&effective) && music_id != effective,
                "independent publication changed the newer catalog identity"
            );
        } else {
            ensure!(
                resolve_identity_in_conn(&tx, &owner)?.as_ref() == Some(&music_id),
                "publication identities did not converge"
            );
        }
        super::acquired::record_in_tx(
            &tx,
            observation.instance_id,
            &input.content_key,
            &input.music_id,
            facts,
            input.retention == ResourceRetention::Cache,
        )?;
        let confirmed = identity::confirmed_result_in_tx(&tx, music_id, redirects)?;
        tx.commit()?;
        Ok(confirmed)
    }

    /// Only called for this writer's new publication after registration failed.
    /// Hold the DB writer barrier through the filesystem effect, so an admitted
    /// instance cannot be moved by a later compensation check. Filesystem effects
    /// themselves are not part of a SQLite transaction.
    pub(crate) fn compensate_failed_resource_publication(
        &self,
        input: &AcquiredMusicResourceInput,
        part_path: &Path,
    ) -> Result<ResourcePublicationCompensation> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let path = lianyin_share::normalize_path_string(&input.local_path);
        let registered: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE local_path = ?1)",
            params![path],
            |row| row.get(0),
        )?;
        if registered || part_path.try_exists()? {
            return Ok(ResourcePublicationCompensation::Retained);
        }
        let current = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&input.local_path)?)?;
        if current != input.file_version {
            return Ok(ResourcePublicationCompensation::Retained);
        }
        std::fs::rename(&input.local_path, part_path)?;
        // No SQL state changed. Dropping the read-only transaction releases the
        // writer barrier after the move; it cannot undo this filesystem effect.
        Ok(ResourcePublicationCompensation::ReturnedToPart)
    }
}
