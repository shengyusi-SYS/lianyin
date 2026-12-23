use std::path::PathBuf;

use iroh::SecretKey;
use lianyin_share::structs::{
    music::{Music, MusicId},
    resource::ResourceContentConfirmation,
    sharing::{MusicOrigin, RemoteSource},
};
use rusqlite::{Connection, params};
use rusqlite_migration::{M, Migrations};
use tempfile::TempDir;

use super::*;

fn legacy_database() -> (TempDir, PathBuf, Connection) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.db");
    let mut conn = Connection::open(&path).unwrap();
    conn.pragma_update(None, "foreign_keys", "ON").unwrap();
    Migrations::new(vec![
        M::up(include_str!("../../../../migrations/001_init_v2.sql")),
        M::up(include_str!(
            "../../../../migrations/002_remote_music_localization_indexes.sql"
        )),
        M::up(include_str!("../../../../migrations/003_music_file_name.sql")),
    ])
    .to_latest(&mut conn)
    .unwrap();
    (dir, path, conn)
}

fn music_at(dir: &TempDir, name: &str) -> Music {
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = name.to_string();
    music.private.local_path = dir.path().join(name).to_string_lossy().into_owned();
    music
}

#[test]
fn catalog_resource_remote_legacy_restore_readmits_only_the_unconfirmed_locator() {
    for a_key_arrives_first in [true, false] {
        assert_remote_legacy_restore_readmits_only_the_unconfirmed_locator(a_key_arrives_first);
    }
}

fn assert_remote_legacy_restore_readmits_only_the_unconfirmed_locator(a_key_arrives_first: bool) {
    // T2: actual old-schema migration/confirmation -> qualified summary/wire ->
    // a second store's admission. No Handler permission or transport is replaced
    // by this evidence; those boundaries have separate request tests.
    use crate::db::RemoteMusicLocalizationInput;
    use lianyin_share::structs::{
        music_list::{ListKind, MusicList},
        request::SharedMusicSummary,
    };
    let (source_dir, path, conn) = legacy_database();
    let a = MusicId::new();
    let b = MusicId::new();
    let paths = [source_dir.path().join("a.flac"), source_dir.path().join("b.flac")];
    for (index, id) in [&a, &b].into_iter().enumerate() {
        conn.execute(
            "INSERT INTO music(id, title, local_path, canonical_id) VALUES (?1, ?2, ?3, ?4)",
            params![
                id,
                ["Adopted A", "Adopted B"][index],
                paths[index].to_str(),
                (index == 1).then(|| a.to_string())
            ],
        )
        .unwrap();
    }
    drop(conn);
    let sender = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    let observations: Vec<_> = paths
        .iter()
        .map(|path| observation_for_path(&sender.conn.lock().unwrap(), &lianyin_share::normalize_path(path)).unwrap())
        .collect();
    let key_a = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    let key_b = FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap();
    if a_key_arrives_first {
        sender.confirm_resource_content(observations[0], &key_a).unwrap();
    }
    let summary = |id: &MusicId| {
        let scope = sender
            .get_requested_and_resolved_music_scopes(std::slice::from_ref(id))
            .unwrap()
            .remove(0);
        let summary = SharedMusicSummary::from_resolved_music(
            scope.requested_music_id,
            scope.requested_music.meta.content_key,
            scope.resolved_music,
        );
        let summary: SharedMusicSummary = serde_json::from_slice(&serde_json::to_vec(&summary).unwrap()).unwrap();
        RemoteMusicLocalizationInput {
            requested_music_id: summary.requested_music_id,
            resolved_music_id: summary.resolved_music_id,
            meta: summary.meta,
        }
    };
    let receiver_dir = tempfile::tempdir().unwrap();
    let receiver_path = receiver_dir.path().join("receiver.db");
    let receiver_key = SecretKey::generate().public();
    let receiver = SqliteStore::new(&receiver_path, receiver_key).unwrap();
    let local_a = receiver
        .localize_remote_music_batch("sender", &[summary(&a)])
        .unwrap()
        .local_music_ids
        .remove(0);
    if !a_key_arrives_first {
        sender.confirm_resource_content(observations[0], &key_a).unwrap();
    }
    let borrowed = summary(&b);
    assert_eq!(borrowed.resolved_music_id, a);
    assert!(borrowed.meta.content_key.is_none());
    assert_eq!(
        receiver
            .localize_remote_music_batch("sender", &[borrowed])
            .unwrap()
            .local_music_ids,
        [local_a.clone()]
    );
    let locator_key: Option<String> = receiver
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT content_digest FROM music_source_locator WHERE endpoint_id = 'sender' AND remote_music_id = ?1",
            [&b],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(locator_key, None);
    let queue = MusicList {
        id: "legacy-receiver-queue".into(),
        kind: ListKind::Queue,
        ..Default::default()
    };
    receiver
        .create_music_list_tx(&queue, &[local_a.clone(), local_a.clone()])
        .unwrap();
    let entries = receiver.get_list_entry_ids(&queue.id).unwrap();
    receiver.conn.lock().unwrap().execute("INSERT INTO queue_playback_state(queue_id, current_entry_id, last_entry_id) VALUES (?1, ?2, ?3) \
        ON CONFLICT(queue_id) DO UPDATE SET current_entry_id = excluded.current_entry_id, last_entry_id = excluded.last_entry_id",
        params![queue.id, entries[0], entries[1]]).unwrap();
    // Reopen before restoration: the requested/resolved evidence must be durable.
    drop(receiver);
    let receiver = SqliteStore::new(&receiver_path, receiver_key).unwrap();
    sender.confirm_resource_content(observations[1], &key_b).unwrap();
    let restored = summary(&b);
    assert_eq!(restored.resolved_music_id, b);
    assert_eq!(restored.meta.content_key.as_ref(), Some(&key_b));
    let local_b = receiver
        .localize_remote_music_batch("sender", &[restored])
        .unwrap()
        .local_music_ids
        .remove(0);
    assert_ne!(local_a, local_b);
    assert_eq!(
        receiver
            .get_music_file_detail(&local_a)
            .unwrap()
            .unwrap()
            .meta
            .content_key,
        a_key_arrives_first.then(|| key_a.clone())
    );
    assert_eq!(
        receiver
            .localize_remote_music_batch("sender", &[summary(&a)])
            .unwrap()
            .local_music_ids,
        [local_a.clone()]
    );
    assert_eq!(
        receiver.get_list_music_ids(&queue.id).unwrap(),
        [local_a.clone(), local_a.clone()]
    );
    assert_eq!(receiver.get_list_entry_ids(&queue.id).unwrap(), entries);
    let state: (String, String) = receiver
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT current_entry_id, last_entry_id FROM queue_playback_state WHERE queue_id = ?1",
            [&queue.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, (entries[0].to_string(), entries[1].to_string()));
    assert_eq!(
        receiver.get_music_file_detail(&local_a).unwrap().unwrap().meta.title,
        "Adopted A"
    );
    assert_eq!(
        receiver.get_music_file_detail(&local_b).unwrap().unwrap().meta.title,
        "Adopted B"
    );
    drop(receiver);
    let reopened = SqliteStore::new(&receiver_path, receiver_key).unwrap();
    let aliases = reopened
        .get_local_ids_by_remote_ids("sender", &[a.as_str(), b.as_str()])
        .unwrap();
    assert_eq!(aliases[a.as_str()], local_a);
    assert_eq!(aliases[b.as_str()], local_b);
    assert_eq!(
        reopened
            .get_music_file_detail(&local_a)
            .unwrap()
            .unwrap()
            .meta
            .content_key,
        Some(key_a)
    );
    assert_eq!(
        reopened
            .get_music_file_detail(&local_b)
            .unwrap()
            .unwrap()
            .meta
            .content_key,
        Some(key_b)
    );
}

