use super::*;
use iroh::SecretKey;
use lianyin_share::structs::music::MusicId;
use rusqlite::Connection;
use rusqlite_migration::{M, Migrations};

#[test]
fn catalog_search_migration_rolls_back_then_reindexes_old_text_and_reopens() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("old-search.db");
    let id = MusicId::new();
    let mut conn = Connection::open(&path).unwrap();
    Migrations::new(vec![
        M::up(include_str!("../../../../migrations/001_init_v2.sql")),
        M::up(include_str!(
            "../../../../migrations/002_remote_music_localization_indexes.sql"
        )),
        M::up(include_str!("../../../../migrations/003_music_file_name.sql")),
        M::up_with_hook(
            include_str!("../../../../migrations/004_catalog_resources.sql"),
            super::super::resource::migration::migrate_legacy_resources,
        ),
        M::up(include_str!(
            "../../../../migrations/005_remote_metadata_resolution.sql"
        )),
    ])
    .to_latest(&mut conn)
    .unwrap();
    // Numeric words were absent from the historical token bag.
    conn.execute(
        "INSERT INTO music(id, title, title_norm) VALUES (?1, 'Love 1989', 'love')",
        [&id],
    )
    .unwrap();
    conn.execute_batch("CREATE TRIGGER reject_search_backfill BEFORE UPDATE OF title_original ON music BEGIN SELECT RAISE(ABORT, 'search migration injected failure'); END;").unwrap();
    drop(conn);
    let error = match SqliteStore::new(&path, SecretKey::generate().public()) {
        Ok(_) => panic!("injected migration failure must not open the database"),
        Err(error) => error,
    };
    assert!(format!("{error:#}").contains("search migration injected failure"));
    let conn = Connection::open(&path).unwrap();
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        5
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('music') WHERE name='title_original'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert_eq!(
        conn.query_row(
            "SELECT COUNT(*) FROM music_fts WHERE music_fts MATCH 'love'",
            [],
            |row| row.get::<_, i64>(0)
        )
        .unwrap(),
        1
    );
    conn.execute_batch("DROP TRIGGER reject_search_backfill;").unwrap();
    drop(conn);
    let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    let result = store.search_musics("Love 1989", 0, 10).unwrap();
    assert_eq!(result.items.len(), 1);
    assert_eq!(result.items[0].id, id);
    assert_eq!(result.items[0].title, "Love 1989");
    drop(store);
    let reopened = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
    assert_eq!(reopened.search_musics("1989", 0, 10).unwrap().items[0].id, id);
}
