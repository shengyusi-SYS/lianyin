use std::collections::HashSet;

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};

use lianyin_share::structs::{
    music::MusicListEntryId,
    music_list::{SortField, SortOrder},
};

use super::SqliteStore;

const SORTED_BASELINE_RANK_GAP: i64 = 1000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct QueueSortedBaselineMetaRecord {
    pub queue_id: String,
    pub current_revision: u64,
    pub sort_field: SortField,
    pub sort_order: SortOrder,
    pub baseline_revision: u64,
}

fn sort_field_to_str(sort_field: &SortField) -> &'static str {
    match sort_field {
        SortField::Title => "title",
        SortField::Artist => "artist",
        SortField::Album => "album",
        SortField::Year => "year",
        SortField::Duration => "duration",
        SortField::Genre => "genre",
        SortField::ArtistLetter => "artist_letter",
        SortField::PlayCount => "play_count",
        SortField::DateAdded => "date_added",
        SortField::FileModified => "file_modified",
        SortField::Random => "random",
        SortField::SortOrder => "sort_order",
    }
}

fn sort_field_from_str(value: &str) -> SortField {
    match value {
        "title" => SortField::Title,
        "artist" => SortField::Artist,
        "album" => SortField::Album,
        "year" => SortField::Year,
        "duration" => SortField::Duration,
        "genre" => SortField::Genre,
        "artist_letter" => SortField::ArtistLetter,
        "play_count" => SortField::PlayCount,
        "date_added" => SortField::DateAdded,
        "file_modified" => SortField::FileModified,
        "random" => SortField::Random,
        _ => SortField::SortOrder,
    }
}

fn sort_order_to_str(sort_order: &SortOrder) -> &'static str {
    match sort_order {
        SortOrder::Asc => "asc",
        SortOrder::Desc => "desc",
    }
}

fn sort_order_from_str(value: &str) -> SortOrder {
    match value {
        "desc" => SortOrder::Desc,
        _ => SortOrder::Asc,
    }
}

fn row_to_queue_sorted_baseline_meta(row: &Row) -> rusqlite::Result<QueueSortedBaselineMetaRecord> {
    let sort_field: String = row.get("sort_field")?;
    let sort_order: String = row.get("sort_order_dir")?;
    Ok(QueueSortedBaselineMetaRecord {
        queue_id: row.get("queue_id")?,
        current_revision: row.get::<_, i64>("current_revision")?.max(0) as u64,
        sort_field: sort_field_from_str(&sort_field),
        sort_order: sort_order_from_str(&sort_order),
        baseline_revision: row.get::<_, i64>("baseline_revision")?.max(0) as u64,
    })
}

impl SqliteStore {
    #[cfg(test)]
    pub(crate) fn get_queue_sorted_baseline_meta(
        &self,
        queue_id: &str,
    ) -> Result<Option<QueueSortedBaselineMetaRecord>> {
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        Self::get_queue_sorted_baseline_meta_in_conn(&conn, queue_id)
    }

    #[cfg(test)]
    pub(crate) fn read_queue_sorted_baseline_entry_ids(&self, queue_id: &str) -> Result<Vec<MusicListEntryId>> {
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        Self::read_queue_sorted_baseline_entry_ids_in_conn(&conn, queue_id)
    }

