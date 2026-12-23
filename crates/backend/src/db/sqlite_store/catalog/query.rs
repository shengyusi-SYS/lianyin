use super::*;
use crate::db::sqlite_store::{
    music::{META_COLUMNS_M, row_to_music_meta},
    text_sort::{album_projection_order_clause, artist_projection_order_clause},
};
use anyhow::anyhow;
use lianyin_share::structs::music::CatalogTrackRef;
use lianyin_share::structs::{
    music_list::SortOrder,
    query::{
        AlbumDetailPayload, AlbumInfo, AlbumSortField, ArtistDetailPayload, ArtistInfo, ArtistSortField,
        CatalogViewScope, GetAlbumTracksQuery, GetArtistTracksQuery, PaginatedAlbums, PaginatedArtists,
    },
};
use rusqlite::types::Value;

mod members;
#[cfg(test)]
mod tests;
use members::{member_page, tracks};

#[derive(Clone, Copy)]
enum DirectorySelection<'a> {
    All,
    Related(&'a str),
    Exact(&'a str),
}

// An index entry can cover multiple equivalent spellings. Only a visible
// observation supplies the display text of an alternate edition. Keep the
// adopted, structured credits of the primary record intact.
const CREDIT_NAME: &str = "CASE
    WHEN r.edition_id IS NULL THEN r.name
    WHEN o.kind='release' THEN json_extract(edition.evidence,'$.album')
    WHEN r.role='release' AND json_extract(edition.evidence,'$.album_artist')<>''
        THEN json_extract(edition.evidence,'$.album_artist')
    ELSE json_extract(edition.evidence,'$.artist') END";

fn directory_cte(
    scope: &CatalogViewScope,
    public: bool,
    kind: Option<&str>,
    selection: DirectorySelection<'_>,
    keyword: Option<&str>,
) -> (String, Vec<Value>) {
    let mut values = Vec::new();
    if !scope.library_id.is_empty() {
        values.push(scope.library_id.clone().into());
    }
    let kind_filter = if let Some(kind) = kind {
        values.push(kind.to_string().into());
        format!(" AND o.kind=?{}", values.len())
    } else {
        String::new()
    };
    let mut filter = kind_filter.clone();
    filter.push_str(&search_filter(&mut values, keyword));
    let mut links = String::new();
    let wanted = match selection {
        DirectorySelection::All => None,
        DirectorySelection::Exact(id) => {
            values.push(id.to_string().into());
            filter.push_str(&format!(" AND o.id=?{}", values.len()));
            Some(format!(
                "SELECT music_id FROM credits WHERE object_id=?{}",
                values.len()
            ))
        }
        DirectorySelection::Related(id) => {
            values.push(id.to_string().into());
            // Expand whole related objects, never a collaborator's unrelated
            // catalog. Artist track ordering needs the artist and its releases.
            let targets = if kind.is_some() {
                &kind_filter
            } else {
                " AND (o.kind='release' OR o.id=related.object_id)"
            };
            links = format!(
                ", links AS MATERIALIZED (
                   SELECT mine.object_id,mine.music_id,mine.edition_id FROM credits related
                   CROSS JOIN credits mine ON mine.music_id=related.music_id AND mine.edition_id IS related.edition_id
                   CROSS JOIN catalog_object o ON o.id=mine.object_id{targets}
                   WHERE related.object_id=?{})",
                values.len()
            );
            filter.push_str(" AND o.id IN (SELECT l.object_id FROM links l JOIN visible m ON m.id=l.music_id AND m.edition_id IS l.edition_id)");
            Some("SELECT music_id FROM credits WHERE object_id IN (SELECT object_id FROM links)".into())
        }
    };
    let range = rows::Scope::from_view(scope);
    let prefix = range.lookup_cte(public, wanted.as_deref());
    // An old entry without a member can still use the file's credits
    // before backfill. A different known position rules out that shortcut.
    // Public grants and the unfiltered directory already supply originals.
    let attributable = if public || matches!(range, rows::Scope::All) {
        ""
    } else {
        "WHERE s.member_id IS NOT NULL OR NOT EXISTS(
            SELECT 1 FROM catalog_position_member p WHERE p.music_id=s.music_id AND p.position_id IS NOT s.track)"
    };
    let edition = rows::edition_join("s.member_id");
    let granted_members = if public {
        "group_concat(DISTINCT m.member_id ORDER BY m.member_id)"
    } else {
        "NULL"
    };
    // Retain indexed lookups in both directions. Start at the public object
    // or its locally reassigned owners, then check the original credit on
    // that row. The subsequent visible join still requires an actual grant.
    let credits = if public {
        "credits AS NOT MATERIALIZED (
           SELECT c.rowid AS credit_row,o.id AS object_id,c.music_id,c.edition_id,c.role,c.position,c.name,c.exact_key,c.sort_key
             FROM catalog_object o JOIN catalog_object_member c
               ON o.id=(SELECT source_id FROM catalog_source_credit s WHERE s.credit_row=c.rowid)
            WHERE c.object_id IN (SELECT o.id UNION ALL SELECT object_id FROM catalog_credit_origin WHERE source_id=o.id))"
    } else {
        "credits AS NOT MATERIALIZED (SELECT rowid AS credit_row,* FROM catalog_object_member)"
    };
    // Keep the first visible spelling in index order. Probing an IN-list of
    // every reassigned owner here sorts a whole discography before LIMIT 1.
    // Public reads merge the original rows with just the moved credits.
    let (spellings, moved) = if public {
        (
            "catalog_source_credit",
            "AND c.source_id=o.id
          UNION ALL
          SELECT c.rowid,c.music_id,c.role,c.position
            FROM catalog_credit_origin x JOIN catalog_object_member c USING(object_id,music_id,namespace,role,position)
            CROSS JOIN visible m ON m.id=c.music_id AND m.edition_id IS c.edition_id
           WHERE x.source_id=o.id",
        )
    } else {
        ("credits", "")
    };
    // The indexed occurrence drives the file and edition lookup. Keep full
    // metadata out of the scope index, including on whole-directory reads.
    (format!("{prefix}, {credits}{links},
        visible AS NOT MATERIALIZED (
            SELECT s.music_id AS id,s.member_id,s.track,ek.id AS edition_id,
                COALESCE(ek.disc_number,m.disc_number) AS disc_number, COALESCE(ek.track_number,m.track_number) AS track_number
            FROM lookup s CROSS JOIN catalog_music m ON m.id=s.music_id
            {edition} {attributable}),
        candidates AS MATERIALIZED (SELECT o.id,o.kind FROM catalog_object o
            WHERE NOT EXISTS(SELECT 1 FROM catalog_object_successor s WHERE s.previous_id=o.id){filter}),
        members AS NOT MATERIALIZED (
            SELECT r.object_id,r.music_id,m.member_id,m.track,m.edition_id,m.disc_number,m.track_number,
                {granted_members} AS granted_members,
                MIN(CASE WHEN m.member_id=m.track THEN 0 ELSE m.member_id END) AS priority
            FROM candidates o CROSS JOIN credits r ON r.object_id=o.id
            CROSS JOIN visible m ON m.id=r.music_id AND m.edition_id IS r.edition_id
            GROUP BY r.object_id,m.track),
        representatives AS MATERIALIZED (SELECT o.id,o.kind,
            (SELECT credit_row FROM (
               SELECT c.credit_row,c.music_id,c.role,c.position
                 FROM {spellings} c CROSS JOIN visible m ON m.id=c.music_id AND m.edition_id IS c.edition_id
                WHERE c.object_id=o.id {moved}
                ORDER BY music_id,role,position LIMIT 1)) AS member_row
            FROM candidates o),
        directory AS MATERIALIZED (SELECT o.id,o.kind,{CREDIT_NAME} AS name,r.exact_key,r.sort_key,r.script_bucket,r.script_local_key,
            CASE WHEN o.kind='release' THEN COALESCE(json_extract(edition.evidence,'$.album_artist'),m.album_artist) ELSE '' END AS subtitle,
            CASE WHEN r.edition_id IS NULL THEN m.release_evidence ELSE
            json_object('version',json_extract(edition.evidence,'$.edition'),'track_total',json_extract(edition.evidence,'$.track_total'),
              'disc_total',json_extract(edition.evidence,'$.disc_total'),'release_date',json_extract(edition.evidence,'$.release_date')) END AS evidence,
            COALESCE(ek.album_artist_sort_key,m.album_artist_sort_key) AS album_artist_sort_key,
            COALESCE(ek.album_artist_script_bucket,m.album_artist_script_bucket) AS album_artist_script_bucket,
            COALESCE(ek.album_artist_script_local_key,m.album_artist_script_local_key) AS album_artist_script_local_key
            FROM representatives o CROSS JOIN catalog_object_member r ON r.rowid=o.member_row
            CROSS JOIN catalog_music m ON m.id=r.music_id
            LEFT JOIN catalog_position_member edition ON edition.id=CASE WHEN r.edition_id IS NOT NULL THEN
                (SELECT MIN(n.member_id) FROM visible n WHERE n.id=r.music_id AND n.edition_id=r.edition_id) END
            LEFT JOIN catalog_edition_index ek ON ek.id=r.edition_id)"),values)
}

fn search_filter(values: &mut Vec<Value>, keyword: Option<&str>) -> String {
    if let Some(keyword) = keyword {
        let exact = crate::search::build_exact_match_key(keyword);
        let sort = crate::search::build_script_sort_parts(keyword).sort_key;
        if exact.is_empty() && sort.is_empty() {
            return " AND 0=1".into();
        }
        // Match the existing exact-search contract: an absent normalized key
        // cannot become LIKE '%' and match every visible member.
        let sentinel = "\u{10ffff}";
        let prefix = |key: &str| {
            if key.is_empty() {
                sentinel.to_string()
            } else {
                format!("{}%", escape_like(key))
            }
        };
        let start = values.len() + 1;
        values.extend([
            if exact.is_empty() {
                sentinel.to_string()
            } else {
                exact.clone()
            }
            .into(),
            prefix(&exact).into(),
            prefix(&sort).into(),
        ]);
        format!(
            " AND EXISTS(SELECT 1 FROM credits spelling JOIN visible named ON named.id=spelling.music_id AND named.edition_id IS spelling.edition_id WHERE spelling.object_id=o.id AND (spelling.exact_key=?{start} OR spelling.exact_key LIKE ?{} ESCAPE '\\' OR spelling.sort_key LIKE ?{} ESCAPE '\\'))",
            start + 1,
            start + 2
        )
    } else {
        String::new()
    }
}
fn escape_like(value: &str) -> String {
    value.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

pub(in crate::db::sqlite_store) fn albums(
    conn: &Connection,
    scope: &CatalogViewScope,
    public: bool,
    keyword: Option<&str>,
    related: Option<&str>,
    offset: u32,
    limit: u32,
    sort: &AlbumSortField,
    order: &SortOrder,
) -> Result<PaginatedAlbums> {
    album_page(
        conn,
        scope,
        public,
        keyword,
        related.map_or(DirectorySelection::All, DirectorySelection::Related),
        offset,
        limit,
        sort,
        order,
    )
}

fn album_page(
    conn: &Connection,
    scope: &CatalogViewScope,
    public: bool,
    keyword: Option<&str>,
    selection: DirectorySelection<'_>,
    offset: u32,
    limit: u32,
    sort: &AlbumSortField,
    order: &SortOrder,
) -> Result<PaginatedAlbums> {
    let (cte, mut values) = directory_cte(scope, public, Some("release"), selection, keyword);
    let related_param = values.len();
    let primary = if matches!(selection, DirectorySelection::Related(_)) {
        format!(
            "EXISTS(SELECT 1 FROM credits credit JOIN credits release_member ON release_member.music_id=credit.music_id JOIN visible scoped ON scoped.id=credit.music_id AND scoped.edition_id IS credit.edition_id AND scoped.edition_id IS release_member.edition_id WHERE credit.object_id=?{} AND credit.role='release' AND release_member.object_id=o.id)",
            related_param
        )
    } else {
        "NULL".into()
    };
    let start = values.len() + 1;
    values.extend([i64::from(limit).into(), i64::from(offset).into()]);
    let ordering = album_projection_order_clause(sort, order);
    // Order the completed projection in an outer query: contract expressions
    // must not bind to similarly named columns on a joined visible music row.
    let (counts, count_column, count_join) = page_counts(matches!(sort, AlbumSortField::TrackCount));
    // Keep the bounded page as the outer loop. Ordinary JOIN lets SQLite scan
    // all catalog members before probing this tiny page, repeating scope checks.
    let sql=format!("{cte}{counts}, page AS MATERIALIZED (
        SELECT o.id,o.name AS album,o.subtitle AS album_artist,o.evidence,
            o.sort_key AS album_sort_key,o.script_bucket AS album_script_bucket,o.script_local_key AS album_script_local_key,
            o.album_artist_sort_key,o.album_artist_script_bucket,o.album_artist_script_local_key{count_column}
        FROM directory o {count_join}
        ORDER BY {ordering},id LIMIT ?{start} OFFSET ?{}
        ) , page_members AS MATERIALIZED (
        SELECT r.object_id,r.music_id,m.edition_id,m.disc_number,m.track_number,
            MIN(CASE WHEN m.member_id=m.track THEN 0 ELSE m.member_id END) AS priority
        FROM page o CROSS JOIN credits r ON r.object_id=o.id
        CROSS JOIN visible m ON m.id=r.music_id AND m.edition_id IS r.edition_id
        GROUP BY r.object_id,m.track
        ), stats AS MATERIALIZED (
        SELECT r.object_id, COUNT(*) AS track_count, SUM(m.duration_ms) AS duration,
            MIN(CASE WHEN m.cover_hash<>'' THEN m.id END) AS cover_id,
            MIN(CASE WHEN m.album_cover_hash<>'' THEN m.id END) AS album_cover_id,
            MIN(CASE WHEN m.year<>0 THEN m.id END) AS year_id,
            MAX(r.track_number) AS last_track, COUNT(DISTINCT CASE WHEN r.track_number>0 THEN CAST(r.disc_number AS TEXT)||':'||CAST(r.track_number AS TEXT) END) AS positions
        FROM page_members r CROSS JOIN catalog_music m ON m.id=r.music_id GROUP BY r.object_id
        ) SELECT projected.*,totals.total FROM (SELECT COUNT(*) AS total FROM directory) totals
        LEFT JOIN (SELECT o.id, o.album, o.album_artist, o.evidence, {primary} AS primary_credit,
        o.album_sort_key, o.album_script_bucket, o.album_script_local_key,
        o.album_artist_sort_key AS album_artist_sort_key, o.album_artist_script_bucket AS album_artist_script_bucket, o.album_artist_script_local_key AS album_artist_script_local_key,
        stats.track_count, stats.duration, stats.positions, stats.last_track,
        COALESCE(cover.cover_hash,'') AS cover, COALESCE(album_cover.album_cover_hash,'') AS album_cover, COALESCE(year.year,0) AS year
        FROM page o JOIN stats ON stats.object_id=o.id
        LEFT JOIN catalog_music cover ON cover.id=stats.cover_id
        LEFT JOIN catalog_music album_cover ON album_cover.id=stats.album_cover_id
        LEFT JOIN catalog_music year ON year.id=stats.year_id
        ) projected ON TRUE ORDER BY {ordering},id",start+1);
    let (items, total) = read_page(conn, &sql, values, |row| {
        let evidence: lianyin_share::structs::music::ReleaseEvidence =
            serde_json::from_str(&row.get::<_, String>("evidence")?)
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(3, rusqlite::types::Type::Text, Box::new(e)))?;
        let last_track: u32 = row.get("last_track")?;
        Ok(AlbumInfo {
            is_primary_for_artist: row.get("primary_credit")?,
            object_id: row.get("id")?,
            scope: scope.clone(),
            album: row.get("album")?,
            album_artist: row.get("album_artist")?,
            cover_hash: row.get("cover")?,
            album_cover_hash: row.get("album_cover")?,
            track_count: row.get("track_count")?,
            total_duration_ms: u64::try_from(row.get::<_, i64>("duration")?).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(error))
            })?,
            year: row.get("year")?,
            version: evidence.version,
            expected_tracks: evidence.track_total.filter(|&n| n > 0 && n >= last_track),
            known_positions: row.get("positions")?,
        })
    })?;
    Ok(PaginatedAlbums {
        items,
        total,
        has_more: u64::from(offset) + u64::from(limit) < total,
    })
}

