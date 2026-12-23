//! A view chooses occurrences before reducing them to a release position.
//! A list entry and an effective file remain distinct from that visible row.
use anyhow::{Context, Result, ensure};
use lianyin_share::structs::{
    music::{MusicId, MusicMeta, TrackSelection},
    query::CatalogViewScope,
    resource::ResourceSourceBasis,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogRange {
    All,
    Personal,
    Direct,
}

impl CatalogRange {
    pub fn new(personal: bool, has_file: bool) -> Self {
        if personal {
            Self::Personal
        } else if has_file {
            Self::Direct
        } else {
            Self::All
        }
    }
}
impl From<bool> for CatalogRange {
    fn from(has_file: bool) -> Self {
        Self::new(false, has_file)
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Scope<'a> {
    All,
    Personal,
    Direct,
    Library(&'a str),
    Tree(&'a str),
}

impl<'a> Scope<'a> {
    pub(crate) fn new(library: &'a str, range: CatalogRange) -> Self {
        if !library.is_empty() {
            Self::Library(library)
        } else if range == CatalogRange::Personal {
            Self::Personal
        } else if range == CatalogRange::Direct {
            Self::Direct
        } else {
            Self::All
        }
    }

    pub(crate) fn from_view(view: &'a CatalogViewScope) -> Self {
        Self::new(&view.library_id, CatalogRange::new(view.personal, view.has_file))
    }
    pub(crate) fn library(&self) -> Option<&'a str> {
        match self {
            Self::Library(id) | Self::Tree(id) => Some(id),
            _ => None,
        }
    }

    /// The projected identity can be an integer position or a raw legacy
    /// MusicId. SQLite keeps these separate even when ordered together.
    fn inputs(&self) -> &'static str {
        match self {
            Self::All => "SELECT m.rowid AS music_rowid,m.id AS music_id,p.id AS member_id,COALESCE(p.position_id,m.id) AS track,m.id AS raw_music_id
                           FROM catalog_music m LEFT JOIN catalog_position_member p ON p.music_id=m.id",
            Self::Library(_) => "SELECT music_id,member_id,track,raw_music_id FROM catalog_library_track WHERE library_id=?1",
            Self::Tree(_) => "SELECT music_id,member_id,track,raw_music_id FROM catalog_library_track WHERE library_id IN (
                  WITH RECURSIVE tree(id) AS (SELECT ?1 UNION ALL SELECT l.id FROM library l JOIN tree p ON l.parent_id=p.id) SELECT id FROM tree)",
            Self::Personal => "SELECT music_id,member_id,track,raw_music_id FROM catalog_personal_entry",
            Self::Direct => "SELECT r.music_id,COALESCE(p.id,r.member_id),COALESCE(p.position_id,r.track),e.music_id
                FROM catalog_direct_entry e CROSS JOIN catalog_reference r ON r.raw_music_id=e.music_id
                LEFT JOIN catalog_position_member p ON p.id=e.member_id AND p.music_id=r.music_id",
        }
    }

    /// Only repeated lookups need a resolved file index. Filter raw occurrences
    /// first, then let SQLite index the narrow result once per statement.
    pub(in crate::db::sqlite_store) fn lookup_cte(self, public: bool, wanted: Option<&str>) -> String {
        if !public && matches!(self, Self::All) {
            // The unfiltered catalog already has a file index.
            return format!("WITH lookup AS NOT MATERIALIZED ({})", self.inputs());
        }
        let grants = if public {
            super::super::catalog_scope::public_catalog_scope_cte(self.library().map(|_| "?1"))
        } else {
            self.scoped_cte()
        };
        let (files, filter) = wanted.map_or_else(Default::default, |sql| {
            (candidate_files(sql), "WHERE raw_music_id IN candidate_files")
        });
        // COALESCE on redirected IDs loses text affinity, preventing indexed
        // probes from the TEXT music_id columns of credits and search hits.
        format!(
            "{grants}{files}, lookup AS MATERIALIZED (
              SELECT CAST(music_id AS TEXT) AS music_id,member_id,track,raw_music_id FROM scoped {filter})"
        )
    }

    fn scoped_cte(&self) -> String {
        format!(
            "WITH scoped(music_id,member_id,track,raw_music_id) AS NOT MATERIALIZED ({})",
            self.inputs()
        )
    }

    /// Qualify through catalog_music once. The rowid is only a handle within
    /// this statement. Keep the narrow projection when both page and total use it.
    pub(crate) fn projection(&self, public: bool, include_total: bool) -> String {
        let reuse = if include_total { "MATERIALIZED" } else { "" };
        let chosen = format!("visible(music_rowid,member_id) AS {reuse}");
        if public {
            // Use one granted description per file for display and sorting.
            // All granted origins are sent separately, without local handles.
            return format!(
                "{}, {chosen} (SELECT m.rowid,MIN(s.member_id)
                    FROM scoped s CROSS JOIN catalog_music m ON m.id=s.music_id GROUP BY s.music_id)",
                super::super::catalog_scope::public_catalog_scope_cte(Some("?1"))
            );
        }
        if matches!(self, Self::All) {
            // Only ambiguous files and aliases can need another row. Keep
            // this preselection off searches, which already have the hit ids.
            return format!(
                "WITH {chosen} (SELECT music_rowid,member_id FROM ({}) WHERE member_id IS NULL OR member_id=track
                 UNION ALL SELECT MIN(m.rowid),NULL FROM (
                    SELECT music_id FROM catalog_position_member GROUP BY music_id
                      HAVING MIN(position_id)<>MAX(position_id) OR MAX(reference_id=music_id)=0
                    UNION ALL
                    SELECT d.previous_id FROM music_identity_redirect d
                      WHERE EXISTS(SELECT 1 FROM catalog_position_member p WHERE p.music_id=d.effective_id)
                 ) e CROSS JOIN catalog_unresolved r ON r.raw_music_id=e.music_id
                   CROSS JOIN music m ON m.id=r.raw_music_id WHERE m.queue_only=0 GROUP BY r.music_id)",
                self.inputs()
            );
        }
        // With one MIN, SQLite takes both bare columns from the same row.
        // Prefer a visible anchor; a different scope can have a different
        // representative without exposing a file outside that scope.
        format!(
            "{}, selection AS (SELECT CASE WHEN member_id IS NULL THEN raw_music_id ELSE music_id END AS id,member_id,
            MIN(CASE WHEN member_id=track THEN 0 ELSE COALESCE(member_id,raw_music_id) END) AS priority
             FROM scoped GROUP BY track),
             {chosen} (SELECT m.rowid,t.member_id FROM selection t CROSS JOIN music m ON m.id=t.id AND m.queue_only=0)",
            self.scoped_cte()
        )
    }
}

