use tempfile::TempDir;

use iroh::SecretKey;
use lianyin_share::structs::{
    library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    lyrics::{LyricsFormat, LyricsParseStatus, LyricsSource, LyricsStatus, MusicLyrics},
    music::{Music, MusicId, MusicMeta, MusicPrivate},
    music_list::{ListKind, MusicList, SourceType},
    resource::{FileContentKey, ResourceContentConfirmation, ResourceFileVersion},
    sharing::{ContentSource, MusicOrigin, RemoteSource, SharedContentMode},
};
use rusqlite::params;

use super::*;
use crate::db::{AcquiredMusicResourceInput, RemoteMusicLocalizationInput};

fn temp_store() -> (TempDir, SqliteStore) {
    let temp_dir = tempfile::tempdir().unwrap();
    let db_path = temp_dir.path().join("lianyin.db");
    let auth_public_key = SecretKey::generate().public();
    let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
    (temp_dir, store)
}

fn meta_with_complete_key(mut meta: MusicMeta, key: &FileContentKey) -> MusicMeta {
    let mut wire = serde_json::to_value(&meta).unwrap();
    wire["content_key"] = serde_json::to_value(key).unwrap();
    meta = serde_json::from_value(wire).unwrap();
    meta
}

#[test]
fn catalog_resource_summary_projects_requested_byte_evidence_and_current_route() {
    // T1: public scope resolution must use the current redirect owner, while
    // a legacy metadata grouping cannot lend its target's file identity.
    let (_directory, store) = temp_store();
    create_library(&store, "summary-key-scope");
    let target = test_music("summary-a", "A", "summary-key-scope");
    let legacy = test_music("summary-b", "B", "summary-key-scope");
    let copy = test_music("summary-c", "C", "summary-key-scope");
    let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    for music in [&target, &copy] {
        let observed = store
            .observe_local_resource(
                music,
                ResourceFileVersion {
                    size: 0,
                    modified_ns: Some(10),
                },
            )
            .unwrap();
        store.confirm_resource_content(observed, &key).unwrap();
    }
    store.batch_insert_music(vec![legacy.clone()]).unwrap();
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO music_identity_redirect(previous_id, effective_id, basis) VALUES (?1, ?2, 'legacy')",
            params![legacy.meta.id, target.meta.id],
        )
        .unwrap();
    let scopes = store
        .get_requested_and_resolved_music_scopes(&[
            legacy.meta.id.clone(),
            copy.meta.id.clone(),
            target.meta.id.clone(),
            legacy.meta.id.clone(),
        ])
        .unwrap();
    assert_eq!(scopes.len(), 4);
    assert!(
        scopes
            .iter()
            .all(|scope| scope.resolved_music.meta.id == target.meta.id)
    );
    let keys: Vec<_> = scopes
        .iter()
        .map(|scope| serde_json::to_value(&scope.requested_music.meta).unwrap()["content_key"].clone())
        .collect();
    assert_eq!(
        keys,
        [
            serde_json::Value::Null,
            serde_json::to_value(&key).unwrap(),
            serde_json::to_value(&key).unwrap(),
            serde_json::Value::Null
        ]
    );
    assert_eq!(
        serde_json::to_value(store.get_list_music(vec![legacy.meta.id]).unwrap()[0].meta.clone()).unwrap()["content_key"],
        serde_json::to_value(key).unwrap()
    );
}

#[test]
fn catalog_resource_remote_key_confirmation_preserves_adoption_and_final_order_after_reopen() {
    // T1: normal wire metadata enters the real transaction; exact remote keys
    // merge references without a local resource or a metadata overwrite.
    let (directory, store) = temp_store();
    let remote_a = MusicId::new();
    let remote_b = MusicId::new();
    let a = localization_input(remote_a.clone(), remote_meta(remote_a.clone(), "", "Adopted A"));
    let b = localization_input(remote_b.clone(), remote_meta(remote_b.clone(), "", "Adopted B"));
    let seeded = store
        .localize_remote_music_batch("key-peer", &[a.clone(), b.clone()])
        .unwrap();
    let local_a = seeded.local_music_ids[0].clone();
    let local_b = seeded.local_music_ids[1].clone();
    let queue = MusicList {
        id: "remote-key-queue".into(),
        kind: ListKind::Queue,
        ..Default::default()
    };
    store
        .create_music_list_tx(&queue, &[local_a.clone(), local_b.clone(), local_a.clone()])
        .unwrap();
    let entry_ids = store.get_list_entry_ids(&queue.id).unwrap();
    let key = FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap();
    let mut confirmed_a = a;
    confirmed_a.meta.title = "Incoming must not overwrite A".into();
    confirmed_a.meta = meta_with_complete_key(confirmed_a.meta, &key);
    let confirmed = store
        .localize_remote_music_batch("key-peer", &[confirmed_a.clone()])
        .unwrap();
    assert_eq!(confirmed.local_music_ids, [local_a.clone()]);
    let mut confirmed_b = b;
    confirmed_b.meta.title = "Incoming must not overwrite B".into();
    confirmed_b.meta = meta_with_complete_key(confirmed_b.meta, &key);
    let merged = store
        .localize_remote_music_batch("key-peer", &[confirmed_b.clone(), confirmed_a, confirmed_b])
        .unwrap();
    assert_eq!(
        merged.local_music_ids,
        [local_a.clone(), local_a.clone(), local_a.clone()]
    );
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), entry_ids);
    assert_eq!(
        store.get_list_music_ids(&queue.id).unwrap(),
        [local_a.clone(), local_b, local_a.clone()]
    );
    assert_eq!(
        store.get_list_music(vec![local_a.clone()]).unwrap()[0].meta.title,
        "Adopted A"
    );
    let local_count: i64 = store
        .conn
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM music_resource_instance", [], |row| row.get(0))
        .unwrap();
    assert_eq!(local_count, 0);
    drop(store);
    let reopened = SqliteStore::new(&directory.path().join("lianyin.db"), SecretKey::generate().public()).unwrap();
    let aliases = reopened
        .get_local_ids_by_remote_ids("key-peer", &[remote_a.as_str(), remote_b.as_str()])
        .unwrap();
    assert_eq!(aliases[remote_a.as_str()], local_a);
    assert_eq!(aliases[remote_b.as_str()], local_a);
    assert_eq!(
        serde_json::to_value(&reopened.get_list_music(vec![local_a]).unwrap()[0].meta).unwrap()["content_key"],
        serde_json::to_value(key).unwrap()
    );
}

#[test]
fn catalog_resource_remote_batch_restoration_uses_identity_after_same_batch_merge() {
    // T1: the transaction may merge the borrowed catalog before restoring B.
    let (_directory, store) = temp_store();
    let a = MusicId::new();
    let b = MusicId::new();
    let c = MusicId::new();
    let key_a = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    let key_b = FileContentKey::from_blake3_hex(&"b".repeat(64)).unwrap();
    let existing = localization_input(
        c.clone(),
        meta_with_complete_key(remote_meta(c.clone(), "", "Existing C"), &key_a),
    );
    let local_c = store
        .localize_remote_music_batch("batch-peer", &[existing])
        .unwrap()
        .local_music_ids
        .remove(0);
    let unknown_a = localization_input(a.clone(), remote_meta(a.clone(), "", "Adopted A"));
    let borrowed_b = RemoteMusicLocalizationInput {
        requested_music_id: b.clone(),
        resolved_music_id: a.clone(),
        meta: unknown_a.meta.clone(),
    };
    let local_a = store
        .localize_remote_music_batch("batch-peer", &[unknown_a.clone(), borrowed_b])
        .unwrap()
        .local_music_ids
        .remove(0);
    let queue = MusicList {
        id: "batch-restoration-queue".into(),
        kind: ListKind::Queue,
        ..Default::default()
    };
    store
        .create_music_list_tx(&queue, &[local_a.clone(), local_a.clone()])
        .unwrap();
    let entries = store.get_list_entry_ids(&queue.id).unwrap();
    let mut confirmed_a = unknown_a;
    confirmed_a.meta = meta_with_complete_key(confirmed_a.meta, &key_a);
    let restored_b = localization_input(
        b.clone(),
        meta_with_complete_key(remote_meta(b.clone(), "", "Restored B"), &key_b),
    );
    let result = store
        .localize_remote_music_batch("batch-peer", &[confirmed_a, restored_b])
        .unwrap();
    assert_eq!(result.local_music_ids[0], local_c);
    let local_b = &result.local_music_ids[1];
    assert_ne!(local_b, &local_c);
    assert_eq!(store.resolve_music_identity(&local_a).unwrap(), Some(local_c.clone()));
    assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), [local_a.clone(), local_a]);
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), entries);
    let aliases = store
        .get_local_ids_by_remote_ids("batch-peer", &[a.as_str(), b.as_str(), c.as_str()])
        .unwrap();
    assert_eq!(aliases[a.as_str()], local_c);
    assert_eq!(&aliases[b.as_str()], local_b);
    assert_eq!(aliases[c.as_str()], local_c);
    let music = store.get_music_file_detail(&local_c).unwrap().unwrap();
    let MusicOrigin::Remote { endpoints } = music.private.origin else {
        panic!("remote declarations must remain remote");
    };
    let sources: std::collections::BTreeSet<_> = endpoints.into_iter().map(|source| source.remote_id).collect();
    assert_eq!(sources, [a, c].into_iter().collect());
    let restored = store.get_music_file_detail(local_b).unwrap().unwrap();
    assert_eq!(restored.meta.content_key.as_ref(), Some(&key_b));
    assert_eq!(
        restored.private.origin,
        MusicOrigin::Remote {
            endpoints: vec![RemoteSource {
                endpoint_id: "batch-peer".into(),
                remote_id: b,
            }],
        }
    );
}

fn create_library(store: &SqliteStore, id: &str) {
    store
        .create_library(&Library {
            meta: LibraryMeta {
                id: id.to_string(),
                path: format!("/tmp/{id}"),
                name: id.to_string(),
                cover_hash: String::new(),
            },
            stats: LibraryStats::default(),
            private: LibraryPrivate {
                enabled: true,
                is_scanning: false,
                scrape_ready: true,
                shared: false,
                ..Default::default()
            },
            parent_id: None,
        })
        .unwrap();
}

