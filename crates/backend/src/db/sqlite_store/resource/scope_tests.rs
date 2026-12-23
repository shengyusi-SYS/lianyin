use std::fs;

use iroh::SecretKey;
use lianyin_share::structs::{
    library::Library,
    music::{Music, MusicId, MusicListEntryId},
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    query::{AlbumSortField, ArtistSortField},
    resource::{FileContentKey, ResourceContentConfirmation},
};
use rusqlite::params;
use tempfile::TempDir;

use super::SqliteStore;

fn three_confirmed_copies() -> (TempDir, SqliteStore, [MusicId; 3]) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    for id in ["library-a", "library-b"] {
        let path = dir.path().join(id);
        fs::create_dir(&path).unwrap();
        store.create_library(&Library::new(id.into(), &path).unwrap()).unwrap();
    }
    // Official 102400-byte vector: all three files contain exactly the same bytes.
    let bytes: Vec<u8> = (0..=250).cycle().take(102_400).collect();
    let key =
        FileContentKey::from_blake3_hex("bc3e3d41a1146b069abffad3c0d44860cf664390afce4d9661f7902e7943e085").unwrap();
    let ids = [MusicId::new(), MusicId::new(), MusicId::new()];
    for (index, id) in ids.iter().enumerate() {
        let library_id = if index == 2 { "library-b" } else { "library-a" };
        let path = dir.path().join(library_id).join(format!("{index}.flac"));
        fs::write(&path, &bytes).unwrap();
        let mut music = Music::default();
        music.meta.id = id.clone();
        music.meta.title = "Shared adopted title".into();
        music.meta.artist = "Artist".into();
        music.meta.album = "Album".into();
        music.meta.size = 102_400;
        music.private.local_path = path.to_string_lossy().into_owned();
        music.private.library_id = Some(library_id.into());
        let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(&path).unwrap()).unwrap();
        let observation = store.observe_local_resource(&music, version).unwrap();
        assert!(matches!(
            store.confirm_resource_content(observation, &key).unwrap(),
            ResourceContentConfirmation::Confirmed { .. }
        ));
    }
    (dir, store, ids)
}

#[test]
fn catalog_resource_library_pages_and_complete_sources_share_effective_scope() {
    // T1: a physical copy in each library confers scope, without multiplying rows.
    let (_dir, store, ids) = three_confirmed_copies();
    for library_id in ["library-a", "library-b"] {
        let page = store
            .query_library_musics(library_id, None, 1, &SortField::Title, &SortOrder::Asc, true, true)
            .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(
            page.items[0]
                .resource_facts
                .iter()
                .map(|fact| fact.permanent_count)
                .sum::<u64>(),
            3
        );
        assert_eq!(
            page.items.iter().map(|meta| meta.id.clone()).collect::<Vec<_>>(),
            vec![ids[0].clone()]
        );
        assert!(!page.has_more);
        assert_eq!(store.get_library_music_ids(library_id).unwrap(), vec![ids[0].clone()]);
        let ordered = store
            .query_ordered_music_ids_for_library_scope(library_id, false, &SortField::Title, &SortOrder::Asc, true)
            .unwrap();
        assert_eq!(ordered, vec![ids[0].clone()]);
    }
    assert_eq!(
        store
            .query_library_musics("", None, 10, &SortField::Title, &SortOrder::Asc, true, true)
            .unwrap()
            .total,
        1
    );
}

