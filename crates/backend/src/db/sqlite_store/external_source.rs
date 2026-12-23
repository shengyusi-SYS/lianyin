//! Guarded admission and external instance facts. No peer identities are fabricated.
use super::{SqliteStore, music::adoption, resource};
use crate::external_source::{ExternalEntry, ExternalVersion};
use anyhow::{Context, Result, anyhow, ensure};
#[cfg(test)]
use lianyin_share::structs::external_source::ExternalLibrarySummary;
use lianyin_share::structs::{
    external_source::ExternalSourceKind,
    library::Library,
    music::{MusicId, ScrapeStatus},
    resource::{FileContentKey, ResourceInstanceId, ResourceLocator, ResourceReadCandidate, ResourceSourceBasis},
};
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::BTreeSet;

mod library_tree;

pub(crate) struct ExternalAdmission {
    pub resources: Vec<ExternalResource>,
    pub changed_libraries: BTreeSet<String>,
}

#[derive(Clone, Debug)]
pub(crate) struct ExternalResource {
    pub root_id: String,
    pub instance_id: ResourceInstanceId,
    pub music_id: MusicId,
    pub native_id: String,
    pub revision: u64,
    pub version: ExternalVersion,
    pub content_key: Option<FileContentKey>,
}
impl SqliteStore {
    pub(crate) fn external_move_source_bases(
        &self,
        root: &str,
    ) -> Result<Vec<(ExternalResource, ResourceSourceBasis)>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let rows = conn.prepare("SELECT id,music_id,native_id,revision,version,content_digest,source_basis FROM external_resource_instance WHERE root_id=?1 AND source_basis IS NOT NULL")?
            .query_map([root], |r| Ok((r.get::<_,ResourceInstanceId>(0)?,r.get::<_,MusicId>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)?,r.get::<_,String>(4)?,r.get::<_,Option<String>>(5)?,r.get::<_,String>(6)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|(instance_id, music_id, native_id, revision, version, digest, basis)| {
                Ok((
                    ExternalResource {
                        root_id: root.to_owned(),
                        instance_id,
                        music_id,
                        native_id,
                        revision: revision as u64,
                        version: serde_json::from_str(&version)?,
                        content_key: digest.as_deref().map(FileContentKey::from_blake3_hex).transpose()?,
                    },
                    serde_json::from_str(&basis)?,
                ))
            })
            .collect()
    }

