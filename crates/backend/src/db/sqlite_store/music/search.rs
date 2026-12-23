use super::*;
use crate::db::sqlite_store::catalog::rows;

fn ensure_music_search_sort_supported(sort_by: &SortField) -> Result<()> {
    if *sort_by == SortField::FileModified {
        return Err(anyhow!("music search sort is not supported: FileModified"));
    }
    Ok(())
}

// Both title searches and filtered library queues start with the actual
// hits. Select a representative only after applying scope and edition.
pub(super) fn matched_tracks(scope: rows::Scope<'_>, public: bool, hits: &str) -> String {
    let all = !public && matches!(scope, rows::Scope::All);
    let owner = if public {
        "h.id"
    } else {
        "COALESCE(d.effective_id,h.id)"
    };
    let wanted = format!("SELECT {owner} FROM hits h LEFT JOIN music_identity_redirect d ON d.previous_id=h.id");
    let prefix = scope.lookup_cte(public, (!all).then_some(wanted.as_str()));
    let credit = rows::edition_join("s.member_id");
    // A redirected tag can match its own position. It cannot select a
    // different edition of the same bytes or widen an individual library.
    let matched = if public {
        "d.previous_id IS NULL AND ek.id IS h.edition_id".to_owned()
    } else {
        let original = if all { "" } else { "AND s.raw_music_id=h.id" };
        let direct = if all {
            ""
        } else {
            "AND (s.raw_music_id=h.id OR s.member_id IS NOT NULL)"
        };
        // An alias hit has no edition index of its own. Its original
        // occurrence can identify a secondary edition of the current file.
        format!(
            "(d.previous_id IS NULL AND ek.id IS h.edition_id {direct})
              OR (d.previous_id IS NOT NULL {original} AND EXISTS (
                  SELECT 1 FROM catalog_reference r WHERE r.raw_music_id=h.id AND r.track=s.track
                  AND (r.member_id IS NULL OR r.member_id=s.member_id)))"
        )
    };
    let display_id = if public || all {
        "s.music_id"
    } else {
        "CASE WHEN s.member_id IS NULL THEN s.raw_music_id ELSE s.music_id END"
    };
    let extra = if all {
        "UNION ALL SELECT h.id,NULL,r.music_id,NULL,h.tier,h.score
           FROM hits h CROSS JOIN catalog_unresolved r ON r.raw_music_id=h.id
          WHERE h.edition_id IS NULL
            AND EXISTS(SELECT 1 FROM catalog_position_member p WHERE p.music_id=r.music_id)"
    } else {
        ""
    };
    format!(
        "{prefix}, {hits},
        eligible(music_id,member_id,track,edition_id,tier,score) AS (
          SELECT {display_id},
                 s.member_id,s.track,ek.id,h.tier,h.score
            FROM hits h LEFT JOIN music_identity_redirect d ON d.previous_id=h.id
            CROSS JOIN lookup s ON s.music_id={owner} {credit}
           WHERE {matched}
           {extra}),
        matched AS (SELECT *,ROW_NUMBER() OVER(PARTITION BY track ORDER BY tier,score,
                 member_id IS NOT track,music_id,member_id) AS n FROM eligible)"
    )
}

impl SqliteStore {
    /// Native phrase, complete native coverage, then transliteration recall.
    #[tracing::instrument(skip_all, fields(keyword_len = keyword.len(), offset, limit))]
    pub fn search_musics(&self, keyword: &str, offset: u32, limit: u32) -> Result<PaginatedMusics> {
        self.search_musics_scoped(keyword, offset, limit, None)
    }

    pub fn search_musics_scoped(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        library_id: Option<&str>,
    ) -> Result<PaginatedMusics> {
        self.search_music_fuzzy(keyword, offset, limit, false, library_id)
    }

