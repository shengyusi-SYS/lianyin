//! Precise scan observations update resources, without adopting another metadata DTO.

use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    library::LibraryId,
    music::{Music, MusicId},
    resource::{ResourceFileVersion, ResourceObservation},
};
use rusqlite::{OptionalExtension, Transaction, params};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use super::{SqliteStore, admit_local_location_with_changes, identity, nonnegative_integer};

pub(super) fn observe_in_tx(
    tx: &Transaction<'_>,
    music: &Music,
    version: ResourceFileVersion,
    issuer: &str,
) -> Result<(ResourceObservation, bool)> {
    observe_in_tx_with_changes(tx, music, version, issuer).map(|(observation, admitted, _)| (observation, admitted))
}

pub(super) fn observe_in_tx_with_changes(
    tx: &Transaction<'_>,
    music: &Music,
    version: ResourceFileVersion,
    issuer: &str,
) -> Result<(ResourceObservation, bool, BTreeSet<String>)> {
    let path = lianyin_share::normalize_path_string(&music.private.local_path);
    apply_observation(tx, music, version, issuer, previous_observation(tx, &path)?)
}

struct PreviousObservation {
    music_id: Option<MusicId>,
    size: u64,
    modified_ns: Option<i64>,
    digest: Option<String>,
    legacy_mtime: Option<i64>,
    library_id: Option<LibraryId>,
}

fn previous_observation(tx: &Transaction<'_>, path: &str) -> Result<Option<PreviousObservation>> {
    Ok(tx
        .prepare_cached(
            "SELECT r.music_id, r.observed_size, r.modified_ns, r.content_digest, m.last_modified, \
                CASE WHEN r.source_retired = 0 THEN r.library_id END \
         FROM music_resource_instance r LEFT JOIN music m ON m.id = r.music_id WHERE r.local_path = ?1",
        )?
        .query_row([path], |row| {
            Ok(PreviousObservation {
                music_id: row.get(0)?,
                size: nonnegative_integer(row, 1)?,
                modified_ns: row.get(2)?,
                digest: row.get(3)?,
                legacy_mtime: row.get(4)?,
                library_id: row.get(5)?,
            })
        })
        .optional()?)
}

fn apply_observation(
    tx: &Transaction<'_>,
    music: &Music,
    version: ResourceFileVersion,
    issuer: &str,
    previous: Option<PreviousObservation>,
) -> Result<(ResourceObservation, bool, BTreeSet<String>)> {
    let admitted = previous.as_ref().is_none_or(|previous| previous.music_id.is_none());
    // Initial admission may already add the member before precise file attributes are recorded.
    let mut changed_libraries = if admitted {
        SqliteStore::upsert_music_row(tx, music)?
    } else {
        BTreeSet::new()
    };
    let (observation, observed_changes) = admit_local_location_with_changes(tx, music, Some(version))?;
    changed_libraries.extend(observed_changes);
    if admitted {
        let managed = tx
            .prepare_cached("SELECT retention = 'managed' FROM music_resource_instance WHERE id = ?1")?
            .query_row([observation.instance_id], |row| row.get::<_, bool>(0))?;
        super::super::music::adoption::initialize(
            tx,
            music,
            managed,
            music.private.scrape_status == lianyin_share::structs::music::ScrapeStatus::Pending
                && !music.meta.title.is_empty(),
        )?;
        identity::readopt_retained_content(tx, observation.instance_id)?;
    }
    if let Some(PreviousObservation {
        music_id: Some(music_id),
        size,
        modified_ns,
        digest: old_digest,
        legacy_mtime,
        ..
    }) = previous
    {
        let precise_changed =
            size != version.size || modified_ns != version.modified_ns.map(i64::try_from).transpose()?;
        // An unconfirmed legacy row has not yet observed precise file bytes.
        // Filling its size/mtime is evidence refinement, not a replacement.
        let legacy_time_changed = version
            .modified_ns
            .is_some_and(|ns| legacy_mtime.is_some_and(|seconds| seconds > 0 && seconds as u64 != ns / 1_000_000_000));
        let content_changed = if modified_ns.is_some() {
            precise_changed
        } else {
            legacy_time_changed || (size != version.size && (size != 0 || old_digest.is_some()))
        };
        if content_changed {
            super::continuity::observe_change(tx, observation.instance_id, old_digest.as_deref(), issuer)?;
        } else {
            let metadata_changed = size != version.size || legacy_time_changed;
            if metadata_changed {
                tx.execute(
                    "UPDATE music SET scrape_status = CASE WHEN scrape_status = 'in_progress' THEN scrape_status ELSE 'pending' END WHERE id = ?1",
                    [&music_id],
                )?;
            }
        }
    }
    // An explicit rescan is a retry entry; failed work does not retry forever in
    // the worker's idle loop. Completed and in-flight observations remain intact.
    tx.prepare_cached(
        "UPDATE music_resource_instance SET hash_state = 'pending' WHERE id = ?1 AND hash_state = 'failed'",
    )?
    .execute([observation.instance_id])?;
    Ok((observation, admitted, changed_libraries))
}

