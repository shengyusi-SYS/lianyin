use iroh::SecretKey;
use lianyin_share::structs::{
    invoke::MusicFileDetailTarget,
    library::Library,
    music::{Music, MusicId, MusicMeta},
    resource::{FileContentKey, ResourceFileVersion, ResourceObservation},
};
use rusqlite_migration::{M, Migrations};

use super::*;
use crate::db::{AcquiredMusicResourceInput, RemoteMusicLocalizationInput};

fn store() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    (dir, store)
}

fn remote(store: &SqliteStore, meta: MusicMeta) -> MusicId {
    store
        .localize_remote_music_batch(
            "peer",
            &[RemoteMusicLocalizationInput {
                requested_music_id: meta.id.clone(),
                resolved_music_id: meta.id.clone(),
                meta,
            }],
        )
        .unwrap()
        .local_music_ids
        .remove(0)
}

fn commit(store: &SqliteStore, observation: ResourceObservation, music: &Music) -> Music {
    let task = store.claim_resource_metadata_for_refresh(observation).unwrap().unwrap();
    let committed = store.commit_resource_metadata(&task, music).unwrap().unwrap();
    assert!(store.finish_resource_metadata(&committed, true).unwrap());
    store.get_music_file_detail(&committed.music_id).unwrap().unwrap()
}

#[test]
fn catalog_adoption_managed_refresh_and_remote_fills_have_different_authority() {
    // One real SQLite journey: local tags refresh, independent release stays,
    // and both the adopted projection and its search index agree.
    let (dir, store) = store();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "display fallback".into();
    music.private.local_path = dir.path().join("track.flac").to_string_lossy().into_owned();
    let version = ResourceFileVersion {
        size: 10,
        modified_ns: Some(1),
    };
    let observation = store.observe_local_resource(&music, version).unwrap();
    music.meta.title = "Localtitle".into();
    music.meta.artist = "Artist".into();
    music.meta.artist_letter = "A".into();
    music.meta.genre = "Rock".into();
    music.detail.comment = "original comment".into();
    commit(&store, observation, &music);

    let remote_id = MusicId::new();
    // Tie the remote locator with actual exact-content evidence, rather than
    // equating a legacy tag hash with byte identity.
    let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    store.confirm_resource_content(observation, &key).unwrap();
    let meta = MusicMeta {
        id: remote_id,
        title: "Remote conflict".into(),
        album: "Adoptedrelease".into(),
        album_artist: "Release artist".into(),
        year: 2001,
        content_key: Some(key),
        ..Default::default()
    };
    assert_eq!(remote(&store, meta), music.meta.id);
    let adopted = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(adopted.meta.title, "Localtitle");
    assert_eq!(adopted.meta.album, "Adoptedrelease");

    music.meta.title = "Updatedlocal".into();
    music.meta.album = "Old file release".into();
    music.meta.album_artist = "Old file artist".into();
    music.meta.year = 1990;
    music.meta.genre.clear();
    music.meta.artist.clear();
    music.meta.artist_letter.clear();
    music.detail.comment.clear();
    music.detail.sample_rate = 48_000;
    music.detail.codec = "flac".into();
    music.detail.bits_per_sample = 24;
    let updated = commit(&store, observation, &music);
    assert_eq!(updated.meta.title, "Updatedlocal");
    assert_eq!(updated.meta.album, "Adoptedrelease");
    assert_eq!(updated.meta.album_artist, "Release artist");
    assert_eq!(updated.meta.year, 2001);
    assert!(updated.meta.genre.is_empty());
    assert!(updated.meta.artist.is_empty());
    assert!(updated.meta.artist_letter.is_empty());
    assert!(updated.detail.comment.is_empty());
    assert_eq!(updated.detail.sample_rate, 48_000);
    assert_eq!(updated.detail.codec, "flac");
    assert_eq!(updated.detail.bits_per_sample, 24);
    let origins = store.playback_file_origins(&[observation.instance_id]).unwrap();
    let audio = origins[&observation.instance_id].audio.as_ref().unwrap();
    assert_eq!(
        (audio.codec.as_str(), audio.bits_per_sample, audio.sample_rate),
        ("flac", 24, 48_000)
    );
    assert_eq!(
        store.search_musics("Updatedlocal", 0, 10).unwrap().items[0].id,
        music.meta.id
    );
    assert_eq!(
        store.search_musics("Adoptedrelease", 0, 10).unwrap().items[0].id,
        music.meta.id
    );
    assert_eq!(store.search_musics("Localtitle", 0, 10).unwrap().total, 0);
}

