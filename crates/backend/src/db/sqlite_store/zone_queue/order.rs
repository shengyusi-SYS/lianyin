use super::*;
use lianyin_share::structs::playlist_order::WorkingOrderOrigin;
use rand::{SeedableRng, rngs::StdRng, seq::SliceRandom};

impl SqliteStore {
    pub(super) fn set_zone_queue_playback_order_in_tx(
        tx: &Transaction<'_>,
        queue_id: &str,
        mode: PlaybackOrderMode,
    ) -> Result<bool> {
        Self::ensure_queue_working_order_initialized_in_tx(tx, queue_id)?;
        let mut playback = Self::ensure_queue_playback_state_initialized_in_tx(tx, queue_id)?;
        if playback.order_mode == mode {
            return Ok(false);
        }
        match mode {
            PlaybackOrderMode::Shuffle => {
                let base_kind = Self::get_queue_working_order_meta_in_conn(tx, queue_id)?
                    .map(|meta| meta.current_base_kind)
                    .unwrap_or(WorkingBaseKind::DefaultBaseline);
                let mut entries = match base_kind {
                    WorkingBaseKind::DefaultBaseline => Self::default_baseline_entry_ids_in_tx(tx, queue_id)?,
                    WorkingBaseKind::SortedBaseline => sorted_entries_or_default(tx, queue_id)?,
                };
                let seed = rand::random::<u64>();
                entries.shuffle(&mut StdRng::seed_from_u64(seed));
                if let Some(anchor) = playback.current_entry_id.as_ref().or(playback.last_entry_id.as_ref()) {
                    if let Some(index) = entries.iter().position(|entry| entry == anchor) {
                        let anchor = entries.remove(index);
                        entries.insert(0, anchor);
                    }
                }
                Self::replace_queue_working_order_with_entries_and_base_kind_in_tx(
                    tx,
                    queue_id,
                    &entries,
                    WorkingOrderOrigin::Custom,
                    Some(base_kind),
                )?;
                playback.shuffle_seed = Some(seed);
                playback.shuffle_base_kind = Some(base_kind);
            }
            PlaybackOrderMode::Sequential => {
                match playback.shuffle_base_kind.unwrap_or(WorkingBaseKind::DefaultBaseline) {
                    WorkingBaseKind::DefaultBaseline => {
                        Self::mirror_baseline_to_working_order_in_tx(
                            tx,
                            queue_id,
                            WorkingOrderOrigin::BaselineMirrored,
                        )?;
                    }
                    WorkingBaseKind::SortedBaseline => {
                        let entries = sorted_entries_or_default(tx, queue_id)?;
                        Self::replace_queue_working_order_with_entries_and_base_kind_in_tx(
                            tx,
                            queue_id,
                            &entries,
                            WorkingOrderOrigin::Custom,
                            Some(WorkingBaseKind::SortedBaseline),
                        )?;
                    }
                }
                playback.shuffle_seed = None;
                playback.shuffle_base_kind = None;
            }
        }
        playback.order_mode = mode;
        Self::replace_queue_playback_state_in_tx(tx, &playback)?;
        Ok(true)
    }
}

fn sorted_entries_or_default(tx: &Transaction<'_>, queue_id: &str) -> Result<Vec<MusicListEntryId>> {
    let entries = SqliteStore::read_queue_sorted_baseline_entry_ids_in_conn(tx, queue_id)?;
    if entries.is_empty() {
        SqliteStore::default_baseline_entry_ids_in_tx(tx, queue_id)
    } else {
        Ok(entries)
    }
}
