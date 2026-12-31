//! Queue edits, terminal receipts and deduplication highwater share one transaction.
//! The Zone Actor admits the runtime session; AppDb holds the membership/ownership lock.

use super::SqliteStore;
use crate::db::{QueueEditSubmission, QueueMoveWriteAuthority, RemoveQueueEntryOutcome};
use crate::db::{
    RemoteMusicLocalizationInput, RemoteMusicLocalizationResult, ZoneQueueSourceMusic, merge_music_resource_candidates,
};
use anyhow::{Context, Result, anyhow};
use lianyin_share::structs::{
    catalog_metadata::CatalogMetadata,
    invoke::QueueInsertPosition,
    music::{Music, MusicId, MusicListEntryId, MusicMeta, MusicPrivate, ScrapeStatus},
    music_list::SortField,
    sharing::{MusicOrigin, RemoteSource},
};
use lianyin_share::{
    EndpointId,
    structs::{
        player_state::PlaybackOrderMode,
        playlist_order::{PlaylistMoveAuthorityGuard, PlaylistMoveTarget, WorkingBaseKind, WorkingOrderAuthorityState},
        zone_control::{
            ZoneAccessError, ZoneEditError, ZoneEditOperationId, ZoneQueueEdit, ZoneQueueEditCommit,
            ZoneQueueEditReceipt, ZoneQueueEditRequest, ZoneQueueEntrySources, ZoneQueueReadVersion, ZoneQueueRef,
            ZoneQueueSourceReference, ZoneQueueSubmission, ZoneQueueSubmissionEntry,
        },
    },
    user_text::normalize_required_name,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::{HashMap, HashSet};

mod copy;
mod order;

mod occurrence;
use occurrence::QueueOccurrence;

impl SqliteStore {
    /// Read one submission batch, including its resource facts, in one snapshot.
    pub(in crate::db) fn read_zone_queue_source_music(&self, ids: &[MusicId]) -> Result<Vec<ZoneQueueSourceMusic>> {
        let conn = self.query_connection("read_zone_queue_source_music")?;
        let snapshot = conn.unchecked_transaction()?;
        let mut metas = self.get_music_metadata_updates_in_conn(&snapshot, ids)?;
        if metas.len() != ids.len() {
            // Retained occurrences can outlive catalog data. Preserve one metadata slot for each requested ID.
            metas = ids
                .iter()
                .map(|id| {
                    Ok(self
                        .get_music_metadata_updates_in_conn(&snapshot, std::slice::from_ref(id))?
                        .into_iter()
                        .next()
                        .unwrap_or_else(|| MusicMeta {
                            id: id.clone(),
                            ..Default::default()
                        }))
                })
                .collect::<Result<Vec<_>>>()?;
        }
        let lists = Self::query_direct_public_shared_musiclist_members(&snapshot, ids)?;
        let projection = super::catalog::positions::Projection::read(
            &snapshot,
            &self.auth_public_key.to_string(),
            ids,
            None,
            &lists,
        )?;
        ids.iter()
            .zip(metas)
            .map(|(id, mut meta)| {
                let candidates = merge_music_resource_candidates(
                    Self::resolve_music_resources_in_conn(&snapshot, id)?,
                    Self::external_candidates_in_conn(&snapshot, id)?,
                );
                // Byte identity belongs to the requested ID, including when the displayed metadata comes from an alias.
                meta.content_key = Self::music_resource_content_key_in_conn(&snapshot, id)?;
                projection.apply(id, &mut meta);
                Ok(ZoneQueueSourceMusic {
                    requested_music_id: id.clone(),
                    origins: projection.origins(id),
                    meta,
                    candidates,
                })
            })
            .collect()
    }

    /// Read local list occurrences and their retained references in one snapshot.
    /// Used when a saved Collection becomes a new playback submission.
    pub(crate) fn localize_queue_submission_summaries(
        &self,
        endpoint_id: &str,
        inputs: &[RemoteMusicLocalizationInput],
        entries: &mut [ZoneQueueSubmissionEntry],
    ) -> Result<RemoteMusicLocalizationResult> {
        self.with_localized_remote_musics(
            endpoint_id,
            inputs,
            |_| Ok(()),
            |tx, localized| {
                anyhow::ensure!(localized.stale_requested_ids.is_empty(), ZoneAccessError::StaleRevision);
                anyhow::ensure!(
                    self.bind_submission_origins(tx, inputs, localized, entries)?,
                    ZoneAccessError::StaleRevision
                );
                Ok(())
            },
        )
        .map(|(localized, ())| localized)
    }

    /// The same adoption applies to a remote edit and to a Queue copied
    /// through a third device. Only bind a member admitted for this exact slot.
    fn bind_submission_origins(
        &self,
        tx: &Transaction<'_>,
        inputs: &[RemoteMusicLocalizationInput],
        adopted: &RemoteMusicLocalizationResult,
        entries: &mut [ZoneQueueSubmissionEntry],
    ) -> Result<bool> {
        if !entries.iter().any(|e| e.origin.is_some()) {
            return Ok(true);
        }
        let issuer = self.auth_public_key.to_string();
        let mut stmt = tx.prepare_cached(
            "SELECT json_extract(v.value,'$[0]'),p.issuer,p.original_id,p.id,p.revision FROM json_each(?1) v
             JOIN catalog_position_member p ON p.id=json_extract(v.value,'$[1]')",
        )?;
        let mut rows = stmt.query([serde_json::to_string(&adopted.admitted)?])?;
        let mut by_origin = HashMap::new();
        while let Some(r) = rows.next()? {
            let slot = usize::try_from(r.get::<_, i64>(0)?)?;
            let author: String = r.get(1)?;
            let original: MusicId = r.get(2)?;
            let member: i64 = r.get(3)?;
            by_origin.insert(
                (
                    &inputs[slot].requested_music_id,
                    if author.is_empty() { issuer.clone() } else { author },
                    original,
                    u64::try_from(r.get::<_, i64>(4)?)?,
                ),
                member,
            );
        }
        for entry in entries {
            if let Some(o) = entry.origin.take() {
                let Some(member) = by_origin.get(&(&entry.music_id, o.issuer, o.entry, o.revision)) else {
                    return Ok(false);
                };
                entry.local_member_id = Some(*member);
            }
        }
        Ok(true)
    }

    pub(crate) fn read_queue_submission_entries(
        &self,
        request: &lianyin_share::structs::zone_control::ZoneQueueContentRequest,
    ) -> Result<crate::db::QueueContentSnapshot> {
        use lianyin_share::structs::zone_control::{ZoneMediaError, ZoneQueueContentRead};
        if let ZoneQueueContentRead::Entries { entry_ids } = &request.read {
            anyhow::ensure!(
                !entry_ids.is_empty() && entry_ids.len() <= 256,
                ZoneAccessError::InvalidRequest
            );
        }
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        anyhow::ensure!(
            queue_owned_by_target(&tx, &request.queue)?,
            ZoneAccessError::InvalidRequest
        );
        let queue_id = &request.queue.queue_id;
        if matches!(&request.read, ZoneQueueContentRead::Entries { .. }) {
            Self::ensure_queue_working_order_initialized_in_tx(&tx, queue_id)?;
        }
        let version = ZoneQueueReadVersion {
            baseline_revision: Self::current_baseline_revision_in_tx(&tx, queue_id)?,
            working_order: Self::get_queue_working_order_meta_in_conn(&tx, queue_id)?,
        };
        anyhow::ensure!(
            request
                .expected_version
                .as_ref()
                .is_none_or(|expected| expected == &version),
            ZoneAccessError::StaleRevision
        );
        let copy_state = match &request.read {
            ZoneQueueContentRead::Entries { .. } => None,
            ZoneQueueContentRead::CopySnapshot => Some(Self::read_queue_copy_state_in_tx(&tx, queue_id)?),
        };
        let entry_ids = match &request.read {
            ZoneQueueContentRead::Entries { entry_ids } => entry_ids.clone(),
            ZoneQueueContentRead::CopySnapshot => copy_state
                .as_ref()
                .ok_or(ZoneAccessError::InvalidRequest)?
                .entry_ids
                .clone(),
        };
        let epoch = version
            .working_order
            .as_ref()
            .ok_or(ZoneMediaError::EntryMissing)?
            .current_epoch;
        let mut entries = HashMap::new();
        {
            let mut stmt = tx.prepare_cached(
                "SELECT lm.entry_id, lm.music_id, s.sources,lm.position_member_id FROM list_music lm \
                 JOIN queue_working_order_entry qwo ON qwo.queue_id = lm.list_id AND qwo.entry_id = lm.entry_id \
                 LEFT JOIN zone_queue_entry_sources s ON s.entry_id = lm.entry_id \
                 WHERE lm.list_id = ?1 AND qwo.epoch = ?2 AND lm.entry_id IN (SELECT value FROM json_each(?3))",
            )?;
            let rows = stmt.query_and_then(
                params![queue_id, epoch as i64, serde_json::to_string(&entry_ids)?],
                QueueOccurrence::read,
            )?;
            for row in rows {
                let (id, entry) = row?.submission();
                entries.insert(id, entry);
            }
        }
        let ordered = entry_ids
            .iter()
            .map(|id| {
                entries
                    .get(id)
                    .cloned()
                    .ok_or_else(|| anyhow!(ZoneMediaError::EntryMissing))
            })
            .collect::<Result<Vec<_>>>()?;
        tx.commit()?;
        Ok(crate::db::QueueContentSnapshot {
            version,
            entry_ids,
            entries: ordered,
            copy_state,
        })
    }

    pub(crate) fn get_queue_entry_sources(
        &self,
        queue_id: &str,
        entry_ids: &[MusicListEntryId],
    ) -> Result<HashMap<MusicListEntryId, ZoneQueueEntrySources>> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        let mut result = HashMap::new();
        for batch in entry_ids.chunks(900) {
            let placeholders = std::iter::repeat_n("?", batch.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT s.entry_id, s.sources FROM zone_queue_entry_sources s JOIN list_music lm ON lm.entry_id = s.entry_id WHERE lm.list_id = ? AND s.entry_id IN ({placeholders})"
            );
            let mut values = vec![rusqlite::types::Value::Text(queue_id.to_owned())];
            values.extend(batch.iter().map(|id| rusqlite::types::Value::Text(id.to_string())));
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| {
                Ok((row.get::<_, MusicListEntryId>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (entry_id, sources) = row?;
                result.insert(entry_id, serde_json::from_str(&sources)?);
            }
        }
        Ok(result)
    }

    pub(crate) fn commit_zone_queue_edit(
        &self,
        caller: EndpointId,
        request: &ZoneQueueEditRequest,
        admission_error: Option<ZoneEditError>,
    ) -> Result<QueueEditSubmission> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let caller = caller.to_string();
        let session = serde_json::to_string(&request.operation_id.session)?;
        let queue_id = &request.queue.queue_id;
        let receipt = |result| ZoneQueueEditReceipt {
            queue: request.queue.clone(),
            operation_id: request.operation_id,
            result,
        };
        if let Some((payload, stored)) =
            retained_receipt(&tx, &request.queue, &caller, &session, request.operation_id.sequence)?
        {
            let same_payload = payload == request.edit && stored.queue == request.queue;
            return Ok(QueueEditSubmission {
                receipt: if same_payload {
                    stored
                } else {
                    receipt(Err(ZoneEditError::OperationConflict))
                },
                newly_processed: false,
                localization: None,
            });
        }
        // Retained same-target results outlive Queue membership. Only new
        // execution needs current ownership, checked in this transaction.
        if !queue_owned_by_target(&tx, &request.queue)? {
            return Ok(QueueEditSubmission {
                receipt: receipt(Err(ZoneAccessError::InvalidRequest.into())),
                newly_processed: false,
                localization: None,
            });
        }
        if processed_highwater(&tx, queue_id, &caller, &session)?
            .is_some_and(|upper| request.operation_id.sequence <= upper)
        {
            return Ok(QueueEditSubmission {
                receipt: receipt(Err(ZoneEditError::OutcomeUnavailable)),
                newly_processed: false,
                localization: None,
            });
        }
        let queue = tx
            .query_row(
                "SELECT name, kind, is_visible, CASE WHEN source_type='explicit' THEN source_filter END \
                 FROM music_list WHERE id = ?1",
                [queue_id],
                |row| {
                    let source: Option<serde_json::Value> = row.get(3)?;
                    let detach = source
                        .as_ref()
                        .is_some_and(|filter| crate::db::queue_source::detach_on_edit(filter, &request.edit));
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, bool>(2)?,
                        detach,
                    ))
                },
            )
            .optional()?;
        let Some((current_name, kind, visible, detach)) = queue else {
            // A deleted Queue has no cursor/receipt lifetime; its FK has already
            // removed retained results. Workspace deletion recovery belongs to its owner.
            return Ok(QueueEditSubmission {
                receipt: receipt(Err(
                    admission_error.unwrap_or_else(|| ZoneAccessError::InvalidRequest.into())
                )),
                newly_processed: false,
                localization: None,
            });
        };
        let mut localization = None;
        let result = if let Some(error) = admission_error {
            Err(error)
        } else if kind != "queue" || !visible {
            Err(ZoneAccessError::InvalidRequest.into())
        } else {
            self.apply_zone_queue_edit_in_tx(&tx, &caller, request, &current_name, &mut localization)?
        };
        if detach && result.as_ref().is_ok_and(|commit| commit.changed) {
            tx.execute("UPDATE music_list SET source_filter=NULL WHERE id=?1", [queue_id])?;
        }
        let receipt = receipt(result);
        if receipt.result.as_ref().is_ok_and(|commit| commit.version.is_none()) {
            // Queue FK cascades already removed its receipts/cursor. The
            // terminal result belongs to the surviving workspace receipt pool.
            tx.execute(
                "INSERT INTO zone_workspace_receipt (zone_id, queue_id, caller, session, sequence, payload, receipt) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    request.queue.target.zone_id,
                    queue_id,
                    caller,
                    session,
                    request.operation_id.sequence.to_string(),
                    serde_json::to_string(&request.edit)?,
                    serde_json::to_string(&receipt)?
                ],
            )?;
            Self::prune_zone_workspace_receipts_in_tx(&tx, &request.queue.target.zone_id)?;
            tx.commit()?;
            return Ok(QueueEditSubmission {
                receipt,
                newly_processed: true,
                localization,
            });
        }
        // New valid sessions may retire old cursors, never another caller's
        // still-valid session. Complete receipts remain until bounded eviction.
        tx.execute(
            "DELETE FROM zone_queue_edit_cursor WHERE queue_id = ?1 \
             AND (host_epoch <> ?2 OR (caller = ?3 AND session <> ?4))",
            params![
                queue_id,
                request.operation_id.session.host_runtime_epoch.to_string(),
                caller,
                session
            ],
        )?;
        tx.execute(
            "INSERT INTO zone_queue_edit_cursor (queue_id, caller, session, host_epoch, highwater) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(queue_id, caller, session) DO UPDATE SET highwater = excluded.highwater",
            params![
                queue_id,
                caller,
                session,
                request.operation_id.session.host_runtime_epoch.to_string(),
                request.operation_id.sequence.to_string()
            ],
        )?;
        tx.execute(
            "INSERT INTO zone_queue_edit_receipt (queue_id, caller, session, sequence, payload, receipt) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                queue_id,
                caller,
                session,
                request.operation_id.sequence.to_string(),
                serde_json::to_string(&request.edit)?,
                serde_json::to_string(&receipt)?
            ],
        )?;
        tx.execute(
            "DELETE FROM zone_queue_edit_receipt WHERE queue_id = ?1 AND receipt_order NOT IN \
             (SELECT receipt_order FROM zone_queue_edit_receipt WHERE queue_id = ?1 ORDER BY receipt_order DESC LIMIT 256)",
            [queue_id],
        )?;
        tx.commit()?;
        Ok(QueueEditSubmission {
            receipt,
            newly_processed: true,
            localization,
        })
    }

    pub(crate) fn queue_edit_result(
        &self,
        caller: EndpointId,
        queue: &ZoneQueueRef,
        operation: ZoneEditOperationId,
    ) -> Result<ZoneQueueEditReceipt> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        let caller = caller.to_string();
        let session = serde_json::to_string(&operation.session)?;
        if let Some((_, receipt)) = retained_receipt(&tx, queue, &caller, &session, operation.sequence)? {
            if receipt.queue == *queue {
                return Ok(receipt);
            }
        }
        anyhow::ensure!(queue_owned_by_target(&tx, queue)?, ZoneAccessError::InvalidRequest);
        let processed = processed_highwater(&tx, &queue.queue_id, &caller, &session)?
            .is_some_and(|upper| operation.sequence <= upper);
        Ok(ZoneQueueEditReceipt {
            queue: queue.clone(),
            operation_id: operation,
            result: Err(if processed {
                ZoneEditError::OutcomeUnavailable
            } else {
                ZoneAccessError::OperationUnknown.into()
            }),
        })
    }

    pub(in crate::db::sqlite_store) fn localize_zone_submission_in_tx<'a>(
        &self,
        tx: &Transaction<'_>,
        caller: &str,
        host: EndpointId,
        content: &'a ZoneQueueSubmission,
        localization: &mut Option<RemoteMusicLocalizationResult>,
    ) -> Result<Result<(Vec<MusicId>, std::borrow::Cow<'a, [ZoneQueueSubmissionEntry]>), ZoneEditError>> {
        let mut entries = std::borrow::Cow::Borrowed(content.entries.as_slice());
        let invalid = || Ok(Err(ZoneAccessError::InvalidRequest.into()));
        let all_requested = content
            .entries
            .iter()
            .map(|entry| &entry.music_id)
            .collect::<HashSet<_>>();
        let mut songs = HashSet::new();
        let mut audio_ids = HashSet::new();
        for entry in &content.entries {
            if let Some(source) = &entry.audio_source {
                use crate::music_player::audio_input::queue;
                if entry.music_id != queue::music_id(source)
                    || entry.file.is_some()
                    || entry.origin.is_some()
                    || entry.local_member_id.is_some()
                    || !queue::valid_source(source)
                    || !entry.direct_candidates.is_empty()
                    || !entry.original_sources.is_empty()
                {
                    return invalid();
                }
                audio_ids.insert(&entry.music_id);
            } else {
                songs.insert(&entry.music_id);
            }
            if entry
                .direct_candidates
                .iter()
                .any(|candidate| candidate.resource.instance_id.is_none())
                || entry
                    .original_sources
                    .iter()
                    .any(|source| source.source.endpoint_id.parse::<EndpointId>().is_err())
            {
                return invalid();
            }
        }
        let is_local = caller == host.to_string();
        let mut local_ids = HashMap::<MusicId, MusicId>::new();
        if !songs.is_disjoint(&audio_ids) {
            return invalid();
        }
        let audio_summaries = content
            .summaries
            .iter()
            .filter(|s| audio_ids.contains(&s.requested_music_id))
            .collect::<Vec<_>>();
        let audio_summary_ids = audio_summaries
            .iter()
            .map(|s| &s.requested_music_id)
            .collect::<HashSet<_>>();
        if audio_summary_ids != audio_ids
            || audio_summaries.len() != audio_ids.len()
            || audio_summaries
                .iter()
                .any(|s| s.resolved_music_id != s.requested_music_id || s.meta.id != s.requested_music_id)
        {
            return invalid();
        }
        if is_local {
            // Local submissions name host IDs, including retained occurrences
            // whose optional catalog row has gone away. Unknown IDs still fail;
            // peer metadata never overwrites the host catalog on this path.
            for id in &songs {
                let exists: bool = tx.query_row("SELECT EXISTS(SELECT 1 FROM music WHERE id = ?1) OR EXISTS(SELECT 1 FROM list_music WHERE music_id = ?1)", [*id], |row| {
                    row.get(0)
                })?;
                if !exists {
                    return invalid();
                }
                local_ids.insert((*id).clone(), (*id).clone());
            }
        } else {
            let mut summaries = HashSet::new();
            for summary in &content.summaries {
                if !all_requested.contains(&summary.requested_music_id)
                    || !summaries.insert(&summary.requested_music_id)
                    || summary.meta.id != summary.resolved_music_id
                    || summary
                        .catalog_metadata
                        .as_ref()
                        .is_some_and(|full| full.meta != summary.meta)
                {
                    return invalid();
                }
            }
            if summaries != all_requested {
                return invalid();
            }
            let song_summaries = content
                .summaries
                .iter()
                .filter(|summary| songs.contains(&summary.requested_music_id))
                .collect::<Vec<_>>();
            let inputs = song_summaries
                .iter()
                .map(|summary| RemoteMusicLocalizationInput {
                    requested_music_id: summary.requested_music_id.clone(),
                    resolved_music_id: summary.resolved_music_id.clone(),
                    meta: summary.meta.clone(),
                })
                .collect::<Vec<_>>();
            // A stale identity response may already have produced aliases or
            // metadata. Roll back that local work before retaining its rejection.
            tx.execute_batch("SAVEPOINT zone_queue_submission_adoption")?;
            let mut adopted = self.localize_remote_musics_in_tx(tx, caller, &inputs)?;
            anyhow::ensure!(
                adopted.local_music_ids.len() == song_summaries.len(),
                "localization did not return one identity for each summary"
            );
            if !adopted.stale_requested_ids.is_empty()
                || (entries.iter().any(|e| e.origin.is_some())
                    && !self.bind_submission_origins(tx, &inputs, &adopted, entries.to_mut())?)
            {
                tx.execute_batch("ROLLBACK TO zone_queue_submission_adoption; RELEASE zone_queue_submission_adoption")?;
                return Ok(Err(ZoneAccessError::StaleRevision.into()));
            }
            for (summary, local_id) in song_summaries.into_iter().zip(&adopted.local_music_ids) {
                local_ids.insert(summary.requested_music_id.clone(), local_id.clone());
                let incoming = summary.catalog_metadata.clone().unwrap_or_else(|| CatalogMetadata {
                    meta: summary.meta.clone(),
                    ..Default::default()
                });
                let source = RemoteSource {
                    endpoint_id: caller.to_owned(),
                    remote_id: summary.requested_music_id.clone(),
                };
                let known_empty = if summary.catalog_metadata.is_some() {
                    summary.known_empty_groups.as_slice()
                } else {
                    &[]
                };
                let (_, updated) =
                    super::music::adoption::compare_update(tx, local_id, &source, &incoming, known_empty)?;
                adopted.updated_metas.extend(updated);
            }
            tx.execute_batch("RELEASE zone_queue_submission_adoption")?;
            *localization = Some(adopted);
        }
        for summary in audio_summaries {
            let id = &summary.requested_music_id;
            // Keep the Queue's display row independent of the music library and
            // leave the playable reference on the Queue occurrence.
            Self::upsert_music_row(
                tx,
                &Music {
                    meta: MusicMeta {
                        id: id.clone(),
                        title: summary.meta.title.clone(),
                        ..Default::default()
                    },
                    private: MusicPrivate {
                        origin: MusicOrigin::Remote { endpoints: Vec::new() },
                        scrape_status: ScrapeStatus::Completed,
                        ..Default::default()
                    },
                    ..Default::default()
                },
            )?;
            tx.execute("UPDATE music SET queue_only = 1 WHERE id = ?1", [id])?;
            local_ids.insert(id.clone(), id.clone());
        }
        Ok(Ok((
            content
                .entries
                .iter()
                .map(|entry| {
                    local_ids
                        .get(&entry.music_id)
                        .cloned()
                        .context("validated submission mapping disappeared")
                })
                .collect::<Result<Vec<_>>>()?,
            entries,
        )))
    }

    pub(in crate::db::sqlite_store) fn write_zone_entry_sources_in_tx(
        tx: &Transaction<'_>,
        caller: &str,
        entry_ids: &[MusicListEntryId],
        selections: &[ZoneQueueSubmissionEntry],
    ) -> Result<()> {
        anyhow::ensure!(
            entry_ids.len() == selections.len(),
            "submission entry mapping incomplete"
        );
        let mut statement =
            tx.prepare_cached("INSERT INTO zone_queue_entry_sources (entry_id, sources) VALUES (?1, ?2)")?;
        for (entry_id, entry) in entry_ids.iter().zip(selections) {
            if let Some(member) = entry.local_member_id {
                let changed=tx.prepare_cached(
                    "UPDATE list_music SET position_member_id=?1 WHERE entry_id=?2 AND EXISTS (
                      SELECT 1 FROM catalog_position_member p WHERE p.id=?1 AND p.music_id=COALESCE(
                        (SELECT effective_id FROM music_identity_redirect WHERE previous_id=list_music.music_id),list_music.music_id))"
                )?.execute(params![member,entry_id])?;
                anyhow::ensure!(changed == 1, "catalog_selection_changed");
            }
            let sources = entry.source_binding(caller);
            statement.execute(params![entry_id, serde_json::to_string(&sources)?])?;
        }
        Ok(())
    }

    fn append_zone_queue_in_tx(
        &self,
        tx: &Transaction<'_>,
        caller: &str,
        request: &ZoneQueueEditRequest,
        content: &ZoneQueueSubmission,
        position: QueueInsertPosition,
        localization: &mut Option<RemoteMusicLocalizationResult>,
    ) -> Result<Result<ZoneQueueEditCommit, ZoneEditError>> {
        if content.entries.is_empty() {
            return Ok(Err(ZoneAccessError::InvalidRequest.into()));
        }
        let (local_ids, selections) = match self.localize_zone_submission_in_tx(
            tx,
            caller,
            request.queue.target.host_endpoint_id,
            content,
            localization,
        )? {
            Ok(ids) => ids,
            Err(error) => return Ok(Err(error)),
        };
        let queue_id = &request.queue.queue_id;
        // Repeated Next insertion targets the same current entry. Insert the
        // batch in reverse only when that anchor exists, then return request order.
        Self::ensure_queue_working_order_initialized_in_tx(tx, queue_id)?;
        let current_entry = Self::ensure_queue_playback_state_initialized_in_tx(tx, queue_id)?.current_entry_id;
        let next_has_anchor = if position == QueueInsertPosition::Next {
            if let Some(entry) = current_entry {
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM list_music WHERE list_id = ?1 AND entry_id = ?2)",
                    params![queue_id, entry],
                    |row| row.get::<_, bool>(0),
                )?
            } else {
                false
            }
        } else {
            false
        };
        let indices = if next_has_anchor {
            (0..content.entries.len()).rev().collect::<Vec<_>>()
        } else {
            (0..content.entries.len()).collect::<Vec<_>>()
        };
        let mut inserted = Vec::with_capacity(content.entries.len());
        for index in indices {
            let entry_id = Self::insert_queue_music_with_position_in_tx(tx, queue_id, &local_ids[index], position)?;
            inserted.push(entry_id);
        }
        if next_has_anchor {
            inserted.reverse();
        }
        Self::write_zone_entry_sources_in_tx(tx, caller, &inserted, &selections)?;
        Ok(Ok(ZoneQueueEditCommit {
            version: Some(ZoneQueueReadVersion {
                baseline_revision: Self::current_baseline_revision_in_tx(tx, queue_id)?,
                working_order: Self::get_queue_working_order_meta_in_conn(tx, queue_id)?,
            }),
            changed: true,
            inserted_entries: inserted,
        }))
    }

    fn apply_zone_queue_edit_in_tx(
        &self,
        tx: &Transaction<'_>,
        caller: &str,
        request: &ZoneQueueEditRequest,
        current_name: &str,
        localization: &mut Option<RemoteMusicLocalizationResult>,
    ) -> Result<Result<ZoneQueueEditCommit, ZoneEditError>> {
        let queue_id = &request.queue.queue_id;
        let changed = match &request.edit {
            ZoneQueueEdit::Receive { .. } => return self.receive_queue_in_tx(tx, caller, request, localization),
            ZoneQueueEdit::Append { content, position } => {
                return self.append_zone_queue_in_tx(tx, caller, request, content, *position, localization);
            }
            ZoneQueueEdit::SetPlaybackOrder { expected_version, mode } => {
                let version = ZoneQueueReadVersion {
                    baseline_revision: Self::current_baseline_revision_in_tx(tx, queue_id)?,
                    working_order: Self::get_queue_working_order_meta_in_conn(tx, queue_id)?,
                };
                if &version != expected_version {
                    return Ok(Err(ZoneAccessError::StaleRevision.into()));
                }
                Self::set_zone_queue_playback_order_in_tx(tx, queue_id, *mode)?
            }
            ZoneQueueEdit::Sort {
                expected_version,
                sort_field,
                sort_order,
            } => {
                let version = ZoneQueueReadVersion {
                    baseline_revision: Self::current_baseline_revision_in_tx(tx, queue_id)?,
                    working_order: Self::get_queue_working_order_meta_in_conn(tx, queue_id)?,
                };
                if &version != expected_version {
                    return Ok(Err(ZoneAccessError::StaleRevision.into()));
                }
                if matches!(sort_field, SortField::Random | SortField::FileModified) {
                    return Ok(Err(ZoneAccessError::InvalidRequest.into()));
                }
                let count: i64 = tx.query_row(
                    "SELECT COUNT(*) FROM list_music WHERE list_id = ?1",
                    [queue_id],
                    |row| row.get(0),
                )?;
                if count > 10_000 {
                    return Ok(Err(ZoneAccessError::InvalidRequest.into()));
                }
                if version.working_order.is_none()
                    || Self::get_queue_playback_state_in_conn(tx, queue_id)?
                        .is_none_or(|state| state.order_mode == PlaybackOrderMode::Shuffle)
                {
                    return Ok(Err(ZoneEditError::OrderContextChanged));
                }
                if *sort_field == SortField::SortOrder {
                    Self::mirror_baseline_to_working_order_in_tx(
                        tx,
                        queue_id,
                        lianyin_share::structs::playlist_order::WorkingOrderOrigin::BaselineMirrored,
                    )?;
                } else {
                    let entries = Self::sorted_queue_entry_ids_in_conn(tx, queue_id, sort_field, sort_order)?;
                    Self::replace_queue_sorted_working_order_in_tx(
                        tx,
                        queue_id,
                        &entries,
                        sort_field,
                        sort_order,
                        version.baseline_revision,
                    )?;
                }
                true
            }
            ZoneQueueEdit::Remove { entry_id } => {
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM list_music WHERE list_id = ?1 AND entry_id = ?2)",
                    params![queue_id, entry_id],
                    |row| row.get(0),
                )?;
                if !exists {
                    false
                } else {
                    if Self::remove_visible_queue_entry_in_tx(tx, queue_id, entry_id)?
                        == RemoveQueueEntryOutcome::QueueDeleted
                    {
                        return Ok(Ok(ZoneQueueEditCommit {
                            version: None,
                            changed: true,
                            inserted_entries: Vec::new(),
                        }));
                    }
                    true
                }
            }
            ZoneQueueEdit::Rename { expected_name, name } => {
                let Ok(name) = normalize_required_name(name) else {
                    return Ok(Err(ZoneAccessError::InvalidRequest.into()));
                };
                // The expected value describes an existing name, including
                // legacy/generated names longer than today's editable limit.
                if expected_name.trim() != current_name.trim() {
                    return Ok(Err(ZoneEditError::NameConflict {
                        current_name: current_name.to_owned(),
                    }));
                }
                let changed = name != current_name;
                if changed {
                    Self::ensure_queue_working_order_initialized_in_tx(tx, queue_id)?;
                    Self::rename_visible_queue_in_tx(tx, queue_id, &name)?;
                    tx.execute("UPDATE queue_working_order_meta SET authority_revision = authority_revision + 1 WHERE queue_id = ?1", [queue_id])?;
                }
                changed
            }
            ZoneQueueEdit::Move {
                entry_id,
                target,
                context,
            } => {
                let Some(meta) = Self::get_queue_working_order_meta_in_conn(tx, queue_id)? else {
                    return Ok(Err(ZoneEditError::OrderContextChanged));
                };
                let Some(playback) = Self::get_queue_playback_state_in_conn(tx, queue_id)? else {
                    return Ok(Err(ZoneEditError::OrderContextChanged));
                };
                let current = PlaylistMoveAuthorityGuard {
                    queue_id: queue_id.clone(),
                    working_order_epoch: meta.current_epoch,
                    authority_revision: meta.authority_revision,
                    order_mode: playback.order_mode,
                    working_state: WorkingOrderAuthorityState::Ready,
                    current_base_kind: meta.current_base_kind,
                    shuffle_base_kind: playback.shuffle_base_kind,
                };
                if !context.has_same_move_context(&current) {
                    return Ok(Err(ZoneEditError::OrderContextChanged));
                }
                let authority = match playback.order_mode {
                    PlaybackOrderMode::Shuffle => QueueMoveWriteAuthority::WorkingOrderOnly,
                    PlaybackOrderMode::Sequential => match meta.current_base_kind {
                        WorkingBaseKind::DefaultBaseline => QueueMoveWriteAuthority::DefaultBaseline,
                        WorkingBaseKind::SortedBaseline => QueueMoveWriteAuthority::SortedBaseline,
                    },
                };
                let ordered = match authority {
                    QueueMoveWriteAuthority::DefaultBaseline => Self::default_baseline_entry_ids_in_tx(tx, queue_id)?,
                    QueueMoveWriteAuthority::SortedBaseline => {
                        Self::read_queue_sorted_baseline_entry_ids_in_conn(tx, queue_id)?
                    }
                    QueueMoveWriteAuthority::WorkingOrderOnly => Self::working_order_entry_ids_in_tx(tx, queue_id)?,
                };
                let Some(index) = ordered.iter().position(|entry| entry == entry_id) else {
                    return Ok(Err(ZoneEditError::EntryMissing {
                        entry_id: entry_id.clone(),
                    }));
                };
                if let PlaylistMoveTarget::Before(anchor) | PlaylistMoveTarget::After(anchor) = target {
                    if !ordered.contains(anchor) {
                        return Ok(Err(ZoneEditError::EntryMissing {
                            entry_id: anchor.clone(),
                        }));
                    }
                    if anchor == entry_id {
                        return Ok(Err(ZoneAccessError::InvalidRequest.into()));
                    }
                }
                let (previous, next) = Self::resolve_move_neighbors(&ordered, entry_id, target)?;
                let changed = index.checked_sub(1).and_then(|i| ordered.get(i)) != previous.as_ref()
                    || ordered.get(index + 1) != next.as_ref();
                if changed {
                    Self::move_queue_entry_with_authority_in_tx(tx, queue_id, entry_id, target, authority, true)?;
                }
                changed
            }
        };
        Ok(Ok(ZoneQueueEditCommit {
            version: Some(ZoneQueueReadVersion {
                baseline_revision: Self::current_baseline_revision_in_tx(tx, queue_id)?,
                working_order: Self::get_queue_working_order_meta_in_conn(tx, queue_id)?,
            }),
            changed,
            inserted_entries: Vec::new(),
        }))
    }
}

