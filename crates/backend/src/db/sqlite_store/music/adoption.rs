//! Catalog descriptions have one adoption owner, independent of resource location.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use lianyin_share::structs::{
    catalog_metadata::{CatalogGroupDifference, CatalogMetadata, CatalogMetadataDifference, MetadataGroup},
    sharing::RemoteSource,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

use super::{Music, MusicId, MusicMeta, ScrapeStatus, SqliteStore};

pub(in crate::db::sqlite_store) trait MetadataSource {
    fn decision_scope(&self) -> String;
    fn namespace(&self) -> String;
    fn item_id(&self) -> &MusicId;
}
impl MetadataSource for RemoteSource {
    fn decision_scope(&self) -> String {
        self.endpoint_id.clone()
    }
    fn namespace(&self) -> String {
        format!("remote:{}", self.endpoint_id)
    }
    fn item_id(&self) -> &MusicId {
        &self.remote_id
    }
}
pub(in crate::db::sqlite_store) struct ExternalMetadataSource<'a> {
    pub root: &'a str,
    pub music_id: &'a MusicId,
}
impl MetadataSource for ExternalMetadataSource<'_> {
    fn decision_scope(&self) -> String {
        format!("external:{}", self.root)
    }
    fn namespace(&self) -> String {
        format!("external:{}", self.root)
    }
    fn item_id(&self) -> &MusicId {
        self.music_id
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GroupPolicy {
    /// Independently adopted values: compatible unknowns may still be filled.
    Adopted,
    /// Explicit user intent, including a deliberate empty value.
    Protected,
}

#[derive(Default)]
struct Maintenance {
    file_maintained: bool,
    groups: BTreeMap<MetadataGroup, GroupPolicy>,
    title_is_fallback: bool,
}

impl Maintenance {
    fn read(conn: &Connection, id: &MusicId) -> Result<Self> {
        let row = conn.query_row(
            "SELECT file_maintained, group_policy, title_is_fallback FROM music_metadata_maintenance WHERE music_id = ?1",
            [id],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, String>(1)?, row.get::<_, bool>(2)?)),
        ).optional()?;
        match row {
            Some((file_maintained, groups, title_is_fallback)) => Ok(Self {
                file_maintained,
                groups: serde_json::from_str(&groups).context("invalid catalog maintenance policy")?,
                title_is_fallback,
            }),
            // Generic/imported DTOs without explicit admission facts never gain
            // file-maintenance authority just because they contain a local path.
            None => Ok(Self::default()),
        }
    }

    fn save(&self, conn: &Connection, id: &MusicId) -> Result<()> {
        conn.execute(
            "INSERT INTO music_metadata_maintenance(music_id, file_maintained, group_policy, title_is_fallback) VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(music_id) DO UPDATE SET file_maintained = excluded.file_maintained, group_policy = excluded.group_policy, title_is_fallback = excluded.title_is_fallback \
             WHERE file_maintained <> excluded.file_maintained OR group_policy <> excluded.group_policy OR title_is_fallback <> excluded.title_is_fallback",
            params![id, self.file_maintained, serde_json::to_string(&self.groups)?, self.title_is_fallback],
        )?;
        Ok(())
    }
}

