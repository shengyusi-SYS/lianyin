use std::collections::HashSet;

use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Row, params};
use tracing::{info, warn};

use lianyin_share::structs::{
    audio_input::{AudioSourceKind, QueueAudioSource},
    invoke::{PlaylistTrackEntry, QueueLiveSource},
    music::MusicListEntryId,
    music_list::{SortField, SortOrder},
    player_state::QueuePlaybackState,
    playlist_order::{QueueWorkingOrderMeta, WorkingBaseKind, WorkingOrderOrigin},
};

use super::SqliteStore;
use super::catalog::rows;
use super::music::{META_COLUMNS_M, row_to_music_meta};
use lianyin_share::structs::zone_control::{ZoneAccessError, ZoneMediaError, ZoneQueueReadVersion};

pub(crate) struct QueueTracksSnapshot {
    pub sort_field: SortField,
    pub sort_order: SortOrder,
    pub items: Vec<PlaylistTrackEntry>,
    pub total: u64,
    pub working_order_meta: Option<QueueWorkingOrderMeta>,
    pub playback_state: Option<QueuePlaybackState>,
    pub read_version: ZoneQueueReadVersion,
    pub resume_entry_id: Option<MusicListEntryId>,
}

const WORKING_ORDER_RANK_GAP: i64 = 1000;

pub(super) fn origin_to_str(origin: &WorkingOrderOrigin) -> &'static str {
    match origin {
        WorkingOrderOrigin::BaselineMirrored => "baseline_mirrored",
        WorkingOrderOrigin::Custom => "custom",
    }
}

fn origin_from_str(value: &str) -> WorkingOrderOrigin {
    match value {
        "custom" => WorkingOrderOrigin::Custom,
        _ => WorkingOrderOrigin::BaselineMirrored,
    }
}

pub(super) fn base_kind_to_str(base_kind: &WorkingBaseKind) -> &'static str {
    match base_kind {
        WorkingBaseKind::DefaultBaseline => "default_baseline",
        WorkingBaseKind::SortedBaseline => "sorted_baseline",
    }
}

fn base_kind_from_str(value: &str) -> WorkingBaseKind {
    match value {
        "sorted_baseline" => WorkingBaseKind::SortedBaseline,
        _ => WorkingBaseKind::DefaultBaseline,
    }
}

fn row_to_queue_track(row: &Row) -> rusqlite::Result<PlaylistTrackEntry> {
    let source = row.get::<_, Option<String>>("audio_source")?;
    let live_source = match source
        .map(|json| serde_json::from_str::<QueueAudioSource>(&json))
        .transpose()
        .map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                row.as_ref().column_index("audio_source").unwrap_or_default(),
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })? {
        Some(QueueAudioSource::Saved {
            owner,
            kind: AudioSourceKind::Network,
            ..
        }) => Some(QueueLiveSource { owner: Some(owner) }),
        Some(QueueAudioSource::Link { .. }) => Some(QueueLiveSource { owner: None }),
        _ => None,
    };
    Ok(PlaylistTrackEntry {
        live_source,
        entry_id: row.get("entry_id")?,
        sort_order: row.get("sort_order")?,
        music_id: row.get("entry_music_id")?,
        music: row_to_music_meta(row)?,
    })
}

fn row_to_queue_working_order_meta(row: &Row) -> rusqlite::Result<QueueWorkingOrderMeta> {
    let origin: String = row.get("origin")?;
    let current_base_kind: String = row.get("current_base_kind")?;
    Ok(QueueWorkingOrderMeta {
        queue_id: row.get("queue_id")?,
        current_epoch: row.get::<_, i64>("current_epoch")?.max(0) as u64,
        authority_revision: row.get::<_, i64>("authority_revision")?.max(0) as u64,
        origin: origin_from_str(&origin),
        current_base_kind: base_kind_from_str(&current_base_kind),
        baseline_revision: row.get::<_, i64>("baseline_revision")?.max(0) as u64,
    })
}