fn test_music(seed: &str, title: &str, library_id: &str) -> Music {
    Music {
        meta: MusicMeta {
            id: MusicId::new(),
            hash: format!("hash-{seed}"),
            title: title.to_string(),
            artist: "artist".to_string(),
            album: "album".to_string(),
            album_artist: "artist".to_string(),
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        detail: Default::default(),
        private: MusicPrivate {
            local_path: format!("/tmp/{seed}.mp3"),
            library_id: Some(library_id.to_string()),
            ..Default::default()
        },
    }
}

fn test_music_with_id(seed: &str, title: &str, library_id: &str, music_id: MusicId) -> Music {
    let mut music = test_music(seed, title, library_id);
    music.meta.id = music_id;
    music
}

fn collect_library_pages(
    store: &SqliteStore,
    library_id: &str,
    sort_by: &SortField,
    sort_order: &SortOrder,
    limit: u32,
) -> Vec<MusicId> {
    let mut cursor = None;
    let mut ids = Vec::new();
    loop {
        let page = store
            .query_library_musics(
                library_id,
                cursor.as_ref(),
                limit,
                sort_by,
                sort_order,
                false,
                cursor.is_none(),
            )
            .unwrap();
        ids.extend(page.items.into_iter().map(|music| music.id));
        if !page.has_more {
            break;
        }
        cursor = page.next_cursor;
    }
    ids
}

fn test_remote_origin() -> MusicOrigin {
    MusicOrigin::Remote {
        endpoints: vec![RemoteSource {
            endpoint_id: SecretKey::generate().public().to_string(),
            remote_id: MusicId::new(),
        }],
    }
}

fn test_music_with_origin(seed: &str, title: &str, library_id: &str, music_id: MusicId, origin: MusicOrigin) -> Music {
    let mut music = test_music_with_id(seed, title, library_id, music_id);
    music.meta.origin_type = match &origin {
        MusicOrigin::Local => "Local",
        MusicOrigin::Remote { .. } => "Remote",
    }
    .to_string();
    music.private.origin = origin;
    music
}

fn test_remote_origin_for(endpoint_id: &str, remote_id: MusicId) -> MusicOrigin {
    MusicOrigin::Remote {
        endpoints: vec![RemoteSource {
            endpoint_id: endpoint_id.to_string(),
            remote_id,
        }],
    }
}

fn corrupt_origin_endpoints(store: &SqliteStore, music_id: &MusicId, json: &str) {
    let conn = store.conn.lock().unwrap();
    conn.execute(
        "UPDATE music SET origin_endpoints = ?1 WHERE id = ?2",
        params![json, music_id],
    )
    .unwrap();
}

fn remote_meta(id: MusicId, hash: &str, title: &str) -> MusicMeta {
    MusicMeta {
        id,
        hash: hash.to_string(),
        title: title.to_string(),
        artist: "remote-artist".to_string(),
        artists: vec!["remote-artist".to_string()],
        album: "remote-album".to_string(),
        album_artist: "remote-artist".to_string(),
        cover_hash: "remote-cover".to_string(),
        origin_type: "Remote".to_string(),
        ..Default::default()
    }
}

fn localization_input(requested: MusicId, meta: MusicMeta) -> RemoteMusicLocalizationInput {
    RemoteMusicLocalizationInput {
        requested_music_id: requested,
        resolved_music_id: meta.id.clone(),
        meta,
    }
}

fn lyrics_row(music_id: MusicId) -> MusicLyricsRow {
    MusicLyricsRow {
        music_id,
        format: LyricsFormat::Lrc,
        source: LyricsSource::SidecarLrc,
        raw_text: "[00:01.000]line one\n[00:02.000]line two".to_string(),
        raw_size: 40,
        content_hash: "lyrics-hash".to_string(),
        parse_status: LyricsParseStatus::Ok,
        last_error: String::new(),
        sidecar_path: "/tmp/song.lrc".to_string(),
        sidecar_mtime_ms: 123,
        sidecar_size: 456,
        updated_at_ms: 789,
    }
}

fn insert_requested_resolved_scope_fixture(store: &SqliteStore) -> (MusicId, MusicId, MusicId, MusicId, MusicId) {
    create_library(store, "lib-shared");
    create_library(store, "lib-private");

    let valid_id = MusicId::new();
    let private_requested_id = MusicId::new();
    let private_canonical_id = MusicId::new();
    let shared_requested_private_canonical_id = MusicId::new();
    let remote_canonical_id = MusicId::new();

    let valid = test_music_with_id("scope-valid", "Valid", "lib-shared", valid_id.clone());
    let private_requested = test_music_with_id(
        "scope-private-requested",
        "Private Requested",
        "lib-private",
        private_requested_id.clone(),
    );
    let private_canonical = test_music_with_id(
        "scope-private-canonical",
        "Private Canonical",
        "lib-private",
        private_canonical_id.clone(),
    );
    let mut shared_requested_private_canonical = test_music_with_id(
        "scope-shared-requested-private-canonical",
        "Shared Requested Private Canonical",
        "lib-shared",
        shared_requested_private_canonical_id.clone(),
    );
    shared_requested_private_canonical.private.canonical_id = Some(private_canonical_id.to_string());
    let remote_canonical = test_music_with_origin(
        "scope-remote-canonical",
        "Remote Canonical",
        "lib-shared",
        remote_canonical_id.clone(),
        test_remote_origin(),
    );

    store
        .batch_insert_music(vec![
            valid,
            private_requested,
            private_canonical,
            shared_requested_private_canonical,
            remote_canonical,
        ])
        .unwrap();

    store.install_legacy_music_routes_for_test().unwrap();
    (
        valid_id,
        private_requested_id,
        private_canonical_id,
        shared_requested_private_canonical_id,
        remote_canonical_id,
    )
}

fn exact_scope_musiclist(id: &str, kind: ListKind, shared: bool, is_visible: bool) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind,
        name: id.to_string(),
        source_type: SourceType::Explicit,
        shared,
        is_visible,
        ..Default::default()
    }
}

fn insert_exact_scope_musiclist(store: &SqliteStore, musiclist: MusicList, music_ids: &[MusicId]) {
    store.create_music_list(&musiclist).unwrap();
    store.list_music_append(&musiclist.id, music_ids).unwrap();
}

struct ExactScopeTestDb {
    store: SqliteStore,
    _temp_dir: tempfile::TempDir,
}

fn exact_scope_temp_store() -> ExactScopeTestDb {
    let temp_dir = tempfile::tempdir().unwrap();
    let db_path = temp_dir.path().join("lianyin.db");
    let auth_public_key = SecretKey::generate().public();
    let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
    ExactScopeTestDb {
        store,
        _temp_dir: temp_dir,
    }
}

#[test]
fn get_requested_and_resolved_music_scopes_preserves_requested_resolved_mapping() {
    let (dir, store) = temp_store();
    let (valid_id, private_requested_id, private_canonical_id, shared_requested_private_canonical_id, _) =
        insert_requested_resolved_scope_fixture(&store);
    let missing_id = MusicId::new();

    let scopes = store
        .get_requested_and_resolved_music_scopes(&[
            valid_id.clone(),
            valid_id.clone(),
            private_requested_id.clone(),
            shared_requested_private_canonical_id.clone(),
            missing_id,
            valid_id.clone(),
        ])
        .unwrap();

    let requested_ids: Vec<_> = scopes.iter().map(|scope| scope.requested_music_id.clone()).collect();
    assert_eq!(
        requested_ids,
        vec![
            valid_id.clone(),
            valid_id.clone(),
            private_requested_id.clone(),
            shared_requested_private_canonical_id.clone(),
            valid_id.clone(),
        ]
    );
    assert_eq!(scopes[0].resolved_music.meta.id, valid_id);
    assert_eq!(scopes[2].requested_music.meta.id, private_requested_id);
    assert_eq!(scopes[3].requested_music.meta.id, shared_requested_private_canonical_id);
    assert_eq!(scopes[3].resolved_music.meta.id, private_canonical_id);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn get_requested_and_resolved_music_scopes_omits_missing_ids() {
    let (dir, store) = temp_store();
    let (valid_id, _, _, _, _) = insert_requested_resolved_scope_fixture(&store);
    let missing_id = MusicId::new();

    let scopes = store
        .get_requested_and_resolved_music_scopes(&[missing_id, valid_id.clone()])
        .unwrap();

    assert_eq!(scopes.len(), 1);
    assert_eq!(scopes[0].requested_music_id, valid_id);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn get_requested_and_resolved_music_scopes_preserves_duplicate_requested_ids() {
    let (dir, store) = temp_store();
    let (valid_id, _, _, _, remote_canonical_id) = insert_requested_resolved_scope_fixture(&store);
    let mut requested_remote = test_music_with_id(
        "scope-requested-remote-canonical",
        "Requested Remote Canonical",
        "lib-shared",
        MusicId::new(),
    );
    let requested_remote_id = requested_remote.meta.id.clone();
    requested_remote.private.canonical_id = Some(remote_canonical_id.clone().to_string());
    store.batch_insert_music(vec![requested_remote]).unwrap();
    store.install_legacy_music_routes_for_test().unwrap();

    let scopes = store
        .get_requested_and_resolved_music_scopes(&[
            valid_id.clone(),
            requested_remote_id.clone(),
            valid_id.clone(),
            valid_id.clone(),
        ])
        .unwrap();

    assert_eq!(scopes.len(), 4);
    assert_eq!(scopes[0].requested_music_id, valid_id);
    assert_eq!(scopes[1].requested_music_id, requested_remote_id);
    assert_eq!(scopes[1].resolved_music.meta.id, remote_canonical_id);
    assert_eq!(scopes[2].requested_music_id, valid_id);
    assert_eq!(scopes[3].requested_music_id, valid_id);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn public_exact_music_scopes_preserve_requested_order_duplicates_and_mapping() {
    let db = exact_scope_temp_store();
    let store = &db.store;
    create_library(&store, "lib-public-exact-order");

    let direct_id = MusicId::new();
    let alias_id = MusicId::new();
    let resolved_id = MusicId::new();
    let missing_id = MusicId::new();
    let direct = test_music_with_id(
        "public-exact-direct",
        "Direct",
        "lib-public-exact-order",
        direct_id.clone(),
    );
    let resolved = test_music_with_id(
        "public-exact-resolved",
        "Resolved",
        "lib-public-exact-order",
        resolved_id.clone(),
    );
    let mut alias = test_music_with_id(
        "public-exact-alias",
        "Alias",
        "lib-public-exact-order",
        alias_id.clone(),
    );
    alias.private.canonical_id = Some(resolved_id.to_string());
    store.batch_insert_music(vec![direct, alias, resolved]).unwrap();
    store.install_legacy_music_routes_for_test().unwrap();
    insert_exact_scope_musiclist(
        &store,
        exact_scope_musiclist("public-exact-order", ListKind::Collection, true, true),
        &[direct_id.clone(), alias_id.clone()],
    );

    let scopes = store
        .get_public_exact_music_scopes(&[direct_id.clone(), alias_id.clone(), missing_id, direct_id.clone()])
        .unwrap();

    assert_eq!(
        scopes
            .iter()
            .map(|scope| scope.requested_music_id.clone())
            .collect::<Vec<_>>(),
        vec![direct_id.clone(), alias_id.clone(), direct_id.clone()]
    );
    assert_eq!(scopes[0].requested_music.meta.id, direct_id.clone());
    assert_eq!(scopes[0].resolved_music.meta.id, direct_id);
    assert_eq!(scopes[1].requested_music.meta.id, alias_id);
    assert_eq!(scopes[1].resolved_music.meta.id, resolved_id);
    assert!(
        scopes
            .iter()
            .all(|scope| scope.is_direct_public_shared_musiclist_member)
    );
}

#[test]
fn public_exact_music_scopes_mark_only_direct_current_public_musiclist_members() {
    let db = exact_scope_temp_store();
    let store = &db.store;
    create_library(&store, "lib-public-exact-membership");

    let eligible_id = MusicId::new();
    let unshared_id = MusicId::new();
    let hidden_id = MusicId::new();
    let favorited_id = MusicId::new();
    let cloned_id = MusicId::new();
    let snapshot_id = MusicId::new();
    let queue_id = MusicId::new();
    let non_member_id = MusicId::new();
    let cases = [
        ("eligible", eligible_id.clone()),
        ("unshared", unshared_id.clone()),
        ("hidden", hidden_id.clone()),
        ("favorited", favorited_id.clone()),
        ("cloned", cloned_id.clone()),
        ("snapshot", snapshot_id.clone()),
        ("queue", queue_id.clone()),
        ("non-member", non_member_id.clone()),
    ];
    store
        .batch_insert_music(
            cases
                .iter()
                .map(|(seed, id)| test_music_with_id(seed, seed, "lib-public-exact-membership", id.clone()))
                .collect(),
        )
        .unwrap();

    insert_exact_scope_musiclist(
        &store,
        exact_scope_musiclist("eligible-list", ListKind::Collection, true, true),
        std::slice::from_ref(&eligible_id),
    );
    insert_exact_scope_musiclist(
        &store,
        exact_scope_musiclist("unshared-list", ListKind::Collection, false, true),
        std::slice::from_ref(&unshared_id),
    );
    insert_exact_scope_musiclist(
        &store,
        exact_scope_musiclist("hidden-list", ListKind::Collection, true, false),
        std::slice::from_ref(&hidden_id),
    );
    let mut favorited = exact_scope_musiclist("favorited-list", ListKind::Collection, true, true);
    favorited.source_mode = Some("Favorited".to_string());
    favorited.source_data = Some(ContentSource {
        mode: SharedContentMode::Favorited,
        ..Default::default()
    });
    insert_exact_scope_musiclist(&store, favorited, std::slice::from_ref(&favorited_id));
    let mut cloned = exact_scope_musiclist("cloned-list", ListKind::Collection, true, true);
    cloned.source_data = Some(ContentSource::default());
    insert_exact_scope_musiclist(&store, cloned, std::slice::from_ref(&cloned_id));
    let mut snapshot = exact_scope_musiclist("snapshot-list", ListKind::Collection, false, false);
    snapshot.source_type = SourceType::RemoteMusiclistSnapshot;
    insert_exact_scope_musiclist(&store, snapshot, std::slice::from_ref(&snapshot_id));
    insert_exact_scope_musiclist(
        &store,
        exact_scope_musiclist("queue-list", ListKind::Queue, true, true),
        std::slice::from_ref(&queue_id),
    );

    let requested_ids = cases.iter().map(|(_, id)| id.clone()).collect::<Vec<_>>();
    let scopes = store.get_public_exact_music_scopes(&requested_ids).unwrap();

    assert_eq!(scopes.len(), cases.len());
    assert_eq!(
        scopes
            .iter()
            .map(|scope| (
                scope.requested_music_id.clone(),
                scope.is_direct_public_shared_musiclist_member,
            ))
            .collect::<Vec<_>>(),
        vec![
            (eligible_id, true),
            (unshared_id, false),
            (hidden_id, false),
            (favorited_id, false),
            (cloned_id, false),
            (snapshot_id, false),
            (queue_id, false),
            (non_member_id, false),
        ]
    );
}

#[test]
fn public_exact_music_scopes_reject_source_mode_without_source_data() {
    let db = exact_scope_temp_store();
    let store = &db.store;
    create_library(store, "lib-public-exact-source-mode");

    let music = test_music(
        "public-exact-source-mode-only",
        "Source Mode Only",
        "lib-public-exact-source-mode",
    );
    let music_id = music.meta.id.clone();
    store.batch_insert_music(vec![music]).unwrap();

    let mut source_mode_only = exact_scope_musiclist("source-mode-only-list", ListKind::Collection, true, true);
    source_mode_only.source_mode = Some("Favorited".to_string());
    assert!(source_mode_only.source_data.is_none());
    insert_exact_scope_musiclist(store, source_mode_only, std::slice::from_ref(&music_id));

    let scope = store
        .get_public_exact_music_scopes(std::slice::from_ref(&music_id))
        .unwrap()
        .into_iter()
        .next()
        .unwrap();

    assert!(!scope.is_direct_public_shared_musiclist_member);
}

#[test]
fn public_exact_music_scopes_do_not_grant_resolved_id_membership_from_requested_alias() {
    let db = exact_scope_temp_store();
    let store = &db.store;
    create_library(&store, "lib-public-exact-alias");

    let alias_id = MusicId::new();
    let resolved_id = MusicId::new();
    let resolved = test_music_with_id(
        "public-exact-alias-resolved",
        "Resolved",
        "lib-public-exact-alias",
        resolved_id.clone(),
    );
    let mut alias = test_music_with_id(
        "public-exact-alias-requested",
        "Alias",
        "lib-public-exact-alias",
        alias_id.clone(),
    );
    alias.private.canonical_id = Some(resolved_id.to_string());
    store.batch_insert_music(vec![alias, resolved]).unwrap();
    store.install_legacy_music_routes_for_test().unwrap();
    insert_exact_scope_musiclist(
        &store,
        exact_scope_musiclist("public-exact-alias-list", ListKind::Collection, true, true),
        std::slice::from_ref(&alias_id),
    );

    let scopes = store
        .get_public_exact_music_scopes(&[alias_id.clone(), resolved_id.clone()])
        .unwrap();

    assert_eq!(scopes.len(), 2);
    assert_eq!(scopes[0].requested_music_id, alias_id);
    assert_eq!(scopes[0].resolved_music.meta.id, resolved_id.clone());
    assert!(scopes[0].is_direct_public_shared_musiclist_member);
    assert_eq!(scopes[1].requested_music_id, resolved_id);
    assert!(!scopes[1].is_direct_public_shared_musiclist_member);
}

#[test]
fn public_exact_music_scopes_surface_membership_query_failure() {
    let db = exact_scope_temp_store();
    let store = &db.store;
    create_library(&store, "lib-public-exact-failure");
    let music = test_music("public-exact-failure", "Failure", "lib-public-exact-failure");
    let music_id = music.meta.id.clone();
    store.batch_insert_music(vec![music]).unwrap();

    // Deliberate db-internal schema corruption proves membership lookup fails closed.
    store
        .conn
        .lock()
        .unwrap()
        .execute_batch("DROP TABLE list_music")
        .unwrap();

    let result = store.get_public_exact_music_scopes(&[music_id]);

    assert!(result.is_err());
}

#[test]
fn catalog_resource_source_revocation_uses_registry_without_removing_catalog_or_other_resources() {
    let (_dir, store) = temp_store();
    create_library(&store, "source-library");
    let alias_a = MusicId::new();
    let alias_b = MusicId::new();
    let mut music = test_music_with_origin(
        "source-instance",
        "Adopted title",
        "source-library",
        MusicId::new(),
        MusicOrigin::Remote {
            endpoints: vec![
                RemoteSource {
                    endpoint_id: "peer-a".into(),
                    remote_id: alias_a.clone(),
                },
                RemoteSource {
                    endpoint_id: "peer-b".into(),
                    remote_id: alias_b.clone(),
                },
            ],
        },
    );
    music.private.local_path = lianyin_share::normalize_path(&_dir.path().join("source-instance.mp3"));
    music.meta.cover_hash = "adopted-cover".into();
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let before = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    corrupt_origin_endpoints(&store, &music.meta.id, "stale legacy projection");
    assert_eq!(store.revoke_endpoint_from_music("peer-a").unwrap(), 1);
    let conn = store.conn.lock().unwrap();
    let sources: Vec<String> = conn
        .prepare("SELECT endpoint_id FROM music_source_locator WHERE music_id = ?1 ORDER BY endpoint_id")
        .unwrap()
        .query_map([&music.meta.id], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(sources, vec!["peer-b"]);
    drop(conn);
    assert_eq!(
        store.get_music_file_detail(&music.meta.id).unwrap().unwrap().meta,
        before.meta
    );
    let candidates = store.resolve_music_resources(&music.meta.id).unwrap();
    assert_eq!(candidates.len(), 2);
    assert!(candidates.iter().any(|candidate| matches!(
        &candidate.locator,
        lianyin_share::structs::resource::ResourceLocator::LocalFile { .. }
    )));
    assert!(candidates.iter().any(|candidate| matches!(
        &candidate.locator,
        lianyin_share::structs::resource::ResourceLocator::PeerMusic { endpoint_id, music_id }
        if endpoint_id == "peer-b" && music_id == &alias_b
    )));
    assert_eq!(
        store
            .get_local_ids_by_remote_ids("peer-a", &[alias_a.as_str()])
            .unwrap()
            .get(alias_a.as_str()),
        Some(&music.meta.id)
    );
    assert_eq!(store.revoke_endpoint_from_music("peer-a").unwrap(), 0);
    assert_eq!(store.revoke_endpoint_from_music("peer-b").unwrap(), 1);
    let after = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    assert_eq!(after.meta, before.meta);
    assert_eq!(after.private.local_path, before.private.local_path);
    assert_eq!(after.private.library_id, before.private.library_id);
    assert_eq!(store.resolve_music_resources(&music.meta.id).unwrap().len(), 1);
}

#[test]
fn get_local_ids_by_remote_ids_uses_registry_instead_of_legacy_origin_projection() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-remote");
    let music_id = MusicId::new();
    let remote_id = MusicId::new();
    let music = test_music_with_origin(
        "bad-origin-lookup",
        "Bad Origin Lookup",
        "lib-remote",
        music_id.clone(),
        test_remote_origin_for("endpoint-a", remote_id.clone()),
    );
    store.batch_insert_music(vec![music]).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE music SET origin_endpoint_id = '', origin_remote_id = '', origin_endpoints = ?1 WHERE id = ?2",
            params!["endpoint-a is not valid json", &music_id],
        )
        .unwrap();
    }

    let result = store
        .get_local_ids_by_remote_ids("endpoint-a", &[remote_id.as_str()])
        .unwrap();
    assert_eq!(result.get(remote_id.as_str()), Some(&music_id));
    drop(store);
    dir.close().unwrap();
}

#[test]
fn dedup_from_meta_keeps_an_unrelated_legacy_hash_match_independent() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-remote");
    let music_id = MusicId::new();
    let remote_id = MusicId::new();
    let mut music = test_music_with_origin(
        "bad-origin-dedup",
        "Bad Origin Dedup",
        "lib-remote",
        music_id.clone(),
        test_remote_origin_for("endpoint-a", remote_id),
    );
    music.meta.hash = "hash-bad-origin-dedup-shared".to_string();
    store.batch_insert_music(vec![music]).unwrap();
    corrupt_origin_endpoints(&store, &music_id, "endpoint-a is not valid json");
    let meta = MusicMeta {
        id: MusicId::new(),
        hash: "hash-bad-origin-dedup-shared".to_string(),
        title: "Remote B".to_string(),
        artist: "Artist".to_string(),
        album: "Album".to_string(),
        album_artist: "Artist".to_string(),
        origin_type: "Remote".to_string(),
        ..Default::default()
    };

    store
        .dedup_from_meta(std::slice::from_ref(&meta), "endpoint-b")
        .unwrap();
    let result = store
        .get_local_ids_by_remote_ids("endpoint-b", &[meta.id.as_str()])
        .unwrap();
    let new_id = result.get(meta.id.as_str()).unwrap();
    assert_ne!(new_id, &music_id);
    let rows = store.get_list_music(vec![new_id.clone()]).unwrap();
    assert_eq!(rows[0].meta.title, "Remote B");
    let old_title: String = store
        .conn
        .lock()
        .unwrap()
        .query_row("SELECT title FROM music WHERE id = ?1", [&music_id], |row| row.get(0))
        .unwrap();
    assert_eq!(old_title, "Bad Origin Dedup");
    drop(store);
    dir.close().unwrap();
}

