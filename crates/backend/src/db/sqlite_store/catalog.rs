//! Adopted directory objects. Resource identity and queue snapshots stay with their owners.
mod cleanup;
#[cfg(test)]
mod cleanup_tests;
mod credits;
pub(super) mod positions;
pub(crate) mod rows;
use std::collections::BTreeSet;

use anyhow::{Context, Result, ensure};
use lianyin_share::structs::music::{ArtistCreditMember, CatalogIdentifier, CatalogIdentifierKind, MusicId, MusicMeta};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use rusqlite_migration::{HookError, HookResult};
use uuid::Uuid;

use super::{SqliteStore, music};

pub(super) fn migrate(tx: &Transaction<'_>) -> HookResult {
    let result = (|| -> Result<()> {
        let rows = tx
            .prepare("SELECT music.*, NULL AS content_digest FROM music ORDER BY id")?
            .query_map([], |row| {
                Ok((music::row_to_music_meta(row)?, row.get::<_, String>("detail")?))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (mut meta, detail) in rows {
            let detail: lianyin_share::structs::music::MusicDetail = serde_json::from_str(&detail)?;
            for (key, kind) in [
                ("MusicBrainzAlbumId", CatalogIdentifierKind::Release),
                ("MusicBrainzReleaseGroupId", CatalogIdentifierKind::ReleaseGroup),
                ("MusicBrainzRecordingId", CatalogIdentifierKind::Recording),
                ("MusicBrainzReleaseTrackId", CatalogIdentifierKind::ReleaseTrack),
            ] {
                if let Some(value) = detail
                    .extra_tags
                    .get(key)
                    .filter(|value| Uuid::parse_str(value).is_ok())
                {
                    meta.release.identifiers.push(CatalogIdentifier {
                        kind,
                        authority: "musicbrainz".into(),
                        value: value.clone(),
                    });
                }
            }
            meta.artist_credit.members = track_credit(&meta);
            if !meta.album_artist.is_empty() {
                meta.release.credit.members = vec![ArtistCreditMember {
                    name: meta.album_artist.clone(),
                    ..Default::default()
                }];
                meta.release.credit.display = meta.album_artist.clone();
            }
            for (key, credit) in [
                ("MusicBrainzArtistId", &mut meta.artist_credit),
                ("MusicBrainzAlbumArtistId", &mut meta.release.credit),
            ] {
                if let Some(value) = detail
                    .extra_tags
                    .get(key)
                    .filter(|value| Uuid::parse_str(value).is_ok())
                {
                    let id = CatalogIdentifier {
                        kind: CatalogIdentifierKind::Artist,
                        authority: "musicbrainz".into(),
                        value: value.clone(),
                    };
                    if credit.members.len() == 1 {
                        credit.members[0].identifiers.push(id);
                    } else {
                        credit.unassigned_identifiers.push(id);
                    }
                }
            }
            if let Some(date) = detail.extra_tags.get("OriginalDate") {
                meta.release.original_date = date.clone();
            }
            if let Some(date) = detail.extra_tags.get("ReleaseDate") {
                meta.release.release_date = date.clone();
            }
            // v8 retained one adopted catalog snapshot, not its input provenance.
            // Preserve its historical name grouping without claiming that any
            // current resource copy's root (or locator peer) supplied the values.
            let namespace = "legacy:catalog:v8";
            for group in ["artist", "release"] {
                install_basis(tx, &meta, namespace, group)?;
            }
            write_evidence(tx, &meta)?;
            for group in ["artist", "release"] {
                attach_credits(
                    tx,
                    &meta,
                    namespace,
                    group,
                    &serde_json::to_string(&track_credit(&meta))?,
                    None,
                )?;
            }
            super::search_index::refresh_adopted_text(tx, &meta)?;
        }
        Ok(())
    })();
    result.map_err(|error| HookError::Hook(error.to_string()))
}

pub(super) fn install_basis(conn: &Connection, meta: &MusicMeta, namespace: &str, group: &str) -> Result<()> {
    conn.execute("INSERT INTO catalog_adopted_basis(music_id,namespace,group_key,fallback_credit) VALUES (?1,?2,?3,?4) ON CONFLICT(music_id,group_key) DO UPDATE SET namespace=excluded.namespace,fallback_credit=excluded.fallback_credit",params![meta.id,namespace,group,serde_json::to_string(&track_credit(meta))?])?;
    Ok(())
}

pub(super) fn adopted_groups(conn: &Connection, before: &MusicMeta, after: &MusicMeta, namespace: &str) -> Result<()> {
    use lianyin_share::structs::catalog_metadata::{CatalogMetadata, MetadataGroup};
    let before = CatalogMetadata {
        meta: before.clone(),
        ..Default::default()
    };
    let after = CatalogMetadata {
        meta: after.clone(),
        ..Default::default()
    };
    for group in [MetadataGroup::Artist, MetadataGroup::Release] {
        if before.group_value(group)? != after.group_value(group)? {
            install_basis(conn, &after.meta, namespace, group.key())?;
        }
    }
    Ok(())
}

pub(super) fn instance_namespace(
    conn: &Connection,
    instance: lianyin_share::structs::resource::ResourceInstanceId,
) -> Result<String> {
    let root: Option<String>=conn.query_row("WITH RECURSIVE ancestors(id,parent_id) AS (SELECT l.id,l.parent_id FROM library l JOIN music_resource_instance r ON r.library_id=l.id WHERE r.id=?1 UNION ALL SELECT l.id,l.parent_id FROM library l JOIN ancestors a ON l.id=a.parent_id) SELECT id FROM ancestors WHERE parent_id IS NULL",[instance],|r|r.get(0)).optional()?;
    Ok(root
        .map(|root| format!("local:{root}"))
        .unwrap_or_else(|| "local:unscoped".into()))
}

pub(super) fn initialize_local_basis(conn: &Connection, music: &lianyin_share::structs::music::Music) -> Result<()> {
    let instance: Option<lianyin_share::structs::resource::ResourceInstanceId> = conn
        .query_row(
            "SELECT id FROM music_resource_instance WHERE local_path=?1 AND music_id=?2",
            params![
                lianyin_share::normalize_path_string(&music.private.local_path),
                music.meta.id
            ],
            |r| r.get(0),
        )
        .optional()?;
    let namespace = instance
        .map(|id| instance_namespace(conn, id))
        .transpose()?
        .unwrap_or_else(|| "local:unscoped".into());
    for group in ["artist", "release"] {
        conn.execute(
            "INSERT INTO catalog_adopted_basis(music_id,namespace,group_key,fallback_credit) VALUES (?1,?2,?3,?4) ON CONFLICT DO NOTHING",
            params![music.meta.id, namespace, group, serde_json::to_string(&track_credit(&music.meta))?],
        )?;
    }
    Ok(())
}

pub(super) fn initialize_independent_basis(conn: &Connection, meta: &MusicMeta) -> Result<()> {
    // Generic accepted catalog input has no proven publisher/root provenance.
    // Keep it useful without treating a locator alias as an adoption source.
    for group in ["artist", "release"] {
        conn.execute("INSERT INTO catalog_adopted_basis(music_id,namespace,group_key,fallback_credit) SELECT ?1,?2,?3,?4 WHERE NOT EXISTS(SELECT 1 FROM catalog_adopted_basis WHERE music_id=?1 AND group_key=?3)",
            params![meta.id,format!("catalog:music:{}",meta.id),group,serde_json::to_string(&track_credit(meta))?])?;
    }
    Ok(())
}

pub(super) fn save_evidence(conn: &Connection, meta: &MusicMeta) -> Result<()> {
    write_evidence(conn, meta)?;
    refresh(conn, meta)
}
fn write_evidence(conn: &Connection, meta: &MusicMeta) -> Result<()> {
    conn.execute(
        "UPDATE music SET artist_credit = ?2, release_evidence = ?3 WHERE id = ?1",
        params![
            meta.id,
            serde_json::to_string(&meta.artist_credit)?,
            serde_json::to_string(&meta.release)?
        ],
    )?;
    Ok(())
}

fn object_keys(
    namespace: &str,
    kind: &str,
    identifiers: &[CatalogIdentifier],
    fallback: &str,
) -> Result<Vec<(String, String, bool)>> {
    let expected = if kind == "artist" {
        CatalogIdentifierKind::Artist
    } else {
        CatalogIdentifierKind::Release
    };
    let mut reliable = identifiers
        .iter()
        .filter(|id| {
            id.kind == expected
                && !id.value.trim().is_empty()
                && (id.authority != "musicbrainz" || Uuid::parse_str(&id.value).is_ok())
        })
        .collect::<Vec<_>>();
    reliable.sort_by(|a, b| (&a.authority, &a.value).cmp(&(&b.authority, &b.value)));
    if reliable
        .windows(2)
        .any(|pair| pair[0].authority == pair[1].authority && pair[0].value != pair[1].value)
    {
        return Ok(vec![(
            namespace.into(),
            serde_json::to_string(&(fallback, identifiers))?,
            false,
        )]);
    }
    if reliable.is_empty() {
        return Ok(vec![(namespace.into(), fallback.into(), false)]);
    }
    reliable.dedup_by(|a, b| a.authority == b.authority && a.value == b.value);
    reliable
        .into_iter()
        .map(|id| {
            let scope = if id.authority == "musicbrainz" {
                "global:musicbrainz"
            } else {
                namespace
            };
            Ok((
                scope.into(),
                serde_json::to_string(&(id.authority.as_str(), id.value.as_str()))?,
                true,
            ))
        })
        .collect()
}

fn attach(
    conn: &Connection,
    meta: &MusicMeta,
    namespace: &str,
    kind: &str,
    name: &str,
    identifiers: &[CatalogIdentifier],
    fallback: &str,
    role: &str,
    position: usize,
    edition: Option<&str>,
) -> Result<Option<String>> {
    if name.trim().is_empty() {
        return Ok(None);
    }
    let id = ensure_object(conn, namespace, kind, identifiers, fallback)?;
    let sort = crate::search::build_script_sort_parts(name);
    let namespace = edition.unwrap_or(namespace);
    // This insert also runs inside migration 009. Additional credits are
    // linked in the 024 edition refresh after both credit groups are written.
    conn.execute("INSERT INTO catalog_object_member(object_id,music_id,namespace,role,position,name,exact_key,sort_key,script_bucket,script_local_key)
          VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)
          ON CONFLICT DO UPDATE SET name=excluded.name,exact_key=excluded.exact_key,sort_key=excluded.sort_key,
           script_bucket=excluded.script_bucket,script_local_key=excluded.script_local_key",
        params![id,meta.id,namespace,role,position as i64,name,crate::search::build_exact_match_key(name),sort.sort_key,sort.script_bucket.as_i64(),sort.script_local_key])?;
    Ok(Some(id))
}

fn ensure_object(
    conn: &Connection,
    namespace: &str,
    kind: &str,
    identifiers: &[CatalogIdentifier],
    fallback: &str,
) -> Result<String> {
    let mut keys = object_keys(namespace, kind, identifiers, fallback)?;
    let lookup = |keys: &[(String, String, bool)]| -> Result<BTreeSet<String>> {
        let mut objects = BTreeSet::new();
        for (scope, key, _) in keys {
            if let Some(id) = conn
                .query_row(
                    "SELECT object_id FROM catalog_object_key WHERE kind=?1 AND namespace=?2 AND evidence_key=?3",
                    params![kind, scope, key],
                    |row| row.get::<_, String>(0),
                )
                .optional()?
            {
                objects.insert(id);
            }
        }
        Ok(objects)
    };
    let mut found = lookup(&keys)?;
    let canonical_conflict = if let Some(object) = found.iter().next().filter(|_| found.len() == 1) {
        // Native/source identifiers may legitimately be many-to-one. Only the
        // canonical MusicBrainz evidence establishes a known contradiction.
        keys.iter()
            .filter(|(scope, _, reliable)| scope == "global:musicbrainz" && *reliable)
            .try_fold(false, |conflict, (_, key, _)| -> Result<bool> {
                Ok(conflict || conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM catalog_object_key WHERE object_id=?1 AND kind=?2 AND namespace='global:musicbrainz' AND reliable=1 AND evidence_key<>?3)",
                    params![object, kind, key],
                    |row| row.get::<_, bool>(0),
                )?)
            })?
    } else {
        false
    };
    if found.len() > 1 || canonical_conflict {
        // Conflicting already-known identities are not permission to merge them.
        // Retain this adopted member as an unmatched scoped object; never steal
        // either reliable key or invalidate the independently known objects.
        keys = vec![(
            namespace.into(),
            serde_json::to_string(&("conflicting", fallback, identifiers))?,
            false,
        )];
        found = lookup(&keys)?;
    }
    let id = if let Some(id) = found.into_iter().next() {
        id
    } else {
        let id = Uuid::now_v7().to_string();
        conn.execute("INSERT INTO catalog_object(id,kind) VALUES (?1,?2)", params![id, kind])?;
        id
    };
    for (scope, key, reliable) in keys {
        conn.execute("INSERT INTO catalog_object_key(kind,namespace,evidence_key,object_id,reliable) VALUES (?1,?2,?3,?4,?5) ON CONFLICT DO NOTHING",
            params![kind,scope,key,id,reliable])?;
    }
    Ok(id)
}

