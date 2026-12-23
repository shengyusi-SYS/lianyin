use super::search::checked_total_count;
use super::*;
use crate::db::MusicScanIndexEntry;
use crate::db::sqlite_store::resource::LOCAL_RESOURCE_SCOPE;
use crate::db::sqlite_store::{CatalogRange, catalog::rows};
use lianyin_share::structs::music::CatalogTrackRef;
use lianyin_share::structs::resource::{ResourceFileVersion, ResourceObservation};

const SCAN_INDEX_COLUMNS: &str = "r.music_id, r.local_path, r.library_id, r.observed_size, \
    COALESCE(r.modified_ns / 1000000000, m.last_modified) AS last_modified, \
    r.id AS instance_id, r.observation_revision, r.modified_ns";

fn row_to_scan_index_entry(row: &Row<'_>) -> rusqlite::Result<MusicScanIndexEntry> {
    let size = row.get::<_, i64>("observed_size")? as u64;
    let modified_ns = row.get::<_, Option<i64>>("modified_ns")?.map(|ns| ns as u64);
    Ok(MusicScanIndexEntry {
        music_id: row.get("music_id")?,
        last_modified: row.get::<_, i64>("last_modified")?.max(0) as u64,
        library_id: row.get("library_id")?,
        size,
        observation: ResourceObservation {
            instance_id: row.get("instance_id")?,
            revision: row.get::<_, i64>("observation_revision")? as u64,
            file_version: ResourceFileVersion { size, modified_ns },
        },
    })
}

/// The page and the queue select the same visible occurrence for each hit.
fn catalog_selection(
    scope: rows::Scope<'_>,
    public: bool,
    include_total: bool,
    filter: &str,
) -> (String, Vec<rusqlite::types::Value>) {
    let mut values: Vec<rusqlite::types::Value> = scope.library().map(|s| s.to_owned().into()).into_iter().collect();
    if filter.is_empty() {
        return (scope.projection(public, include_total), values);
    }
    let Some(query) = crate::search::query::FuzzyQuery::new(filter) else {
        return (
            "WITH visible(music_rowid,member_id) AS (SELECT NULL,NULL WHERE 0)".into(),
            Vec::new(),
        );
    };
    values.push(query.matches.into());
    let index = values.len();
    let hits = format!(
        "hits(id,edition_id,tier,score) AS MATERIALIZED (
        SELECT m.id,NULL,0,0 FROM music_fts CROSS JOIN music m ON m.rowid=music_fts.rowid
          WHERE music_fts MATCH ?{index} AND m.queue_only=0
        UNION ALL SELECT p.music_id,p.id,0,0 FROM catalog_edition_fts
          CROSS JOIN catalog_position_member p ON p.id=catalog_edition_fts.rowid
          WHERE catalog_edition_fts MATCH ?{index})"
    );
    let prefix = super::search::matched_tracks(scope, public, &hits);
    let cte = format!(
        "{prefix}, visible AS (
        SELECT m.rowid AS music_rowid,r.member_id FROM matched r CROSS JOIN music m ON m.id=r.music_id
        WHERE r.n=1 AND m.queue_only=0)"
    );
    (cte, values)
}

