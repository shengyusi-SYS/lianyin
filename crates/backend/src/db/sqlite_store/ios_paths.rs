//! Relocate only app-managed local paths in one startup transaction.
use anyhow::{Result, anyhow, ensure};
use rusqlite::{TransactionBehavior, params};
use std::path::Path;

use super::SqliteStore;
use crate::{db::AppDb, platform::ios_container_paths::ManagedContainerPaths};

impl AppDb {
    pub(crate) fn relocate_ios_managed_paths(&self, paths: &ManagedContainerPaths) -> Result<usize> {
        self.sqlite.relocate_ios_managed_paths(paths)
    }
}

impl SqliteStore {
    fn relocate_ios_managed_paths(&self, paths: &ManagedContainerPaths) -> Result<usize> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow!("SQLite connection lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = paths.current_range();
        let mut changed = 0;
        // Local-file facts only. IDs, resource observations, playlist references,
        // metadata timestamps and all remote/external locators stay intact.
        for (table, column, predicate) in [
            ("library", "path", "source IS NULL"),
            ("music_resource_instance", "local_path", "1"),
            ("music", "local_path", "1"),
            ("music_lyrics", "sidecar_path", "1"),
        ] {
            let query = format!(
                "SELECT rowid, {column} FROM {table} WHERE {predicate} AND {column} >= ?1 AND {column} < ?2 AND NOT ({column} >= ?3 AND {column} < ?4)"
            );
            let mut updates = Vec::new();
            for (begin, end) in paths.candidate_ranges() {
                let mut statement = tx.prepare(&query)?;
                let rows = statement.query_map(params![begin, end, current.0, current.1], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?;
                for row in rows {
                    let (rowid, path) = row?;
                    if let Some(relocated) = paths.relocated(Path::new(&path)) {
                        updates.push((rowid, lianyin_share::normalize_path(&relocated)));
                    }
                }
            }
            for (rowid, relocated) in updates {
                if table == "library" {
                    let collision: bool = tx.query_row(
                        "SELECT EXISTS(SELECT 1 FROM library WHERE path=?1 AND rowid<>?2)",
                        params![relocated, rowid],
                        |row| row.get(0),
                    )?;
                    ensure!(!collision, "application library relocation has a conflicting target");
                }
                // The resource local_path UNIQUE constraint also rejects an
                // ambiguous target. Any failure rolls back all four columns.
                changed += tx.execute(
                    &format!("UPDATE {table} SET {column}=?1 WHERE rowid=?2"),
                    params![relocated, rowid],
                )?;
            }
        }
        tx.commit()?;
        if changed > 0 {
            tracing::info!(changed, "Application-managed paths relocated after container update");
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::{
        library::{Library, LibraryMeta, LibraryPrivate},
        music::{Music, MusicId, MusicListEntryId, MusicMeta, MusicPrivate},
        music_list::{ListKind, MusicList, SourceType},
        resource::{ResourceObservation, ResourceReadConstraint},
    };
    use rusqlite::params;
    use std::{fs, io::Read, path::PathBuf};

    struct MovedContainer {
        _temp: tempfile::TempDir,
        old: PathBuf,
        home: PathBuf,
        profile: PathBuf,
        db: AppDb,
        musics: Vec<Music>,
        observations: Vec<ResourceObservation>,
        entry: MusicListEntryId,
    }

    fn moved_container() -> MovedContainer {
        let temp = tempfile::tempdir().unwrap();
        let old = temp.path().join("00000000-0000-4000-8000-000000000001");
        let home = temp.path().join("00000000-0000-4000-8000-000000000002");
        let profile_suffix = "Library/Application Support/lianyin";
        let profile = old.join(profile_suffix);
        let db = AppDb::new_for_test(&profile).unwrap();
        let roots = [
            old.join("Documents/Music"),
            profile.join("library"),
            profile.join("audio-cache"),
        ];
        for (id, path) in [("imported", &roots[0]), ("main", &roots[1])] {
            db.create_library(&Library {
                meta: LibraryMeta {
                    id: id.into(),
                    path: path.to_string_lossy().into_owned(),
                    ..Default::default()
                },
                private: LibraryPrivate {
                    enabled: true,
                    is_default: id == "main",
                    ..Default::default()
                },
                ..Default::default()
            })
            .unwrap();
        }
        let mut musics = Vec::new();
        let mut observations = Vec::new();
        for (index, root) in roots.iter().enumerate() {
            fs::create_dir_all(root).unwrap();
            let path = root.join("tone.wav");
            fs::write(&path, b"generated bytes for resource-open contract").unwrap();
            let music = Music {
                meta: MusicMeta {
                    id: uuid::Uuid::from_u128(index as u128 + 1).into(),
                    title: "Synthetic".into(),
                    origin_type: "Local".into(),
                    ..Default::default()
                },
                private: MusicPrivate {
                    local_path: path.to_string_lossy().into_owned(),
                    library_id: [Some("imported"), Some("main"), None][index].map(str::to_owned),
                    ..Default::default()
                },
                ..Default::default()
            };
            let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(&path).unwrap()).unwrap();
            observations.push(
                db.observe_local_resources(&[(music.clone(), version)])
                    .unwrap()
                    .remove(0),
            );
            musics.push(music);
        }
        let lyric = roots[0].join("tone.lrc");
        fs::write(&lyric, b"[00:00]generated lyric").unwrap();
        db.create_music_list(&MusicList {
            id: "retained-list".into(),
            kind: ListKind::Collection,
            source_type: SourceType::Explicit,
            is_visible: true,
            ..Default::default()
        })
        .unwrap();
        let entry: MusicListEntryId = uuid::Uuid::from_u128(100).into();
        {
            let conn = db.sqlite.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO music_lyrics(music_id, sidecar_path) VALUES (?1, ?2)",
                params![musics[0].meta.id, lyric.to_str().unwrap()],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO list_music(entry_id, list_id, music_id, sort_order) VALUES (?1, 'retained-list', ?2, 0)",
                params![entry, musics[0].meta.id],
            )
            .unwrap();
        }
        drop(db);
        fs::rename(&old, &home).unwrap();
        let profile = home.join(profile_suffix);
        let db = AppDb::new_for_test(&profile).unwrap();
        MovedContainer {
            _temp: temp,
            old,
            home,
            profile,
            db,
            musics,
            observations,
            entry,
        }
    }

    // T2: a real directory move and reopened SQLite, then the production file
    // reader. This checks persisted identity/path handoff, not audio decoding.
    #[test]
    fn ios_file_container_move_preserves_resource_playlist_and_lyric_reads() {
        let moved = moved_container();
        let paths = ManagedContainerPaths::new(&moved.home, &moved.profile).unwrap();
        moved.db.relocate_ios_managed_paths(&paths).unwrap();
        for (music, observation) in moved.musics.iter().zip(&moved.observations) {
            let mut opened = crate::resource_reader::open_local_resource(
                &moved.db,
                &music.meta.id,
                &ResourceReadConstraint {
                    instance_id: Some(observation.instance_id),
                    ..Default::default()
                },
            )
            .expect("a retained catalog resource must still open after an app update")
            .unwrap();
            assert_eq!(opened.identity.instance_id, observation.instance_id);
            assert_eq!(opened.identity.observation_revision, Some(observation.revision));
            let mut bytes = Vec::new();
            opened.file.read_to_end(&mut bytes).unwrap();
            assert_eq!(bytes, b"generated bytes for resource-open contract");
            assert_eq!(
                moved.db.get_list_music(vec![music.meta.id.clone()]).unwrap()[0]
                    .private
                    .local_path,
                moved
                    .home
                    .join(
                        PathBuf::from(&music.private.local_path)
                            .strip_prefix(&moved.old)
                            .unwrap()
                    )
                    .to_str()
                    .unwrap()
            );
        }
        let library = moved
            .db
            .find_library_by_path(&moved.home.join("Documents/Music"))
            .unwrap()
            .unwrap();
        assert_eq!(library.meta.id, "imported");
        assert_eq!(
            moved.db.find_default_library().unwrap().unwrap().meta.path,
            moved.profile.join("library").to_str().unwrap()
        );
        let lyrics = moved
            .db
            .get_music_lyrics_row(&moved.musics[0].meta.id)
            .unwrap()
            .unwrap();
        assert_eq!(fs::read(&lyrics.sidecar_path).unwrap(), b"[00:00]generated lyric");
        let list = moved
            .db
            .get_musiclist_export_snapshot(&"retained-list".to_owned())
            .unwrap()
            .unwrap();
        assert_eq!(list.entries[0].entry_id, moved.entry);
        assert_eq!(
            list.entries[0].local_path.as_deref(),
            Some(moved.home.join("Documents/Music/tone.wav").to_str().unwrap())
        );
        assert_eq!(
            moved.db.relocate_ios_managed_paths(&paths).unwrap(),
            0,
            "reopening must be idempotent"
        );
    }

    #[test]
    fn ios_file_container_target_collision_rolls_back_all_path_changes() {
        let moved = moved_container();
        let mut duplicate = moved.musics[0].clone();
        duplicate.meta.id = MusicId::from(uuid::Uuid::from_u128(99));
        duplicate.private.local_path = moved
            .home
            .join("Documents/Music/tone.wav")
            .to_string_lossy()
            .into_owned();
        let version =
            lianyin_media::file_identity::resource_file_version(&fs::metadata(&duplicate.private.local_path).unwrap())
                .unwrap();
        moved.db.observe_local_resources(&[(duplicate, version)]).unwrap();
        let paths = ManagedContainerPaths::new(&moved.home, &moved.profile).unwrap();
        assert!(moved.db.relocate_ios_managed_paths(&paths).is_err());
        let conn = moved.db.sqlite.conn.lock().unwrap();
        let library: String = conn
            .query_row("SELECT path FROM library WHERE id='imported'", [], |row| row.get(0))
            .unwrap();
        assert_eq!(library, moved.old.join("Documents/Music").to_str().unwrap());
        let path: String = conn
            .query_row(
                "SELECT local_path FROM music_resource_instance WHERE id=?1",
                [moved.observations[0].instance_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(path, moved.musics[0].private.local_path);
    }
}