    fn search_music_fuzzy(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        public_shared: bool,
        library_id: Option<&str>,
    ) -> Result<PaginatedMusics> {
        let Some(query) = crate::search::query::FuzzyQuery::new(keyword) else {
            return Ok(PaginatedMusics {
                items: Vec::new(),
                total: 0,
                display_total: None,
                next_cursor: None,
                has_more: false,
            });
        };
        let limit = limit.min(crate::search::MAX_SEARCH_LIMIT);
        let conn = self.query_connection("search_music_fuzzy")?;
        let snapshot = conn.unchecked_transaction()?;
        let conn = &snapshot;
        let hit_set = |fts: &str, relation: &str, id: &str, edition: &str| {
            format!(
                "SELECT {id} AS id,{edition} AS edition_id,
                 CASE WHEN {fts}.rowid IN (SELECT rowid FROM {fts} WHERE {fts} MATCH ?3) THEN 0
                      WHEN {fts}.rowid IN (SELECT rowid FROM {fts} WHERE {fts} MATCH ?4) THEN 1 ELSE 2 END AS tier,
                 {fts}.rank AS score
               FROM {fts} CROSS JOIN {relation}
              WHERE {fts} MATCH ?2 AND rank MATCH 'bm25(10.0, 6.0, 4.0, 3.0, 2.0, 1.2, 0.8, 0.6)'"
            )
        };
        let files = hit_set(
            "music_fts",
            "music m ON m.rowid=music_fts.rowid AND m.queue_only=0",
            "m.id",
            "NULL",
        );
        let editions = hit_set(
            "catalog_edition_fts",
            "catalog_position_member p ON p.id=catalog_edition_fts.rowid",
            "p.music_id",
            "p.id",
        );
        let hits = format!("hits AS MATERIALIZED ({files} UNION ALL {editions})");
        self.search_tracks(
            conn,
            &hits,
            params![library_id, query.matches, query.phrase, query.original],
            library_id,
            public_shared,
            "m.id",
            offset,
            limit,
        )
    }

