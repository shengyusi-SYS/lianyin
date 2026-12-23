//! T1: the real v17 SQLite format opens through AppDb with local JSON root scopes.
//! No network or media hashing is involved; raw SQL is confined to the legacy fixture.
use crate::db::{AppDb, json_store::JsonStore};
use crate::external_source::{ExternalLibraryBinding, ExternalSourceProfile, ExternalVersion};
use lianyin_share::structs::{
    external_source::{ExternalLibraryScope, ExternalSourceConnection, ExternalSourceKind},
    invoke::{CompleteSourceDescriptor, LibraryPlayScope, ParentFilter, SourceSortDescriptor},
    music::MusicId,
    music_list::{SortField, SortOrder},
    resource::{FileContentKey, ResourceInstanceId, ResourceLocator},
};
use rusqlite::params;
use rusqlite_migration::{M, Migrations};
use std::time::Instant;

#[test]
fn webdav_library_tree_v17_offline_upgrade_preserves_unknown_identity_and_saved_references() {
    let directory = tempfile::tempdir().unwrap();
    let mut conn = rusqlite::Connection::open(directory.path().join("lianyin.db")).unwrap();
    Migrations::new(vec![
        M::up(include_str!("../../../../../migrations/001_init_v2.sql")),
        M::up(include_str!(
            "../../../../../migrations/002_remote_music_localization_indexes.sql"
        )),
        M::up(include_str!("../../../../../migrations/003_music_file_name.sql")),
        M::up(include_str!("../../../../../migrations/004_catalog_resources.sql")),
        M::up(include_str!(
            "../../../../../migrations/005_remote_metadata_resolution.sql"
        )),
        M::up(include_str!("../../../../../migrations/006_search_original_text.sql")),
        M::up(include_str!("../../../../../migrations/007_metadata_maintenance.sql")),
        M::up(include_str!("../../../../../migrations/008_catalog_subscription.sql")),
        M::up(include_str!("../../../../../migrations/009_catalog_identification.sql")),
        M::up(include_str!("../../../../../migrations/010_external_sources.sql")),
        M::up(include_str!("../../../../../migrations/011_resource_continuity.sql")),
        M::up(include_str!("../../../../../migrations/012_resource_fact_lookup.sql")),
        M::up(include_str!("../../../../../migrations/013_external_scope_lookup.sql")),
        M::up(include_str!("../../../../../migrations/014_external_current_scope.sql")),
        M::up(include_str!("../../../../../migrations/015_current_source_scope.sql")),
        M::up(include_str!("../../../../../migrations/016_library_scan_policy.sql")),
        M::up(include_str!(
            "../../../../../migrations/017_resource_hash_eligibility.sql"
        )),
    ])
    .to_latest(&mut conn)
    .unwrap();
    let song = MusicId::new();
    let direct = MusicId::new();
    let unresolved = MusicId::new();
    let instance = ResourceInstanceId::new();
    let independent = ResourceInstanceId::new();
    let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    let version = serde_json::to_string(&ExternalVersion {
        byte_observed: true,
        size: Some(123),
        etag: Some("old".into()),
        last_modified: None,
    })
    .unwrap();
    conn.execute_batch(
        "INSERT INTO library(id,name) VALUES ('dav','DAV'),('other','Other DAV'),('local','Independent');
        INSERT INTO external_source_root(library_id,kind) VALUES ('dav','web_dav'),('other','web_dav');
        INSERT INTO music_list(id,kind,name) VALUES ('saved','queue','Saved');",
    )
    .unwrap();
    for (id, title) in [(&song, "Deep"), (&direct, "Direct"), (&unresolved, "Unresolved")] {
        conn.execute("INSERT INTO music(id,title) VALUES (?1,?2)", params![id, title])
            .unwrap();
    }
    for (id, native, music) in [
        (instance, "/dav/Album%20One/Disc/song.wav", &song),
        (ResourceInstanceId::new(), "/dav/direct.wav", &direct),
        (
            ResourceInstanceId::new(),
            "https://outside.invalid/file.wav",
            &unresolved,
        ),
    ] {
        conn.execute("INSERT INTO external_resource_instance(id,root_id,native_id,music_id,version,size) VALUES (?1,'dav',?2,?3,?4,123)",params![id,native,music,version]).unwrap();
        conn.execute(
            "INSERT INTO catalog_library_member(library_id,music_id) VALUES ('dav',?1)",
            [music],
        )
        .unwrap();
    }
    conn.execute(
        "UPDATE external_resource_instance SET content_digest=?2,revision=7 WHERE id=?1",
        params![instance, key.digest()],
    )
    .unwrap();
    conn.execute("INSERT INTO external_resource_instance(id,root_id,native_id,music_id,version,size) VALUES (?1,'other','/dav/Album%20One/Disc/song.wav',?2,?3,123)",params![ResourceInstanceId::new(),song,version]).unwrap();
    conn.execute(
        "INSERT INTO file_content_identity(algorithm,digest,music_id) VALUES ('blake3',?1,?2)",
        params![key.digest(), song],
    )
    .unwrap();
    let local_path = directory.path().join("independent.wav");
    std::fs::write(&local_path, b"independent fixture").unwrap();
    conn.execute("INSERT INTO music_resource_instance(id,music_id,local_path,library_id,observation_revision,observed_size,content_algorithm,content_digest,hash_state,availability,retention) VALUES (?1,?2,?3,'local',1,123,'blake3',?4,'completed','available','solidified')",params![independent,song,local_path.to_str().unwrap(),key.digest()]).unwrap();
    for (entry, order) in [
        ("00000000-0000-4000-8000-000000000001", 10),
        ("00000000-0000-4000-8000-000000000002", 20),
    ] {
        conn.execute(
            "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES (?1,'saved',?2,?3)",
            params![entry, song, order],
        )
        .unwrap();
    }
    // A bounded scale root exercises the same offline upgrade without changing
    // the small identity fixture. One transaction excludes per-row fsync costs.
    let tx = conn.transaction().unwrap();
    tx.execute_batch(
        "INSERT INTO library(id,name) VALUES ('scale','Scale DAV');
        INSERT INTO external_source_root(library_id,kind) VALUES ('scale','web_dav');",
    )
    .unwrap();
    {
        let mut music_insert = tx.prepare("INSERT INTO music(id,title) VALUES (?1,?2)").unwrap();
        let mut resource_insert = tx.prepare("INSERT INTO external_resource_instance(id,root_id,native_id,music_id,version,size) VALUES (?1,'scale',?2,?3,?4,123)").unwrap();
        for index in 0..10_000 {
            let music = MusicId::new();
            music_insert
                .execute(params![music, format!("Scale track {index:05}")])
                .unwrap();
            resource_insert
                .execute(params![
                    ResourceInstanceId::new(),
                    format!("/dav/directory-{:03}/track-{index:05}.wav", index / 100),
                    music,
                    version
                ])
                .unwrap();
        }
    }
    tx.commit().unwrap();
    drop(conn);
    let json = JsonStore::new(directory.path().join("config")).unwrap();
    json.update_external_sources(|sources| {
        sources.connections.insert(
            "source".into(),
            ExternalSourceProfile {
                name: "Synthetic".into(),
                connection: ExternalSourceConnection {
                    kind: ExternalSourceKind::WebDav,
                    server_url: "http://127.0.0.1:1/dav/".into(),
                    username: "fixture".into(),
                    password: "fixture".into(),
                    music_folder_id: None,
                },
            },
        );
        for root in ["dav", "other", "scale"] {
            sources.libraries.insert(
                root.into(),
                ExternalLibraryBinding {
                    source_id: "source".into(),
                    scope: ExternalLibraryScope::WebDav { path: "/dav/".into() },
                    auto_update: false,
                },
            );
        }
        Ok(())
    })
    .unwrap();
    let mut stable_nodes = None;
    let mut stable_scale_nodes = None;
    for pass in 0..2 {
        let started = Instant::now();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        let elapsed = started.elapsed();
        eprintln!(
            "webdav_library_tree_upgrade_scale phase={} instances=10000 directories=100 appdb_open_elapsed_ms={:.3}",
            if pass == 0 { "upgrade" } else { "reopen" },
            elapsed.as_secs_f64() * 1000.0,
        );
        let mut scale_children = db
            .get_current_list_library(None, &ParentFilter::ChildOf("scale".into()))
            .unwrap();
        scale_children.sort_by(|left, right| left.meta.name.cmp(&right.meta.name));
        assert_eq!(scale_children.len(), 100);
        assert!(
            scale_children
                .iter()
                .all(|child| child.stats.music_count == 100 && child.stats.total_size == 12_300)
        );
        let scale_nodes = scale_children
            .into_iter()
            .map(|child| (child.meta.name, child.meta.id))
            .collect::<Vec<_>>();
        if let Some(expected) = &stable_scale_nodes {
            assert_eq!(
                &scale_nodes, expected,
                "reopening must preserve all scale directory identities"
            );
        } else {
            stable_scale_nodes = Some(scale_nodes);
        }
        let album = db
            .get_current_list_library(None, &ParentFilter::ChildOf("dav".into()))
            .unwrap()
            .remove(0);
        let disc = db
            .get_current_list_library(None, &ParentFilter::ChildOf(album.meta.id.clone()))
            .unwrap()
            .remove(0);
        assert_eq!(
            (album.meta.name.as_str(), disc.meta.name.as_str()),
            ("Album One", "Disc")
        );
        let nodes = (album.meta.id.clone(), disc.meta.id.clone());
        if let Some(expected) = &stable_nodes {
            assert_eq!(&nodes, expected);
        } else {
            stable_nodes = Some(nodes);
        }
        let other_album = db
            .get_current_list_library(None, &ParentFilter::ChildOf("other".into()))
            .unwrap()
            .remove(0);
        assert_ne!(
            album.meta.id, other_album.meta.id,
            "root namespaces cannot merge identical paths"
        );
        assert!(album.private.external.is_some());
        assert!(!album.private.scan_policy.watch_supported);
        assert_eq!(album.stats.music_count, 0);
        assert_eq!((disc.stats.music_count, disc.stats.total_size), (1, 123));
        let root = db
            .get_current_list_library(Some(vec!["dav".into()]), &ParentFilter::Any)
            .unwrap()
            .remove(0);
        assert_eq!(
            (root.stats.music_count, root.stats.total_size, root.stats.children_count),
            (2, 246, 1)
        );
        assert_eq!(db.get_library_music_ids(&disc.meta.id).unwrap(), vec![song.clone()]);
        let descriptor = CompleteSourceDescriptor::Library {
            library_id: "dav".into(),
            include_children: true,
            play_scope: LibraryPlayScope::AllSubtree,
            sort: SourceSortDescriptor {
                field: SortField::Title,
                order: SortOrder::Asc,
            },
            visible_music_ids_hint: Vec::new(),
        };
        assert_eq!(
            db.resolve_complete_source_music_ids(&descriptor)
                .unwrap()
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            [song.clone(), direct.clone(), unresolved.clone()].into_iter().collect()
        );
        let resource = db.external_resource(instance).unwrap().unwrap();
        assert_eq!(
            (resource.music_id, resource.revision, resource.content_key),
            (song.clone(), 7, Some(key.clone()))
        );
        let entries = db.query_playlist_tracks("saved", 0, 10).unwrap().items;
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.entry_id.as_str(), entry.music_id.clone(), entry.sort_order))
                .collect::<Vec<_>>(),
            vec![
                ("00000000-0000-4000-8000-000000000001", song.clone(), 10),
                ("00000000-0000-4000-8000-000000000002", song.clone(), 20)
            ]
        );
        let candidates = db.resolve_music_resources(&song).unwrap();
        assert!(
            candidates
                .iter()
                .any(|candidate| matches!(&candidate.locator, ResourceLocator::LocalFile { .. })),
            "the independent copy survives reassignment"
        );
        let conn = db.sqlite.conn.lock().unwrap();
        let scale_counts = conn
            .query_row(
                "SELECT COUNT(*),COUNT(DISTINCT resource.music_id),COUNT(DISTINCT resource.library_id)
             FROM external_resource_instance resource JOIN external_library_directory directory
               ON directory.library_id=resource.library_id AND directory.root_id=resource.root_id
             WHERE resource.root_id='scale' AND directory.library_id<>'scale' AND directory.observation='unknown'",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
            )
            .unwrap();
        assert_eq!(
            scale_counts,
            (10_000, 10_000, 100),
            "every legacy instance belongs to its unknown direct directory"
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM external_library_directory WHERE root_id='scale' AND observation='unknown'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap(),
            101,
            "the root and exactly 100 children remain unknown on both opens"
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM external_library_directory WHERE root_id='dav' AND observation='unknown'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            3
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM catalog_library_member WHERE library_id='dav'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            3,
            "legacy references remain but cannot flatten the root projection"
        );
    }
}
