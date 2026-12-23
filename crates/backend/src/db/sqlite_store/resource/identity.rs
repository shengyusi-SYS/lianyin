use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, anyhow, ensure};
use lianyin_share::structs::{
    music::{Music, MusicId},
    resource::{
        FileContentKey, MusicIdentityRedirect, ResourceContentConfirmation, ResourceInstanceId, ResourceObservation,
    },
    sharing::MusicOrigin,
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::scope;
use super::{SqliteStore, content_key_in_conn, observation_for_path, resolve_identity_in_conn};

struct ObservedResource {
    id: ResourceInstanceId,
    music_id: Option<MusicId>,
    legacy_music_id: Option<MusicId>,
    path: String,
    library_id: Option<String>,
    availability: String,
    content_digest: Option<String>,
    retention: String,
}

fn read_resource(conn: &Connection, instance_id: ResourceInstanceId) -> Result<Option<ObservedResource>> {
    conn.query_row(
        "SELECT id, music_id, legacy_music_id, local_path, library_id, availability, content_digest, retention \
         FROM music_resource_instance WHERE id = ?1",
        [instance_id],
        |row| {
            Ok(ObservedResource {
                id: row.get(0)?,
                music_id: row.get(1)?,
                legacy_music_id: row.get(2)?,
                path: row.get(3)?,
                library_id: row.get(4)?,
                availability: row.get(5)?,
                content_digest: row.get(6)?,
                retention: row.get(7)?,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

fn catalog_for_key(conn: &Connection, key: &FileContentKey) -> Result<Option<MusicId>> {
    let mapped = conn
        .query_row(
            "SELECT music_id FROM file_content_identity WHERE algorithm = ?1 AND digest = ?2",
            params![FileContentKey::ALGORITHM, key.digest()],
            |row| row.get::<_, Option<MusicId>>(0),
        )
        .optional()?
        .flatten();
    match mapped {
        Some(id) => resolve_identity_in_conn(conn, &id),
        None => Ok(None),
    }
}

fn redirect_in_tx(
    tx: &Transaction<'_>,
    from: &MusicId,
    to: &MusicId,
    changes: &mut Vec<MusicIdentityRedirect>,
) -> Result<()> {
    if from == to {
        return Ok(());
    }
    ensure!(
        resolve_identity_in_conn(tx, to)?.as_ref() == Some(to),
        "identity redirect target must be effective"
    );
    let from_key = content_key_in_conn(tx, from)?;
    let to_key = content_key_in_conn(tx, to)?;
    ensure!(
        from_key.is_none() || from_key == to_key,
        "cannot merge distinct complete file identities"
    );
    let dependents = tx
        .prepare("SELECT previous_id FROM music_identity_redirect WHERE effective_id = ?1 ORDER BY previous_id")?
        .query_map([from], |row| row.get::<_, MusicId>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    ensure!(!dependents.contains(to), "identity redirect would create a cycle");
    super::super::catalog::positions::redirect(tx, from, to)?;
    super::super::music::adoption::merge_missing(tx, from, to)?;
    tx.execute(
        "UPDATE music_identity_redirect SET effective_id = ?1 WHERE effective_id = ?2",
        params![to, from],
    )?;
    tx.execute(
        "INSERT INTO music_identity_redirect(previous_id, effective_id, basis) VALUES (?1, ?2, 'content') \
         ON CONFLICT(previous_id) DO UPDATE SET effective_id = excluded.effective_id, basis = 'content'",
        params![from, to],
    )?;
    // Entry IDs and the raw requested MusicId survive. Every reader resolves the same route.
    // Preserve the source lyrics row as evidence; fill an absent target without replacing it.
    SqliteStore::copy_missing_music_lyrics_in_tx(tx, from, to)?;
    for previous_id in dependents.into_iter().chain(std::iter::once(from.clone())) {
        super::super::catalog::converge_music(tx, &previous_id, to)?;
        changes.push(MusicIdentityRedirect {
            previous_id,
            effective_id: to.clone(),
        });
    }
    Ok(())
}

/// Shared exact-content adoption for local observations and remote declarations.
/// The caller owns locator evidence; this transaction never edits adopted tags.
pub(in crate::db::sqlite_store) fn adopt_catalog_key_in_tx(
    tx: &Transaction<'_>,
    music_id: &MusicId,
    key: &FileContentKey,
    changes: &mut Vec<MusicIdentityRedirect>,
) -> Result<MusicId> {
    let base = resolve_identity_in_conn(tx, music_id)?.context("catalog binding disappeared")?;
    ensure!(
        content_key_in_conn(tx, &base)?
            .as_ref()
            .is_none_or(|current| current == key),
        "cannot assign distinct complete file identities to one catalog"
    );
    if let Some(target) = catalog_for_key(tx, key)? {
        redirect_in_tx(tx, &base, &target, changes)?;
        Ok(target)
    } else {
        tx.execute("INSERT INTO file_content_identity(algorithm, digest, music_id) VALUES (?1, ?2, ?3) \
            ON CONFLICT(algorithm, digest) DO UPDATE SET music_id = excluded.music_id WHERE file_content_identity.music_id IS NULL",
            params![FileContentKey::ALGORITHM, key.digest(), base])?;
        super::super::catalog::positions::content_changed(tx, &base)?;
        Ok(base)
    }
}

fn has_legacy_evidence(conn: &Connection, resource: &ObservedResource, music_id: &MusicId) -> Result<bool> {
    if resource.legacy_music_id.as_ref() != Some(music_id) {
        return Ok(false);
    }
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM music_resource_instance WHERE legacy_music_id = ?1",
        [music_id],
        |row| row.get(0),
    )?;
    Ok(count == 1)
}

fn fresh_catalog_for_changed_resource(tx: &Transaction<'_>, resource: &ObservedResource) -> Result<MusicId> {
    let previous_scope = scope::scope_for_path(tx, &resource.path)?;
    super::continuity::remember_previous_scope(tx, "music_resource_instance", resource.id)?;
    let version = observation_for_path(tx, &resource.path)?.file_version;
    let path = Path::new(&resource.path);
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.file_name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
    music.meta.title = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    music.meta.size = version.size;
    // The cache still contains the original bytes. Carry only the evidence
    // recorded for those bytes, never the current source's edited metadata.
    if resource.retention == "cache"
        && let Some(digest) = resource.content_digest.as_deref()
    {
        let raw: Option<String> = tx
            .query_row(
                "SELECT source_basis FROM acquired_file_source WHERE instance_id=?1 AND digest=?2 LIMIT 1",
                params![resource.id, digest],
                |row| row.get(0),
            )
            .optional()?
            .flatten();
        if let Some(raw) = raw
            && let Some(basis) =
                serde_json::from_str::<Option<lianyin_share::structs::resource::ResourceSourceBasis>>(&raw)?
        {
            if !basis.title.is_empty() {
                music.meta.title = basis.title;
            }
            music.meta.artist = basis.artist;
            music.meta.album = basis.album;
            music.meta.disc_number = basis.disc_number;
            music.meta.track_number = basis.track_number;
            music.meta.duration_ms = basis.duration_ms;
            music.detail.format = basis.format;
            music.detail.codec = basis.codec;
            music.detail.bits_per_sample = basis.bits_per_sample;
            music.detail.sample_rate = basis.sample_rate;
            music.detail.bitrate = basis.bitrate;
        }
    }
    music.private.local_path = resource.path.clone();
    music.private.library_id = resource.library_id.clone();
    music.private.last_modified = version.modified_ns.unwrap_or_default() / 1_000_000_000;
    // Only observed facts belong to the replacement. Adopted metadata, assets and
    // listening history remain on the old catalog, which its references still resolve.
    music.private.origin = MusicOrigin::Local;
    SqliteStore::upsert_music_row(tx, &music)?;
    super::super::music::adoption::initialize(tx, &music, resource.retention == "managed", true)?;
    tx.execute(
        "UPDATE music_resource_instance SET music_id = ?1, legacy_music_id = NULL WHERE id = ?2",
        params![music.meta.id, resource.id],
    )?;
    super::super::catalog::positions::rebind_local(tx, resource.id, &music.meta.id)?;
    let current_scope = scope::scope_for_path(tx, &resource.path)?;
    scope::account_resource_transition(tx, previous_scope, current_scope)?;
    Ok(music.meta.id)
}

pub(super) fn detach_changed_resource(tx: &Transaction<'_>, instance_id: ResourceInstanceId) -> Result<MusicId> {
    let resource = read_resource(tx, instance_id)?.context("observed resource disappeared")?;
    fresh_catalog_for_changed_resource(tx, &resource)
}

fn adopt_key_in_tx(
    tx: &Transaction<'_>,
    resource: &ObservedResource,
    key: &FileContentKey,
    changes: &mut Vec<MusicIdentityRedirect>,
) -> Result<MusicId> {
    let raw_id = resource.music_id.as_ref().context("resource has no catalog binding")?;
    let effective = resolve_identity_in_conn(tx, raw_id)?.context("resource catalog binding disappeared")?;
    let effective_key = content_key_in_conn(tx, &effective)?;
    let route_basis: Option<String> = tx
        .query_row(
            "SELECT basis FROM music_identity_redirect WHERE previous_id = ?1",
            [raw_id],
            |row| row.get(0),
        )
        .optional()?;
    let mut base = effective.clone();

    if route_basis.as_deref() == Some("legacy") {
        if effective_key.as_ref() != Some(key) {
            if has_legacy_evidence(tx, resource, raw_id)? {
                tx.execute(
                    "DELETE FROM music_identity_redirect WHERE previous_id = ?1 AND basis = 'legacy'",
                    [raw_id],
                )?;
                base = raw_id.clone();
                changes.push(MusicIdentityRedirect {
                    previous_id: raw_id.clone(),
                    effective_id: raw_id.clone(),
                });
            } else {
                base = fresh_catalog_for_changed_resource(tx, resource)?;
            }
        }
    } else if effective_key.as_ref().is_some_and(|previous| previous != key) {
        // A changed resource cannot reroute old references to different bytes.
        base = fresh_catalog_for_changed_resource(tx, resource)?;
    }

    let effective = adopt_catalog_key_in_tx(tx, &base, key, changes)?;
    if raw_id != &base && route_basis.as_deref() == Some("legacy") && base == effective {
        super::super::catalog::positions::redirect(tx, raw_id, &effective)?;
        tx.execute(
            "UPDATE music_identity_redirect SET basis = 'content' WHERE previous_id = ?1",
            [raw_id],
        )?;
        SqliteStore::copy_missing_music_lyrics_in_tx(tx, raw_id, &effective)?;
    }
    Ok(effective)
}

/// An explicit admission can reuse the key retained after catalog deletion.
/// Observation has already invalidated it if the file version changed. This
/// adopts into the new catalog; it never resurrects the deleted IDs or members.
pub(super) fn readopt_retained_content(tx: &Transaction<'_>, instance_id: ResourceInstanceId) -> Result<()> {
    let resource = read_resource(tx, instance_id)?.context("admitted resource disappeared")?;
    if let Some(digest) = &resource.content_digest {
        let key = FileContentKey::from_blake3_hex(digest)?;
        adopt_key_in_tx(tx, &resource, &key, &mut Vec::new())?;
    }
    Ok(())
}

pub(super) fn confirmed_result_in_tx(
    tx: &Transaction<'_>,
    music_id: MusicId,
    redirects: Vec<MusicIdentityRedirect>,
) -> Result<ResourceContentConfirmation> {
    let affected = redirects
        .into_iter()
        .map(|redirect| redirect.previous_id)
        .collect::<BTreeSet<_>>();
    let redirects = affected
        .into_iter()
        .map(|previous_id| {
            let effective_id = resolve_identity_in_conn(tx, &previous_id)?.context("affected identity disappeared")?;
            Ok(MusicIdentityRedirect {
                previous_id,
                effective_id,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(ResourceContentConfirmation::Confirmed { music_id, redirects })
}

pub(super) fn confirm_resource_content_in_tx(
    tx: &Transaction<'_>,
    observation: ResourceObservation,
    content_key: &FileContentKey,
) -> Result<ResourceContentConfirmation> {
    let Some(resource) = read_resource(tx, observation.instance_id)? else {
        return Ok(ResourceContentConfirmation::StaleObservation);
    };
    if resource.music_id.is_none()
        || !matches!(resource.availability.as_str(), "available" | "unknown")
        || observation_for_path(tx, &resource.path)? != observation
    {
        return Ok(ResourceContentConfirmation::StaleObservation);
    }
    tx.execute(
            "INSERT INTO file_content_identity(algorithm, digest) VALUES (?1, ?2) ON CONFLICT(algorithm, digest) DO NOTHING",
            params![FileContentKey::ALGORITHM, content_key.digest()],
        )?;
    tx.execute(
            "UPDATE music_resource_instance SET content_algorithm = ?1, content_digest = ?2, hash_state = 'completed' WHERE id = ?3",
            params![FileContentKey::ALGORITHM, content_key.digest(), resource.id],
        )?;
    let pending: bool = tx.query_row(
        "SELECT continuity_pending FROM music_resource_instance WHERE id=?1",
        [resource.id],
        |r| r.get(0),
    )?;
    if pending {
        // The exact bytes are saved, but metadata owns the outstanding continuity decision.
        return confirmed_result_in_tx(
            tx,
            resource.music_id.context("pending resource lost catalog")?,
            Vec::new(),
        );
    }
    let mut redirects = Vec::new();
    let music_id = adopt_key_in_tx(tx, &resource, content_key, &mut redirects)?;
    confirmed_result_in_tx(tx, music_id, redirects)
}

impl SqliteStore {
    pub(crate) fn confirm_resource_content(
        &self,
        observation: ResourceObservation,
        content_key: &FileContentKey,
    ) -> Result<ResourceContentConfirmation> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let result = confirm_resource_content_in_tx(&tx, observation, content_key)?;
        tx.commit()?;
        Ok(result)
    }

    /// The acquisition owner has opened this existing copy and checked its
    /// version. Recheck the saved observation before adopting its exact key;
    /// never rewrite an existing instance's path, library or retention.
    pub(crate) fn adopt_readable_resource_with_facts(
        &self,
        music_id: &MusicId,
        observation: ResourceObservation,
        content_key: &FileContentKey,
        purpose: crate::db::CopyPurpose<'_>,
    ) -> Result<ResourceContentConfirmation> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let Some(resource) = read_resource(&tx, observation.instance_id)? else {
            return Ok(ResourceContentConfirmation::StaleObservation);
        };
        if resource.music_id.is_none()
            || !matches!(resource.availability.as_str(), "available" | "unknown")
            || resource.content_digest.as_deref() != Some(content_key.digest())
            || observation_for_path(&tx, &resource.path)? != observation
        {
            return Ok(ResourceContentConfirmation::StaleObservation);
        }
        use crate::db::CopyPurpose;
        use lianyin_share::structs::resource::ResourceRetention;
        let explicit;
        let (destination, facts, promoting) = match purpose {
            CopyPurpose::Acquisition {
                destination,
                facts,
                promoting,
            } => {
                if resource.retention == "managed"
                    && !tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM current_main_library_file WHERE id=?1)",
                        [observation.instance_id],
                        |row| row.get::<_, bool>(0),
                    )?
                {
                    return Ok(ResourceContentConfirmation::StaleObservation);
                }
                (destination, facts, promoting)
            }
            CopyPurpose::AddOriginal(selection) => {
                use super::super::catalog::positions::{Attachment, attachment};
                explicit = match attachment(&tx, music_id, content_key, observation.instance_id, selection)? {
                    Attachment::Stale => return Ok(ResourceContentConfirmation::StaleObservation),
                    Attachment::Current(id) => return confirmed_result_in_tx(&tx, id, Vec::new()),
                    Attachment::Add(receipt) => receipt,
                };
                (ResourceRetention::Solidified, &explicit, None)
            }
        };
        let mut changes = Vec::new();
        let owner = super::cached_files::acquisition_owner(&tx, music_id, content_key, promoting)?;
        let effective = adopt_catalog_key_in_tx(&tx, &owner, content_key, &mut changes)?;
        if destination == ResourceRetention::Cache || resource.retention == "cache" {
            // Byte reuse alone must not add a main-library association.
            // A cache retains its first association, even for pre-022 copies.
            super::acquired::merge_derivation(&tx, content_key, facts.derivation)?;
        } else {
            super::acquired::record_in_tx(&tx, observation.instance_id, content_key, music_id, facts, false)?;
        }
        let result = confirmed_result_in_tx(&tx, effective, changes)?;
        tx.commit()?;
        Ok(result)
    }
}