    /// A current source-side missing observation precedes this location handoff.
    /// Subsequent admission/metadata settle byte changes through the existing owner.
    pub(crate) fn restore_external_resource_move(
        &self,
        root: &str,
        revision: u64,
        previous: &ExternalResource,
        entry: &ExternalEntry,
    ) -> Result<Option<(ExternalResource, BTreeSet<String>)>> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM external_source_root WHERE library_id=?1 AND revision=?2)",
                params![root, revision as i64],
                |r| r.get::<_, bool>(0)
            )?,
            crate::db::CatalogSourceChanged
        );
        let basis: Option<String> = tx.query_row("SELECT source_basis FROM external_resource_instance WHERE root_id=?1 AND id=?2 AND revision=?3 AND native_id=?4 AND available=0 AND version=?5 AND music_id=?6",params![root,previous.instance_id,previous.revision as i64,previous.native_id,serde_json::to_string(&previous.version)?,previous.music_id],|r|r.get(0)).optional()?.flatten();
        let Some(basis) = basis else {
            return Ok(None);
        };
        if !serde_json::from_str::<ResourceSourceBasis>(&basis)?
            .matches_move(&ResourceSourceBasis::from_music(&entry.music))
        {
            return Ok(None);
        }
        let occupied: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM external_resource_instance WHERE root_id=?1 AND native_id=?2)",
            params![root, entry.native_id],
            |r| r.get(0),
        )?;
        if occupied {
            return Ok(None);
        }
        if resource::continuity::unique_local_instance(&tx, &previous.music_id, &self.auth_public_key.to_string())? {
            resource::continuity::withdraw_catalog_key(&tx, &previous.music_id)?;
        }
        let mut directories = library_tree::DirectoryBatch::new(&tx, root)?;
        let old_library: String = tx.query_row(
            "SELECT COALESCE(library_id,root_id) FROM external_resource_instance WHERE id=?1",
            [previous.instance_id],
            |r| r.get(0),
        )?;
        let library = directories.file_library(&tx, root, &entry.native_id)?;
        directories.changed.insert(old_library);
        directories.changed.insert(library.clone());
        tx.execute(
            "UPDATE external_resource_instance SET library_id=?2 WHERE id=?1",
            params![previous.instance_id, library],
        )?;
        // Location matching does not certify bytes at the new URI.
        tx.execute("UPDATE external_resource_instance SET native_id=?2,version=?3,size=?4,revision=revision+1,available=1,continuity_pending=1,continuity_digest=COALESCE(continuity_digest,content_digest),content_digest=NULL WHERE id=?1",params![previous.instance_id,entry.native_id,serde_json::to_string(&entry.version)?,entry.version.size.map(|size|size as i64)])?;
        library_tree::recompute_stats(&tx, &directories.changed)?;
        tx.commit()?;
        drop(conn);
        Ok(self
            .external_resource(previous.instance_id)?
            .map(|resource| (resource, directories.changed)))
    }

    pub(crate) fn create_external_library(
        &self,
        library: &Library,
        kind: ExternalSourceKind,
        auto_update: bool,
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT INTO library(id,path,name,enabled,scrape_ready) VALUES (?1,'',?2,1,1)",
            params![library.meta.id, library.meta.name],
        )?;
        tx.execute(
            "INSERT INTO external_source_root(library_id,kind,auto_update) VALUES (?1,?2,?3)",
            params![
                library.meta.id,
                match kind {
                    ExternalSourceKind::Navidrome => "navidrome",
                    ExternalSourceKind::WebDav => "web_dav",
                },
                auto_update
            ],
        )?;
        tx.commit()?;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn external_library_summary(&self, id: &str) -> Result<Option<(String, ExternalLibrarySummary)>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        conn.query_row(
            "SELECT kind,auto_update,root_id FROM external_library_scope WHERE library_id=?1",
            [id],
            |row| {
                let kind: String = row.get(0)?;
                Ok((
                    row.get(2)?,
                    ExternalLibrarySummary {
                        kind: if kind == "navidrome" {
                            ExternalSourceKind::Navidrome
                        } else {
                            ExternalSourceKind::WebDav
                        },
                        auto_update: row.get(1)?,
                        source_id: None,
                    },
                ))
            },
        )
        .optional()
        .map_err(Into::into)
    }
    pub(crate) fn external_root_revision(&self, id: &str) -> Result<Option<u64>> {
        self.conn
            .lock()
            .map_err(|_| anyhow!("SQLite lock poisoned"))?
            .query_row(
                "SELECT revision FROM external_source_root WHERE library_id=?1",
                [id],
                |r| r.get::<_, i64>(0),
            )
            .optional()
            .map(|value| value.map(|value| value as u64))
            .map_err(Into::into)
    }
    pub(crate) fn external_resource(&self, id: ResourceInstanceId) -> Result<Option<ExternalResource>> {
        self.read_external_resource(id, true)
    }

    /// A rediscovered href needs its last observation even after a real 404.
    /// This does not make the instance a normal readable candidate.
    pub(crate) fn external_resource_for_refresh(&self, id: ResourceInstanceId) -> Result<Option<ExternalResource>> {
        self.read_external_resource(id, false)
    }

    fn read_external_resource(&self, id: ResourceInstanceId, available_only: bool) -> Result<Option<ExternalResource>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let row = conn.query_row("SELECT root_id,music_id,native_id,revision,version,content_digest FROM external_resource_instance WHERE id=?1 AND (?2=0 OR available=1)", params![id, available_only], |r| Ok((r.get::<_,String>(0)?, r.get::<_,MusicId>(1)?,r.get::<_,String>(2)?,r.get::<_,i64>(3)? as u64,r.get::<_,String>(4)?,r.get::<_,Option<String>>(5)?))).optional()?;
        row.map(|(root_id, music_id, native_id, revision, version, digest)| {
            Ok(ExternalResource {
                root_id,
                instance_id: id,
                music_id,
                native_id,
                revision,
                version: serde_json::from_str(&version)?,
                content_key: digest.map(|d| FileContentKey::from_blake3_hex(&d)).transpose()?,
            })
        })
        .transpose()
    }
    pub(crate) fn external_candidates(&self, id: &MusicId) -> Result<Vec<ResourceReadCandidate>> {
        let conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        Self::external_candidates_in_conn(&conn, id)
    }

    pub(in crate::db::sqlite_store) fn external_candidates_in_conn(
        conn: &Connection,
        id: &MusicId,
    ) -> Result<Vec<ResourceReadCandidate>> {
        let sql = format!(
            "{}, candidates AS (
            SELECT r.id FROM bindings b CROSS JOIN external_resource_instance r ON r.music_id = b.id
            WHERE r.music_id = ?1 OR r.continuity_pending = 0
            UNION SELECT r.id FROM requested q CROSS JOIN external_resource_instance r
                ON r.content_digest = q.required_digest
        )
        SELECT r.root_id, r.id, r.content_digest, r.revision, q.required_digest
        FROM requested q CROSS JOIN candidates c CROSS JOIN external_resource_instance r ON r.id = c.id
        WHERE r.available = 1 AND (q.required_digest IS NULL OR r.content_digest = q.required_digest)
        ORDER BY r.id",
            resource::READ_BINDINGS
        );
        let mut query = conn.prepare_cached(&sql)?;
        let mut rows = query.query([id])?;
        let mut candidates = Vec::new();
        while let Some(row) = rows.next()? {
            let root: String = row.get(0)?;
            let digest: Option<String> = row.get(2)?;
            let required: Option<String> = row.get(4)?;
            candidates.push(ResourceReadCandidate {
                music_id: id.clone(),
                locator: ResourceLocator::External {
                    library_id: root.clone(),
                    instance_id: row.get(1)?,
                },
                observation: None,
                external_revision: Some(resource::nonnegative_integer(row, 3)?),
                content_key: digest.as_deref().map(FileContentKey::from_blake3_hex).transpose()?,
                required_content_key: required.as_deref().map(FileContentKey::from_blake3_hex).transpose()?,
                library_id: Some(root),
                retention: None,
            });
        }
        Ok(candidates)
    }

    /// One enumeration page is committed before subsequent network work.
    pub(crate) fn admit_external_entries(
        &self,
        root: &str,
        revision: u64,
        entries: &[ExternalEntry],
    ) -> Result<ExternalAdmission> {
        ensure!(entries.len() <= 200, "external page too large");
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        let kind: String = tx
            .query_row(
                "SELECT kind FROM external_source_root WHERE library_id=?1 AND revision=?2",
                params![root, revision as i64],
                |r| r.get(0),
            )
            .optional()?
            .context("external source changed")?;
        let mut ids = Vec::new();
        let mut directories = library_tree::DirectoryBatch::new(&tx, root)?;
        for entry in entries {
            let library = directories.file_library(&tx, root, &entry.native_id)?;
            let existing = tx
                .query_row(
                    "SELECT id,music_id,version,source_basis,COALESCE(library_id,root_id),available FROM external_resource_instance WHERE root_id=?1 AND native_id=?2",
                    params![root, entry.native_id],
                    |r| {
                        Ok((
                            r.get::<_, ResourceInstanceId>(0)?,
                            r.get::<_, MusicId>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, Option<String>>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, bool>(5)?,
                        ))
                    },
                )
                .optional()?;
            let version = serde_json::to_string(&entry.version)?;
            let instance = if let Some((instance, music_id, previous, basis, old_library, available)) = existing {
                if old_library != library {
                    directories.changed.insert(old_library);
                    directories.changed.insert(library.clone());
                }
                tx.execute(
                    "UPDATE external_resource_instance SET library_id=?2 WHERE id=?1 AND library_id IS NOT ?2",
                    params![instance, library],
                )?;
                if !available {
                    directories.changed.insert(library.clone());
                }
                let previous: ExternalVersion = serde_json::from_str(&previous)?;
                let changed = previous.size.zip(entry.version.size).is_some_and(|(a, b)| a != b)
                    || previous
                        .etag
                        .as_ref()
                        .zip(entry.version.etag.as_ref())
                        .is_some_and(|(a, b)| a != b)
                    || previous
                        .last_modified
                        .as_ref()
                        .zip(entry.version.last_modified.as_ref())
                        .is_some_and(|(a, b)| a != b)
                    || entry.version.byte_observed
                        && (previous.etag.is_some() && entry.version.etag.is_none()
                            || previous.last_modified.is_some() && entry.version.last_modified.is_none());
                if changed {
                    directories.changed.insert(library.clone());
                    let next_basis = lianyin_share::structs::resource::ResourceSourceBasis::from_music(&entry.music);
                    let previous_basis = basis
                        .as_deref()
                        .map(serde_json::from_str::<lianyin_share::structs::resource::ResourceSourceBasis>)
                        .transpose()?;
                    let continues =
                        resource::continuity::unique_local_instance(&tx, &music_id, &self.auth_public_key.to_string())?
                            && previous_basis
                                .as_ref()
                                .is_none_or(|old| !old.incompatible_with(&next_basis));
                    if continues {
                        resource::continuity::withdraw_catalog_key(&tx, &music_id)?;
                        tx.execute("UPDATE external_resource_instance SET version=?2,size=?3,revision=revision+1,continuity_pending=1,continuity_digest=COALESCE(continuity_digest,content_digest),content_digest=NULL,available=1 WHERE id=?1",params![instance,version,entry.version.size.map(|v|v as i64)])?;
                        ids.push(instance);
                        continue;
                    }
                    let mut music = entry.music.clone();
                    music.meta.id = MusicId::new();
                    music.private.scrape_status = ScrapeStatus::Completed;
                    Self::upsert_music_row(&tx, &music)?;
                    adoption::initialize(&tx, &music, kind == "web_dav", kind == "web_dav")?;
                    super::catalog::adopted_groups(&tx, &Default::default(), &music.meta, &format!("external:{root}"))?;
                    resource::continuity::remember_previous_scope(&tx, "external_resource_instance", instance)?;
                    let replacement = instance;
                    tx.execute("UPDATE external_resource_instance SET id=?5,music_id=?2,version=?3,size=?4,revision=revision+1,content_digest=NULL,source_basis=NULL,available=1,continuity_pending=0,continuity_digest=NULL WHERE id=?1",params![instance,music.meta.id,version,entry.version.size.map(|v|v as i64),replacement])?;
                    tx.execute("DELETE FROM catalog_library_member WHERE library_id=?1 AND music_id=?2 AND NOT EXISTS(SELECT 1 FROM external_resource_instance WHERE root_id=?1 AND music_id=?2)",params![root,music_id])?;
                    replacement
                } else {
                    tx.execute(
                        "UPDATE external_resource_instance SET available=1 WHERE id=?1 AND available<>1",
                        [instance],
                    )?;
                    instance
                }
            } else {
                directories.changed.insert(library.clone());
                let instance = ResourceInstanceId::new();
                let mut music = entry.music.clone();
                music.meta.id = MusicId::new();
                music.private.scrape_status = ScrapeStatus::Completed;
                Self::upsert_music_row(&tx, &music)?;
                adoption::initialize(&tx, &music, kind == "web_dav", kind == "web_dav")?;
                super::catalog::adopted_groups(&tx, &Default::default(), &music.meta, &format!("external:{root}"))?;
                tx.execute("INSERT INTO external_resource_instance(id,root_id,native_id,music_id,version,size,library_id) VALUES (?1,?2,?3,?4,?5,?6,?7)",params![instance,root,entry.native_id,music.meta.id,version,entry.version.size.map(|v|v as i64),library])?;
                instance
            };
            let mut basis = lianyin_share::structs::resource::ResourceSourceBasis::from_music(&entry.music);
            basis.second_precision = kind == "navidrome";
            if tx.execute(
                "UPDATE external_resource_instance SET source_basis=?2 WHERE id=?1 AND continuity_pending=0 AND source_basis IS NOT ?2",
                params![instance,serde_json::to_string(&basis)?],
            )? != 0 {
                super::catalog::positions::external(&tx,instance,&basis)?;
            }
            ids.push(instance);
        }
        library_tree::recompute_stats(&tx, &directories.changed)?;
        tx.commit()?;
        drop(conn);
        let resources = ids
            .into_iter()
            .map(|id| {
                self.external_resource(id)?
                    .context("admitted external resource disappeared")
            })
            .collect::<Result<_>>()?;
        Ok(ExternalAdmission {
            resources,
            changed_libraries: directories.changed,
        })
    }
}