fn record_successor(conn: &Connection, old: &str, next: &str) -> Result<()> {
    // A projected member can move independently. Never redirect the
    // underlying artist or all its keys on the strength of that credit.
    if old == next
        || conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM catalog_credit_origin WHERE source_id=?1 OR object_id=?1)")?
            .query_row([old], |r| r.get::<_, bool>(0))?
    {
        return Ok(());
    }
    let remaining: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM catalog_object_member WHERE object_id=?1)",
        [old],
        |r| r.get(0),
    )?;
    if remaining {
        let residual = Uuid::now_v7().to_string();
        conn.execute(
            "INSERT INTO catalog_object SELECT ?2,kind FROM catalog_object WHERE id=?1",
            params![old, residual],
        )?;
        conn.execute(
            "UPDATE catalog_object_member SET object_id=?2 WHERE object_id=?1",
            params![old, residual],
        )?;
        conn.execute(
            "UPDATE catalog_object_key SET object_id=?2 WHERE object_id=?1",
            params![old, residual],
        )?;
        conn.execute(
            "INSERT INTO catalog_object_successor(previous_id,successor_id) VALUES (?1,?2) ON CONFLICT DO NOTHING",
            params![old, residual],
        )?;
    }
    if !remaining {
        conn.execute(
            "UPDATE catalog_object_key SET object_id=?2 WHERE object_id=?1",
            params![old, next],
        )?;
    }
    conn.execute(
        "INSERT INTO catalog_object_successor(previous_id,successor_id) VALUES (?1,?2) ON CONFLICT DO NOTHING",
        params![old, next],
    )?;
    Ok(())
}

