use super::helpers::*;
use super::*;
use crate::db::sqlite_store::catalog::rows;
use crate::db::{MusiclistExportEntry, MusiclistExportSnapshot};
use lianyin_share::structs::music_list::MusicListId;

impl SqliteStore {
    pub(crate) fn get_musiclist_export_snapshot(&self, id: &MusicListId) -> Result<Option<MusiclistExportSnapshot>> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        let musiclist = tx
            .prepare_cached(
                "SELECT id, name FROM music_list \
                 WHERE id = ?1 AND is_visible = 1 AND kind = ?2",
            )?
            .query_row(params![id, kind_to_str(&ListKind::Collection)], |row| {
                Ok((row.get::<_, MusicListId>("id")?, row.get::<_, String>("name")?))
            })
            .optional()?;
        let Some((musiclist_id, musiclist_name)) = musiclist else {
            tx.commit()?;
            return Ok(None);
        };

        let entries = {
            // Resolve adopted display metadata, but export this member's own
            // registered file. The retained row path is only a preference
            // among its instances; a legacy redirect cannot supply a filename.
            let mut stmt = tx.prepare_cached(
                "SELECT lm.entry_id, lm.sort_order, COALESCE(\
                    (SELECT resource.local_path FROM music_resource_instance resource \
                     WHERE resource.music_id = lm.music_id AND resource.local_path = requested.local_path), \
                    (SELECT resource.local_path FROM music_resource_instance resource \
                     WHERE resource.music_id = lm.music_id ORDER BY resource.id LIMIT 1)\
                 ) AS local_path, m.title \
                 FROM list_music lm \
                 LEFT JOIN music requested ON requested.id = lm.music_id \
                 LEFT JOIN music_identity_redirect identity ON identity.previous_id = lm.music_id \
                 LEFT JOIN music m ON m.id = COALESCE(identity.effective_id, lm.music_id) \
                 WHERE lm.list_id = ?1 \
                 ORDER BY lm.sort_order ASC, lm.entry_id ASC",
            )?;
            stmt.query_map(params![&musiclist_id], |row| {
                Ok(MusiclistExportEntry {
                    entry_id: row.get("entry_id")?,
                    sort_order: row.get("sort_order")?,
                    local_path: row.get("local_path")?,
                    title: row.get("title")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
        };

        tx.commit()?;
        Ok(Some(MusiclistExportSnapshot {
            musiclist_id,
            musiclist_name,
            entries,
        }))
    }

    pub fn get_all_playlist_tracks(&self, playlist_id: &str) -> Result<Vec<PlaylistTrackEntry>> {
        Ok(self.query_playlist_tracks(playlist_id, 0, u32::MAX)?.items)
    }

    /// Queue sorting keeps occurrences even when optional display metadata is absent.
    /// Existing Collection sorting continues to use its original track query.
    pub(in crate::db::sqlite_store) fn sorted_queue_entry_ids_in_conn(
        conn: &Connection,
        queue_id: &str,
        sort_field: &SortField,
        sort_order: &SortOrder,
    ) -> Result<Vec<MusicListEntryId>> {
        let order_clause = row_order_clause(Columns::Track, sort_field, sort_order);
        let edition = rows::edition_join("lm.member_id");
        let sql = format!(
            "SELECT lm.entry_id FROM catalog_list_entry lm \
             LEFT JOIN music m ON m.id=lm.effective_id \
             {edition} \
             WHERE lm.list_id = ?1 \
             ORDER BY (m.id IS NULL) ASC, {order_clause}, lm.sort_order ASC, lm.entry_id ASC"
        );
        conn.prepare_cached(&sql)?
            .query_map([queue_id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn query_playlist_tracks_for_sort(
        &self,
        playlist_id: &str,
        sort_field: &SortField,
        sort_order: &SortOrder,
    ) -> Result<Vec<PlaylistTrackEntry>> {
        if *sort_field == SortField::FileModified {
            return Err(anyhow!("playlist sort is not supported: FileModified"));
        }
        if *sort_field == SortField::SortOrder {
            return self.get_all_playlist_tracks(playlist_id);
        }

        let order_clause = row_order_clause(Columns::Track, sort_field, sort_order);
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Ok(self
            .list_page(
                &conn,
                playlist_id,
                0,
                u32::MAX,
                &format!("ORDER BY {order_clause}, lm.sort_order,lm.entry_id"),
            )?
            .items)
    }

    pub fn query_playlist_tracks(&self, playlist_id: &str, offset: u32, limit: u32) -> Result<GetPlaylistTracksReturn> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        self.list_page(&conn, playlist_id, offset, limit, "ORDER BY lm.sort_order, lm.entry_id")
    }

    pub(super) fn local_favorites(&self, id: &str) -> bool {
        id.strip_suffix(":Favorites")
            .is_some_and(|issuer| issuer == self.auth_public_key.to_string())
    }

    pub(in crate::db::sqlite_store) fn list_view(&self, id: &str) -> &'static str {
        if self.local_favorites(id) {
            "catalog_liked_track"
        } else {
            "catalog_list_entry"
        }
    }

    fn list_page(
        &self,
        conn: &Connection,
        playlist_id: &str,
        offset: u32,
        limit: u32,
        order: &str,
    ) -> Result<GetPlaylistTracksReturn> {
        let relation = self.list_view(playlist_id);
        let edition = rows::edition_join("lm.member_id");
        let sql = format!(
            "SELECT {META_COLUMNS_M}, lm.entry_id,lm.sort_order,lm.music_id AS entry_music_id,lm.member_id
             FROM {relation} lm JOIN music m ON m.id=lm.effective_id
             {edition}
             WHERE lm.list_id=?1 {order} LIMIT ?2 OFFSET ?3"
        );
        let mut records = conn
            .prepare_cached(&sql)?
            .query_map(params![playlist_id, limit, offset], |r| {
                Ok((row_to_playlist_track_entry(r)?, r.get::<_, Option<i64>>("member_id")?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows::project(conn, records.iter_mut().map(|(e, id)| (&mut e.music, *id)))?;
        let items = records.into_iter().map(|(e, _)| e).collect();
        let total: i64 = conn
            .prepare_cached(&format!("SELECT COUNT(*) FROM {relation} WHERE list_id=?1"))?
            .query_row([playlist_id], |row| row.get(0))?;
        Ok(GetPlaylistTracksReturn {
            has_more: u64::from(offset).saturating_add(u64::from(limit)) < total as u64,
            items,
            total: total as u64,
            resolved_view: Default::default(),
            working_order: None,
            queue_playback_state: None,
            editable_authority: None,
        })
    }

    pub fn get_playlist_track_index(
        &self,
        playlist_id: &str,
        entry_id: &MusicListEntryId,
    ) -> Result<GetPlaylistTrackIndexReturn> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let relation = self.list_view(playlist_id);
        let index = conn
            .prepare_cached(&format!(
                "SELECT (SELECT COUNT(*) FROM {relation} lm
              WHERE lm.list_id=?1 AND (lm.sort_order,lm.entry_id)<(target.sort_order,target.entry_id))
             FROM {relation} target WHERE target.list_id=?1 AND target.entry_id=?2"
            ))?
            .query_row(params![playlist_id, entry_id], |row| row.get::<_, i64>(0))
            .optional()?
            .map(|value| value as u64);
        Ok(GetPlaylistTrackIndexReturn {
            index,
            resolved_view: Default::default(),
        })
    }

    // ========== 曲目查询 ==========

    /// 查询列表曲目（OFFSET 分页，支持可选排序）
    ///
    /// 按 `source_type` 分发：
    /// - `Explicit` / 远端库快照：从 `list_music` junction 表 JOIN 查询
    /// - `Library` / `Album` / `Artist` / `AllSongs`：直接在 `music` 表上按 source filter 动态查询
    pub fn query_list_tracks(
        &self,
        list_id: &str,
        offset: u32,
        limit: u32,
        sort_by: Option<&SortField>,
        sort_order: Option<&SortOrder>,
    ) -> Result<PaginatedMusics> {
        if sort_by.is_some_and(|field| *field == SortField::FileModified) {
            return Err(anyhow!("list tracks sort is not supported: FileModified"));
        }
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;

        let list: MusicList = conn
            .prepare_cached("SELECT * FROM music_list WHERE id = ?")?
            .query_row(params![list_id], row_to_music_list)
            .optional()?
            .ok_or_else(|| anyhow!("MusicList not found: {list_id}"))?;
        if !musiclist_detail_read_allowed(&list)? {
            return Err(anyhow!("MusicList not found: {list_id}"));
        }

        if list.kind == ListKind::Queue {
            let page = self.list_page(&conn, list_id, offset, limit, "ORDER BY lm.sort_order,lm.entry_id")?;
            return Ok(PaginatedMusics {
                items: page.items.into_iter().map(|entry| entry.music).collect(),
                total: page.total,
                display_total: None,
                next_cursor: None,
                has_more: page.has_more,
            });
        }

        match list.source_type {
            SourceType::Explicit
            | SourceType::RemoteLibraryBrowseMirror
            | SourceType::RemoteLibraryWorkspaceSnapshot
            | SourceType::RemoteMusiclistSnapshot => {
                let effective_field = sort_by.unwrap_or(&list.sort_by);
                let effective_order = sort_order.unwrap_or(&list.sort_order);
                let order_clause = match effective_field {
                    SortField::SortOrder => {
                        let dir = sort_order_sql(effective_order);
                        format!("ORDER BY lm.sort_order {dir}")
                    }
                    _ => format!(
                        "ORDER BY {}",
                        row_order_clause(Columns::Track, effective_field, effective_order)
                    ),
                };

                let page = self.list_page(&conn, list_id, offset, limit, &format!("{order_clause},lm.entry_id"))?;
                Ok(PaginatedMusics {
                    items: page.items.into_iter().map(|e| e.music).collect(),
                    total: page.total,
                    display_total: None,
                    next_cursor: None,
                    has_more: page.has_more,
                })
            }
            SourceType::Library | SourceType::Album | SourceType::Artist | SourceType::AllSongs => {
                let (where_clause, param_values) = source_where_clause(&list);
                let next_idx = param_values.len() + 1;
                let limit_ph = next_idx;
                let offset_ph = next_idx + 1;

                // 排序：优先使用 caller 传入，否则取 list 自身
                let effective_field = sort_by.unwrap_or(&list.sort_by);
                let effective_order = sort_order.unwrap_or(&list.sort_order);
                let order_clause = row_order_clause(Columns::Bare, effective_field, effective_order);

                let sql = format!(
                    "SELECT {META_COLUMNS} FROM catalog_music m \
                     WHERE {where_clause} \
                     ORDER BY {order_clause} \
                     LIMIT ?{limit_ph} OFFSET ?{offset_ph}"
                );
                let mut sql_params: Vec<Box<dyn rusqlite::types::ToSql>> = param_values
                    .into_iter()
                    .map(|v| Box::new(v) as Box<dyn rusqlite::types::ToSql>)
                    .collect();
                sql_params.push(Box::new(limit as i64));
                sql_params.push(Box::new(offset as i64));
                let sql_param_refs: Vec<&dyn rusqlite::types::ToSql> = sql_params.iter().map(|v| v.as_ref()).collect();

                let mut stmt = conn.prepare_cached(&sql)?;
                let items: Vec<MusicMeta> = stmt
                    .query_map(sql_param_refs.as_slice(), row_to_music_meta)?
                    .filter_map(|r| r.ok())
                    .collect();

                let count_sql = format!("SELECT COUNT(*) FROM catalog_music m WHERE {where_clause}");
                let count_params: Vec<Box<dyn rusqlite::types::ToSql>> = source_where_clause(&list)
                    .1
                    .into_iter()
                    .map(|v| Box::new(v) as Box<dyn rusqlite::types::ToSql>)
                    .collect();
                let count_param_refs: Vec<&dyn rusqlite::types::ToSql> =
                    count_params.iter().map(|v| v.as_ref()).collect();
                let total: i64 = conn
                    .prepare_cached(&count_sql)?
                    .query_row(count_param_refs.as_slice(), |row| row.get(0))?;

                let has_more = (offset + limit) < total as u32;
                Ok(PaginatedMusics {
                    items,
                    total: total as u64,
                    display_total: None,
                    next_cursor: None,
                    has_more,
                })
            }
        }
    }

    /// 查询专辑曲目（无分页，按 disc_number + track_number 排序）
    /// 当 album_artist 为空字符串时，仅按 album 过滤
    pub fn query_album_tracks(&self, album: &str, album_artist: &str) -> Result<Vec<MusicMeta>> {
        self.catalog_complete_tracks("release", album, (!album_artist.is_empty()).then_some(album_artist))
    }

    /// 查询艺术家全部曲目，复用目录对象分组及曲序。
    pub fn query_artist_tracks(&self, artist: &str) -> Result<Vec<MusicMeta>> {
        self.catalog_complete_tracks("artist", artist, None)
    }

    // ========== Zone 导航查询 ==========

    /// 顺序 next_track：根据 source_type 构造 SQL，LIMIT 1
    pub fn query_next_track(&self, list: &MusicList, cursor: &PlayCursor) -> Result<Option<(MusicMeta, PlayCursor)>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::nav_track(&conn, list, cursor, true)
    }

    /// 顺序 prev_track
    pub fn query_prev_track(&self, list: &MusicList, cursor: &PlayCursor) -> Result<Option<(MusicMeta, PlayCursor)>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Self::nav_track(&conn, list, cursor, false)
    }

    /// 获取列表第一首曲目（用于 Repeat 模式回绕）
    pub fn query_first_track(&self, list: &MusicList) -> Result<Option<(MusicMeta, PlayCursor)>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        match list.source_type {
            SourceType::Explicit
            | SourceType::RemoteLibraryBrowseMirror
            | SourceType::RemoteLibraryWorkspaceSnapshot
            | SourceType::RemoteMusiclistSnapshot => {
                let sql = format!(
                    "SELECT {META_COLUMNS_M}, lm.entry_id, lm.sort_order FROM list_music lm \
                     LEFT JOIN music_identity_redirect identity ON identity.previous_id = lm.music_id \
             JOIN music m ON m.id = COALESCE(identity.effective_id, lm.music_id) \
                     WHERE lm.list_id = ?1 \
                     ORDER BY lm.sort_order ASC LIMIT 1"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                stmt.query_row(params![&list.id], |row| {
                    let meta = row_to_music_meta(row)?;
                    let entry_id: MusicListEntryId = row.get("entry_id")?;
                    Ok((meta, PlayCursor::ExplicitEntry { entry_id }))
                })
                .optional()
                .map_err(Into::into)
            }
            _ => {
                let (where_clause, param_values) = source_where_clause(list);
                let order_clause = row_order_clause(Columns::Bare, &list.sort_by, &list.sort_order);
                let sql = format!(
                    "SELECT {META_COLUMNS} FROM catalog_music m WHERE {where_clause} \
                     ORDER BY {order_clause} LIMIT 1"
                );
                let mut stmt = conn.prepare_cached(&sql)?;
                let params: Vec<&dyn rusqlite::types::ToSql> =
                    param_values.iter().map(|v| v as &dyn rusqlite::types::ToSql).collect();
                stmt.query_row(params.as_slice(), |row| {
                    let meta = row_to_music_meta(row)?;
                    let cursor = keyset_cursor_from_meta(&meta, &list.sort_by)?;
                    Ok((meta, PlayCursor::Keyset(cursor)))
                })
                .optional()
                .map_err(Into::into)
            }
        }
    }

    /// 内部统一导航（forward=true → next, forward=false → prev）
    fn nav_track(
        conn: &Connection,
        list: &MusicList,
        cursor: &PlayCursor,
        forward: bool,
    ) -> Result<Option<(MusicMeta, PlayCursor)>> {
        match list.source_type {
            SourceType::Explicit
            | SourceType::RemoteLibraryBrowseMirror
            | SourceType::RemoteLibraryWorkspaceSnapshot
            | SourceType::RemoteMusiclistSnapshot => Self::nav_explicit(conn, list, cursor, forward),
            _ => Self::nav_dynamic(conn, list, cursor, forward),
        }
    }

    fn nav_explicit(
        conn: &Connection,
        list: &MusicList,
        cursor: &PlayCursor,
        forward: bool,
    ) -> Result<Option<(MusicMeta, PlayCursor)>> {
        let entry_id = match cursor {
            PlayCursor::ExplicitEntry { entry_id } => entry_id,
            PlayCursor::Keyset(_) => return Ok(None),
        };

        let (cmp, dir) = if forward { (">", "ASC") } else { ("<", "DESC") };
        let sql = format!(
            "SELECT {META_COLUMNS_M}, lm.entry_id, lm.sort_order FROM list_music lm \
             LEFT JOIN music_identity_redirect identity ON identity.previous_id = lm.music_id \
             JOIN music m ON m.id = COALESCE(identity.effective_id, lm.music_id) \
             WHERE lm.list_id = ?1 AND lm.sort_order {cmp} (\
                 SELECT current.sort_order FROM list_music current WHERE current.list_id = ?1 AND current.entry_id = ?2\
             ) \
             ORDER BY lm.sort_order {dir} LIMIT 1"
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        stmt.query_row(params![&list.id, entry_id], |row| {
            let meta = row_to_music_meta(row)?;
            let next_entry_id: MusicListEntryId = row.get("entry_id")?;
            Ok((
                meta,
                PlayCursor::ExplicitEntry {
                    entry_id: next_entry_id,
                },
            ))
        })
        .optional()
        .map_err(Into::into)
    }

    fn nav_dynamic(
        conn: &Connection,
        list: &MusicList,
        cursor: &PlayCursor,
        forward: bool,
    ) -> Result<Option<(MusicMeta, PlayCursor)>> {
        let keyset = match cursor {
            PlayCursor::Keyset(c) => c,
            PlayCursor::ExplicitEntry { .. } => {
                return Ok(None);
            }
        };

        let (where_clause, mut param_values) = source_where_clause(list);
        let sort_value_expr = row_sort_value_expr(Columns::Bare, &list.sort_by);
        let order_clause = row_order_clause(Columns::Bare, &list.sort_by, &list.sort_order);

        let (cmp_primary, cmp_secondary) = if forward {
            match list.sort_order {
                SortOrder::Asc => (">", ">"),
                SortOrder::Desc => ("<", "<"),
            }
        } else {
            match list.sort_order {
                SortOrder::Asc => ("<", "<"),
                SortOrder::Desc => (">", ">"),
            }
        };

        // Add cursor params
        param_values.push(keyset.sort_value.clone());
        param_values.push(keyset.sort_value.clone());
        param_values.push(keyset.id.to_string());

        let n = param_values.len();
        let sql = format!(
            "SELECT {META_COLUMNS} FROM catalog_music m \
             WHERE {where_clause} AND ({sort_value_expr} {cmp_primary} ?{sv1} OR ({sort_value_expr} = ?{sv2} AND id {cmp_secondary} ?{id})) \
             ORDER BY {order_clause} LIMIT 1",
            sv1 = n - 2,
            sv2 = n - 1,
            id = n,
        );

        let mut stmt = conn.prepare_cached(&sql)?;
        let params: Vec<&dyn rusqlite::types::ToSql> =
            param_values.iter().map(|v| v as &dyn rusqlite::types::ToSql).collect();

        stmt.query_row(params.as_slice(), |row| {
            let meta = row_to_music_meta(row)?;
            let cursor = keyset_cursor_from_meta(&meta, &list.sort_by)?;
            Ok((meta, PlayCursor::Keyset(cursor)))
        })
        .optional()
        .map_err(Into::into)
    }

    // ========== 随机播放采样 ==========

    /// 随机采样 music_ids（排除 played_set，利用 random_rank 索引）
    pub fn sample_random_tracks(
        &self,
        list: &MusicList,
        played_set: &HashSet<MusicId>,
        batch_size: u32,
    ) -> Result<Vec<MusicId>> {
        let mut conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let tx = conn.transaction()?;

        // 同步 played_set 到临时表
        tx.execute_batch("CREATE TEMP TABLE IF NOT EXISTS shuffle_played (id TEXT PRIMARY KEY)")?;
        tx.execute("DELETE FROM temp.shuffle_played", [])?;

        if !played_set.is_empty() {
            for id in played_set {
                tx.execute("INSERT OR IGNORE INTO temp.shuffle_played (id) VALUES (?)", params![id])?;
            }
        }

        let (where_clause, param_values) = source_where_clause(list);

        // 随机起始位置
        let start_rank: i64 = rand::random::<i64>().abs();

        // 从 start_rank 向上采样
        let ids = {
            let sql = format!(
                "SELECT id FROM catalog_music m \
                 WHERE {where_clause} \
                 AND random_rank > ?{rank_pos} \
                 AND id NOT IN (SELECT id FROM temp.shuffle_played) \
                 ORDER BY random_rank ASC \
                 LIMIT ?{limit_pos}",
                rank_pos = param_values.len() + 1,
                limit_pos = param_values.len() + 2,
            );

            let mut all_params: Vec<String> = param_values.clone();
            all_params.push(start_rank.to_string());
            all_params.push(batch_size.to_string());

            let mut stmt = tx.prepare(&sql)?;
            let params: Vec<&dyn rusqlite::types::ToSql> =
                all_params.iter().map(|v| v as &dyn rusqlite::types::ToSql).collect();

            stmt.query_map(params.as_slice(), |row| row.get(0))?
                .filter_map(|r| r.ok())
                .collect::<Vec<MusicId>>()
        };

        // Wrap around 补足
        let mut ids = ids;
        if (ids.len() as u32) < batch_size {
            let remaining = batch_size - ids.len() as u32;
            let sql = format!(
                "SELECT id FROM catalog_music m \
                 WHERE {where_clause} \
                 AND random_rank <= ?{rank_pos} \
                 AND id NOT IN (SELECT id FROM temp.shuffle_played) \
                 ORDER BY random_rank ASC \
                 LIMIT ?{limit_pos}",
                rank_pos = param_values.len() + 1,
                limit_pos = param_values.len() + 2,
            );

            let mut wrap_params: Vec<String> = param_values;
            wrap_params.push(start_rank.to_string());
            wrap_params.push(remaining.to_string());

            let mut stmt2 = tx.prepare(&sql)?;
            let params2: Vec<&dyn rusqlite::types::ToSql> =
                wrap_params.iter().map(|v| v as &dyn rusqlite::types::ToSql).collect();

            let more: Vec<MusicId> = stmt2
                .query_map(params2.as_slice(), |row| row.get(0))?
                .filter_map(|r| r.ok())
                .collect();
            ids.extend(more);
        }

        tx.commit()?;

        // Fisher-Yates 洗牌
        use rand::seq::SliceRandom;
        let mut rng = rand::rng();
        ids.shuffle(&mut rng);

        Ok(ids)
    }
}