#[test]
fn catalog_resource_read_candidates_keep_explicit_unknown_files_without_metadata_hash_dedup() {
    // T1: locator admission is useful before byte identity is available.
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut first = music_at(&dir, "first.flac");
    first.meta.hash = "legacy-shared-fingerprint".into();
    first.private.origin = MusicOrigin::Remote {
        endpoints: vec![RemoteSource {
            endpoint_id: "synthetic-peer".into(),
            remote_id: MusicId::new(),
        }],
    };
    let mut second = music_at(&dir, "second.flac");
    second.meta.hash = first.meta.hash.clone();
    store.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    // Verify the local projection even when a later peer projection is added.
    let candidates = store
        .resolve_music_resources(&first.meta.id)
        .unwrap()
        .into_iter()
        .filter(|candidate| {
            matches!(
                &candidate.locator,
                lianyin_share::structs::resource::ResourceLocator::LocalFile { .. }
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].music_id, first.meta.id);
    assert_eq!(
        candidates[0].locator,
        lianyin_share::structs::resource::ResourceLocator::LocalFile {
            path: lianyin_share::normalize_path_string(&first.private.local_path),
        }
    );
    assert!(candidates[0].observation.is_some());
    assert!(candidates[0].content_key.is_none());
    assert!(store.resolve_music_resources(&MusicId::new()).unwrap().is_empty());
}

#[test]
fn catalog_resource_read_candidates_use_exact_copies_and_exclude_missing_or_changed_instances() {
    // T1: a catalog reference can use another proven copy without borrowing
    // unrelated bytes or treating a missing instance as readable.
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let first = music_at(&dir, "first.flac");
    let second = music_at(&dir, "second.flac");
    let different = music_at(&dir, "different.flac");
    let version = ResourceFileVersion {
        size: 4,
        modified_ns: Some(100),
    };
    let first_observation = store.observe_local_resource(&first, version).unwrap();
    let second_observation = store.observe_local_resource(&second, version).unwrap();
    let different_observation = store.observe_local_resource(&different, version).unwrap();
    let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    for observation in [first_observation, second_observation] {
        assert!(matches!(
            store.confirm_resource_content(observation, &key).unwrap(),
            ResourceContentConfirmation::Confirmed { .. }
        ));
    }
    store
        .confirm_resource_content(
            different_observation,
            &FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap(),
        )
        .unwrap();
    let candidates = store.resolve_music_resources(&second.meta.id).unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates[0].observation,
        Some(second_observation),
        "the explicitly requested instance is first"
    );
    assert_eq!(candidates[1].observation, Some(first_observation));
    assert!(
        candidates
            .iter()
            .all(|candidate| candidate.music_id == first.meta.id && candidate.content_key.as_ref() == Some(&key))
    );
    store.mark_local_resource_missing(second_observation).unwrap();
    let available = store.resolve_music_resources(&second.meta.id).unwrap();
    assert_eq!(available.len(), 1);
    assert_eq!(available[0].observation, Some(first_observation));
    assert_eq!(available[0].content_key.as_ref(), Some(&key));
    store
        .observe_local_resource(
            &first,
            ResourceFileVersion {
                modified_ns: Some(101),
                ..version
            },
        )
        .unwrap();
    assert!(
        store.resolve_music_resources(&second.meta.id).unwrap().is_empty(),
        "changed bytes are not the old catalog's copy"
    );
}

