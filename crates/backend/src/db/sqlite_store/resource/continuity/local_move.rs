//! Filesystem inspection outside the DB lock, with transaction-local revalidation.
use super::*;
use std::collections::BTreeSet;

use crate::db::{
    LocalResourceMoveCandidate as MoveCandidate, LocalResourceMoveProbe, LocalResourceMoveSnapshot,
    ObservedLocalResourceMove,
};

impl LocalResourceMoveSnapshot {
    pub(crate) fn probe(self, music: &Music, check_sources: bool) -> Result<LocalResourceMoveProbe> {
        let next = ResourceSourceBasis::from_music(music);
        let mut old_paths = Vec::new();
        if check_sources {
            for (index, candidate) in self.rows.iter().enumerate() {
                if serde_json::from_str::<ResourceSourceBasis>(&candidate.basis)?.move_match_score(&next) != 0 {
                    old_paths.push(index);
                }
            }
        }
        Ok(LocalResourceMoveProbe {
            observed: ObservedLocalResourceMove {
                snapshot: self,
                missing: Default::default(),
                current: false,
            },
            old_paths,
        })
    }
}

impl LocalResourceMoveProbe {
    pub(crate) fn old_path(&self) -> Option<&std::path::Path> {
        self.old_paths
            .last()
            .map(|&index| std::path::Path::new(&self.observed.snapshot.rows[index].path))
    }

    /// Each old-path read is separately admitted against its actual source.
    pub(crate) fn observe_old(&mut self) -> bool {
        let Some(index) = self.old_paths.pop() else {
            return false;
        };
        let candidate = &self.observed.snapshot.rows[index];
        let absent = match std::fs::metadata(&candidate.path) {
            Ok(metadata) => !metadata.is_file(),
            Err(error) => matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ),
        };
        if absent {
            self.observed.missing.insert(candidate.instance);
        }
        true
    }

    pub(crate) fn finish(
        mut self,
        music: &Music,
        version: lianyin_share::structs::resource::ResourceFileVersion,
    ) -> Result<ObservedLocalResourceMove> {
        self.observed.current =
            lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&music.private.local_path)?)?
                == version;
        Ok(self.observed)
    }
}

impl ObservedLocalResourceMove {
    pub(crate) fn is_current(&self) -> bool {
        self.current
    }

    pub(crate) fn matching_sources(&self, music: &Music) -> Result<Vec<ResourceInstanceId>> {
        let next = ResourceSourceBasis::from_music(music);
        let mut best = 0;
        let mut matches = Vec::new();
        for candidate in &self.snapshot.rows {
            if !self.missing.contains(&candidate.instance) {
                continue;
            }
            let score = serde_json::from_str::<ResourceSourceBasis>(&candidate.basis)?.move_match_score(&next);
            if score > best {
                matches.clear();
                best = score;
            }
            if score != 0 && score == best {
                matches.push(candidate.instance);
            }
        }
        Ok(matches)
    }

    pub(crate) fn into_snapshot(self) -> LocalResourceMoveSnapshot {
        self.snapshot
    }
}

fn move_candidates(conn: &Connection, root: &str, candidates: &str) -> Result<Vec<MoveCandidate>> {
    Ok(conn.prepare("SELECT id,music_id,local_path,source_basis,library_id,observation_revision,observed_size,modified_ns,availability
        FROM music_resource_instance WHERE id IN (SELECT value FROM json_each(?2)) AND music_id IS NOT NULL
        AND retention='managed' AND source_retired=0 AND substr(local_path,1,length(?1))=?1 AND source_basis IS NOT NULL ORDER BY id")?
        .query_map(params![root,candidates], |r| Ok(MoveCandidate {
            instance:r.get(0)?,music_id:r.get(1)?,path:r.get(2)?,basis:r.get(3)?,library:r.get(4)?,
            revision:r.get(5)?,size:r.get(6)?,modified_ns:r.get(7)?,availability:r.get(8)?,
        }))?.collect::<rusqlite::Result<_>>()?)
}

impl SqliteStore {
    pub(crate) fn prepare_local_resource_move(
        &self,
        root: &str,
        candidates: &[ResourceInstanceId],
    ) -> Result<LocalResourceMoveSnapshot> {
        let root = format!("{}/", root.trim_end_matches('/'));
        let candidates = serde_json::to_string(candidates)?;
        let conn = self.conn.lock().map_err(|_| anyhow::anyhow!("SQLite lock poisoned"))?;
        let rows = move_candidates(&conn, &root, &candidates)?;
        Ok(LocalResourceMoveSnapshot { root, candidates, rows })
    }

    /// The serial scan owner alone adopts completed evidence, with the original
    /// candidate-set revision check and the new-path guard inside the transaction.
    pub(crate) fn restore_observed_local_resource_move(
        &self,
        observed: ObservedLocalResourceMove,
        expected: ResourceInstanceId,
        music: &Music,
        version: lianyin_share::structs::resource::ResourceFileVersion,
        guard: &crate::db::ScanPathGuard,
    ) -> Result<Option<(MusicId, String, BTreeSet<String>)>> {
        if !observed.current || observed.matching_sources(music)? != [expected] {
            return Ok(None);
        }
        let LocalResourceMoveSnapshot { root, candidates, rows } = observed.snapshot;
        let instance = expected;
        let id = rows
            .iter()
            .find(|row| row.instance == instance)
            .expect("verified move has a source row")
            .music_id
            .clone();
        let mut conn = self.conn.lock().map_err(|_| anyhow::anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        if !guard.permits(&lianyin_share::normalize_path_string(&music.private.local_path)) {
            return Ok(None);
        }
        if move_candidates(&tx, &root, &candidates)? != rows {
            return Ok(None);
        }
        let path = lianyin_share::normalize_path_string(&music.private.local_path);
        let occupied: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE local_path=?1)",
            [&path],
            |row| row.get(0),
        )?;
        if occupied {
            return Ok(None);
        }
        let old_path: String = tx.query_row(
            "SELECT local_path FROM music_resource_instance WHERE id=?1",
            [instance],
            |r| r.get(0),
        )?;
        let previous_scope = super::super::scope::scope_for_path(&tx, &old_path)?;
        // A location handoff invalidates observations/claims even when rename
        // preserves byte size and timestamp. Byte identity itself remains intact.
        tx.execute(
            "UPDATE music_resource_instance SET local_path=?2,library_id=?3,observation_revision=observation_revision+1,hash_state=CASE WHEN hash_state='in_progress' THEN 'pending' ELSE hash_state END WHERE id=?1",
            params![instance, path, music.private.library_id],
        )?;
        let moved_scope = super::super::scope::scope_for_path(&tx, &path)?;
        let mut changed_libraries = super::super::scope::account_resource_transition(&tx, previous_scope, moved_scope)?;
        let mut observed = music.clone();
        observed.meta.id = id.clone();
        let (_, _, changed) = super::super::observation::observe_in_tx_with_changes(
            &tx,
            &observed,
            version,
            &self.auth_public_key.to_string(),
        )?;
        changed_libraries.extend(changed);
        // An old metadata claimant releases itself through the existing stale-work owner.
        tx.execute("UPDATE music SET scrape_status=CASE WHEN scrape_status='in_progress' THEN scrape_status ELSE 'pending' END WHERE id=?1", [&id])?;
        tx.commit()?;
        Ok(Some((id, old_path, changed_libraries)))
    }
}