impl SqliteStore {
    pub(crate) fn set_external_auto_update(&self, root: &str, enabled: bool) -> Result<()> {
        self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?.execute(
            "UPDATE external_source_root SET auto_update=?2 WHERE library_id=?1",
            params![root, enabled],
        )?;
        Ok(())
    }
    pub(crate) fn external_metadata_page(
        &self,
        root: &str,
        revision: u64,
        entries: &[(
            ExternalResource,
            lianyin_share::structs::catalog_metadata::CatalogMetadata,
        )],
        file: bool,
    ) -> Result<crate::db::CatalogReviewCommit> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM external_source_root WHERE library_id=?1 AND revision=?2)",
                params![root, revision as i64],
                |r| r.get::<_, bool>(0)
            )?,
            crate::db::CatalogSourceChanged
        );
        let mut result = crate::db::CatalogReviewCommit::default();
        let mut identity_changed = false;
        for (resource, incoming) in entries {
            let id = &resource.music_id;
            ensure!(tx.query_row("SELECT EXISTS(SELECT 1 FROM external_resource_instance WHERE id=?1 AND music_id=?2 AND revision=?3 AND available=1)",params![resource.instance_id,id,resource.revision as i64],|r|r.get::<_,bool>(0))?, crate::db::CatalogSourceChanged);
            let mut metadata = incoming.clone();
            let source_music = lianyin_share::structs::music::Music {
                meta: metadata.meta.clone(),
                detail: metadata.detail.clone(),
                ..Default::default()
            };
            let mut basis = lianyin_share::structs::resource::ResourceSourceBasis::from_music(&source_music);
            basis.second_precision = !file;
            let (previous,pending,digest,current_digest):(Option<String>,bool,Option<String>,Option<String>)=tx.query_row("SELECT source_basis,continuity_pending,continuity_digest,content_digest FROM external_resource_instance WHERE id=?1",[resource.instance_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?)))?;
            let previous = previous
                .as_deref()
                .map(serde_json::from_str::<lianyin_share::structs::resource::ResourceSourceBasis>)
                .transpose()?;
            let retain_unknown_technical = !pending
                || digest
                    .as_ref()
                    .zip(current_digest.as_ref())
                    .is_some_and(|(old, current)| old == current);
            let mut target = id.clone();
            if pending
                && !digest
                    .as_ref()
                    .zip(current_digest.as_ref())
                    .is_some_and(|(a, b)| a == b)
                && (!resource::continuity::unique_local_instance(&tx, id, &self.auth_public_key.to_string())?
                    || previous.as_ref().is_some_and(|old| old.incompatible_with(&basis)))
            {
                if let Some(digest) = digest {
                    tx.execute(
                        "UPDATE file_content_identity SET music_id=?1 WHERE digest=?2 AND music_id IS NULL",
                        params![id, digest],
                    )?;
                }
                let mut music = source_music.clone();
                target = MusicId::new();
                identity_changed = true;
                music.meta.id = target.clone();
                music.private.scrape_status = ScrapeStatus::Completed;
                Self::upsert_music_row(&tx, &music)?;
                adoption::initialize(&tx, &music, file, file)?;
                resource::continuity::remember_previous_scope(&tx, "external_resource_instance", resource.instance_id)?;
                tx.execute(
                    "UPDATE external_resource_instance SET music_id=?2 WHERE id=?1",
                    params![resource.instance_id, target],
                )?;
                tx.execute(
                    "INSERT INTO catalog_library_member(library_id,music_id) VALUES (?1,?2) ON CONFLICT DO NOTHING",
                    params![root, target],
                )?;
                tx.execute("DELETE FROM catalog_library_member WHERE library_id=?1 AND music_id=?2 AND NOT EXISTS(SELECT 1 FROM external_resource_instance WHERE root_id=?1 AND music_id=?2)",params![root,id])?;
                if let Some(old) = Self::music_file_detail_in_conn(&tx, id)? {
                    result.updated_metas.push(old.meta);
                }
            }
            tx.execute("UPDATE external_resource_instance SET source_basis=?2,continuity_pending=0,continuity_digest=NULL WHERE id=?1 AND (source_basis IS NOT ?2 OR continuity_pending<>0 OR continuity_digest IS NOT NULL)",params![resource.instance_id,serde_json::to_string(&basis)?])?;
            super::catalog::positions::external(&tx, resource.instance_id, &basis)?;
            if let Some(digest) = current_digest {
                resource::adopt_catalog_key_in_tx(
                    &tx,
                    &target,
                    &FileContentKey::from_blake3_hex(&digest)?,
                    &mut result.redirects,
                )?;
            }
            metadata.meta.id = target.clone();
            let id = &target;
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM external_resource_instance WHERE root_id=?1 AND music_id=?2)",
                    params![root, id],
                    |r| r.get::<_, bool>(0)
                )?,
                crate::db::CatalogSourceChanged
            );
            if file {
                let (difference, updated) = adoption::compare_external_file_update(
                    &tx,
                    &adoption::ExternalMetadataSource { root, music_id: id },
                    &metadata,
                    retain_unknown_technical,
                )?;
                result.differences.extend(difference);
                result.updated_metas.extend(updated);
            } else {
                let (difference, updated) = adoption::compare_update(
                    &tx,
                    id,
                    &adoption::ExternalMetadataSource { root, music_id: id },
                    &metadata,
                    &[],
                )?;
                result.differences.extend(difference);
                result.updated_metas.extend(updated);
            }
            if pending && !result.updated_metas.iter().any(|meta| &meta.id == id) {
                if let Some(current) = Self::music_file_detail_in_conn(&tx, id)? {
                    result.updated_metas.push(current.meta);
                }
            }
        }
        if identity_changed || !result.redirects.is_empty() {
            library_tree::recompute_root_stats(&tx, root)?;
        }
        tx.commit()?;
        Ok(result)
    }
    pub(crate) fn decide_external_metadata(
        &self,
        root: &str,
        revision: u64,
        previews: &[lianyin_share::structs::catalog_metadata::CatalogMetadataDifference],
        decision: &lianyin_share::structs::catalog_metadata::CatalogUpdateDecision,
    ) -> Result<crate::db::CatalogReviewCommit> {
        use lianyin_share::structs::catalog_metadata::CatalogUpdateDecision;
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM external_source_root WHERE library_id=?1 AND revision=?2)",
                params![root, revision as i64],
                |r| r.get::<_, bool>(0)
            )?,
            crate::db::CatalogSourceChanged
        );
        let mut stale = false;
        for preview in previews {
            ensure!(
                tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM external_resource_instance WHERE root_id=?1 AND music_id=?2)",
                    params![root, preview.music_id],
                    |r| r.get::<_, bool>(0)
                )?,
                crate::db::CatalogSourceChanged
            );
            stale |= !adoption::preview_still_current(&tx, preview)?;
        }
        let mut result = crate::db::CatalogReviewCommit::default();
        if stale {
            result.stale = true;
            for preview in previews {
                let (diff, updated) = adoption::compare_update(
                    &tx,
                    &preview.music_id,
                    &adoption::ExternalMetadataSource {
                        root,
                        music_id: &preview.music_id,
                    },
                    &preview.incoming,
                    &preview.known_empty_groups,
                )?;
                result.differences.extend(diff);
                result.updated_metas.extend(updated);
            }
            tx.commit()?;
            return Ok(result);
        }
        if let CatalogUpdateDecision::Groups(choices) = decision {
            let mut unique = BTreeSet::new();
            for choice in choices {
                ensure!(
                    previews
                        .iter()
                        .any(|preview| preview.remote_music_id == choice.remote_music_id
                            && preview.groups.iter().any(|group| group.group == choice.group)),
                    "choice absent from current review"
                );
                ensure!(
                    unique.insert((choice.remote_music_id.clone(), choice.group)),
                    "duplicate catalog group choice"
                );
            }
        }
        for preview in previews {
            let mut remaining = preview.clone();
            remaining.groups.clear();
            for group in &preview.groups {
                let accept = match decision {
                    CatalogUpdateDecision::AcceptRemaining => Some(!group.protected),
                    CatalogUpdateDecision::KeepRemaining => Some(false),
                    CatalogUpdateDecision::Groups(choices) => choices
                        .iter()
                        .find(|c| c.remote_music_id == preview.remote_music_id && c.group == group.group)
                        .map(|c| c.accept),
                };
                let Some(accept) = accept else {
                    remaining.groups.push(group.clone());
                    continue;
                };
                result.updated_metas.extend(adoption::commit_choice_in_namespace(
                    &tx,
                    preview,
                    &format!("external:{root}"),
                    &format!("external:{root}"),
                    group.group,
                    accept,
                )?);
                if accept {
                    result.counts.accepted_groups += 1;
                } else if group.protected {
                    result.counts.protected_groups += 1;
                } else {
                    result.counts.kept_groups += 1;
                }
            }
            if !remaining.groups.is_empty() {
                result.differences.push(remaining);
            }
        }
        tx.commit()?;
        Ok(result)
    }
}

