//! Complete-file work is independent of metadata extraction and adoption.

use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    music::{Music, MusicId},
    resource::{ResourceFileVersion, ResourceObservation},
};
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params};

use super::{SqliteStore, nonnegative_integer, observation};

#[derive(Debug)]
pub(crate) struct ResourceHashTask {
    pub(crate) local_path: String,
    pub(crate) library_id: Option<String>,
    pub(crate) observation: ResourceObservation,
}

const TASK_COLUMNS: &str = "local_path, id, observation_revision, observed_size, modified_ns, library_id";
const POLICY_ELIGIBLE: &str = "NOT COALESCE((SELECT network_mount OR
    (basic_mode AND NOT COALESCE(hash_requested_revision=observation_revision,0))
    FROM library_file_root s JOIN library_root_policy p USING(root_library_id) WHERE s.library_id=music_resource_instance.library_id),0)";
const PENDING_HASH: &str = "hash_state='pending' AND content_digest IS NULL AND music_id IS NOT NULL \
    AND source_retired=0 AND availability IN ('unknown','available')";
const CURRENT_TASK: &str = "id = ?1 AND local_path = ?2 AND observation_revision = ?3 \
    AND observed_size = ?4 AND modified_ns IS ?5 AND hash_state = 'in_progress' \
    AND content_digest IS NULL AND music_id IS NOT NULL AND source_retired=0 AND availability IN ('unknown', 'available')";

