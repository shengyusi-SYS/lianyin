#![cfg(test)]

use iroh::SecretKey;
use lianyin_share::structs::{
    invoke::ParentFilter,
    library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    music::{Music, MusicId, MusicMeta, MusicPrivate, ScrapeStatus},
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    sharing::{ContentSource, MusicOrigin, RemoteSource, SharedContentMode},
};
use tempfile::TempDir;
use uuid::Uuid;

use super::SqliteStore;
use crate::db::RemoveLibraryStoreOutcome;

fn store() -> (SqliteStore, TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("library-remove.db"), SecretKey::generate().public()).unwrap();
    (store, dir)
}

#[test]
fn library_remove_subscription_admission_keeps_preferences_and_captures_upstream() {
    // T1: actual SQLite admission/removal transactions, with independent IDs and
    // saved preference values as the expected result. No remote protocol mock.
    let (store, _dir) = store();
    let mut first = library("first-subscription", None, 0, false);
    first.private.source = Some(ContentSource {
        origin_endpoint_id: "source-device".into(),
        origin_id: "selected-child".into(),
        mode: SharedContentMode::Favorited,
        auto_update: false,
        ..Default::default()
    });
    assert!(store.create_or_get_subscribed_library(&first).unwrap().1);
    let mut racing = first.clone();
    racing.meta.id = "second-caller".into();
    racing.meta.name = "changed remote name".into();
    racing.private.source.as_mut().unwrap().auto_update = true;
    let (existing, created) = store.create_or_get_subscribed_library(&racing).unwrap();
    assert!(!created);
    assert_eq!(existing.meta.id, "first-subscription");
    assert_eq!(existing.meta.name, "first-subscription");
    assert!(!existing.private.source.as_ref().unwrap().auto_update);
    assert!(
        store
            .get_list_library(
                Some(vec!["second-caller".into()]),
                &lianyin_share::structs::invoke::ParentFilter::Any
            )
            .unwrap()
            .is_empty()
    );
    let RemoveLibraryStoreOutcome::Removed(commit) = store.remove_library_subtree_tx("first-subscription").unwrap()
    else {
        panic!("subscription removal rejected")
    };
    assert_eq!(
        commit.upstream_subscriptions,
        vec![crate::db::RemovedLibrarySubscription {
            endpoint_id: "source-device".into(),
            library_id: "selected-child".into(),
        }]
    );
    assert!(
        store
            .find_subscribed_library("source-device", "selected-child")
            .unwrap()
            .is_none()
    );
}

fn library(id: &str, parent_id: Option<&str>, children_count: u64, is_scanning: bool) -> Library {
    Library {
        meta: LibraryMeta {
            id: id.to_string(),
            path: format!("/fixture/{id}"),
            name: id.to_string(),
            cover_hash: String::new(),
        },
        stats: LibraryStats {
            children_count,
            ..Default::default()
        },
        private: LibraryPrivate {
            scan_policy: Default::default(),
            external: None,
            enabled: true,
            shared: false,
            is_scanning,
            scrape_ready: !is_scanning,
            last_scanned: None,
            source: None,
            is_default: false,
        },
        parent_id: parent_id.map(str::to_string),
    }
}

fn music(label: &str, library_id: &str) -> Music {
    Music {
        meta: MusicMeta {
            id: MusicId::from(Uuid::now_v7()),
            hash: format!("hash-{label}"),
            title: label.to_string(),
            artist: "artist".to_string(),
            artists: vec!["artist".to_string()],
            album: "album".to_string(),
            album_artist: "artist".to_string(),
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        detail: Default::default(),
        private: MusicPrivate {
            local_path: format!("/fixture/{library_id}/{label}.mp3"),
            library_id: Some(library_id.to_string()),
            scrape_status: ScrapeStatus::Completed,
            ..Default::default()
        },
    }
}

fn list(id: &str, kind: ListKind) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind,
        name: id.to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        is_visible: true,
        ..Default::default()
    }
}

fn count(store: &SqliteStore, sql: &str) -> i64 {
    store.conn.lock().unwrap().query_row(sql, [], |row| row.get(0)).unwrap()
}

