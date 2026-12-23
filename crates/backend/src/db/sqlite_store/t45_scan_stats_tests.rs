#![cfg(test)]

use tempfile::TempDir;

use iroh::SecretKey;
use lianyin_share::structs::{
    library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    music::{Music, MusicId, MusicMeta, MusicPrivate, ScrapeStatus},
};
use uuid::Uuid;

use super::SqliteStore;

fn tmp_store() -> (TempDir, SqliteStore) {
    let temp_dir = tempfile::tempdir().unwrap();
    let db_path = temp_dir.path().join("lianyin.db");
    let auth_public_key = SecretKey::generate().public();
    let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
    (temp_dir, store)
}

fn mk_library(id: &str, parent_id: Option<&str>, is_scanning: bool) -> Library {
    Library {
        meta: LibraryMeta {
            id: id.to_string(),
            path: format!("/tmp/{id}"),
            name: id.to_string(),
            cover_hash: String::new(),
        },
        stats: LibraryStats::default(),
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
        parent_id: parent_id.map(ToOwned::to_owned),
    }
}

fn mk_music(id: &str, library_id: &str, status: ScrapeStatus) -> Music {
    Music {
        meta: MusicMeta {
            id: MusicId::from(Uuid::now_v7()),
            hash: format!("hash-{id}"),
            title: id.to_string(),
            artist: "artist".to_string(),
            album: "album".to_string(),
            album_artist: "artist".to_string(),
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        detail: Default::default(),
        private: MusicPrivate {
            local_path: format!("/tmp/{library_id}/{id}.mp3"),
            library_id: Some(library_id.to_string()),
            scrape_status: status,
            ..Default::default()
        },
    }
}

fn seed_library_tree(store: &SqliteStore) {
    store.create_library(&mk_library("root", None, false)).unwrap();
    store.create_library(&mk_library("child", Some("root"), false)).unwrap();
    store.create_library(&mk_library("other-root", None, false)).unwrap();
}

#[test]
fn t45_scan_stats_busy_root_when_is_scanning_true() {
    let (dir, store) = tmp_store();
    store.create_library(&mk_library("root", None, true)).unwrap();

    let busy_root_ids = store.list_busy_root_library_ids().unwrap();

    assert_eq!(busy_root_ids, vec!["root".to_string()]);
    assert!(!store.has_scannable_root_library().unwrap());

    drop(store);
    dir.close().unwrap();
}

#[test]
fn t45_scan_stats_busy_root_when_recursive_unfinished_scrape_exists() {
    let (dir, store) = tmp_store();
    seed_library_tree(&store);
    store
        .batch_insert_music(vec![
            mk_music("root-done", "root", ScrapeStatus::Completed),
            mk_music("child-pending", "child", ScrapeStatus::Pending),
        ])
        .unwrap();

    let busy_root_ids = store.list_busy_root_library_ids().unwrap();

    assert!(store.root_has_unfinished_scrape("root").unwrap());
    assert_eq!(busy_root_ids, vec!["root".to_string()]);
    assert!(store.has_scannable_root_library().unwrap());

    drop(store);
    dir.close().unwrap();
}

#[test]
fn t45_scan_stats_aggregate_total_direct_completed_failed_for_root() {
    let (dir, store) = tmp_store();
    seed_library_tree(&store);
    store
        .batch_insert_music(vec![
            mk_music("root-completed", "root", ScrapeStatus::Completed),
            mk_music("root-failed", "root", ScrapeStatus::Failed("boom".to_string())),
            mk_music("child-completed", "child", ScrapeStatus::Completed),
            mk_music("child-pending", "child", ScrapeStatus::Pending),
            mk_music("other-completed", "other-root", ScrapeStatus::Completed),
        ])
        .unwrap();

    let snapshot = store.get_root_scrape_stats("root").unwrap();

    assert_eq!(snapshot.root_library_id, "root");
    assert_eq!(snapshot.total_count, 4);
    assert_eq!(snapshot.direct_count, 2);
    assert_eq!(snapshot.completed_count, 2);
    assert_eq!(snapshot.failed_count, 1);
    assert_eq!(snapshot.unfinished_count, 1);

    drop(store);
    dir.close().unwrap();
}

#[test]
fn t45_scan_stats_recovery_pending_keeps_root_non_scannable() {
    let (dir, store) = tmp_store();
    store.create_library(&mk_library("root", None, true)).unwrap();
    store.create_library(&mk_library("child", Some("root"), false)).unwrap();
    store
        .batch_insert_music(vec![mk_music("child-pending", "child", ScrapeStatus::Pending)])
        .unwrap();

    store.reset_stale_scanning_libraries().unwrap();

    let root = store
        .get_list_library(
            Some(vec!["root".to_string()]),
            &lianyin_share::structs::invoke::ParentFilter::Any,
        )
        .unwrap()
        .pop()
        .unwrap();
    let busy_root_ids = store.list_busy_root_library_ids().unwrap();

    assert!(!root.private.is_scanning);
    assert!(store.root_has_unfinished_scrape("root").unwrap());
    assert_eq!(busy_root_ids, vec!["root".to_string()]);
    assert!(!store.has_scannable_root_library().unwrap());

    drop(store);
    dir.close().unwrap();
}

#[test]
fn t73_rescan_reset_failed_only_for_target_root_subtree() {
    let (dir, store) = tmp_store();
    seed_library_tree(&store);
    store
        .create_library(&mk_library("other-child", Some("other-root"), false))
        .unwrap();
    store
        .batch_insert_music(vec![
            mk_music("root-failed", "root", ScrapeStatus::Failed("boom".to_string())),
            mk_music("child-failed", "child", ScrapeStatus::Failed("boom".to_string())),
            mk_music(
                "other-root-failed",
                "other-root",
                ScrapeStatus::Failed("boom".to_string()),
            ),
            mk_music(
                "other-child-failed",
                "other-child",
                ScrapeStatus::Failed("boom".to_string()),
            ),
            mk_music("root-completed", "root", ScrapeStatus::Completed),
        ])
        .unwrap();

    let changed = store.reset_failed_scrape_status_in_root("root").unwrap();
    let root_stats = store.get_root_scrape_stats("root").unwrap();
    let other_root_stats = store.get_root_scrape_stats("other-root").unwrap();

    assert_eq!(changed.len(), 2);
    assert_eq!(root_stats.failed_count, 0);
    assert_eq!(root_stats.unfinished_count, 2);
    assert_eq!(other_root_stats.failed_count, 2);
    assert_eq!(other_root_stats.unfinished_count, 0);

    drop(store);
    dir.close().unwrap();
}