#[test]
fn dedup_from_meta_admits_unknown_hash_items_and_reuses_their_aliases() {
    let (dir, store) = temp_store();
    let empty_a = remote_meta(MusicId::new(), "", "Empty A");
    let empty_b = remote_meta(MusicId::new(), "", "Empty B");

    store
        .dedup_from_meta(&[empty_a.clone(), empty_b.clone()], "endpoint-a")
        .unwrap();
    let row_count: i64 = store
        .conn
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM music", [], |row| row.get(0))
        .unwrap();
    assert_eq!(row_count, 2);

    let playable = remote_meta(MusicId::new(), "hash-playable", "Playable");
    store
        .dedup_from_meta(&[empty_a, playable, empty_b], "endpoint-a")
        .unwrap();
    let conn = store.conn.lock().unwrap();
    let (row_count, playable_count): (i64, i64) = conn
        .query_row(
            "SELECT COUNT(*), SUM(CASE WHEN hash = 'hash-playable' THEN 1 ELSE 0 END) FROM music",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(row_count, 3);
    assert_eq!(playable_count, 1);
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn catalog_resource_remote_localization_keeps_legacy_hash_matches_independent() {
    // T1: remote aliases identify a catalog; a tag fingerprint never identifies bytes.
    let (_dir, store) = temp_store();
    let first = localization_input(MusicId::new(), remote_meta(MusicId::new(), "same-tags", "First"));
    let second = localization_input(MusicId::new(), remote_meta(MusicId::new(), "same-tags", "Second"));
    let result = store
        .localize_remote_music_batch("endpoint-a", &[first.clone(), second.clone(), first.clone()])
        .unwrap();
    assert_ne!(result.local_music_ids[0], result.local_music_ids[1]);
    assert_eq!(result.local_music_ids[0], result.local_music_ids[2]);
    let other = store
        .localize_remote_music_batch("endpoint-b", &[first.clone()])
        .unwrap();
    assert_ne!(other.local_music_ids[0], result.local_music_ids[0]);
    let resolved = store
        .get_local_ids_by_remote_ids(
            "endpoint-a",
            &[first.requested_music_id.as_str(), second.resolved_music_id.as_str()],
        )
        .unwrap();
    assert_eq!(resolved[first.requested_music_id.as_str()], result.local_music_ids[0]);
    assert_eq!(resolved[second.resolved_music_id.as_str()], result.local_music_ids[1]);
    let conn = store.conn.lock().unwrap();
    for table in ["music_remote_alias", "music_source_locator"] {
        let count: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE endpoint_id = 'endpoint-a'"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 4);
    }
    drop(conn);
    // Only complete byte evidence may join these catalogs. Old source aliases
    // must then resolve through the same redirect as ordinary MusicId readers.
    let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    for (index, id) in result.local_music_ids[..2].iter().enumerate() {
        let mut music = store.get_music_file_detail(id).unwrap().unwrap();
        music.private.local_path = _dir
            .path()
            .join(format!("copy-{index}.flac"))
            .to_string_lossy()
            .into_owned();
        let observation = store
            .observe_local_resource(
                &music,
                ResourceFileVersion {
                    size: 0,
                    modified_ns: Some(100),
                },
            )
            .unwrap();
        store.confirm_resource_content(observation, &key).unwrap();
    }
    let resolved = store
        .get_local_ids_by_remote_ids("endpoint-a", &[second.requested_music_id.as_str()])
        .unwrap();
    assert_eq!(
        resolved.get(second.requested_music_id.as_str()),
        Some(&result.local_music_ids[0])
    );
}

#[test]
fn catalog_resource_remote_localization_retains_aliases_beyond_legacy_projection_after_reopen() {
    // T1: DTO display limits must not evict persistent identity mappings.
    let (dir, store) = temp_store();
    let resolved = MusicId::new();
    let inputs = (0..18)
        .map(|_| localization_input(MusicId::new(), remote_meta(resolved.clone(), "", "Retained")))
        .collect::<Vec<_>>();
    let result = store.localize_remote_music_batch("endpoint-a", &inputs).unwrap();
    assert!(result.local_music_ids.iter().all(|id| id == &result.local_music_ids[0]));
    let local_id = result.local_music_ids[0].clone();
    drop(store);
    let store = SqliteStore::new(&dir.path().join("lianyin.db"), SecretKey::generate().public()).unwrap();
    let ids = store
        .get_local_ids_by_remote_ids("endpoint-a", &[inputs[0].requested_music_id.as_str()])
        .unwrap();
    assert_eq!(ids.get(inputs[0].requested_music_id.as_str()), Some(&local_id));
    let conn = store.conn.lock().unwrap();
    let counts: (i64, i64) = conn
        .query_row(
            "SELECT (SELECT COUNT(*) FROM music_remote_alias WHERE music_id = ?1), \
             (SELECT COUNT(*) FROM music_source_locator WHERE music_id = ?1)",
            [&local_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(counts, (19, 19));
    drop(conn);
    let displayed = store.get_music_file_detail(&local_id).unwrap().unwrap();
    let MusicOrigin::Remote { endpoints } = displayed.private.origin else {
        panic!("expected a remote display projection");
    };
    assert_eq!(endpoints.len(), 16);
    let candidates = store.resolve_music_resources(&local_id).unwrap();
    assert_eq!(candidates.len(), 19, "display limits cannot hide readable locators");
    for remote_id in inputs
        .iter()
        .map(|input| &input.requested_music_id)
        .chain(std::iter::once(&resolved))
    {
        let candidate = candidates
            .iter()
            .find(|candidate| {
                matches!(&candidate.locator,
                lianyin_share::structs::resource::ResourceLocator::PeerMusic { endpoint_id, music_id }
                if endpoint_id == "endpoint-a" && music_id == remote_id)
            })
            .expect("every saved explicit locator remains a read candidate after reopening");
        assert!(candidate.content_key.is_none());
        assert!(
            candidate.observation.is_none(),
            "a peer catalog locator is not a physical instance"
        );
        assert!(candidate.retention.is_none());
    }
}

#[test]
fn catalog_resource_peer_candidates_follow_complete_identity_across_catalog_merge() {
    // T1: a source retained on the old catalog becomes an alternative only
    // through its declared complete key, never through the display projection.
    let (_dir, store) = temp_store();
    let key = FileContentKey::from_blake3_hex(&"a".repeat(64)).unwrap();
    let remote_a = MusicId::new();
    let remote_b = MusicId::new();
    let remote_c = MusicId::new();
    let first = localization_input(
        remote_a.clone(),
        meta_with_complete_key(remote_meta(remote_a.clone(), "same-legacy", "A"), &key),
    );
    let second = localization_input(remote_b.clone(), remote_meta(remote_b.clone(), "same-legacy", "B"));
    let a = store
        .localize_remote_music_batch("peer-a", &[first])
        .unwrap()
        .local_music_ids[0]
        .clone();
    let b = store
        .localize_remote_music_batch("peer-b", &[second.clone()])
        .unwrap()
        .local_music_ids[0]
        .clone();
    assert_ne!(a, b, "unknown content does not merge by legacy fingerprint");
    let other = localization_input(
        remote_c.clone(),
        meta_with_complete_key(
            remote_meta(remote_c, "same-legacy", "C"),
            &FileContentKey::from_blake3_hex(&"c".repeat(64)).unwrap(),
        ),
    );
    let c = store
        .localize_remote_music_batch("peer-c", &[other])
        .unwrap()
        .local_music_ids[0]
        .clone();
    assert_ne!(c, a);
    assert_ne!(c, b);
    let confirmed = RemoteMusicLocalizationInput {
        meta: meta_with_complete_key(second.meta.clone(), &key),
        ..second
    };
    assert_eq!(
        store
            .localize_remote_music_batch("peer-b", &[confirmed])
            .unwrap()
            .local_music_ids,
        vec![a.clone()]
    );
    for requested in [&a, &b] {
        let candidates = store.resolve_music_resources(requested).unwrap();
        assert_eq!(candidates.len(), 2);
        for (endpoint, remote_id) in [("peer-a", &remote_a), ("peer-b", &remote_b)] {
            assert!(candidates.iter().any(|candidate| {
                candidate.music_id == a
                    && candidate.content_key.as_ref() == Some(&key)
                    && matches!(&candidate.locator,
                        lianyin_share::structs::resource::ResourceLocator::PeerMusic { endpoint_id, music_id }
                        if endpoint_id == endpoint && music_id == remote_id)
            }));
        }
    }
}

#[test]
fn remote_music_localization_preserves_ordered_duplicates_and_requested_resolved_aliases() {
    let (dir, store) = temp_store();
    let requested = MusicId::new();
    let resolved = MusicId::new();
    let input = localization_input(
        requested.clone(),
        remote_meta(resolved.clone(), "hash-ordered-remote", "Ordered Remote"),
    );

    let result = store
        .localize_remote_music_batch("endpoint-a", &[input.clone(), input])
        .unwrap();

    assert_eq!(result.local_music_ids.len(), 2);
    assert_eq!(result.local_music_ids[0], result.local_music_ids[1]);
    let conn = store.conn.lock().unwrap();
    let (direct_endpoint, direct_remote, aliases_json): (String, String, String) = conn
        .query_row(
            "SELECT origin_endpoint_id, origin_remote_id, origin_endpoints FROM music WHERE id = ?1",
            params![&result.local_music_ids[0]],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let aliases: Vec<RemoteSource> = serde_json::from_str(&aliases_json).unwrap();
    assert_eq!(direct_endpoint, "endpoint-a");
    assert_eq!(direct_remote, requested.as_str());
    assert_eq!(aliases[0].remote_id, requested);
    assert_eq!(aliases[1].remote_id, resolved);
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_music_localization_empty_hash_reuses_alias_but_not_other_endpoint() {
    let (dir, store) = temp_store();
    let requested = MusicId::new();
    let resolved = MusicId::new();
    let first = localization_input(requested.clone(), remote_meta(resolved.clone(), "", "Empty A"));
    let first_result = store.localize_remote_music_batch("endpoint-a", &[first]).unwrap();

    let alias_result = store
        .localize_remote_music_batch(
            "endpoint-a",
            &[localization_input(
                requested,
                remote_meta(MusicId::new(), "", "Empty A refreshed"),
            )],
        )
        .unwrap();
    let other_endpoint = store
        .localize_remote_music_batch(
            "endpoint-b",
            &[localization_input(resolved, remote_meta(MusicId::new(), "", "Empty B"))],
        )
        .unwrap();

    assert_eq!(first_result.local_music_ids, alias_result.local_music_ids);
    assert_ne!(first_result.local_music_ids, other_endpoint.local_music_ids);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_music_localization_keeps_adopted_metadata_and_second_identical_call_has_zero_writes() {
    let (_dir, store) = temp_store();
    create_library(&store, "lib-localization-local");
    let input = localization_input(
        MusicId::new(),
        remote_meta(MusicId::new(), "same-tags", "Remote Must Not Win"),
    );
    let first = store
        .localize_remote_music_batch("endpoint-a", std::slice::from_ref(&input))
        .unwrap();
    let local_id = first.local_music_ids[0].clone();
    let local = test_music_with_id(
        "adopted-local",
        "Authoritative Local",
        "lib-localization-local",
        local_id.clone(),
    );
    store.batch_insert_music(vec![local]).unwrap();
    // Reconcile the old DTO projection once after the explicit local adoption.
    store
        .localize_remote_music_batch("endpoint-a", std::slice::from_ref(&input))
        .unwrap();
    let changes_before = store.conn.lock().unwrap().total_changes();
    let second = store.localize_remote_music_batch("endpoint-a", &[input]).unwrap();
    assert_eq!(second.local_music_ids, first.local_music_ids);
    assert!(second.updated_metas.is_empty());
    assert_eq!(store.conn.lock().unwrap().total_changes(), changes_before);
    assert_eq!(
        store.get_music_file_detail(&local_id).unwrap().unwrap().meta.title,
        "Authoritative Local"
    );
}

#[test]
fn remote_music_localization_alias_only_preserves_metadata_search_and_avatar() {
    let (dir, store) = temp_store();
    let resolved = MusicId::new();
    let first = localization_input(
        resolved.clone(),
        remote_meta(resolved.clone(), "hash-alias-only", "Alias Only"),
    );
    let localized = store.localize_remote_music_batch("endpoint-a", &[first]).unwrap();
    let local_id = localized.local_music_ids[0].clone();
    let avatar_before = catalog_avatar(&store, "remote-artist").unwrap();
    let metadata_before = store.get_music_file_detail(&local_id).unwrap().unwrap().meta;

    let requested = MusicId::new();
    let alias_only = localization_input(
        requested.clone(),
        remote_meta(resolved, "hash-alias-only", "Alias Only"),
    );
    let result = store.localize_remote_music_batch("endpoint-a", &[alias_only]).unwrap();

    let conn = store.conn.lock().unwrap();
    let fts_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM music_fts WHERE rowid = (SELECT rowid FROM music WHERE id = ?1)",
            params![&local_id],
            |row| row.get(0),
        )
        .unwrap();
    drop(conn);
    assert_eq!(result.local_music_ids, vec![local_id.clone()]);
    assert_eq!(
        store.get_music_file_detail(&local_id).unwrap().unwrap().meta,
        metadata_before
    );
    assert_eq!(
        store
            .get_local_ids_by_remote_ids("endpoint-a", &[requested.as_str()])
            .unwrap()
            .get(requested.as_str()),
        Some(&local_id)
    );
    assert_eq!(fts_rows, 1);
    assert_eq!(catalog_avatar(&store, "remote-artist").unwrap(), avatar_before);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_music_localization_last_remote_summary_wins_independently_of_legacy_hash() {
    let (dir, store) = temp_store();
    let requested = MusicId::new();
    let resolved = MusicId::new();
    let first = localization_input(
        requested.clone(),
        remote_meta(resolved.clone(), "hash-last-summary", "First Summary"),
    );
    let mut last_meta = remote_meta(resolved, "hash-last-summary", "Last Summary");
    last_meta.hash = "changed-tags".into();
    last_meta.artists = vec!["last-artist".to_string()];
    let last = localization_input(requested.clone(), last_meta);
    let result = store.localize_remote_music_batch("endpoint-a", &[first, last]).unwrap();
    let local_id = result.local_music_ids[0].clone();
    let conn = store.conn.lock().unwrap();
    let (title, artists_json): (String, String) = conn
        .query_row(
            "SELECT title, artists FROM music WHERE id = ?1",
            params![&local_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(title, "Last Summary");
    assert_eq!(
        serde_json::from_str::<Vec<String>>(&artists_json).unwrap(),
        vec!["last-artist"]
    );
    drop(conn);

    let persisted = store.get_music_file_detail(&local_id).unwrap().unwrap();
    assert_eq!(persisted.meta.title, "Last Summary");
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_music_localization_updates_one_alias_without_claiming_its_old_tag_fingerprint() {
    let (_dir, store) = temp_store();
    let alias = MusicId::new();
    let initial = localization_input(alias.clone(), remote_meta(alias.clone(), "old-tags", "Original"));
    let original_id = store
        .localize_remote_music_batch("endpoint-a", &[initial])
        .unwrap()
        .local_music_ids[0]
        .clone();
    let changed = localization_input(alias, remote_meta(MusicId::new(), "new-tags", "Changed"));
    let independent = localization_input(MusicId::new(), remote_meta(MusicId::new(), "old-tags", "Independent"));
    let result = store
        .localize_remote_music_batch("endpoint-a", &[changed, independent])
        .unwrap();
    assert_eq!(result.local_music_ids[0], original_id);
    assert_ne!(result.local_music_ids[1], original_id);
    let rows = store.get_list_music(result.local_music_ids).unwrap();
    assert_eq!(rows[0].meta.title, "Original");
    assert_eq!(rows[0].meta.hash, "old-tags");
    assert_eq!(rows[1].meta.title, "Independent");
    assert_eq!(rows[1].meta.hash, "old-tags");
}

#[test]
fn remote_music_localization_concurrent_identical_batches_are_serial_and_idempotent() {
    let (dir, store) = temp_store();
    let resolved = MusicId::new();
    let input = localization_input(
        MusicId::new(),
        remote_meta(resolved, "hash-concurrent-localization", "Concurrent"),
    );
    let first_store = store.clone();
    let first_input = input.clone();
    let first = std::thread::spawn(move || {
        first_store
            .localize_remote_music_batch("endpoint-a", &[first_input])
            .unwrap()
    });
    let second_store = store.clone();
    let second = std::thread::spawn(move || {
        second_store
            .localize_remote_music_batch("endpoint-a", &[input])
            .unwrap()
    });

    let first = first.join().unwrap();
    let second = second.join().unwrap();
    assert_eq!(first.local_music_ids, second.local_music_ids);
    let count: i64 = store
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM music WHERE hash = 'hash-concurrent-localization'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_music_localization_rejects_conflicting_persistent_aliases_without_partial_changes() {
    let (_dir, store) = temp_store();
    let alias_a = MusicId::new();
    let alias_b = MusicId::new();
    let initial = [
        localization_input(alias_a.clone(), remote_meta(alias_a.clone(), "same-tags", "A")),
        localization_input(alias_b.clone(), remote_meta(alias_b.clone(), "same-tags", "B")),
    ];
    let first = store.localize_remote_music_batch("endpoint-a", &initial).unwrap();
    let existing_aliases = [alias_a.as_str(), alias_b.as_str()];
    let mappings_before = store
        .get_local_ids_by_remote_ids("endpoint-a", &existing_aliases)
        .unwrap();
    let prefix = localization_input(MusicId::new(), remote_meta(MusicId::new(), "prefix-tags", "Prefix"));
    let error = store
        .localize_remote_music_batch(
            "endpoint-a",
            &[
                prefix.clone(),
                localization_input(alias_a.clone(), remote_meta(alias_b.clone(), "", "Conflict")),
            ],
        )
        .unwrap_err();
    assert!(error.to_string().contains("requested and resolved aliases"));
    assert!(!error.to_string().contains(alias_a.as_str()));
    assert!(
        store
            .get_local_ids_by_remote_ids("endpoint-a", &[prefix.requested_music_id.as_str()])
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store
            .get_local_ids_by_remote_ids("endpoint-a", &existing_aliases)
            .unwrap(),
        mappings_before
    );
    let rows = store.get_list_music(first.local_music_ids).unwrap();
    assert_eq!(rows[0].meta.title, "A");
    assert_eq!(rows[1].meta.title, "B");
}

#[test]
fn remote_music_localization_fills_unknown_search_fields_norm_keys_and_fts() {
    let (dir, store) = temp_store();
    let remote_id = MusicId::new();
    let initial = localization_input(
        remote_id.clone(),
        remote_meta(remote_id.clone(), "hash-search-refresh", ""),
    );
    let localized = store.localize_remote_music_batch("endpoint-a", &[initial]).unwrap();
    let local_id = localized.local_music_ids[0].clone();
    let refreshed_title = "RefreshedToken";
    let refreshed = localization_input(
        remote_id.clone(),
        remote_meta(remote_id, "hash-search-refresh", refreshed_title),
    );
    store.localize_remote_music_batch("endpoint-a", &[refreshed]).unwrap();

    let conn = store.conn.lock().unwrap();
    let (title_norm, title_exact): (String, String) = conn
        .query_row(
            "SELECT title_norm, title_exact_key FROM music WHERE id = ?1",
            params![&local_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    let refreshed_fts: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM music_fts WHERE rowid = (SELECT rowid FROM music WHERE id = ?1) AND music_fts MATCH 'refreshedtoken'",
            params![&local_id],
            |row| row.get(0),
        )
        .unwrap();
    let legacy_fts: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM music_fts WHERE rowid = (SELECT rowid FROM music WHERE id = ?1) AND music_fts MATCH 'legacytoken'",
            params![&local_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(title_norm, crate::search::normalize_field(refreshed_title));
    assert_eq!(title_exact, crate::search::build_exact_match_key(refreshed_title));
    assert_eq!(refreshed_fts, 1);
    assert_eq!(legacy_fts, 0);
    drop(conn);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_music_localization_fills_unknown_artist_avatar_without_overwriting_adopted_credits() {
    let (dir, store) = temp_store();
    let remote_id = MusicId::new();
    let mut initial_meta = remote_meta(remote_id.clone(), "hash-avatar-refresh", "Avatar");
    initial_meta.artist.clear();
    initial_meta.artists.clear();
    initial_meta.album_artist.clear();
    initial_meta.cover_hash.clear();
    initial_meta.album_cover_hash.clear();
    let initial = localization_input(remote_id.clone(), initial_meta);
    store.localize_remote_music_batch("endpoint-a", &[initial]).unwrap();
    assert_eq!(catalog_avatar(&store, "remote-artist").unwrap(), "");

    let mut refreshed_meta = remote_meta(remote_id.clone(), "hash-avatar-refresh", "Avatar");
    refreshed_meta.artist = "refreshed-artist".to_string();
    refreshed_meta.artists = vec!["refreshed-artist".to_string()];
    refreshed_meta.album_artist = "refreshed-artist".to_string();
    refreshed_meta.cover_hash = "refreshed-cover".to_string();
    store
        .localize_remote_music_batch("endpoint-a", &[localization_input(remote_id, refreshed_meta)])
        .unwrap();

    assert_eq!(catalog_avatar(&store, "remote-artist").unwrap(), "");
    assert_eq!(catalog_avatar(&store, "refreshed-artist").unwrap(), "refreshed-cover");
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_music_localization_fails_closed_on_corrupt_artists_json() {
    let (dir, store) = temp_store();
    let remote_id = MusicId::new();
    let input = localization_input(
        remote_id.clone(),
        remote_meta(remote_id.clone(), "hash-corrupt-artists", "Corrupt Artists"),
    );
    let result = store
        .localize_remote_music_batch("endpoint-a", std::slice::from_ref(&input))
        .unwrap();
    let local_id = result.local_music_ids[0].clone();
    let aliases_before: String = store
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT origin_endpoints FROM music WHERE id = ?1",
            params![&local_id],
            |row| row.get(0),
        )
        .unwrap();
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "UPDATE music SET artists = 'not-json' WHERE id = ?1",
            params![&local_id],
        )
        .unwrap();

    assert!(store.localize_remote_music_batch("endpoint-a", &[input]).is_err());
    let aliases_after: String = store
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT origin_endpoints FROM music WHERE id = ?1",
            params![local_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(aliases_after, aliases_before);
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_music_localization_rolls_back_prefix_insert_when_later_write_aborts() {
    let (dir, store) = temp_store();
    store
        .conn
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TEMP TABLE remote_localization_fail_counter (value INTEGER NOT NULL); \
             INSERT INTO remote_localization_fail_counter VALUES (0); \
             CREATE TEMP TRIGGER fail_second_remote_localization_insert BEFORE INSERT ON music BEGIN \
                 UPDATE remote_localization_fail_counter SET value = value + 1; \
                 SELECT CASE WHEN (SELECT value FROM remote_localization_fail_counter) = 2 \
                     THEN RAISE(ABORT, 'forced second localization write failure') END; \
             END;",
        )
        .unwrap();
    let first = MusicId::new();
    let second = MusicId::new();
    let error = store
        .localize_remote_music_batch(
            "endpoint-a",
            &[
                localization_input(
                    first.clone(),
                    remote_meta(first.clone(), "hash-prefix-insert-a", "Prefix A"),
                ),
                localization_input(
                    second.clone(),
                    remote_meta(second.clone(), "hash-prefix-insert-b", "Prefix B"),
                ),
            ],
        )
        .unwrap_err();

    let conn = store.conn.lock().unwrap();
    let inserted: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM music WHERE hash IN ('hash-prefix-insert-a', 'hash-prefix-insert-b')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let counter: i64 = conn
        .query_row("SELECT value FROM remote_localization_fail_counter", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert!(error.to_string().contains("forced second localization write failure"));
    assert_eq!(inserted, 0);
    assert_eq!(counter, 0);
    drop(conn);
    assert!(
        store
            .get_local_ids_by_remote_ids("endpoint-a", &[first.as_str(), second.as_str()])
            .unwrap()
            .is_empty()
    );
    drop(store);
    dir.close().unwrap();
}

#[test]
fn find_endpoints_for_covers_fails_closed_on_invalid_origin_endpoints() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-remote");
    let music_id = MusicId::new();
    let remote_id = MusicId::new();
    let mut music = test_music_with_origin(
        "bad-origin-cover",
        "Bad Origin Cover",
        "lib-remote",
        music_id.clone(),
        test_remote_origin_for("endpoint-a", remote_id),
    );
    music.meta.cover_hash = "cover-bad-origin".to_string();
    store.batch_insert_music(vec![music]).unwrap();
    corrupt_origin_endpoints(&store, &music_id, "endpoint-a is not valid json");

    let result = store.find_endpoints_for_covers(&["cover-bad-origin".to_string()]);

    assert!(result.is_err());
    drop(store);
    dir.close().unwrap();
}

#[test]
fn remote_library_query_skips_total_when_include_total_is_false() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");
    store
        .update_library("lib-1".into(), |mut library| {
            library.private.shared = true;
            Ok(library)
        })
        .unwrap();
    store
        .batch_insert_music(vec![
            test_music("a", "A Song", "lib-1"),
            test_music("b", "B Song", "lib-1"),
            test_music("c", "C Song", "lib-1"),
        ])
        .unwrap();

    let page = |cursor: Option<&MusicCursor>, include_total| {
        store
            .query_public_shared_library_musics(
                "lib-1",
                cursor,
                2,
                &SortField::Title,
                &SortOrder::Asc,
                false,
                include_total,
            )
            .unwrap()
    };
    let first = page(None, true);
    let next = page(first.next_cursor.as_ref(), false);

    assert_eq!(first.total, 3);
    assert!(first.next_cursor.as_ref().unwrap().member_id.is_none());
    assert_eq!(next.total, 0);
    assert_eq!(next.items.len(), 1);
    assert_eq!(next.items[0].title, "C Song");

    let mut end = first.next_cursor.unwrap();
    end.sort_value = "\u{10ffff}".to_owned();
    let empty = page(Some(&end), true);
    assert!(empty.items.is_empty());
    assert_eq!(empty.total, 3);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn filtered_catalog_pages_and_complete_playback_use_the_same_positions() -> anyhow::Result<()> {
    use lianyin_share::structs::{invoke::SourceSortDescriptor, query::GetLibraryMusicsQuery};
    let (_dir, store) = temp_store();
    create_library(&store, "my-lib");
    let a = test_music("meadow-a", "Meadow A", "my-lib");
    let b = test_music("meadow-b", "Meadow B", "my-lib");
    let expected = [b.meta.id.clone(), a.meta.id.clone()];
    store.batch_insert_music(vec![a, test_music("another", "Another", "my-lib"), b])?;
    let mut query = GetLibraryMusicsQuery {
        personal: true,
        library_id: String::new(),
        cursor: None,
        limit: 1,
        sort_by: SortField::Title,
        sort_order: SortOrder::Desc,
        has_file: false,
        include_total: true,
    };
    let filter = "meadow";
    let first = store.catalog_page(&query, filter)?;
    assert_eq!(first.total, 2);
    query.cursor = first.next_cursor;
    let next = store.catalog_page(&query, filter)?;
    assert_eq!([&first.items[0].id, &next.items[0].id], expected.each_ref());
    let queued = store.resolve_complete_source_tracks(&CompleteSourceDescriptor::AllSongs {
        personal: query.personal,
        filter: filter.into(),
        sort: SourceSortDescriptor {
            field: query.sort_by,
            order: query.sort_order,
        },
        visible_music_ids_hint: vec![first.items[0].id.clone()],
    })?;
    assert_eq!(
        queued.into_iter().map(|item| item.music_id).collect::<Vec<_>>(),
        expected
    );
    Ok(())
}

#[test]
fn library_file_modified_sort_pages_by_mtime_without_changing_date_added() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-file-modified");
    let ids = [
        "01890f00-0000-7000-8000-000000000001",
        "01890f00-0000-7000-8000-000000000002",
        "01890f00-0000-7000-8000-000000000003",
        "01890f00-0000-7000-8000-000000000004",
        "01890f00-0000-7000-8000-000000000005",
        "01890f00-0000-7000-8000-000000000006",
        "01890f00-0000-7000-8000-000000000007",
        "01890f00-0000-7000-8000-000000000008",
    ]
    .map(|id| MusicId::try_from(id).unwrap());
    let mut musics = vec![
        test_music_with_id("mtime-newest", "Newest", "lib-file-modified", ids[0].clone()),
        test_music_with_id("mtime-zero", "Zero", "lib-file-modified", ids[1].clone()),
        test_music_with_id("mtime-tie-alpha", "Alpha", "lib-file-modified", ids[2].clone()),
        test_music_with_id("mtime-tie-charlie", "Charlie", "lib-file-modified", ids[3].clone()),
        // 三行的所有 fallback 字段完全相同，且插入顺序故意与 id 顺序不同；
        // page size=2 会把该组切在不同页，从而锁定最终 id tie-breaker。
        test_music_with_id("mtime-id-tie-7", "Same", "lib-file-modified", ids[6].clone()),
        test_music_with_id("mtime-id-tie-5", "Same", "lib-file-modified", ids[4].clone()),
        test_music_with_id("mtime-id-tie-6", "Same", "lib-file-modified", ids[5].clone()),
        test_music_with_id("mtime-old", "Old", "lib-file-modified", ids[7].clone()),
    ];
    for (music, last_modified) in musics.iter_mut().zip([30, 0, 20, 20, 15, 15, 15, 10]) {
        music.private.last_modified = last_modified;
    }
    store.batch_insert_music(musics).unwrap();

    let ascending = collect_library_pages(
        &store,
        "lib-file-modified",
        &SortField::FileModified,
        &SortOrder::Asc,
        2,
    );
    let descending = collect_library_pages(
        &store,
        "lib-file-modified",
        &SortField::FileModified,
        &SortOrder::Desc,
        2,
    );
    let date_added = collect_library_pages(&store, "lib-file-modified", &SortField::DateAdded, &SortOrder::Asc, 2);

    assert_eq!(
        ascending,
        vec![
            ids[1].clone(),
            ids[7].clone(),
            ids[4].clone(),
            ids[5].clone(),
            ids[6].clone(),
            ids[2].clone(),
            ids[3].clone(),
            ids[0].clone()
        ]
    );
    assert_eq!(
        descending,
        vec![
            ids[0].clone(),
            ids[3].clone(),
            ids[2].clone(),
            ids[6].clone(),
            ids[5].clone(),
            ids[4].clone(),
            ids[7].clone(),
            ids[1].clone()
        ]
    );
    assert_eq!(date_added, ids);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn library_file_modified_sort_playback_scope_matches_detail_order() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-file-modified-play");
    let mut first = test_music("mtime-play-first", "First", "lib-file-modified-play");
    let mut second = test_music("mtime-play-second", "Second", "lib-file-modified-play");
    let mut third = test_music("mtime-play-third", "Third", "lib-file-modified-play");
    first.private.last_modified = 200;
    second.private.last_modified = 300;
    third.private.last_modified = 100;
    let expected = vec![second.meta.id.clone(), first.meta.id.clone(), third.meta.id.clone()];
    store.batch_insert_music(vec![first, second, third]).unwrap();

    let detail = collect_library_pages(
        &store,
        "lib-file-modified-play",
        &SortField::FileModified,
        &SortOrder::Desc,
        2,
    );
    let playback = store
        .query_ordered_music_ids_for_library_scope(
            "lib-file-modified-play",
            false,
            &SortField::FileModified,
            &SortOrder::Desc,
            false,
        )
        .unwrap();

    assert_eq!(detail, expected);
    assert_eq!(playback, expected);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn music_lyrics_fresh_schema_has_table_and_defaults() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let music = test_music("lyrics-defaults", "Lyrics Defaults", "lib-1");
    let music_id = music.meta.id.clone();
    store.batch_insert_music(vec![music]).unwrap();

    {
        let conn = store.conn.lock().unwrap();
        let table_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'music_lyrics'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(table_exists, 1);

        conn.execute("INSERT INTO music_lyrics (music_id) VALUES (?1)", params![&music_id])
            .unwrap();
        let defaults = conn
            .query_row(
                "SELECT format, source, raw_text, raw_size, content_hash, parse_status, \
                 last_error, sidecar_path, sidecar_mtime_ms, sidecar_size, updated_at_ms \
                 FROM music_lyrics WHERE music_id = ?1",
                params![&music_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, String>(6)?,
                        row.get::<_, String>(7)?,
                        row.get::<_, i64>(8)?,
                        row.get::<_, i64>(9)?,
                        row.get::<_, i64>(10)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(
            defaults,
            (
                "plain".to_string(),
                "embedded".to_string(),
                String::new(),
                0,
                String::new(),
                "empty".to_string(),
                String::new(),
                String::new(),
                0,
                0,
                0,
            )
        );
    }

    drop(store);
    dir.close().unwrap();
}

fn insert_confirmed_duplicate_pair(store: &SqliteStore, first: Music, second: Music) {
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    for music in [first, second] {
        let observation = store
            .observe_local_resource(
                &music,
                ResourceFileVersion {
                    size: 0,
                    modified_ns: None,
                },
            )
            .unwrap();
        assert!(matches!(
            store.confirm_resource_content(observation, &key).unwrap(),
            ResourceContentConfirmation::Confirmed { .. }
        ));
    }
}

#[test]
fn music_lyrics_upsert_and_get_resolve_requested_to_effective_row() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let canonical_id = MusicId::new();
    let requested_id = MusicId::new();
    let canonical = test_music_with_id("lyrics-canonical", "Canonical", "lib-1", canonical_id.clone());
    let requested = test_music_with_id("lyrics-requested", "Requested", "lib-1", requested_id.clone());
    insert_confirmed_duplicate_pair(&store, canonical, requested);

    let row = lyrics_row(canonical_id.clone());
    store.upsert_music_lyrics(&row).unwrap();

    assert_eq!(
        store.resolve_music_id(&requested_id).unwrap(),
        Some(canonical_id.clone())
    );
    assert_eq!(store.get_music_lyrics_row(&requested_id).unwrap(), Some(row));

    drop(store);
    dir.close().unwrap();
}

#[test]
fn resolve_music_lyrics_row_returns_resolved_id_and_matching_effective_row_atomically() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let canonical_id = MusicId::new();
    let requested_id = MusicId::new();
    let canonical = test_music_with_id("lyrics-resolve-canonical", "Canonical", "lib-1", canonical_id.clone());
    let requested = test_music_with_id("lyrics-resolve-requested", "Requested", "lib-1", requested_id.clone());
    insert_confirmed_duplicate_pair(&store, canonical, requested);

    let row = lyrics_row(canonical_id.clone());
    store.upsert_music_lyrics(&row).unwrap();

    let (resolved_id, resolved_row) = store
        .resolve_music_lyrics_row(&requested_id)
        .unwrap()
        .expect("requested id should resolve");

    assert_eq!(resolved_id, canonical_id);
    assert_eq!(resolved_row, Some(row));

    drop(store);
    dir.close().unwrap();
}

#[test]
fn replace_resolved_music_lyrics_writes_only_effective_id() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let canonical_id = MusicId::new();
    let requested_id = MusicId::new();
    let canonical = test_music_with_id("lyrics-replace-canonical", "Canonical", "lib-1", canonical_id.clone());
    let requested = test_music_with_id("lyrics-replace-requested", "Requested", "lib-1", requested_id.clone());
    insert_confirmed_duplicate_pair(&store, canonical, requested);

    let mut row = lyrics_row(requested_id.clone());
    row.raw_text = "[00:01.000]canonical write".to_string();
    let resolved = store
        .replace_resolved_music_lyrics(&requested_id, Some(row.clone()))
        .unwrap()
        .expect("requested id should resolve");

    assert_eq!(resolved, canonical_id);
    assert_eq!(
        store.get_music_lyrics_row(&requested_id).unwrap().unwrap().music_id,
        canonical_id
    );
    assert_eq!(
        store.get_music_lyrics_row(&canonical_id).unwrap().unwrap().raw_text,
        row.raw_text
    );

    drop(store);
    dir.close().unwrap();
}

#[test]
fn replace_resolved_music_lyrics_deletes_existing_row_when_candidate_empty() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let music = test_music("lyrics-replace-empty", "Lyrics Replace Empty", "lib-1");
    let music_id = music.meta.id.clone();
    store.batch_insert_music(vec![music]).unwrap();
    store.upsert_music_lyrics(&lyrics_row(music_id.clone())).unwrap();

    let resolved = store
        .replace_resolved_music_lyrics(&music_id, None)
        .unwrap()
        .expect("music should resolve");

    assert_eq!(resolved, music_id);
    assert_eq!(store.get_music_lyrics_row(&music_id).unwrap(), None);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn music_lyrics_missing_row_projects_to_empty_status() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let music = test_music("lyrics-empty", "Lyrics Empty", "lib-1");
    let requested_id = music.meta.id.clone();
    store.batch_insert_music(vec![music]).unwrap();

    let resolved_id = store.resolve_music_id(&requested_id).unwrap().unwrap();
    assert_eq!(store.get_music_lyrics_row(&requested_id).unwrap(), None);

    let projected = MusicLyrics::empty(requested_id.clone(), resolved_id.clone());
    assert_eq!(projected.requested_music_id, requested_id);
    assert_eq!(projected.resolved_music_id, resolved_id);
    assert_eq!(projected.status, LyricsStatus::Empty);
    assert!(projected.content_hash.is_empty());

    drop(store);
    dir.close().unwrap();
}

#[test]
fn music_lyrics_delete_cascades_with_music_row_removal() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let music = test_music("lyrics-delete", "Lyrics Delete", "lib-1");
    let music_id = music.meta.id.clone();
    store.batch_insert_music(vec![music]).unwrap();
    store.upsert_music_lyrics(&lyrics_row(music_id.clone())).unwrap();

    store.delete_music_by_ids(&[music_id.to_string()]).unwrap();

    assert_eq!(store.get_music_lyrics_row(&music_id).unwrap(), None);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn deleting_canonical_music_promotes_successor_and_preserves_lyrics() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let canonical_id = MusicId::new();
    let successor_id = MusicId::new();
    let canonical = test_music_with_id("lyrics-promote-a", "Canonical", "lib-1", canonical_id.clone());
    let mut successor = test_music_with_id("lyrics-promote-b", "Successor", "lib-1", successor_id.clone());
    successor.meta.hash = canonical.meta.hash.clone();
    successor.private.canonical_id = Some(canonical_id.to_string());
    store.batch_insert_music(vec![canonical, successor]).unwrap();

    let row = lyrics_row(canonical_id.clone());
    store.upsert_music_lyrics(&row).unwrap();

    store.delete_music_by_ids(&[canonical_id.to_string()]).unwrap();

    let promoted = store.get_music_lyrics_row(&successor_id).unwrap().unwrap();
    assert_eq!(promoted.music_id, successor_id);
    assert_eq!(promoted.raw_text, row.raw_text);
    assert_eq!(promoted.content_hash, row.content_hash);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn deleting_canonical_music_promotes_successor_and_merges_competing_lyrics() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let canonical_id = MusicId::new();
    let successor_id = MusicId::new();
    let canonical = test_music_with_id("lyrics-promote-merge-a", "Canonical", "lib-1", canonical_id.clone());
    let mut successor = test_music_with_id("lyrics-promote-merge-b", "Successor", "lib-1", successor_id.clone());
    successor.meta.hash = canonical.meta.hash.clone();
    successor.private.canonical_id = Some(canonical_id.to_string());
    store.batch_insert_music(vec![canonical, successor]).unwrap();

    let mut canonical_lyrics = lyrics_row(canonical_id.clone());
    canonical_lyrics.format = LyricsFormat::Plain;
    canonical_lyrics.source = LyricsSource::Embedded;
    canonical_lyrics.content_hash = "canonical-plain".to_string();

    let mut successor_lyrics = lyrics_row(successor_id.clone());
    successor_lyrics.source = LyricsSource::SidecarLrc;
    successor_lyrics.content_hash = "successor-synced".to_string();

    store.upsert_music_lyrics(&canonical_lyrics).unwrap();
    store.upsert_music_lyrics(&successor_lyrics).unwrap();

    store.delete_music_by_ids(&[canonical_id.to_string()]).unwrap();

    let promoted = store.get_music_lyrics_row(&successor_id).unwrap().unwrap();
    assert_eq!(promoted.music_id, successor_id);
    assert_eq!(promoted.content_hash, "successor-synced");
    assert_eq!(promoted.source, LyricsSource::SidecarLrc);
    assert_eq!(store.resolve_music_id(&successor_id).unwrap(), Some(successor_id));
    assert_eq!(store.get_music_lyrics_row(&canonical_id).unwrap(), None);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn merge_or_move_music_lyrics_prefers_better_quality_then_source() {
    let (dir, store) = temp_store();
    create_library(&store, "lib-1");

    let from_id = MusicId::new();
    let to_id = MusicId::new();
    let from_music = test_music_with_id("lyrics-merge-from", "From", "lib-1", from_id.clone());
    let to_music = test_music_with_id("lyrics-merge-to", "To", "lib-1", to_id.clone());
    store.batch_insert_music(vec![from_music, to_music]).unwrap();

    let mut parse_failed = lyrics_row(from_id.clone());
    parse_failed.format = LyricsFormat::Plain;
    parse_failed.source = LyricsSource::Embedded;
    parse_failed.parse_status = LyricsParseStatus::Invalid;
    parse_failed.raw_text = "broken raw".to_string();
    parse_failed.content_hash = "broken".to_string();

    let mut synced_embedded = lyrics_row(to_id.clone());
    synced_embedded.source = LyricsSource::Embedded;
    synced_embedded.content_hash = "synced".to_string();

    store.upsert_music_lyrics(&parse_failed).unwrap();
    store.upsert_music_lyrics(&synced_embedded).unwrap();
    store.merge_or_move_music_lyrics(&from_id, &to_id).unwrap();

    let kept = store.get_music_lyrics_row(&to_id).unwrap().unwrap();
    assert_eq!(kept.music_id, to_id);
    assert_eq!(kept.content_hash, "synced");
    assert_eq!(kept.source, LyricsSource::Embedded);

    let tie_from_id = MusicId::new();
    let tie_to_id = MusicId::new();
    let tie_from_music = test_music_with_id("lyrics-tie-from", "Tie From", "lib-1", tie_from_id.clone());
    let tie_to_music = test_music_with_id("lyrics-tie-to", "Tie To", "lib-1", tie_to_id.clone());
    store.batch_insert_music(vec![tie_from_music, tie_to_music]).unwrap();

    let mut sidecar_lrc = lyrics_row(tie_from_id.clone());
    sidecar_lrc.source = LyricsSource::SidecarLrc;
    sidecar_lrc.content_hash = "sidecar-lrc".to_string();
    let mut embedded = lyrics_row(tie_to_id.clone());
    embedded.source = LyricsSource::Embedded;
    embedded.content_hash = "embedded".to_string();

    store.upsert_music_lyrics(&sidecar_lrc).unwrap();
    store.upsert_music_lyrics(&embedded).unwrap();
    store.merge_or_move_music_lyrics(&tie_from_id, &tie_to_id).unwrap();

    let tie_kept = store.get_music_lyrics_row(&tie_to_id).unwrap().unwrap();
    assert_eq!(tie_kept.music_id, tie_to_id);
    assert_eq!(tie_kept.content_hash, "sidecar-lrc");
    assert_eq!(tie_kept.source, LyricsSource::SidecarLrc);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn auxiliary_lyrics_only_commit_publishes_changed_content_once() {
    let (_directory, store) = temp_store();
    create_library(&store, "lyrics-only");
    let music = test_music("auxiliary-lyrics", "Lyrics", "lyrics-only");
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let candidate = store.resolve_music_resources(&music.meta.id).unwrap().remove(0);
    let mut row = lyrics_row(music.meta.id.clone());
    let update = store.commit_auxiliary(&candidate, None, Some(&row)).unwrap();
    assert_eq!(update.unwrap().id, music.meta.id);
    row.updated_at_ms += 1;
    assert!(store.commit_auxiliary(&candidate, None, Some(&row)).unwrap().is_none());
    row.raw_text = "updated lyric".into();
    row.content_hash = "updated-lyric-hash".into();
    assert!(store.commit_auxiliary(&candidate, None, Some(&row)).unwrap().is_some());
    assert_eq!(
        store.get_music_lyrics_row(&music.meta.id).unwrap().unwrap().raw_text,
        row.raw_text
    );
}

#[test]
fn get_music_lyrics_projection_maps_plain_row_to_plain_text() {
    let requested_music_id = MusicId::new();
    let resolved_music_id = MusicId::new();
    let mut row = lyrics_row(resolved_music_id.clone());
    row.format = LyricsFormat::Plain;
    row.source = LyricsSource::Embedded;
    row.raw_text = "plain lyrics body".to_string();

    let projected = row.project_music_lyrics(requested_music_id.clone(), resolved_music_id.clone());

    assert_eq!(projected.requested_music_id, requested_music_id);
    assert_eq!(projected.resolved_music_id, resolved_music_id);
    assert_eq!(projected.status, LyricsStatus::Plain);
    assert_eq!(projected.format, LyricsFormat::Plain);
    assert_eq!(projected.source, LyricsSource::Embedded);
    assert_eq!(projected.parse_status, LyricsParseStatus::Ok);
    assert_eq!(projected.plain_text, "plain lyrics body");
    assert!(projected.lines.is_empty());
}

#[test]
fn get_music_lyrics_projection_maps_synced_row_to_timed_lines() {
    let requested_music_id = MusicId::new();
    let resolved_music_id = MusicId::new();
    let mut row = lyrics_row(resolved_music_id.clone());
    row.format = LyricsFormat::Lrc;
    row.source = LyricsSource::SidecarLrc;
    row.raw_text = "[00:01.00]Hello\n[00:01.00]你好\n[00:02.50]Next".to_string();

    let projected = row.project_music_lyrics(requested_music_id.clone(), resolved_music_id.clone());

    assert_eq!(projected.requested_music_id, requested_music_id);
    assert_eq!(projected.resolved_music_id, resolved_music_id);
    assert_eq!(projected.status, LyricsStatus::Synced);
    assert_eq!(projected.format, LyricsFormat::Lrc);
    assert_eq!(projected.source, LyricsSource::SidecarLrc);
    assert_eq!(projected.parse_status, LyricsParseStatus::Ok);
    assert!(projected.plain_text.is_empty());
    assert_eq!(projected.lines.len(), 2);
    assert_eq!(projected.lines[0].start_ms, 1_000);
    assert_eq!(projected.lines[0].text, "Hello");
    assert_eq!(projected.lines[0].translation.as_deref(), Some("你好"));
    assert_eq!(projected.lines[1].start_ms, 2_500);
    assert_eq!(projected.lines[1].text, "Next");
}

#[test]
fn get_music_lyrics_projection_maps_parse_failed_row_to_raw_fallback() {
    let requested_music_id = MusicId::new();
    let resolved_music_id = MusicId::new();
    let mut row = lyrics_row(resolved_music_id.clone());
    row.format = LyricsFormat::Plain;
    row.source = LyricsSource::Embedded;
    row.parse_status = LyricsParseStatus::Invalid;
    row.raw_text = "broken raw lyrics".to_string();

    let projected = row.project_music_lyrics(requested_music_id.clone(), resolved_music_id.clone());

    assert_eq!(projected.requested_music_id, requested_music_id);
    assert_eq!(projected.resolved_music_id, resolved_music_id);
    assert_eq!(projected.status, LyricsStatus::ParseFailed);
    assert_eq!(projected.parse_status, LyricsParseStatus::Invalid);
    assert_eq!(projected.plain_text, "broken raw lyrics");
    assert!(projected.lines.is_empty());
}

#[test]
fn catalog_resource_metadata_fingerprint_does_not_merge_unconfirmed_files() {
    // T1: metadata persistence must not decide byte identity from legacy tags.
    let (dir, store) = temp_store();
    create_library(&store, "catalog-resource");
    let mut first = test_music("first", "Shared tags", "catalog-resource");
    let mut second = test_music("second", "Shared tags", "catalog-resource");
    first.private.local_path = dir.path().join("first.flac").to_string_lossy().into_owned();
    second.private.local_path = dir.path().join("second.flac").to_string_lossy().into_owned();
    first.meta.hash.clear();
    second.meta.hash.clear();
    store.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();

    // Equal metadata fingerprints are deliberately supplied without a full file key.
    // No media parser or hashing helper is substituted for the persistence owner.
    first.meta.hash = "same-legacy-metadata-fingerprint".to_string();
    second.meta.hash = first.meta.hash.clone();
    store.update_music_metadata(&first).unwrap();
    store.update_music_metadata(&second).unwrap();

    let requested = vec![first.meta.id.clone(), second.meta.id.clone()];
    let actual = store
        .get_list_music(requested.clone())
        .unwrap()
        .into_iter()
        .map(|music| music.meta.id)
        .collect::<Vec<_>>();
    assert_eq!(
        actual, requested,
        "matching tags must preserve both unconfirmed catalog identities"
    );
}

#[test]
fn music_rescan_requeue_preserves_metadata_and_list_membership() {
    // T1: real SQLite update preserves the existing record and its list entry.
    let (_dir, store) = temp_store();
    create_library(&store, "rescan-a");
    create_library(&store, "rescan-b");
    let mut music = test_music("rescan", "Tagged title", "rescan-a");
    music.meta.size = 123;
    music.private.last_modified = 42;
    music.private.play_count = 7;
    music.private.play_progress = 321;
    music.private.scrape_status = lianyin_share::structs::music::ScrapeStatus::Completed;
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let persisted_meta = store
        .get_list_music(vec![music.meta.id.clone()])
        .unwrap()
        .remove(0)
        .meta;
    let list = exact_scope_musiclist("rescan-list", ListKind::Collection, false, true);
    insert_exact_scope_musiclist(&store, list, std::slice::from_ref(&music.meta.id));
    store
        .requeue_music_metadata_for_scan(&music.meta.id, Some("rescan-b"))
        .unwrap();
    let updated = store.get_list_music(vec![music.meta.id.clone()]).unwrap().remove(0);
    assert_eq!(updated.meta, persisted_meta);
    assert_eq!(updated.private.play_count, 7);
    assert_eq!(updated.private.play_progress, 321);
    assert_eq!(updated.private.last_modified, 42);
    assert_eq!(updated.private.library_id.as_deref(), Some("rescan-b"));
    assert_eq!(
        updated.private.scrape_status,
        lianyin_share::structs::music::ScrapeStatus::Pending
    );
    assert_eq!(store.get_list_music_ids("rescan-list").unwrap(), vec![music.meta.id]);
}

#[test]
fn music_rescan_index_and_live_lookup_keep_size_and_mtime() {
    // T1: both scan paths return the same persisted file snapshot.
    let (_dir, store) = temp_store();
    create_library(&store, "rescan-index");
    let mut music = test_music("rescan-index", "Title", "rescan-index");
    music.meta.size = 321;
    music.private.last_modified = 42;
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let live = store
        .find_music_scan_entry_by_local_path(Path::new(&music.private.local_path))
        .unwrap()
        .unwrap();
    let index = store.get_music_scan_page(&[music.private.local_path.clone()]).unwrap();
    assert_eq!(live.size, 321);
    assert_eq!(live.last_modified, 42);
    assert_eq!(index.existing.get(&music.private.local_path), Some(&live));
}

#[test]
fn music_rescan_requeue_keeps_in_progress_claim() {
    let (_dir, store) = temp_store();
    create_library(&store, "rescan-busy");
    let mut music = test_music("rescan-busy", "Title", "rescan-busy");
    music.private.scrape_status = lianyin_share::structs::music::ScrapeStatus::InProgress;
    store.batch_insert_music(vec![music.clone()]).unwrap();
    store.requeue_music_metadata_for_scan(&music.meta.id, None).unwrap();
    let updated = store.get_list_music(vec![music.meta.id]).unwrap().remove(0);
    assert_eq!(
        updated.private.scrape_status,
        lianyin_share::structs::music::ScrapeStatus::InProgress
    );
    assert_eq!(updated.private.library_id, None);
}

#[test]
fn music_metadata_refresh_details_use_requested_file() {
    let (_dir, store) = temp_store();
    create_library(&store, "file-detail");
    let main = test_music("main", "Same", "file-detail");
    let alias = test_music("alias", "Same", "file-detail");
    insert_confirmed_duplicate_pair(&store, main.clone(), alias.clone());
    let actual = store.get_music_file_detail(&alias.meta.id).unwrap().unwrap();
    assert_eq!(actual.meta.id, alias.meta.id);
    assert_eq!(actual.private.local_path, "/tmp/alias.mp3");
    assert_eq!(
        store.get_list_music(vec![alias.meta.id]).unwrap()[0].meta.id,
        main.meta.id
    );
}

#[test]
fn music_metadata_refresh_claims_completed_without_reclaiming_busy_file() {
    let (_dir, store) = temp_store();
    create_library(&store, "refresh-claim");
    let mut music = test_music("claim", "Title", "refresh-claim");
    music.private.scrape_status = lianyin_share::structs::music::ScrapeStatus::Completed;
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let observation = store
        .get_music_resource_detail(&lianyin_share::structs::invoke::MusicFileDetailTarget::Music(
            music.meta.id.clone(),
        ))
        .unwrap()
        .unwrap()
        .selected_file()
        .unwrap()
        .observation;
    let task = store.claim_resource_metadata_for_refresh(observation).unwrap().unwrap();
    assert_eq!(task.local_path, "/tmp/claim.mp3");
    assert_eq!(task.music_id, music.meta.id);
    assert!(
        store
            .claim_resource_metadata_for_refresh(observation)
            .unwrap()
            .is_none()
    );
}

// T1: synthetic SQLite rows exercise committed final IDs and Local authority.
#[test]
fn favorite_metadata_refresh_localization_reports_only_changed_remote_rows() {
    let (_dir, store) = temp_store();
    let requested = MusicId::new();
    let resolved = MusicId::new();
    let initial = localization_input(requested.clone(), remote_meta(resolved.clone(), "refresh-old-hash", ""));
    let seeded = store.localize_remote_music_batch("endpoint-a", &[initial]).unwrap();
    assert_eq!(seeded.updated_metas.len(), 1);
    assert_eq!(seeded.updated_metas[0].id, seeded.local_music_ids[0]);
    let local_id = seeded.local_music_ids[0].clone();
    let mut changed = remote_meta(resolved, "refresh-old-hash", "New");
    let input = localization_input(requested, changed.clone());
    let result = store
        .localize_remote_music_batch("endpoint-a", &[input.clone(), input.clone()])
        .unwrap();
    changed.id = local_id.clone();
    assert_eq!(result.local_music_ids, vec![local_id.clone(), local_id.clone()]);
    assert_eq!(result.updated_metas, vec![changed]);
    assert!(
        store
            .localize_remote_music_batch("endpoint-a", &[input.clone()])
            .unwrap()
            .updated_metas
            .is_empty()
    );
    let mut conflicting = input.clone();
    conflicting.meta.title = "Conflicting title".into();
    assert!(
        store
            .localize_remote_music_batch("endpoint-a", &[conflicting])
            .unwrap()
            .updated_metas
            .is_empty()
    );
    assert_eq!(
        store.get_music_file_detail(&local_id).unwrap().unwrap().meta.title,
        "New"
    );
    let mut alias_only = input;
    alias_only.requested_music_id = MusicId::new();
    assert!(
        store
            .localize_remote_music_batch("endpoint-a", &[alias_only])
            .unwrap()
            .updated_metas
            .is_empty()
    );

    create_library(&store, "refresh-local");
    let hit = localization_input(
        MusicId::new(),
        remote_meta(MusicId::new(), "refresh-local-hash", "Remote title"),
    );
    let id = store
        .localize_remote_music_batch("endpoint-a", std::slice::from_ref(&hit))
        .unwrap()
        .local_music_ids[0]
        .clone();
    let local = test_music_with_id("refresh-local", "Local title", "refresh-local", id.clone());
    store.batch_insert_music(vec![local]).unwrap();
    // The generic Local import adopts these descriptions independently. Its
    // origin label does not turn the unknown cover group into an explicit empty.
    let mut expected = store.get_music_file_detail(&id).unwrap().unwrap().meta;
    assert!(expected.cover_hash.is_empty());
    expected.cover_hash = hit.meta.cover_hash.clone();
    let result = store
        .localize_remote_music_batch("endpoint-a", std::slice::from_ref(&hit))
        .unwrap();
    assert_eq!(result.local_music_ids, vec![id.clone()]);
    assert_eq!(result.updated_metas, vec![expected.clone()]);
    assert_eq!(expected.title, "Local title");
    assert_eq!(expected.artist, "artist");
    assert_eq!(expected.album, "album");
    assert_eq!(expected.cover_hash, "remote-cover");
    assert_eq!(store.get_music_file_detail(&id).unwrap().unwrap().meta, expected);
    assert!(
        store
            .localize_remote_music_batch("endpoint-a", &[hit])
            .unwrap()
            .updated_metas
            .is_empty()
    );
}

#[test]
fn music_file_name_migration_backfills_without_audio() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("old.db");
    let key = SecretKey::generate().public();
    let a = MusicId::new();
    let b = MusicId::new();
    let missing = dir.path().join("absent").join("01 - 夜航.flac");
    assert!(!missing.exists());
    let mut conn = Connection::open(&path).unwrap();
    rusqlite_migration::Migrations::new(vec![
        rusqlite_migration::M::up(include_str!("../../../../migrations/001_init_v2.sql")),
        rusqlite_migration::M::up(include_str!(
            "../../../../migrations/002_remote_music_localization_indexes.sql"
        )),
    ])
    .to_latest(&mut conn)
    .unwrap();
    for (id, canonical, origin, local_path) in [
        (a.clone(), None, "Local", missing.to_string_lossy().into_owned()),
        (
            b.clone(),
            Some(a.to_string()),
            "Local",
            dir.path().join("B.flac").to_string_lossy().into_owned(),
        ),
        (MusicId::new(), None, "Remote", "/remote/no-guess.flac".into()),
        (MusicId::new(), None, "Local", "".into()),
    ] {
        conn.execute("INSERT INTO music(id, title, hash, local_path, canonical_id, origin_type, play_count, play_progress) VALUES (?1, 'real title', ?1, ?2, ?3, ?4, 7, 1234)", params![id,local_path,canonical,origin]).unwrap();
    }
    let snapshot = |conn: &Connection| {
        conn.prepare(
            "SELECT id,title,hash,local_path,canonical_id,origin_type,play_count,play_progress FROM music ORDER BY id",
        )
        .unwrap()
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    conn.execute(
        "INSERT INTO music_list(id,kind,name) VALUES ('names-list','collection','Names')",
        [],
    )
    .unwrap();
    let entry = lianyin_share::structs::music::MusicListEntryId::new();
    conn.execute(
        "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES (?1,'names-list',?2,4)",
        params![entry, b],
    )
    .unwrap();
    let before = snapshot(&conn);
    drop(conn);
    for _ in 0..2 {
        let store = SqliteStore::new(&path, key).unwrap();
        let conn = store.conn.lock().unwrap();
        assert_eq!(snapshot(&conn), before);
        let member: (String, i64) = conn
            .query_row(
                "SELECT music_id,sort_order FROM list_music WHERE entry_id=?1",
                params![entry],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(member, (b.to_string(), 4));
        assert!(
            SqliteStore::table_has_column(&conn, "music", "file_name").unwrap(),
            "upgrade must add file_name"
        );
        let name: String = conn
            .query_row("SELECT file_name FROM music WHERE id=?1", params![a], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "01 - 夜航.flac");
        let name: String = conn
            .query_row("SELECT file_name FROM music WHERE id=?1", params![b], |r| r.get(0))
            .unwrap();
        assert_eq!(name, "B.flac");
        let guessed: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM music WHERE (origin_type='Remote' OR local_path='') AND file_name<>''",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(guessed, 0);
    }
    // Migration fault fixture: an AFTER trigger fails after a row write; backfill must roll back.
    let conn = Connection::open(&path).unwrap();
    conn.execute("UPDATE music SET file_name=''", []).unwrap();
    conn.execute_batch("CREATE TRIGGER reject_names AFTER UPDATE OF file_name ON music BEGIN SELECT RAISE(FAIL,'synthetic name failure'); END;").unwrap();
    assert!(SqliteStore::new(&path, key).is_err());
    let filled: i64 = conn
        .query_row("SELECT COUNT(*) FROM music WHERE file_name<>''", [], |r| r.get(0))
        .unwrap();
    assert_eq!(filled, 0);
    conn.execute_batch("DROP TRIGGER reject_names").unwrap();
    drop(conn);
    let store = SqliteStore::new(&path, key).unwrap();
    assert_eq!(
        store.get_music_file_detail(&a).unwrap().unwrap().meta.file_name,
        "01 - 夜航.flac"
    );
}

#[test]
fn music_file_name_localization_and_finalize_preserve_source_name() {
    let (dir, store) = temp_store();
    let remote_id = MusicId::new();
    let mut meta = MusicMeta {
        id: remote_id.clone(),
        hash: "file-name-hash".into(),
        file_name: "source.flac".into(),
        ..Default::default()
    };
    let input = |meta: MusicMeta| RemoteMusicLocalizationInput {
        requested_music_id: remote_id.clone(),
        resolved_music_id: remote_id.clone(),
        meta,
    };
    let local_id = store
        .localize_remote_music_batch("endpoint", &[input(meta.clone())])
        .unwrap()
        .local_music_ids
        .remove(0);
    assert_eq!(
        store.get_music_file_detail(&local_id).unwrap().unwrap().meta.file_name,
        "source.flac"
    );
    meta.file_name = "renamed.flac".into();
    let changed = store
        .localize_remote_music_batch("endpoint", &[input(meta.clone())])
        .unwrap();
    assert!(
        changed.updated_metas.is_empty(),
        "an adopted source filename is retained"
    );
    meta.title = "remote tag".into();
    let changed = store
        .localize_remote_music_batch("endpoint", &[input(meta.clone())])
        .unwrap();
    assert_eq!(changed.updated_metas[0].file_name, "source.flac");
    assert_eq!(changed.updated_metas[0].title, "remote tag");
    meta.file_name.clear();
    assert!(
        store
            .localize_remote_music_batch("endpoint", &[input(meta.clone())])
            .unwrap()
            .updated_metas
            .is_empty()
    );
    store
        .create_library(&Library::new("solidified-names".into(), dir.path()).unwrap())
        .unwrap();
    let path = dir.path().join("cache-hash.wav");
    std::fs::write(&path, []).unwrap();
    store
        .register_acquired_music_resource(&AcquiredMusicResourceInput {
            music_id: local_id.clone(),
            library_id: Some("solidified-names".into()),
            retention: lianyin_share::structs::resource::ResourceRetention::Solidified,
            content_key: FileContentKey::from_blake3_hex(blake3::hash(&[]).to_hex().as_str()).unwrap(),
            local_path: path.to_string_lossy().into_owned(),
            file_version: lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap())
                .unwrap(),
        })
        .unwrap();
    let mut scraped = store.get_music_file_detail(&local_id).unwrap().unwrap();
    // A remote catalog row does not project a private resource path. Bind the
    // extraction input to the synthetic resource registered above explicitly.
    scraped.private.local_path = lianyin_share::normalize_path(&path);
    scraped.private.library_id = Some("solidified-names".into());
    scraped.meta.file_name = "cache-hash.wav".into();
    scraped.meta.title.clear();
    let observation = store
        .observe_local_resource(
            &scraped,
            lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap(),
        )
        .unwrap();
    let task = store.claim_resource_metadata_for_refresh(observation).unwrap().unwrap();
    assert!(store.commit_resource_metadata(&task, &scraped).unwrap().is_some());
    assert!(store.finish_resource_metadata(&task, true).unwrap());
    let persisted = store.get_music_file_detail(&local_id).unwrap().unwrap();
    assert_eq!(persisted.meta.file_name, "source.flac");
    assert_eq!(persisted.meta.title, "remote tag");
    // An acquired copy does not change this source's filename maintenance.
    let mut second = Music::default();
    second.meta.id = MusicId::new();
    second.meta.hash = meta.hash.clone();
    second.meta.file_name = "second-source.flac".into();
    second.private.origin = MusicOrigin::Remote { endpoints: vec![] };
    store.batch_insert_music(vec![second.clone()]).unwrap();
    let second_path = dir.path().join("other-cache.wav");
    std::fs::write(&second_path, [1]).unwrap();
    store
        .register_acquired_music_resource(&AcquiredMusicResourceInput {
            music_id: second.meta.id.clone(),
            library_id: Some("solidified-names".into()),
            retention: lianyin_share::structs::resource::ResourceRetention::Solidified,
            content_key: FileContentKey::from_blake3_hex(blake3::hash(&[1]).to_hex().as_str()).unwrap(),
            local_path: lianyin_share::normalize_path(&second_path),
            file_version: lianyin_media::file_identity::resource_file_version(
                &std::fs::metadata(&second_path).unwrap(),
            )
            .unwrap(),
        })
        .unwrap();
    assert_eq!(
        store
            .get_music_file_detail(&second.meta.id)
            .unwrap()
            .unwrap()
            .meta
            .file_name,
        "second-source.flac"
    );
    assert_eq!(
        store.get_music_file_detail(&local_id).unwrap().unwrap().meta.file_name,
        "source.flac"
    );
    meta.file_name = "remote replacement.flac".into();
    let changed = store.localize_remote_music_batch("endpoint", &[input(meta)]).unwrap();
    assert!(changed.updated_metas.is_empty());
    assert_eq!(
        store.get_music_file_detail(&local_id).unwrap().unwrap().meta.file_name,
        "source.flac"
    );
}

#[test]
fn music_file_name_metadata_updates_preserve_each_exact_file() {
    // T1: known source names survive a tag write, including another catalog
    // with the same legacy fingerprint. No content identity is inferred.
    for conflict in [None, Some("Local"), Some("Remote")] {
        let (_dir, store) = temp_store();
        create_library(&store, "names");
        let mut file = test_music("file", "old title", "names");
        file.meta.file_name = "source.flac".into();
        store.batch_insert_music(vec![file.clone()]).unwrap();
        if let Some(origin) = conflict {
            let mut canonical = test_music("canonical", "canonical title", "names");
            canonical.meta.hash = "new-hash".into();
            canonical.meta.file_name = "canonical.flac".into();
            if origin == "Remote" {
                canonical.private.origin = MusicOrigin::Remote { endpoints: vec![] };
            }
            store.batch_insert_music(vec![canonical]).unwrap();
        }
        file.meta.hash = "new-hash".into();
        file.meta.title.clear();
        file.meta.file_name = "generated-cache.wav".into();
        store.update_music_metadata(&file).unwrap();
        let current = store.get_music_file_detail(&file.meta.id).unwrap().unwrap();
        assert_eq!(current.meta.file_name, "source.flac");
        assert!(current.meta.title.is_empty());
        assert!(current.private.canonical_id.is_none());
        assert_eq!(store.resolve_music_id(&file.meta.id).unwrap(), Some(file.meta.id));
    }
    let (_dir, store) = temp_store();
    create_library(&store, "names");
    let mut file = test_music("native", "", "names");
    file.private.local_path = "/synthetic/native.flac".into();
    store.batch_insert_music(vec![file.clone()]).unwrap();
    assert_eq!(
        store
            .get_music_file_detail(&file.meta.id)
            .unwrap()
            .unwrap()
            .meta
            .file_name,
        "native.flac"
    );
    file.meta.file_name = "new-parser-name.wav".into();
    store.batch_insert_music(vec![file.clone()]).unwrap();
    assert_eq!(
        store
            .get_music_file_detail(&file.meta.id)
            .unwrap()
            .unwrap()
            .meta
            .file_name,
        "native.flac"
    );
}

#[test]
fn scan_batch_constraint_failure_rolls_back_all_rows_and_keeps_store_usable() {
    // T1: a real SQLite foreign key violation protects the scan batch transaction.
    // No fault-only production API or mock persistence is needed.
    let (_dir, store) = temp_store();
    create_library(&store, "scan-batch");
    let first = test_music("scan-batch-one", "firsttoken", "scan-batch");
    let mut second = test_music("scan-batch-two", "secondtoken", "scan-batch");
    second.private.library_id = Some("missing-scan-library".into());

    assert!(store.batch_insert_music(vec![first.clone(), second.clone()]).is_err());
    assert!(store.get_all_music_ids().unwrap().is_empty());
    assert!(store.search_musics("firsttoken", 0, 10).unwrap().items.is_empty());

    second.private.library_id = Some("scan-batch".into());
    store.batch_insert_music(vec![first, second]).unwrap();
    assert_eq!(store.get_all_music_ids().unwrap().len(), 2);
    assert_eq!(store.search_musics("firsttoken", 0, 10).unwrap().items.len(), 1);
}

// Read the same object-scoped cover projection consumed by catalog views.
fn catalog_avatar(store: &SqliteStore, artist: &str) -> anyhow::Result<String> {
    let conn = store.conn.lock().unwrap();
    let scope = lianyin_share::structs::query::CatalogViewScope {
        personal: false,
        has_file: false,
        ..Default::default()
    };
    let page = super::super::catalog::query::artists(
        &conn,
        &scope,
        false,
        Some(artist),
        None,
        0,
        100,
        &ArtistSortField::Name,
        &SortOrder::Asc,
    )?;
    Ok(page
        .items
        .into_iter()
        .find(|item| item.artist == artist)
        .map(|item| item.avatar_cover_hash)
        .unwrap_or_default())
}