fn root_child_fixture(store: &SqliteStore) -> (MusicId, MusicId) {
    store.create_library(&library("root", None, 2, false)).unwrap();
    store.create_library(&library("child", Some("root"), 1, false)).unwrap();
    store
        .create_library(&library("grandchild", Some("child"), 0, false))
        .unwrap();
    store
        .create_library(&library("sibling", Some("root"), 0, false))
        .unwrap();
    let target = music("target", "grandchild");
    let sibling = music("sibling", "sibling");
    let ids = (target.meta.id.clone(), sibling.meta.id.clone());
    store.batch_insert_music(vec![target, sibling]).unwrap();
    ids
}

fn confirm_same_catalog(
    store: &SqliteStore,
    musics: &[&Music],
) -> Vec<lianyin_share::structs::resource::ResourceObservation> {
    // T1 supplies a complete key at the DB boundary; actual hash I/O has its
    // own media/worker tests. Here the two positions remain distinct instances.
    let key = lianyin_share::structs::resource::FileContentKey::from_blake3_hex(&"9".repeat(64)).unwrap();
    musics.iter().map(|music| {
        let expected_path = lianyin_share::normalize_path_string(&music.private.local_path);
        let observation = store.resolve_music_resources(&music.meta.id).unwrap().into_iter()
            .find(|candidate| matches!(&candidate.locator, lianyin_share::structs::resource::ResourceLocator::LocalFile { path } if path == &expected_path))
            .unwrap().observation.unwrap();
        store.confirm_resource_content(observation, &key).unwrap();
        observation
    }).collect()
}

#[test]
fn catalog_resource_library_unfavorite_keeps_adopted_catalog_references_and_instances() {
    let (store, _dir) = store();
    store.create_library(&library("target", None, 0, false)).unwrap();
    store.create_library(&library("outside", None, 0, false)).unwrap();
    let mut first = music("adopted", "target");
    first.meta.cover_hash = "user-cover".into();
    first.private.origin = MusicOrigin::Remote {
        endpoints: vec![RemoteSource {
            endpoint_id: "synthetic-peer".into(),
            remote_id: MusicId::new(),
        }],
    };
    let second = music("copy", "outside");
    store.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    confirm_same_catalog(&store, &[&first, &second]);
    let collection = list("retained-adoption", ListKind::Collection);
    store.create_music_list(&collection).unwrap();
    store
        .list_music_append(
            &collection.id,
            &[first.meta.id.clone(), second.meta.id.clone(), first.meta.id.clone()],
        )
        .unwrap();
    let entries = store.get_list_entry_ids(&collection.id).unwrap();
    let revision = store.get_musiclist_revision(&collection.id).unwrap();

    // This storage operation is used by UnfavoriteLibrary, not the explicit
    // DeleteMetadataAndPlaylistEntries action.
    store.delete_library("target".into()).unwrap();
    assert!(
        store
            .get_list_library(Some(vec!["target".into()]), &ParentFilter::Any)
            .unwrap()
            .is_empty()
    );
    assert_eq!(store.get_all_music_ids().unwrap(), vec![first.meta.id.clone()]);
    assert_eq!(store.get_list_entry_ids(&collection.id).unwrap(), entries);
    assert_eq!(store.get_musiclist_revision(&collection.id).unwrap(), revision);
    assert_eq!(
        store.get_list_music(vec![first.meta.id.clone()]).unwrap()[0]
            .meta
            .cover_hash,
        "user-cover"
    );
    assert_eq!(
        store.get_library_music_ids("outside").unwrap(),
        vec![first.meta.id.clone()]
    );
    let candidates = store.resolve_music_resources(&first.meta.id).unwrap();
    assert_eq!(candidates.len(), 2);
    assert_eq!(
        candidates
            .iter()
            .filter(|candidate| matches!(
                &candidate.locator,
                lianyin_share::structs::resource::ResourceLocator::LocalFile { .. }
            ))
            .count(),
        1
    );
    let conn = store.conn.lock().unwrap();
    assert!(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM music_resource_instance WHERE music_id=?1 AND local_path=?2 AND content_digest=?3 AND source_retired=1 AND availability='unavailable')",
        rusqlite::params![first.meta.id, first.private.local_path, "9".repeat(64)],
        |row| row.get::<_, bool>(0),
    ).unwrap(), "removing the source keeps its position and complete key without advertising it");
    drop(conn);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM music_remote_alias"), 1);
    assert_eq!(
        count(
            &store,
            "SELECT COUNT(*) FROM music_resource_instance WHERE library_id IS NULL"
        ),
        1
    );
}