#[test]
fn catalog_resource_library_statistics_count_catalogs_and_physical_bytes_separately() {
    let (_dir, store, _ids) = three_confirmed_copies();
    let conn = store.conn.lock().unwrap();
    for (library_id, expected_size) in [("library-a", 204_800), ("library-b", 102_400)] {
        let stats = conn
            .query_row(
                "SELECT music_count, total_size FROM catalog_library_summary WHERE id = ?1",
                [library_id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .unwrap();
        assert_eq!(stats, (1, expected_size));
    }
}

#[test]
fn catalog_resource_playlist_reads_redirects_without_collapsing_duplicate_entries() {
    let (_dir, store, ids) = three_confirmed_copies();
    let entries = [
        MusicListEntryId::new(),
        MusicListEntryId::new(),
        MusicListEntryId::new(),
    ];
    {
        let conn = store.conn.lock().unwrap();
        conn.execute("INSERT INTO music_list(id, kind) VALUES ('queue', 'queue')", [])
            .unwrap();
        for (rank, entry) in entries.iter().enumerate() {
            conn.execute(
                "INSERT INTO list_music(entry_id, list_id, music_id, sort_order) VALUES (?1, 'queue', ?2, ?3)",
                params![entry, ids[rank], rank as i64],
            )
            .unwrap();
        }
    }
    let page = store.query_playlist_tracks("queue", 0, 10).unwrap();
    assert_eq!(page.total, 3);
    assert_eq!(
        page.items
            .iter()
            .map(|entry| entry.entry_id.clone())
            .collect::<Vec<_>>(),
        entries
    );
    assert!(page.items.iter().all(|entry| entry.music.id == ids[0]));
}

#[test]
fn catalog_resource_changed_copy_keeps_old_references_and_starts_new_catalog_history() {
    let (_dir, store, ids) = three_confirmed_copies();
    let mut changed = store.get_music_file_detail(&ids[1]).unwrap().unwrap();
    changed.private.play_count = 7;
    store.update_music(changed.clone()).unwrap();
    fs::write(&changed.private.local_path, []).unwrap();
    let version =
        lianyin_media::file_identity::resource_file_version(&fs::metadata(&changed.private.local_path).unwrap())
            .unwrap();
    let observation = store.observe_local_resource(&changed, version).unwrap();
    let new_key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    store.confirm_resource_content(observation, &new_key).unwrap();
    // Other permanent copies retain the old catalog; metadata settles this changed instance.
    let task = store.claim_resource_metadata_for_refresh(observation).unwrap().unwrap();
    changed.meta.id = task.music_id.clone();
    changed.meta.size = version.size;
    let task = store.commit_resource_metadata(&task, &changed).unwrap().unwrap();
    assert!(store.finish_resource_metadata(&task, true).unwrap());
    let new_id = task.music_id;
    assert_ne!(new_id, ids[0]);
    assert_eq!(store.resolve_music_identity(&ids[1]).unwrap(), Some(ids[0].clone()));
    let new_music = store.get_music_file_detail(&new_id).unwrap().unwrap();
    assert_eq!(
        new_music.private.play_count, 0,
        "different content does not inherit another file's play history"
    );
    assert_eq!(
        new_music.meta.size, 0,
        "new resource facts come from the current observation"
    );
    let conn = store.conn.lock().unwrap();
    let stats = conn
        .query_row(
            "SELECT music_count, total_size FROM catalog_library_summary WHERE id = 'library-a'",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
        )
        .unwrap();
    assert_eq!(stats, (2, 102_400));
}

#[test]
fn catalog_resource_aggregates_and_complete_album_artist_sources_use_effective_scope() {
    let (_dir, store, ids) = three_confirmed_copies();
    for library in ["library-a", "library-b", ""] {
        let albums = store
            .query_albums(library, 0, 10, true, &AlbumSortField::Name, &SortOrder::Asc)
            .unwrap();
        assert_eq!(albums.total, 1);
        assert_eq!(
            albums.items[0].track_count, 1,
            "physical copies do not multiply album tracks"
        );
        let artists = store
            .query_artists(library, 0, 10, true, &ArtistSortField::Name, &SortOrder::Asc)
            .unwrap();
        assert_eq!(artists.total, 1);
        assert_eq!(artists.items[0].track_count, 1);
        assert_eq!(artists.items[0].album_count, 1);
    }
    assert_eq!(
        store
            .query_ordered_music_ids_for_album("Album", None, &SortField::Title, &SortOrder::Asc)
            .unwrap(),
        vec![ids[0].clone()]
    );
    assert_eq!(
        store
            .query_ordered_music_ids_for_artist("Artist", &SortField::Title, &SortOrder::Asc)
            .unwrap(),
        vec![ids[0].clone()]
    );
    assert_eq!(store.query_album_tracks("Album", "").unwrap().len(), 1);
    assert_eq!(store.query_artist_tracks("Artist").unwrap().len(), 1);
    assert_eq!(
        store
            .query_ordered_music_ids_for_explicit_ids(&ids[1..], &SortField::Title, &SortOrder::Asc, true)
            .unwrap(),
        vec![ids[0].clone()]
    );
    assert_eq!(store.get_all_music_ids().unwrap(), vec![ids[0].clone()]);
}

#[test]
fn catalog_resource_search_pages_count_effective_entries_before_limiting() {
    let (_dir, store, ids) = three_confirmed_copies();
    let page = store.search_musics("Shared", 0, 1).unwrap();
    assert_eq!(page.total, 1);
    assert!(!page.has_more);
    assert_eq!(page.items[0].id, ids[0]);
    assert_eq!(
        page.items[0]
            .resource_facts
            .iter()
            .map(|fact| fact.permanent_count)
            .sum::<u64>(),
        3
    );
    assert!(store.search_musics("Shared", 1, 1).unwrap().items.is_empty());
    let page = store
        .search_musics_exact("Shared", 0, 1, &SortField::Title, &SortOrder::Asc)
        .unwrap();
    assert_eq!(
        page.items[0]
            .resource_facts
            .iter()
            .map(|fact| fact.permanent_count)
            .sum::<u64>(),
        3
    );
    assert_eq!(page.total, 1);
    assert!(!page.has_more);
    assert_eq!(page.items[0].id, ids[0]);
    assert_eq!(
        store
            .search_albums("Album", 0, 10, &AlbumSortField::Name, &SortOrder::Asc)
            .unwrap()
            .items[0]
            .track_count,
        1
    );
    assert_eq!(
        store
            .search_artists("Artist", 0, 10, &ArtistSortField::Name, &SortOrder::Asc)
            .unwrap()
            .items[0]
            .track_count,
        1
    );
}

#[test]
fn catalog_resource_dynamic_library_collection_follows_all_physical_copies() {
    let (_dir, store, ids) = three_confirmed_copies();
    let list = MusicList {
        id: "library-collection".into(),
        kind: ListKind::Collection,
        source_type: SourceType::Library,
        source_filter: Some(serde_json::json!({"library_id": "library-b"})),
        ..Default::default()
    };
    store.create_music_list(&list).unwrap();
    let page = store.query_list_tracks(&list.id, 0, 10, None, None).unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].id, ids[0]);
    assert_eq!(store.query_first_track(&list).unwrap().unwrap().0.id, ids[0]);
    assert_eq!(store.resolve_music_id(&ids[2]).unwrap(), Some(ids[0].clone()));
}

