//! Ordered membership owns its count, page and revision together. Metadata is
//! fetched only for the requested window, after scope and ordering are settled.
use super::*;
use std::collections::HashMap;

pub(super) struct MemberPage {
    pub items: Vec<MusicMeta>,
    pub total: u64,
    pub revision: String,
}

pub(super) struct MemberWindow {
    pub ids: Vec<(String, Option<i64>)>,
    pub total: u64,
    pub revision: String,
}

pub(super) fn ordered_ids(
    conn: &Connection,
    scope: &CatalogViewScope,
    id: &str,
    offset: u32,
    limit: Option<u32>,
    public: bool,
) -> Result<MemberWindow> {
    let kind: String = conn.query_row("SELECT kind FROM catalog_object WHERE id=?1", [id], |r| r.get(0))?;
    // Artist ordering uses the release's representative in the full scope,
    // including songs on that release that do not feature this artist.
    let selection = if kind == "artist" {
        DirectorySelection::Related(id)
    } else {
        DirectorySelection::Exact(id)
    };
    let (cte, mut values) = directory_cte(scope, public, None, selection, None);
    values.push(id.to_owned().into());
    let ordering = if kind == "artist" {
        "COALESCE((SELECT release.sort_key FROM members rm JOIN directory release ON release.id=rm.object_id AND release.kind='release' WHERE rm.music_id=r.music_id AND rm.track=r.track ORDER BY release.id LIMIT 1),''), COALESCE((SELECT release.id FROM members rm JOIN directory release ON release.id=rm.object_id AND release.kind='release' WHERE rm.music_id=r.music_id AND rm.track=r.track ORDER BY release.id LIMIT 1),''),"
    } else {
        ""
    };
    let sql = format!(
        "{cte} SELECT r.music_id,r.member_id,r.granted_members FROM members r WHERE r.object_id=?{}
         ORDER BY {ordering}r.disc_number=0,r.disc_number,r.track_number=0,r.track_number,r.music_id,r.member_id",
        values.len()
    );
    let mut hash = blake3::Hasher::new();
    hash.update(id.as_bytes());
    let mut statement = conn.prepare(&sql)?;
    let mut rows = statement.query(rusqlite::params_from_iter(values))?;
    let mut ids = Vec::new();
    let mut total = 0_u64;
    let end = limit.map(|limit| u64::from(offset) + u64::from(limit));
    while let Some(row) = rows.next()? {
        let music_id: String = row.get(0)?;
        hash.update(&(music_id.len() as u64).to_le_bytes());
        hash.update(music_id.as_bytes());
        let member: Option<i64> = row.get(1)?;
        if let Some(id) = member {
            hash.update(&id.to_le_bytes());
        }
        // A public slot can keep the same representative while a grant
        // is withdrawn. Continuations must then refresh the earlier page.
        if let Some(origins) = row.get_ref(2)?.as_str_or_null()? {
            hash.update(origins.as_bytes());
        }
        if total >= u64::from(offset) && end.is_none_or(|end| total < end) {
            ids.push((music_id, member));
        }
        total += 1;
    }
    Ok(MemberWindow {
        ids,
        total,
        revision: hash.finalize().to_hex().to_string(),
    })
}

pub(super) fn member_page(
    conn: &Connection,
    scope: &CatalogViewScope,
    id: &str,
    offset: u32,
    limit: Option<u32>,
    public: bool,
) -> Result<MemberPage> {
    let window = ordered_ids(conn, scope, id, offset, limit, public)?;
    let mut metas = HashMap::new();
    // Also serve complete Queue consumers without exceeding SQLite's bind limit.
    for ids in window.ids.chunks(256) {
        let bindings = (1..=ids.len()).map(|i| format!("?{i}")).collect::<Vec<_>>().join(",");
        let sql = format!("SELECT {META_COLUMNS_M} FROM catalog_music m WHERE m.id IN ({bindings})");
        let mut statement = conn.prepare(&sql)?;
        for meta in statement.query_map(
            rusqlite::params_from_iter(ids.iter().map(|(id, _)| id)),
            row_to_music_meta,
        )? {
            let meta = meta?;
            metas.insert(meta.id.to_string(), meta);
        }
    }
    let mut items = window
        .ids
        .iter()
        .map(|(id, _)| {
            metas
                .get(id)
                .cloned()
                .context("catalog member metadata unavailable in current scope")
        })
        .collect::<Result<Vec<_>>>()?;
    rows::project(conn, items.iter_mut().zip(window.ids.iter().map(|(_, member)| *member)))?;
    Ok(MemberPage {
        items,
        total: window.total,
        revision: window.revision,
    })
}

pub(super) fn tracks(
    conn: &Connection,
    scope: &CatalogViewScope,
    id: &str,
    offset: u32,
    limit: Option<u32>,
    public: bool,
) -> Result<(Vec<MusicMeta>, u64)> {
    let page = member_page(conn, scope, id, offset, limit, public)?;
    Ok((page.items, page.total))
}
