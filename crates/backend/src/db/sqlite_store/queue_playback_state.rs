use anyhow::Result;
use rusqlite::{Connection, OptionalExtension, Row, params};

use lianyin_share::structs::{
    music::MusicListEntryId,
    player_state::{PlaybackOrderMode, QueuePlaybackState},
    playlist_order::WorkingBaseKind,
};

use super::SqliteStore;

fn order_mode_to_str(order_mode: &PlaybackOrderMode) -> &'static str {
    match order_mode {
        PlaybackOrderMode::Sequential => "sequential",
        PlaybackOrderMode::Shuffle => "shuffle",
    }
}

fn order_mode_from_str(value: &str) -> PlaybackOrderMode {
    match value {
        "shuffle" => PlaybackOrderMode::Shuffle,
        _ => PlaybackOrderMode::Sequential,
    }
}

fn working_base_kind_to_str(kind: &WorkingBaseKind) -> &'static str {
    match kind {
        WorkingBaseKind::DefaultBaseline => "default_baseline",
        WorkingBaseKind::SortedBaseline => "sorted_baseline",
    }
}

fn working_base_kind_from_str(value: &str) -> Option<WorkingBaseKind> {
    match value {
        "default_baseline" => Some(WorkingBaseKind::DefaultBaseline),
        "sorted_baseline" => Some(WorkingBaseKind::SortedBaseline),
        _ => None,
    }
}

fn row_to_queue_playback_state(row: &Row) -> rusqlite::Result<QueuePlaybackState> {
    let order_mode: String = row.get("order_mode")?;
    let shuffle_base_kind: Option<String> = row.get("shuffle_base_kind")?;
    Ok(QueuePlaybackState {
        queue_id: row.get("queue_id")?,
        order_mode: order_mode_from_str(&order_mode),
        current_entry_id: row.get("current_entry_id")?,
        last_entry_id: row.get("last_entry_id")?,
        shuffle_seed: row.get::<_, Option<i64>>("shuffle_seed")?.map(|value| value as u64),
        shuffle_base_kind: shuffle_base_kind.as_deref().and_then(working_base_kind_from_str),
    })
}

impl SqliteStore {
    pub fn get_queue_playback_state(&self, queue_id: &str) -> Result<Option<QueuePlaybackState>> {
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        Self::get_queue_playback_state_in_conn(&conn, queue_id)
    }