impl SqliteStore {
    pub fn ensure_queue_working_order_initialized(&self, queue_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::ensure_queue_working_order_initialized_in_tx(&tx, queue_id)?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn ensure_queue_working_order_initialized_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<()> {
        if let Some(meta) = Self::get_queue_working_order_meta_in_conn(tx, queue_id)? {
            let current_epoch_entry_count = Self::current_epoch_entry_count_in_conn(tx, queue_id, meta.current_epoch)?;
            if current_epoch_entry_count == 0 {
                let snapshot_count = Self::snapshot_entry_count_in_conn(tx, queue_id)?;
                if snapshot_count > 0 {
                    warn!(
                        queue_id,
                        current_epoch = meta.current_epoch,
                        authority_revision = meta.authority_revision,
                        baseline_revision = meta.baseline_revision,
                        origin = ?meta.origin,
                        current_base_kind = ?meta.current_base_kind,
                        current_epoch_entry_count,
                        snapshot_count,
                        "queue working order meta exists but current epoch has no entries"
                    );
                } else {
                    info!(
                        queue_id,
                        current_epoch = meta.current_epoch,
                        authority_revision = meta.authority_revision,
                        baseline_revision = meta.baseline_revision,
                        origin = ?meta.origin,
                        current_base_kind = ?meta.current_base_kind,
                        current_epoch_entry_count,
                        snapshot_count,
                        "queue working order meta points to an empty queue"
                    );
                }
            }
            return Ok(());
        }
        let snapshot_count = Self::snapshot_entry_count_in_conn(tx, queue_id)?;
        info!(
            queue_id,
            snapshot_count, "queue working order meta missing; mirroring baseline into working order"
        );
        Self::mirror_baseline_to_working_order_in_tx(tx, queue_id, WorkingOrderOrigin::BaselineMirrored)
    }

    pub fn get_queue_working_order_meta(&self, queue_id: &str) -> Result<Option<QueueWorkingOrderMeta>> {
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        conn.prepare_cached("SELECT * FROM queue_working_order_meta WHERE queue_id = ?1")?
            .query_row(params![queue_id], row_to_queue_working_order_meta)
            .optional()
            .map_err(Into::into)
    }

    pub fn read_queue_working_order_window(
        &self,
        queue_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<Vec<(MusicListEntryId, i64)>> {
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let Some(meta) = Self::get_queue_working_order_meta_in_conn(&conn, queue_id)? else {
            return Ok(Vec::new());
        };
        conn.prepare_cached(
            "SELECT entry_id, rank FROM queue_working_order_entry \
             WHERE queue_id = ?1 AND epoch = ?2 \
             ORDER BY rank ASC LIMIT ?3 OFFSET ?4",
        )?
        .query_map(
            params![queue_id, meta.current_epoch as i64, limit as i64, offset as i64],
            |row| Ok((row.get("entry_id")?, row.get("rank")?)),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
    }

    pub(crate) fn query_queue_tracks_snapshot(
        &self,
        queue_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<QueueTracksSnapshot> {
        self.query_queue_tracks_snapshot_inner(queue_id, offset, limit, None, false, None)
    }

    pub(crate) fn query_zone_queue_window(
        &self,
        queue_id: &str,
        offset: u32,
        limit: u32,
        expected: Option<&ZoneQueueReadVersion>,
    ) -> Result<QueueTracksSnapshot> {
        self.query_queue_tracks_snapshot_inner(queue_id, offset, limit, expected, true, None)
    }

    pub(crate) fn query_zone_queue_page(
        &self,
        args: &lianyin_share::structs::invoke::GetZoneQueueWindowInvoke,
    ) -> Result<QueueTracksSnapshot> {
        self.query_queue_tracks_snapshot_inner(
            &args.queue_id,
            args.offset,
            args.limit,
            args.expected_version.as_ref(),
            true,
            args.after_entry_id.as_ref(),
        )
    }

    fn query_queue_tracks_snapshot_inner(
        &self,
        queue_id: &str,
        offset: u32,
        limit: u32,
        expected: Option<&ZoneQueueReadVersion>,
        zone_read: bool,
        after_entry_id: Option<&MusicListEntryId>,
    ) -> Result<QueueTracksSnapshot> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let list: Option<(i64, String, bool)> = tx
            .query_row(
                "SELECT baseline_revision, kind, is_visible FROM music_list WHERE id = ?1",
                params![queue_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        if zone_read {
            ensure!(
                list.as_ref()
                    .is_some_and(|(_, kind, visible)| kind == "queue" && *visible),
                ZoneAccessError::InvalidRequest
            );
        }
        Self::ensure_queue_working_order_initialized_in_tx(&tx, queue_id)?;
        let working_order_meta = Self::get_queue_working_order_meta_in_conn(&tx, queue_id)?;
        let (sort_field, sort_order) = match working_order_meta.as_ref().map(|meta| meta.current_base_kind) {
            Some(WorkingBaseKind::SortedBaseline) => {
                let sorted = Self::get_queue_sorted_baseline_meta_in_conn(&tx, queue_id)?
                    .ok_or(ZoneAccessError::InvalidRequest)?;
                (sorted.sort_field, sorted.sort_order)
            }
            _ => (SortField::SortOrder, SortOrder::Asc),
        };
        let read_version = ZoneQueueReadVersion {
            baseline_revision: list.map(|(revision, _, _)| revision.max(0) as u64).unwrap_or_default(),
            working_order: working_order_meta.clone(),
        };
        ensure!(
            expected.is_none_or(|expected| expected == &read_version),
            ZoneAccessError::StaleRevision
        );
        let read = |offset, limit| {
            Self::query_queue_working_order_tracks_in_conn(&tx, queue_id, offset, limit, working_order_meta.as_ref())
        };
        let (items, total) = if let Some(entry_id) = after_entry_id {
            ensure!(offset == 0, ZoneAccessError::InvalidRequest);
            let meta = working_order_meta.as_ref().ok_or(ZoneAccessError::StaleRevision)?;
            let index = Self::queue_track_index_in_conn(&tx, queue_id, entry_id, meta)?
                .ok_or(ZoneAccessError::StaleRevision)?;
            let index = u32::try_from(index)?;
            let (mut items, total) = read(index.saturating_add(1), limit)?;
            let wrap = limit.saturating_sub(items.len() as u32).min(index);
            if wrap > 0 {
                items.extend(read(0, wrap)?.0);
            }
            (items, total)
        } else {
            read(offset, limit)?
        };
        let playback_state = Self::get_queue_playback_state_in_conn(&tx, queue_id)?;
        let resume_entry_id = if let Some(meta) = &working_order_meta {
            let current = playback_state
                .as_ref()
                .and_then(|state| state.current_entry_id.as_ref());
            let last = playback_state.as_ref().and_then(|state| state.last_entry_id.as_ref());
            tx.query_row(
                "SELECT qwo.entry_id FROM queue_working_order_entry qwo \
                 JOIN list_music lm ON lm.entry_id = qwo.entry_id AND lm.list_id = qwo.queue_id \
                 LEFT JOIN music_identity_redirect identity ON identity.previous_id = lm.music_id \
                 JOIN music m ON m.id = COALESCE(identity.effective_id, lm.music_id) \
                 WHERE qwo.queue_id = ?1 AND qwo.epoch = ?2 \
                 ORDER BY CASE WHEN qwo.entry_id = ?3 THEN 0 WHEN qwo.entry_id = ?4 THEN 1 ELSE 2 END, \
                 qwo.rank, qwo.entry_id LIMIT 1",
                params![queue_id, meta.current_epoch as i64, current, last],
                |row| row.get(0),
            )
            .optional()?
        } else {
            None
        };
        tx.commit()?;
        Ok(QueueTracksSnapshot {
            sort_field,
            sort_order,
            items,
            total,
            working_order_meta,
            playback_state,
            read_version,
            resume_entry_id,
        })
    }

    /// A search hit can reuse a normal occurrence in the displayed order.
    /// Only read matching rows. A queue can contain another version of the
    /// track, a pinned file, or a shared occurrence with the same catalog ID.
    pub(crate) fn ordinary_queue_occurrence(
        &self,
        source: &lianyin_share::structs::zone_control::ZoneQueueRef,
        music: &lianyin_share::structs::music::MusicId,
        member: Option<i64>,
    ) -> Result<Option<MusicListEntryId>> {
        let conn = self
            .conn
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let mut statement=conn.prepare_cached(
            "SELECT lm.entry_id, s.sources
             FROM zone_workspace_queue w
             JOIN music_list list ON list.id=w.queue_id AND list.kind='queue' AND list.is_visible=1
             JOIN list_music lm ON lm.list_id=w.queue_id
             JOIN queue_working_order_meta m ON m.queue_id=w.queue_id
             JOIN queue_working_order_entry q ON q.queue_id=m.queue_id AND q.epoch=m.current_epoch AND q.entry_id=lm.entry_id
             LEFT JOIN music_identity_redirect identity ON identity.previous_id=lm.music_id
             LEFT JOIN zone_queue_entry_sources s ON s.entry_id=lm.entry_id
             WHERE w.zone_id=?1 AND w.queue_id=?2 AND COALESCE(identity.effective_id,lm.music_id)=?3
               AND lm.position_member_id IS ?4
             ORDER BY q.rank,q.entry_id"
        )?;
        let mut matches = statement.query(params![source.target.zone_id, source.queue_id, music, member])?;
        while let Some(row) = matches.next()? {
            if let Some(json) = row.get_ref(1)?.as_str_or_null()? {
                let sources: lianyin_share::structs::zone_control::ZoneQueueEntrySources = serde_json::from_str(json)?;
                if sources.file.is_some()
                    || sources.audio_source.is_some()
                    || sources.submitter.endpoint_id != source.target.host_endpoint_id.to_string()
                {
                    continue;
                }
            }
            return Ok(Some(row.get(0)?));
        }
        Ok(None)
    }

    /// Display-only read: never initializes or advances a working order.
    pub(crate) fn read_zone_entry_metadata(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
    ) -> Result<Vec<lianyin_share::structs::zone_control::ZoneEntryMetadata>> {
        ensure!(entry_ids.len() <= 256, ZoneAccessError::InvalidRequest);
        if entry_ids.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self
            .conn
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let sql = format!(
            "SELECT {META_COLUMNS_M}, lm.position_member_id,lm.entry_id AS entry_id \
             FROM list_music lm JOIN music_list list ON list.id = lm.list_id \
             LEFT JOIN music_identity_redirect identity ON identity.previous_id = lm.music_id \
             JOIN music m ON m.id = COALESCE(identity.effective_id, lm.music_id) \
             WHERE lm.list_id = ?1 AND list.kind = 'queue' AND list.is_visible = 1 \
               AND lm.entry_id IN (SELECT value FROM json_each(?2))"
        );
        let mut records = conn
            .prepare_cached(&sql)?
            .query_map(params![queue_id, serde_json::to_string(entry_ids)?], |row| {
                Ok((
                    lianyin_share::structs::zone_control::ZoneEntryMetadata {
                        entry_id: row.get("entry_id")?,
                        music: row_to_music_meta(row)?,
                    },
                    row.get("position_member_id")?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows::project(&conn, records.iter_mut().map(|(entry, id)| (&mut entry.music, *id)))?;
        Ok(records.into_iter().map(|(entry, _)| entry).collect())
    }

    pub(crate) fn resolve_zone_queue_entry(
        &self,
        queue_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<PlaylistTrackEntry> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|error| anyhow::anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        ensure!(
            Self::list_is_queue_in_tx(&tx, queue_id)?,
            ZoneAccessError::InvalidRequest
        );
        Self::ensure_queue_working_order_initialized_in_tx(&tx, queue_id)?;
        let meta = Self::get_queue_working_order_meta_in_conn(&tx, queue_id)?.ok_or(ZoneMediaError::EntryMissing)?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM queue_working_order_entry qwo JOIN list_music lm ON lm.entry_id = qwo.entry_id AND lm.list_id = qwo.queue_id WHERE qwo.queue_id = ?1 AND qwo.epoch = ?2 AND qwo.entry_id = ?3)",
            params![queue_id, meta.current_epoch as i64, entry_id], |row| row.get(0),
        )?;
        ensure!(exists, ZoneMediaError::EntryMissing);
        let sql = format!(
            "SELECT {META_COLUMNS_M}, lm.position_member_id,qwo.entry_id, qwo.rank AS sort_order, lm.music_id AS entry_music_id, \
            json_extract(src.sources, '$.audio_source') AS audio_source \
            FROM queue_working_order_entry qwo JOIN list_music lm ON lm.entry_id = qwo.entry_id AND lm.list_id = qwo.queue_id \
            LEFT JOIN zone_queue_entry_sources src ON src.entry_id = lm.entry_id \
            LEFT JOIN music_identity_redirect identity ON identity.previous_id = lm.music_id \
            JOIN music m ON m.id = COALESCE(identity.effective_id, lm.music_id) \
            WHERE qwo.queue_id = ?1 AND qwo.epoch = ?2 AND qwo.entry_id = ?3"
        );
        let (mut entry, member) = tx
            .query_row(&sql, params![queue_id, meta.current_epoch as i64, entry_id], |r| {
                Ok((row_to_queue_track(r)?, r.get("position_member_id")?))
            })
            .optional()?
            .ok_or(ZoneMediaError::SourceUnavailable)?;
        rows::project(&tx, [(&mut entry.music, member)])?;
        tx.commit()?;
        Ok(entry)
    }

    pub fn query_queue_working_order_tracks(
        &self,
        queue_id: &str,
        offset: u32,
        limit: u32,
    ) -> Result<(Vec<PlaylistTrackEntry>, u64)> {
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let meta = Self::get_queue_working_order_meta_in_conn(&conn, queue_id)?;
        Self::query_queue_working_order_tracks_in_conn(&conn, queue_id, offset, limit, meta.as_ref())
    }

    pub(super) fn query_queue_working_order_tracks_in_conn(
        conn: &Connection,
        queue_id: &str,
        offset: u32,
        limit: u32,
        meta: Option<&QueueWorkingOrderMeta>,
    ) -> Result<(Vec<PlaylistTrackEntry>, u64)> {
        let Some(meta) = meta else {
            let snapshot_count = Self::snapshot_entry_count_in_conn(conn, queue_id)?;
            if snapshot_count > 0 {
                warn!(
                    queue_id,
                    offset, limit, snapshot_count, "queue working order query found no meta"
                );
            } else {
                info!(
                    queue_id,
                    offset, limit, snapshot_count, "queue working order query found no meta for empty queue"
                );
            }
            return Ok((Vec::new(), 0));
        };
        let sql = format!(
            "SELECT {META_COLUMNS_M}, lm.position_member_id,qwo.entry_id, qwo.rank AS sort_order, lm.music_id AS entry_music_id, \
            json_extract(src.sources, '$.audio_source') AS audio_source \
             FROM queue_working_order_entry qwo \
             JOIN list_music lm ON lm.entry_id = qwo.entry_id \
             LEFT JOIN zone_queue_entry_sources src ON src.entry_id = lm.entry_id \
            LEFT JOIN music_identity_redirect identity ON identity.previous_id = lm.music_id \
             JOIN music m ON m.id = COALESCE(identity.effective_id, lm.music_id) \
             WHERE qwo.queue_id = ?1 AND qwo.epoch = ?2 \
             ORDER BY qwo.rank ASC LIMIT ?3 OFFSET ?4"
        );
        let mut records = conn
            .prepare_cached(&sql)?
            .query_map(
                params![queue_id, meta.current_epoch as i64, limit as i64, offset as i64],
                |r| Ok((row_to_queue_track(r)?, r.get("position_member_id")?)),
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows::project(conn, records.iter_mut().map(|(entry, id)| (&mut entry.music, *id)))?;
        let items = records.into_iter().map(|(entry, _)| entry).collect::<Vec<_>>();
        let total: i64 = conn.query_row(
            "SELECT COUNT(*) FROM queue_working_order_entry WHERE queue_id = ?1 AND epoch = ?2",
            params![queue_id, meta.current_epoch as i64],
            |row| row.get(0),
        )?;
        if total <= 0 {
            let snapshot_count = Self::snapshot_entry_count_in_conn(&conn, queue_id)?;
            if snapshot_count > 0 {
                warn!(
                    queue_id,
                    current_epoch = meta.current_epoch,
                    authority_revision = meta.authority_revision,
                    baseline_revision = meta.baseline_revision,
                    origin = ?meta.origin,
                    current_base_kind = ?meta.current_base_kind,
                    offset,
                    limit,
                    snapshot_count,
                    item_count = items.len(),
                    "queue working order query returned empty current epoch"
                );
            } else {
                info!(
                    queue_id,
                    current_epoch = meta.current_epoch,
                    authority_revision = meta.authority_revision,
                    baseline_revision = meta.baseline_revision,
                    origin = ?meta.origin,
                    current_base_kind = ?meta.current_base_kind,
                    offset,
                    limit,
                    snapshot_count,
                    item_count = items.len(),
                    "queue working order query returned empty current epoch for empty queue"
                );
            }
        }
        Ok((items, total.max(0) as u64))
    }

    pub fn get_queue_working_order_track_index(
        &self,
        queue_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<Option<u64>> {
        let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let Some(meta) = Self::get_queue_working_order_meta_in_conn(&conn, queue_id)? else {
            return Ok(None);
        };
        Self::queue_track_index_in_conn(&conn, queue_id, entry_id, &meta)
    }

    fn queue_track_index_in_conn(
        conn: &Connection,
        queue_id: &str,
        entry_id: &MusicListEntryId,
        meta: &QueueWorkingOrderMeta,
    ) -> Result<Option<u64>> {
        let index = conn
            .prepare_cached(
                "SELECT ( \
                     SELECT COUNT(*) FROM queue_working_order_entry prior \
                     WHERE prior.queue_id = ?1 AND prior.epoch = ?2 AND prior.rank < target.rank \
                 ) \
                 FROM queue_working_order_entry target \
                 WHERE target.queue_id = ?1 AND target.epoch = ?2 AND target.entry_id = ?3",
            )?
            .query_row(params![queue_id, meta.current_epoch as i64, entry_id], |row| {
                row.get::<_, i64>(0)
            })
            .optional()?
            .map(|value| value.max(0) as u64);
        Ok(index)
    }

    pub fn create_shadow_epoch_from_entries(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        _origin: WorkingOrderOrigin,
        _baseline_revision: u64,
    ) -> Result<u64> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let next_epoch = Self::next_working_order_epoch_in_tx(&tx, queue_id)?;
        Self::insert_working_order_epoch_entries_in_tx(&tx, queue_id, next_epoch, entry_ids)?;
        tx.commit()?;
        info!(
            queue_id,
            epoch = next_epoch,
            entry_count = entry_ids.len(),
            "queue working order shadow epoch created"
        );
        Ok(next_epoch)
    }

    pub fn replace_queue_working_order_with_entries(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        origin: WorkingOrderOrigin,
    ) -> Result<u64> {
        self.replace_queue_working_order_with_entries_and_base_kind(queue_id, entry_ids, origin, None)
    }

    pub fn replace_queue_working_order_with_entries_and_base_kind(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        origin: WorkingOrderOrigin,
        current_base_kind: Option<WorkingBaseKind>,
    ) -> Result<u64> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let baseline_revision: i64 = tx.query_row(
            "SELECT baseline_revision FROM music_list WHERE id = ?1",
            params![queue_id],
            |row| row.get(0),
        )?;
        let next_epoch = Self::next_working_order_epoch_in_tx(&tx, queue_id)?;
        let authority_revision = Self::next_working_order_authority_revision_in_tx(&tx, queue_id)?;
        Self::insert_working_order_epoch_entries_in_tx(&tx, queue_id, next_epoch, entry_ids)?;
        let current_base_kind = current_base_kind
            .or_else(|| {
                Self::get_queue_working_order_meta_in_conn(&tx, queue_id)
                    .ok()
                    .flatten()
                    .map(|meta| meta.current_base_kind)
            })
            .unwrap_or(WorkingBaseKind::DefaultBaseline);
        tx.execute(
                        "INSERT INTO queue_working_order_meta (queue_id, current_epoch, authority_revision, origin, current_base_kind, baseline_revision) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(queue_id) DO UPDATE SET \
               current_epoch = excluded.current_epoch, \
                             authority_revision = excluded.authority_revision, \
                             origin = excluded.origin, \
                             current_base_kind = excluded.current_base_kind, \
                             baseline_revision = excluded.baseline_revision",
            params![
                queue_id,
                next_epoch as i64,
                                authority_revision as i64,
                origin_to_str(&origin),
                base_kind_to_str(&current_base_kind),
                baseline_revision,
            ],
        )?;
        tx.commit()?;
        info!(
            queue_id,
            epoch = next_epoch,
            authority_revision,
            baseline_revision = baseline_revision.max(0) as u64,
            origin = ?origin,
            current_base_kind = ?current_base_kind,
            entry_count = entry_ids.len(),
            "queue working order replaced current epoch"
        );
        Ok(next_epoch)
    }

    pub(super) fn replace_queue_working_order_with_entries_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        origin: WorkingOrderOrigin,
    ) -> Result<u64> {
        Self::replace_queue_working_order_with_entries_and_base_kind_in_tx(tx, queue_id, entry_ids, origin, None)
    }

    pub(super) fn replace_queue_working_order_with_entries_and_base_kind_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
        origin: WorkingOrderOrigin,
        current_base_kind: Option<WorkingBaseKind>,
    ) -> Result<u64> {
        let baseline_revision: i64 = tx.query_row(
            "SELECT baseline_revision FROM music_list WHERE id = ?1",
            params![queue_id],
            |row| row.get(0),
        )?;
        let next_epoch = Self::next_working_order_epoch_in_tx(tx, queue_id)?;
        let authority_revision = Self::next_working_order_authority_revision_in_tx(tx, queue_id)?;
        Self::insert_working_order_epoch_entries_in_tx(tx, queue_id, next_epoch, entry_ids)?;
        let current_base_kind = current_base_kind
            .or_else(|| {
                Self::get_queue_working_order_meta_in_conn(tx, queue_id)
                    .ok()
                    .flatten()
                    .map(|meta| meta.current_base_kind)
            })
            .unwrap_or(WorkingBaseKind::DefaultBaseline);
        tx.execute(
                        "INSERT INTO queue_working_order_meta (queue_id, current_epoch, authority_revision, origin, current_base_kind, baseline_revision) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(queue_id) DO UPDATE SET \
               current_epoch = excluded.current_epoch, \
                             authority_revision = excluded.authority_revision, \
                             origin = excluded.origin, \
                             current_base_kind = excluded.current_base_kind, \
                             baseline_revision = excluded.baseline_revision",
            params![
                queue_id,
                next_epoch as i64,
                                authority_revision as i64,
                origin_to_str(&origin),
                base_kind_to_str(&current_base_kind),
                baseline_revision,
            ],
        )?;
        info!(
            queue_id,
            epoch = next_epoch,
            authority_revision,
            baseline_revision = baseline_revision.max(0) as u64,
            origin = ?origin,
            current_base_kind = ?current_base_kind,
            entry_count = entry_ids.len(),
            "queue working order replaced current epoch in transaction"
        );
        Ok(next_epoch)
    }

    pub fn promote_shadow_epoch(
        &self,
        queue_id: &str,
        epoch: u64,
        expected_baseline_revision: u64,
        expected_base_ready_epoch: u64,
        origin: WorkingOrderOrigin,
    ) -> Result<bool> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let promoted = Self::promote_shadow_epoch_tx(
            &tx,
            queue_id,
            epoch,
            expected_baseline_revision,
            expected_base_ready_epoch,
            origin,
        )?;
        tx.commit()?;
        Ok(promoted)
    }

    pub fn reset_queue_working_order_to_baseline(&self, queue_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::mirror_baseline_to_working_order_in_tx(&tx, queue_id, WorkingOrderOrigin::BaselineMirrored)?;
        tx.commit()?;
        Ok(())
    }

    pub fn move_working_order_entry_between(
        &self,
        queue_id: &str,
        entry_id: &MusicListEntryId,
        predecessor_entry_id: Option<&MusicListEntryId>,
        successor_entry_id: Option<&MusicListEntryId>,
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::move_working_order_entry_between_in_tx(
            &tx,
            queue_id,
            entry_id,
            predecessor_entry_id,
            successor_entry_id,
        )?;
        tx.commit()?;
        Ok(())
    }

    pub(super) fn move_working_order_entry_between_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        entry_id: &MusicListEntryId,
        predecessor_entry_id: Option<&MusicListEntryId>,
        successor_entry_id: Option<&MusicListEntryId>,
    ) -> Result<()> {
        let Some(meta) = Self::get_queue_working_order_meta_in_conn(tx, queue_id)? else {
            anyhow::bail!("queue working order not initialized: {queue_id}");
        };
        let epoch = meta.current_epoch;
        let current_rank = Self::rank_for_entry_in_tx(tx, queue_id, epoch, entry_id)?
            .ok_or_else(|| anyhow::anyhow!("working order entry not found: {entry_id}"))?;

        let predecessor_rank =
            Self::working_order_anchor_rank_in_tx(tx, queue_id, epoch, predecessor_entry_id, entry_id)?;
        let successor_rank = Self::working_order_anchor_rank_in_tx(tx, queue_id, epoch, successor_entry_id, entry_id)?;

        let mut new_rank = Self::rank_between(predecessor_rank, successor_rank);
        if new_rank.is_none() {
            let center_rank = predecessor_rank.or(successor_rank).unwrap_or(current_rank);
            Self::rebalance_working_order_local_window_tx(tx, queue_id, epoch, center_rank, 128)?;
            let predecessor_rank =
                Self::working_order_anchor_rank_in_tx(tx, queue_id, epoch, predecessor_entry_id, entry_id)?;
            let successor_rank =
                Self::working_order_anchor_rank_in_tx(tx, queue_id, epoch, successor_entry_id, entry_id)?;
            new_rank = Self::rank_between(predecessor_rank, successor_rank);
        }

        let Some(new_rank) = new_rank else {
            anyhow::bail!("unable to allocate working order rank for {entry_id}");
        };
        tx.execute(
            "UPDATE queue_working_order_entry SET rank = ?4 WHERE queue_id = ?1 AND epoch = ?2 AND entry_id = ?3",
            params![queue_id, epoch as i64, entry_id, new_rank],
        )?;
        Ok(())
    }

    pub(super) fn promote_shadow_epoch_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        epoch: u64,
        expected_baseline_revision: u64,
        expected_base_ready_epoch: u64,
        origin: WorkingOrderOrigin,
    ) -> Result<bool> {
        let Some(meta) = Self::get_queue_working_order_meta_in_conn(tx, queue_id)? else {
            warn!(
                queue_id,
                promoted_epoch = epoch,
                expected_base_ready_epoch,
                expected_baseline_revision,
                origin = ?origin,
                "queue working order promote skipped because meta is missing"
            );
            return Ok(false);
        };
        if meta.current_epoch != expected_base_ready_epoch || meta.baseline_revision != expected_baseline_revision {
            warn!(
                queue_id,
                promoted_epoch = epoch,
                expected_base_ready_epoch,
                actual_base_ready_epoch = meta.current_epoch,
                expected_baseline_revision,
                actual_baseline_revision = meta.baseline_revision,
                origin = ?origin,
                current_base_kind = ?meta.current_base_kind,
                "queue working order promote skipped due to stale base"
            );
            return Ok(false);
        }
        let entry_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM queue_working_order_entry WHERE queue_id = ?1 AND epoch = ?2",
            params![queue_id, epoch as i64],
            |row| row.get(0),
        )?;
        ensure!(entry_count >= 0, "invalid working order entry count");
        tx.execute(
            "UPDATE queue_working_order_meta \
             SET current_epoch = ?2, authority_revision = authority_revision + 1, origin = ?3, baseline_revision = ?4, current_base_kind = ?5 \
             WHERE queue_id = ?1",
            params![
                queue_id,
                epoch as i64,
                origin_to_str(&origin),
                expected_baseline_revision as i64,
                base_kind_to_str(&meta.current_base_kind),
            ],
        )?;
        if entry_count > 0 {
            info!(
                queue_id,
                promoted_epoch = epoch,
                expected_base_ready_epoch,
                expected_baseline_revision,
                origin = ?origin,
                current_base_kind = ?meta.current_base_kind,
                entry_count = entry_count.max(0) as u64,
                "queue working order promoted shadow epoch"
            );
        } else {
            warn!(
                queue_id,
                promoted_epoch = epoch,
                expected_base_ready_epoch,
                expected_baseline_revision,
                origin = ?origin,
                current_base_kind = ?meta.current_base_kind,
                entry_count = entry_count.max(0) as u64,
                "queue working order promoted empty shadow epoch"
            );
        }
        Ok(true)
    }

    pub(super) fn mirror_baseline_to_working_order_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        origin: WorkingOrderOrigin,
    ) -> Result<()> {
        let baseline_revision: i64 = tx.query_row(
            "SELECT baseline_revision FROM music_list WHERE id = ?1",
            params![queue_id],
            |row| row.get(0),
        )?;
        let entry_ids: Vec<MusicListEntryId> = tx
            .prepare_cached("SELECT entry_id FROM list_music WHERE list_id = ?1 ORDER BY sort_order ASC, entry_id ASC")?
            .query_map(params![queue_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let epoch = Self::next_working_order_epoch_in_tx(tx, queue_id)?;
        let authority_revision = Self::next_working_order_authority_revision_in_tx(tx, queue_id)?;
        Self::insert_working_order_epoch_entries_in_tx(tx, queue_id, epoch, &entry_ids)?;
        tx.execute(
                        "INSERT INTO queue_working_order_meta (queue_id, current_epoch, authority_revision, origin, current_base_kind, baseline_revision) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
             ON CONFLICT(queue_id) DO UPDATE SET \
               current_epoch = excluded.current_epoch, \
                             authority_revision = excluded.authority_revision, \
                             origin = excluded.origin, \
                             current_base_kind = excluded.current_base_kind, \
                             baseline_revision = excluded.baseline_revision",
            params![
                queue_id,
                epoch as i64,
                                authority_revision as i64,
                origin_to_str(&origin),
                base_kind_to_str(&WorkingBaseKind::DefaultBaseline),
                baseline_revision,
            ],
        )?;
        info!(
            queue_id,
            epoch,
            authority_revision,
            baseline_revision = baseline_revision.max(0) as u64,
            origin = ?origin,
            entry_count = entry_ids.len(),
            "queue working order mirrored baseline into current epoch"
        );
        Ok(())
    }

    pub(in crate::db::sqlite_store) fn sync_working_order_after_baseline_change_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<()> {
        let Some(meta) = Self::get_queue_working_order_meta_in_conn(tx, queue_id)? else {
            return Self::mirror_baseline_to_working_order_in_tx(tx, queue_id, WorkingOrderOrigin::BaselineMirrored);
        };
        let baseline_revision: i64 = tx.query_row(
            "SELECT baseline_revision FROM music_list WHERE id = ?1",
            params![queue_id],
            |row| row.get(0),
        )?;
        let baseline_entry_ids: Vec<MusicListEntryId> = tx
            .prepare_cached("SELECT entry_id FROM list_music WHERE list_id = ?1 ORDER BY sort_order ASC, entry_id ASC")?
            .query_map(params![queue_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        let ordered_entry_ids = if meta.origin == WorkingOrderOrigin::BaselineMirrored {
            baseline_entry_ids
        } else {
            let mut ordered_entry_ids: Vec<MusicListEntryId> = tx
                .prepare_cached(
                    "SELECT qwo.entry_id FROM queue_working_order_entry qwo \
                     JOIN list_music lm ON lm.entry_id = qwo.entry_id AND lm.list_id = qwo.queue_id \
                     WHERE qwo.queue_id = ?1 AND qwo.epoch = ?2 \
                     ORDER BY qwo.rank ASC",
                )?
                .query_map(params![queue_id, meta.current_epoch as i64], |row| row.get(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let mut seen: HashSet<MusicListEntryId> = ordered_entry_ids.iter().cloned().collect();
            ordered_entry_ids.extend(
                baseline_entry_ids
                    .into_iter()
                    .filter(|entry_id| seen.insert(entry_id.clone())),
            );
            ordered_entry_ids
        };

        // Membership edits keep the move context. Rebuild ranks inside this transaction
        // so existing unique ranks cannot collide with the compacted order.
        let epoch = meta.current_epoch;
        let authority_revision = Self::next_working_order_authority_revision_in_tx(tx, queue_id)?;
        tx.execute(
            "DELETE FROM queue_working_order_entry WHERE queue_id = ?1 AND epoch = ?2",
            params![queue_id, epoch as i64],
        )?;
        Self::insert_working_order_epoch_entries_in_tx(tx, queue_id, epoch, &ordered_entry_ids)?;
        tx.execute(
            "UPDATE queue_working_order_meta \
             SET authority_revision = ?2, baseline_revision = ?3 WHERE queue_id = ?1",
            params![queue_id, authority_revision as i64, baseline_revision],
        )?;
        Ok(())
    }

    pub(super) fn get_queue_working_order_meta_in_conn(
        conn: &Connection,
        queue_id: &str,
    ) -> Result<Option<QueueWorkingOrderMeta>> {
        conn.prepare_cached("SELECT * FROM queue_working_order_meta WHERE queue_id = ?1")?
            .query_row(params![queue_id], row_to_queue_working_order_meta)
            .optional()
            .map_err(Into::into)
    }

    fn rank_for_entry_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        epoch: u64,
        entry_id: &MusicListEntryId,
    ) -> Result<Option<i64>> {
        tx.prepare_cached(
            "SELECT rank FROM queue_working_order_entry WHERE queue_id = ?1 AND epoch = ?2 AND entry_id = ?3",
        )?
        .query_row(params![queue_id, epoch as i64, entry_id], |row| row.get("rank"))
        .optional()
        .map_err(Into::into)
    }

    fn working_order_anchor_rank_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        epoch: u64,
        anchor_entry_id: Option<&MusicListEntryId>,
        moved_entry_id: &MusicListEntryId,
    ) -> Result<Option<i64>> {
        let Some(anchor_entry_id) = anchor_entry_id.filter(|anchor| anchor.as_str() != moved_entry_id.as_str()) else {
            return Ok(None);
        };
        Self::rank_for_entry_in_tx(tx, queue_id, epoch, anchor_entry_id)?
            .map(Some)
            .ok_or_else(|| anyhow::anyhow!("working order anchor entry not found: {anchor_entry_id}"))
    }

    fn rank_between(predecessor_rank: Option<i64>, successor_rank: Option<i64>) -> Option<i64> {
        match (predecessor_rank, successor_rank) {
            (Some(predecessor), Some(successor)) if successor - predecessor > 1 => {
                Some(predecessor + (successor - predecessor) / 2)
            }
            (Some(predecessor), None) => Some(predecessor + WORKING_ORDER_RANK_GAP),
            (None, Some(successor)) => Some(successor - WORKING_ORDER_RANK_GAP),
            (None, None) => Some(WORKING_ORDER_RANK_GAP),
            _ => None,
        }
    }

    pub(super) fn rebalance_working_order_local_window_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        epoch: u64,
        center_rank: i64,
        max_window_len: usize,
    ) -> Result<usize> {
        let total_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM queue_working_order_entry WHERE queue_id = ?1 AND epoch = ?2",
            params![queue_id, epoch as i64],
            |row| row.get(0),
        )?;
        if total_count <= 0 {
            return Ok(0);
        }

        let mut window_len = max_window_len.clamp(1, total_count as usize);
        loop {
            let mut rows: Vec<(MusicListEntryId, i64)> = tx
                .prepare_cached(
                    "SELECT entry_id, rank FROM queue_working_order_entry \
                     WHERE queue_id = ?1 AND epoch = ?2 \
                     ORDER BY ABS(rank - ?3) ASC, rank ASC LIMIT ?4",
                )?
                .query_map(params![queue_id, epoch as i64, center_rank, window_len as i64], |row| {
                    Ok((row.get("entry_id")?, row.get("rank")?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if rows.is_empty() {
                return Ok(0);
            }
            rows.sort_by_key(|(_, rank)| *rank);

            let first_rank = rows.first().map(|(_, rank)| *rank).unwrap_or(center_rank);
            let last_rank = rows.last().map(|(_, rank)| *rank).unwrap_or(center_rank);
            let lower_bound = tx
                .query_row(
                    "SELECT rank FROM queue_working_order_entry \
                     WHERE queue_id = ?1 AND epoch = ?2 AND rank < ?3 \
                     ORDER BY rank DESC LIMIT 1",
                    params![queue_id, epoch as i64, first_rank],
                    |row| row.get(0),
                )
                .optional()?;
            let upper_bound = tx
                .query_row(
                    "SELECT rank FROM queue_working_order_entry \
                     WHERE queue_id = ?1 AND epoch = ?2 AND rank > ?3 \
                     ORDER BY rank ASC LIMIT 1",
                    params![queue_id, epoch as i64, last_rank],
                    |row| row.get(0),
                )
                .optional()?;

            if let Some(new_ranks) =
                Self::working_order_rebalance_window_ranks(lower_bound, upper_bound, rows.len(), WORKING_ORDER_RANK_GAP)
            {
                for (index, (entry_id, _)) in rows.iter().enumerate() {
                    tx.execute(
                        "UPDATE queue_working_order_entry SET rank = ?4 WHERE queue_id = ?1 AND epoch = ?2 AND entry_id = ?3",
                        params![queue_id, epoch as i64, entry_id, i64::MIN / 2 + index as i64],
                    )?;
                }
                for ((entry_id, _), rank) in rows.iter().zip(new_ranks.into_iter()) {
                    tx.execute(
                        "UPDATE queue_working_order_entry SET rank = ?4 WHERE queue_id = ?1 AND epoch = ?2 AND entry_id = ?3",
                        params![queue_id, epoch as i64, entry_id, rank],
                    )?;
                }
                return Ok(rows.len());
            }

            if window_len >= total_count as usize {
                anyhow::bail!("unable to rebalance working order rank window for {queue_id}");
            }
            window_len = (window_len.saturating_mul(2)).min(total_count as usize);
        }
    }

    fn working_order_rebalance_window_ranks(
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

    fn next_working_order_epoch_in_tx(tx: &rusqlite::Transaction<'_>, queue_id: &str) -> Result<u64> {
        let max_epoch: i64 = tx.query_row(
            "SELECT MAX( \
                 COALESCE((SELECT MAX(epoch) FROM queue_working_order_entry WHERE queue_id = ?1), -1), \
                 COALESCE((SELECT current_epoch FROM queue_working_order_meta WHERE queue_id = ?1), -1) \
             )",
            params![queue_id],
            |row| row.get(0),
        )?;
        Ok((max_epoch + 1).max(0) as u64)
    }

    pub(super) fn next_working_order_authority_revision_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
    ) -> Result<u64> {
        let current_revision: Option<i64> = tx
            .query_row(
                "SELECT authority_revision FROM queue_working_order_meta WHERE queue_id = ?1",
                params![queue_id],
                |row| row.get(0),
            )
            .optional()?;
        Ok(current_revision.unwrap_or(0).max(0) as u64 + 1)
    }

    fn insert_working_order_epoch_entries_in_tx(
        tx: &rusqlite::Transaction<'_>,
        queue_id: &str,
        epoch: u64,
        entry_ids: &[MusicListEntryId],
    ) -> Result<()> {
        for (index, entry_id) in entry_ids.iter().enumerate() {
            let rank = (index as i64 + 1) * WORKING_ORDER_RANK_GAP;
            tx.execute(
                "INSERT INTO queue_working_order_entry (queue_id, epoch, rank, entry_id) VALUES (?1, ?2, ?3, ?4)",
                params![queue_id, epoch as i64, rank, entry_id],
            )?;
        }
        Ok(())
    }

    fn current_epoch_entry_count_in_conn(conn: &Connection, queue_id: &str, epoch: u64) -> Result<u64> {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM queue_working_order_entry WHERE queue_id = ?1 AND epoch = ?2",
            params![queue_id, epoch as i64],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u64)
    }

    fn snapshot_entry_count_in_conn(conn: &Connection, queue_id: &str) -> Result<u64> {
        let count: i64 = conn.query_row(
            "SELECT COUNT(*) FROM list_music WHERE list_id = ?1",
            params![queue_id],
            |row| row.get(0),
        )?;
        Ok(count.max(0) as u64)
    }
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use iroh::SecretKey;
    use lianyin_share::structs::music::MusicId;
    use lianyin_share::structs::music_list::{ListKind, MusicList, SourceType};
    use lianyin_share::structs::playlist_order::{WorkingBaseKind, WorkingOrderOrigin};

    use super::SqliteStore;

    fn tmp_store() -> (TempDir, SqliteStore) {
        let temp_dir = tempfile::tempdir().unwrap();
        let db_path = temp_dir.path().join("lianyin.db");
        let auth_public_key = SecretKey::generate().public();
        let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
        (temp_dir, store)
    }

    fn cleanup_store(store: SqliteStore, temp_dir: TempDir) {
        drop(store);
        temp_dir.close().unwrap();
    }

    fn queue(id: &str) -> MusicList {
        MusicList {
            id: id.to_string(),
            kind: ListKind::Queue,
            name: id.to_string(),
            source_type: SourceType::Explicit,
            is_visible: true,
            ..Default::default()
        }
    }

    fn baseline_revision(store: &SqliteStore, list_id: &str) -> u64 {
        store
            .get_music_list_including_hidden(list_id)
            .unwrap()
            .unwrap()
            .baseline_revision
    }

    fn current_epoch_row_count(store: &SqliteStore, queue_id: &str) -> i64 {
        let meta = store.get_queue_working_order_meta(queue_id).unwrap().unwrap();
        let conn = store.conn.lock().unwrap();
        conn.query_row(
            "SELECT COUNT(*) FROM queue_working_order_entry WHERE queue_id = ?1 AND epoch = ?2",
            rusqlite::params![queue_id, meta.current_epoch as i64],
            |row| row.get(0),
        )
        .unwrap()
    }

    #[test]
    fn queue_track_source_is_projected_in_local_and_shared_paged_reads() {
        use lianyin_share::structs::{
            audio_input::{AudioSourceKind, QueueAudioSource},
            music::{Music, MusicMeta},
            zone_control::ZoneQueueSubmissionEntry,
        };
        let (temp_dir, store) = tmp_store();
        let queue = queue("source-caption");
        let songs = [MusicId::new(), MusicId::new(), MusicId::new(), MusicId::new()];
        {
            let conn = store.conn.lock().unwrap();
            for id in &songs {
                SqliteStore::upsert_music_row(
                    &conn,
                    &Music {
                        meta: MusicMeta {
                            id: id.clone(),
                            ..Default::default()
                        },
                        ..Default::default()
                    },
                )
                .unwrap();
            }
        }
        store.create_music_list_tx(&queue, &songs).unwrap();
        let rows = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let owner = SecretKey::from_bytes(&[9; 32]).public();
        let sources = [
            QueueAudioSource::Saved {
                owner,
                id: uuid::Uuid::nil(),
                kind: AudioSourceKind::Network,
            },
            QueueAudioSource::Link {
                url: "https://example.invalid/radio".into(),
            },
            QueueAudioSource::Saved {
                owner,
                id: uuid::Uuid::nil(),
                kind: AudioSourceKind::File,
            },
        ];
        {
            let conn = store.conn.lock().unwrap();
            for (index, source) in sources.into_iter().enumerate() {
                let binding = ZoneQueueSubmissionEntry {
                    local_member_id: None,
                    origin: None,
                    file: None,
                    music_id: songs[index].clone(),
                    direct_candidates: vec![],
                    original_sources: vec![],
                    audio_source: Some(source),
                }
                .source_binding(&owner.to_string());
                conn.execute(
                    "INSERT INTO zone_queue_entry_sources (entry_id, sources) VALUES (?1, ?2)",
                    rusqlite::params![rows[index].0, serde_json::to_string(&binding).unwrap()],
                )
                .unwrap();
            }
        }
        let shared = store.query_zone_queue_window(&queue.id, 0, 1, None).unwrap();
        assert_eq!(shared.items[0].live_source.as_ref().unwrap().owner, Some(owner));
        let local = store.query_queue_tracks_snapshot(&queue.id, 1, 3).unwrap();
        assert_eq!(local.items.len(), 3);
        assert!(local.items[1..].iter().all(|entry| entry.live_source.is_none()));
        assert_eq!(local.items[0].live_source.as_ref().unwrap().owner, None);
        let mut json = serde_json::to_value(&local.items[0]).unwrap();
        assert!(!json.to_string().contains("example.invalid"));
        json.as_object_mut().unwrap().remove("live_source");
        assert!(
            serde_json::from_value::<super::PlaylistTrackEntry>(json)
                .unwrap()
                .live_source
                .is_none()
        );
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn queue_working_order_meta_and_entries_roundtrip() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-roundtrip");
        let music_ids = vec![MusicId::new(), MusicId::new()];

        store.create_music_list_tx(&queue, &music_ids).unwrap();

        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        let window = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        assert_eq!(meta.queue_id, queue.id);
        assert_eq!(meta.current_epoch, 0);
        assert_eq!(meta.origin, WorkingOrderOrigin::BaselineMirrored);
        assert_eq!(meta.current_base_kind, WorkingBaseKind::DefaultBaseline);
        assert_eq!(window.len(), 2);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn queue_working_order_entries_are_unique_per_epoch_and_entry() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-unique");
        store.create_music_list_tx(&queue, &[MusicId::new()]).unwrap();
        let window = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let entry_id = window[0].0.clone();
        let conn = store.conn.lock().unwrap();
        let duplicate = conn.execute(
            "INSERT INTO queue_working_order_entry (queue_id, epoch, rank, entry_id) VALUES (?1, 0, 2000, ?2)",
            rusqlite::params![queue.id, entry_id],
        );
        assert!(duplicate.is_err());
        drop(conn);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn default_queue_creation_initializes_baseline_mirrored_working_order() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-default-init");
        store
            .create_music_list_tx(&queue, &[MusicId::new(), MusicId::new(), MusicId::new()])
            .unwrap();

        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        assert_eq!(meta.origin, WorkingOrderOrigin::BaselineMirrored);
        assert_eq!(meta.current_base_kind, WorkingBaseKind::DefaultBaseline);
        assert_eq!(meta.baseline_revision, baseline_revision(&store, &queue.id));
        assert_eq!(current_epoch_row_count(&store, &queue.id), 3);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn default_sort_reset_mirrors_baseline_without_reusing_custom_epoch() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-default-reset");
        store
            .create_music_list_tx(&queue, &[MusicId::new(), MusicId::new(), MusicId::new()])
            .unwrap();
        let initial = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let reversed = initial
            .iter()
            .rev()
            .map(|(entry_id, _)| entry_id.clone())
            .collect::<Vec<_>>();
        store
            .replace_queue_working_order_with_entries(&queue.id, &reversed, WorkingOrderOrigin::Custom)
            .unwrap();

        store.reset_queue_working_order_to_baseline(&queue.id).unwrap();

        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        let reset = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        assert_eq!(meta.origin, WorkingOrderOrigin::BaselineMirrored);
        assert_eq!(meta.current_base_kind, WorkingBaseKind::DefaultBaseline);
        assert_ne!(meta.current_epoch, 1);
        assert_eq!(reset, initial);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn drag_uses_local_rank_update_without_full_working_order_rebuild() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-local-drag");
        store
            .create_music_list_tx(
                &queue,
                &[MusicId::new(), MusicId::new(), MusicId::new(), MusicId::new()],
            )
            .unwrap();
        let initial_meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        let initial = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let moved = initial[3].0.clone();
        let predecessor = initial[0].0.clone();
        let successor = initial[1].0.clone();

        store
            .move_working_order_entry_between(&queue.id, &moved, Some(&predecessor), Some(&successor))
            .unwrap();

        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        let reordered = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        assert_eq!(meta.current_epoch, initial_meta.current_epoch);
        assert_eq!(current_epoch_row_count(&store, &queue.id), 4);
        assert_eq!(reordered[0].0, predecessor);
        assert_eq!(reordered[1].0, moved);
        assert_eq!(reordered[2].0, successor);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn working_order_rebalance_expands_when_bounded_window_is_dense() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-dense-window");
        let music_ids = (0..180).map(|_| MusicId::new()).collect::<Vec<_>>();
        store.create_music_list_tx(&queue, &music_ids).unwrap();
        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        let entries = store.read_queue_working_order_window(&queue.id, 0, 1000).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            for (index, (entry_id, _)) in entries.iter().enumerate() {
                conn.execute(
                    "UPDATE queue_working_order_entry SET rank = ?4 WHERE queue_id = ?1 AND epoch = ?2 AND entry_id = ?3",
                    rusqlite::params![&queue.id, meta.current_epoch as i64, entry_id, index as i64 + 1],
                )
                .unwrap();
            }
        }
        let moved = entries[179].0.clone();
        let predecessor = entries[80].0.clone();

        store
            .move_working_order_entry_between(&queue.id, &moved, Some(&predecessor), Some(&entries[81].0))
            .unwrap();

        let reordered = store.read_queue_working_order_window(&queue.id, 0, 1000).unwrap();
        let anchor_index = reordered
            .iter()
            .position(|(entry_id, _)| entry_id == &predecessor)
            .unwrap();
        assert_eq!(
            reordered.get(anchor_index + 1).map(|(entry_id, _)| entry_id),
            Some(&moved)
        );
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn custom_drag_does_not_advance_baseline_revision() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-custom-drag");
        store
            .create_music_list_tx(
                &queue,
                &[MusicId::new(), MusicId::new(), MusicId::new(), MusicId::new()],
            )
            .unwrap();
        let initial_revision = baseline_revision(&store, &queue.id);
        let initial = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let reversed = initial
            .iter()
            .rev()
            .map(|(entry_id, _)| entry_id.clone())
            .collect::<Vec<_>>();
        store
            .replace_queue_working_order_with_entries(&queue.id, &reversed, WorkingOrderOrigin::Custom)
            .unwrap();
        let before = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let moved = before[3].0.clone();
        let successor = before[0].0.clone();

        store
            .move_working_order_entry_between(&queue.id, &moved, None, Some(&successor))
            .unwrap();

        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        assert_eq!(meta.origin, WorkingOrderOrigin::Custom);
        assert_eq!(baseline_revision(&store, &queue.id), initial_revision);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn explicit_base_kind_roundtrips_through_working_order_meta() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-base-kind");
        store
            .create_music_list_tx(&queue, &[MusicId::new(), MusicId::new(), MusicId::new()])
            .unwrap();
        let initial = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let reversed = initial
            .iter()
            .rev()
            .map(|(entry_id, _)| entry_id.clone())
            .collect::<Vec<_>>();

        store
            .replace_queue_working_order_with_entries_and_base_kind(
                &queue.id,
                &reversed,
                WorkingOrderOrigin::Custom,
                Some(WorkingBaseKind::SortedBaseline),
            )
            .unwrap();

        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        assert_eq!(meta.origin, WorkingOrderOrigin::Custom);
        assert_eq!(meta.current_base_kind, WorkingBaseKind::SortedBaseline);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn zone_shared_queue_membership_edits_keep_move_context() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-shared-membership");
        store
            .create_music_list_tx(&queue, &[MusicId::new(), MusicId::new(), MusicId::new()])
            .unwrap();
        let read_entries = || {
            store
                .read_queue_working_order_window(&queue.id, 0, 10)
                .unwrap()
                .into_iter()
                .map(|(entry_id, _)| entry_id)
                .collect::<Vec<_>>()
        };
        let mut expected = read_entries();

        // A remote membership edit must leave a captured move context usable in either order.
        for origin in [WorkingOrderOrigin::BaselineMirrored, WorkingOrderOrigin::Custom] {
            if origin == WorkingOrderOrigin::Custom {
                let before_reorder = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
                expected.reverse();
                store
                    .replace_queue_working_order_with_entries(&queue.id, &expected, origin.clone())
                    .unwrap();
                let reordered = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
                assert_ne!(reordered.current_epoch, before_reorder.current_epoch);
                assert!(reordered.authority_revision > before_reorder.authority_revision);
                assert_eq!(read_entries(), expected);
            }
            let captured = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();

            store.list_music_append(&queue.id, &[MusicId::new()]).unwrap();

            let appended = read_entries();
            assert_eq!(appended.len(), expected.len() + 1);
            assert_eq!(&appended[..expected.len()], expected.as_slice());
            let new_entry = appended.last().unwrap().clone();
            assert!(!expected.contains(&new_entry));
            expected.push(new_entry);
            let after_append = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
            assert_eq!(after_append.current_epoch, captured.current_epoch, "{origin:?} append");
            assert_eq!(after_append.origin, captured.origin);
            assert_eq!(after_append.current_base_kind, captured.current_base_kind);
            assert!(after_append.authority_revision > captured.authority_revision);
            assert!(after_append.baseline_revision > captured.baseline_revision);
            assert_eq!(after_append.baseline_revision, baseline_revision(&store, &queue.id));

            let removed = expected.remove(1);
            assert!(store.remove_list_entry_from_playlist(&queue.id, &removed).unwrap());

            assert_eq!(read_entries(), expected);
            let after_remove = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
            assert_eq!(after_remove.current_epoch, captured.current_epoch, "{origin:?} remove");
            assert_eq!(after_remove.origin, captured.origin);
            assert_eq!(after_remove.current_base_kind, captured.current_base_kind);
            assert!(after_remove.authority_revision > after_append.authority_revision);
            assert!(after_remove.baseline_revision > after_append.baseline_revision);
            assert_eq!(after_remove.baseline_revision, baseline_revision(&store, &queue.id));
        }

        // Replacing the entire queue still invalidates the old move context and entry identities.
        let before_replace = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        store
            .list_music_replace_all(&queue.id, &[MusicId::new(), MusicId::new()])
            .unwrap();
        let replacement = read_entries();
        let after_replace = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        assert_eq!(replacement.len(), 2);
        assert!(replacement.iter().all(|entry| !expected.contains(entry)));
        assert_ne!(after_replace.current_epoch, before_replace.current_epoch);
        assert!(after_replace.authority_revision > before_replace.authority_revision);
        assert_eq!(after_replace.origin, WorkingOrderOrigin::BaselineMirrored);

        // Deleting all entries must not erase the epoch used to reject an older move context.
        store.list_music_remove(&replacement).unwrap();
        assert!(read_entries().is_empty());
        let emptied = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        assert_eq!(emptied.current_epoch, after_replace.current_epoch);
        assert!(emptied.authority_revision > after_replace.authority_revision);

        store.list_music_replace_all(&queue.id, &[MusicId::new()]).unwrap();
        let refilled = read_entries();
        let after_refill = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        assert_eq!(refilled.len(), 1);
        assert!(!replacement.contains(&refilled[0]));
        assert!(!expected.contains(&refilled[0]));
        assert!(after_refill.current_epoch > emptied.current_epoch);
        assert!(after_refill.authority_revision > emptied.authority_revision);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn custom_append_preserves_working_order_and_adds_new_entries_at_tail() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-custom-append");
        let music_ids = vec![MusicId::new(), MusicId::new(), MusicId::new()];
        store.create_music_list_tx(&queue, &music_ids).unwrap();
        let initial = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let reversed = initial
            .iter()
            .rev()
            .map(|(entry_id, _)| entry_id.clone())
            .collect::<Vec<_>>();
        store
            .replace_queue_working_order_with_entries(&queue.id, &reversed, WorkingOrderOrigin::Custom)
            .unwrap();

        store.list_music_append(&queue.id, &[MusicId::new()]).unwrap();

        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        let updated = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        assert_eq!(meta.origin, WorkingOrderOrigin::Custom);
        assert_eq!(updated.len(), 4);
        assert_eq!(updated[0].0, reversed[0]);
        assert_eq!(updated[1].0, reversed[1]);
        assert_eq!(updated[2].0, reversed[2]);
        cleanup_store(store, temp_dir);
    }

    #[test]
    fn custom_remove_preserves_remaining_working_order() {
        let (temp_dir, store) = tmp_store();
        let queue = queue("qwo-custom-remove");
        store
            .create_music_list_tx(&queue, &[MusicId::new(), MusicId::new(), MusicId::new()])
            .unwrap();
        let initial = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        let reversed = initial
            .iter()
            .rev()
            .map(|(entry_id, _)| entry_id.clone())
            .collect::<Vec<_>>();
        store
            .replace_queue_working_order_with_entries(&queue.id, &reversed, WorkingOrderOrigin::Custom)
            .unwrap();

        store.remove_list_entry_from_playlist(&queue.id, &reversed[1]).unwrap();

        let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
        let updated = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
        assert_eq!(meta.origin, WorkingOrderOrigin::Custom);
        assert_eq!(
            updated.iter().map(|(entry_id, _)| entry_id).collect::<Vec<_>>(),
            vec![&reversed[0], &reversed[2]]
        );
        cleanup_store(store, temp_dir);
    }
}
