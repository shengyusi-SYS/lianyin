//! A local file-management projection, separate from adopted catalog display.

use anyhow::{Context, Result, anyhow};
use lianyin_share::structs::{
    invoke::{LocalFileAvailability, LocalMusicFile, MusicFileDetail, MusicFileDetailTarget, SaveToLibraryInvoke},
    music::MusicId,
    resource::ResourceRetention,
};
use rusqlite::{OptionalExtension, params, types::Type};

use super::cached_files::selected_cache;
use super::{SqliteStore, observation_from_row, resolve_identity_in_conn};

impl SqliteStore {
    pub(crate) fn get_music_resource_detail(&self, target: &MusicFileDetailTarget) -> Result<Option<MusicFileDetail>> {
        self.get_music_resource_detail_for(target, None)
    }

    pub(crate) fn get_music_resource_detail_for(
        &self,
        target: &MusicFileDetailTarget,
        original: Option<&MusicId>,
    ) -> Result<Option<MusicFileDetail>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction()?;
        let (music_id, selected) = match target {
            MusicFileDetailTarget::Music(id) => (id.clone(), None),
            MusicFileDetailTarget::Resource(id) => {
                let owner = tx
                    .query_row(
                        "SELECT music_id FROM music_resource_instance WHERE id = ?1",
                        [id],
                        |row| row.get::<_, Option<MusicId>>(0),
                    )
                    .optional()?
                    .flatten();
                let Some(owner) = owner else { return Ok(None) };
                (owner, Some(*id))
            }
        };
        let Some(mut music) = Self::music_file_detail_in_conn(&tx, &music_id)? else {
            return Ok(None);
        };
        let catalog_music_id = resolve_identity_in_conn(&tx, &music_id)?.context("file catalog disappeared")?;
        let legacy: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM music_identity_redirect WHERE previous_id = ?1 AND basis = 'legacy')",
            [&music_id],
            |row| row.get(0),
        )?;
        // Management follows associated files, including unknown/missing ones.
        // A legacy display route is not an association with the target's files.
        let root = if legacy { &music_id } else { &catalog_music_id };
        let mut files = {
            let mut statement = tx.prepare_cached(
                "SELECT r.music_id, r.local_path, r.library_id, r.id, r.availability, \
                 r.observation_revision, r.observed_size, r.modified_ns, r.retention, library.name \
                 FROM music_resource_instance r LEFT JOIN library ON library.id = r.library_id WHERE r.music_id = ?1 OR r.music_id IN (\
                   SELECT previous_id FROM music_identity_redirect WHERE effective_id = ?1 AND basis = 'content'\
                 ) ORDER BY CASE WHEN r.music_id = ?2 THEN 0 ELSE 1 END, r.id",
            )?;
            statement
                .query_map(params![root, music_id], |row| {
                    let availability = match row.get::<_, String>(4)?.as_str() {
                        "unknown" => LocalFileAvailability::Unknown,
                        "available" => LocalFileAvailability::Available,
                        "missing" => LocalFileAvailability::Missing,
                        "unavailable" => LocalFileAvailability::Unavailable,
                        _ => {
                            return Err(rusqlite::Error::FromSqlConversionFailure(
                                4,
                                Type::Text,
                                Box::new(std::io::Error::new(
                                    std::io::ErrorKind::InvalidData,
                                    "unknown resource availability",
                                )),
                            ));
                        }
                    };
                    Ok((
                        row.get::<_, MusicId>(0)?,
                        row.get::<_, Option<String>>(2)?,
                        LocalMusicFile {
                            cache_origin: None,
                            save_to_library: None,
                            library_id: row.get(2)?,
                            library_name: row.get(9)?,
                            retention: serde_json::from_value(serde_json::Value::String(row.get(8)?)).map_err(
                                |error| rusqlite::Error::FromSqlConversionFailure(8, Type::Text, Box::new(error)),
                            )?,
                            observation: observation_from_row(row, 3, 5)?,
                            local_path: row.get(1)?,
                            availability,
                        },
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        // A management request can name the unredirected entry. Only content
        // proof may add that association to an already-saved copy.
        let requested = selected.and(original).unwrap_or(&music_id);
        let positions = super::super::catalog::positions::details(&tx, root)?;
        // Indexed entries have their own explicit action. Only a legacy
        // reference can still use the older file-level action.
        let indexed = tx
            .prepare_cached("SELECT EXISTS(SELECT 1 FROM catalog_position_member WHERE reference_id=?1)")?
            .query_row([requested], |r| r.get::<_, bool>(0))?;
        let requested_key = if indexed {
            None
        } else {
            Self::music_resource_content_key_in_conn(&tx, requested)?
        };
        for (owner, _, file) in &mut files {
            if !matches!(
                file.availability,
                LocalFileAvailability::Available | LocalFileAvailability::Unknown
            ) {
                continue;
            }
            if file.retention == ResourceRetention::Cache {
                file.save_to_library =
                    selected_cache(&tx, file.observation)?.map(|(cache, _)| SaveToLibraryInvoke::Cache(cache));
            } else if let Some(key) = &requested_key
                && owner != requested
            {
                let missing = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM current_main_library_file r
                     WHERE r.id=?1 AND r.content_digest=?2 AND r.root_enabled=1 AND NOT EXISTS (
                         SELECT 1 FROM acquired_file_source s WHERE s.instance_id=r.id AND s.digest=r.content_digest
                            AND s.original_music_id=?3))",
                    params![file.observation.instance_id, key.digest(), requested],
                    |row| row.get::<_, bool>(0),
                )?;
                if missing {
                    file.save_to_library = Some(SaveToLibraryInvoke::Existing {
                        selection: None,
                        original_id: requested.clone(),
                        content_key: key.clone(),
                    });
                }
            }
        }
        let selected_index = if let Some(selected) = selected {
            Some(
                files
                    .iter()
                    .position(|(_, _, file)| file.observation.instance_id == selected)
                    .context("selected resource is no longer associated")?,
            )
        } else {
            let mut direct = files
                .iter()
                .enumerate()
                .filter(|(_, (owner, _, _))| owner == &music_id)
                .map(|(index, _)| index);
            match (direct.next(), direct.next()) {
                (Some(index), None) => Some(index),
                _ if files.len() == 1 => Some(0),
                _ => None,
            }
        };
        let selected_resource = if let Some(index) = selected_index {
            let (owner, library_id, file) = &files[index];
            music = Self::music_file_detail_in_conn(&tx, owner)?.context("selected file catalog disappeared")?;
            music.private.local_path = file.local_path.clone();
            music.private.library_id = library_id.clone();
            music.meta.size = file.observation.file_version.size;
            Some(file.observation.instance_id)
        } else {
            music.private.local_path.clear();
            music.private.library_id = None;
            None
        };
        let catalog_music = if music.meta.id != catalog_music_id {
            Self::music_file_detail_in_conn(&tx, &catalog_music_id)?
        } else {
            None
        };
        tx.commit()?;
        Ok(Some(MusicFileDetail {
            positions,
            catalog_music_id,
            catalog_music,
            music,
            resources: files.into_iter().map(|(_, _, file)| file).collect(),
            selected_resource,
        }))
    }
}