fn task_is_current(conn: &Connection, task: &ResourceHashTask) -> Result<bool> {
    Ok(conn.query_row(
        &format!("SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE {CURRENT_TASK})"),
        params![
            task.observation.instance_id,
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
    )?)
}

fn task_from_row(row: &Row<'_>) -> rusqlite::Result<ResourceHashTask> {
    Ok(ResourceHashTask {
        local_path: row.get(0)?,
        library_id: row.get(5)?,
        observation: ResourceObservation {
            instance_id: row.get(1)?,
            revision: nonnegative_integer(row, 2)?,
            file_version: ResourceFileVersion {
                size: nonnegative_integer(row, 3)?,
                modified_ns: row.get::<_, Option<i64>>(4)?.map(|ns| ns as u64),
            },
        },
    })
}

impl SqliteStore {
    #[cfg(test)]
    pub(crate) fn claim_next_resource_hash(&self) -> Result<Option<ResourceHashTask>> {
        self.claim_resource_hash_outside("[]")
    }

    #[cfg(test)]
    pub(crate) fn claim_resource_hash_outside(&self, reading: &str) -> Result<Option<ResourceHashTask>> {
        self.claim_resource_hash_outside_sources(reading, "{}")
    }

    pub(crate) fn claim_resource_hash_outside_sources(
        &self,
        reading: &str,
        sources: &str,
    ) -> Result<Option<ResourceHashTask>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // An explicit completion request is rare and indexed independently of
        // the deferred population. Then visit ordinary-mode libraries first,
        // rather than testing every pending resource's inherited policy.
        let requested = tx
            .query_row(
                &format!(
                    "SELECT {TASK_COLUMNS} FROM music_resource_instance INDEXED BY idx_resource_hash_requested \
                WHERE {PENDING_HASH} AND hash_requested_revision=observation_revision AND {POLICY_ELIGIBLE} \
                AND NOT EXISTS(SELECT 1 FROM json_each(?1) busy WHERE busy.value IS music_resource_instance.library_id) AND {} ORDER BY id LIMIT 1",
                    super::source_read_available("music_resource_instance.local_path")
                ),
                params![reading, sources],
                task_from_row,
            )
            .optional()?;
        let task = match requested {
            Some(task) => Some(task),
            None => tx
                .query_row(
                    &format!(
                        "SELECT {TASK_COLUMNS} FROM \
                    (SELECT l.id AS eligible_library_id FROM library l \
                     LEFT JOIN library_scan_policy s ON s.library_id=l.id \
                     WHERE NOT COALESCE(s.basic_mode OR s.network_mount,0) UNION ALL SELECT NULL) eligible \
                    CROSS JOIN music_resource_instance INDEXED BY idx_resource_hash_library \
                    WHERE library_id IS eligible.eligible_library_id AND {PENDING_HASH} \
                    AND NOT EXISTS(SELECT 1 FROM json_each(?1) busy WHERE busy.value IS music_resource_instance.library_id) AND {} LIMIT 1",
                        super::source_read_available("music_resource_instance.local_path")
                    ),
                    params![reading, sources],
                    task_from_row,
                )
                .optional()?,
        };
        if let Some(task) = &task {
            tx.execute(
                "UPDATE music_resource_instance SET hash_state = 'in_progress' WHERE id = ?1",
                [task.observation.instance_id],
            )?;
        }
        tx.commit()?;
        Ok(task)
    }

    pub(crate) fn prepare_resource_hash(
        &self,
        task: &ResourceHashTask,
        version: ResourceFileVersion,
    ) -> Result<Option<ResourceHashTask>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !task_is_current(&tx, task)? {
            return Ok(None);
        }
        // Binding and library may legitimately change independently of bytes.
        // Reobserve the current relation, never a copied Music DTO or old scope.
        let (music_id, library_id): (MusicId, Option<String>) = tx.query_row(
            "SELECT music_id, library_id FROM music_resource_instance WHERE id = ?1",
            [task.observation.instance_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut music = Music::default();
        music.meta.id = music_id;
        music.meta.size = version.size;
        music.private.local_path = task.local_path.clone();
        music.private.library_id = library_id;
        let (observed, _) = observation::observe_in_tx(&tx, &music, version, &self.auth_public_key.to_string())?;
        let eligible: bool = tx.query_row(
            &format!("SELECT {POLICY_ELIGIBLE} FROM music_resource_instance WHERE id=?1"),
            [observed.instance_id],
            |row| row.get(0),
        )?;
        if !eligible {
            tx.execute(
                "UPDATE music_resource_instance SET hash_state='pending' WHERE id=?1",
                [observed.instance_id],
            )?;
            tx.commit()?;
            return Ok(None);
        }
        tx.execute(
            "UPDATE music_resource_instance SET hash_state = 'in_progress' WHERE id = ?1",
            [observed.instance_id],
        )?;
        let prepared = tx.query_row(
            &format!("SELECT {TASK_COLUMNS} FROM music_resource_instance WHERE id = ?1"),
            [observed.instance_id],
            task_from_row,
        )?;
        tx.commit()?;
        Ok(Some(prepared))
    }

    pub(crate) fn fail_resource_hash(&self, task: &ResourceHashTask) -> Result<bool> {
        self.end_resource_hash(task, "failed")
    }

    pub(crate) fn requeue_resource_hash(&self, task: &ResourceHashTask) -> Result<bool> {
        self.end_resource_hash(task, "pending")
    }

    fn end_resource_hash(&self, task: &ResourceHashTask, status: &str) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        Ok(conn.execute(
            &format!("UPDATE music_resource_instance SET hash_state = ?6 WHERE {CURRENT_TASK}"),
            params![
                task.observation.instance_id,
                task.local_path,
                i64::try_from(task.observation.revision)?,
                i64::try_from(task.observation.file_version.size)?,
                task.observation
                    .file_version
                    .modified_ns
                    .map(i64::try_from)
                    .transpose()?,
                status
            ],
        )? > 0)
    }

    pub(crate) fn reset_in_progress_resource_hashes(&self) -> Result<usize> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        Ok(conn.execute(
            "UPDATE music_resource_instance SET hash_state = 'pending' WHERE hash_state = 'in_progress'",
            [],
        )?)
    }

    /// Only this completed playback's observation may acquire deferred work.
    pub(crate) fn request_completed_resource_hash(&self, observation: ResourceObservation) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        Ok(conn.execute(
            "UPDATE music_resource_instance SET hash_requested_revision=?2,hash_state=CASE WHEN hash_state='failed' THEN 'pending' ELSE hash_state END \
             WHERE id=?1 AND observation_revision=?2 AND observed_size=?3 AND modified_ns IS ?4 \
             AND content_digest IS NULL AND music_id IS NOT NULL AND source_retired=0 AND availability IN ('unknown','available') \
             AND NOT EXISTS (SELECT 1 FROM library_file_root s JOIN library_root_policy p USING(root_library_id) WHERE s.library_id=music_resource_instance.library_id AND network_mount)",
            params![observation.instance_id,i64::try_from(observation.revision)?,i64::try_from(observation.file_version.size)?,observation.file_version.modified_ns.map(i64::try_from).transpose()?],
        )? > 0)
    }

    pub(crate) fn resource_metadata_is_basic(
        &self,
        instance: lianyin_share::structs::resource::ResourceInstanceId,
    ) -> Result<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        Ok(conn.query_row(
            "SELECT COALESCE(p.basic_mode,0) FROM music_resource_instance r LEFT JOIN library_file_root d ON d.library_id=r.library_id LEFT JOIN library_root_policy p ON p.root_library_id=d.root_library_id WHERE r.id=?1",
            [instance], |row| row.get(0),
        )?)
    }
}