/// Convergence proves identical bytes, not a renamed album. Only equivalent
/// credits can inherit a link. Keep unrelated keys for later edition reads.
pub(super) fn converge_music(conn: &Connection, from: &MusicId, to: &MusicId) -> Result<()> {
    let equivalent = conn
        .prepare_cached(
            "SELECT DISTINCT a.source_id,b.source_id FROM catalog_source_credit a
          JOIN catalog_object_key ka ON ka.object_id=a.source_id AND ka.reliable=0
          JOIN catalog_source_credit b ON b.music_id=?2
          JOIN catalog_object_key kb ON kb.object_id=b.source_id AND kb.kind=ka.kind AND kb.evidence_key=ka.evidence_key AND kb.reliable=0
          WHERE a.music_id=?1 AND a.source_id<>b.source_id
            AND NOT EXISTS (SELECT 1 FROM catalog_object_key k WHERE k.object_id=a.source_id AND k.reliable=1)",
        )?
        .query_map(params![from, to], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    conn.execute("DELETE FROM catalog_object_member WHERE music_id=?1", [from])?;
    for (old, new) in equivalent {
        if !conn
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM catalog_object_member WHERE object_id=?1)")?
            .query_row([&old], |row| row.get::<_, bool>(0))?
        {
            record_successor(conn, &old, &new)?;
        }
    }
    Ok(())
}