#[test]
fn catalog_adoption_remote_conflicts_stay_stable_with_or_without_complete_key() {
    for content_key in [None, Some(FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap())] {
        let (_dir, store) = store();
        let id = MusicId::new();
        let meta = MusicMeta {
            id: id.clone(),
            title: "Adopted".into(),
            artist: "Artist".into(),
            album: "Release".into(),
            content_key,
            ..Default::default()
        };
        let local = remote(&store, meta.clone());
        let changed = MusicMeta {
            title: "Other".into(),
            artist: "Different".into(),
            artists: vec!["Different".into()],
            album: "Different release".into(),
            year: 2025,
            genre: "New known genre".into(),
            ..meta
        };
        assert_eq!(remote(&store, changed), local);
        let adopted = store.get_music_file_detail(&local).unwrap().unwrap();
        assert_eq!(adopted.meta.title, "Adopted");
        assert_eq!(adopted.meta.artist, "Artist");
        assert!(
            adopted.meta.artists.is_empty(),
            "conflicting credit group must not be spliced"
        );
        assert_eq!(adopted.meta.album, "Release");
        assert_eq!(adopted.meta.year, 0, "conflicting release must not lend its year");
        assert_eq!(adopted.meta.genre, "New known genre");
    }
}

// T2: real external admission, exact-content convergence and adoption transactions.
// The same WebDAV resource can maintain its own fields or join an adopted catalog.
#[test]
fn cli_release_update_webdav_uses_field_maintenance_after_identity_convergence() {
    use crate::external_source::{ExternalEntry, ExternalVersion, http::ExternalReadTarget};
    use lianyin_share::structs::{catalog_metadata::CatalogUpdateDecision, external_source::ExternalSourceKind};

    for file_maintained in [true, false] {
        let (_dir, store) = store();
        store
            .create_external_library(&Library::empty("webdav".into()), ExternalSourceKind::WebDav, false)
            .unwrap();
        let key = FileContentKey::from_blake3_hex(&"e".repeat(64)).unwrap();
        let adopted = MusicMeta {
            id: MusicId::new(),
            title: "Adopted title".into(),
            album: "Adopted release".into(),
            content_key: Some(key.clone()),
            ..Default::default()
        };
        if !file_maintained {
            remote(&store, adopted.clone());
        }
        let resource = store
            .admit_external_entries(
                "webdav",
                1,
                &[ExternalEntry {
                    native_id: "/track.flac".into(),
                    version: ExternalVersion::default(),
                    music: Music::default(),
                }],
            )
            .unwrap()
            .resources
            .remove(0);
        if file_maintained {
            let mut first = CatalogMetadata::default();
            first.meta.title = "File title".into();
            store
                .external_metadata_page("webdav", 1, &[(resource.clone(), first)], true)
                .unwrap();
        }
        store
            .confirm_external_content(
                &ExternalReadTarget {
                    music_id: resource.music_id.clone(),
                    instance_id: resource.instance_id,
                    revision: resource.revision,
                    version: resource.version.clone(),
                    file_size: 0,
                    resource: Default::default(),
                },
                &key,
            )
            .unwrap();
        if file_maintained {
            assert_eq!(remote(&store, adopted), resource.music_id);
        }
        let resource = store.external_resource(resource.instance_id).unwrap().unwrap();
        let id = &resource.music_id;
        {
            // Represent existing explicit user intent without adding an editor.
            let conn = store.conn.lock().unwrap();
            let mut maintenance = Maintenance::read(&conn, id).unwrap();
            assert_eq!(maintenance.file_maintained, file_maintained);
            maintenance.groups.insert(MetadataGroup::Genre, GroupPolicy::Protected);
            maintenance.save(&conn, id).unwrap();
        }
        let mut incoming = CatalogMetadata::from(&store.get_music_file_detail(id).unwrap().unwrap());
        incoming.meta.title = "New file title".into();
        incoming.meta.album = "New adopted release".into();
        incoming.meta.genre = "Rock".into();
        incoming.detail.sample_rate = 48_000;
        let page = store
            .external_metadata_page("webdav", 1, &[(resource.clone(), incoming.clone())], true)
            .unwrap();
        let current = store.get_music_file_detail(id).unwrap().unwrap();
        assert_eq!(
            current.meta.title,
            if file_maintained {
                "New file title"
            } else {
                "Adopted title"
            }
        );
        assert_eq!(current.meta.album, "Adopted release");
        assert_eq!(current.detail.sample_rate, 48_000);
        assert_eq!(
            page.differences.len(),
            1,
            "WebDAV independent fields must reach the policy transaction"
        );
        let groups = &page.differences[0].groups;
        assert_eq!(
            groups.iter().any(|group| group.group == MetadataGroup::Title),
            !file_maintained
        );
        assert!(
            groups
                .iter()
                .any(|group| group.group == MetadataGroup::Release && !group.protected)
        );
        assert!(
            groups
                .iter()
                .any(|group| group.group == MetadataGroup::Genre && group.protected)
        );
        let accepted = store
            .decide_external_metadata("webdav", 1, &page.differences, &CatalogUpdateDecision::AcceptRemaining)
            .unwrap();
        assert!(accepted.differences.is_empty());
        assert_eq!(accepted.counts.protected_groups, 1);
        let current = store.get_music_file_detail(id).unwrap().unwrap();
        assert_eq!(current.meta.title, "New file title");
        assert_eq!(current.meta.album, "New adopted release");
        assert!(current.meta.genre.is_empty());

        incoming.meta.title = "Later file title".into();
        incoming.meta.album = "Rejected release".into();
        let page = store
            .external_metadata_page("webdav", 1, &[(resource.clone(), incoming.clone())], true)
            .unwrap();
        store
            .decide_external_metadata("webdav", 1, &page.differences, &CatalogUpdateDecision::KeepRemaining)
            .unwrap();
        let repeated = store
            .external_metadata_page("webdav", 1, &[(resource.clone(), incoming)], true)
            .unwrap();
        assert!(
            repeated.differences.is_empty(),
            "same rejected input must not be offered again"
        );
        let current = store.get_music_file_detail(id).unwrap().unwrap();
        assert_eq!(
            current.meta.title,
            if file_maintained {
                "Later file title"
            } else {
                "New file title"
            }
        );
        assert_eq!(current.meta.album, "New adopted release");
        assert!(current.meta.genre.is_empty());
    }
}

