use lianyin_share::structs::{
    music::{Music, MusicId, MusicListEntryId},
    music_list::{ListKind, MusicList, SourceType},
};
use rusqlite::params;
use tempfile::TempDir;

use crate::db::AppDb;

fn isolated_db() -> (TempDir, AppDb) {
    let temp_dir = tempfile::tempdir().expect("isolated export database directory");
    let db = AppDb::new_for_test(temp_dir.path()).expect("isolated export database");
    (temp_dir, db)
}

fn music_id(value: u128) -> MusicId {
    uuid::Uuid::from_u128(value).into()
}

fn entry_id(value: u128) -> MusicListEntryId {
    uuid::Uuid::from_u128(value).into()
}

fn music(id: MusicId, title: &str, local_path: &str) -> Music {
    Music {
        meta: lianyin_share::structs::music::MusicMeta {
            id,
            title: title.to_string(),
            ..Default::default()
        },
        private: lianyin_share::structs::music::MusicPrivate {
            local_path: local_path.to_string(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn musiclist(id: &str, kind: ListKind, is_visible: bool) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind,
        name: format!("name-{id}"),
        source_type: SourceType::Explicit,
        is_visible,
        ..Default::default()
    }
}

fn insert_member(db: &AppDb, entry_id: &MusicListEntryId, list_id: &str, music_id: &MusicId, sort_order: i64) {
    let conn = db.sqlite.conn.lock().expect("isolated SQLite connection");
    conn.execute(
        "INSERT INTO list_music (entry_id, list_id, music_id, sort_order) VALUES (?1, ?2, ?3, ?4)",
        params![entry_id, list_id, music_id, sort_order],
    )
    .expect("insert isolated membership fixture");
}

#[test]
fn musiclist_export_snapshot_accepts_only_visible_collection() {
    let (_temp_dir, db) = isolated_db();
    let visible = musiclist("export-visible", ListKind::Collection, true);
    let hidden = musiclist("export-hidden", ListKind::Collection, false);
    let queue = musiclist("export-queue", ListKind::Queue, true);
    for list in [&visible, &hidden, &queue] {
        db.create_music_list(list).expect("persist qualification fixture");
    }

    let snapshot = db
        .get_musiclist_export_snapshot(&visible.id)
        .expect("read visible collection snapshot")
        .expect("visible collection must be exportable");
    assert_eq!(snapshot.musiclist_id, visible.id);
    assert_eq!(snapshot.musiclist_name, visible.name);
    assert!(snapshot.entries.is_empty());

    assert!(
        db.get_musiclist_export_snapshot(&hidden.id)
            .expect("read hidden collection qualification")
            .is_none()
    );
    assert!(
        db.get_musiclist_export_snapshot(&queue.id)
            .expect("read queue qualification")
            .is_none()
    );
}

#[test]
fn musiclist_export_snapshot_preserves_duplicate_and_equal_order_entries() {
    let (_temp_dir, db) = isolated_db();
    let list = musiclist("export-duplicates", ListKind::Collection, true);
    let repeated_music_id = music_id(1);
    db.batch_insert_music(vec![music(
        repeated_music_id.clone(),
        "Repeated song",
        "C:\\Music\\repeated.flac",
    )])
    .expect("persist music fixture");
    db.create_music_list(&list).expect("persist collection fixture");

    // T1 query fixture: insert the greater ID first so only the explicit
    // entry_id tie-breaker can produce the expected stable order.
    let first_entry_id = entry_id(10);
    let second_entry_id = entry_id(20);
    insert_member(&db, &second_entry_id, &list.id, &repeated_music_id, 7);
    insert_member(&db, &first_entry_id, &list.id, &repeated_music_id, 7);

    let snapshot = db
        .get_musiclist_export_snapshot(&list.id)
        .expect("read duplicate membership snapshot")
        .expect("visible collection must be exportable");

    assert_eq!(snapshot.entries.len(), 2);
    assert_eq!(snapshot.entries[0].entry_id, first_entry_id);
    assert_eq!(snapshot.entries[1].entry_id, second_entry_id);
    assert_eq!(snapshot.entries[0].sort_order, 7);
    assert_eq!(snapshot.entries[1].sort_order, 7);
    assert_eq!(snapshot.entries[0].title.as_deref(), Some("Repeated song"));
    assert_eq!(snapshot.entries[1].title.as_deref(), Some("Repeated song"));
}

#[test]
fn musiclist_export_snapshot_preserves_missing_music_member() {
    let (_temp_dir, db) = isolated_db();
    let list = musiclist("export-missing-music", ListKind::Collection, true);
    db.create_music_list(&list).expect("persist collection fixture");

    // list_music intentionally has no music_id foreign key. Raw SQL is
    // limited to this isolated damaged-data fixture so the LEFT JOIN contract
    // is exercised without adding a test-only production API.
    let missing_entry_id = entry_id(30);
    insert_member(&db, &missing_entry_id, &list.id, &music_id(999), 42);

    let snapshot = db
        .get_musiclist_export_snapshot(&list.id)
        .expect("read missing-music membership snapshot")
        .expect("visible collection must be exportable");

    assert_eq!(snapshot.entries.len(), 1);
    let entry = &snapshot.entries[0];
    assert_eq!(entry.entry_id, missing_entry_id);
    assert_eq!(entry.sort_order, 42);
    assert_eq!(entry.local_path, None);
    assert_eq!(entry.title, None);
}

#[test]
fn musiclist_export_snapshot_latest_liked_is_first() {
    let (_temp_dir, db) = isolated_db();
    let first_id = music_id(101);
    let second_id = music_id(102);
    db.batch_insert_music(vec![
        music(first_id.clone(), "First liked song", "C:\\Music\\first.flac"),
        music(second_id.clone(), "Latest liked song", "C:\\Music\\latest.flac"),
    ])
    .expect("persist liked export fixture");

    db.set_music_liked(&first_id, true).expect("like first song");
    db.set_music_liked(&second_id, true).expect("like latest song");

    let list_id = crate::db::default_favorites_musiclist_id(&db).expect("default Favorites list");
    let snapshot = db
        .get_musiclist_export_snapshot(&list_id)
        .expect("read latest liked export snapshot")
        .expect("default Favorites collection is exportable");
    assert_eq!(snapshot.entries.len(), 2);
    assert_eq!(snapshot.entries[0].title.as_deref(), Some("Latest liked song"));
    assert_eq!(snapshot.entries[1].title.as_deref(), Some("First liked song"));
}
