//! Shared snapshot/remapping for local forks and workspace copy creation.
use super::*;
use lianyin_share::structs::{
    player_state::QueuePlaybackState,
    zone_control::{ZoneQueueCopySorted, ZoneQueueCopyState},
};

impl SqliteStore {
    pub(in crate::db::sqlite_store) fn read_queue_copy_state_in_tx(
        tx: &Transaction<'_>,
        queue_id: &str,
    ) -> Result<ZoneQueueCopyState> {
        let meta = Self::get_queue_working_order_meta_in_conn(tx, queue_id)?.ok_or(ZoneAccessError::InvalidRequest)?;
        let playback = Self::get_queue_playback_state_in_conn(tx, queue_id)?.unwrap_or(QueuePlaybackState {
            queue_id: queue_id.to_owned(),
            order_mode: PlaybackOrderMode::Sequential,
            current_entry_id: Self::working_order_entry_ids_in_tx(tx, queue_id)?.first().cloned(),
            last_entry_id: None,
            shuffle_seed: None,
            shuffle_base_kind: None,
        });
        let sorted = Self::get_queue_sorted_baseline_meta_in_conn(tx, queue_id)?
            .map(|meta| -> Result<_> {
                Ok(ZoneQueueCopySorted {
                    entry_ids: Self::read_queue_sorted_baseline_entry_ids_in_conn(tx, queue_id)?,
                    sort_field: meta.sort_field,
                    sort_order: meta.sort_order,
                })
            })
            .transpose()?;
        Ok(ZoneQueueCopyState {
            name: tx.query_row("SELECT name FROM music_list WHERE id = ?1", [queue_id], |row| {
                row.get(0)
            })?,
            cover: tx.query_row("SELECT cover FROM music_list WHERE id = ?1", [queue_id], |row| {
                row.get(0)
            })?,
            entry_ids: Self::default_baseline_entry_ids_in_tx(tx, queue_id)?,
            working_entry_ids: Self::working_order_entry_ids_in_tx(tx, queue_id)?,
            origin: meta.origin,
            base_kind: meta.current_base_kind,
            sorted,
            order_mode: playback.order_mode,
            current_entry_id: playback.current_entry_id,
            last_entry_id: playback.last_entry_id,
            shuffle_seed: playback.shuffle_seed,
            shuffle_base_kind: playback.shuffle_base_kind,
        })
    }

    pub(in crate::db::sqlite_store) fn validate_queue_copy_state(state: &ZoneQueueCopyState, len: usize) -> bool {
        let ids: HashSet<_> = state.entry_ids.iter().collect();
        let permutation =
            |order: &[MusicListEntryId]| order.len() == len && order.iter().collect::<HashSet<_>>() == ids;
        state.entry_ids.len() == len
            && ids.len() == len
            && permutation(&state.working_entry_ids)
            && state
                .sorted
                .as_ref()
                .is_none_or(|sorted| permutation(&sorted.entry_ids))
            && state.current_entry_id.as_ref().is_none_or(|id| ids.contains(id))
            && state.last_entry_id.as_ref().is_none_or(|id| ids.contains(id))
            && (state.base_kind != WorkingBaseKind::SortedBaseline || state.sorted.is_some())
            && (state.shuffle_base_kind != Some(WorkingBaseKind::SortedBaseline) || state.sorted.is_some())
    }