pub(in crate::db::sqlite_store) fn artists(
    conn: &Connection,
    scope: &CatalogViewScope,
    public: bool,
    keyword: Option<&str>,
    related: Option<&str>,
    offset: u32,
    limit: u32,
    sort: &ArtistSortField,
    order: &SortOrder,
) -> Result<PaginatedArtists> {
    artist_page(
        conn,
        scope,
        public,
        keyword,
        related.map_or(DirectorySelection::All, DirectorySelection::Related),
        offset,
        limit,
        sort,
        order,
    )
}

fn artist_page(
    conn: &Connection,
    scope: &CatalogViewScope,
    public: bool,
    keyword: Option<&str>,
    selection: DirectorySelection<'_>,
    offset: u32,
    limit: u32,
    sort: &ArtistSortField,
    order: &SortOrder,
) -> Result<PaginatedArtists> {
    let (cte, mut values) = directory_cte(scope, public, Some("artist"), selection, keyword);
    let start = values.len() + 1;
    values.extend([i64::from(limit).into(), i64::from(offset).into()]);
    let ordering = artist_projection_order_clause(sort, order);
    let (counts, count_column, count_join) = page_counts(matches!(sort, ArtistSortField::TrackCount));
    // Pin only the bounded page/member loops; scope and aggregate sort rules
    // remain unchanged. The release count also starts from page artists.
    let sql = format!(
        "{cte}{counts}, page AS MATERIALIZED (
        SELECT o.id,o.name AS artist,o.sort_key AS artist_sort_key,o.script_bucket AS artist_script_bucket,
            o.script_local_key AS artist_script_local_key{count_column}
        FROM directory o {count_join}
        ORDER BY {ordering},id LIMIT ?{start} OFFSET ?{}
        ) , page_members AS MATERIALIZED (
        SELECT r.object_id,r.music_id,m.member_id,m.edition_id,m.disc_number,m.track_number,
            MIN(CASE WHEN m.member_id=m.track THEN 0 ELSE m.member_id END) AS priority
        FROM page o CROSS JOIN credits r ON r.object_id=o.id
        CROSS JOIN visible m ON m.id=r.music_id AND m.edition_id IS r.edition_id
        GROUP BY r.object_id,m.track
        ), stats AS MATERIALIZED (
        SELECT r.object_id,COUNT(*) AS track_count,SUM(m.duration_ms) AS duration,
            MIN(CASE WHEN m.album_cover_hash<>'' OR m.cover_hash<>'' THEN m.id END) AS cover_id
        FROM page_members r CROSS JOIN catalog_music m ON m.id=r.music_id GROUP BY r.object_id
        ), releases AS MATERIALIZED (
        SELECT artist.object_id,COUNT(DISTINCT other.object_id) AS albums,
            MIN(NULLIF(CASE WHEN artist.edition_id IS NULL THEN other.name
                ELSE (SELECT json_extract(p.evidence,'$.album') FROM catalog_position_member p WHERE p.id=artist.member_id) END,'')) AS preview_album
        FROM page_members artist CROSS JOIN credits other ON other.music_id=artist.music_id AND other.edition_id IS artist.edition_id
        CROSS JOIN catalog_object release ON release.id=other.object_id AND release.kind='release'
        WHERE NOT EXISTS(SELECT 1 FROM catalog_object_successor s WHERE s.previous_id=release.id)
        GROUP BY artist.object_id
        ) SELECT projected.*,totals.total FROM (SELECT COUNT(*) AS total FROM directory) totals
        LEFT JOIN (SELECT o.id,o.artist,o.artist_sort_key,o.artist_script_bucket,o.artist_script_local_key,
        stats.track_count,stats.duration,COALESCE(releases.albums,0) AS albums,releases.preview_album,
        COALESCE(NULLIF(cover.album_cover_hash,''),cover.cover_hash,'') AS cover
        FROM page o JOIN stats ON stats.object_id=o.id
        LEFT JOIN releases ON releases.object_id=o.id LEFT JOIN catalog_music cover ON cover.id=stats.cover_id
        ) projected ON TRUE ORDER BY {ordering},id",
        start + 1
    );
    let (items, total) = read_page(conn, &sql, values, |row| {
        let name: String = row.get("artist")?;
        Ok(ArtistInfo {
            object_id: row.get("id")?,
            scope: scope.clone(),
            artist_letter: name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default(),
            artist: name,
            avatar_cover_hash: row.get("cover")?,
            preview_album: row.get("preview_album")?,
            album_count: row.get("albums")?,
            track_count: row.get("track_count")?,
            total_duration_ms: u64::try_from(row.get::<_, i64>("duration")?).map_err(|error| {
                rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(error))
            })?,
        })
    })?;
    Ok(PaginatedArtists {
        items,
        total,
        has_more: u64::from(offset) + u64::from(limit) < total,
    })
}