/// Both modes read the cursor from the actual ordered keys, before projecting
/// display tags. A public page has no local member handles.
fn library_page(
    conn: &Connection,
    scope: rows::Scope<'_>,
    public: bool,
    cursor: Option<&MusicCursor>,
    limit: u32,
    sort_by: &SortField,
    sort_order: &SortOrder,
    include_total: bool,
    filter: &str,
) -> Result<PaginatedMusics> {
    let columns = if public { Columns::File } else { Columns::Track };
    let edition = rows::edition_join("t.member_id");
    let order = row_order_clause(columns, sort_by, sort_order);
    let sort = row_sort_value_expr(columns, sort_by);
    let dir = if matches!(sort_order, SortOrder::Asc) {
        "ASC"
    } else {
        "DESC"
    };
    let (cte, mut values) = catalog_selection(scope, public, include_total, filter);
    let selection_args = values.len();
    let after = cursor
        .map(|c| row_cursor_bound(columns, sort_by, sort_order, c, &mut values))
        .unwrap_or_default();
    values.push(i64::from(limit.saturating_add(1)).into());
    let count = if include_total {
        "(SELECT COUNT(*) FROM visible)"
    } else {
        "0"
    };
    let sql = format!(
        "{cte} SELECT {META_COLUMNS_M}, {sort} AS __sort_value,t.member_id,{count} AS result_count
         FROM visible t CROSS JOIN music m ON m.rowid=t.music_rowid {edition} {after}
         ORDER BY {order},COALESCE(t.member_id,0) {dir} LIMIT ?{}",
        values.len()
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut records = stmt.query(rusqlite::params_from_iter(&values))?;
    let mut total = None;
    let mut items = Vec::new();
    let mut next_cursor = None;
    let mut has_more = false;
    while let Some(row) = records.next()? {
        if total.is_none() {
            total = Some(row.get::<_, i64>("result_count")?);
        }
        if items.len() == limit as usize {
            has_more = true;
            break;
        }
        let meta = row_to_music_meta(row)?;
        let member_id = row.get::<_, Option<i64>>("member_id")?;
        if items.len() + 1 == limit as usize {
            next_cursor = Some(MusicCursor {
                sort_value: row.get("__sort_value")?,
                id: meta.id.clone(),
                member_id: if public { None } else { member_id },
            });
        }
        items.push((meta, member_id));
    }
    drop(records);
    // An exhausted continuation can be empty even when the scope isn't.
    let total = match total {
        Some(n) => n,
        None if include_total && cursor.is_some() => conn
            .prepare_cached(&format!("{cte} SELECT COUNT(*) FROM visible"))?
            .query_row(rusqlite::params_from_iter(&values[..selection_args]), |row| row.get(0))?,
        None => 0,
    };
    rows::project(conn, items.iter_mut().map(|(m, id)| (m, *id)))?;
    Ok(PaginatedMusics {
        items: items.into_iter().map(|(m, _)| m).collect(),
        total: checked_total_count(total)?,
        display_total: None,
        next_cursor: if has_more { next_cursor } else { None },
        has_more,
    })
}

impl SqliteStore {
    /// Adopted artwork in the requested library scope, including redirected members.
    pub(crate) fn library_cover_references(
        &self,
        library_id: &str,
        descendants: bool,
    ) -> Result<Vec<(MusicId, String)>> {
        let conn = self.query_connection("library_cover_references")?;
        let mut query = conn.prepare_cached(
            "WITH RECURSIVE selected_scope(id) AS (\
                SELECT id FROM library WHERE id=?1 UNION ALL \
                SELECT l.id FROM library l JOIN selected_scope parent ON l.parent_id=parent.id WHERE ?2\
             ), scoped_ids(id) AS (\
                SELECT DISTINCT COALESCE(route.effective_id,s.music_id) FROM catalog_library_scope s \
                LEFT JOIN music_identity_redirect route ON route.previous_id=s.music_id \
                WHERE s.library_id IN (SELECT id FROM selected_scope)\
             ), scoped AS (\
                SELECT m.id,m.cover_hash,m.album_cover_hash FROM catalog_music m \
                JOIN scoped_ids scope ON scope.id=m.id\
             ) SELECT id,cover_hash FROM scoped WHERE cover_hash<>'' \
             UNION SELECT id,album_cover_hash FROM scoped WHERE album_cover_hash<>''",
        )?;
        query
            .query_map(params![library_id, descendants], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    /// 库内曲目 keyset 分页查询
    pub fn query_library_musics(
        &self,
        library_id: &str,
        cursor: Option<&MusicCursor>,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
        range: impl Into<CatalogRange>,
        include_total: bool,
    ) -> Result<PaginatedMusics> {
        self.scoped_catalog_page(
            rows::Scope::new(library_id, range.into()),
            cursor,
            limit,
            sort_by,
            sort_order,
            include_total,
            "",
        )
    }

    pub(crate) fn catalog_page(
        &self,
        query: &lianyin_share::structs::query::GetLibraryMusicsQuery,
        filter: &str,
    ) -> Result<PaginatedMusics> {
        self.scoped_catalog_page(
            rows::Scope::new(&query.library_id, CatalogRange::new(query.personal, query.has_file)),
            query.cursor.as_ref(),
            query.limit,
            &query.sort_by,
            &query.sort_order,
            query.include_total,
            filter,
        )
    }

    fn scoped_catalog_page(
        &self,
        scope: rows::Scope<'_>,
        cursor: Option<&MusicCursor>,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
        include_total: bool,
        filter: &str,
    ) -> Result<PaginatedMusics> {
        let conn = self.query_connection("query_library_musics")?;
        let snapshot = conn.unchecked_transaction()?;
        let mut page = library_page(
            &snapshot,
            scope,
            false,
            cursor,
            limit,
            sort_by,
            sort_order,
            include_total,
            filter,
        )?;
        self.attach_resource_facts_in_conn(&snapshot, &mut page.items)?;
        Ok(page)
    }

    /// 远端库内曲目 keyset 分页查询，按资源所属库返回公开目录，分页与总量使用同一集合。
    pub fn query_public_shared_library_musics(
        &self,
        library_id: &str,
        cursor: Option<&MusicCursor>,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
        _has_file: bool,
        include_total: bool,
    ) -> Result<PaginatedMusics> {
        if matches!(sort_by, SortField::FileModified) {
            return Err(anyhow!(
                "file modification time sort is not available for public library queries"
            ));
        }
        let conn = self.query_connection("query_public_shared_library_musics")?;
        let snapshot = conn.unchecked_transaction()?;
        let mut page = library_page(
            &snapshot,
            rows::Scope::Library(library_id),
            true,
            cursor,
            limit,
            sort_by,
            sort_order,
            include_total,
            "",
        )?;
        for meta in &mut page.items {
            super::adoption::project_public_meta(&snapshot, meta)?;
            meta.selection = None; // The manifest includes every granted origin for this file.
        }
        self.attach_public_facts(&snapshot, &mut page.items, Some(library_id))?;
        Ok(page)
    }

    /// Snapshot observations and new-path guards under one SQLite barrier.
    pub(crate) fn get_music_scan_page(&self, paths: &[String]) -> Result<crate::db::MusicScanPage> {
        let paths: Vec<_> = paths
            .iter()
            .map(|path| lianyin_share::normalize_path_string(path))
            .collect();
        let conn = self.query_connection("get_music_scan_page")?;
        let existing = Self::music_scan_page_entries(&conn, &paths)?;
        let new_paths = paths
            .into_iter()
            .filter(|path| !existing.contains_key(path))
            .map(|path| {
                let guard = self.scan_path_guard(&path);
                (path, guard)
            })
            .collect();
        Ok(crate::db::MusicScanPage { existing, new_paths })
    }

    fn music_scan_page_entries(conn: &Connection, paths: &[String]) -> Result<HashMap<String, MusicScanIndexEntry>> {
        if paths.is_empty() {
            return Ok(HashMap::new());
        }
        let paths = serde_json::to_string(paths)?;
        let mut stmt = conn.prepare_cached(&format!(
            "SELECT {SCAN_INDEX_COLUMNS} FROM json_each(?1) requested \
             CROSS JOIN music_resource_instance r ON r.local_path = requested.value JOIN music m ON m.id = r.music_id"
        ))?;
        stmt.query_map([paths], |row| {
            Ok((row.get("local_path")?, row_to_scan_index_entry(row)?))
        })?
        .collect::<rusqlite::Result<HashMap<_, _>>>()
        .map_err(Into::into)
    }

    pub(crate) fn find_audio_for_sidecar(&self, sidecar: &Path) -> Result<Vec<(MusicId, Option<String>)>> {
        let conn = self.query_connection("find_audio_for_sidecar")?;
        let stem = lianyin_share::normalize_path(&sidecar.with_extension(""));
        let mut statement = conn.prepare_cached(
            "SELECT music_id, library_id FROM music_resource_instance \
             WHERE local_path >= ?1 AND local_path < ?2 AND source_retired=0 \
             AND availability IN ('unknown','available') AND music_id IS NOT NULL \
             AND instr(substr(local_path,length(?1)+1),'/')=0 AND instr(substr(local_path,length(?1)+1),'.')=0",
        )?;
        statement
            .query_map(params![format!("{stem}."), format!("{stem}/")], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<rusqlite::Result<_>>()
            .map_err(Into::into)
    }

    #[cfg(test)]
    pub(crate) fn find_music_scan_entry_by_local_path(&self, local_path: &Path) -> Result<Option<MusicScanIndexEntry>> {
        let conn = self.query_connection("find_music_scan_entry_by_local_path")?;
        let normalized_local_path = lianyin_share::normalize_path(local_path);
        conn.prepare_cached(&format!("SELECT {SCAN_INDEX_COLUMNS} FROM music_resource_instance r JOIN music m ON m.id = r.music_id WHERE r.local_path = ?1"))?
            .query_row(params![normalized_local_path], row_to_scan_index_entry)
            .optional()
            .map_err(Into::into)
    }

    /// 专辑列表查询（按当前范围内发行对象分页）
    pub fn query_albums(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
        range: impl Into<CatalogRange>,
        sort_by: &AlbumSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedAlbums> {
        let range = range.into();
        let conn = self.query_connection("query_albums")?;
        super::super::catalog::query::albums(
            &conn,
            &lianyin_share::structs::query::CatalogViewScope {
                personal: range == CatalogRange::Personal,
                endpoint_id: None,
                library_id: library_id.into(),
                has_file: range == CatalogRange::Direct,
            },
            false,
            None,
            None,
            offset,
            limit,
            sort_by,
            sort_order,
        )
    }

    /// 远端库内专辑聚合，仅聚合 public shared local scope 内的 requested/resolved 行。
    pub fn query_public_shared_library_albums(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
        _has_file: bool,
        sort_by: &AlbumSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedAlbums> {
        let conn = self.query_connection("query_public_shared_library_albums")?;
        super::super::catalog::query::albums(
            &conn,
            &lianyin_share::structs::query::CatalogViewScope {
                personal: false,
                endpoint_id: None,
                library_id: library_id.into(),
                has_file: false,
            },
            true,
            None,
            None,
            offset,
            limit,
            sort_by,
            sort_order,
        )
    }

    /// 艺术家列表查询（按当前范围内艺术家对象分页）
    pub fn query_artists(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
        range: impl Into<CatalogRange>,
        sort_by: &ArtistSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedArtists> {
        let range = range.into();
        let conn = self.query_connection("query_artists")?;
        super::super::catalog::query::artists(
            &conn,
            &lianyin_share::structs::query::CatalogViewScope {
                personal: range == CatalogRange::Personal,
                endpoint_id: None,
                library_id: library_id.into(),
                has_file: range == CatalogRange::Direct,
            },
            false,
            None,
            None,
            offset,
            limit,
            sort_by,
            sort_order,
        )
    }

    /// 远端库内艺术家聚合，仅聚合 public shared local scope 内的 requested/resolved 行。
    pub fn query_public_shared_library_artists(
        &self,
        library_id: &str,
        offset: u32,
        limit: u32,
        _has_file: bool,
        sort_by: &ArtistSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedArtists> {
        let conn = self.query_connection("query_public_shared_library_artists")?;
        super::super::catalog::query::artists(
            &conn,
            &lianyin_share::structs::query::CatalogViewScope {
                personal: false,
                endpoint_id: None,
                library_id: library_id.into(),
                has_file: false,
            },
            true,
            None,
            None,
            offset,
            limit,
            sort_by,
            sort_order,
        )
    }

    pub fn query_ordered_music_ids_for_library_scope(
        &self,
        library_id: &str,
        include_children: bool,
        sort_by: &SortField,
        sort_order: &SortOrder,
        range: impl Into<CatalogRange>,
    ) -> Result<Vec<MusicId>> {
        Ok(self
            .library_tracks(library_id, include_children, sort_by, sort_order, range, "")?
            .into_iter()
            .map(|t| t.music_id)
            .collect())
    }
    pub(in crate::db::sqlite_store) fn library_tracks(
        &self,
        library_id: &str,
        include_children: bool,
        sort_by: &SortField,
        sort_order: &SortOrder,
        range: impl Into<CatalogRange>,
        filter: &str,
    ) -> Result<Vec<CatalogTrackRef>> {
        let conn = self.query_connection("query_ordered_music_ids_for_library_scope")?;
        let order_clause = row_order_clause(Columns::Track, sort_by, sort_order);
        let scope = if include_children && !library_id.is_empty() {
            rows::Scope::Tree(library_id)
        } else {
            rows::Scope::new(library_id, range.into())
        };
        let direction = match sort_order {
            SortOrder::Asc => "ASC",
            SortOrder::Desc => "DESC",
        };
        let (selection, values) = catalog_selection(scope, false, false, filter);
        let edition = rows::edition_join("t.member_id");
        let sql = format!(
            "{selection} SELECT m.id,t.member_id FROM visible t CROSS JOIN music m ON m.rowid=t.music_rowid
                    {edition}
                    ORDER BY {order_clause},COALESCE(t.member_id,0) {direction}",
        );
        let mut stmt = conn.prepare_cached(&sql)?;
        stmt.query_map(rusqlite::params_from_iter(values), track_ref)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn query_ordered_music_ids_for_album(
        &self,
        album_name: &str,
        album_artist: Option<&str>,
        sort_by: &SortField,
        sort_order: &SortOrder,
    ) -> Result<Vec<MusicId>> {
        let tracks = self.catalog_complete_refs(&Default::default(), "release", "", album_name, album_artist)?;
        Ok(self
            .order_directory_tracks(tracks, sort_by, sort_order)?
            .into_iter()
            .map(|t| t.music_id)
            .collect())
    }

    pub fn query_ordered_music_ids_for_artist(
        &self,
        artist_name: &str,
        sort_by: &SortField,
        sort_order: &SortOrder,
    ) -> Result<Vec<MusicId>> {
        let tracks = self.catalog_complete_refs(&Default::default(), "artist", "", artist_name, None)?;
        Ok(self
            .order_directory_tracks(tracks, sort_by, sort_order)?
            .into_iter()
            .map(|t| t.music_id)
            .collect())
    }

    fn order_directory_tracks(
        &self,
        mut tracks: Vec<CatalogTrackRef>,
        field: &SortField,
        order: &SortOrder,
    ) -> Result<Vec<CatalogTrackRef>> {
        if matches!(field, SortField::Album) {
            // The directory owns disc order even if tags use different languages.
            if matches!(order, SortOrder::Desc) {
                tracks.reverse();
            }
            return Ok(tracks);
        }
        self.order_catalog_tracks(&tracks, field, order, false)
    }

    pub fn query_ordered_music_ids_for_explicit_ids(
        &self,
        music_ids: &[MusicId],
        sort_by: &SortField,
        sort_order: &SortOrder,
        has_file: bool,
    ) -> Result<Vec<MusicId>> {
        let tracks = music_ids.iter().cloned().map(Into::into).collect::<Vec<_>>();
        Ok(self
            .order_catalog_tracks(&tracks, sort_by, sort_order, has_file)?
            .into_iter()
            .map(|t| t.music_id)
            .collect())
    }

    pub(crate) fn order_catalog_tracks(
        &self,
        tracks: &[CatalogTrackRef],
        field: &SortField,
        order: &SortOrder,
        has_file: bool,
    ) -> Result<Vec<CatalogTrackRef>> {
        if tracks.is_empty() {
            return Ok(Vec::new());
        }
        let conn = self.query_connection("order_catalog_tracks")?;
        let order_clause = row_order_clause(Columns::Track, field, order);
        let filter = if has_file {
            format!("WHERE {LOCAL_RESOURCE_SCOPE}")
        } else {
            String::new()
        };
        // Local pairs stay local. DISTINCT collapses multiple paths to the
        // same entry without losing the second release of the same file.
        let edition = rows::edition_join("t.member_id");
        let pairs: Vec<_> = tracks.iter().map(|t| (&t.music_id, t.member_id)).collect();
        let sql = format!(
            "WITH input(music_id,member_id) AS (
              SELECT DISTINCT COALESCE(d.effective_id, json_extract(e.value,'$[0]')),json_extract(e.value,'$[1]')
                FROM json_each(?1) e LEFT JOIN music_identity_redirect d ON d.previous_id=json_extract(e.value,'$[0]'))
            SELECT m.id,t.member_id FROM input t JOIN catalog_music m ON m.id=t.music_id
             {edition}
             {filter} ORDER BY {order_clause}, t.member_id"
        );
        conn.prepare_cached(&sql)?
            .query_map([serde_json::to_string(&pairs)?], track_ref)?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Into::into)
    }

    pub fn resolve_complete_source_music_ids(&self, descriptor: &CompleteSourceDescriptor) -> Result<Vec<MusicId>> {
        Ok(self
            .resolve_complete_source_tracks(descriptor)?
            .into_iter()
            .map(|t| t.music_id)
            .collect())
    }

    pub(crate) fn resolve_complete_source_tracks(
        &self,
        descriptor: &CompleteSourceDescriptor,
    ) -> Result<Vec<CatalogTrackRef>> {
        match descriptor {
            CompleteSourceDescriptor::Library {
                library_id,
                include_children,
                sort,
                ..
            } => self.library_tracks(
                library_id,
                *include_children,
                &sort.field,
                &sort.order,
                CatalogRange::All,
                "",
            ),
            CompleteSourceDescriptor::AllSongs {
                personal, sort, filter, ..
            } => self.library_tracks(
                "",
                false,
                &sort.field,
                &sort.order,
                CatalogRange::new(*personal, false),
                filter,
            ),
            CompleteSourceDescriptor::Album {
                catalog,
                album_name,
                album_artist,
                sort,
                ..
            } => {
                let (scope, id) = catalog
                    .as_ref()
                    .map(|r| (r.scope.clone(), r.object_id.as_str()))
                    .unwrap_or_default();
                let tracks = self.catalog_complete_refs(&scope, "release", id, album_name, album_artist.as_deref())?;
                self.order_directory_tracks(tracks, &sort.field, &sort.order)
            }
            CompleteSourceDescriptor::Artist {
                catalog,
                artist_name,
                sort,
                ..
            } => {
                let (scope, id) = catalog
                    .as_ref()
                    .map(|r| (r.scope.clone(), r.object_id.as_str()))
                    .unwrap_or_default();
                let tracks = self.catalog_complete_refs(&scope, "artist", id, artist_name, None)?;
                self.order_directory_tracks(tracks, &sort.field, &sort.order)
            }
            CompleteSourceDescriptor::RemoteLibrary {
                endpoint_id,
                library_id,
                include_children,
                play_scope,
                sort,
                visible_tracks,
                ..
            } => {
                let filter = crate::db::queue_source::remote_filter(
                    endpoint_id,
                    library_id,
                    *include_children,
                    *play_scope,
                    sort,
                );
                if let Some(queue) = self.find_queue_by_source(
                    &lianyin_share::structs::music_list::SourceType::RemoteLibraryWorkspaceSnapshot,
                    &filter,
                )? {
                    return self.list_tracks(&queue.id);
                }
                anyhow::ensure!(
                    !visible_tracks.is_empty(),
                    "Remote library source is not materialized yet"
                );
                Ok(visible_tracks.clone())
            }
        }
    }
    pub(crate) fn list_tracks(&self, id: &str) -> Result<Vec<CatalogTrackRef>> {
        Ok(self
            .read_list_submission_entries(id)?
            .into_iter()
            .map(|(_, item)| CatalogTrackRef {
                music_id: item.music_id,
                member_id: item.local_member_id,
            })
            .collect())
    }
}

fn track_ref(row: &Row<'_>) -> rusqlite::Result<CatalogTrackRef> {
    Ok(CatalogTrackRef {
        music_id: row.get(0)?,
        member_id: row.get(1)?,
    })
}