/// An original entry and the spelling it shares can have different ids.
/// Before the bounded 030 backfill, an existing index still names its own member.
pub(in crate::db::sqlite_store) fn edition_join(member: &str) -> String {
    format!(
        "LEFT JOIN catalog_edition_index ek ON ek.id=(
        SELECT COALESCE(p.edition_id,p.id) FROM catalog_position_member p WHERE p.id={member})"
    )
}

/// Include raw aliases of the requested files. The actual scope still owns
/// visibility and which redirects it may follow, including for public reads.
pub(in crate::db::sqlite_store) fn candidate_files(wanted: &str) -> String {
    format!(
        ", wanted(music_id) AS MATERIALIZED ({wanted}),
        candidate_files(music_id) AS NOT MATERIALIZED (
            SELECT music_id FROM wanted UNION ALL
            SELECT d.previous_id FROM wanted w CROSS JOIN music_identity_redirect d ON d.effective_id=w.music_id)"
    )
}

pub(crate) fn current_selection(conn: &Connection, music: &MusicId, member: i64) -> Result<Option<TrackSelection>> {
    Ok(conn
        .prepare_cached("SELECT members FROM catalog_track_selection WHERE id=?1 AND music_id=?2")?
        .query_row(params![member, music], |r| {
            Ok(TrackSelection {
                member_id: member,
                members: r.get(0)?,
            })
        })
        .optional()?)
}

pub(crate) fn check(conn: &Connection, music: &MusicId, selected: &TrackSelection) -> Result<bool> {
    Ok(current_selection(conn, music, selected.member_id)?.as_ref() == Some(selected))
}