// T1: the same current-resource projection drives lists, aggregates and complete
// playback sources. Saved sequences intentionally remain independent.
#[test]
fn catalog_resource_current_scope_tracks_last_copy_missing_restore_and_retirement() {
    let (dir, store, ids) = three_confirmed_copies();
    let observations = [
        ("library-a", "0.flac"),
        ("library-a", "1.flac"),
        ("library-b", "2.flac"),
    ]
    .map(|(library, name)| {
        store
            .find_music_scan_entry_by_local_path(&dir.path().join(library).join(name))
            .unwrap()
            .unwrap()
            .observation
    });
    let retained = store.get_music_file_detail(&ids[0]).unwrap().unwrap();
    let page = |library| {
        store
            .query_library_musics(library, None, 10, &SortField::Title, &SortOrder::Asc, true, true)
            .unwrap()
    };
    let stats = |library: &str| {
        store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT music_count,total_size FROM catalog_library_summary WHERE id=?1",
                [library],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
            )
            .unwrap()
    };
    store.mark_local_resource_missing(observations[0]).unwrap();
    assert_eq!(stats("library-a"), (1, 102_400));
    assert_eq!(page("library-a").total, 1);
    assert_eq!(store.get_root_scrape_stats("library-a").unwrap().total_count, 1);
    store.mark_local_resource_missing(observations[1]).unwrap();
    assert_eq!(stats("library-a"), (0, 0));
    assert_eq!(page("library-a").total, 0);
    assert_eq!(store.get_root_scrape_stats("library-a").unwrap().total_count, 0);
    assert_eq!(page("").total, 1, "another current copy remains local");
    assert_eq!(
        store
            .query_albums("library-a", 0, 10, true, &AlbumSortField::Name, &SortOrder::Asc)
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        store
            .query_artists("library-a", 0, 10, true, &ArtistSortField::Name, &SortOrder::Asc)
            .unwrap()
            .total,
        0
    );
    assert!(
        store
            .query_ordered_music_ids_for_library_scope("library-a", true, &SortField::Title, &SortOrder::Asc, true)
            .unwrap()
            .is_empty()
    );
    store.mark_local_resource_missing(observations[1]).unwrap();
    assert_eq!(stats("library-a"), (0, 0), "stale missing work must not double debit");
    let path = dir.path().join("library-a/0.flac");
    let mut restored = retained.clone();
    restored.private.local_path = path.to_string_lossy().into_owned();
    restored.private.library_id = Some("library-a".into());
    let version = lianyin_media::file_identity::resource_file_version(&fs::metadata(path).unwrap()).unwrap();
    store.observe_local_resource(&restored, version).unwrap();
    store.observe_local_resource(&restored, version).unwrap();
    assert_eq!(
        stats("library-a"),
        (1, 102_400),
        "restore once, without recounting identical observations"
    );
    store.delete_library("library-a".into()).unwrap();
    assert_eq!(page("").total, 1);
    store.mark_local_resource_missing(observations[2]).unwrap();
    assert_eq!(page("").total, 0, "retired copies cannot keep an entry in local scope");
    assert_eq!(
        store
            .query_library_musics("", None, 10, &SortField::Title, &SortOrder::Asc, false, true)
            .unwrap()
            .total,
        1
    );
    assert_eq!(
        store.get_music_file_detail(&ids[0]).unwrap().unwrap().meta.title,
        retained.meta.title
    );
}