    pub fn upsert_queue_playback_state(&self, state: &QueuePlaybackState) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::replace_queue_playback_state_in_tx(&tx, state)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete_queue_playback_state(&self, queue_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::delete_queue_playback_state_in_tx(&tx, queue_id)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn ensure_queue_playback_state_initialized_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<QueuePlaybackState> {
        if let Some(state) = Self::get_queue_playback_state_in_conn(tx, queue_id)? {
            return Ok(state);
        }

        let state = QueuePlaybackState {
            queue_id: queue_id.to_string(),
            order_mode: PlaybackOrderMode::Sequential,
            current_entry_id: Self::first_working_entry_id_in_tx(tx, queue_id)?,
            last_entry_id: None,
            shuffle_seed: None,
            shuffle_base_kind: None,
        };
        Self::replace_queue_playback_state_in_tx(tx, &state)?;
        Ok(state)
    }

    pub(in crate::db::sqlite_store) fn sync_queue_playback_state_after_membership_change_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<()> {
        let state = Self::ensure_queue_playback_state_initialized_in_tx(tx, queue_id)?;
        let ordered_entry_ids = Self::current_working_entry_ids_in_tx(tx, queue_id)?;
        let current_entry_id = Self::normalize_current_entry(
            &ordered_entry_ids,
            state.current_entry_id.as_ref(),
            state.last_entry_id.as_ref(),
        );
        let last_entry_id = Self::normalize_last_entry(
            &ordered_entry_ids,
            current_entry_id.as_ref(),
            state.last_entry_id.as_ref(),
        );

        let normalized = QueuePlaybackState {
            queue_id: queue_id.to_string(),
            current_entry_id,
            last_entry_id,
            ..state
        };
        Self::replace_queue_playback_state_in_tx(tx, &normalized)
    }

    pub(super) fn replace_queue_playback_state_in_tx(
        tx: &rusqlite::Transaction<'_>,
        state: &QueuePlaybackState,
    ) -> Result<()> {
        let shuffle_base_kind = state.shuffle_base_kind.as_ref().map(working_base_kind_to_str);
        tx.execute(
            "INSERT INTO queue_playback_state \
             (queue_id, order_mode, current_entry_id, last_entry_id, shuffle_seed, shuffle_base_kind) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(queue_id) DO UPDATE SET \
               order_mode = excluded.order_mode, \
               current_entry_id = excluded.current_entry_id, \
               last_entry_id = excluded.last_entry_id, \
               shuffle_seed = excluded.shuffle_seed, \
               shuffle_base_kind = excluded.shuffle_base_kind",
            params![
                &state.queue_id,
                order_mode_to_str(&state.order_mode),
                &state.current_entry_id,
                &state.last_entry_id,
                state.shuffle_seed.map(|value| value as i64),
                shuffle_base_kind,
            ],
        )?;
        Ok(())
    }

    pub(super) fn delete_queue_playback_state_in_tx(tx: &rusqlite::Transaction<'_>, queue_id: &str) -> Result<()> {
        tx.execute(
            "DELETE FROM queue_playback_state WHERE queue_id = ?1",
            params![queue_id],
        )?;
        Ok(())
    }

    pub(super) fn get_queue_playback_state_in_conn(
        conn: &Connection,
        queue_id: &str,
    ) -> Result<Option<QueuePlaybackState>> {
        conn.prepare_cached("SELECT * FROM queue_playback_state WHERE queue_id = ?1")?
            .query_row(params![queue_id], row_to_queue_playback_state)
            .optional()
            .map_err(Into::into)
    }

    fn current_working_entry_ids_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<Vec<MusicListEntryId>> {
        let current_epoch: Option<i64> = tx
            .query_row(
                "SELECT current_epoch FROM queue_working_order_meta WHERE queue_id = ?1",
                params![queue_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(current_epoch) = current_epoch else {
            return Ok(Vec::new());
        };

        tx.prepare_cached(
            "SELECT entry_id FROM queue_working_order_entry \
             WHERE queue_id = ?1 AND epoch = ?2 \
             ORDER BY rank ASC",
        )?
        .query_map(params![queue_id, current_epoch], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    fn first_working_entry_id_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<Option<MusicListEntryId>> {
        Self::current_working_entry_ids_in_tx(tx, queue_id).map(|entries| entries.into_iter().next())
    }

    fn normalize_current_entry(
        ordered_entry_ids: &[MusicListEntryId],
        current_entry_id: Option<&MusicListEntryId>,
        last_entry_id: Option<&MusicListEntryId>,
    ) -> Option<MusicListEntryId> {
        if let Some(current_entry_id) = current_entry_id
            && ordered_entry_ids.iter().any(|entry_id| entry_id == current_entry_id)
        {
            return Some(current_entry_id.clone());
        }

        if let Some(last_entry_id) = last_entry_id
            && let Some(index) = ordered_entry_ids.iter().position(|entry_id| entry_id == last_entry_id)
        {
            if let Some(next_entry_id) = ordered_entry_ids.get(index.saturating_add(1)) {
                return Some(next_entry_id.clone());
            }
            if index > 0 {
                return Some(ordered_entry_ids[index - 1].clone());
            }
            return Some(last_entry_id.clone());
        }

        ordered_entry_ids.first().cloned()
    }

    fn normalize_last_entry(
        ordered_entry_ids: &[MusicListEntryId],
        current_entry_id: Option<&MusicListEntryId>,
        last_entry_id: Option<&MusicListEntryId>,
    ) -> Option<MusicListEntryId> {
        if let Some(last_entry_id) = last_entry_id
            && ordered_entry_ids.iter().any(|entry_id| entry_id == last_entry_id)
        {
            return Some(last_entry_id.clone());
        }

        let current_index =
            current_entry_id.and_then(|entry_id| ordered_entry_ids.iter().position(|candidate| candidate == entry_id));
        current_index
            .and_then(|index| index.checked_sub(1))
            .and_then(|index| ordered_entry_ids.get(index).cloned())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use iroh::SecretKey;
    use lianyin_share::structs::{
        music::MusicId,
        music_list::{ListKind, MusicList, SourceType},
        player_state::{PlaybackOrderMode, QueuePlaybackState},
        playlist_order::WorkingBaseKind,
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
    fn queue_playback_state_roundtrips_seed_pointer_and_base_kind() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("queue-a");
        store
            .create_music_list_tx(&queue, &music_ids(&["a", "b", "c"]))
            .unwrap();
        let entry_ids = store.get_list_entry_ids(&queue.id).unwrap();
        let state = QueuePlaybackState {
            queue_id: queue.id.clone(),
            order_mode: PlaybackOrderMode::Shuffle,
            current_entry_id: Some(entry_ids[1].clone()),
            last_entry_id: Some(entry_ids[0].clone()),
            shuffle_seed: Some(7),
            shuffle_base_kind: Some(WorkingBaseKind::SortedBaseline),
        };

        store.upsert_queue_playback_state(&state).unwrap();

        assert_eq!(store.get_queue_playback_state(&queue.id).unwrap(), Some(state));

        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn removing_current_entry_reanchors_queue_playback_state() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("queue-b");
        store
            .create_music_list_tx(&queue, &music_ids(&["a", "b", "c"]))
            .unwrap();
        let entry_ids = store.get_list_entry_ids(&queue.id).unwrap();
        store
            .upsert_queue_playback_state(&QueuePlaybackState {
                queue_id: queue.id.clone(),
                order_mode: PlaybackOrderMode::Sequential,
                current_entry_id: Some(entry_ids[1].clone()),
                last_entry_id: Some(entry_ids[0].clone()),
                shuffle_seed: None,
                shuffle_base_kind: None,
            })
            .unwrap();

        store.remove_list_entry_from_playlist(&queue.id, &entry_ids[1]).unwrap();

        let state = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
        let remaining_entry_ids = store.get_list_entry_ids(&queue.id).unwrap();

        assert_eq!(state.current_entry_id, Some(remaining_entry_ids[1].clone()));
        assert_eq!(state.last_entry_id, Some(entry_ids[0].clone()));

        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn queue_playback_state_persists_entry_ids_instead_of_music_ids() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("queue-c");
        store
            .create_music_list_tx(&queue, &music_ids(&["same-a", "same-a"]))
            .unwrap();
        let entry_ids = store.get_list_entry_ids(&queue.id).unwrap();

        store
            .upsert_queue_playback_state(&QueuePlaybackState {
                queue_id: queue.id.clone(),
                order_mode: PlaybackOrderMode::Sequential,
                current_entry_id: Some(entry_ids[1].clone()),
                last_entry_id: Some(entry_ids[0].clone()),
                shuffle_seed: None,
                shuffle_base_kind: None,
            })
            .unwrap();

        let state = store.get_queue_playback_state(&queue.id).unwrap().unwrap();

        assert_eq!(state.current_entry_id, Some(entry_ids[1].clone()));
        assert_ne!(state.current_entry_id, Some(entry_ids[0].clone()));

        drop(store);
        temp_dir.close().unwrap();
    }

    #[test]
    fn delete_queue_playback_state_removes_row() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("queue-d");
        store.create_music_list_tx(&queue, &music_ids(&["a", "b"])).unwrap();

        store.delete_queue_playback_state(&queue.id).unwrap();

        assert_eq!(store.get_queue_playback_state(&queue.id).unwrap(), None);

        drop(store);
        temp_dir.close().unwrap();
    }
}