#[test]
fn catalog_resource_read_candidates_do_not_borrow_content_identity_through_legacy_redirect() {
    // T1: migrated metadata-based grouping must preserve the requested locator
    // without making another file an equal-byte candidate before confirmation.
    let (dir, path, conn) = legacy_database();
    let ids = [MusicId::new(), MusicId::new()];
    let paths = [dir.path().join("first.flac"), dir.path().join("second.flac")];
    for index in 0..2 {
        conn.execute(
            "INSERT INTO music(id, local_path, canonical_id) VALUES (?1, ?2, ?3)",
            params![
                ids[index],
                paths[index].to_str(),
                (index == 1).then(|| ids[0].to_string())
            ],
        )
        .unwrap();
    }
    drop(conn);
    let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    let observations = {
        let conn = store.conn.lock().unwrap();
        paths
            .iter()
            .map(|path| observation_for_path(&conn, &lianyin_share::normalize_path(path)).unwrap())
            .collect::<Vec<_>>()
    };
    let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    store.confirm_resource_content(observations[0], &key).unwrap();
    let candidates = store.resolve_music_resources(&ids[1]).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].observation, Some(observations[1]));
    assert!(candidates[0].content_key.is_none());
    store.confirm_resource_content(observations[1], &key).unwrap();
    let confirmed = store.resolve_music_resources(&ids[1]).unwrap();
    assert_eq!(confirmed.len(), 2);
    for observation in observations {
        assert!(
            confirmed
                .iter()
                .any(|candidate| candidate.observation == Some(observation))
        );
    }
    assert!(
        confirmed
            .iter()
            .all(|candidate| candidate.music_id == ids[0] && candidate.content_key.as_ref() == Some(&key))
    );
}

