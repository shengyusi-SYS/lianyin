//! File evidence follows a digest. Original associations belong to an individual copy.
use anyhow::{Context, Result, anyhow, ensure};
use lianyin_share::structs::{
    music::MusicId,
    resource::{
        FileContentKey, FileDerivation, ResourceInstanceId, ResourceReadConstraint, ResourceReadVersion,
        ResourceSourceBasis,
    },
};
use rusqlite::{Connection, OptionalExtension, Transaction, params};

use super::{SqliteStore, content_key_in_conn, resolve_identity_in_conn};
use crate::db::AcquiredFileFacts;

fn derivation(conn: &Connection, key: &FileContentKey) -> Result<FileDerivation> {
    Ok(conn
        .query_row(
            "SELECT lossy_source, upscaled FROM file_derivation WHERE algorithm=?1 AND digest=?2",
            params![FileContentKey::ALGORITHM, key.digest()],
            |row| {
                Ok(FileDerivation {
                    lossy_source: row.get(0)?,
                    upscaled: row.get(1)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default())
}

pub(super) fn merge_derivation(tx: &Transaction<'_>, key: &FileContentKey, incoming: FileDerivation) -> Result<()> {
    let known = derivation(tx, key)?;
    let merged = known.merged(incoming);
    if merged != known {
        tx.execute(
            "INSERT INTO file_derivation(algorithm,digest,lossy_source,upscaled) VALUES (?1,?2,?3,?4)
             ON CONFLICT(algorithm,digest) DO UPDATE SET lossy_source=excluded.lossy_source,upscaled=excluded.upscaled",
            params![
                FileContentKey::ALGORITHM,
                key.digest(),
                merged.lossy_source,
                merged.upscaled
            ],
        )?;
    }
    Ok(())
}

pub(super) fn record_in_tx(
    tx: &Transaction<'_>,
    instance: ResourceInstanceId,
    key: &FileContentKey,
    original: &MusicId,
    facts: &AcquiredFileFacts,
    cache: bool,
) -> Result<()> {
    merge_derivation(tx, key, facts.derivation)?;
    let inserted = tx.execute(
        "INSERT INTO acquired_file_source(instance_id,algorithm,digest,original_music_id,source_basis,filtered_on_acquisition,origin_root)
         SELECT ?1,?2,?3,?4,?5,?6,?8 WHERE NOT ?7 OR NOT EXISTS (
             SELECT 1 FROM acquired_file_source WHERE instance_id=?1 AND algorithm=?2 AND digest=?3
         ) ON CONFLICT DO NOTHING",
        params![
            instance,
            FileContentKey::ALGORITHM,
            key.digest(),
            original,
            serde_json::to_string(&facts.basis)?,
            facts.filtered_on_acquisition,
            cache, facts.origin_root
        ],
    )?;
    if inserted != 0 {
        super::super::catalog::positions::acquired(tx, instance, original, facts.basis.as_ref())?;
    }
    Ok(())
}

fn peer_original(
    conn: &Connection,
    music_id: &MusicId,
    endpoint: &str,
    remote: &MusicId,
    selected: &ResourceReadConstraint,
) -> Result<MusicId> {
    let original: Option<MusicId> = conn
        .query_row(
            "SELECT music_id FROM music_remote_alias WHERE endpoint_id=?1 AND remote_music_id=?2
         UNION ALL SELECT music_id FROM music_source_locator WHERE endpoint_id=?1 AND remote_music_id=?2 LIMIT 1",
            params![endpoint, remote],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(original) = original {
        return Ok(original);
    }
    let effective = resolve_identity_in_conn(conn, music_id)?.context("missing acquisition catalog")?;
    let key = selected
        .content_key
        .as_ref()
        .context("peer acquisition has no localized source or file key")?;
    ensure!(
        content_key_in_conn(conn, &effective)?.as_ref() == Some(key),
        "peer acquisition file key is unbound"
    );
    Ok(music_id.clone())
}

impl SqliteStore {
    pub(crate) fn acquisition_source(
        &self,
        music_id: &MusicId,
        peer: Option<(&str, &MusicId)>,
        selected: &ResourceReadConstraint,
    ) -> Result<(MusicId, AcquiredFileFacts)> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let (original, basis, origin_root) = if let Some((endpoint, remote)) = peer {
            let original = peer_original(&conn, music_id, endpoint, remote, selected)?;
            // Only the selected provider's admitted membership is evidence.
            // A same-position alias or a playlist alone cannot name a source library.
            let root: Option<String> = conn.query_row(
                "SELECT CASE WHEN COUNT(DISTINCT l.id)=1 THEN MIN(l.id) END
                 FROM catalog_position_remote r
                 JOIN catalog_position_library m ON m.member_id=r.member_id
                 JOIN library_file_root f ON f.library_id=m.library_id
                 JOIN library l ON l.id=f.root_library_id
                 WHERE r.endpoint_id=?1 AND r.remote_music_id=?2
                   AND json_extract(l.source,'$.mode')='Favorited'
                   AND json_extract(l.source,'$.origin_endpoint_id')=?1",
                params![endpoint, remote],
                |row| row.get(0),
            )?;
            (original, None, root)
        } else if let Some(ResourceReadVersion::LocalFile(version)) = selected.version {
            let instance = selected.instance_id.context("missing folder acquisition instance")?;
            let (id, raw, root): (MusicId, Option<String>, String) = conn
                .query_row(
                    "SELECT r.music_id,CASE WHEN r.continuity_pending=0 THEN r.source_basis END,p.root_library_id
                 FROM music_resource_instance r JOIN library_file_root p ON p.library_id=r.library_id
                 WHERE r.id=?1 AND r.source_retired=0 AND r.observed_size=?2 AND r.modified_ns IS ?3
                   AND (?4 IS NULL OR r.content_digest=?4)",
                    params![
                        instance,
                        i64::try_from(version.size)?,
                        version.modified_ns.map(i64::try_from).transpose()?,
                        selected.content_key.as_ref().map(FileContentKey::digest)
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .context("folder acquisition source changed")?;
            (id, raw.as_deref().map(serde_json::from_str).transpose()?, Some(root))
        } else {
            let instance = selected.instance_id.context("missing external acquisition instance")?;
            let revision = match selected.version {
                Some(ResourceReadVersion::External { revision }) => Some(i64::try_from(revision)?),
                _ => None,
            };
            let (id, raw, root): (MusicId, Option<String>, String) = conn
                .query_row(
                    "SELECT music_id, CASE WHEN continuity_pending=0 THEN source_basis END,root_id
                 FROM external_resource_instance WHERE id=?1 AND (?2 IS NULL OR revision=?2)
                   AND (?3 IS NULL OR content_digest IS NULL OR content_digest=?3)",
                    params![
                        instance,
                        revision,
                        selected.content_key.as_ref().map(FileContentKey::digest)
                    ],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .context("external acquisition source disappeared")?;
            (id, raw.as_deref().map(serde_json::from_str).transpose()?, Some(root))
        };
        // Peer tags (including older publishers) have already been admitted
        // by the catalog. Continuity facts persist beyond a library withdrawal
        // and cannot grant a new acquisition an original entry.
        let basis = super::super::catalog::positions::selected_basis(&conn, peer, selected)?.or(basis);
        let derivation = selected
            .content_key
            .as_ref()
            .map(|key| derivation(&conn, key))
            .transpose()?
            .unwrap_or_default();
        Ok((
            original,
            AcquiredFileFacts {
                origin_root,
                derivation,
                basis,
                filtered_on_acquisition: None,
            },
        ))
    }

    pub(crate) fn file_derivation(&self, key: &FileContentKey) -> Result<FileDerivation> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        derivation(&conn, key)
    }

    pub(crate) fn acquired_file_facts(
        &self,
        instance: ResourceInstanceId,
        key: &FileContentKey,
    ) -> Result<Vec<(MusicId, AcquiredFileFacts)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let derivation = derivation(&conn, key)?;
        // Only a legacy cache's own raw binding can stand in for missing receipt evidence.
        let mut statement = conn.prepare_cached(
            "SELECT COALESCE(s.original_music_id,i.music_id),
                    CASE WHEN s.instance_id IS NULL THEN i.source_basis ELSE s.source_basis END, s.filtered_on_acquisition,s.origin_root
             FROM music_resource_instance i LEFT JOIN acquired_file_source s
               ON s.instance_id=i.id AND s.algorithm=i.content_algorithm AND s.digest=i.content_digest
             WHERE i.id=?1 AND i.content_algorithm=?2 AND i.content_digest=?3
               AND (s.instance_id IS NOT NULL OR (i.retention='cache' AND i.music_id IS NOT NULL
                    AND i.continuity_pending=0 AND NOT EXISTS (
                        SELECT 1 FROM acquired_file_source previous WHERE previous.instance_id=i.id
                    )))
             ORDER BY s.rowid",
        )?;
        let rows = statement.query_map(params![instance, FileContentKey::ALGORITHM, key.digest()], |row| {
            Ok((
                row.get::<_, MusicId>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, Option<bool>>(2)?,
                row.get::<_, Option<String>>(3)?,
            ))
        })?;
        rows.map(|row| {
            let (id, raw, filtered_on_acquisition, origin_root) = row?;
            let basis = raw
                .as_deref()
                .map(serde_json::from_str::<Option<ResourceSourceBasis>>)
                .transpose()?
                .flatten();
            Ok((
                id,
                AcquiredFileFacts {
                    origin_root,
                    derivation,
                    basis,
                    filtered_on_acquisition,
                },
            ))
        })
        .collect()
    }
}
