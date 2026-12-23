#![cfg(test)]

use tempfile::TempDir;

use iroh::SecretKey;
use lianyin_share::structs::music::{Music, MusicId, MusicMeta, MusicPrivate, ScrapeStatus};
use std::path::Path;
use uuid::Uuid;

use super::SqliteStore;

fn tmp_store() -> (TempDir, SqliteStore) {
    let temp_dir = tempfile::tempdir().unwrap();
    let db_path = temp_dir.path().join("lianyin.db");
    let auth_public_key = SecretKey::generate().public();
    let store = SqliteStore::new(&db_path, auth_public_key).unwrap();
    (temp_dir, store)
}

fn mk_music(id: &str, local_path: &str, last_modified: u64) -> Music {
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
            local_path: local_path.to_string(),
            scrape_status: ScrapeStatus::Completed,
            last_modified,
            ..Default::default()
        },
    }
}

#[test]
fn windows_style_prefix_is_normalized_on_write() {
    let (dir, store) = tmp_store();
    store
        .batch_insert_music(vec![mk_music("song-a", "N:\\musics\\1\\song-a.mp3", 123)])
        .unwrap();

    let candidates = store
        .missing_scan_candidates(Path::new("N:/musics"), crate::db::MissingScanDepth::Nested, |_| true)
        .unwrap();

    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].0, "N:/musics/1/song-a.mp3");

    drop(store);
    dir.close().unwrap();
}