#[test]
fn catalog_resource_migration_preserves_raw_rows_members_and_assets_and_flattens_legacy_routes() {
    // T1: use the actual historical migrations; never downgrade a current schema.
    let (dir, path, conn) = legacy_database();
    let ids = [MusicId::new(), MusicId::new(), MusicId::new()];
    let remote_id = MusicId::new();
    let origins = serde_json::to_string(&vec![RemoteSource {
        endpoint_id: "synthetic-peer".into(),
        remote_id: remote_id.clone(),
    }])
    .unwrap();
    conn.execute(
        "INSERT INTO library(id, path) VALUES ('library', ?1)",
        [dir.path().to_str().unwrap()],
    )
    .unwrap();
    for (index, id) in ids.iter().enumerate() {
        conn.execute(
            "INSERT INTO music(id, hash, title, local_path, library_id, canonical_id, cover_hash, origin_endpoints) \
             VALUES (?1, 'd41d8cd98f00b204e9800998ecf8427e', ?2, ?3, 'library', ?4, 'manual-cover', ?5)",
            params![
                id,
                format!("Adopted {index}"),
                dir.path().join(format!("{index}.flac")).to_str(),
                index.checked_sub(1).map(|previous| ids[previous].to_string()),
                if index == 1 { &origins } else { "[]" }
            ],
        )
        .unwrap();
    }
    conn.execute("INSERT INTO music_list(id, kind) VALUES ('queue', 'queue')", [])
        .unwrap();
    for (entry, rank) in [
        ("019a058a-0000-7000-8000-000000000001", 0),
        ("019a058a-0000-7000-8000-000000000002", 1),
    ] {
        conn.execute(
            "INSERT INTO list_music(entry_id, list_id, music_id, sort_order) VALUES (?1, 'queue', ?2, ?3)",
            params![entry, ids[1], rank],
        )
        .unwrap();
    }
    conn.execute("INSERT INTO queue_playback_state(queue_id, current_entry_id, last_entry_id) VALUES ('queue', '019a058a-0000-7000-8000-000000000002', '019a058a-0000-7000-8000-000000000001')", []).unwrap();
    conn.execute("INSERT INTO music_lyrics(music_id, source, raw_text, parse_status) VALUES (?1, 'sidecar_lrc', 'unique lyrics', 'ok')", [&ids[1]]).unwrap();
    drop(conn);

    let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    assert_eq!(store.resolve_music_identity(&ids[2]).unwrap(), Some(ids[0].clone()));
    let instance_ids = {
        let conn = store.conn.lock().unwrap();
        let rows: Vec<(MusicId, String, String, String)> = conn
            .prepare("SELECT id, title, cover_hash, hash FROM music ORDER BY id")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(rows.len(), 3);
        for (index, id) in ids.iter().enumerate() {
            assert!(rows.contains(&(
                id.clone(),
                format!("Adopted {index}"),
                "manual-cover".into(),
                "d41d8cd98f00b204e9800998ecf8427e".into()
            )));
        }
        let keys: i64 = conn
            .query_row("SELECT COUNT(*) FROM file_content_identity", [], |row| row.get(0))
            .unwrap();
        assert_eq!(keys, 0, "legacy metadata hashes are not complete file keys");
        let aliases: MusicId = conn
            .query_row(
                "SELECT music_id FROM music_remote_alias WHERE endpoint_id = 'synthetic-peer' AND remote_music_id = ?1",
                [&remote_id],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            aliases, ids[1],
            "Local projection must not discard inherited remote aliases"
        );
        let members: Vec<(String, MusicId, i64)> = conn
            .prepare("SELECT entry_id, music_id, sort_order FROM list_music ORDER BY sort_order")
            .unwrap()
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(
            members,
            vec![
                ("019a058a-0000-7000-8000-000000000001".into(), ids[1].clone(), 0),
                ("019a058a-0000-7000-8000-000000000002".into(), ids[1].clone(), 1)
            ]
        );
        let pointers: (String, String) = conn
            .query_row(
                "SELECT current_entry_id, last_entry_id FROM queue_playback_state WHERE queue_id = 'queue'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            pointers,
            (
                "019a058a-0000-7000-8000-000000000002".into(),
                "019a058a-0000-7000-8000-000000000001".into()
            )
        );
        let lyrics: String = conn
            .query_row(
                "SELECT raw_text FROM music_lyrics WHERE music_id = ?1",
                [&ids[1]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(lyrics, "unique lyrics");
        conn.prepare("SELECT id FROM music_resource_instance ORDER BY local_path")
            .unwrap()
            .query_map([], |row| row.get::<_, ResourceInstanceId>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(instance_ids.len(), 3);
    drop(store);
    let reopened = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    let conn = reopened.conn.lock().unwrap();
    let reopened_ids = conn
        .prepare("SELECT id FROM music_resource_instance ORDER BY local_path")
        .unwrap()
        .query_map([], |row| row.get::<_, ResourceInstanceId>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(instance_ids, reopened_ids, "reopening must reuse persistent instances");
}

#[test]
fn catalog_resource_migration_invalid_legacy_routes_roll_back_without_rebuild_advice() {
    // T1: every failed migration retains its input schema, rows and user_version.
    for failure in ["cycle", "missing", "alias-conflict"] {
        let (_dir, path, conn) = legacy_database();
        let first = MusicId::new();
        let second = MusicId::new();
        let alias = serde_json::to_string(&vec![RemoteSource {
            endpoint_id: "synthetic-peer".into(),
            remote_id: MusicId::new(),
        }])
        .unwrap();
        conn.execute(
            "INSERT INTO music(id, title, canonical_id, origin_endpoints) VALUES (?1, 'preserve', ?2, ?3)",
            params![
                first,
                match failure {
                    "cycle" => Some(first.to_string()),
                    "missing" => Some(second.to_string()),
                    _ => None,
                },
                if failure == "alias-conflict" { &alias } else { "[]" }
            ],
        )
        .unwrap();
        if failure == "alias-conflict" {
            conn.execute(
                "INSERT INTO music(id, origin_endpoints) VALUES (?1, ?2)",
                params![second, alias],
            )
            .unwrap();
        }
        drop(conn);
        let error = match SqliteStore::new(&path, SecretKey::generate().public()) {
            Ok(_) => panic!("invalid {failure} unexpectedly migrated"),
            Err(error) => error,
        };
        assert!(!format!("{error:?}").contains("Delete"));
        let conn = Connection::open(&path).unwrap();
        assert_eq!(
            conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
                .unwrap(),
            3
        );
        assert_eq!(
            conn.query_row("SELECT title FROM music WHERE id = ?1", [&first], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "preserve"
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'music_resource_instance'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            0
        );
        assert_eq!(
            conn.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE name = 'idx_music_hash_canonical'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            1
        );
    }
}

#[test]
fn catalog_resource_alias_survives_plain_local_metadata_save() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut music = music_at(&dir, "retained.flac");
    let source = RemoteSource {
        endpoint_id: "synthetic-peer".into(),
        remote_id: MusicId::new(),
    };
    music.private.origin = MusicOrigin::Remote {
        endpoints: vec![source.clone()],
    };
    store.update_music(music.clone()).unwrap();
    music.private.origin = MusicOrigin::Local;
    music.meta.title = "Locally adopted".into();
    store.update_music(music.clone()).unwrap();
    store.update_music_metadata(&music).unwrap();
    let conn = store.conn.lock().unwrap();
    let alias: MusicId = conn
        .query_row(
            "SELECT music_id FROM music_remote_alias WHERE endpoint_id = ?1 AND remote_music_id = ?2",
            params![source.endpoint_id, source.remote_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(alias, music.meta.id);
}

#[test]
fn catalog_resource_alias_conflict_rolls_back_single_music_admission() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let source = RemoteSource {
        endpoint_id: "synthetic-peer".into(),
        remote_id: MusicId::new(),
    };
    let mut first = music_at(&dir, "first.flac");
    first.private.origin = MusicOrigin::Remote {
        endpoints: vec![source.clone()],
    };
    store.update_music(first).unwrap();
    let mut conflicting = music_at(&dir, "other.flac");
    conflicting.private.origin = MusicOrigin::Remote {
        endpoints: vec![source],
    };
    assert!(store.update_music(conflicting.clone()).is_err());
    let conn = store.conn.lock().unwrap();
    let rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM music WHERE id = ?1",
            [&conflicting.meta.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(rows, 0, "resource and catalog admission must commit together");
}

#[test]
fn catalog_resource_exact_confirmation_preserves_each_instance_and_old_reference() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let first = music_at(&dir, "first.flac");
    let second = music_at(&dir, "second.flac");
    let version = ResourceFileVersion {
        size: 0,
        modified_ns: Some(100),
    };
    let first_observation = store.observe_local_resource(&first, version).unwrap();
    let second_observation = store.observe_local_resource(&second, version).unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    assert_eq!(
        store.confirm_resource_content(first_observation, &key).unwrap(),
        ResourceContentConfirmation::Confirmed {
            music_id: first.meta.id.clone(),
            redirects: vec![],
        }
    );
    let merged = store.confirm_resource_content(second_observation, &key).unwrap();
    assert!(
        matches!(merged, ResourceContentConfirmation::Confirmed { ref music_id, ref redirects }
        if music_id == &first.meta.id && redirects.iter().any(|redirect| redirect.previous_id == second.meta.id && redirect.effective_id == first.meta.id))
    );
    let resolved = store
        .get_list_music(vec![
            first.meta.id.clone(),
            second.meta.id.clone(),
            second.meta.id.clone(),
        ])
        .unwrap();
    assert_eq!(
        resolved.iter().map(|music| music.meta.id.clone()).collect::<Vec<_>>(),
        vec![first.meta.id.clone(); 3]
    );
    // T1: entry DTOs must expose the retained target alongside adopted display
    // metadata. Queue working order and ordinary Collection use the same contract.
    {
        use lianyin_share::structs::music_list::{ListKind, MusicList};
        let original_ids = vec![second.meta.id.clone(), first.meta.id.clone(), second.meta.id.clone()];
        for (id, kind) in [
            ("confirmed-collection", ListKind::Collection),
            ("confirmed-queue", ListKind::Queue),
        ] {
            let is_queue = kind == ListKind::Queue;
            let list = MusicList {
                id: id.into(),
                kind,
                is_visible: true,
                ..Default::default()
            };
            store.create_music_list_tx(&list, &original_ids).unwrap();
            let original_entries = store.get_list_entry_ids(id).unwrap();
            let rows = if is_queue {
                store.ensure_queue_working_order_initialized(id).unwrap();
                store.query_queue_working_order_tracks(id, 0, 20).unwrap().0
            } else {
                store.query_playlist_tracks(id, 0, 20).unwrap().items
            };
            let wire = serde_json::to_value(&rows).unwrap();
            assert_eq!(
                wire.as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["music_id"].clone())
                    .collect::<Vec<_>>(),
                original_ids
                    .iter()
                    .map(|id| serde_json::to_value(id).unwrap())
                    .collect::<Vec<_>>(),
                "{id}: copying an entry must retain its original target"
            );
            assert_eq!(
                rows.iter().map(|row| row.entry_id.clone()).collect::<Vec<_>>(),
                original_entries
            );
            assert!(
                rows.iter()
                    .all(|row| row.music.id == first.meta.id && row.music.title == first.meta.title)
            );
            assert_eq!(store.get_list_music_ids(id).unwrap(), original_ids);
        }
    }
    let conn = store.conn.lock().unwrap();
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM music_resource_instance WHERE content_digest = ?1",
            [key.digest()],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        2
    );
    assert_eq!(
        conn.query_row("SELECT title FROM music WHERE id = ?1", [&second.meta.id], |row| row
            .get::<_, String>(
            0
        ))
        .unwrap(),
        second.meta.title,
        "the raw adopted row is preserved"
    );
}

#[test]
fn catalog_resource_likes_follow_confirmed_identity_without_rewriting_retained_members() {
    use lianyin_share::structs::{
        invoke::{GetMusicLikeStateReturn, SetMusicLikedReturn},
        music_list::{ListKind, MusicList},
    };

    // T1: an actual content confirmation changes logical likes, not membership identity.
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let first = music_at(&dir, "first.flac");
    let second = music_at(&dir, "second.flac");
    let version = ResourceFileVersion {
        size: 0,
        modified_ns: Some(100),
    };
    let first_observation = store.observe_local_resource(&first, version).unwrap();
    let second_observation = store.observe_local_resource(&second, version).unwrap();
    let list = MusicList {
        id: "confirmed-likes".into(),
        kind: ListKind::Collection,
        is_visible: true,
        ..Default::default()
    };
    store
        .create_music_list_tx(&list, std::slice::from_ref(&second.meta.id))
        .unwrap();
    let original_entries = store.get_list_entry_ids(&list.id).unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    store.confirm_resource_content(first_observation, &key).unwrap();
    store.confirm_resource_content(second_observation, &key).unwrap();

    for requested in [&first.meta.id, &second.meta.id] {
        assert!(matches!(store.get_music_like_state(&list.id, requested).unwrap(),
            GetMusicLikeStateReturn::Available(state) if state.is_liked && state.resolved_music_id == first.meta.id));
    }
    let liked = store.set_music_liked(&list.id, &second.meta.id, true).unwrap();
    assert!(matches!(
        liked.outcome,
        SetMusicLikedReturn::Applied { changed: false, .. }
    ));
    assert_eq!(store.get_list_entry_ids(&list.id).unwrap(), original_entries);
    assert_eq!(
        store.get_list_music_ids(&list.id).unwrap(),
        vec![second.meta.id.clone()]
    );
    let unliked = store.set_music_liked(&list.id, &first.meta.id, false).unwrap();
    assert!(matches!(unliked.outcome, SetMusicLikedReturn::Applied { changed: true, state } if !state.is_liked));
    assert!(store.get_list_music_ids(&list.id).unwrap().is_empty());
}

#[test]
fn catalog_resource_merge_write_failure_rolls_back_identity_and_can_retry_after_reopen() {
    use lianyin_share::structs::music_list::{ListKind, MusicList};

    // T1: fail the actual merge after its resource key and redirect writes.
    // The key is a DB input; BLAKE3 I/O is covered by media/worker tests.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("catalog.db");
    let endpoint = SecretKey::generate().public();
    let store = SqliteStore::new(&path, endpoint).unwrap();
    let first = music_at(&dir, "first.flac");
    let mut second = music_at(&dir, "second.flac");
    second.meta.cover_hash = "adopted-cover".into();
    let version = ResourceFileVersion {
        size: 0,
        modified_ns: Some(100),
    };
    let first_observation = store.observe_local_resource(&first, version).unwrap();
    let second_observation = store.observe_local_resource(&second, version).unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    store.confirm_resource_content(first_observation, &key).unwrap();
    let queue = MusicList {
        id: "merge-failure-queue".into(),
        kind: ListKind::Queue,
        is_visible: true,
        ..Default::default()
    };
    let original_ids = vec![second.meta.id.clone(), first.meta.id.clone(), second.meta.id.clone()];
    store.create_music_list_tx(&queue, &original_ids).unwrap();
    let original_entries = store.get_list_entry_ids(&queue.id).unwrap();
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO music_lyrics(music_id, raw_text) VALUES (?1, 'retained lyrics')",
            [&second.meta.id],
        )
        .unwrap();
    store.set_lyrics_insert_failure_for_test(true).unwrap();
    let error = store.confirm_resource_content(second_observation, &key).unwrap_err();
    assert!(
        format!("{error:#}").contains("test lyrics write failed"),
        "must reach the merge's lyrics write: {error:#}"
    );
    drop(store);

    // TEMP fault trigger is gone; observe only the persisted transaction result.
    let store = SqliteStore::new(&path, endpoint).unwrap();
    assert_eq!(
        store.resolve_music_identity(&second.meta.id).unwrap(),
        Some(second.meta.id.clone())
    );
    {
        let conn = store.conn.lock().unwrap();
        let resource: (Option<String>, Option<String>, String) = conn
            .query_row(
                "SELECT content_algorithm, content_digest, hash_state FROM music_resource_instance WHERE id = ?1",
                [second_observation.instance_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert_eq!(resource, (None, None, "pending".into()));
        let redirects: i64 = conn
            .query_row("SELECT COUNT(*) FROM music_identity_redirect", [], |row| row.get(0))
            .unwrap();
        assert_eq!(redirects, 0);
        let identities: i64 = conn
            .query_row("SELECT COUNT(*) FROM file_content_identity", [], |row| row.get(0))
            .unwrap();
        assert_eq!(identities, 1, "the first confirmed key remains available");
    }
    assert!(store.get_music_lyrics_row(&first.meta.id).unwrap().is_none());
    assert_eq!(
        store.get_music_lyrics_row(&second.meta.id).unwrap().unwrap().raw_text,
        "retained lyrics"
    );
    assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), original_ids);
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), original_entries);

    assert!(matches!(
        store.confirm_resource_content(second_observation, &key).unwrap(),
        ResourceContentConfirmation::Confirmed { music_id, redirects }
            if music_id == first.meta.id
                && redirects.len() == 1
                && redirects[0].previous_id == second.meta.id
                && redirects[0].effective_id == first.meta.id
    ));
    assert_eq!(
        store.resolve_music_identity(&second.meta.id).unwrap(),
        Some(first.meta.id.clone())
    );
    assert_eq!(
        store.get_music_lyrics_row(&first.meta.id).unwrap().unwrap().raw_text,
        "retained lyrics"
    );
    assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), original_ids);
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), original_entries);
    let conn = store.conn.lock().unwrap();
    let adopted: (String, String) = conn
        .query_row(
            "SELECT title, cover_hash FROM music WHERE id = ?1",
            [&second.meta.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(adopted, (second.meta.title, second.meta.cover_hash));
}

#[test]
fn catalog_resource_confirmation_rejects_old_observation_without_installing_a_key() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let music = music_at(&dir, "changing.flac");
    let old = store
        .observe_local_resource(
            &music,
            ResourceFileVersion {
                size: 0,
                modified_ns: Some(100),
            },
        )
        .unwrap();
    let current = store
        .observe_local_resource(
            &music,
            ResourceFileVersion {
                size: 0,
                modified_ns: Some(101),
            },
        )
        .unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    assert_eq!(
        store.confirm_resource_content(old, &key).unwrap(),
        ResourceContentConfirmation::StaleObservation
    );
    {
        let conn = store.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM file_content_identity", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
    assert!(matches!(
        store.confirm_resource_content(current, &key).unwrap(),
        ResourceContentConfirmation::Confirmed { .. }
    ));
}

#[test]
fn catalog_resource_legacy_false_group_recovers_original_ids_in_either_hash_order() {
    for child_first in [false, true] {
        let (dir, path, conn) = legacy_database();
        let ids = [MusicId::new(), MusicId::new()];
        let files = [dir.path().join("first.bin"), dir.path().join("second.bin")];
        std::fs::write(&files[0], [0]).unwrap();
        std::fs::write(&files[1], []).unwrap();
        conn.execute("INSERT INTO library(id) VALUES ('library')", []).unwrap();
        for index in 0..2 {
            conn.execute("INSERT INTO music(id, hash, title, local_path, library_id, size, canonical_id) VALUES (?1, 'legacy-metadata', ?2, ?3, 'library', ?4, ?5)",
                params![ids[index], format!("Adopted {index}"), files[index].to_str(), if index == 0 {1} else {0}, if index == 1 {Some(ids[0].to_string())} else {None}]).unwrap();
        }
        drop(conn);
        let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
        let mut observations = Vec::new();
        for index in 0..2 {
            let music = store.get_music_file_detail(&ids[index]).unwrap().unwrap();
            let version =
                lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&files[index]).unwrap())
                    .unwrap();
            observations.push(store.observe_local_resource(&music, version).unwrap());
        }
        let keys = [
            FileContentKey::from_blake3_hex("2d3adedff11b61f14c886e35afa036736dcd87a74d27b5c1510225d0f592e213")
                .unwrap(),
            FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262")
                .unwrap(),
        ];
        for index in if child_first { [1, 0] } else { [0, 1] } {
            assert!(matches!(
                store
                    .confirm_resource_content(observations[index], &keys[index])
                    .unwrap(),
                ResourceContentConfirmation::Confirmed { .. }
            ));
        }
        assert_eq!(
            store
                .get_list_music(ids.to_vec())
                .unwrap()
                .into_iter()
                .map(|music| music.meta.id)
                .collect::<Vec<_>>(),
            ids
        );
        let conn = store.conn.lock().unwrap();
        assert_eq!(
            conn.query_row(
                "SELECT music_count FROM catalog_library_summary WHERE id = 'library'",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        for index in 0..2 {
            assert_eq!(
                content_key_in_conn(&conn, &ids[index]).unwrap(),
                Some(keys[index].clone())
            );
        }
    }
}

#[test]
fn catalog_resource_verified_legacy_child_is_independent_of_missing_representative() {
    let (dir, path, conn) = legacy_database();
    let representative = MusicId::new();
    let child = MusicId::new();
    let missing = dir.path().join("missing.flac");
    let present = dir.path().join("present.flac");
    std::fs::write(&present, []).unwrap();
    conn.execute("INSERT INTO library(id) VALUES ('library')", []).unwrap();
    for (id, locator, canonical) in [
        (&representative, &missing, None),
        (&child, &present, Some(representative.to_string())),
    ] {
        conn.execute(
            "INSERT INTO music(id, hash, title, local_path, library_id, canonical_id) VALUES (?1, 'legacy-metadata', 'Adopted', ?2, 'library', ?3)",
            params![id, locator.to_str(), canonical],
        ).unwrap();
    }
    drop(conn);
    let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    let music = store.get_music_file_detail(&child).unwrap().unwrap();
    let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&present).unwrap()).unwrap();
    let observation = store.observe_local_resource(&music, version).unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    let ResourceContentConfirmation::Confirmed { music_id, .. } =
        store.confirm_resource_content(observation, &key).unwrap()
    else {
        panic!("present file was not confirmed");
    };
    assert_eq!(music_id, child, "verified file uses its uniquely preserved original ID");
    assert_eq!(store.resolve_music_identity(&child).unwrap(), Some(child.clone()));
    assert_eq!(
        store.resolve_music_identity(&representative).unwrap(),
        Some(representative)
    );
    let conn = store.conn.lock().unwrap();
    assert_eq!(super::content_key_in_conn(&conn, &child).unwrap(), Some(key));
}