fn processed_highwater(conn: &Connection, queue: &str, caller: &str, session: &str) -> Result<Option<u64>> {
    let value: Option<String> = conn
        .query_row(
            "SELECT highwater FROM zone_queue_edit_cursor WHERE queue_id = ?1 AND caller = ?2 AND session = ?3",
            params![queue, caller, session],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|value| value.parse().context("invalid Queue edit highwater"))
        .transpose()
}

fn queue_owned_by_target(conn: &Connection, queue: &ZoneQueueRef) -> Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM zone_workspace_queue WHERE zone_id = ?1 AND queue_id = ?2)",
        params![queue.target.zone_id, queue.queue_id],
        |row| row.get(0),
    )
    .map_err(Into::into)
}

fn retained_receipt(
    conn: &Connection,
    queue: &ZoneQueueRef,
    caller: &str,
    session: &str,
    sequence: u64,
) -> Result<Option<(ZoneQueueEdit, ZoneQueueEditReceipt)>> {
    let row: Option<(String, String)> = conn.query_row(
        "SELECT payload, receipt FROM zone_queue_edit_receipt WHERE queue_id = ?1 AND caller = ?2 AND session = ?3 AND sequence = ?4",
        params![queue.queue_id, caller, session, sequence.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    let row = match row {
        Some(row) => Some(row),
        None => conn.query_row(
            "SELECT payload, receipt FROM zone_workspace_receipt WHERE zone_id = ?1 AND queue_id = ?2 AND caller = ?3 AND session = ?4 AND sequence = ?5",
            params![queue.target.zone_id, queue.queue_id, caller, session, sequence.to_string()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?,
    };
    let Some((payload, receipt)) = row else {
        return Ok(None);
    };
    let receipt: ZoneQueueEditReceipt = serde_json::from_str(&receipt)?;
    if receipt.queue != *queue {
        return Ok(None);
    }
    Ok(Some((serde_json::from_str(&payload)?, receipt)))
}

#[cfg(test)]
mod tests;
