//! Metadata work belongs to a concrete observed resource and one catalog claim.

use anyhow::{Context, Result, anyhow, ensure};
use lianyin_share::structs::{
    music::{Music, MusicId, ScrapeStatus},
    resource::{ResourceFileVersion, ResourceObservation},
};
use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};

use super::super::MusicLyricsRow;
use super::{SqliteStore, nonnegative_integer, observation, resolve_identity_in_conn};

#[derive(Debug, Clone)]
pub(crate) struct ResourceMetadataTask {
    pub(crate) music_id: MusicId,
    pub(crate) local_path: String,
    pub(crate) library_id: Option<String>,
    pub(crate) observation: ResourceObservation,
    pub(crate) redirects: Vec<lianyin_share::structs::resource::MusicIdentityRedirect>,
    previous_status: ScrapeStatus,
    claim_id: i64,
}

const TASK_COLUMNS: &str = "r.music_id, r.local_path, r.library_id, r.id, r.observation_revision, \
    r.observed_size, r.modified_ns, m.scrape_status";

fn task_from_row(row: &Row<'_>) -> rusqlite::Result<ResourceMetadataTask> {
    Ok(ResourceMetadataTask {
        music_id: row.get(0)?,
        local_path: row.get(1)?,
        library_id: row.get(2)?,
        observation: ResourceObservation {
            instance_id: row.get(3)?,
            revision: nonnegative_integer(row, 4)?,
            file_version: ResourceFileVersion {
                size: nonnegative_integer(row, 5)?,
                modified_ns: row.get::<_, Option<i64>>(6)?.map(|ns| ns as u64),
            },
        },
        redirects: Vec::new(),
        previous_status: ScrapeStatus::from_sql_str(&row.get::<_, String>(7)?),
        claim_id: 0,
    })
}

fn install_claim(tx: &Transaction<'_>, task: &mut ResourceMetadataTask) -> Result<()> {
    ensure!(
        tx.execute(
            "UPDATE music SET scrape_status = 'in_progress' WHERE id = ?1 AND scrape_status <> 'in_progress'",
            [&task.music_id]
        )? == 1,
        "metadata claim is already owned"
    );
    tx.execute(
        "INSERT INTO local_metadata_claim(music_id, instance_id, observation_revision, library_id, was_completed) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![task.music_id, task.observation.instance_id, i64::try_from(task.observation.revision)?, task.library_id, task.previous_status == ScrapeStatus::Completed],
    )?;
    task.claim_id = tx.last_insert_rowid();
    Ok(())
}

fn owns_claim(conn: &Connection, task: &ResourceMetadataTask) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM local_metadata_claim WHERE claim_id=?1 AND music_id=?2 AND instance_id=?3 AND observation_revision=?4)",
        params![task.claim_id, task.music_id, task.observation.instance_id, i64::try_from(task.observation.revision)?],
        |row| row.get(0),
    )?)
}

fn remove_claim(tx: &Transaction<'_>, task: &ResourceMetadataTask) -> Result<()> {
    tx.execute("DELETE FROM local_metadata_claim WHERE claim_id=?1", [task.claim_id])?;
    Ok(())
}

fn task_is_current(conn: &Connection, task: &ResourceMetadataTask) -> Result<bool> {
    if !owns_claim(conn, task)? {
        return Ok(false);
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM music_resource_instance r JOIN music m ON m.id = r.music_id \
         WHERE r.id = ?1 AND r.music_id = ?2 AND r.local_path = ?3 AND r.observation_revision = ?4 \
         AND r.observed_size = ?5 AND r.modified_ns IS ?6 AND r.source_retired=0 AND r.availability IN ('unknown', 'available') \
         AND m.scrape_status = 'in_progress')",
        params![
            task.observation.instance_id,
            task.music_id,
            task.local_path,
            i64::try_from(task.observation.revision)?,
            i64::try_from(task.observation.file_version.size)?,
            task.observation
                .file_version
                .modified_ns
                .map(i64::try_from)
                .transpose()?
        ],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn has_pending_continuity(conn: &Connection, music_id: &MusicId) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE music_id=?1
         AND continuity_pending=1 AND source_retired=0 AND availability IN ('unknown', 'available'))",
        [music_id],
        |row| row.get(0),
    )?)
}

