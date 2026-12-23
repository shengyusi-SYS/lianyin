use super::SqliteStore;
use crate::test_harness::TestHarness;
use lianyin_share::structs::setup_state::SetupProgress;

// Seed the relationships introduced by the catalog/resource split, including
// a redirect to an earlier row: deleting music first violates RESTRICT.
fn seed_catalog_resources(store: &SqliteStore) {
    let conn = store.conn.lock().unwrap();
    conn.execute_batch(
        "INSERT INTO music(id, title) VALUES ('target', 'Target'), ('alias', 'Alias');
         INSERT INTO music_identity_redirect VALUES ('alias', 'target', 'content');
         INSERT INTO library(id) VALUES ('root'), ('child');
         INSERT INTO external_source_root(library_id, kind) VALUES ('root', 'web_dav');
         INSERT INTO external_library_directory(library_id, root_id, href)
             VALUES ('child', 'root', '/child/');
         INSERT INTO external_resource_instance(id, root_id, native_id, music_id, version, library_id)
             VALUES ('external', 'root', 'track', 'target', 'v1', 'child');
         INSERT INTO file_content_identity VALUES ('blake3', printf('%064d', 0), 'target');
         INSERT INTO music_resource_instance(id, music_id, local_path, observed_size, library_id)
             VALUES ('local', 'target', '/fixture/track.flac', 10, 'root');
         INSERT INTO catalog_object VALUES ('artist', 'artist'), ('old-artist', 'artist');
         INSERT INTO catalog_object_key VALUES ('artist', 'local', 'key', 1, 'artist');
         INSERT INTO catalog_object_successor VALUES ('old-artist', 'artist');
         INSERT INTO catalog_object_member VALUES ('artist', 'target', 'local', 'track', 0, 'Artist', 'artist', 'artist', 0, 'artist');",
    )
    .unwrap();
}

fn assert_catalog_resources_cleared(store: &SqliteStore) {
    let conn = store.conn.lock().unwrap();
    for table in [
        "music",
        "music_fts",
        "music_identity_redirect",
        "music_resource_instance",
        "file_content_identity",
        "library",
        "external_source_root",
        "external_library_directory",
        "external_resource_instance",
        "catalog_object",
        "catalog_object_key",
        "catalog_object_member",
        "catalog_object_successor",
    ] {
        let count: i64 = conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0, "reset left rows in {table}");
    }
    assert_eq!(
        conn.query_row("PRAGMA foreign_keys", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        1
    );
    assert!(
        conn.prepare("PRAGMA foreign_key_check")
            .unwrap()
            .query([])
            .unwrap()
            .next()
            .unwrap()
            .is_none()
    );
}

#[test]
fn factory_reset_clears_catalog_resources_and_is_repeatable() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("reset.db"), iroh::SecretKey::generate().public()).unwrap();
    seed_catalog_resources(&store);
    store.factory_reset().unwrap();
    assert_catalog_resources_cleared(&store);
    store.factory_reset().unwrap();
    assert_catalog_resources_cleared(&store);
}

// T2: real startup recovery consumes the persisted marker and reopens the
// populated database; a bare SQL cleanup test cannot prove startup resumes.
#[test]
fn factory_reset_recovery_reopens_catalog_resources_and_keeps_identity() {
    let harness = TestHarness::new().unwrap();
    let storage = harness.new_storage_owner().unwrap();
    let identity = storage.app_db().get_auth_identity().unwrap();
    storage.app_db().begin_factory_reset_marker().unwrap();
    drop(storage);

    let store = SqliteStore::new(&harness.data_dir().join("lianyin.db"), identity.public_key).unwrap();
    seed_catalog_resources(&store);
    drop(store);

    let storage = harness.new_storage_owner().expect("recover reset and open storage");
    let db = storage.app_db();
    assert_eq!(db.get_auth_identity().unwrap().public_key, identity.public_key);
    assert!(matches!(
        db.get_setup_state().unwrap().progress,
        SetupProgress::Required
    ));
    assert!(!db.recover_factory_reset_if_needed().unwrap());
    let store = SqliteStore::new(&harness.data_dir().join("lianyin.db"), identity.public_key).unwrap();
    assert_catalog_resources_cleared(&store);
}