impl SqliteStore {
    pub(crate) fn mark_external_missing(
        &self,
        id: ResourceInstanceId,
        revision: u64,
        version: &ExternalVersion,
    ) -> Result<BTreeSet<String>> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        // A late response may retire only the representation it actually read.
        let library: Option<String> = tx.query_row(
            "SELECT COALESCE(library_id,root_id) FROM external_resource_instance WHERE id=?1 AND revision=?2 AND version=?3 AND available=1",
            params![id, revision as i64, serde_json::to_string(version)?], |row| row.get(0),
        ).optional()?;
        let changed = library.into_iter().collect::<BTreeSet<_>>();
        if !changed.is_empty() {
            tx.execute("UPDATE external_resource_instance SET available=0 WHERE id=?1", [id])?;
            library_tree::recompute_stats(&tx, &changed)?;
        }
        tx.commit()?;
        Ok(changed)
    }

    /// A catalog reader can commit a 404 while extracting metadata. Its serial
    /// update owner uses the same observation revision to publish that effect.
    pub(crate) fn missing_external_library(&self, id: ResourceInstanceId, revision: u64) -> Result<Option<String>> {
        let conn = self.query_connection("missing_external_library")?;
        conn.query_row(
            "SELECT COALESCE(library_id,root_id) FROM external_resource_instance WHERE id=?1 AND revision=?2 AND available=0",
            params![id, revision as i64], |row| row.get(0),
        ).optional().map_err(Into::into)
    }

    /// Called only by the current catalog operation after a complete successful
    /// root traversal. Missing native mappings remain indexed for rediscovery.
    pub(crate) fn reconcile_external_inventory(
        &self,
        root: &str,
        revision: u64,
        seen: &std::collections::HashSet<String>,
    ) -> Result<BTreeSet<String>> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        ensure!(
            tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM external_source_root WHERE library_id=?1 AND revision=?2)",
                params![root, revision as i64],
                |row| row.get::<_, bool>(0),
            )?,
            crate::db::CatalogSourceChanged
        );
        let changed = tx
            .prepare(
                "UPDATE external_resource_instance SET available=0
            WHERE root_id=?1 AND available=1 AND native_id NOT IN (SELECT value FROM json_each(?2))
            RETURNING COALESCE(library_id,root_id)",
            )?
            .query_map(params![root, serde_json::to_string(seen)?], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<BTreeSet<_>>>()?;
        library_tree::recompute_stats(&tx, &changed)?;
        tx.commit()?;
        Ok(changed)
    }
    pub(crate) fn pin_external_version(
        &self,
        requested: &MusicId,
        constraint: &lianyin_share::structs::resource::ResourceReadConstraint,
        id: ResourceInstanceId,
        revision: u64,
        version: &ExternalVersion,
    ) -> Result<()> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        ensure!(
            external_qualifies(&tx, requested, id, constraint)?,
            crate::external_source::ExternalSourceError::VersionChanged
        );
        let (previous, library, size): (String, String, Option<i64>) = tx
            .query_row(
                "SELECT version,COALESCE(library_id,root_id),size FROM external_resource_instance WHERE id=?1 AND revision=?2 AND available=1",
                params![id, revision as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?
            .ok_or(crate::external_source::ExternalSourceError::VersionChanged)?;
        let previous: ExternalVersion = serde_json::from_str(&previous)?;
        ensure!(
            !previous.size.zip(version.size).is_some_and(|(a, b)| a != b)
                && previous.etag.as_ref().is_none_or(|a| version.etag.as_ref() == Some(a))
                && previous
                    .last_modified
                    .as_ref()
                    .is_none_or(|a| version.last_modified.as_ref() == Some(a)),
            crate::external_source::ExternalSourceError::VersionChanged
        );
        let next_size = version.size.map(i64::try_from).transpose()?;
        if previous != *version || size != next_size {
            tx.execute(
                "UPDATE external_resource_instance SET version=?3,size=?4 WHERE id=?1 AND revision=?2",
                params![id, revision as i64, serde_json::to_string(version)?, next_size],
            )?;
            if size != next_size {
                library_tree::recompute_stats(&tx, &[library].into())?;
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub(crate) fn confirm_external_content(
        &self,
        target: &crate::external_source::http::ExternalReadTarget,
        key: &FileContentKey,
    ) -> Result<lianyin_share::structs::resource::ResourceContentConfirmation> {
        let mut conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        let tx = conn.transaction()?;
        let actual: Option<(MusicId, String, String)> = tx
            .query_row(
                "SELECT music_id,version,root_id FROM external_resource_instance WHERE id=?1 AND revision=?2 AND available=1",
                params![target.instance_id, target.revision as i64],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let (id, version, root) = actual.context("external source changed")?;
        ensure!(
            resource::resolve_identity_in_conn(&tx, &id)? == resource::resolve_identity_in_conn(&tx, &target.music_id)?,
            "external source binding changed"
        );
        ensure!(
            serde_json::from_str::<ExternalVersion>(&version)? == target.version,
            "external source changed"
        );
        let pending: bool = tx.query_row(
            "SELECT continuity_pending FROM external_resource_instance WHERE id=?1",
            [target.instance_id],
            |r| r.get(0),
        )?;
        let mut redirects = Vec::new();
        let effective = if pending {
            id.clone()
        } else {
            resource::adopt_catalog_key_in_tx(&tx, &id, key, &mut redirects)?
        };
        tx.execute(
            "UPDATE external_resource_instance SET content_digest=?2,music_id=?3 WHERE id=?1",
            params![target.instance_id, key.digest(), effective],
        )?;
        if id != effective {
            tx.execute(
                "DELETE FROM catalog_library_member WHERE library_id=?1 AND music_id=?2 AND NOT EXISTS(SELECT 1 FROM external_resource_instance WHERE root_id=?1 AND music_id=?2)",
                params![root, id],
            )?;
        }
        library_tree::recompute_root_stats(&tx, &root)?;
        tx.commit()?;
        Ok(
            lianyin_share::structs::resource::ResourceContentConfirmation::Confirmed {
                music_id: effective,
                redirects,
            },
        )
    }
}

impl SqliteStore {
    pub(crate) fn external_instance_for_native(&self, root: &str, native: &str) -> Result<Option<ResourceInstanceId>> {
        self.conn
            .lock()
            .map_err(|_| anyhow!("SQLite lock poisoned"))?
            .query_row(
                "SELECT id FROM external_resource_instance WHERE root_id=?1 AND native_id=?2",
                params![root, native],
                |row| row.get(0),
            )
            .optional()
            .map_err(Into::into)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // T2: the operation owner and SQLite must agree before a full-root difference
    // can be destructive to source membership. No actors or network are needed.
    #[test]
    fn external_source_inventory_rejects_cancelled_or_changed_root_settlement() {
        use crate::{
            db::AppDb,
            favorite_sync::{catalog_update::CatalogOperationSource, runtime::FavoriteSyncRuntime},
        };
        use lianyin_share::structs::{catalog_metadata::*, external_source::*, music::Music};
        let directory = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        db.create_external_library(
            &Library::empty("source".into()),
            crate::external_source::ExternalSourceConfig {
                connection: ExternalSourceConnection {
                    kind: ExternalSourceKind::Navidrome,
                    server_url: "http://synthetic.invalid/".into(),
                    username: String::new(),
                    password: String::new(),
                    music_folder_id: None,
                },
                auto_update: false,
            },
        )
        .unwrap();
        let resource = db
            .admit_external_entries(
                "source",
                1,
                &[ExternalEntry {
                    native_id: "retained".into(),
                    version: ExternalVersion::default(),
                    music: Music::default(),
                }],
            )
            .unwrap()
            .resources
            .remove(0);
        let runtime = FavoriteSyncRuntime::default();
        let begin = |revision| {
            runtime
                .begin_catalog_operation(
                    CatalogUpdateTarget::Library("source".into()),
                    "Source".into(),
                    CatalogOperationSource::External {
                        root: "source".into(),
                        revision,
                    },
                    uuid::Uuid::now_v7().to_string(),
                    false,
                    lianyin_share::structs::settings::CatalogUpdatePolicy::Ask,
                    None,
                )
                .unwrap()
                .0
        };
        let first = begin(1);
        first
            .change(|state| {
                state.view.enumeration_complete = true;
                Ok(())
            })
            .unwrap();
        runtime
            .cancel_catalog_target(&CatalogUpdateTarget::Library("source".into()))
            .unwrap();
        let next = begin(1);
        assert_eq!(
            runtime
                .settle_external_catalog_operation(&first, &db, None, Some(&Default::default()))
                .unwrap()
                .phase,
            CatalogUpdatePhase::Aborted
        );
        assert!(db.external_resource(resource.instance_id).unwrap().is_some());
        next.change(|state| {
            state.view.enumeration_complete = true;
            Ok(())
        })
        .unwrap();
        // Raw SQL is limited to this db test to simulate a replacement binding
        // between enumeration and the terminal root revision compare.
        db.sqlite
            .conn
            .lock()
            .unwrap()
            .execute(
                "UPDATE external_source_root SET revision=2 WHERE library_id='source'",
                [],
            )
            .unwrap();
        assert!(
            runtime
                .settle_external_catalog_operation(&next, &db, None, Some(&Default::default()))
                .is_err()
        );
        assert!(db.external_resource(resource.instance_id).unwrap().is_some());
        let latest = begin(2);
        latest
            .change(|state| {
                state.view.enumeration_complete = true;
                Ok(())
            })
            .unwrap();
        assert_eq!(
            runtime
                .settle_external_catalog_operation(&latest, &db, None, Some(&Default::default()))
                .unwrap()
                .phase,
            CatalogUpdatePhase::Finished
        );
        assert!(db.get_library_music_ids("source").unwrap().is_empty());
        assert!(db.get_music_file_detail(&resource.music_id).unwrap().is_some());
    }

    // T1: a synthetic v10 file migrates/reopens without dropping adopted records.
    #[test]
    fn resource_continuity_v10_migration_and_reopen_preserve_catalog() {
        use rusqlite_migration::{M, Migrations};
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("v10.sqlite");
        let mut conn = rusqlite::Connection::open(&path).unwrap();
        let migrations = Migrations::new(vec![
            M::up(include_str!("../../../migrations/001_init_v2.sql")),
            M::up(include_str!(
                "../../../migrations/002_remote_music_localization_indexes.sql"
            )),
            M::up(include_str!("../../../migrations/003_music_file_name.sql")),
            M::up(include_str!("../../../migrations/004_catalog_resources.sql")),
            M::up(include_str!("../../../migrations/005_remote_metadata_resolution.sql")),
            M::up(include_str!("../../../migrations/006_search_original_text.sql")),
            M::up(include_str!("../../../migrations/007_metadata_maintenance.sql")),
            M::up(include_str!("../../../migrations/008_catalog_subscription.sql")),
            M::up(include_str!("../../../migrations/009_catalog_identification.sql")),
            M::up(include_str!("../../../migrations/010_external_sources.sql")),
        ]);
        migrations.to_latest(&mut conn).unwrap();
        let id = MusicId::new();
        let missing_id = MusicId::new();
        conn.execute(
            "INSERT INTO music(id,title) VALUES (?1,'Missing but retained')",
            [&missing_id],
        )
        .unwrap();
        conn.execute("INSERT INTO music(id,title) VALUES (?1,'Retained')", [&id])
            .unwrap();
        conn.execute(
            "INSERT INTO music_metadata_maintenance(music_id,file_maintained,group_policy) VALUES (?1,0,?2)",
            params![id, r#"{"title":"protected"}"#],
        )
        .unwrap();
        // Populate actual v10 resource owners before the appended migration runs.
        let local_instance = ResourceInstanceId::new();
        let external_instance = ResourceInstanceId::new();
        let digest = "a".repeat(64);
        let version = ExternalVersion {
            byte_observed: true,
            size: Some(1234),
            etag: Some("retained-v10".into()),
            last_modified: None,
        };
        let version_json = serde_json::to_string(&version).unwrap();
        conn.execute_batch("INSERT INTO library(id,name) VALUES ('local-root','Local'),('external-root','External');
            INSERT INTO external_source_root(library_id,kind,revision,auto_update) VALUES ('external-root','navidrome',3,1);").unwrap();
        conn.execute(
            "INSERT INTO file_content_identity(algorithm,digest,music_id) VALUES ('blake3',?1,?2)",
            params![digest, id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO music_resource_instance(id,music_id,local_path,library_id,observation_revision,observed_size,modified_ns,content_algorithm,content_digest,hash_state,availability,retention) VALUES (?1,?2,'/synthetic/retained.flac','local-root',7,1234,9000,'blake3',?3,'completed','available','managed')",
            params![local_instance, id, digest],
        ).unwrap();
        conn.execute(
            "INSERT INTO external_resource_instance(id,root_id,native_id,music_id,revision,version,size,content_digest,available) VALUES (?1,'external-root','retained-native',?2,5,?3,1234,?4,1)",
            params![external_instance, id, version_json, digest],
        ).unwrap();
        conn.execute("INSERT INTO external_resource_instance(id,root_id,native_id,music_id,version,size,available) VALUES (?1,'external-root','missing-native',?2,?3,1234,0)", params![ResourceInstanceId::new(),missing_id,version_json]).unwrap();
        conn.execute(
            "INSERT INTO catalog_library_member(library_id,music_id) VALUES ('external-root',?1)",
            [&missing_id],
        )
        .unwrap();
        conn.execute_batch("INSERT INTO music_list(id,kind,name) VALUES ('liked','collection','Favorites'),('queue','queue','Retained queue');").unwrap();
        for (entry, list, order) in [
            ("liked-entry", "liked", 0),
            ("first", "queue", 10),
            ("repeat", "queue", 20),
        ] {
            conn.execute(
                "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES (?1,?2,?3,?4)",
                params![entry, list, id, order],
            )
            .unwrap();
        }
        conn.execute_batch("INSERT INTO queue_working_order_meta(queue_id,current_epoch) VALUES ('queue',3);
            INSERT INTO queue_working_order_entry(queue_id,epoch,rank,entry_id) VALUES ('queue',3,0,'repeat'),('queue',3,1,'first');
            INSERT INTO queue_playback_state(queue_id,order_mode,current_entry_id,last_entry_id) VALUES ('queue','sequential','repeat','first');").unwrap();
        // Reach v11 with the existing v10 resources intact, then seed its original
        // JSON authority so v12 must backfill the derived lookup during upgrade.
        conn.execute_batch(include_str!("../../../migrations/011_resource_continuity.sql"))
            .unwrap();
        conn.execute_batch("PRAGMA user_version=11").unwrap();
        let fact_json = serde_json::json!([{
            "issuer": "origin", "scope": id, "revision": 4,
            "permanent_count": 0, "single": null
        }])
        .to_string();
        conn.execute(
            "INSERT INTO music_source_locator(endpoint_id,remote_music_id,music_id,resource_facts,resource_scope_updates)
             VALUES ('forwarder','legacy',?1,?2,?2)",
            params![id, fact_json],
        ).unwrap();
        drop(conn);
        for _ in 0..2 {
            let store = SqliteStore::new(&path, iroh::SecretKey::generate().public()).unwrap();
            let conn = store.conn.lock().unwrap();
            assert_eq!(conn.query_row(
                "SELECT COUNT(*) FROM resource_fact_locator WHERE issuer='origin' AND scope=?1 AND endpoint_id='forwarder' AND remote_music_id='legacy'",
                [&id], |row| row.get::<_, i64>(0)).unwrap(), 1);
            // Both companion columns share one membership. Updating only one
            // cannot lose the other; deleting a locator removes all memberships.
            conn.execute("INSERT INTO music_source_locator(endpoint_id,remote_music_id,music_id,resource_facts,resource_scope_updates)
                          VALUES ('forwarder','transient',?1,?2,?2)", params![id, fact_json]).unwrap();
            conn.execute(
                "UPDATE music_source_locator SET resource_facts='[]'
                          WHERE endpoint_id='forwarder' AND remote_music_id='transient'",
                [],
            )
            .unwrap();
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM resource_fact_locator
                WHERE endpoint_id='forwarder' AND remote_music_id='transient'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
            conn.execute(
                "UPDATE music_source_locator SET resource_scope_updates='[]'
                          WHERE endpoint_id='forwarder' AND remote_music_id='transient'",
                [],
            )
            .unwrap();
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM resource_fact_locator
                WHERE endpoint_id='forwarder' AND remote_music_id='transient'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            conn.execute(
                "UPDATE music_source_locator SET resource_facts=?1
                          WHERE endpoint_id='forwarder' AND remote_music_id='transient'",
                [&fact_json],
            )
            .unwrap();
            conn.execute(
                "DELETE FROM music_source_locator
                          WHERE endpoint_id='forwarder' AND remote_music_id='transient'",
                [],
            )
            .unwrap();
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM resource_fact_locator
                WHERE endpoint_id='forwarder' AND remote_music_id='transient'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                0
            );
            assert_eq!(
                crate::db::sqlite_store::migrations().pending_migrations(&conn).unwrap(),
                0
            );
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(DISTINCT music_id) FROM catalog_library_scope WHERE library_id='external-root'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
            assert_eq!(
                conn.query_row(
                    "SELECT music_count,total_size FROM catalog_library_summary WHERE id='external-root'",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?))
                )
                .unwrap(),
                (1, 1234)
            );
            assert_eq!(
                conn.query_row("SELECT title FROM music WHERE id=?1", [&missing_id], |row| row
                    .get::<_, String>(0))
                    .unwrap(),
                "Missing but retained"
            );
            assert_eq!(
                conn.query_row("SELECT title FROM music WHERE id=?1", [&id], |row| row
                    .get::<_, String>(0))
                    .unwrap(),
                "Retained"
            );
            let projected = conn
                .prepare("SELECT DISTINCT music_id FROM catalog_library_scope WHERE library_id='external-root'")
                .unwrap()
                .query_map([], |row| row.get::<_, MusicId>(0))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(projected, vec![id.clone()]);
            assert!(conn.query_row("SELECT EXISTS(SELECT 1 FROM catalog_library_member WHERE library_id='external-root' AND music_id=?1)", [&missing_id], |row| row.get::<_,bool>(0)).unwrap(), "projection migration does not delete adopted relationship history");
            let policy: String = conn
                .query_row(
                    "SELECT group_policy FROM music_metadata_maintenance WHERE music_id=?1",
                    [&id],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&policy).unwrap(),
                serde_json::json!({"title":"protected"})
            );
            assert_eq!(
                conn.query_row(
                    "SELECT COUNT(*) FROM list_music WHERE list_id='liked' AND music_id=?1",
                    [&id],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
                1
            );
            let members = conn
                .prepare("SELECT entry_id,music_id FROM list_music WHERE list_id='queue' ORDER BY sort_order")
                .unwrap()
                .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, MusicId>(1)?)))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert_eq!(
                members,
                vec![("first".into(), id.clone()), ("repeat".into(), id.clone())]
            );
            let order = conn.prepare("SELECT e.entry_id FROM queue_working_order_entry e JOIN queue_working_order_meta m ON m.queue_id=e.queue_id AND m.current_epoch=e.epoch WHERE e.queue_id='queue' ORDER BY e.rank").unwrap()
                .query_map([], |row| row.get::<_,String>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
            assert_eq!(order, ["repeat", "first"]);
            assert_eq!(
                conn.query_row(
                    "SELECT current_entry_id,last_entry_id FROM queue_playback_state WHERE queue_id='queue'",
                    [],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                )
                .unwrap(),
                ("repeat".into(), "first".into())
            );
            assert!(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM external_source_root WHERE library_id='external-root' AND kind='navidrome' AND revision=3 AND auto_update=1)",
                [], |row| row.get::<_, bool>(0),
            ).unwrap());
            assert!(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE id=?1 AND music_id=?2 AND local_path='/synthetic/retained.flac' AND library_id='local-root' AND observation_revision=7 AND observed_size=1234 AND modified_ns=9000 AND content_algorithm='blake3' AND content_digest=?3 AND hash_state='completed' AND availability='available' AND retention='managed' AND source_basis IS NULL AND continuity_pending=0 AND continuity_digest IS NULL AND previous_scope IS NULL AND previous_scope_revision IS NULL AND source_retired=0)",
                params![local_instance, id, digest], |row| row.get::<_, bool>(0),
            ).unwrap());
            assert!(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM external_resource_instance WHERE id=?1 AND root_id='external-root' AND native_id='retained-native' AND music_id=?2 AND revision=5 AND version=?3 AND size=1234 AND content_digest=?4 AND available=1 AND source_basis IS NULL AND continuity_pending=0 AND continuity_digest IS NULL AND previous_scope IS NULL AND previous_scope_revision IS NULL)",
                params![external_instance, id, version_json, digest], |row| row.get::<_, bool>(0),
            ).unwrap());
            assert!(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM file_content_identity WHERE algorithm='blake3' AND digest=?1 AND music_id=?2)",
                params![digest, id], |row| row.get::<_, bool>(0),
            ).unwrap());
            assert!(
                conn.query_row("SELECT resource_revision > 0 FROM music WHERE id=?1", [&id], |row| row
                    .get::<_, bool>(
                    0
                ),)
                    .unwrap()
            );
            drop(conn);
            let local = store
                .query_library_musics(
                    "",
                    None,
                    10,
                    &lianyin_share::structs::music_list::SortField::Title,
                    &lianyin_share::structs::music_list::SortOrder::Asc,
                    true,
                    true,
                )
                .unwrap();
            assert_eq!(
                local.items.iter().map(|meta| meta.id.clone()).collect::<Vec<_>>(),
                vec![id.clone()],
                "unavailable external history must not leak into the local filter"
            );
            assert!(matches!(store.get_music_like_state("liked", &id).unwrap(),
                lianyin_share::structs::invoke::GetMusicLikeStateReturn::Available(state) if state.is_liked));
        }
    }
}

fn external_qualifies(
    conn: &rusqlite::Connection,
    requested: &MusicId,
    instance: ResourceInstanceId,
    constraint: &lianyin_share::structs::resource::ResourceReadConstraint,
) -> Result<bool> {
    use lianyin_share::structs::resource::{ResourceReadConstraint, ResourceReadVersion};
    Ok(SqliteStore::external_candidates_in_conn(conn, requested)?
        .into_iter()
        .any(|candidate| {
            matches!(candidate.locator, ResourceLocator::External { instance_id, .. } if instance_id == instance)
                && constraint.accepts(&ResourceReadConstraint {
                    version: candidate
                        .external_revision
                        .map(|revision| ResourceReadVersion::External { revision }),
                    instance_id: Some(instance),
                    content_key: candidate.content_key,
                })
        }))
}
impl SqliteStore {
    pub(crate) fn external_resource_qualifies(
        &self,
        requested: &MusicId,
        instance: ResourceInstanceId,
        constraint: &lianyin_share::structs::resource::ResourceReadConstraint,
    ) -> Result<bool> {
        let conn = self.conn.lock().map_err(|_| anyhow!("SQLite lock poisoned"))?;
        external_qualifies(&conn, requested, instance, constraint)
    }
}