// The current claimant keeps in_progress until its extraction/lyrics attempt
// ends. A rescan only changes the resource observation, so releasing a stale
// claimant can safely hand the new observation back to the existing queue.
fn release_stale_claim(tx: &Transaction<'_>, task: &ResourceMetadataTask) -> Result<()> {
    // A duplicate late callback must not settle the next reader of this music.
    if !owns_claim(tx, task)? {
        return Ok(());
    }
    release_metadata_claims(tx, "claim_id=?1", task.claim_id)
}

fn release_metadata_claims(conn: &Connection, released: &str, argument: impl rusqlite::ToSql) -> Result<()> {
    conn.execute(
        &format!("UPDATE music AS m SET scrape_status = CASE
            WHEN EXISTS(SELECT 1 FROM music_resource_instance r WHERE r.music_id=m.id AND r.source_retired=0
                AND r.availability IN ('unknown','available') AND (r.id=claim.instance_id OR r.continuity_pending=1)) THEN 'pending'
            WHEN claim.was_completed THEN 'completed'
            WHEN EXISTS(SELECT 1 FROM music_resource_instance r WHERE r.music_id=m.id AND r.source_retired=0
                AND r.availability IN ('unknown','available')) THEN 'pending'
            ELSE 'failed' END
         FROM local_metadata_claim claim
         WHERE m.id=claim.music_id AND m.scrape_status='in_progress'
           AND claim.{released}"),
        params![argument],
    )?;
    conn.execute(
        &format!("DELETE FROM local_metadata_claim WHERE {released}"),
        params![argument],
    )?;
    Ok(())
}

impl SqliteStore {
    /// One connection owns local extraction. The temporary relation survives
    /// observation invalidation/deletion, but not process restart; persisted
    /// in_progress statuses are recovered by reset_in_progress_scrape.
    pub(in crate::db::sqlite_store) fn initialize_metadata_work_relations(conn: &Connection) -> Result<()> {
        conn.execute_batch(
            "CREATE TEMP TABLE IF NOT EXISTS local_metadata_claim (
                claim_id INTEGER PRIMARY KEY AUTOINCREMENT,
                music_id TEXT NOT NULL UNIQUE,
                instance_id TEXT NOT NULL,
                observation_revision INTEGER NOT NULL,
                library_id TEXT,
                was_completed INTEGER NOT NULL
             );
             CREATE TEMP VIEW IF NOT EXISTS unfinished_local_metadata AS
                SELECT music_id, instance_id, library_id FROM local_metadata_claim
                UNION ALL
                SELECT r.music_id, r.id, r.library_id FROM music m
                JOIN music_resource_instance r ON r.music_id=m.id
                WHERE m.scrape_status IN ('pending','high_priority')
                  AND r.source_retired=0 AND r.availability IN ('unknown','available')
                  AND NOT EXISTS(SELECT 1 FROM local_metadata_claim claim WHERE claim.music_id=m.id);",
        )?;
        Ok(())
    }

    /// Transfer claims from removed instances while the relationship change is
    /// still in the same transaction. A parked reader keeps its I/O permit.
    pub(in crate::db::sqlite_store) fn retire_library_metadata_claims(
        conn: &Connection,
        deleted_library_ids: &[String],
    ) -> Result<()> {
        let ids = serde_json::to_string(deleted_library_ids)?;
        release_metadata_claims(conn, "library_id IN (SELECT value FROM json_each(?1))", ids)
    }

    /// Playback may fill an unknown technical value for the exact observed
    /// file; it cannot replace adopted tags or another version's duration.
    pub(crate) fn fill_resource_playback_duration(
        &self,
        observation: ResourceObservation,
        duration_ms: u32,
    ) -> Result<Option<MusicId>> {
        if duration_ms == 0 {
            return Ok(None);
        }
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        conn.query_row(
            "UPDATE music SET duration_ms=?5 WHERE duration_ms=0 AND id IN \
             (SELECT music_id FROM music_resource_instance WHERE id=?1 AND observation_revision=?2 \
              AND observed_size=?3 AND modified_ns IS ?4 AND source_retired=0 AND availability IN ('unknown','available')) \
             RETURNING id",
            params![observation.instance_id, i64::try_from(observation.revision)?,
                i64::try_from(observation.file_version.size)?,
                observation.file_version.modified_ns.map(i64::try_from).transpose()?, duration_ms],
            |row| row.get(0),
        ).optional().map_err(Into::into)
    }

    #[cfg(test)]
    pub(crate) fn claim_next_resource_metadata(&self) -> Result<Option<ResourceMetadataTask>> {
        self.claim_resource_metadata_outside("[]")
    }

    #[cfg(test)]
    pub(crate) fn claim_resource_metadata_outside(&self, reading: &str) -> Result<Option<ResourceMetadataTask>> {
        self.claim_resource_metadata_outside_sources(reading, "{}")
    }

    pub(crate) fn claim_resource_metadata_outside_sources(
        &self,
        reading: &str,
        sources: &str,
    ) -> Result<Option<ResourceMetadataTask>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut task = tx
            .query_row(
                &format!(
                    "SELECT {TASK_COLUMNS} FROM music_resource_instance r JOIN music m ON m.id = r.music_id \
             WHERE r.source_retired=0 AND r.availability IN ('unknown', 'available') AND m.scrape_status IN ('pending', 'high_priority') \
             AND NOT EXISTS(SELECT 1 FROM local_metadata_claim claim WHERE claim.music_id=m.id) \
             AND NOT EXISTS(SELECT 1 FROM json_each(?1) busy WHERE busy.value IS r.library_id) AND {} \
             ORDER BY CASE m.scrape_status WHEN 'high_priority' THEN 0 ELSE 1 END, r.continuity_pending DESC, r.id LIMIT 1",
                    super::source_read_available("r.local_path")
                ),
                params![reading, sources],
                task_from_row,
            )
            .optional()?;
        if let Some(task) = &mut task {
            install_claim(&tx, task)?;
        }
        tx.commit()?;
        Ok(task)
    }

    pub(crate) fn claim_resource_metadata_for_refresh(
        &self,
        observation: ResourceObservation,
    ) -> Result<Option<ResourceMetadataTask>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut task = tx
            .query_row(
                &format!(
                    "SELECT {TASK_COLUMNS} FROM music_resource_instance r JOIN music m ON m.id = r.music_id \
             WHERE r.id = ?1 AND r.observation_revision = ?2 AND r.observed_size = ?3 AND r.modified_ns IS ?4 \
             AND r.source_retired=0 AND r.availability IN ('unknown', 'available') AND m.scrape_status <> 'in_progress' \
             AND NOT EXISTS(SELECT 1 FROM local_metadata_claim claim WHERE claim.music_id=m.id)"
                ),
                params![
                    observation.instance_id,
                    i64::try_from(observation.revision)?,
                    i64::try_from(observation.file_version.size)?,
                    observation.file_version.modified_ns.map(i64::try_from).transpose()?
                ],
                task_from_row,
            )
            .optional()?;
        if let Some(task) = &mut task {
            install_claim(&tx, task)?;
        }
        tx.commit()?;
        Ok(task)
    }

    pub(crate) fn prepare_resource_metadata(
        &self,
        task: &ResourceMetadataTask,
        version: ResourceFileVersion,
    ) -> Result<Option<ResourceMetadataTask>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !task_is_current(&tx, task)? {
            release_stale_claim(&tx, task)?;
            tx.commit()?;
            return Ok(None);
        }
        let library_id = tx.query_row(
            "SELECT library_id FROM music_resource_instance WHERE id = ?1",
            [task.observation.instance_id],
            |row| row.get(0),
        )?;
        let mut observed = Music::default();
        observed.meta.id = task.music_id.clone();
        observed.meta.size = version.size;
        observed.private.local_path = task.local_path.clone();
        observed.private.library_id = library_id;
        observation::observe_in_tx(&tx, &observed, version, &self.auth_public_key.to_string())?;
        let mut prepared = tx.query_row(&format!("SELECT {TASK_COLUMNS} FROM music_resource_instance r JOIN music m ON m.id = r.music_id WHERE r.id = ?1"), [task.observation.instance_id], task_from_row).context("prepared resource disappeared")?;
        if prepared.music_id != task.music_id {
            release_stale_claim(&tx, task)?;
            install_claim(&tx, &mut prepared)?;
        } else {
            prepared.previous_status = task.previous_status.clone();
            prepared.claim_id = task.claim_id;
            tx.execute(
                "UPDATE local_metadata_claim SET observation_revision=?2, library_id=?3 WHERE claim_id=?1",
                params![
                    task.claim_id,
                    i64::try_from(prepared.observation.revision)?,
                    prepared.library_id
                ],
            )?;
        }
        tx.commit()?;
        Ok(Some(prepared))
    }

    // Existing DB fixtures represent successful, complete file descriptions.
    #[cfg(test)]
    pub(crate) fn commit_resource_metadata(
        &self,
        task: &ResourceMetadataTask,
        music: &Music,
    ) -> Result<Option<ResourceMetadataTask>> {
        self.commit_resource_metadata_with_covers(task, music, true)
    }

    pub(crate) fn commit_resource_metadata_with_covers(
        &self,
        task: &ResourceMetadataTask,
        music: &Music,
        covers_extracted: bool,
    ) -> Result<Option<ResourceMetadataTask>> {
        ensure!(
            music.meta.id == task.music_id,
            "extracted metadata belongs to another catalog"
        );
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        if !task_is_current(&tx, task)? {
            release_stale_claim(&tx, task)?;
            tx.commit()?;
            return Ok(None);
        }
        // Read before settle_metadata consumes the existing continuity fact.
        // Exact equal bytes can keep technical values despite a new observation.
        let retain_unknown_technical: bool = tx.query_row(
            "SELECT NOT continuity_pending OR (continuity_digest IS NOT NULL AND continuity_digest IS content_digest) FROM music_resource_instance WHERE id=?1",
            [task.observation.instance_id], |row| row.get(0),
        )?;
        let mut committed_task = task.clone();
        committed_task.music_id = super::continuity::settle_metadata(
            &tx,
            task.observation.instance_id,
            music,
            &self.auth_public_key.to_string(),
            &mut committed_task.redirects,
        )?;
        if committed_task.music_id != task.music_id {
            release_stale_claim(&tx, task)?;
            install_claim(&tx, &mut committed_task)?;
        }
        let task = &committed_task;
        let mut music = music.clone();
        music.meta.id = task.music_id.clone();
        let namespace = super::super::catalog::instance_namespace(&tx, task.observation.instance_id)?;
        super::super::music::adoption::commit_file_metadata(
            &tx,
            &music,
            &ScrapeStatus::InProgress,
            &namespace,
            covers_extracted,
            retain_unknown_technical,
        )?;
        if let Some(effective) = resolve_identity_in_conn(&tx, &task.music_id)?
            && effective != task.music_id
        {
            super::super::music::adoption::merge_missing(&tx, &task.music_id, &effective)?;
        }
        tx.commit()?;
        Ok(Some(committed_task))
    }

    pub(crate) fn commit_resource_lyrics(
        &self,
        task: &ResourceMetadataTask,
        row: Option<MusicLyricsRow>,
    ) -> Result<Option<bool>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        if !task_is_current(&tx, task)? {
            release_stale_claim(&tx, task)?;
            tx.commit()?;
            return Ok(None);
        }
        let changed = Self::commit_observed_music_lyrics_in_tx(&tx, &task.music_id, &task.local_path, row)?;
        tx.commit()?;
        Ok(Some(changed))
    }

    pub(crate) fn finish_resource_metadata(&self, task: &ResourceMetadataTask, succeeded: bool) -> Result<bool> {
        self.end_resource_metadata_attempt(task, if succeeded { "completed" } else { "failed" })
    }

    pub(crate) fn requeue_resource_metadata(&self, task: &ResourceMetadataTask) -> Result<bool> {
        self.end_resource_metadata_attempt(task, "pending")
    }

    fn end_resource_metadata_attempt(&self, task: &ResourceMetadataTask, next_status: &str) -> Result<bool> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let current = task_is_current(&tx, task)?;
        if current {
            // Finishing one observed instance cannot consume another instance's
            // pending settlement. Failures still stop until an actual retry.
            let next_status = if next_status == "completed" && has_pending_continuity(&tx, &task.music_id)? {
                "pending"
            } else {
                next_status
            };
            tx.execute(
                "UPDATE music SET scrape_status = ?1 WHERE id = ?2",
                params![next_status, task.music_id],
            )?;
            remove_claim(&tx, task)?;
        } else {
            release_stale_claim(&tx, task)?;
        }
        tx.commit()?;
        Ok(current)
    }
}
