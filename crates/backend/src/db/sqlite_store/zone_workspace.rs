//! SQLite authority for shared workspace membership and order.

use std::collections::HashSet;

use super::SqliteStore;
use anyhow::{Result, anyhow, ensure};
use lianyin_share::structs::{
    playlist_order::{PersistedZoneWorkspaceItem, PersistedZoneWorkspaceState},
    zone_control::ZoneAccessError,
};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

impl SqliteStore {
    pub(crate) fn read_zone_queue_directory(
        &self,
        zone_id: &str,
    ) -> Result<(u64, Vec<lianyin_share::structs::zone_control::ZoneQueueInfo>)> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        let workspace = Self::read_zone_workspace_in_tx(&tx, zone_id)?;
        let queues = tx
            .prepare_cached(
                "SELECT q.id, q.name FROM zone_workspace_queue w JOIN music_list q ON q.id = w.queue_id \
             WHERE w.zone_id = ?1 ORDER BY w.position",
            )?
            .query_map([zone_id], |row| {
                Ok(lianyin_share::structs::zone_control::ZoneQueueInfo {
                    id: row.get(0)?,
                    name: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok((workspace.revision, queues))
    }

    /// AppDb supplies the parent ZoneConfig ID, including an empty state when
    /// legacy JSON has no workspace. Existing rows always win over legacy data.
    pub(crate) fn import_legacy_zone_workspaces(&self, workspaces: &[PersistedZoneWorkspaceState]) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for workspace in workspaces {
            let inserted = tx.execute(
                "INSERT INTO zone_workspace (zone_id) VALUES (?1) ON CONFLICT(zone_id) DO NOTHING",
                [&workspace.zone_id],
            )?;
            if inserted == 0 {
                continue;
            }
            let mut seen = HashSet::new();
            let mut position = 0_i64;
            for item in &workspace.items {
                if !seen.insert(&item.queue_id) {
                    continue;
                }
                let inserted = tx.execute(
                    "INSERT INTO zone_workspace_queue (zone_id, queue_id, position) \
                     SELECT ?1, id, ?3 FROM music_list WHERE id = ?2 AND kind = 'queue' AND is_visible = 1",
                    params![workspace.zone_id, item.queue_id, position],
                )?;
                if inserted != 0 {
                    position += 1;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn read_zone_workspace(&self, zone_id: &str) -> Result<PersistedZoneWorkspaceState> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        Self::read_zone_workspace_in_tx(&tx, zone_id)
    }

    pub(in crate::db::sqlite_store) fn read_zone_workspace_in_tx(
        tx: &Transaction<'_>,
        zone_id: &str,
    ) -> Result<PersistedZoneWorkspaceState> {
        let revision: Option<i64> = tx
            .query_row(
                "SELECT revision FROM zone_workspace WHERE zone_id = ?1",
                [zone_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(revision) = revision else {
            return Ok(PersistedZoneWorkspaceState {
                zone_id: zone_id.to_owned(),
                ..Default::default()
            });
        };
        let revision = u64::try_from(revision)?;
        let items = tx
            .prepare_cached("SELECT queue_id FROM zone_workspace_queue WHERE zone_id = ?1 ORDER BY position")?
            .query_map([zone_id], |row| {
                Ok(PersistedZoneWorkspaceItem { queue_id: row.get(0)? })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(PersistedZoneWorkspaceState {
            zone_id: zone_id.to_owned(),
            revision,
            items,
            // Playback restore choices remain owned by JSON, not this table.
            current_queue_id: None,
            last_active_queue_id: None,
        })
    }

    pub(crate) fn replace_zone_workspace_items(
        &self,
        zone_id: &str,
        expected_revision: u64,
        queue_ids: &[String],
    ) -> Result<PersistedZoneWorkspaceState> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let state = Self::replace_zone_workspace_items_in_tx(&tx, zone_id, expected_revision, queue_ids)?;
        tx.commit()?;
        Ok(state)
    }

    /// The caller validates the hosted Zone while holding the existing JSON lock.
    /// This core can join a Queue creation/deletion and its receipt transaction.
    pub(in crate::db::sqlite_store) fn replace_zone_workspace_items_in_tx(
        tx: &Transaction<'_>,
        zone_id: &str,
        expected_revision: u64,
        queue_ids: &[String],
    ) -> Result<PersistedZoneWorkspaceState> {
        tx.execute(
            "INSERT INTO zone_workspace (zone_id) VALUES (?1) ON CONFLICT(zone_id) DO NOTHING",
            [zone_id],
        )?;
        let current = Self::read_zone_workspace_in_tx(tx, zone_id)?;
        ensure!(current.revision == expected_revision, ZoneAccessError::StaleRevision);
        let mut seen = HashSet::new();
        for queue_id in queue_ids {
            ensure!(seen.insert(queue_id), ZoneAccessError::InvalidRequest);
            let valid: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM music_list WHERE id = ?1 AND kind = 'queue' AND is_visible = 1)",
                [queue_id],
                |row| row.get(0),
            )?;
            ensure!(valid, ZoneAccessError::InvalidRequest);
        }
        if current.items.iter().map(|item| &item.queue_id).eq(queue_ids.iter()) {
            return Ok(current);
        }
        tx.execute("DELETE FROM zone_workspace_queue WHERE zone_id = ?1", [zone_id])?;
        for (position, queue_id) in queue_ids.iter().enumerate() {
            tx.execute(
                "INSERT INTO zone_workspace_queue (zone_id, queue_id, position) VALUES (?1, ?2, ?3)",
                params![zone_id, queue_id, i64::try_from(position)?],
            )?;
        }
        // The same triggers also advance the version on music_list FK cascades.
        Self::read_zone_workspace_in_tx(tx, zone_id)
    }

    pub(crate) fn zone_workspace_contains_queue(&self, zone_id: &str, queue_id: &str) -> Result<bool> {
        let conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM zone_workspace_queue WHERE zone_id = ?1 AND queue_id = ?2)",
            params![zone_id, queue_id],
            |row| row.get(0),
        )
        .map_err(Into::into)
    }

    pub(crate) fn find_zone_queue_for_entry(&self, zone_id: &str, entry_id: &str) -> Result<Option<String>> {
        let conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        conn.query_row(
            "SELECT lm.list_id FROM list_music lm \
             JOIN zone_workspace_queue w ON w.queue_id = lm.list_id \
             JOIN music_list q ON q.id = lm.list_id \
             WHERE w.zone_id = ?1 AND lm.entry_id = ?2 AND q.kind = 'queue' AND q.is_visible = 1",
            params![zone_id, entry_id],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
    }

    pub(crate) fn remove_zone_workspace(&self, zone_id: &str) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute("DELETE FROM zone_workspace WHERE zone_id = ?1", [zone_id])?;
        tx.commit()?;
        Ok(())
    }
}

use crate::db::WorkspaceEditSubmission;
use anyhow::Context;
use lianyin_share::{
    EndpointId,
    structs::zone_control::{
        ZoneEditError, ZoneEditOperationId, ZoneTarget, ZoneWorkspaceEdit, ZoneWorkspaceEditCommit,
        ZoneWorkspaceEditReceipt, ZoneWorkspaceEditRequest,
    },
};
use rusqlite::Connection;

impl SqliteStore {
    pub(crate) fn commit_zone_workspace_edit(
        &self,
        caller: EndpointId,
        request: &ZoneWorkspaceEditRequest,
        admission_error: Option<ZoneEditError>,
    ) -> Result<WorkspaceEditSubmission> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let caller = caller.to_string();
        let session = serde_json::to_string(&request.operation_id.session)?;
        let zone_id = &request.target.zone_id;
        let receipt = |result| ZoneWorkspaceEditReceipt {
            target: request.target.clone(),
            operation_id: request.operation_id,
            result,
        };
        if let Some((original, stored)) =
            workspace_retained_receipt(&tx, zone_id, &caller, &session, request.operation_id.sequence)?
        {
            return Ok(WorkspaceEditSubmission {
                receipt: if original == *request {
                    stored
                } else {
                    receipt(Err(ZoneEditError::OperationConflict))
                },
                newly_processed: false,
                localization: None,
            });
        }
        if workspace_processed_highwater(&tx, zone_id, &caller, &session)?
            .is_some_and(|upper| request.operation_id.sequence <= upper)
        {
            return Ok(WorkspaceEditSubmission {
                receipt: receipt(Err(ZoneEditError::OutcomeUnavailable)),
                newly_processed: false,
                localization: None,
            });
        }
        // The outer owner already checked that the hosted Zone exists, including
        // newly created Zones that have not yet acquired a workspace marker.
        tx.execute(
            "INSERT INTO zone_workspace (zone_id) VALUES (?1) ON CONFLICT(zone_id) DO NOTHING",
            [zone_id],
        )?;
        let mut localization = None;
        let result = if let Some(error) = admission_error {
            Err(error)
        } else {
            self.apply_zone_workspace_edit_in_tx(&tx, &caller, request, &mut localization)?
        };
        let receipt = receipt(result);
        tx.execute(
            "DELETE FROM zone_workspace_edit_cursor WHERE zone_id = ?1 \
             AND (host_epoch <> ?2 OR (caller = ?3 AND session <> ?4))",
            params![
                zone_id,
                request.operation_id.session.host_runtime_epoch.to_string(),
                caller,
                session
            ],
        )?;
        tx.execute(
            "INSERT INTO zone_workspace_edit_cursor (zone_id, caller, session, host_epoch, highwater) \
             VALUES (?1, ?2, ?3, ?4, ?5) \
             ON CONFLICT(zone_id, caller, session) DO UPDATE SET highwater = excluded.highwater",
            params![
                zone_id,
                caller,
                session,
                request.operation_id.session.host_runtime_epoch.to_string(),
                request.operation_id.sequence.to_string()
            ],
        )?;
        tx.execute(
            "INSERT INTO zone_workspace_receipt (zone_id, queue_id, caller, session, sequence, payload, receipt) \
             VALUES (?1, '', ?2, ?3, ?4, ?5, ?6)",
            params![
                zone_id,
                caller,
                session,
                request.operation_id.sequence.to_string(),
                serde_json::to_string(request)?,
                serde_json::to_string(&receipt)?
            ],
        )?;
        // One bounded pool for this Zone, including reserved terminal Queue results.
        Self::prune_zone_workspace_receipts_in_tx(&tx, zone_id)?;
        tx.commit()?;
        Ok(WorkspaceEditSubmission {
            receipt,
            newly_processed: true,
            localization,
        })
    }

    pub(in crate::db::sqlite_store) fn prune_zone_workspace_receipts_in_tx(
        tx: &Transaction<'_>,
        zone_id: &str,
    ) -> Result<()> {
        tx.execute(
            "DELETE FROM zone_workspace_receipt WHERE zone_id = ?1 AND receipt_order NOT IN \
             (SELECT receipt_order FROM zone_workspace_receipt WHERE zone_id = ?1 ORDER BY receipt_order DESC LIMIT 256)",
            [zone_id],
        )?;
        Ok(())
    }

    pub(crate) fn workspace_edit_result(
        &self,
        caller: EndpointId,
        target: &ZoneTarget,
        operation: ZoneEditOperationId,
    ) -> Result<ZoneWorkspaceEditReceipt> {
        let mut conn = self.conn.lock().map_err(|error| anyhow!("Lock error: {error}"))?;
        let tx = conn.transaction()?;
        let caller = caller.to_string();
        let session = serde_json::to_string(&operation.session)?;
        if let Some((_, receipt)) =
            workspace_retained_receipt(&tx, &target.zone_id, &caller, &session, operation.sequence)?
        {
            if receipt.target == *target {
                return Ok(receipt);
            }
        }
        let processed = workspace_processed_highwater(&tx, &target.zone_id, &caller, &session)?
            .is_some_and(|upper| operation.sequence <= upper);
        Ok(ZoneWorkspaceEditReceipt {
            target: target.clone(),
            operation_id: operation,
            result: Err(if processed {
                ZoneEditError::OutcomeUnavailable
            } else {
                ZoneAccessError::OperationUnknown.into()
            }),
        })
    }

    fn apply_zone_workspace_edit_in_tx(
        &self,
        tx: &Transaction<'_>,
        caller: &str,
        request: &ZoneWorkspaceEditRequest,
        localization: &mut Option<crate::db::RemoteMusicLocalizationResult>,
    ) -> Result<Result<ZoneWorkspaceEditCommit, ZoneEditError>> {
        let zone_id = &request.target.zone_id;
        let current = Self::read_zone_workspace_in_tx(tx, zone_id)?;
        if current.revision != request.expected_revision {
            return Ok(Err(ZoneAccessError::StaleRevision.into()));
        }
        if let ZoneWorkspaceEdit::Create {
            source,
            name,
            content,
            copy_state,
        } = &request.edit
        {
            use lianyin_share::structs::{audio_input::QueueAudioSource, zone_control::SourceQueueReusePolicy};
            let Ok(name) = lianyin_share::user_text::normalize_required_name(name) else {
                return Ok(Err(ZoneAccessError::InvalidRequest.into()));
            };
            if source.is_some() && copy_state.is_some() {
                return Ok(Err(ZoneAccessError::InvalidRequest.into()));
            }
            let append_links = source
                .as_ref()
                .is_some_and(|source| source.reuse_policy == SourceQueueReusePolicy::AppendMissing);
            if append_links
                && !source.as_ref().is_some_and(|source| {
                    source.endpoint_id == request.target.host_endpoint_id
                        && source
                            .source_filter
                            .get("audio_links")
                            .and_then(serde_json::Value::as_bool)
                            == Some(true)
                        && !content.entries.is_empty()
                        && content
                            .entries
                            .iter()
                            .all(|entry| matches!(entry.audio_source, Some(QueueAudioSource::Link { .. })))
                })
            {
                return Ok(Err(ZoneAccessError::InvalidRequest.into()));
            }
            let source_scope = match source
                .as_ref()
                .map(|source| source.queue_scope(request.target.host_endpoint_id))
                .transpose()
            {
                Ok(scope) => scope,
                Err(error) => return Ok(Err(error.into())),
            };
            if copy_state.as_ref().is_some_and(|state| {
                !Self::validate_queue_copy_state(state, content.entries.len())
                    || (caller != request.target.host_endpoint_id.to_string()
                        && !state.cover.is_empty()
                        && !lianyin_share::is_valid_cover_hash(&state.cover))
            }) {
                return Ok(Err(ZoneAccessError::InvalidRequest.into()));
            }
            // Validate/adopt before creating any list rows. A semantic rejection
            // retains only its receipt; unexpected failures roll back the transaction.
            let (music_ids, selections) = match self.localize_zone_submission_in_tx(
                tx,
                caller,
                request.target.host_endpoint_id,
                content,
                localization,
            )? {
                Ok(ids) => ids,
                Err(error) => return Ok(Err(error)),
            };
            let existing = match &source_scope {
                Some((kind, filter)) => Self::find_zone_source_queue_in_conn(tx, zone_id, kind, filter)?,
                None => None,
            };
            let (reused_entries, appended) = match (&existing, source) {
                (Some(list), _) if append_links => {
                    let (entries, appended) =
                        Self::append_opened_links_in_tx(tx, &list.id, caller, &music_ids, &selections)?;
                    (Some(entries), appended)
                }
                (Some(list), Some(source)) => (
                    Self::reuse_queue_in_tx(tx, &list.id, caller, music_ids.iter(), &selections, source.reuse_policy)?,
                    false,
                ),
                _ => (None, false),
            };
            let is_new = existing.is_none();
            let name_changed = !append_links && existing.as_ref().is_some_and(|list| list.name != name);
            let mut list = existing.unwrap_or_else(|| lianyin_share::structs::music_list::MusicList {
                id: uuid::Uuid::now_v7().to_string(),
                name: name.clone(),
                cover: copy_state.as_ref().map(|state| state.cover.clone()).unwrap_or_default(),
                kind: lianyin_share::structs::music_list::ListKind::Queue,
                is_visible: true,
                ..Default::default()
            });
            if !append_links || is_new {
                list.name = name;
            }
            if let Some((source_type, filter)) = source_scope {
                list.source_type = source_type;
                list.source_filter = Some(filter);
            }
            let replace = reused_entries.is_none();
            let content_changed = replace || appended;
            if is_new || name_changed || replace {
                list.music_count = i64::try_from(music_ids.len())?;
                Self::upsert_music_list_row(tx, &list)?;
            }
            let entry_ids = match reused_entries {
                Some(entries) => entries,
                None => {
                    // Rebuild only real source drift. Unchanged sources retain
                    // stable entries, edited working order and playback memory.
                    if is_new {
                        Self::replace_music_list_entries_in_tx(tx, &list, &music_ids)?;
                    } else {
                        Self::replace_list_content_and_reset_queue_in_tx(tx, &list.id, &music_ids)?;
                    }
                    let entries = Self::default_baseline_entry_ids_in_tx(tx, &list.id)?;
                    Self::write_zone_entry_sources_in_tx(tx, caller, &entries, &selections)?;
                    entries
                }
            };
            if let Some(state) = copy_state {
                let entry_id_map = state.entry_ids.iter().cloned().zip(entry_ids.iter().cloned()).collect();
                Self::install_queue_copy_state_in_tx(tx, &list.id, state, &entry_id_map, None)?;
            }
            let mut queue_ids = current.items.into_iter().map(|item| item.queue_id).collect::<Vec<_>>();
            let revision = if is_new {
                queue_ids.push(list.id.clone());
                Self::replace_zone_workspace_items_in_tx(tx, zone_id, request.expected_revision, &queue_ids)?.revision
            } else {
                current.revision
            };
            return Ok(Ok(ZoneWorkspaceEditCommit {
                revision,
                changed: is_new || name_changed || content_changed,
                deleted_queue_ids: Vec::new(),
                created_queue: Some(lianyin_share::structs::zone_control::ZoneCreatedQueue {
                    version: lianyin_share::structs::zone_control::ZoneQueueReadVersion {
                        baseline_revision: Self::current_baseline_revision_in_tx(tx, &list.id)?,
                        working_order: Self::get_queue_working_order_meta_in_conn(tx, &list.id)?,
                    },
                    queue: lianyin_share::structs::zone_control::ZoneQueueInfo {
                        id: list.id,
                        name: list.name,
                    },
                    entry_ids,
                }),
            }));
        }
        let mut queue_ids = current.items.into_iter().map(|item| item.queue_id).collect::<Vec<_>>();
        let target = match &request.edit {
            ZoneWorkspaceEdit::Create { .. } => unreachable!("creation handled above"),
            ZoneWorkspaceEdit::Move { queue_id, .. } | ZoneWorkspaceEdit::Delete { queue_id } => queue_id,
            ZoneWorkspaceEdit::DeleteOthers { keep_queue_id } => keep_queue_id,
        };
        let Some(index) = queue_ids.iter().position(|id| id == target) else {
            return Ok(Err(ZoneAccessError::InvalidRequest.into()));
        };
        // Validate the observed list before any destructive write. A business
        // rejection commits only its receipt; unexpected SQL failures roll back.
        for queue_id in &queue_ids {
            let valid: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM music_list WHERE id = ?1 AND kind = 'queue' AND is_visible = 1)",
                [queue_id],
                |row| row.get(0),
            )?;
            if !valid {
                return Ok(Err(ZoneAccessError::InvalidRequest.into()));
            }
        }
        let deleted_queue_ids = match &request.edit {
            ZoneWorkspaceEdit::Create { .. } => unreachable!("creation handled above"),
            ZoneWorkspaceEdit::Move {
                queue_id,
                before_queue_id,
            } => {
                if let Some(before) = before_queue_id {
                    if !queue_ids.contains(before) {
                        return Ok(Err(ZoneAccessError::InvalidRequest.into()));
                    }
                }
                if before_queue_id.as_ref() != Some(queue_id) {
                    let item = queue_ids.remove(index);
                    let to = before_queue_id
                        .as_ref()
                        .and_then(|before| queue_ids.iter().position(|id| id == before))
                        .unwrap_or(queue_ids.len());
                    queue_ids.insert(to, item);
                }
                Self::replace_zone_workspace_items_in_tx(tx, zone_id, request.expected_revision, &queue_ids)?;
                Vec::new()
            }
            ZoneWorkspaceEdit::Delete { queue_id } => vec![queue_id.clone()],
            ZoneWorkspaceEdit::DeleteOthers { keep_queue_id } => {
                queue_ids.into_iter().filter(|id| id != keep_queue_id).collect()
            }
        };
        for queue_id in &deleted_queue_ids {
            Self::delete_visible_queue_in_tx(tx, queue_id)?;
        }
        // Deletion cascades remove membership and advance the same workspace
        // revision; there is no subsequent JSON membership handoff.
        let committed = Self::read_zone_workspace_in_tx(tx, zone_id)?;
        Ok(Ok(ZoneWorkspaceEditCommit {
            revision: committed.revision,
            changed: committed.revision != current.revision,
            deleted_queue_ids,
            created_queue: None,
        }))
    }
}

impl SqliteStore {
    fn append_opened_links_in_tx(
        tx: &Transaction<'_>,
        queue_id: &str,
        caller: &str,
        music_ids: &[lianyin_share::structs::music::MusicId],
        selections: &[lianyin_share::structs::zone_control::ZoneQueueSubmissionEntry],
    ) -> Result<(Vec<lianyin_share::structs::music::MusicListEntryId>, bool)> {
        use lianyin_share::structs::invoke::QueueInsertPosition;
        let mut entries = Vec::with_capacity(music_ids.len());
        let mut changed = false;
        let mut find = tx.prepare_cached(
            "SELECT entry_id FROM list_music WHERE list_id = ?1 AND music_id = ?2 ORDER BY sort_order, entry_id LIMIT 1",
        )?;
        for (music_id, source) in music_ids.iter().zip(selections) {
            if let Some(entry) = find
                .query_row(params![queue_id, music_id], |row| row.get(0))
                .optional()?
            {
                entries.push(entry);
                continue;
            }
            let entry = Self::insert_queue_music_with_position_in_tx(tx, queue_id, music_id, QueueInsertPosition::End)?;
            Self::write_zone_entry_sources_in_tx(
                tx,
                caller,
                std::slice::from_ref(&entry),
                std::slice::from_ref(source),
            )?;
            entries.push(entry);
            changed = true;
        }
        Ok((entries, changed))
    }
}

fn workspace_processed_highwater(conn: &Connection, zone_id: &str, caller: &str, session: &str) -> Result<Option<u64>> {
    let value: Option<String> = conn
        .query_row(
            "SELECT highwater FROM zone_workspace_edit_cursor WHERE zone_id = ?1 AND caller = ?2 AND session = ?3",
            params![zone_id, caller, session],
            |row| row.get(0),
        )
        .optional()?;
    value
        .map(|value| value.parse().context("invalid workspace edit highwater"))
        .transpose()
}

fn workspace_retained_receipt(
    conn: &Connection,
    zone_id: &str,
    caller: &str,
    session: &str,
    sequence: u64,
) -> Result<Option<(ZoneWorkspaceEditRequest, ZoneWorkspaceEditReceipt)>> {
    let row: Option<(String, String)> = conn.query_row(
        "SELECT payload, receipt FROM zone_workspace_receipt WHERE zone_id = ?1 AND queue_id = '' AND caller = ?2 AND session = ?3 AND sequence = ?4",
        params![zone_id, caller, session, sequence.to_string()], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    row.map(|(payload, receipt)| Ok((serde_json::from_str(&payload)?, serde_json::from_str(&receipt)?)))
        .transpose()
}

#[cfg(test)]
mod tests;