// The page and total share one qualified directory. LEFT JOIN preserves the
// count for a zero limit or an offset beyond the last object.
fn read_page<T>(
    conn: &Connection,
    sql: &str,
    values: Vec<Value>,
    map: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<(Vec<T>, u64)> {
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(values))?;
    let first = rows.next()?.context("directory query returned no count")?;
    let total = u64::try_from(first.get::<_, i64>("total")?)?;
    let mut items = Vec::new();
    if !matches!(first.get_ref("id")?, rusqlite::types::ValueRef::Null) {
        items.push(map(first)?);
        while let Some(row) = rows.next()? {
            items.push(map(row)?);
        }
    }
    Ok((items, total))
}

fn page_counts(sort_by_count: bool) -> (&'static str, &'static str, &'static str) {
    if sort_by_count {
        (
            ", counts AS MATERIALIZED (SELECT object_id,COUNT(*) AS track_count FROM members GROUP BY object_id)",
            ", counts.track_count",
            "JOIN counts ON counts.object_id=o.id",
        )
    } else {
        ("", "", "")
    }
}

fn select_object(
    conn: &Connection,
    scope: &CatalogViewScope,
    kind: &str,
    id: &str,
    name: &str,
    subtitle: Option<&str>,
    public: bool,
) -> Result<String> {
    if !id.is_empty() {
        return resolve(conn, id, kind, public);
    }
    let (cte, mut values) = directory_cte(scope, public, Some(kind), DirectorySelection::All, None);
    let start = values.len() + 1;
    values.push(name.to_string().into());
    let extra = if let Some(subtitle) = subtitle {
        values.push(subtitle.to_string().into());
        format!(" AND o.subtitle=?{}", values.len())
    } else {
        String::new()
    };
    let ids = conn
        .prepare(&format!(
            "{cte} SELECT id FROM directory o WHERE EXISTS(
               SELECT 1 FROM credits r CROSS JOIN visible named ON named.id=r.music_id AND named.edition_id IS r.edition_id
               LEFT JOIN catalog_position_member edition ON edition.id=named.member_id
               WHERE r.object_id=o.id AND {CREDIT_NAME}=?{start}{extra}) LIMIT 2"
        ))?
        .query_map(rusqlite::params_from_iter(values), |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(ids.len() == 1, "catalog name is missing or ambiguous; refresh required");
    Ok(ids[0].clone())
}

