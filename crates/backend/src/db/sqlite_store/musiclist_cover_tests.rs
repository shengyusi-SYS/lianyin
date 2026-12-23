#![cfg(test)]

use chrono::Utc;
use iroh::SecretKey;
use lianyin_share::structs::{
    library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    music::{Music, MusicId, MusicMeta, MusicPrivate, ScrapeStatus},
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    sharing::{ContentSource, SharedContentMode},
};
use tempfile::TempDir;
use uuid::Uuid;

use crate::db::{AppDb, default_favorites_musiclist_id};

use super::SqliteStore;

struct StoreFixture {
    // Keep the store before the TempDir so SQLite handles are dropped first.
    store: SqliteStore,
    _temp_dir: TempDir,
}

fn tmp_store() -> StoreFixture {
    let temp_dir = tempfile::tempdir().expect("isolated music-list cover directory");
    let db_path = temp_dir.path().join("lianyin.db");
    let auth_public_key = SecretKey::generate().public();
    let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
    StoreFixture {
        store,
        _temp_dir: temp_dir,
    }
}

fn mk_library(id: &str) -> Library {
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
            is_scanning: false,
            scrape_ready: true,
            last_scanned: None,
            source: None,
            is_default: false,
        },
        parent_id: None,
    }
}

fn mk_music(id: &str, library_id: &str, album_cover_hash: &str, cover_hash: &str) -> Music {
    Music {
        meta: MusicMeta {
            id: MusicId::from(Uuid::now_v7()),
            hash: format!("hash-{id}"),
            title: id.to_string(),
            artist: "artist".to_string(),
            artists: vec!["artist".to_string()],
            album: format!("album-{id}"),
            album_artist: "artist".to_string(),
            album_cover_hash: album_cover_hash.to_string(),
            cover_hash: cover_hash.to_string(),
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        detail: Default::default(),
        private: MusicPrivate {
            local_path: format!("/tmp/{library_id}/{id}.mp3"),
            library_id: Some(library_id.to_string()),
            scrape_status: ScrapeStatus::Completed,
            ..Default::default()
        },
    }
}

fn mk_collection(id: &str, cover: &str) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind: ListKind::Collection,
        name: format!("collection-{id}"),
        cover: cover.to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        is_visible: true,
        ..Default::default()
    }
}