fn track_credit(meta: &MusicMeta) -> Vec<ArtistCreditMember> {
    if !meta.artist_credit.members.is_empty() {
        return meta.artist_credit.members.clone();
    }
    let names = if meta.artists.is_empty() {
        vec![meta.artist.clone()]
    } else {
        meta.artists.clone()
    };
    names
        .into_iter()
        .map(|name| ArtistCreditMember {
            name,
            ..Default::default()
        })
        .collect()
}

pub(super) fn refresh(conn: &Connection, meta: &MusicMeta) -> Result<()> {
    let bases = conn
        .prepare("SELECT namespace,group_key,fallback_credit FROM catalog_adopted_basis WHERE music_id=?1 ORDER BY group_key")?
        .query_map([&meta.id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut releases = BTreeSet::new();
    for (namespace, group, fallback_credit) in bases {
        let role = if group == "artist" { "track" } else { "release" };
        let old = conn.prepare("SELECT DISTINCT m.source_id,o.kind FROM catalog_source_credit m JOIN catalog_object o ON o.id=m.source_id WHERE m.music_id=?1 AND m.role=?2 AND m.edition_id IS NULL")?
            .query_map(params![meta.id,role], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        conn.execute(
            "DELETE FROM catalog_object_member WHERE music_id=?1 AND role=?2 AND edition_id IS NULL",
            params![meta.id, role],
        )?;
        attach_credits(conn, meta, &namespace, &group, &fallback_credit, None)?;
        // Resolve every new identity before considering successors. Credit order
        // is a member property, never evidence that one artist became another.
        let new = conn.prepare("SELECT DISTINCT m.source_id,o.kind FROM catalog_source_credit m JOIN catalog_object o ON o.id=m.source_id WHERE m.music_id=?1 AND m.role=?2 AND m.edition_id IS NULL")?
            .query_map(params![meta.id,role], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if old != new {
            releases.extend(
                old.iter()
                    .filter(|(_, kind)| kind == "release")
                    .map(|(id, _)| id.clone()),
            );
        }
        reconcile_members(conn, &old, &new)?;
    }
    positions::refresh_credits(conn, &meta.id, releases)
}

fn attach_credits(
    conn: &Connection,
    meta: &MusicMeta,
    namespace: &str,
    group: &str,
    fallback_credit: &str,
    edition: Option<&str>,
) -> Result<()> {
    let tracks = track_credit(meta);
    let release_artists = if meta.release.credit.members.is_empty() {
        if meta.album_artist.is_empty() {
            serde_json::from_str::<Vec<ArtistCreditMember>>(&fallback_credit)?
        } else {
            vec![ArtistCreditMember {
                name: meta.album_artist.clone(),
                ..Default::default()
            }]
        }
    } else {
        meta.release.credit.members.clone()
    };
    for (role, members) in [("track", &tracks), ("release", &release_artists)] {
        if (group == "artist") != (role == "track") {
            continue;
        }
        for (position, member) in members.iter().enumerate() {
            attach(
                conn,
                meta,
                namespace,
                "artist",
                &member.name,
                &member.identifiers,
                &serde_json::to_string(&member.name)?,
                role,
                position,
                edition,
            )?;
        }
    }
    if group != "artist" {
        let credit = release_artists.iter().map(|m| m.name.as_str()).collect::<Vec<_>>();
        let date = if meta.release.release_date.is_empty() {
            meta.year.to_string()
        } else {
            meta.release.release_date.clone()
        };
        let key = serde_json::to_string(&(&meta.album, credit, &meta.release.version, date))?;
        attach(
            conn,
            meta,
            namespace,
            "release",
            &meta.album,
            &meta.release.identifiers,
            &key,
            "release",
            0,
            edition,
        )?;
    }
    Ok(())
}
fn reconcile_members(conn: &Connection, old: &[(String, String)], new: &[(String, String)]) -> Result<()> {
    let old_set: BTreeSet<_> = old.iter().cloned().collect();
    let new_set: BTreeSet<_> = new.iter().cloned().collect();
    for (previous, kind) in old_set.difference(&new_set) {
        // A reliable external identity survives removing its credit; replacement
        // is not authority to redirect that identity to another artist/release.
        let reliable: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM catalog_object_key WHERE object_id=?1 AND reliable=1)",
            [previous],
            |r| r.get(0),
        )?;
        if reliable {
            continue;
        }
        for (next, next_kind) in new_set.difference(&old_set) {
            if kind == next_kind {
                record_successor(conn, previous, next)?;
            }
        }
    }
    Ok(())
}

pub(super) fn resolve(conn: &Connection, id: &str, kind: &str, public: bool) -> Result<String> {
    fn visit(
        conn: &Connection,
        id: &str,
        kind: &str,
        path: &mut BTreeSet<String>,
        leaves: &mut BTreeSet<String>,
    ) -> Result<()> {
        ensure!(path.insert(id.to_owned()), "catalog reference cycle; refresh required");
        let actual: String = conn
            .query_row("SELECT kind FROM catalog_object WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .context("catalog object unavailable; refresh required")?;
        ensure!(actual == kind, "catalog object type mismatch");
        let next = conn
            .prepare("SELECT successor_id FROM catalog_object_successor WHERE previous_id=?1")?
            .query_map([id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if next.is_empty() {
            leaves.insert(id.to_owned());
        }
        for next in next {
            visit(conn, &next, kind, path, leaves)?;
        }
        path.remove(id);
        Ok(())
    }
    let mut leaves = BTreeSet::new();
    visit(conn, id, kind, &mut BTreeSet::new(), &mut leaves)?;
    ensure!(leaves.len() == 1, "catalog object split; refresh required");
    let original = leaves.into_iter().next().unwrap();
    if public {
        Ok(original)
    } else {
        credits::resolve(conn, original)
    }
}

pub(super) mod query;

#[cfg(test)]
mod tests;

/// Source object IDs are scoped by the receiving connection. Never forward a
/// previous publisher's local ID as this publisher's directory identity.
pub(super) fn project_public_meta(conn: &Connection, meta: &mut MusicMeta, title_is_fallback: bool) -> Result<()> {
    use lianyin_share::structs::music::ArtistCreditMember;
    let edition = match &meta.selection {
        Some(selected) => conn
            .prepare_cached(
                "SELECT e.id FROM catalog_position_member p JOIN catalog_edition_index e
             ON e.id=COALESCE(p.edition_id,p.id) WHERE p.id=?1",
            )?
            .query_row([selected.member_id], |r| r.get::<_, i64>(0))
            .optional()?,
        None => None,
    };
    // A filename fallback on the primary record says nothing about another
    // edition's independently supplied title.
    if title_is_fallback && edition.is_none() {
        meta.title.clear();
    }
    if meta.artist_credit.members.is_empty() {
        let names = if meta.artists.is_empty() {
            vec![meta.artist.clone()]
        } else {
            meta.artists.clone()
        };
        meta.artist_credit.members = names
            .into_iter()
            .filter(|name| !name.is_empty())
            .map(|name| ArtistCreditMember {
                name,
                ..Default::default()
            })
            .collect();
        meta.artist_credit.display = meta.artists.join("; ");
    }
    let music_id = meta.id.clone();
    let source_id = |kind: &str, role: &str, position: usize| -> Result<String> {
        let ids = conn
            .prepare_cached(
                "SELECT DISTINCT r.source_id FROM catalog_source_credit r JOIN catalog_object o ON o.id=r.source_id
             WHERE r.music_id=?1 AND r.edition_id IS ?5 AND o.kind=?2 AND r.role=?3 AND r.position=?4
             ORDER BY r.source_id LIMIT 2",
            )?
            .query_map(params![music_id, kind, role, position as i64, edition], |r| {
                r.get::<_, String>(0)
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(if ids.len() == 1 {
            ids[0].clone()
        } else {
            format!("unmatched:{}:{kind}:{role}:{position}", music_id)
        })
    };
    for (position, member) in meta.artist_credit.members.iter_mut().enumerate() {
        member.identifiers.retain(|id| id.authority != "source");
        member.identifiers.push(CatalogIdentifier {
            kind: CatalogIdentifierKind::Artist,
            authority: "source".into(),
            value: source_id("artist", "track", position)?,
        });
    }
    for (position, member) in meta.release.credit.members.iter_mut().enumerate() {
        member.identifiers.retain(|id| id.authority != "source");
        member.identifiers.push(CatalogIdentifier {
            kind: CatalogIdentifierKind::Artist,
            authority: "source".into(),
            value: source_id("artist", "release", position)?,
        });
    }
    meta.release.identifiers.retain(|id| id.authority != "source");
    if !meta.album.is_empty() {
        meta.release.identifiers.push(CatalogIdentifier {
            kind: CatalogIdentifierKind::Release,
            authority: "source".into(),
            value: source_id("release", "release", 0)?,
        });
    }
    Ok(())
}

pub(super) fn migrate_editions(tx: &Transaction<'_>) -> HookResult {
    let result = (|| -> Result<()> {
        let ids = tx
            .prepare("SELECT DISTINCT music_id FROM catalog_alternate_edition")?
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<BTreeSet<MusicId>>>()?;
        rows::refresh_editions(tx, &ids)
    })();
    result.map_err(|e| HookError::Hook(e.to_string()))
}