impl SqliteStore {
    /// User-selected files have no scanning root. An existing path keeps the
    /// library (and retention) it had when this transaction took the write lock.
    pub(crate) fn observe_opened_files(
        &self,
        files: Vec<(PathBuf, ResourceFileVersion)>,
    ) -> Result<(Vec<crate::db::ObservedAudioFile>, bool)> {
        let mut conn = self.query_connection("observe_opened_files")?;
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let before = tx.total_changes();
        let issuer = self.auth_public_key.to_string();
        let mut result = Vec::with_capacity(files.len());
        for (path, version) in files {
            let mut music = lianyin_media::metadata::get_basic_music_info_from_version(&path, version);
            let mut previous = previous_observation(&tx, &music.private.local_path)?;
            music.private.library_id = previous.as_mut().and_then(|file| file.library_id.take());
            let (observation, _, _) = apply_observation(&tx, &music, version, &issuer, previous)?;
            // A known path may retain an older catalog ID, including after a merge.
            let file = tx
                .prepare_cached("SELECT music_id, content_digest FROM music_resource_instance WHERE id=?1")?
                .query_row([observation.instance_id], |row| {
                    Ok(crate::db::ObservedAudioFile {
                        music_id: row.get(0)?,
                        content_key: super::read::content_key_from_row(row, 1)?,
                        observation,
                    })
                })?;
            result.push(file);
        }
        let changed = tx.total_changes() != before;
        tx.commit()?;
        Ok((result, changed))
    }

    /// Query only the confirmed coverage and retain versions for later, lock-free stat.
    pub(crate) fn missing_scan_candidates(
        &self,
        root: &Path,
        depth: crate::db::MissingScanDepth,
        needs_check: impl Fn(&Path) -> bool,
    ) -> Result<Vec<(String, ResourceObservation)>> {
        let normalized = lianyin_share::normalize_path(root);
        let base = normalized.trim_end_matches('/');
        let conn = self.query_connection("missing_scan_candidates")?;
        use crate::db::MissingScanDepth;
        let depth_filter = match depth {
            MissingScanDepth::Direct => "AND instr(substr(local_path,length(?1)+1),'/') = 0",
            MissingScanDepth::Nested => "AND instr(substr(local_path,length(?1)+1),'/') > 0",
            MissingScanDepth::Recursive => "",
        };
        let mut query = conn.prepare_cached(&format!(
            "SELECT local_path,id,observation_revision,observed_size,modified_ns \
             FROM music_resource_instance WHERE local_path >= ?1 AND local_path < ?2 \
             AND music_id IS NOT NULL AND availability IN ('unknown','available') \
             {depth_filter}"
        ))?;
        let mut rows = query.query(params![format!("{base}/"), format!("{base}0")])?;
        let mut candidates = Vec::new();
        while let Some(row) = rows.next()? {
            let path = row.get_ref("local_path")?.as_str()?;
            if needs_check(Path::new(path)) {
                candidates.push((
                    path.to_owned(),
                    ResourceObservation {
                        instance_id: row.get("id")?,
                        revision: nonnegative_integer(row, 2)?,
                        file_version: ResourceFileVersion {
                            size: nonnegative_integer(row, 3)?,
                            modified_ns: row.get::<_, Option<i64>>(4)?.map(u64::try_from).transpose()?,
                        },
                    },
                ));
            }
        }
        Ok(candidates)
    }

    /// Return the affected catalog owner from the same transaction as the observation change.
    pub(crate) fn mark_local_resource_missing(&self, observation: ResourceObservation) -> Result<Option<MusicId>> {
        self.mark_scan_resource_missing(observation).map(|(id, _)| id)
    }