fn mk_liked_music(id: &str, album_cover_hash: &str, cover_hash: &str) -> Music {
    Music {
        meta: MusicMeta {
            id: MusicId::from(Uuid::now_v7()),
            hash: format!("hash-{id}"),
            title: id.to_string(),
            album_cover_hash: album_cover_hash.to_string(),
            cover_hash: cover_hash.to_string(),
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        ..Default::default()
    }
}

struct AppDbFixture {
    // Keep the AppDb/SQLite handles before TempDir so the database closes first.
    db: AppDb,
    _temp_dir: TempDir,
}

fn like_test_db() -> AppDbFixture {
    let temp_dir = tempfile::tempdir().expect("isolated liked cover directory");
    let db = AppDb::new_for_test(temp_dir.path()).expect("initialize isolated liked cover database");
    AppDbFixture {
        db,
        _temp_dir: temp_dir,
    }
}

#[test]
fn collection_resolved_cover_prefers_explicit_cover_then_first_track_cover() {
    let fixture = tmp_store();
    let store = &fixture.store;
    store.create_library(&mk_library("lib")).unwrap();
    let track = mk_music("track-a", "lib", "ALBUM-COVER", "TRACK-COVER");
    let track_id = track.meta.id.clone();
    store.batch_insert_music(vec![track]).unwrap();

    let mut collection = mk_collection("collection-a", "EXPLICIT-COVER");
    store.create_music_list(&collection).unwrap();
    store
        .list_music_replace_all(&collection.id, &[track_id.clone()])
        .unwrap();

    let display = store.get_music_list_display_meta(&collection.id).unwrap().unwrap();
    assert_eq!(display.resolved_cover_hash, "EXPLICIT-COVER");

    collection.cover.clear();
    store.update_music_list(&collection).unwrap();

    let derived = store.get_music_list_display_meta(&collection.id).unwrap().unwrap();
    assert_eq!(derived.resolved_cover_hash, "ALBUM-COVER");
}

#[test]
fn collection_resolved_cover_does_not_scan_past_first_track() {
    let fixture = tmp_store();
    let store = &fixture.store;
    store.create_library(&mk_library("lib")).unwrap();
    let first = mk_music("track-a", "lib", "", "");
    let second = mk_music("track-b", "lib", "SECOND-ALBUM-COVER", "SECOND-TRACK-COVER");
    let first_id = first.meta.id.clone();
    let second_id = second.meta.id.clone();
    store.batch_insert_music(vec![first, second]).unwrap();

    let collection = mk_collection("collection-b", "");
    store.create_music_list(&collection).unwrap();
    store
        .list_music_replace_all(&collection.id, &[first_id, second_id])
        .unwrap();

    let display = store.get_music_list_display_meta(&collection.id).unwrap().unwrap();
    assert_eq!(display.resolved_cover_hash, "");
}

#[test]
fn favorited_musiclist_resolved_cover_uses_cached_snapshot_when_cover_empty() {
    let fixture = tmp_store();
    let store = &fixture.store;
    let favorited = MusicList {
        id: "favorite-a".to_string(),
        kind: ListKind::Collection,
        name: "Favorite".to_string(),
        cover: String::new(),
        source_type: SourceType::Explicit,
        source_mode: Some("Favorited".to_string()),
        source_data: Some(ContentSource {
            auto_update: true,
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "remote-list-a".to_string(),
            origin_display_name: "Remote Host".to_string(),
            mode: SharedContentMode::Favorited,
            resolved_cover_hash_snapshot: Some("REMOTE-SNAPSHOT".to_string()),
            last_synced: Some(Utc::now()),
            updated_at: Utc::now(),
            ..Default::default()
        }),
        ..mk_collection("favorite-a", "")
    };

    store.create_music_list(&favorited).unwrap();

    let display = store.get_favorited_music_list_display_meta().unwrap();
    assert_eq!(display.len(), 1);
    assert_eq!(display[0].resolved_cover_hash, "REMOTE-SNAPSHOT");
}

#[test]
fn musiclist_cover_latest_liked_uses_new_head_track_when_cover_is_empty() {
    let fixture = like_test_db();
    let db = &fixture.db;
    let first = mk_liked_music("liked-cover-first", "FIRST-ALBUM", "FIRST-TRACK");
    let second = mk_liked_music("liked-cover-second", "SECOND-ALBUM", "SECOND-TRACK");
    db.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();

    db.set_music_liked(&first.meta.id, true).unwrap();
    db.set_music_liked_with_publication(&second.meta.id, true).unwrap();

    let display = db.get_music_list_display_meta(&list_id).unwrap().unwrap();
    assert_eq!(display.resolved_cover_hash, "SECOND-ALBUM");
}

#[test]
fn musiclist_cover_latest_liked_preserves_explicit_cover() {
    let fixture = like_test_db();
    let db = &fixture.db;
    let first = mk_liked_music("explicit-cover-first", "FIRST-ALBUM", "FIRST-TRACK");
    let second = mk_liked_music("explicit-cover-second", "SECOND-ALBUM", "SECOND-TRACK");
    db.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    let mut list = db.get_music_list(&list_id).unwrap().unwrap();
    list.cover = "EXPLICIT-COVER".to_string();
    db.update_music_list(&list).unwrap();

    db.set_music_liked(&first.meta.id, true).unwrap();
    let commit = db.set_music_liked_with_publication(&second.meta.id, true).unwrap();

    assert_eq!(
        commit
            .publication_meta
            .expect("changed liked state publishes display metadata")
            .resolved_cover_hash,
        "EXPLICIT-COVER"
    );
}

#[test]
fn musiclist_cover_latest_liked_does_not_scan_past_new_head_without_cover() {
    let fixture = like_test_db();
    let db = &fixture.db;
    let first = mk_liked_music("scan-cover-first", "FIRST-ALBUM", "FIRST-TRACK");
    let second = mk_liked_music("scan-cover-second", "", "");
    db.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();

    db.set_music_liked(&first.meta.id, true).unwrap();
    let commit = db.set_music_liked_with_publication(&second.meta.id, true).unwrap();

    assert_eq!(
        commit
            .publication_meta
            .expect("changed liked state publishes display metadata")
            .resolved_cover_hash,
        ""
    );
}
