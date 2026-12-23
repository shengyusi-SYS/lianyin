use std::collections::HashSet;

use super::*;
use crate::db::sqlite_store::catalog_scope::PUBLIC_SHARED_SCOPE_CTE;
use crate::{
    db::{PlaylistImportCandidateSnapshot, PublicExactMusicScopeEntry, RequestedResolvedMusicScopeEntry},
    playlist_import::PlaylistImportCandidate,
};

const SQLITE_BIND_LIMIT: usize = 999;

struct StoredMusicRow {
    music: Music,
    resolved_id: MusicId,
}

impl SqliteStore {
    pub(crate) fn get_playlist_import_candidate_snapshot(&self) -> Result<PlaylistImportCandidateSnapshot> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        let snapshot = Self::playlist_import_candidate_snapshot_in_conn(&tx)?;
        tx.commit()?;
        Ok(snapshot)
    }

    pub(in crate::db::sqlite_store) fn playlist_import_candidate_snapshot_in_conn(
        conn: &Connection,
    ) -> Result<PlaylistImportCandidateSnapshot> {
        // A matched file chooses the reference we persist. Only a content
        // redirect can replace that file's ID; a legacy display route cannot.
        let mut stmt = conn.prepare_cached(
            "SELECT CASE WHEN route.basis = 'content' THEN route.effective_id ELSE resource.music_id END, \
                    resolved.title, resource.local_path \
             FROM music_resource_instance resource \
             JOIN music requested ON requested.id = resource.music_id \
             LEFT JOIN music_identity_redirect route ON route.previous_id = requested.id \
             JOIN music resolved ON resolved.id = COALESCE(route.effective_id, requested.id) \
             ORDER BY 1 ASC, resource.local_path ASC",
        )?;
        let candidates = stmt
            .query_map([], |row| {
                Ok(PlaylistImportCandidate {
                    music_id: row.get(0)?,
                    title: row.get(1)?,
                    local_path: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(PlaylistImportCandidateSnapshot { candidates })
    }

    pub(crate) fn get_music_file_detail(&self, music_id: &MusicId) -> Result<Option<Music>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::music_file_detail_in_conn(&conn, music_id)
    }

    pub(in crate::db::sqlite_store) fn music_file_detail_in_conn(
        conn: &Connection,
        music_id: &MusicId,
    ) -> Result<Option<Music>> {
        Ok(
            Self::query_music_rows_by_id(conn, std::slice::from_ref(music_id), SQLITE_BIND_LIMIT)?
                .remove(music_id)
                .map(|row| row.music),
        )
    }

    /// Keep metadata and action handles on the requested occurrence. Only
    /// technical properties can come from a different, already selected file.
    pub(crate) fn playback_music(
        &self,
        requested: &MusicId,
        entry: Option<&lianyin_share::structs::music::MusicListEntryId>,
        member: Option<i64>,
        actual: Option<&MusicId>,
    ) -> Result<Option<Music>> {
        let conn = self.query_connection("playback_music")?;
        let tx = conn.unchecked_transaction()?;
        let sql = concat!(
            "SELECT m.*, ",
            content_digest_sql!("m.id"),
            ", COALESCE(e.member_id,?3) AS selected_member,
            CASE WHEN ?4 IS NOT NULL THEN COALESCE(NULLIF(actual.quality,''),
              (SELECT upper(COALESCE(NULLIF(json_extract(p.evidence,'$.codec'),''),
                                     NULLIF(json_extract(p.evidence,'$.format'),'')))
                 FROM catalog_position_member p WHERE p.music_id=?4 ORDER BY p.id LIMIT 1),
              '') END AS actual_quality
            FROM music q
            LEFT JOIN music_identity_redirect d ON d.previous_id=q.id
            JOIN music m ON m.id=COALESCE(d.effective_id,q.id)
            LEFT JOIN catalog_list_entry e ON e.entry_id=?2 AND e.effective_id=m.id
            LEFT JOIN music actual ON actual.id=?4
            WHERE q.id=?1"
        );
        let row = tx
            .prepare_cached(sql)?
            .query_row(params![requested, entry, member, actual], |row| {
                let mut music = row_to_full_music(row)?;
                if let Some(quality) = row.get::<_, Option<String>>("actual_quality")? {
                    music.meta.quality = quality;
                }
                Ok((music, row.get::<_, Option<i64>>("selected_member")?))
            })
            .optional()?;
        let Some((mut music, selected)) = row else {
            return Ok(None);
        };
        if let Some(id) = selected {
            crate::db::sqlite_store::catalog::rows::project(&tx, [(&mut music.meta, Some(id))])?;
        }
        Ok(Some(music))
    }

    pub fn get_list_music(&self, ids: Vec<MusicId>) -> Result<Vec<Music>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::list_music_in_conn(&conn, &ids)
    }

    /// Post-commit consumers need identity and resource observations from one snapshot.
    pub(crate) fn get_music_metadata_updates(&self, ids: &[MusicId]) -> Result<Vec<MusicMeta>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let snapshot = conn.unchecked_transaction()?;
        self.get_music_metadata_updates_in_conn(&snapshot, ids)
    }

    pub(in crate::db::sqlite_store) fn get_music_metadata_updates_in_conn(
        &self,
        conn: &Connection,
        ids: &[MusicId],
    ) -> Result<Vec<MusicMeta>> {
        let mut metas = Self::list_music_in_conn(conn, ids)?
            .into_iter()
            .map(|music| music.meta)
            .collect::<Vec<_>>();
        self.attach_resource_facts_in_conn(conn, &mut metas)?;
        Ok(metas)
    }

    fn list_music_in_conn(conn: &Connection, ids: &[MusicId]) -> Result<Vec<Music>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }

        let values = std::iter::repeat_n("(?, ?)", ids.len()).collect::<Vec<_>>().join(",");
        let sql = format!(
            "WITH requested(request_id, ordinal) AS (VALUES {values}) \
                 SELECT resolved.*, {content_digest} FROM requested \
                 JOIN music requested_music ON requested_music.id = requested.request_id \
                 LEFT JOIN music_identity_redirect identity ON identity.previous_id = requested_music.id \
                 JOIN music resolved ON resolved.id = COALESCE(identity.effective_id, requested_music.id) \
                 ORDER BY requested.ordinal",
            content_digest = content_digest_sql!("resolved.id")
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        let ordinals: Vec<i64> = (0..ids.len()).map(|index| index as i64).collect();
        let mut params: Vec<&dyn rusqlite::types::ToSql> = Vec::with_capacity(ids.len() * 2);
        for (index, id) in ids.iter().enumerate() {
            params.push(id as &dyn rusqlite::types::ToSql);
            params.push(&ordinals[index] as &dyn rusqlite::types::ToSql);
        }
        let result = stmt
            .query_map(params.as_slice(), row_to_full_music)?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        Ok(result)
    }

    #[cfg(test)]
    pub(crate) fn get_requested_and_resolved_music_scopes(
        &self,
        requested_music_ids: &[MusicId],
    ) -> Result<Vec<RequestedResolvedMusicScopeEntry>> {
        if requested_music_ids.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::get_requested_and_resolved_music_scopes_in_conn(&conn, requested_music_ids)
    }

    /// Qualification only: do not decode Music or materialize metadata/resource facts.
    pub(crate) fn is_public_exact_music(&self, id: &MusicId) -> Result<bool> {
        Ok(self.public_exact_music_qualification(std::slice::from_ref(id))?.get(id) == Some(&true))
    }

    /// One snapshot, bounded SQL batches, no catalog/resource materialization.
    /// Absent identities are omitted so advisory callers can preserve unknown.
    pub(crate) fn public_exact_music_qualification(&self, ids: &[MusicId]) -> Result<HashMap<MusicId, bool>> {
        let conn = self.query_connection("public_exact_music_scope")?;
        let snapshot = conn.unchecked_transaction()?;
        let library = Self::query_public_shared_library_members(&snapshot, ids)?;
        let lists = Self::query_direct_public_shared_musiclist_members(&snapshot, ids)?;
        let mut result = HashMap::new();
        for chunk in ids.chunks(SQLITE_BIND_LIMIT) {
            let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT m.id FROM music m LEFT JOIN music_identity_redirect r ON r.previous_id=m.id JOIN music effective ON effective.id=COALESCE(r.effective_id,m.id) WHERE m.id IN ({placeholders})"
            );
            let mut statement = snapshot.prepare_cached(&sql)?;
            let rows = statement.query_map(rusqlite::params_from_iter(chunk.iter()), |row| row.get::<_, MusicId>(0))?;
            for id in rows {
                let id = id?;
                let public = library.contains(&id) || lists.contains(&id);
                result.insert(id, public);
            }
        }
        Ok(result)
    }

    pub(crate) fn get_public_exact_music_scopes(
        &self,
        requested_music_ids: &[MusicId],
    ) -> Result<Vec<PublicExactMusicScopeEntry>> {
        if requested_music_ids.is_empty() {
            return Ok(Vec::new());
        }

        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let snapshot = conn.unchecked_transaction()?;
        let conn = &snapshot;
        let mut scopes = Self::get_requested_and_resolved_music_scopes_in_conn(&conn, requested_music_ids)?;
        let direct_members = Self::query_direct_public_shared_musiclist_members(&conn, requested_music_ids)?;
        let library_members = Self::query_public_shared_library_members(&conn, requested_music_ids)?;
        let projection = super::super::catalog::positions::Projection::read(
            conn,
            &self.auth_public_key.to_string(),
            requested_music_ids,
            None,
            &direct_members,
        )?;
        super::super::catalog::rows::project(
            conn,
            scopes.iter_mut().map(|scope| {
                let selected = projection.representative(&scope.requested_music_id, &scope.resolved_music.meta.id);
                (&mut scope.resolved_music.meta, selected)
            }),
        )?;

        scopes
            .into_iter()
            .map(|mut scope| {
                let (mut catalog_metadata, known_empty_groups) =
                    super::adoption::public_catalog_metadata(&conn, &scope.resolved_music)?;
                scope.resolved_music.meta.selection = None;
                catalog_metadata.meta.selection = None;
                // The complete key qualifies the requested locator, not a weak
                // legacy display redirect's target bytes.
                catalog_metadata.meta.content_key = scope.requested_music.meta.content_key.clone();
                let issuer = self.auth_public_key.to_string();
                catalog_metadata.meta.resource_facts =
                    super::super::resource::continuity::facts_in_conn(conn, &scope.requested_music_id, &issuer)?;
                catalog_metadata.meta.resource_scope_updates =
                    super::super::resource::continuity::scope_updates_in_conn(
                        conn,
                        &scope.requested_music_id,
                        &issuer,
                    )?;
                projection.apply(&scope.requested_music_id, &mut catalog_metadata.meta);
                Ok(PublicExactMusicScopeEntry {
                    is_direct_public_shared_musiclist_member: direct_members.contains(&scope.requested_music_id),
                    is_inside_public_shared_library_scope: library_members.contains(&scope.requested_music_id),
                    requested_music_id: scope.requested_music_id,
                    #[cfg(test)]
                    requested_music: scope.requested_music,
                    resolved_music: scope.resolved_music,
                    catalog_metadata,
                    known_empty_groups,
                })
            })
            .collect()
    }

    fn get_requested_and_resolved_music_scopes_in_conn(
        conn: &Connection,
        requested_music_ids: &[MusicId],
    ) -> Result<Vec<RequestedResolvedMusicScopeEntry>> {
        let requested_by_id = Self::query_music_rows_by_id(conn, requested_music_ids, SQLITE_BIND_LIMIT)?;

        let mut resolved_ids = Vec::new();
        let mut seen_resolved_ids = HashSet::new();
        for requested_music in requested_by_id.values() {
            let resolved_id = requested_music.resolved_id.clone();
            if seen_resolved_ids.insert(resolved_id.clone()) {
                resolved_ids.push(resolved_id);
            }
        }
        let resolved_by_id = Self::query_music_rows_by_id(conn, &resolved_ids, SQLITE_BIND_LIMIT)?;

        let mut scopes = Vec::with_capacity(requested_music_ids.len());
        for requested_music_id in requested_music_ids {
            let Some(requested_row) = requested_by_id.get(requested_music_id) else {
                continue;
            };
            let Some(resolved_row) = resolved_by_id.get(&requested_row.resolved_id) else {
                continue;
            };
            scopes.push(RequestedResolvedMusicScopeEntry {
                requested_music_id: requested_music_id.clone(),
                requested_music: requested_row.music.clone(),
                resolved_music: resolved_row.music.clone(),
            });
        }

        Ok(scopes)
    }

    fn query_public_shared_library_members(conn: &Connection, music_ids: &[MusicId]) -> Result<HashSet<MusicId>> {
        let mut members = HashSet::new();
        for chunk in music_ids.chunks(SQLITE_BIND_LIMIT) {
            let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "{PUBLIC_SHARED_SCOPE_CTE} \
                 SELECT music.id FROM music JOIN public_shared_music_rows scope ON scope.rowid = music.rowid \
                 WHERE music.id IN ({placeholders})"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| row.get(0))?;
            for row in rows {
                members.insert(row?);
            }
        }
        Ok(members)
    }

    pub(in crate::db::sqlite_store) fn query_direct_public_shared_musiclist_members(
        conn: &Connection,
        music_ids: &[MusicId],
    ) -> Result<HashSet<MusicId>> {
        let mut direct_members = HashSet::new();
        for chunk in music_ids.chunks(SQLITE_BIND_LIMIT) {
            let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT music.id FROM music \
                 WHERE music.id IN ({placeholders}) \
                   AND EXISTS (\
                       SELECT 1 FROM list_music \
                       JOIN music_list ON music_list.id = list_music.list_id \
                       WHERE list_music.music_id = music.id \
                         AND music_list.kind = 'collection' \
                         AND music_list.shared = 1 \
                         AND music_list.is_visible = 1 \
                         AND music_list.source_mode IS NULL \
                         AND music_list.source_data IS NULL\
                   )"
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| row.get(0))?;
            for row in rows {
                direct_members.insert(row?);
            }
        }
        Ok(direct_members)
    }

    fn query_music_rows_by_id(
        conn: &Connection,
        music_ids: &[MusicId],
        bind_limit: usize,
    ) -> Result<HashMap<MusicId, StoredMusicRow>> {
        let mut rows_by_id = HashMap::new();
        if music_ids.is_empty() {
            return Ok(rows_by_id);
        }

        for chunk in music_ids.chunks(bind_limit.max(1)) {
            let placeholders = std::iter::repeat_n("?", chunk.len()).collect::<Vec<_>>().join(",");
            let sql = format!(
                "SELECT m.*, {content_digest}, COALESCE(route.effective_id, m.id) AS resolved_music_id \
                FROM music m LEFT JOIN music_identity_redirect route ON route.previous_id = m.id \
                WHERE m.id IN ({placeholders})",
                content_digest = content_digest_sql!("m.id")
            );
            let mut stmt = conn.prepare_cached(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                Ok(StoredMusicRow {
                    music: row_to_full_music(row)?,
                    resolved_id: row.get("resolved_music_id")?,
                })
            })?;
            for row in rows {
                let music = row?;
                rows_by_id.insert(music.music.meta.id.clone(), music);
            }
        }

        Ok(rows_by_id)
    }

    /// 获取所有音乐的 ID 列表（轻量查询，仅读 id 列）
    pub fn get_all_music_ids(&self) -> Result<Vec<MusicId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let mut stmt = conn.prepare_cached("SELECT id FROM catalog_music ORDER BY id ASC")?;
        let ids = stmt.query_map([], |row| row.get(0))?.filter_map(|r| r.ok()).collect();
        Ok(ids)
    }

    /// Upsert single music；目录、资源与 alias 在同一事务提交。
    pub fn update_music(&self, music: Music) -> Result<Music> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::upsert_music_row(&tx, &music)?;
        super::super::catalog::positions::imported(&tx, &music, &self.auth_public_key.to_string())?;
        tx.commit()?;
        Ok(music)
    }

    /// 批量插入 Music 记录（单事务）
    pub fn batch_insert_music(&self, musics: Vec<Music>) -> Result<()> {
        if musics.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        self.batch_insert_music_in_tx(&tx, &musics)?;
        tx.commit()?;
        Ok(())
    }

    /// 在给定事务中批量插入音乐（不提交事务，由调用方控制）
    fn batch_insert_music_in_tx(&self, tx: &Connection, musics: &[Music]) -> Result<()> {
        let issuer = self.auth_public_key.to_string();
        for music in musics {
            Self::upsert_music_row(tx, music)?;
            super::super::catalog::positions::imported(tx, music, &issuer)?;
        }
        Ok(())
    }

    // Historical/raw-loss fixture helper. Production catalog removal is owned
    // by resource::removal; it never promotes a row from legacy metadata hashes.
    #[cfg(test)]
    pub(in super::super) fn delete_music_by_ids_in_tx(tx: &Transaction<'_>, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }

        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS _delete_ids (id TEXT PRIMARY KEY)")?;
        tx.execute("DELETE FROM _delete_ids", [])?;
        for chunk in ids.chunks(500) {
            let placeholders: String = chunk.iter().map(|_| "(?)").collect::<Vec<_>>().join(",");
            tx.execute(
                &format!("INSERT INTO _delete_ids (id) VALUES {}", placeholders),
                rusqlite::params_from_iter(chunk.iter()),
            )?;
        }

        for chunk in ids.chunks(500) {
            let mut pending_successor_promotions = Vec::new();
            for id in chunk {
                let hash_opt: Option<String> = tx
                    .query_row(
                        "SELECT hash FROM music WHERE id = ? AND canonical_id IS NULL AND hash != ''",
                        params![id],
                        |row| row.get(0),
                    )
                    .optional()?;

                if let Some(hash) = hash_opt {
                    let successor: Option<String> = tx
                        .query_row(
                            "SELECT id FROM music WHERE canonical_id = ?1 \
                                 AND id NOT IN (SELECT id FROM _delete_ids) \
                                 ORDER BY rowid LIMIT 1",
                            params![id],
                            |row| row.get(0),
                        )
                        .optional()?;

                    if let Some(successor_id) = successor {
                        Self::merge_or_move_music_lyrics_in_tx(
                            tx,
                            &MusicId::try_from(id.as_str())?,
                            &MusicId::try_from(successor_id.as_str())?,
                        )?;
                        tx.execute(
                            "UPDATE music SET canonical_id = ? WHERE canonical_id = ?",
                            params![&successor_id, id],
                        )?;
                        tx.execute(
                            "UPDATE list_music SET music_id = ? WHERE music_id = ?",
                            params![&successor_id, id],
                        )?;
                        pending_successor_promotions.push((id.clone(), successor_id.clone(), hash));
                    }
                }
            }

            let placeholders: String = chunk.iter().map(|_| "?").collect::<Vec<_>>().join(",");
            super::super::catalog::positions::remove(tx, &serde_json::to_value(chunk)?)?;
            tx.execute(
                &format!("DELETE FROM music WHERE id IN ({})", placeholders),
                rusqlite::params_from_iter(chunk.iter()),
            )?;

            for (deleted_id, successor_id, hash) in pending_successor_promotions {
                tx.execute(
                    "UPDATE music SET canonical_id = NULL WHERE id = ?",
                    params![&successor_id],
                )?;
                tracing::info!(
                    deleted_id = %deleted_id,
                    successor_id = %successor_id,
                    hash = %hash,
                    "主记录删除，从属记录晋升"
                );
            }
        }

        Ok(())
    }

    /// Remove raw fixture rows, including synthetic legacy canonical promotion.
    #[cfg(test)]
    pub fn delete_music_by_ids(&self, ids: &[String]) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;
        Self::delete_music_by_ids_in_tx(&tx, ids)?;
        tx.commit()?;
        Ok(())
    }
}
