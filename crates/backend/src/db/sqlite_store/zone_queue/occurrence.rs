//! One mapping from a submitted sequence to persistent Queue occurrences.
//! The owner can update source offers without resetting playback or edits.
use super::*;

/// Durable selection and refreshable read offers share one persisted row.
/// Keep the binding intact until the caller actually needs to resubmit it.
pub(super) struct QueueOccurrence {
    id: MusicListEntryId,
    music: MusicId,
    member: Option<i64>,
    sources: Option<ZoneQueueEntrySources>,
}

impl QueueOccurrence {
    pub(super) fn read(row: &rusqlite::Row<'_>) -> Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            music: row.get(1)?,
            sources: row
                .get_ref(2)?
                .as_str_or_null()?
                .map(serde_json::from_str)
                .transpose()?,
            member: row.get(3)?,
        })
    }
    pub(super) fn submission(self) -> (MusicListEntryId, ZoneQueueSubmissionEntry) {
        let mut entry = ZoneQueueSubmissionEntry::track(self.music, self.member);
        if let Some(sources) = self.sources {
            entry
                .original_sources
                .extend(
                    sources
                        .direct_candidates
                        .into_iter()
                        .map(|candidate| ZoneQueueSourceReference {
                            source: sources.submitter.clone(),
                            resource: candidate.resource,
                        }),
                );
            entry.original_sources.extend(sources.original_sources);
            entry.audio_source = sources.audio_source;
            entry.file = sources.file;
        }
        (self.id, entry)
    }
}

impl SqliteStore {
    pub(crate) fn read_list_submission_entries(
        &self,
        list_id: &str,
    ) -> Result<Vec<(MusicListEntryId, ZoneQueueSubmissionEntry)>> {
        let conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        Self::occurrences(&conn, list_id, self.list_view(list_id), |entry| entry.submission())
    }

    fn occurrences<T>(
        conn: &Connection,
        list_id: &str,
        view: &'static str,
        map: impl Fn(QueueOccurrence) -> T,
    ) -> Result<Vec<T>> {
        let mut statement = conn.prepare_cached(&format!(
            "SELECT lm.entry_id,lm.music_id,s.sources,lm.position_member_id FROM {} lm
             LEFT JOIN zone_queue_entry_sources s ON s.entry_id=lm.entry_id
             WHERE lm.list_id=?1 ORDER BY lm.sort_order,lm.entry_id",
            view
        ))?;
        statement
            .query_and_then([list_id], |row| QueueOccurrence::read(row).map(&map))?
            .collect()
    }

    /// Route changes neither invalidate user edits nor keep obsolete offers
    /// alive. Refresh only the matched rows whose binding actually changed.
    pub(in crate::db::sqlite_store) fn reuse_queue_in_tx<'a>(
        tx: &Transaction<'_>,
        queue_id: &str,
        caller: &str,
        music_ids: impl Iterator<Item = &'a MusicId>,
        entries: &[ZoneQueueSubmissionEntry],
        policy: lianyin_share::structs::zone_control::SourceQueueReusePolicy,
    ) -> Result<Option<Vec<MusicListEntryId>>> {
        let snapshot = Self::occurrences(tx, queue_id, "list_music", std::convert::identity)?;
        let existing = snapshot
            .iter()
            .map(|row| {
                let binding = row.sources.as_ref();
                (
                    &row.music,
                    row.member,
                    binding.and_then(|s| s.file.as_ref()),
                    binding.and_then(|s| s.audio_source.as_ref()),
                )
            })
            .collect::<Vec<_>>();
        let incoming = music_ids
            .zip(entries)
            .map(|(id, e)| (id, e.local_member_id, e.file.as_ref(), e.audio_source.as_ref()))
            .collect::<Vec<_>>();
        let Some(indices) = policy.matched_indices(&existing, &incoming) else {
            return Ok(None);
        };
        let mut ids = Vec::with_capacity(entries.len());
        for (index, entry) in indices.into_iter().zip(entries) {
            let row = &snapshot[index];
            let unchanged = row.sources.as_ref().is_some_and(|old| {
                old.submitter.endpoint_id == caller
                    && old.submitter.remote_id == entry.music_id
                    && old.direct_candidates == entry.direct_candidates
                    && old.original_sources == entry.original_sources
            });
            if !unchanged {
                tx.prepare_cached(
                    "INSERT INTO zone_queue_entry_sources(entry_id,sources) VALUES (?1,?2)
                    ON CONFLICT(entry_id) DO UPDATE SET sources=excluded.sources",
                )?
                .execute(params![row.id, serde_json::to_string(&entry.source_binding(caller))?])?;
            }
            ids.push(row.id.clone());
        }
        Ok(Some(ids))
    }
}