    pub(super) fn receive_queue_in_tx(
        &self,
        tx: &Transaction<'_>,
        caller: &str,
        request: &ZoneQueueEditRequest,
        localization: &mut Option<RemoteMusicLocalizationResult>,
    ) -> Result<Result<ZoneQueueEditCommit, ZoneEditError>> {
        let ZoneQueueEdit::Receive {
            expected_version,
            content,
            state,
            append,
        } = &request.edit
        else {
            return Ok(Err(ZoneAccessError::InvalidRequest.into()));
        };
        let queue_id = &request.queue.queue_id;
        if expected_version.baseline_revision != Self::current_baseline_revision_in_tx(tx, queue_id)?
            || expected_version.working_order != Self::get_queue_working_order_meta_in_conn(tx, queue_id)?
        {
            return Ok(Err(ZoneAccessError::StaleRevision.into()));
        }
        if content.entries.is_empty() || !Self::validate_queue_copy_state(state, content.entries.len()) {
            return Ok(Err(ZoneAccessError::InvalidRequest.into()));
        }
        let (music_ids, selections) = match self.localize_zone_submission_in_tx(
            tx,
            caller,
            request.queue.target.host_endpoint_id,
            content,
            localization,
        )? {
            Ok(ids) => ids,
            Err(error) => return Ok(Err(error)),
        };
        let prefix = if *append {
            Self::ensure_queue_working_order_initialized_in_tx(tx, queue_id)?;
            let prefix = Self::read_queue_copy_state_in_tx(tx, queue_id)?;
            Self::append_occurrences(tx, queue_id, &music_ids)?;
            Some(prefix)
        } else {
            Self::replace_list_content_and_reset_queue_in_tx(tx, queue_id, &music_ids)?;
            None
        };
        let mut inserted = Self::default_baseline_entry_ids_in_tx(tx, queue_id)?;
        if let Some(old) = &prefix {
            inserted.drain(..old.entry_ids.len());
        }
        Self::write_zone_entry_sources_in_tx(tx, caller, &inserted, &selections)?;
        let remap = state.entry_ids.iter().cloned().zip(inserted.iter().cloned()).collect();
        Self::install_queue_copy_state_in_tx(tx, queue_id, state, &remap, prefix.as_ref())?;
        Ok(Ok(ZoneQueueEditCommit {
            version: Some(ZoneQueueReadVersion {
                baseline_revision: Self::current_baseline_revision_in_tx(tx, queue_id)?,
                working_order: Self::get_queue_working_order_meta_in_conn(tx, queue_id)?,
            }),
            changed: true,
            inserted_entries: inserted,
        }))
    }

    /// Install only content state. Epochs/revisions are allocated by target owners.
    pub(in crate::db::sqlite_store) fn install_queue_copy_state_in_tx(
        tx: &Transaction<'_>,
        queue_id: &str,
        state: &ZoneQueueCopyState,
        entry_id_map: &HashMap<MusicListEntryId, MusicListEntryId>,
        prefix: Option<&ZoneQueueCopyState>,
    ) -> Result<QueuePlaybackState> {
        let map_entry = |id: &MusicListEntryId| {
            entry_id_map
                .get(id)
                .cloned()
                .ok_or_else(|| anyhow!(ZoneAccessError::InvalidRequest))
        };
        let map_entries = |prefix: &[MusicListEntryId], ids: &[MusicListEntryId]| {
            prefix
                .iter()
                .cloned()
                .map(Ok)
                .chain(ids.iter().map(&map_entry))
                .collect::<Result<Vec<_>>>()
        };
        Self::replace_queue_working_order_with_entries_and_base_kind_in_tx(
            tx,
            queue_id,
            &map_entries(
                prefix.map_or(&[], |old| old.working_entry_ids.as_slice()),
                &state.working_entry_ids,
            )?,
            state.origin.clone(),
            Some(state.base_kind),
        )?;
        if let Some(sorted) = &state.sorted {
            Self::replace_queue_sorted_baseline_with_entries_in_tx(
                tx,
                queue_id,
                &map_entries(
                    prefix.map_or(&[], |old| {
                        old.sorted.as_ref().map_or(&old.entry_ids, |sorted| &sorted.entry_ids)
                    }),
                    &sorted.entry_ids,
                )?,
                &sorted.sort_field,
                &sorted.sort_order,
                Self::current_baseline_revision_in_tx(tx, queue_id)?,
            )?;
        } else if prefix.is_some() {
            Self::replace_queue_sorted_baseline_with_entries_in_tx(
                tx,
                queue_id,
                &Self::default_baseline_entry_ids_in_tx(tx, queue_id)?,
                &SortField::SortOrder,
                &lianyin_share::structs::music_list::SortOrder::Asc,
                Self::current_baseline_revision_in_tx(tx, queue_id)?,
            )?;
        } else {
            Self::ensure_queue_sorted_baseline_initialized_in_tx(tx, queue_id)?;
        }
        let playback = QueuePlaybackState {
            queue_id: queue_id.to_owned(),
            order_mode: state.order_mode,
            current_entry_id: state.current_entry_id.as_ref().map(&map_entry).transpose()?,
            last_entry_id: state.last_entry_id.as_ref().map(&map_entry).transpose()?,
            shuffle_seed: state.shuffle_seed,
            shuffle_base_kind: state.shuffle_base_kind,
        };
        Self::replace_queue_playback_state_in_tx(tx, &playback)?;
        Ok(playback)
    }
}