#[test]
fn catalog_adoption_acquired_copy_does_not_promote_file_maintenance() {
    let (dir, store) = store();
    store
        .create_library(&Library::new("downloads".into(), dir.path()).unwrap())
        .unwrap();
    let local = remote(
        &store,
        MusicMeta {
            id: MusicId::new(),
            title: "Adopted".into(),
            album: "Release".into(),
            ..Default::default()
        },
    );
    // Publication validates the actual file generation before registration.
    // Synthetic bytes suffice here: extraction is outside this DB contract.
    let path = dir.path().join("copy.flac");
    let bytes = [0u8; 123];
    std::fs::write(&path, bytes).unwrap();
    let input = AcquiredMusicResourceInput {
        music_id: local.clone(),
        library_id: Some("downloads".into()),
        retention: lianyin_share::structs::resource::ResourceRetention::Solidified,
        local_path: path.to_string_lossy().into_owned(),
        file_version: lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap(),
        content_key: FileContentKey::from_blake3_hex(blake3::hash(&bytes).to_hex().as_str()).unwrap(),
    };
    store.register_acquired_music_resource(&input).unwrap();
    let detail = store
        .get_music_resource_detail(&MusicFileDetailTarget::Music(local.clone()))
        .unwrap()
        .unwrap();
    let observation = detail.selected_file().unwrap().observation;
    let mut extracted = detail.music;
    extracted.meta.title = "Old tags".into();
    extracted.meta.album = "Old release".into();
    extracted.meta.size = 123;
    extracted.meta.duration_ms = 12_000;
    extracted.detail.format = "flac".into();
    extracted.detail.sample_rate = 44_100;
    let actual = commit(&store, observation, &extracted);
    assert_eq!(actual.meta.id, local);
    assert_eq!(actual.meta.title, "Adopted");
    assert_eq!(actual.meta.album, "Release");
    assert_eq!(actual.meta.duration_ms, 12_000);
    assert_eq!(actual.detail.format, "flac");
    assert_eq!(actual.detail.sample_rate, 44_100);

    // A later changed acquired file creates a new catalog, but the retained
    // resource is still an acquired copy rather than a managed original.
    let mut changed_file = actual;
    changed_file.private.local_path = input.local_path;
    changed_file.meta.size = 124;
    std::fs::write(&path, [1u8; 124]).unwrap();
    let changed = store
        .observe_local_resource(
            &changed_file,
            lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap(),
        )
        .unwrap();
    let settled = commit(&store, changed, &changed_file);
    let replacement = store
        .get_music_resource_detail(&MusicFileDetailTarget::Resource(changed.instance_id))
        .unwrap()
        .unwrap()
        .music
        .meta
        .id;
    assert_eq!(replacement, settled.meta.id);
    assert_ne!(replacement, local);
    assert_eq!(
        store.get_music_file_detail(&local).unwrap().unwrap().meta.title,
        "Adopted"
    );
    let conn = store.conn.lock().unwrap();
    assert!(!Maintenance::read(&conn, &replacement).unwrap().file_maintained);
}