#[test]
fn resource_key_discovery_uses_byte_identity_not_legacy_display_redirect() {
    // T1: real read SQL with deliberately different display and byte identities.
    // All references have no locator, so legal content redirects must still work.
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("key-discovery.db"), SecretKey::generate().public()).unwrap();
    let target = MusicId::new();
    let unknown = MusicId::new();
    let content = MusicId::new();
    let own = MusicId::new();
    let target_key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    let own_key = FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        for id in [&target, &unknown, &content, &own] {
            conn.execute("INSERT INTO music(id) VALUES (?1)", [id]).unwrap();
        }
        for (id, key) in [(&target, &target_key), (&own, &own_key)] {
            conn.execute(
                "INSERT INTO file_content_identity(algorithm, digest, music_id) VALUES ('blake3', ?1, ?2)",
                params![key.digest(), id],
            )
            .unwrap();
        }
        for (id, basis) in [(&unknown, "legacy"), (&content, "content"), (&own, "legacy")] {
            conn.execute(
                "INSERT INTO music_identity_redirect(previous_id, effective_id, basis) VALUES (?1, ?2, ?3)",
                params![id, &target, basis],
            )
            .unwrap();
        }
    }
    assert_eq!(
        store.get_list_music(vec![unknown.clone()]).unwrap()[0].meta.content_key,
        Some(target_key.clone()),
        "the display projection deliberately exposes the representative's key"
    );
    assert_eq!(store.music_resource_content_key(&unknown).unwrap(), None);
    assert_eq!(store.music_resource_content_key(&own).unwrap(), Some(own_key));
    assert_eq!(
        store.music_resource_content_key(&content).unwrap(),
        Some(target_key.clone())
    );
    assert_eq!(store.music_resource_content_key(&target).unwrap(), Some(target_key));
    assert!(store.resolve_music_resources(&content).unwrap().is_empty());
}