// Hash the relation's ordered identity and ordering inputs without materializing its full cards.
// Unlike track membership, related names/credits can change while the MusicIds stay the same.
fn related_revision(conn: &Connection, scope: &CatalogViewScope, id: &str, kind: &str, public: bool) -> Result<String> {
    let (cte, values) = directory_cte(scope, public, Some(kind), DirectorySelection::Related(id), None);
    let sql = format!(
        "{cte} SELECT json_array(o.id,o.name,o.sort_key,o.script_bucket,o.script_local_key,o.subtitle,o.album_artist_sort_key,o.album_artist_script_bucket,o.album_artist_script_local_key) FROM directory o ORDER BY o.id"
    );
    let mut statement = conn.prepare(&sql)?;
    let mut rows = statement.query(rusqlite::params_from_iter(values))?;
    let mut hash = blake3::Hasher::new();
    hash.update(id.as_bytes());
    while let Some(row) = rows.next()? {
        let value: String = row.get(0)?;
        hash.update(&(value.len() as u64).to_le_bytes());
        hash.update(value.as_bytes());
    }
    Ok(hash.finalize().to_hex().to_string())
}

impl SqliteStore {
    pub fn catalog_album_detail(&self, query: &GetAlbumTracksQuery) -> Result<AlbumDetailPayload> {
        self.catalog_album_detail_in_scope(query, false)
    }
    pub fn public_catalog_album_detail(&self, query: &GetAlbumTracksQuery) -> Result<AlbumDetailPayload> {
        self.catalog_album_detail_in_scope(query, true)
    }
    fn catalog_album_detail_in_scope(&self, query: &GetAlbumTracksQuery, public: bool) -> Result<AlbumDetailPayload> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let snapshot = public.then(|| conn.unchecked_transaction()).transpose()?;
        let conn: &rusqlite::Connection = snapshot.as_deref().unwrap_or(&conn);
        let id = select_object(
            &conn,
            &query.scope,
            "release",
            &query.object_id,
            &query.album,
            (!query.album_artist.is_empty()).then_some(query.album_artist.as_str()),
            public,
        )?;
        let limit = if query.limit == 0 { 200 } else { query.limit.min(500) };
        let page = member_page(&conn, &query.scope, &id, query.offset, Some(limit), public)?;
        let (mut tracks, total, revision) = (page.items, page.total, page.revision);
        if public {
            for meta in &mut tracks {
                super::super::music::adoption::project_public_meta(&conn, meta)?;
            }
            self.attach_public_facts(
                conn,
                &mut tracks,
                (!query.scope.library_id.is_empty()).then_some(query.scope.library_id.as_str()),
            )?;
        }
        let album = album_page(
            &conn,
            &query.scope,
            public,
            None,
            DirectorySelection::Exact(&id),
            0,
            1,
            &AlbumSortField::Name,
            &SortOrder::Asc,
        )?
        .items
        .into_iter()
        .find(|a| a.object_id == id)
        .context("catalog release outside current scope; refresh required")?;
        let artists = artists(
            &conn,
            &query.scope,
            public,
            None,
            Some(&id),
            query.related_offset,
            if query.related_limit == 0 {
                200
            } else {
                query.related_limit.min(500)
            },
            &ArtistSortField::Name,
            &SortOrder::Asc,
        )?;
        Ok(AlbumDetailPayload {
            continuation: None,
            related_revision: related_revision(conn, &query.scope, &id, "artist", public)?,
            related_total: artists.total,
            related_has_more: artists.has_more,
            revision,
            tracks,
            total,
            has_more: u64::from(query.offset) + u64::from(limit) < total,
            album,
            artists: artists.items,
        })
    }
    pub fn catalog_artist_detail(&self, query: &GetArtistTracksQuery) -> Result<ArtistDetailPayload> {
        self.catalog_artist_detail_in_scope(query, false)
    }
    pub fn public_catalog_artist_detail(&self, query: &GetArtistTracksQuery) -> Result<ArtistDetailPayload> {
        self.catalog_artist_detail_in_scope(query, true)
    }
    fn catalog_artist_detail_in_scope(
        &self,
        query: &GetArtistTracksQuery,
        public: bool,
    ) -> Result<ArtistDetailPayload> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let snapshot = public.then(|| conn.unchecked_transaction()).transpose()?;
        let conn: &rusqlite::Connection = snapshot.as_deref().unwrap_or(&conn);
        let id = select_object(
            &conn,
            &query.scope,
            "artist",
            &query.object_id,
            &query.artist,
            None,
            public,
        )?;
        let limit = if query.limit == 0 { 200 } else { query.limit.min(500) };
        let page = member_page(&conn, &query.scope, &id, query.offset, Some(limit), public)?;
        let (mut tracks, total, revision) = (page.items, page.total, page.revision);
        if public {
            for meta in &mut tracks {
                super::super::music::adoption::project_public_meta(&conn, meta)?;
            }
            self.attach_public_facts(
                conn,
                &mut tracks,
                (!query.scope.library_id.is_empty()).then_some(query.scope.library_id.as_str()),
            )?;
        }
        let artist = artist_page(
            &conn,
            &query.scope,
            public,
            None,
            DirectorySelection::Exact(&id),
            0,
            1,
            &ArtistSortField::Name,
            &SortOrder::Asc,
        )?
        .items
        .into_iter()
        .find(|a| a.object_id == id)
        .context("catalog artist outside current scope; refresh required")?;
        let albums = albums(
            &conn,
            &query.scope,
            public,
            None,
            Some(&id),
            query.related_offset,
            if query.related_limit == 0 {
                200
            } else {
                query.related_limit.min(500)
            },
            &AlbumSortField::Name,
            &SortOrder::Asc,
        )?;
        Ok(ArtistDetailPayload {
            continuation: None,
            related_revision: related_revision(conn, &query.scope, &id, "release", public)?,
            related_total: albums.total,
            related_has_more: albums.has_more,
            revision,
            tracks,
            total,
            has_more: u64::from(query.offset) + u64::from(limit) < total,
            albums: albums.items,
            avatar_cover_hash: artist.avatar_cover_hash,
            total_duration_ms: artist.total_duration_ms,
        })
    }
    pub fn auxiliary_catalog_candidates(
        &self,
        object: &lianyin_share::structs::query::CatalogObjectRef,
    ) -> Result<Vec<MusicId>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        Ok(tracks(&conn, &object.scope, &object.object_id, 0, Some(3), false)?
            .0
            .into_iter()
            .map(|m| m.id)
            .collect())
    }

    /// Legacy Vec consumers request the complete ordered source, not a UI page.
    pub(in crate::db::sqlite_store) fn catalog_complete_tracks(
        &self,
        kind: &str,
        name: &str,
        subtitle: Option<&str>,
    ) -> Result<Vec<MusicMeta>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let scope = CatalogViewScope::default();
        let id = select_object(&conn, &scope, kind, "", name, subtitle, false)?;
        Ok(tracks(&conn, &scope, &id, 0, None, false)?.0)
    }

    #[cfg(test)]
    pub fn catalog_complete_ids(
        &self,
        scope: &CatalogViewScope,
        kind: &str,
        id: &str,
        name: &str,
        subtitle: Option<&str>,
    ) -> Result<Vec<MusicId>> {
        Ok(self
            .catalog_complete_refs(scope, kind, id, name, subtitle)?
            .into_iter()
            .map(|t| t.music_id)
            .collect())
    }
    pub(in crate::db::sqlite_store) fn catalog_complete_refs(
        &self,
        scope: &CatalogViewScope,
        kind: &str,
        id: &str,
        name: &str,
        subtitle: Option<&str>,
    ) -> Result<Vec<CatalogTrackRef>> {
        let conn = self.conn.lock().map_err(|e| anyhow!("Lock error: {e}"))?;
        let id = select_object(&conn, scope, kind, id, name, subtitle, false)?;
        members::ordered_ids(&conn, scope, &id, 0, None, false)?
            .ids
            .into_iter()
            .map(|(id, member_id)| {
                Ok(CatalogTrackRef {
                    music_id: id.parse()?,
                    member_id,
                })
            })
            .collect()
    }
}