#[test]
fn catalog_adoption_fallback_is_unknown_and_protected_empty_is_not_refilled() {
    let (dir, store) = store();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "filename fallback".into();
    music.private.local_path = dir.path().join("track.flac").to_string_lossy().into_owned();
    let observation = store
        .observe_local_resource(
            &music,
            ResourceFileVersion {
                size: 0,
                modified_ns: Some(1),
            },
        )
        .unwrap();
    let key = FileContentKey::from_blake3_hex(&"d".repeat(64)).unwrap();
    store.confirm_resource_content(observation, &key).unwrap();
    assert_eq!(
        remote(
            &store,
            MusicMeta {
                id: MusicId::new(),
                title: "Real title".into(),
                content_key: Some(key),
                ..Default::default()
            }
        ),
        music.meta.id
    );
    assert_eq!(
        store.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta.title,
        "Real title"
    );

    // A persisted protected empty is distinct from unknown. This fixture does
    // not add a production editor or claim that an editing UI already exists.
    {
        let conn = store.conn.lock().unwrap();
        let mut policy = Maintenance::read(&conn, &music.meta.id).unwrap();
        policy.groups.insert(MetadataGroup::Genre, GroupPolicy::Protected);
        policy.save(&conn, &music.meta.id).unwrap();
    }
    music.meta.genre = "Must not fill".into();
    music.meta.title = "Old file title".into();
    let result = commit(&store, observation, &music);
    assert_eq!(result.meta.title, "Real title");
    assert!(result.meta.genre.is_empty());
}

#[test]
fn catalog_adoption_migration_preserves_old_values_and_rolls_back_before_reopen() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let mut conn = Connection::open(&path).unwrap();
    Migrations::new(vec![
        M::up(include_str!("../../../../../migrations/001_init_v2.sql")),
        M::up(include_str!(
            "../../../../../migrations/002_remote_music_localization_indexes.sql"
        )),
        M::up(include_str!("../../../../../migrations/003_music_file_name.sql")),
        M::up_with_hook(
            include_str!("../../../../../migrations/004_catalog_resources.sql"),
            super::super::super::resource::migration::migrate_legacy_resources,
        ),
        M::up(include_str!(
            "../../../../../migrations/005_remote_metadata_resolution.sql"
        )),
        M::up_with_hook(
            include_str!("../../../../../migrations/006_search_original_text.sql"),
            super::super::super::search_index::migrate,
        ),
    ])
    .to_latest(&mut conn)
    .unwrap();
    let managed = MusicId::new();
    let copy = MusicId::new();
    conn.execute("INSERT INTO music(id, title, local_path) VALUES (?1, 'Preserved local', '/synthetic/managed.flac'), (?2, 'Preserved adopted', '/synthetic/copy.flac')", params![managed, copy]).unwrap();
    for (id, path, retention) in [
        (&managed, "/synthetic/managed.flac", "managed"),
        (&copy, "/synthetic/copy.flac", "solidified"),
    ] {
        conn.execute("INSERT INTO music_resource_instance(id, music_id, local_path, retention, observed_size) VALUES (?1, ?2, ?3, ?4, 0)", params![lianyin_share::structs::resource::ResourceInstanceId::new(), id, path, retention]).unwrap();
    }
    conn.execute_batch("CREATE VIEW music_metadata_maintenance AS SELECT id FROM music;")
        .unwrap();
    drop(conn);
    assert!(SqliteStore::new(&path, SecretKey::generate().public()).is_err());
    let conn = Connection::open(&path).unwrap();
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        6
    );
    assert_eq!(
        conn.query_row("SELECT title FROM music WHERE id = ?1", [&managed], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "Preserved local"
    );
    conn.execute_batch("DROP VIEW music_metadata_maintenance").unwrap();
    drop(conn);
    for _ in 0..2 {
        let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
        let conn = store.conn.lock().unwrap();
        assert!(Maintenance::read(&conn, &managed).unwrap().file_maintained);
        assert!(!Maintenance::read(&conn, &copy).unwrap().file_maintained);
        assert_eq!(
            conn.query_row("SELECT title FROM music WHERE id = ?1", [&copy], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "Preserved adopted"
        );
    }
}