#[test]
fn remove_library_store_detaches_current_subtree_without_touching_lists() {
    let (store, _dir) = store();
    let (target, _) = root_child_fixture(&store);
    let collection = list("collection", ListKind::Collection);
    store.create_music_list(&collection).unwrap();
    store
        .list_music_append(&collection.id, &[target.clone(), target.clone()])
        .unwrap();
    let before = store.get_music_list(&collection.id).unwrap().unwrap();
    let before_entry_ids = store.get_list_entry_ids(&collection.id).unwrap();
    let before_music_ids = store.get_list_music_ids(&collection.id).unwrap();
    let before_revision = store.get_musiclist_revision(&collection.id).unwrap();
    let mut before_music = store.get_list_music(vec![target.clone()]).unwrap().remove(0);
    before_music.detail.comment = "keep-detail".into();
    before_music.private.local_path = "/fixture/grandchild/keep-path.mp3".into();
    store.batch_insert_music(vec![before_music.clone()]).unwrap();
    store
        .conn
        .lock()
        .unwrap()
        // T1 fixture seeds the cold lyrics row to verify retention in the real delete transaction.
        .execute("INSERT INTO music_lyrics (music_id) VALUES (?1)", [&target])
        .unwrap();

    let outcome = store.remove_library_subtree_tx("child").unwrap();

    assert!(matches!(outcome, RemoveLibraryStoreOutcome::Removed(_)));
    assert_eq!(count(&store, "SELECT COUNT(*) FROM music"), 2);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM list_music"), 2);
    assert_eq!(store.get_music_list(&collection.id).unwrap().unwrap(), before);
    assert_eq!(store.get_list_entry_ids(&collection.id).unwrap(), before_entry_ids);
    assert_eq!(store.get_list_music_ids(&collection.id).unwrap(), before_music_ids);
    assert_eq!(store.get_musiclist_revision(&collection.id).unwrap(), before_revision);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM music_lyrics"), 1);
    let kept = store.get_list_music(vec![target.clone()]).unwrap().remove(0);
    assert_eq!(kept.meta, before_music.meta);
    assert_eq!(kept.detail, before_music.detail);
    assert_eq!(kept.private.local_path, before_music.private.local_path);
    assert_eq!(kept.private.origin, before_music.private.origin);
    assert_eq!(kept.private.play_count, before_music.private.play_count);
    let conn = store.conn.lock().unwrap();
    let owner: Option<String> = conn
        .query_row("SELECT library_id FROM music WHERE id = ?1", [&target], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(owner, None);
}

#[test]
fn remove_library_store_child_target_preserves_root_parent_and_sibling() {
    let (store, _dir) = store();
    root_child_fixture(&store);
    store.remove_library_subtree_tx("child").unwrap();
    let libraries = store.get_list_library(None, &ParentFilter::Any).unwrap();
    assert_eq!(
        libraries.iter().map(|item| item.meta.id.as_str()).collect::<Vec<_>>(),
        ["root", "sibling"]
    );
    assert_eq!(
        libraries
            .iter()
            .find(|item| item.meta.id == "root")
            .unwrap()
            .stats
            .children_count,
        1
    );
}

#[test]
fn remove_library_store_rejects_missing_and_owning_root_busy_without_writes() {
    let (store, _dir) = store();
    store.create_library(&library("root", None, 1, true)).unwrap();
    store.create_library(&library("child", Some("root"), 0, false)).unwrap();
    assert_eq!(
        store.remove_library_subtree_tx("missing").unwrap(),
        RemoveLibraryStoreOutcome::NotFound
    );
    assert_eq!(
        store.remove_library_subtree_tx("child").unwrap(),
        RemoveLibraryStoreOutcome::RootBusy
    );
    assert_eq!(count(&store, "SELECT COUNT(*) FROM library"), 2);
}

#[test]
fn remove_library_store_rejects_unfinished_root_scrape_without_writes() {
    let (store, _dir) = store();
    store.create_library(&library("root", None, 1, false)).unwrap();
    store.create_library(&library("child", Some("root"), 0, false)).unwrap();
    let mut pending = music("pending", "child");
    pending.private.scrape_status = ScrapeStatus::Pending;
    store.batch_insert_music(vec![pending]).unwrap();

    assert_eq!(
        store.remove_library_subtree_tx("child").unwrap(),
        RemoveLibraryStoreOutcome::RootBusy
    );
    assert_eq!(count(&store, "SELECT COUNT(*) FROM library"), 2);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM music"), 1);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM list_music"), 0);
}