    #[cfg(test)]
    pub(crate) fn replace_queue_sorted_baseline_with_entries(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        sort_field: &SortField,
        sort_order: &SortOrder,
        baseline_revision: u64,
    ) -> Result<u64> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let revision = Self::replace_queue_sorted_baseline_with_entries_in_tx(
            &tx,
            queue_id,
            entry_ids,
            sort_field,
            sort_order,
            baseline_revision,
        )?;
        tx.commit()?;
        Ok(revision)
    }

    pub(super) fn ensure_queue_sorted_baseline_initialized_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<()> {
        let exists: bool = tx
            .query_row(
                "SELECT 1 FROM queue_sorted_baseline_meta WHERE queue_id = ?1",
                params![queue_id],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        if exists {
            return Ok(());
        }

        let baseline_revision: i64 = tx.query_row(
            "SELECT baseline_revision FROM music_list WHERE id = ?1",
            params![queue_id],
            |row| row.get(0),
        )?;
        let entry_ids = Self::default_baseline_entry_ids_in_tx(tx, queue_id)?;
        let revision = Self::next_queue_sorted_baseline_revision_in_tx(tx, queue_id)?;
        Self::insert_queue_sorted_baseline_entries_in_tx(tx, queue_id, revision, &entry_ids)?;
        tx.execute(
            "INSERT INTO queue_sorted_baseline_meta \
             (queue_id, current_revision, sort_field, sort_order_dir, baseline_revision) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(queue_id) DO UPDATE SET \
               current_revision = excluded.current_revision, \
               sort_field = excluded.sort_field, \
               sort_order_dir = excluded.sort_order_dir, \
               baseline_revision = excluded.baseline_revision",
            params![
                queue_id,
                revision as i64,
                sort_field_to_str(&SortField::SortOrder),
                sort_order_to_str(&SortOrder::Asc),
                baseline_revision,
            ],
        )?;
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn sync_queue_sorted_baseline_after_membership_change_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<()> {
        let Some(meta) = Self::get_queue_sorted_baseline_meta_in_conn(tx, queue_id)? else {
            return Self::ensure_queue_sorted_baseline_initialized_in_tx(tx, queue_id);
        };

        let baseline_revision: i64 = tx.query_row(
            "SELECT baseline_revision FROM music_list WHERE id = ?1",
            params![queue_id],
            |row| row.get(0),
        )?;
        let default_entry_ids = Self::default_baseline_entry_ids_in_tx(tx, queue_id)?;
        let current_entry_ids: Vec<MusicListEntryId> = tx
            .prepare_cached(
                "SELECT qsb.entry_id FROM queue_sorted_baseline_entry qsb \
                 JOIN list_music lm ON lm.entry_id = qsb.entry_id AND lm.list_id = qsb.queue_id \
                 WHERE qsb.queue_id = ?1 AND qsb.revision = ?2 \
                 ORDER BY qsb.rank ASC",
            )?
            .query_map(params![queue_id, meta.current_revision as i64], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let mut seen: HashSet<MusicListEntryId> = current_entry_ids.iter().cloned().collect();
        let mut merged = current_entry_ids;
        merged.extend(
            default_entry_ids
                .into_iter()
                .filter(|entry_id| seen.insert(entry_id.clone())),
        );

        let revision = Self::replace_queue_sorted_baseline_with_entries_in_tx(
            tx,
            queue_id,
            &merged,
            &meta.sort_field,
            &meta.sort_order,
            baseline_revision.max(0) as u64,
        )?;
        tx.execute(
            "UPDATE queue_sorted_baseline_meta SET current_revision = ?2 WHERE queue_id = ?1",
            params![queue_id, revision as i64],
        )?;
        Ok(())
    }

    pub(super) fn replace_queue_sorted_baseline_with_entries_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        sort_field: &SortField,
        sort_order: &SortOrder,
        baseline_revision: u64,
    ) -> Result<u64> {
        let revision = Self::next_queue_sorted_baseline_revision_in_tx(tx, queue_id)?;
        Self::insert_queue_sorted_baseline_entries_in_tx(tx, queue_id, revision, entry_ids)?;
        tx.execute(
            "INSERT INTO queue_sorted_baseline_meta \
             (queue_id, current_revision, sort_field, sort_order_dir, baseline_revision) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(queue_id) DO UPDATE SET \
               current_revision = excluded.current_revision, \
               sort_field = excluded.sort_field, \
               sort_order_dir = excluded.sort_order_dir, \
               baseline_revision = excluded.baseline_revision",
            params![
                queue_id,
                revision as i64,
                sort_field_to_str(sort_field),
                sort_order_to_str(sort_order),
                baseline_revision as i64,
            ],
        )?;
        Ok(revision)
    }

    pub(super) fn read_queue_sorted_baseline_entry_ids_in_conn(
        conn: &Connection,
        queue_id: &str,
    ) -> Result<Vec<MusicListEntryId>> {
        let Some(meta) = Self::get_queue_sorted_baseline_meta_in_conn(conn, queue_id)? else {
            return Ok(Vec::new());
        };

        conn.prepare_cached(
            "SELECT entry_id FROM queue_sorted_baseline_entry \
             WHERE queue_id = ?1 AND revision = ?2 \
             ORDER BY rank ASC",
        )?
        .query_map(params![queue_id, meta.current_revision as i64], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    pub(super) fn move_queue_sorted_baseline_entry_between_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        entry_id: &MusicListEntryId,
        predecessor_entry_id: Option<&MusicListEntryId>,
        successor_entry_id: Option<&MusicListEntryId>,
    ) -> Result<()> {
        let Some(meta) = Self::get_queue_sorted_baseline_meta_in_conn(tx, queue_id)? else {
            anyhow::bail!("queue sorted baseline not initialized: {queue_id}");
        };
        let revision = meta.current_revision;
        let current_rank = Self::rank_for_sorted_baseline_entry_in_tx(tx, queue_id, revision, entry_id)?
            .ok_or_else(|| anyhow::anyhow!("sorted baseline entry not found: {entry_id}"))?;
        let predecessor_rank =
            Self::sorted_baseline_anchor_rank_in_tx(tx, queue_id, revision, predecessor_entry_id, entry_id)?;
        let successor_rank =
            Self::sorted_baseline_anchor_rank_in_tx(tx, queue_id, revision, successor_entry_id, entry_id)?;
        let mut new_rank = Self::sorted_baseline_rank_between(predecessor_rank, successor_rank);
        if new_rank.is_none() {
            let center_rank = predecessor_rank.or(successor_rank).unwrap_or(current_rank);
            Self::rebalance_sorted_baseline_local_window_tx(tx, queue_id, revision, center_rank, 128)?;
            let predecessor_rank =
                Self::sorted_baseline_anchor_rank_in_tx(tx, queue_id, revision, predecessor_entry_id, entry_id)?;
            let successor_rank =
                Self::sorted_baseline_anchor_rank_in_tx(tx, queue_id, revision, successor_entry_id, entry_id)?;
            new_rank = Self::sorted_baseline_rank_between(predecessor_rank, successor_rank);
        }
        let Some(new_rank) = new_rank else {
            anyhow::bail!("unable to allocate sorted baseline rank for {entry_id} near {current_rank}");
        };
        tx.execute(
            "UPDATE queue_sorted_baseline_entry SET rank = ?4 WHERE queue_id = ?1 AND revision = ?2 AND entry_id = ?3",
            params![queue_id, revision as i64, entry_id, new_rank],
        )?;
        Ok(())
    }

    pub(super) fn get_queue_sorted_baseline_meta_in_conn(
        conn: &Connection,
        queue_id: &str,
    ) -> Result<Option<QueueSortedBaselineMetaRecord>> {
        conn.prepare_cached("SELECT * FROM queue_sorted_baseline_meta WHERE queue_id = ?1")?
            .query_row(params![queue_id], row_to_queue_sorted_baseline_meta)
            .optional()
            .map_err(Into::into)
    }

    fn next_queue_sorted_baseline_revision_in_tx(tx: &rusqlite::Transaction<'_>, queue_id: &str) -> Result<u64> {
        let current_revision: Option<i64> = tx
            .query_row(
                "SELECT current_revision FROM queue_sorted_baseline_meta WHERE queue_id = ?1",
                params![queue_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(current_revision.unwrap_or(0).max(0) as u64 + 1)
    }

    fn rank_for_sorted_baseline_entry_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        revision: u64,
        entry_id: &MusicListEntryId,
    ) -> Result<Option<i64>> {
        tx.prepare_cached(
            "SELECT rank FROM queue_sorted_baseline_entry WHERE queue_id = ?1 AND revision = ?2 AND entry_id = ?3",
        )?
        .query_row(params![queue_id, revision as i64, entry_id], |row| row.get("rank"))
        .optional()
        .map_err(Into::into)
    }

    fn sorted_baseline_anchor_rank_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        revision: u64,
        anchor_entry_id: Option<&MusicListEntryId>,
        moved_entry_id: &MusicListEntryId,
    ) -> Result<Option<i64>> {
        let Some(anchor_entry_id) = anchor_entry_id.filter(|anchor| anchor.as_str() != moved_entry_id.as_str()) else {
            return Ok(None);
        };
        Self::rank_for_sorted_baseline_entry_in_tx(tx, queue_id, revision, anchor_entry_id)?
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("sorted baseline anchor entry not found: {anchor_entry_id}"))
    }

    fn sorted_baseline_rank_between(predecessor_rank: Option<i64>, successor_rank: Option<i64>) -> Option<i64> {
        match (predecessor_rank, successor_rank) {
            (Some(predecessor), Some(successor)) if successor - predecessor > 1 => {
                Some(predecessor + (successor - predecessor) / 2)
            }
            (Some(predecessor), None) => Some(predecessor + SORTED_BASELINE_RANK_GAP),
            (None, Some(successor)) => Some(successor - SORTED_BASELINE_RANK_GAP),
            (None, None) => Some(SORTED_BASELINE_RANK_GAP),
            _ => None,
        }
    }

    fn rebalance_sorted_baseline_local_window_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        revision: u64,
        center_rank: i64,
        max_window_len: usize,
    ) -> Result<usize> {
        let total_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM queue_sorted_baseline_entry WHERE queue_id = ?1 AND revision = ?2",
            params![queue_id, revision as i64],
            |row| row.get(0),
        )?;
        if total_count <= 0 {
            return Ok(0);
        }

        let mut window_len = max_window_len.clamp(1, total_count as usize);
        loop {
            let mut rows: Vec<(MusicListEntryId, i64)> = tx
                .prepare_cached(
                    "SELECT entry_id, rank FROM queue_sorted_baseline_entry \
                     WHERE queue_id = ?1 AND revision = ?2 \
                     ORDER BY ABS(rank - ?3) ASC, rank ASC LIMIT ?4",
                )?
                .query_map(
                    params![queue_id, revision as i64, center_rank, window_len as i64],
                    |row| Ok((row.get("entry_id")?, row.get("rank")?)),
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.is_empty() {
                return Ok(0);
            }
            rows.sort_by_key(|(_, rank)| *rank);

            let first_rank = rows.first().map(|(_, rank)| *rank).unwrap_or(center_rank);
            let last_rank = rows.last().map(|(_, rank)| *rank).unwrap_or(center_rank);
            let lower_bound = tx
                .query_row(
                    "SELECT rank FROM queue_sorted_baseline_entry \
                     WHERE queue_id = ?1 AND revision = ?2 AND rank < ?3 \
                     ORDER BY rank DESC LIMIT 1",
                    params![queue_id, revision as i64, first_rank],
                    |row| row.get(0),
                )
                .optional()?;
            let upper_bound = tx
                .query_row(
                    "SELECT rank FROM queue_sorted_baseline_entry \
                     WHERE queue_id = ?1 AND revision = ?2 AND rank > ?3 \
                     ORDER BY rank ASC LIMIT 1",
                    params![queue_id, revision as i64, last_rank],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(new_ranks) =
                Self::sorted_rebalance_window_ranks(lower_bound, upper_bound, rows.len(), SORTED_BASELINE_RANK_GAP)
            {
                for (index, (entry_id, _)) in rows.iter().enumerate() {
                    tx.execute(
                        "UPDATE queue_sorted_baseline_entry SET rank = ?4 WHERE queue_id = ?1 AND revision = ?2 AND entry_id = ?3",
                        params![queue_id, revision as i64, entry_id, i64::MIN / 2 + index as i64],
                    )?;
                }
                for ((entry_id, _), rank) in rows.iter().zip(new_ranks.into_iter()) {
                    tx.execute(
                        "UPDATE queue_sorted_baseline_entry SET rank = ?4 WHERE queue_id = ?1 AND revision = ?2 AND entry_id = ?3",
                        params![queue_id, revision as i64, entry_id, rank],
                    )?;
                }
                return Ok(rows.len());
            }

            if window_len >= total_count as usize {
                anyhow::bail!("unable to rebalance sorted baseline rank window for {queue_id}");
            }
            window_len = (window_len.saturating_mul(2)).min(total_count as usize);
        }
    }

    fn sorted_rebalance_window_ranks(
        lower_bound: Option<i64>,
        upper_bound: Option<i64>,
        len: usize,
        rank_gap: i64,
    ) -> Option<Vec<i64>> {
        if len == 0 {
            return Some(Vec::new());
        }
        match (lower_bound, upper_bound) {
            (Some(lower), Some(upper)) => {
                let span = upper.checked_sub(lower)?;
                let step = span / (len as i64 + 1);
                if step <= 1 {
                    return None;
                }
                Some((0..len).map(|index| lower + step * (index as i64 + 1)).collect())
            }
            (Some(lower), None) => Some((0..len).map(|index| lower + rank_gap * (index as i64 + 1)).collect()),
            (None, Some(upper)) => Some((0..len).map(|index| upper - rank_gap * (len - index) as i64).collect()),
            (None, None) => Some((0..len).map(|index| rank_gap * (index as i64 + 1)).collect()),
        }
    }

    fn insert_queue_sorted_baseline_entries_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        revision: u64,
        entry_ids: &[MusicListEntryId],
    ) -> Result<()> {
        for (index, entry_id) in entry_ids.iter().enumerate() {
            tx.execute(
                "INSERT INTO queue_sorted_baseline_entry (queue_id, revision, rank, entry_id) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    queue_id,
                    revision as i64,
                    (index as i64 + 1) * SORTED_BASELINE_RANK_GAP,
                    entry_id,
                ],
            )?;
        }
        Ok(())
    }

    pub(super) fn default_baseline_entry_ids_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<Vec<MusicListEntryId>> {
        tx.prepare_cached("SELECT entry_id FROM list_music WHERE list_id = ?1 ORDER BY sort_order ASC, entry_id ASC")?
            .query_map(params![queue_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use iroh::SecretKey;
    use lianyin_share::structs::{
        music::MusicId,
        music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    };

    use crate::db::sqlite_store::SqliteStore;

    fn tmp_store() -> (TempDir, SqliteStore) {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("lianyin.db");
        let auth_public_key = SecretKey::generate().public();
        let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
        (temp_dir, store)
    }

    fn queue(id: &str) -> MusicList {
        MusicList {
            id: id.to_string(),
            kind: ListKind::Queue,
            name: "Queue".to_string(),
            source_type: SourceType::Explicit,
            ..Default::default()
        }
    }

    fn seeded_music_id(seed: &str) -> MusicId {
        let mut bytes = [0_u8; 16];
        for (index, byte) in seed.bytes().enumerate() {
            let primary = index % 16;
            let secondary = (index * 7 + 3) % 16;
            bytes[primary] = bytes[primary].wrapping_add(byte);
            bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        uuid::Uuid::from_bytes(bytes).into()
    }

    fn music_ids(values: &[&str]) -> Vec<MusicId> {
        values.iter().map(|value| seeded_music_id(value)).collect()
    }

    #[test]
    fn sorted_baseline_roundtrips_and_preserves_relative_order() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("queue-a");
        store
            .create_music_list_tx(&queue, &music_ids(&["a", "b", "c"]))
            .unwrap();
        let entry_ids = store.get_list_entry_ids(&queue.id).unwrap();

        store
            .replace_queue_sorted_baseline_with_entries(
                &queue.id,
                &[entry_ids[2].clone(), entry_ids[0].clone(), entry_ids[1].clone()],
                &SortField::Title,
                &SortOrder::Desc,
                1,
            )
            .unwrap();

        let meta = store.get_queue_sorted_baseline_meta(&queue.id).unwrap().unwrap();
        let ordered = store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap();

        assert_eq!(meta.sort_field, SortField::Title);
        assert_eq!(meta.sort_order, SortOrder::Desc);
        assert_eq!(
            ordered,
            vec![entry_ids[2].clone(), entry_ids[0].clone(), entry_ids[1].clone()]
        );

        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn library_file_modified_sort_queue_baseline_roundtrips_stable_field() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("queue-file-modified");
        store.create_music_list_tx(&queue, &music_ids(&["a"])).unwrap();
        let entry_ids = store.get_list_entry_ids(&queue.id).unwrap();

        store
            .replace_queue_sorted_baseline_with_entries(
                &queue.id,
                &entry_ids,
                &SortField::FileModified,
                &SortOrder::Desc,
                1,
            )
            .unwrap();

        let meta = store.get_queue_sorted_baseline_meta(&queue.id).unwrap().unwrap();
        assert_eq!(meta.sort_field, SortField::FileModified);
        assert_eq!(meta.sort_order, SortOrder::Desc);

        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn membership_change_updates_default_and_sorted_baselines_in_same_tx() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("queue-b");
        store
            .create_music_list_tx(&queue, &music_ids(&["a", "b", "c"]))
            .unwrap();
        let entry_ids = store.get_list_entry_ids(&queue.id).unwrap();
        store
            .replace_queue_sorted_baseline_with_entries(
                &queue.id,
                &[entry_ids[2].clone(), entry_ids[0].clone(), entry_ids[1].clone()],
                &SortField::Title,
                &SortOrder::Asc,
                1,
            )
            .unwrap();

        store.list_music_append(&queue.id, &music_ids(&["d"])).unwrap();

        let default_entries = store.get_list_entry_ids(&queue.id).unwrap();
        let sorted_entries = store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap();

        assert_eq!(
            sorted_entries[..3],
            [entry_ids[2].clone(), entry_ids[0].clone(), entry_ids[1].clone()]
        );
        assert_eq!(sorted_entries[3], default_entries[3]);

        drop(store);
        temp_dir.close().unwrap();
    }
}