    // Retained aliases can match too. Rank just the hits, after intersecting
    // with the requested library, before applying either pagination bound.
    fn search_tracks(
        &self,
        conn: &Connection,
        hits: &str,
        bindings: &[&dyn rusqlite::ToSql],
        library: Option<&str>,
        public: bool,
        order: &str,
        offset: u32,
        limit: u32,
    ) -> Result<PaginatedMusics> {
        let scope = library.map_or(rows::Scope::All, rows::Scope::Library);
        let mut cte = matched_tracks(scope, public, hits);
        let personal = if !public && library.is_none() {
            // A different file at this position can make a hit personal.
            cte.push_str(&rows::candidate_files(
                "SELECT COALESCE(p.music_id,r.track) FROM matched r
                 LEFT JOIN catalog_position_member p ON p.position_id=r.track WHERE r.n=1",
            ));
            "r.track IN (SELECT track FROM catalog_personal_entry WHERE raw_music_id IN candidate_files)"
        } else {
            "0"
        };
        // Drive both reads from ranked matches. A reversed join can probe
        // every rank-one result for each catalog file.
        let results = "FROM matched r CROSS JOIN music m ON m.id=r.music_id AND m.queue_only=0";
        // Keep wide metadata and content lookups out of the count window.
        let ordering = format!("r.tier,r.score,preferred DESC,{order},r.member_id");
        let sql = format!(
            "{cte}, page AS MATERIALIZED (
               SELECT m.id,r.member_id,r.edition_id,r.tier,r.score,{personal} AS preferred,COUNT(*) OVER() AS result_count
               {results} LEFT JOIN catalog_edition_index ek ON ek.id=r.edition_id WHERE r.n=1
               ORDER BY {ordering} LIMIT ?5 OFFSET ?6
             )
             SELECT {META_COLUMNS_M},r.member_id,r.result_count
             FROM page r CROSS JOIN music m ON m.id=r.id
             LEFT JOIN catalog_edition_index ek ON ek.id=r.edition_id ORDER BY {ordering}"
        );
        let mut values = bindings.to_vec();
        values.extend([&limit as &dyn rusqlite::ToSql, &offset]);
        let mut records = conn
            .prepare_cached(&sql)?
            .query_map(values.as_slice(), |r| {
                Ok((
                    row_to_music_meta(r)?,
                    r.get::<_, Option<i64>>("member_id")?,
                    r.get::<_, i64>("result_count")?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let total = checked_total_count(match records.first() {
            Some((_, _, n)) => *n,
            None if offset == 0 && limit > 0 => 0,
            None => {
                let mut count = conn.prepare_cached(&format!("{cte} SELECT COUNT(*) {results} WHERE r.n=1"))?;
                let count_params = &bindings[..count.parameter_count()];
                count.query_row(count_params, |r| r.get(0))?
            }
        })?;
        rows::project(conn, records.iter_mut().map(|(m, id, _)| (m, *id)))?;
        let mut items = records.into_iter().map(|(m, _, _)| m).collect::<Vec<_>>();
        if public {
            for meta in &mut items {
                super::adoption::project_public_meta(conn, meta)?;
            }
            self.attach_public_facts(conn, &mut items, None)?;
        } else {
            self.attach_resource_facts_in_conn(conn, &mut items)?;
        }
        Ok(PaginatedMusics {
            items,
            total,
            display_total: None,
            next_cursor: None,
            has_more: has_more_rows(offset, limit, total),
        })
    }

    /// 字段内精确/前缀音乐搜索，只匹配标题字段，不跨 artist/album 召回。
    #[tracing::instrument(skip_all, fields(keyword_len = keyword.len(), offset, limit))]
    pub fn search_musics_exact(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedMusics> {
        self.search_musics_exact_scoped(keyword, offset, limit, sort_by, sort_order, None)
    }

    pub fn search_musics_exact_scoped(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
        library_id: Option<&str>,
    ) -> Result<PaginatedMusics> {
        self.search_titles(keyword, offset, limit, sort_by, sort_order, library_id, false)
    }

    fn search_titles(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
        library_id: Option<&str>,
        public: bool,
    ) -> Result<PaginatedMusics> {
        let limit = limit.min(crate::search::MAX_SEARCH_LIMIT);
        ensure_music_search_sort_supported(sort_by)?;
        let Some((exact_value, exact_prefix, sort_prefix)) = exact_search_terms(keyword) else {
            return Ok(PaginatedMusics {
                items: Vec::new(),
                total: 0,
                display_total: None,
                next_cursor: None,
                has_more: false,
            });
        };

        let conn = self.query_connection("search_musics_exact_scoped")?;
        let snapshot = conn.unchecked_transaction()?;
        let conn = &snapshot;
        let order_clause = row_order_clause(Columns::Track, sort_by, sort_order);
        let predicate = exact_match_predicate("m.title_exact_key", "m.title_sort_key");
        let hits = format!(
            "hits AS (
          SELECT m.id,NULL AS edition_id,0 AS tier,0 AS score FROM music m WHERE m.queue_only=0 AND {predicate}
          UNION ALL SELECT p.music_id,m.id,0,0 FROM catalog_edition_index m
           JOIN catalog_position_member p ON p.id=m.id WHERE {predicate})"
        );
        self.search_tracks(
            conn,
            &hits,
            params![library_id, exact_value, exact_prefix, sort_prefix],
            library_id,
            public,
            &order_clause,
            offset,
            limit,
        )
    }

    /// 字段内精确/前缀专辑搜索，只匹配 album 字段。
    #[tracing::instrument(skip_all, fields(keyword_len = keyword.len(), offset, limit))]
    pub fn search_albums(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &AlbumSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedAlbums> {
        let conn = self.query_connection("search_albums")?;
        super::super::catalog::query::albums(
            &conn,
            &lianyin_share::structs::query::CatalogViewScope {
                has_file: false,
                ..Default::default()
            },
            false,
            Some(keyword),
            None,
            offset,
            limit.min(crate::search::MAX_SEARCH_LIMIT),
            sort_by,
            sort_order,
        )
    }

    /// 字段内精确/前缀艺术家搜索，只匹配 artist 字段。
    #[tracing::instrument(skip_all, fields(keyword_len = keyword.len(), offset, limit))]
    pub fn search_artists(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &ArtistSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedArtists> {
        let conn = self.query_connection("search_artists")?;
        super::super::catalog::query::artists(
            &conn,
            &lianyin_share::structs::query::CatalogViewScope {
                has_file: false,
                ..Default::default()
            },
            false,
            Some(keyword),
            None,
            offset,
            limit.min(crate::search::MAX_SEARCH_LIMIT),
            sort_by,
            sort_order,
        )
    }

    /// Public eligibility is applied before rank, truncation and count.
    #[tracing::instrument(skip_all, fields(keyword_len = keyword.len(), offset, limit))]
    pub fn search_public_shared_musics(&self, keyword: &str, offset: u32, limit: u32) -> Result<PaginatedMusics> {
        self.search_music_fuzzy(keyword, offset, limit, true, None)
    }

    /// 远端公开共享范围内的字段内精确/前缀音乐搜索。
    #[tracing::instrument(skip_all, fields(keyword_len = keyword.len(), offset, limit))]
    pub fn search_public_shared_musics_exact(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &SortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedMusics> {
        self.search_titles(keyword, offset, limit, sort_by, sort_order, None, true)
    }

    /// 远端公开共享范围内的字段内精确/前缀专辑搜索。
    #[tracing::instrument(skip_all, fields(keyword_len = keyword.len(), offset, limit))]
    pub fn search_public_shared_albums(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &AlbumSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedAlbums> {
        let conn = self.query_connection("search_public_shared_albums")?;
        super::super::catalog::query::albums(
            &conn,
            &Default::default(),
            true,
            Some(keyword),
            None,
            offset,
            limit.min(crate::search::MAX_SEARCH_LIMIT),
            sort_by,
            sort_order,
        )
    }

    /// 远端公开共享范围内的字段内精确/前缀艺术家搜索。
    #[tracing::instrument(skip_all, fields(keyword_len = keyword.len(), offset, limit))]
    pub fn search_public_shared_artists(
        &self,
        keyword: &str,
        offset: u32,
        limit: u32,
        sort_by: &ArtistSortField,
        sort_order: &SortOrder,
    ) -> Result<PaginatedArtists> {
        let conn = self.query_connection("search_public_shared_artists")?;
        super::super::catalog::query::artists(
            &conn,
            &Default::default(),
            true,
            Some(keyword),
            None,
            offset,
            limit.min(crate::search::MAX_SEARCH_LIMIT),
            sort_by,
            sort_order,
        )
    }
}

// ========== Search helper functions ==========

pub(super) fn like_prefix(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len() + 1);
    for ch in raw.chars() {
        match ch {
            '\\' | '%' | '_' => {
                escaped.push('\\');
                escaped.push(ch);
            }
            _ => escaped.push(ch),
        }
    }
    escaped.push('%');
    escaped
}

pub(super) fn checked_total_count(total: i64) -> Result<u64> {
    u64::try_from(total).map_err(|_| anyhow!("Search query returned negative total count: {total}"))
}

pub(super) fn has_more_rows(offset: u32, limit: u32, total: u64) -> bool {
    u64::from(offset).saturating_add(u64::from(limit)) < total
}

fn exact_search_terms(keyword: &str) -> Option<(String, String, String)> {
    let exact_key = crate::search::build_exact_match_key(keyword);
    let sort_key = crate::search::build_sort_key(keyword);
    if exact_key.is_empty() && sort_key.is_empty() {
        return None;
    }

    let sentinel = "\u{10ffff}".to_string();
    let exact_value = if exact_key.is_empty() {
        sentinel.clone()
    } else {
        exact_key.clone()
    };
    let exact_prefix = if exact_key.is_empty() {
        sentinel.clone()
    } else {
        like_prefix(&exact_key)
    };
    let sort_prefix = if sort_key.is_empty() {
        sentinel
    } else {
        like_prefix(&sort_key)
    };

    Some((exact_value, exact_prefix, sort_prefix))
}

fn exact_match_predicate(exact_col: &str, sort_col: &str) -> String {
    format!("({exact_col} = ?2 OR {exact_col} LIKE ?3 ESCAPE '\\' OR {sort_col} LIKE ?4 ESCAPE '\\')")
}