#[test]
fn catalog_resource_current_scope_v14_upgrade_repairs_projection_and_preserves_history() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.db");
    let ids = [MusicId::new(), MusicId::new(), MusicId::new()];
    {
        let mut conn = rusqlite::Connection::open(&path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        // Build the actual historic schema through the migration dependency;
        // do not reverse-engineer it by removing columns from today's schema.
        crate::db::sqlite_store::migrations().to_version(&mut conn, 14).unwrap();
        for library in ["library-a", "library-b"] {
            conn.execute(
                "INSERT INTO library(id,path,music_count,total_size) VALUES (?1,?2,1,123)",
                params![library, dir.path().join(library).to_str()],
            )
            .unwrap();
        }
        for id in &ids {
            conn.execute("INSERT INTO music(id,title,artist,album,size) VALUES (?1,'Shared adopted title','Artist','Album',102400)", [id]).unwrap();
        }
        let digest = "bc3e3d41a1146b069abffad3c0d44860cf664390afce4d9661f7902e7943e085";
        conn.execute(
            "INSERT INTO file_content_identity(algorithm,digest,music_id) VALUES ('blake3',?1,?2)",
            params![digest, ids[0]],
        )
        .unwrap();
        for (index, id) in ids.iter().enumerate() {
            if index > 0 {
                conn.execute(
                    "INSERT INTO music_identity_redirect(previous_id,effective_id,basis) VALUES (?1,?2,'content')",
                    params![id, ids[0]],
                )
                .unwrap();
            }
            let library = if index == 2 { "library-b" } else { "library-a" };
            conn.execute("INSERT INTO music_resource_instance(id,music_id,local_path,library_id,observed_size,content_algorithm,content_digest,hash_state,availability) VALUES (?1,?2,?3,?4,102400,'blake3',?5,'completed','missing')", params![uuid::Uuid::now_v7().to_string(), id, dir.path().join(library).join(format!("{index}.flac")).to_str(), library, digest]).unwrap();
        }
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            14
        );
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM catalog_library_scope", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            3
        );
        conn.execute("INSERT INTO music_list(id,kind) VALUES ('retained','queue')", [])
            .unwrap();
        conn.execute(
            "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES (?2,'retained',?1,0)",
            params![ids[0], MusicListEntryId::new()],
        )
        .unwrap();
    }
    for _ in 0..2 {
        let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
        assert!(store.get_library_music_ids("library-a").unwrap().is_empty());
        assert_eq!(store.query_playlist_tracks("retained", 0, 10).unwrap().total, 1);
        assert!(store.get_music_file_detail(&ids[0]).unwrap().is_some());
        let conn = store.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM music_resource_instance", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            3
        );
        assert_eq!(
            conn.query_row(
                "SELECT SUM(music_count)+SUM(total_size) FROM catalog_library_summary",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
    }
}

#[test]
fn cache_management_sparse_and_preloaded_data_only_count_received_bytes() {
    // T2: occupation, an actual writer lock and the cleanup barrier have to agree.
    use crate::resource_publication::{CacheWriter, DefaultPublicationNotifier};
    let directory = tempfile::tempdir().unwrap();
    let db = crate::db::AppDb::new_for_test(directory.path()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let mut parts = [100_u64, 8].map(|size| {
        CacheWriter::open(
            db.clone(),
            music.meta.id.clone(),
            None,
            size,
            None,
            std::sync::Arc::new(DefaultPublicationNotifier),
            Some(blake3::hash(&size.to_le_bytes())),
        )
        .unwrap()
    });
    assert!(parts[0].write_chunk(96, b"tail"));
    assert!(parts[1].write_chunk(0, b"complete"));
    assert_eq!(db.clear_audio_cache().unwrap().busy, 2);
    drop(parts);
    // Simulate process loss after a tail write but before the first checkpoint.
    let mut interrupted = db
        .open_versioned_audio_part(blake3::hash(b"before checkpoint"))
        .unwrap();
    interrupted.as_file_mut().set_len(4096).unwrap();
    interrupted.disable_cleanup(true);
    drop(interrupted);
    let stats = db.audio_cache_stats().unwrap();
    let cached = |db: &crate::db::AppDb| {
        db.audio_cache_page(lianyin_share::structs::invoke::GetAudioCachePageInvoke { offset: 0, limit: 1 })
            .unwrap()
            .total
    };
    assert_eq!((stats.files, stats.bytes, cached(&db)), (0, 12, 0));
    let result = db.clear_audio_cache().unwrap();
    assert_eq!((result.deleted_files, result.deleted_bytes), (3, 12));
    drop(db);
    let reopened = crate::db::AppDb::new_for_test(directory.path()).unwrap();
    assert_eq!((reopened.audio_cache_stats().unwrap().bytes, cached(&reopened)), (0, 0));
}