/// Only a specific business admission may initialize this fact. Re-observation
/// and acquisition of a copy cannot promote an existing independent catalog.
pub(in crate::db::sqlite_store) fn initialize(
    conn: &Connection,
    music: &Music,
    file_maintained: bool,
    title_is_fallback: bool,
) -> Result<()> {
    conn.execute(
        "INSERT INTO music_metadata_maintenance(music_id, file_maintained, title_is_fallback) VALUES (?1, ?2, ?3) ON CONFLICT(music_id) DO NOTHING",
        params![music.meta.id, file_maintained, title_is_fallback],
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
enum UpdateKind<'a> {
    FileExtraction,
    Independent,
    CatalogMerge(&'a Maintenance),
}

fn is_unknown<T: Default + Eq>(value: &T) -> bool {
    value == &T::default()
}

pub(in crate::db::sqlite_store) fn project_public_meta(conn: &Connection, meta: &mut MusicMeta) -> Result<()> {
    super::super::catalog::project_public_meta(conn, meta, Maintenance::read(conn, &meta.id)?.title_is_fallback)
}

fn group_value(metadata: &CatalogMetadata, group: MetadataGroup) -> Result<serde_json::Value> {
    Ok(metadata.group_value(group)?)
}

pub(in crate::db::sqlite_store) fn public_catalog_metadata(
    conn: &Connection,
    music: &Music,
) -> Result<(CatalogMetadata, Vec<MetadataGroup>)> {
    let maintenance = Maintenance::read(conn, &music.meta.id)?;
    let mut metadata = CatalogMetadata::from(music);
    super::super::catalog::project_public_meta(conn, &mut metadata.meta, maintenance.title_is_fallback)?;
    let empty = CatalogMetadata::default();
    let mut known_empty = Vec::new();
    for group in MetadataGroup::ALL {
        let protected = maintenance.groups.get(&group) == Some(&GroupPolicy::Protected);
        let extracted = maintenance.file_maintained
            && !maintenance.groups.contains_key(&group)
            && music.private.scrape_status == ScrapeStatus::Completed
            && group != MetadataGroup::Covers
            && !(group == MetadataGroup::Title && maintenance.title_is_fallback);
        if (protected || extracted) && group_value(&metadata, group)? == group_value(&empty, group)? {
            known_empty.push(group);
        }
    }
    Ok((metadata, known_empty))
}

// Structured evidence follows the enclosing group's all-or-nothing decision.
// Missing sort names, IDs and release precision can supplement compatible names.
fn merge_evidence_value(
    current: &serde_json::Value,
    incoming: &serde_json::Value,
    field: &str,
) -> Option<serde_json::Value> {
    use serde_json::Value;
    let empty =
        |value: &Value| value.is_null() || value.as_str() == Some("") || value.as_array().is_some_and(Vec::is_empty);
    if empty(current) {
        return Some(incoming.clone());
    }
    if empty(incoming) || current == incoming {
        return Some(current.clone());
    }
    match (current, incoming) {
        (Value::Object(a), Value::Object(b)) => {
            let mut merged = a.clone();
            for (key, value) in b {
                merged.insert(
                    key.clone(),
                    merge_evidence_value(a.get(key).unwrap_or(&Value::Null), value, key)?,
                );
            }
            Some(Value::Object(merged))
        }
        (Value::Array(a), Value::Array(b)) if field.contains("identifiers") => {
            let mut merged = a.clone();
            for value in b {
                if merged.contains(value) {
                    continue;
                }
                if merged.iter().any(|old| {
                    old["kind"] == value["kind"]
                        && old["authority"] == value["authority"]
                        && old["value"] != value["value"]
                }) {
                    return None;
                }
                merged.push(value.clone());
            }
            Some(Value::Array(merged))
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => a
            .iter()
            .zip(b)
            .map(|(a, b)| merge_evidence_value(a, b, field))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        _ => None,
    }
}
fn merge_field<T: Default + Eq + Clone + Serialize + for<'de> Deserialize<'de>>(
    current: &T,
    incoming: &T,
    structured: bool,
) -> Option<T> {
    if is_unknown(current) {
        return Some(incoming.clone());
    }
    if is_unknown(incoming) || current == incoming {
        return Some(current.clone());
    }
    if !structured {
        return None;
    }
    serde_json::from_value(merge_evidence_value(
        &serde_json::to_value(current).ok()?,
        &serde_json::to_value(incoming).ok()?,
        "",
    )?)
    .ok()
}

/// Unknowns have their existing DTO representation; a protected group supplies
/// the separate explicit-empty intent. A conflict prevents every fill in a group.
fn adopt_description(current: &mut Music, incoming: &Music, maintenance: &mut Maintenance, kind: UpdateKind<'_>) {
    macro_rules! group {
        ($group:ident; $($part:ident.$field:ident),+ $(,)?) => {{
            let group = MetadataGroup::$group;
            let policy = maintenance.groups.get(&group).copied();
            if policy != Some(GroupPolicy::Protected) {
                if matches!(kind, UpdateKind::FileExtraction) && maintenance.file_maintained && policy.is_none() {
                    $(current.$part.$field = incoming.$part.$field.clone();)+
                } else if $(merge_field(&current.$part.$field, &incoming.$part.$field, matches!(stringify!($field), "artist_credit" | "release")).is_some())&&+ {
                    let mut filled = false;
                    $(if let Some(merged) = merge_field(&current.$part.$field, &incoming.$part.$field, matches!(stringify!($field), "artist_credit" | "release")) {
                        filled |= current.$part.$field != merged;
                        current.$part.$field = merged;
                    })+
                    let independent = match kind {
                        UpdateKind::Independent => true,
                        UpdateKind::FileExtraction => false,
                        UpdateKind::CatalogMerge(source) => !source.file_maintained || source.groups.contains_key(&group),
                    };
                    if filled && maintenance.file_maintained && independent {
                        maintenance.groups.insert(group, GroupPolicy::Adopted);
                    }
                }
            }
        }};
    }

    // A scan's display fallback is not an adopted tag and cannot cause a conflict.
    let fallback = maintenance.title_is_fallback.then(|| current.meta.title.clone());
    if fallback.is_some() && maintenance.groups.get(&MetadataGroup::Title).is_none() {
        current.meta.title.clear();
    }
    group!(Title; meta.title);
    maintenance.title_is_fallback = false;
    if current.meta.title.is_empty()
        && let Some(fallback) = fallback
    {
        // Keep the useful display fallback without claiming it is a real tag.
        current.meta.title = fallback;
        maintenance.title_is_fallback = true;
    }
    group!(Artist; meta.artist, meta.artists, meta.artist_credit);
    group!(Release; meta.album, meta.album_artist, meta.track_number, meta.disc_number, meta.year, meta.release);
    group!(Covers; meta.cover_hash, meta.album_cover_hash);
    group!(Genre; meta.genre);
    group!(Credits; detail.composer, detail.lyricist);
    group!(Language; detail.language, detail.guess_language);
    group!(Comment; detail.comment);
    group!(Aliases; detail.alias);
    group!(ExtraTags; detail.extra_tags);
    group!(Bpm; detail.bpm);
    group!(Isrc; detail.isrc);
    group!(Publisher; detail.publisher);
    group!(Copyright; detail.copyright);

    // The grouping/sort letter is derived from the adopted display artist, not
    // independently adopted from a contradictory incoming credit.
    if current.meta.artist.is_empty() {
        current.meta.artist_letter.clear();
    } else if current.meta.artist == incoming.meta.artist && !incoming.meta.artist_letter.is_empty() {
        current.meta.artist_letter = incoming.meta.artist_letter.clone();
    }
}

pub(in crate::db::sqlite_store) fn adopt_remote_meta(
    conn: &Connection,
    current: &MusicMeta,
    incoming: &MusicMeta,
    source: &impl MetadataSource,
) -> Result<MusicMeta> {
    let mut maintenance = Maintenance::read(conn, &current.id)?;
    let mut adopted = Music {
        meta: current.clone(),
        ..Default::default()
    };
    let mut description = CatalogMetadata {
        meta: incoming.clone(),
        ..Default::default()
    };
    omit_processed_groups(conn, &current.id, source, &mut description)?;
    let incoming = Music {
        meta: description.meta,
        ..Default::default()
    };
    adopt_description(&mut adopted, &incoming, &mut maintenance, UpdateKind::Independent);
    // Summary technical facts only fill unknowns. Actual file extraction below
    // remains the owner of current local media facts.
    macro_rules! fill {
        ($($field:ident),+ $(,)?) => {$(
            if is_unknown(&adopted.meta.$field) {
                adopted.meta.$field = incoming.meta.$field.clone();
            }
        )+};
    }
    fill!(hash, quality, size, duration_ms, source, file_name);
    // Keep the declaration attached to this returned locator. It is consumed by
    // identity/alias installation after adoption, not by the description merge.
    adopted.meta.content_key = incoming.meta.content_key;
    adopted.meta.resource_facts = incoming.meta.resource_facts;
    adopted.meta.resource_scope_updates = incoming.meta.resource_scope_updates;
    adopted.meta.id = incoming.meta.id;
    maintenance.save(conn, &current.id)?;
    Ok(adopted.meta)
}

fn input_digest(metadata: &CatalogMetadata, group: MetadataGroup) -> Result<String> {
    Ok(blake3::hash(&serde_json::to_vec(&group_value(metadata, group)?)?)
        .to_hex()
        .to_string())
}

fn input_was_processed(
    conn: &Connection,
    music_id: &MusicId,
    source: &impl MetadataSource,
    incoming: &CatalogMetadata,
    group: MetadataGroup,
) -> Result<bool> {
    let digest = conn
        .query_row(
            "SELECT input_digest FROM music_metadata_decision \
         WHERE music_id = ?1 AND endpoint_id = ?2 AND remote_music_id = ?3 AND group_key = ?4",
            params![music_id, source.decision_scope(), source.item_id(), group.key()],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    Ok(digest.as_deref() == Some(input_digest(incoming, group)?.as_str()))
}

fn replace_group(current: &mut CatalogMetadata, incoming: &CatalogMetadata, group: MetadataGroup) {
    macro_rules! copy {
        ($($part:ident.$field:ident),+ $(,)?) => {{$(current.$part.$field = incoming.$part.$field.clone();)+}};
    }
    match group {
        MetadataGroup::Title => copy!(meta.title),
        MetadataGroup::Artist => copy!(meta.artist, meta.artists, meta.artist_letter, meta.artist_credit),
        MetadataGroup::Release => copy!(
            meta.album,
            meta.album_artist,
            meta.track_number,
            meta.disc_number,
            meta.year,
            meta.release
        ),
        MetadataGroup::Covers => copy!(meta.cover_hash, meta.album_cover_hash),
        MetadataGroup::Genre => copy!(meta.genre),
        MetadataGroup::Credits => copy!(detail.composer, detail.lyricist),
        MetadataGroup::Language => copy!(detail.language, detail.guess_language),
        MetadataGroup::Comment => copy!(detail.comment),
        MetadataGroup::Aliases => copy!(detail.alias),
        MetadataGroup::ExtraTags => copy!(detail.extra_tags),
        MetadataGroup::Bpm => copy!(detail.bpm),
        MetadataGroup::Isrc => copy!(detail.isrc),
        MetadataGroup::Publisher => copy!(detail.publisher),
        MetadataGroup::Copyright => copy!(detail.copyright),
    }
}

fn omit_processed_groups(
    conn: &Connection,
    music_id: &MusicId,
    source: &impl MetadataSource,
    incoming: &mut CatalogMetadata,
) -> Result<()> {
    for group in MetadataGroup::ALL {
        if input_was_processed(conn, music_id, source, incoming, group)? {
            replace_group(incoming, &CatalogMetadata::default(), group);
        }
    }
    Ok(())
}

/// Fill compatible unknowns and compare the remaining groups in the caller's
/// page transaction. Source identity, local refs and physical facts stay intact.
pub(in crate::db::sqlite_store) fn compare_update(
    conn: &Connection,
    music_id: &MusicId,
    source: &impl MetadataSource,
    incoming: &CatalogMetadata,
    known_empty_groups: &[MetadataGroup],
) -> Result<(Option<CatalogMetadataDifference>, Option<MusicMeta>)> {
    let mut current = SqliteStore::music_file_detail_in_conn(conn, music_id)?.context("adopted catalog disappeared")?;
    let before = current.clone();
    let mut maintenance = Maintenance::read(conn, music_id)?;
    let mut fill = incoming.clone();
    omit_processed_groups(conn, music_id, source, &mut fill)?;
    adopt_description(
        &mut current,
        &Music {
            meta: fill.meta,
            detail: fill.detail,
            ..Default::default()
        },
        &mut maintenance,
        UpdateKind::Independent,
    );
    let changed = current != before;
    if changed {
        super::super::catalog::adopted_groups(conn, &before.meta, &current.meta, &source.namespace())?;
        SqliteStore::write_music_metadata_in_tx(conn, &current, &current.private.scrape_status)?;
    }
    maintenance.save(conn, music_id)?;
    let mut adopted = CatalogMetadata::from(&current);
    if maintenance.title_is_fallback {
        adopted.meta.title.clear();
    }
    let mut groups = Vec::new();
    for group in MetadataGroup::ALL {
        let proposed = group_value(incoming, group)?;
        let is_empty = proposed == group_value(&CatalogMetadata::default(), group)?;
        if (!is_empty || known_empty_groups.contains(&group))
            && proposed != group_value(&adopted, group)?
            && !input_was_processed(conn, music_id, source, incoming, group)?
        {
            groups.push(CatalogGroupDifference {
                group,
                protected: maintenance.groups.get(&group) == Some(&GroupPolicy::Protected),
            });
        }
    }
    let difference = (!groups.is_empty()).then(|| CatalogMetadataDifference {
        music_id: music_id.clone(),
        remote_music_id: source.item_id().clone(),
        current: adopted,
        incoming: incoming.clone(),
        known_empty_groups: known_empty_groups.to_vec(),
        groups,
    });
    Ok((difference, changed.then_some(current.meta)))
}

pub(in crate::db::sqlite_store) fn preview_still_current(
    conn: &Connection,
    preview: &CatalogMetadataDifference,
) -> Result<bool> {
    let current =
        SqliteStore::music_file_detail_in_conn(conn, &preview.music_id)?.context("reviewed catalog disappeared")?;
    let maintenance = Maintenance::read(conn, &preview.music_id)?;
    let mut current = CatalogMetadata::from(&current);
    if maintenance.title_is_fallback {
        current.meta.title.clear();
    }
    for group in &preview.groups {
        if group_value(&current, group.group)? != group_value(&preview.current, group.group)?
            || (maintenance.groups.get(&group.group) == Some(&GroupPolicy::Protected)) != group.protected
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(in crate::db::sqlite_store) fn commit_choice(
    conn: &Connection,
    preview: &CatalogMetadataDifference,
    endpoint_id: &str,
    group: MetadataGroup,
    accept: bool,
) -> Result<Option<MusicMeta>> {
    commit_choice_in_namespace(
        conn,
        preview,
        endpoint_id,
        &format!("remote:{endpoint_id}"),
        group,
        accept,
    )
}
pub(in crate::db::sqlite_store) fn commit_choice_in_namespace(
    conn: &Connection,
    preview: &CatalogMetadataDifference,
    decision_scope: &str,
    namespace: &str,
    group: MetadataGroup,
    accept: bool,
) -> Result<Option<MusicMeta>> {
    let mut current =
        SqliteStore::music_file_detail_in_conn(conn, &preview.music_id)?.context("reviewed catalog disappeared")?;
    let mut maintenance = Maintenance::read(conn, &preview.music_id)?;
    if accept {
        let mut description = CatalogMetadata::from(&current);
        replace_group(&mut description, &preview.incoming, group);
        current.meta = description.meta;
        current.detail = description.detail;
        let explicit_empty = group_value(&preview.incoming, group)? == group_value(&CatalogMetadata::default(), group)?;
        let protected = explicit_empty || maintenance.groups.get(&group) == Some(&GroupPolicy::Protected);
        maintenance.groups.insert(
            group,
            if protected {
                GroupPolicy::Protected
            } else {
                GroupPolicy::Adopted
            },
        );
        if group == MetadataGroup::Title {
            maintenance.title_is_fallback = false;
        }
        if matches!(group, MetadataGroup::Artist | MetadataGroup::Release) {
            super::super::catalog::install_basis(conn, &current.meta, namespace, group.key())?;
        }
        SqliteStore::write_music_metadata_in_tx(conn, &current, &current.private.scrape_status)?;
        maintenance.save(conn, &preview.music_id)?;
    }
    conn.execute(
        "INSERT INTO music_metadata_decision(music_id, endpoint_id, remote_music_id, group_key, input_digest) \
         VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(music_id, endpoint_id, remote_music_id, group_key) \
         DO UPDATE SET input_digest = excluded.input_digest",
        params![
            preview.music_id,
            decision_scope,
            preview.remote_music_id,
            group.key(),
            input_digest(&preview.incoming, group)?
        ],
    )?;
    Ok(accept.then_some(current.meta))
}

/// External files can share a catalog with independently adopted fields. Keep
/// file extraction and independent comparison in their existing owners: only
/// the latter may fill/compare independent groups and consume decision digests.
pub(in crate::db::sqlite_store) fn compare_external_file_update(
    conn: &Connection,
    source: &ExternalMetadataSource<'_>,
    incoming: &CatalogMetadata,
    retain_unknown_technical: bool,
) -> Result<(Option<CatalogMetadataDifference>, Option<MusicMeta>)> {
    let id = source.music_id;
    let before = SqliteStore::music_file_detail_in_conn(conn, id)?.context("external catalog disappeared")?;
    let mut current = CatalogMetadata::from(&before);
    let maintenance = Maintenance::read(conn, id)?;
    if maintenance.title_is_fallback {
        current.meta.title.clear();
    }
    let mut file = incoming.clone();
    let mut independent = incoming.clone();
    let empty = CatalogMetadata::default();
    let mut has_independent_groups = false;
    for group in MetadataGroup::ALL {
        if !maintenance.file_maintained || maintenance.groups.contains_key(&group) {
            replace_group(&mut file, &current, group);
            has_independent_groups |= group != MetadataGroup::Covers;
        } else {
            replace_group(&mut independent, &empty, group);
        }
    }
    // The external tags-only extractor does not supply artwork or explicit
    // empty independent groups. Preserve both existing contracts.
    replace_group(&mut independent, &empty, MetadataGroup::Covers);
    commit_file_metadata(
        conn,
        &Music {
            meta: file.meta,
            detail: file.detail,
            ..Default::default()
        },
        &ScrapeStatus::Completed,
        &source.namespace(),
        false,
        retain_unknown_technical,
    )?;
    let difference = if has_independent_groups {
        compare_update(conn, id, source, &independent, &[])?.0
    } else {
        None
    };
    let after = SqliteStore::music_file_detail_in_conn(conn, id)?.context("external catalog disappeared")?;
    let changed = before.meta != after.meta
        || before.detail != after.detail
        || before.private.scrape_status != after.private.scrape_status;
    Ok((difference, changed.then_some(after.meta)))
}

pub(in crate::db::sqlite_store) fn commit_file_metadata(
    conn: &Connection,
    incoming: &Music,
    status: &ScrapeStatus,
    namespace: &str,
    covers_extracted: bool,
    retain_unknown_technical: bool,
) -> Result<()> {
    let mut current = SqliteStore::music_file_detail_in_conn(conn, &incoming.meta.id)?
        .context("metadata catalog no longer exists")?;
    let mut maintenance = Maintenance::read(conn, &incoming.meta.id)?;
    let before = current.clone();
    let mut description = incoming.clone();
    // Tags-only and failed auxiliary extraction never clear adopted artwork.
    if !covers_extracted {
        description.meta.cover_hash = current.meta.cover_hash.clone();
        description.meta.album_cover_hash = current.meta.album_cover_hash.clone();
    }
    adopt_description(&mut current, &description, &mut maintenance, UpdateKind::FileExtraction);
    current.meta.hash = incoming.meta.hash.clone();
    current.meta.quality = incoming.meta.quality.clone();
    current.meta.size = incoming.meta.size;
    // Missing optional values retain their old value only while the resource
    // owner can still associate it with these bytes.
    if incoming.meta.duration_ms != 0 || !retain_unknown_technical {
        current.meta.duration_ms = incoming.meta.duration_ms;
    }
    current.meta.source = incoming.meta.source.clone();
    current.detail.format = incoming.detail.format.clone();
    current.detail.sample_rate = incoming.detail.sample_rate;
    if !incoming.detail.codec.is_empty() || !retain_unknown_technical {
        current.detail.codec.clone_from(&incoming.detail.codec);
    }
    if incoming.detail.bits_per_sample != 0 || !retain_unknown_technical {
        current.detail.bits_per_sample = incoming.detail.bits_per_sample;
    }
    if incoming.detail.bitrate != 0 || !retain_unknown_technical {
        current.detail.bitrate = incoming.detail.bitrate;
    }
    current.private.last_modified = incoming.private.last_modified;
    if current.meta.file_name.is_empty() {
        current.meta.file_name = incoming.meta.file_name.clone();
    }
    if current != before || current.private.scrape_status != *status {
        super::super::catalog::adopted_groups(conn, &before.meta, &current.meta, namespace)?;
        SqliteStore::write_music_metadata_in_tx(conn, &current, status)?;
    }
    maintenance.save(conn, &incoming.meta.id)?;
    Ok(())
}

/// Identity convergence does not confer overwrite authority. Keep both original
/// policies so undoing a legacy borrowing route still restores the original facts.
pub(in crate::db::sqlite_store) fn merge_missing(conn: &Connection, from: &MusicId, to: &MusicId) -> Result<()> {
    let mut target = SqliteStore::music_file_detail_in_conn(conn, to)?.context("merge target disappeared")?;
    let source = SqliteStore::music_file_detail_in_conn(conn, from)?.context("merge source disappeared")?;
    let mut maintenance = Maintenance::read(conn, to)?;
    let source_maintenance = Maintenance::read(conn, from)?;
    let mut incoming = source;
    if source_maintenance.title_is_fallback {
        incoming.meta.title.clear();
    }
    let before = target.clone();
    adopt_description(
        &mut target,
        &incoming,
        &mut maintenance,
        UpdateKind::CatalogMerge(&source_maintenance),
    );
    macro_rules! fill {
        ($part:ident; $($field:ident),+ $(,)?) => {$(
            if is_unknown(&target.$part.$field) {
                target.$part.$field = incoming.$part.$field.clone();
            }
        )+};
    }
    fill!(meta; hash, quality, size, duration_ms, source, file_name);
    fill!(detail; format, codec, bits_per_sample, sample_rate, bitrate);
    for group in [MetadataGroup::Artist, MetadataGroup::Release] {
        if CatalogMetadata::from(&target).group_value(group)? != CatalogMetadata::from(&before).group_value(group)? {
            let namespace: Option<String> = conn
                .query_row(
                    "SELECT namespace FROM catalog_adopted_basis WHERE music_id=?1 AND group_key=?2",
                    params![from, group.key()],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(namespace) = namespace {
                super::super::catalog::install_basis(conn, &target.meta, &namespace, group.key())?;
            }
        }
    }
    if target != before {
        SqliteStore::write_music_metadata_in_tx(conn, &target, &target.private.scrape_status)?;
    }
    super::super::catalog::refresh(conn, &target.meta)?;
    maintenance.save(conn, to)?;
    // Exact identity convergence keeps source-specific update decisions too.
    // Raw rows retain their evidence for legacy-route restoration; a decision
    // already present on the adopted target remains the current baseline.
    conn.execute(
        "INSERT INTO music_metadata_decision(music_id, endpoint_id, remote_music_id, group_key, input_digest) \
         SELECT ?1, endpoint_id, remote_music_id, group_key, input_digest FROM music_metadata_decision \
         WHERE music_id = ?2 ON CONFLICT(music_id, endpoint_id, remote_music_id, group_key) DO NOTHING",
        params![to, from],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests;

/// Ordinary cleanup uses the adoption owner's explicit policy, including empty groups.
/// SQL outer alias `g.member` is the raw catalog identity under consideration.
pub(in crate::db::sqlite_store) const CLEANUP_PROTECTED_MEMBER: &str = "EXISTS(SELECT 1 FROM music_metadata_maintenance maintenance, json_each(maintenance.group_policy) policy WHERE maintenance.music_id=g.member AND policy.value='protected')";

/// Auxiliary acquisition can only supplement the Covers group, including on file-maintained catalogs.
pub(in crate::db::sqlite_store) fn fill_auxiliary_cover(
    conn: &Connection,
    id: &MusicId,
    hash: &str,
) -> Result<MusicMeta> {
    let mut current = SqliteStore::music_file_detail_in_conn(conn, id)?.context("cover catalog disappeared")?;
    let maintenance = Maintenance::read(conn, id)?;
    if maintenance.groups.get(&MetadataGroup::Covers) != Some(&GroupPolicy::Protected)
        && (current.meta.cover_hash.is_empty() || current.meta.cover_hash == hash)
        && (current.meta.album_cover_hash.is_empty() || current.meta.album_cover_hash == hash)
    {
        current.meta.cover_hash = hash.to_owned();
        current.meta.album_cover_hash = hash.to_owned();
        conn.execute(
            "UPDATE music SET cover_hash=?1, album_cover_hash=?1 WHERE id=?2",
            params![hash, id],
        )?;
        maintenance.save(conn, id)?;
    }
    Ok(current.meta)
}