    pub(crate) fn mark_scan_resource_missing(
        &self,
        observation: ResourceObservation,
    ) -> Result<(Option<MusicId>, BTreeSet<String>)> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let path: Option<String> = tx
            .query_row(
                "SELECT local_path FROM music_resource_instance WHERE id=?1",
                [observation.instance_id],
                |row| row.get(0),
            )
            .optional()?;
        let previous_scope = path
            .as_deref()
            .map(|path| super::scope::scope_for_path(&tx, path))
            .transpose()?
            .flatten();
        let changed = tx.execute(
            "UPDATE music_resource_instance SET availability = 'missing', observation_revision = observation_revision + 1, \
             hash_state = CASE WHEN hash_state = 'in_progress' THEN 'pending' ELSE hash_state END \
             WHERE id = ?1 AND observation_revision = ?2 AND observed_size = ?3 AND modified_ns IS ?4 \
             AND availability IN ('unknown', 'available')",
            params![observation.instance_id, i64::try_from(observation.revision)?, i64::try_from(observation.file_version.size)?, observation.file_version.modified_ns.map(i64::try_from).transpose()?],
        )? > 0;
        let mut changed_libraries = BTreeSet::new();
        if changed {
            changed_libraries = super::scope::account_resource_transition(&tx, previous_scope, None)?;
            tx.execute(
                "UPDATE music SET scrape_status = 'failed' \
                 WHERE id = (SELECT music_id FROM music_resource_instance WHERE id = ?1) \
                 AND scrape_status IN ('pending', 'high_priority') \
                 AND NOT EXISTS(SELECT 1 FROM music_resource_instance r WHERE r.music_id = music.id AND r.availability IN ('unknown', 'available'))",
                [observation.instance_id],
            )?;
        }
        let music_id = if changed {
            tx.query_row(
                "SELECT music_id FROM music_resource_instance WHERE id = ?1",
                [observation.instance_id],
                |row| row.get(0),
            )?
        } else {
            None
        };
        tx.commit()?;
        Ok((music_id, changed_libraries))
    }

    #[cfg(test)]
    pub(crate) fn observe_local_resource(
        &self,
        music: &Music,
        version: ResourceFileVersion,
    ) -> Result<ResourceObservation> {
        Ok(self
            .observe_local_resources_iter(std::iter::once((music, version, None)))?
            .remove(0))
    }

    #[cfg(test)]
    pub(crate) fn observe_local_resources(
        &self,
        musics: &[(Music, ResourceFileVersion)],
    ) -> Result<Vec<ResourceObservation>> {
        self.observe_local_resources_iter(musics.iter().map(|(music, version)| (music, *version, None)))
    }

    #[cfg(test)]
    pub(crate) fn observe_local_resources_iter<'a>(
        &self,
        musics: impl IntoIterator<Item = (&'a Music, ResourceFileVersion, Option<ResourceObservation>)>,
    ) -> Result<Vec<ResourceObservation>> {
        self.observe_local_resources_guarded_iter(
            musics
                .into_iter()
                .map(|(music, version, expected)| (music, version, expected, None)),
        )
        .map(|(observations, _)| observations)
    }

    pub(crate) fn observe_local_resources_guarded_iter<'a>(
        &self,
        musics: impl IntoIterator<
            Item = (
                &'a Music,
                ResourceFileVersion,
                Option<ResourceObservation>,
                Option<&'a crate::db::ScanPathGuard>,
            ),
        >,
    ) -> Result<(Vec<ResourceObservation>, BTreeSet<String>)> {
        let mut conn = self.query_connection("observe_local_resources")?;
        let tx = conn.transaction()?;
        let mut observations = Vec::new();
        let mut changed_libraries = BTreeSet::new();
        let issuer = self.auth_public_key.to_string();
        for (music, version, expected, guard) in musics {
            if let Some(guard) = guard
                && !guard.permits(&lianyin_share::normalize_path_string(&music.private.local_path))
            {
                continue;
            }
            if let Some(expected) = expected {
                // Verify the page's version against the current row before writing.
                // Even an unchanged file may need a rebind, recovery, or retry.
                let modified_ns = version.modified_ns.map(i64::try_from).transpose()?;
                let unchanged: Option<bool> = tx
                    .prepare_cached(
                        "SELECT r.local_path = ?3 AND r.observed_size = ?4 AND r.modified_ns IS ?5 \
                     AND r.library_id IS ?6 AND r.availability = 'available' AND r.source_retired = 0 \
                     AND r.hash_state <> 'failed' AND m.id IS NOT NULL \
                     AND m.scrape_status <> 'failed' \
                     AND (?5 IS NULL OR m.last_modified IS NULL OR m.last_modified <= 0 \
                          OR m.last_modified = ?5 / 1000000000) \
                     FROM music_resource_instance r LEFT JOIN music m ON m.id = r.music_id \
                     WHERE r.id = ?1 AND r.observation_revision = ?2",
                    )?
                    .query_row(
                        params![
                            expected.instance_id,
                            i64::try_from(expected.revision)?,
                            music.private.local_path,
                            i64::try_from(version.size)?,
                            modified_ns,
                            music.private.library_id
                        ],
                        |row| row.get(0),
                    )
                    .optional()?;
                if unchanged != Some(false) {
                    continue;
                }
            }
            let (observation, admitted, changed) = observe_in_tx_with_changes(&tx, music, version, &issuer)?;
            // Only a fresh scan retries failed tags. A hash worker observing the
            // same bytes must not create a self-sustaining metadata retry.
            if !admitted {
                tx.prepare_cached("UPDATE music SET scrape_status='pending' WHERE id=(SELECT music_id FROM music_resource_instance WHERE id=?1) AND scrape_status='failed'")?
                    .execute([observation.instance_id])?;
            }
            changed_libraries.extend(changed);
            observations.push(observation);
        }
        tx.commit()?;
        Ok((observations, changed_libraries))
    }
}