#[test]
fn library_subscription_removal_freezes_subtree_and_preserves_other_targets() {
    let (store, _dir) = store();
    let (target, _) = root_child_fixture(&store);
    store
        .update_library("root".into(), |mut library| {
            library.private.shared = true;
            Ok(library)
        })
        .unwrap();
    for (id, peer) in [
        ("child", "peer-a"),
        ("child", "peer-a"),
        ("grandchild", "peer-b"),
        ("sibling", "peer-c"),
    ] {
        store.subscribe_shared_library_tx(id, peer).unwrap();
    }
    store.add_subscriber("musiclist", "child", "peer-a").unwrap();
    let queue = list("retained-queue", ListKind::Queue);
    store.create_music_list(&queue).unwrap();
    store
        .list_music_append(&queue.id, &[target.clone(), target.clone()])
        .unwrap();
    let before_entries = store.get_list_entry_ids(&queue.id).unwrap();
    store
        .upsert_queue_playback_state(&lianyin_share::structs::player_state::QueuePlaybackState {
            queue_id: queue.id.clone(),
            current_entry_id: Some(before_entries[1].clone()),
            last_entry_id: Some(before_entries[0].clone()),
            ..Default::default()
        })
        .unwrap();
    let before_state = store.get_queue_playback_state(&queue.id).unwrap();
    let RemoveLibraryStoreOutcome::Removed(commit) = store.remove_library_subtree_tx("child").unwrap() else {
        panic!("removed")
    };
    assert_eq!(commit.deleted_library_ids, ["child", "grandchild"]);
    assert_eq!(commit.subscriber_notifications.len(), 2);
    assert_eq!(commit.subscriber_notifications[0].library_id, "child");
    assert_eq!(
        commit.subscriber_notifications[0].subscriber_endpoint_ids,
        vec!["peer-a"]
    );
    assert_eq!(commit.subscriber_notifications[1].library_id, "grandchild");
    assert_eq!(
        commit.subscriber_notifications[1].subscriber_endpoint_ids,
        vec!["peer-b"]
    );
    assert!(store.get_subscribers("library", "child").unwrap().is_empty());
    assert!(store.get_subscribers("library", "grandchild").unwrap().is_empty());
    assert_eq!(store.get_subscribers("library", "sibling").unwrap(), vec!["peer-c"]);
    assert_eq!(store.get_subscribers("musiclist", "child").unwrap(), vec!["peer-a"]);
    assert!(matches!(
        store.subscribe_shared_library_tx("child", "late"),
        Err(crate::db::LibrarySubscribeError::NotSubscribable)
    ));
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), before_entries);
    assert_eq!(store.get_queue_playback_state(&queue.id).unwrap(), before_state);
    assert_eq!(store.get_list_music(vec![target]).unwrap().len(), 1);
}

#[test]
fn library_subscription_removal_failure_rolls_back_library_and_recipients() {
    let (store, _dir) = store();
    root_child_fixture(&store);
    store
        .update_library("root".into(), |mut library| {
            library.private.shared = true;
            Ok(library)
        })
        .unwrap();
    store.subscribe_shared_library_tx("child", "peer-a").unwrap();
    // Failure after subscriber DELETE proves that the same transaction restores both facts.
    store.conn.lock().unwrap().execute_batch("CREATE TEMP TRIGGER fail_remove BEFORE DELETE ON library BEGIN SELECT RAISE(ABORT, 'fixture failure'); END;").unwrap();
    assert!(store.remove_library_subtree_tx("child").is_err());
    assert_eq!(store.get_subscribers("library", "child").unwrap(), vec!["peer-a"]);
    assert_eq!(count(&store, "SELECT COUNT(*) FROM library"), 4);
    store
        .conn
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_remove;")
        .unwrap();
    let commit = store.delete_library("child".into()).unwrap();
    assert_eq!(
        commit.subscriber_notifications[0].subscriber_endpoint_ids,
        vec!["peer-a"]
    );
    assert!(store.get_subscribers("library", "child").unwrap().is_empty());
}