pub(crate) fn resolve(
    conn: &Connection,
    music: &MusicId,
    raw: &MusicId,
    selected: Option<&TrackSelection>,
) -> Result<Option<TrackSelection>> {
    if let Some(choice) = selected {
        ensure!(check(conn, music, choice)?, "catalog_selection_changed");
        return Ok(Some(choice.clone()));
    }
    // An ambiguous MusicId is still a valid legacy reference. Do not turn
    // an unspecified choice into the current representative.
    Ok(conn
        .prepare_cached(
            "SELECT p.id,p.members FROM catalog_reference r JOIN catalog_track_selection p ON p.id=r.member_id
              WHERE r.raw_music_id=?2 AND r.music_id=?1",
        )?
        .query_row(params![music, raw], |r| {
            Ok(TrackSelection {
                member_id: r.get(0)?,
                members: r.get(1)?,
            })
        })
        .optional()?)
}

// Fetch just the handles on this page. Raw tags distinguish editions of a
// shared file; the adopted fields of an unambiguous song stay authoritative.
pub(crate) fn project<'a>(
    conn: &Connection,
    items: impl IntoIterator<Item = (&'a mut MusicMeta, Option<i64>)>,
) -> Result<()> {
    let selected: Vec<_> = items.into_iter().filter_map(|(m, id)| id.map(|id| (m, id))).collect();
    let data = selection_data(conn, selected.iter().map(|(_, id)| *id))?;
    for (m, id) in selected {
        let row = data.get(&id).context("catalog_selection_changed")?;
        ensure!(m.id == row.file, "catalog_selection_changed");
        row.apply(m);
    }
    Ok(())
}

struct SelectionData {
    file: MusicId,
    position: i64,
    choice: TrackSelection,
    edition: Option<ResourceSourceBasis>,
}

impl SelectionData {
    fn apply(&self, m: &mut MusicMeta) {
        m.selection = Some(self.choice.clone());
        if let Some(basis) = &self.edition {
            m.apply_edition(basis);
        }
    }
}

fn selection_data(conn: &Connection, ids: impl Iterator<Item = i64>) -> Result<HashMap<i64, SelectionData>> {
    let ids: Vec<_> = ids.collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut stmt = conn.prepare_cached(
        "SELECT s.id,s.music_id,s.members,CASE WHEN ek.id IS NOT NULL THEN s.evidence END,s.position_id
          FROM catalog_track_selection s LEFT JOIN catalog_edition_index ek ON ek.id=COALESCE(s.edition_id,s.id)
          WHERE s.id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut rows = stmt.query([serde_json::to_string(&ids)?])?;
    let mut data = HashMap::with_capacity(ids.len());
    while let Some(r) = rows.next()? {
        let id: i64 = r.get(0)?;
        let basis = r
            .get::<_, Option<String>>(3)?
            .as_deref()
            .map(serde_json::from_str::<ResourceSourceBasis>)
            .transpose()?;
        data.insert(
            id,
            SelectionData {
                file: r.get(1)?,
                position: r.get(4)?,
                choice: TrackSelection {
                    member_id: id,
                    members: r.get(2)?,
                },
                edition: basis,
            },
        );
    }
    Ok(data)
}

impl super::SqliteStore {
    pub(crate) fn selection_current(&self, music: &MusicId, selection: &TrackSelection) -> Result<bool> {
        let conn = self.query_connection("selection_current")?;
        let Some(owner) = super::super::resource::resolve_identity_in_conn(&conn, music)? else {
            return Ok(false);
        };
        check(&conn, &owner, selection)
    }

    /// Preserve the publisher's order and address. A page may contain more
    /// than one file per position, or several releases on one file.
    pub(crate) fn project_catalog_response(
        &self,
        items: Vec<MusicMeta>,
        admitted: &[(usize, i64)],
    ) -> Result<Vec<crate::db::IncomingCatalogTrack>> {
        use crate::db::IncomingCatalogTrack;
        let data = {
            let conn = self.conn.lock().map_err(|e| anyhow::anyhow!("Lock error: {e}"))?;
            selection_data(&conn, admitted.iter().map(|(_, id)| *id))?
        };
        let mut remaining = admitted;
        let mut tracks = Vec::with_capacity(items.len());
        for (slot, mut meta) in items.into_iter().enumerate() {
            let n = remaining.iter().take_while(|(index, _)| *index == slot).count();
            let (entries, rest) = remaining.split_at(n);
            remaining = rest;
            let mut position = None;
            if let Some(((_, last), others)) = entries.split_last() {
                for (_, id) in others {
                    let entry = data.get(id).context("catalog_selection_changed")?;
                    let mut other = meta.clone();
                    entry.apply(&mut other);
                    tracks.push(IncomingCatalogTrack {
                        slot,
                        position: Some(entry.position),
                        meta: other,
                    });
                }
                let entry = data.get(last).context("catalog_selection_changed")?;
                entry.apply(&mut meta);
                position = Some(entry.position);
            }
            tracks.push(IncomingCatalogTrack { slot, position, meta });
        }
        Ok(tracks)
    }
}

/// Only multi-edition files need extra directory credits, including on upgrade.
pub(super) fn refresh_editions(conn: &Connection, files: &std::collections::BTreeSet<MusicId>) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    let files = serde_json::to_string(files)?;
    conn.prepare_cached(
        "DELETE FROM catalog_edition_index WHERE id IN (
                SELECT id FROM catalog_position_member WHERE music_id IN (SELECT value FROM json_each(?1)))",
    )?
    .execute([&files])?;
    conn.prepare_cached(
        "DELETE FROM catalog_object_member
        WHERE edition_id IS NOT NULL AND music_id IN (SELECT value FROM json_each(?1))",
    )?
    .execute([&files])?;
    let mut stmt = conn.prepare_cached(
        "SELECT p.id,p.music_id,p.evidence,a.namespace,b.namespace,p.issuer
           FROM catalog_alternate_edition p
           LEFT JOIN catalog_adopted_basis a ON a.music_id=p.music_id AND a.group_key='artist'
           LEFT JOIN catalog_adopted_basis b ON b.music_id=p.music_id AND b.group_key='release'
          WHERE p.music_id IN (SELECT value FROM json_each(?1))",
    )?;
    let mut entries = stmt.query([&files])?;
    while let Some(r) = entries.next()? {
        let mut meta = MusicMeta {
            id: r.get(1)?,
            ..Default::default()
        };
        meta.apply_edition(&serde_json::from_str(r.get_ref(2)?.as_str()?)?);
        let id = r.get(0)?;
        index_edition(conn, id, &meta)?;
        let owner = format!("edition:{id}");
        let credit = serde_json::to_string(&super::track_credit(&meta))?;
        let issuer: String = r.get(5)?;
        let remote = (!issuer.is_empty() && issuer != "legacy").then(|| format!("remote:{issuer}"));
        for (column, group) in [(3, "artist"), (4, "release")] {
            if let Some(namespace) = remote.as_ref().or(r.get::<_, Option<String>>(column)?.as_ref()) {
                super::attach_credits(conn, &meta, namespace, group, &credit, Some(&owner))?;
            }
        }
        conn.prepare_cached("UPDATE catalog_object_member SET edition_id=?1 WHERE music_id=?2 AND namespace=?3")?
            .execute(params![id, meta.id, owner])?;
    }
    Ok(())
}

fn index_edition(conn: &Connection, member: i64, meta: &MusicMeta) -> Result<()> {
    use super::super::music::{MusicNormFields, MusicSearchKeyFields};
    let k = MusicSearchKeyFields::from_meta(meta);
    conn.prepare_cached(
        "INSERT INTO catalog_edition_index VALUES(
        ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
    )?
    .execute(params![
        member,
        k.title_exact,
        k.title_sort,
        k.title_script_bucket,
        k.title_script_local_key,
        k.artist_sort,
        k.artist_script_bucket,
        k.artist_script_local_key,
        k.album_sort,
        k.album_script_bucket,
        k.album_script_local_key,
        k.album_artist_sort,
        k.album_artist_script_bucket,
        k.album_artist_script_local_key,
        meta.disc_number,
        meta.track_number,
        meta.artist_letter
    ])?;
    let n = MusicNormFields::from_meta(meta);
    conn.prepare_cached(
        "INSERT INTO catalog_edition_fts(rowid,title_original,artist_original,album_original,
          album_artist_original,title_norm,artist_norm,album_norm,album_artist_norm)
          VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9)",
    )?
    .execute(params![
        member,
        n.title_original,
        n.artist_original,
        n.album_original,
        n.album_artist_original,
        n.title,
        n.artist,
        n.album,
        n.album_artist
    ])?;
    Ok(())
}
