use iroh::SecretKey;
use lianyin_share::structs::{
    music::{Music, MusicId},
    resource::{FileContentKey, ResourceContentConfirmation, ResourceFileVersion},
};

use super::SqliteStore;

const EMPTY_KEY: &str = "af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262";

#[test]
fn catalog_resource_reobservation_does_not_reopen_an_active_metadata_claim() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.private.local_path = lianyin_share::normalize_path(&dir.path().join("changing.flac"));
    store
        .observe_local_resource(
            &music,
            ResourceFileVersion {
                size: 0,
                modified_ns: Some(100),
            },
        )
        .unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    assert_eq!(task.music_id, music.meta.id);
    assert_eq!(task.local_path, music.private.local_path);
    store
        .observe_local_resource(
            &music,
            ResourceFileVersion {
                size: 0,
                modified_ns: Some(101),
            },
        )
        .unwrap();
    assert!(
        store.claim_next_resource_metadata().unwrap().is_none(),
        "a changed observation must not allow two metadata workers to own the same catalog"
    );
}

#[test]
fn catalog_resource_reobservation_preserves_adopted_metadata_and_reuses_location() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut adopted = Music::default();
    adopted.meta.id = MusicId::new();
    adopted.meta.title = "Adopted title".into();
    adopted.meta.cover_hash = "unique-cover".into();
    adopted.private.play_count = 9;
    adopted.private.local_path = dir.path().join("track.flac").to_string_lossy().into_owned();
    let version = ResourceFileVersion {
        size: 0,
        modified_ns: Some(100),
    };
    let original = store.observe_local_resource(&adopted, version).unwrap();
    let key = FileContentKey::from_blake3_hex(EMPTY_KEY).unwrap();
    store.confirm_resource_content(original, &key).unwrap();
    let retained = store.get_music_file_detail(&adopted.meta.id).unwrap().unwrap();
    // This persisted trigger counter invalidates resource consumers; a repeated
    // observation must leave it untouched as well as preserving visible tags.
    let revision = || {
        store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT resource_revision FROM music WHERE id=?1",
                [&adopted.meta.id],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let before_revision = revision();

    // Discovery creates a fresh basic DTO. The locator, rather than that fresh ID,
    // owns an existing observation; it cannot replace adopted catalog fields.
    let mut basic = Music::default();
    basic.meta.id = MusicId::new();
    basic.meta.title = "track".into();
    basic.private.local_path = adopted.private.local_path.clone();
    assert_eq!(store.observe_local_resource(&basic, version).unwrap(), original);
    assert_eq!(
        revision(),
        before_revision,
        "unchanged observation invalidated resource consumers"
    );
    assert_eq!(store.get_music_file_detail(&adopted.meta.id).unwrap(), Some(retained));
    assert!(
        store.get_music_file_detail(&basic.meta.id).unwrap().is_none(),
        "reobservation must not create an orphan catalog"
    );
    let conn = store.conn.lock().unwrap();
    let digest: String = conn
        .query_row(
            "SELECT content_digest FROM music_resource_instance WHERE id = ?1",
            [original.instance_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(digest, EMPTY_KEY, "unchanged observations reuse their complete key");
}

#[test]
fn catalog_resource_changed_observation_keeps_old_catalog_before_new_metadata_arrives() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut adopted = Music::default();
    adopted.meta.id = MusicId::new();
    adopted.meta.title = "Adopted old content".into();
    adopted.private.play_count = 9;
    adopted.private.local_path = dir.path().join("track.flac").to_string_lossy().into_owned();
    let old = store
        .observe_local_resource(
            &adopted,
            ResourceFileVersion {
                size: 0,
                modified_ns: Some(100),
            },
        )
        .unwrap();
    let key = FileContentKey::from_blake3_hex(EMPTY_KEY).unwrap();
    store.confirm_resource_content(old, &key).unwrap();
    let retained = store.get_music_file_detail(&adopted.meta.id).unwrap().unwrap();
    let changed = store
        .observe_local_resource(
            &adopted,
            ResourceFileVersion {
                size: 0,
                modified_ns: Some(101),
            },
        )
        .unwrap();
    assert_eq!(changed.instance_id, old.instance_id);
    assert!(changed.revision > old.revision);
    let new_id: MusicId = {
        let conn = store.conn.lock().unwrap();
        let (id, digest, state): (MusicId, Option<String>, String) = conn
            .query_row(
                "SELECT music_id, content_digest, hash_state FROM music_resource_instance WHERE id = ?1",
                [old.instance_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        assert!(digest.is_none());
        assert_eq!(state, "pending");
        id
    };
    assert_eq!(new_id, adopted.meta.id, "observation alone cannot split the catalog");
    let pending = store.get_music_file_detail(&new_id).unwrap().unwrap();
    assert_eq!(pending.meta.title, retained.meta.title);
    assert_eq!(pending.private.play_count, 9);
    assert!(
        pending.meta.content_key.is_none(),
        "old key cannot advertise changed bytes"
    );
    assert_eq!(
        store.confirm_resource_content(old, &key).unwrap(),
        ResourceContentConfirmation::StaleObservation
    );

    // A pure timestamp change may still prove identical bytes. The ordinary exact
    // identity transaction rejoins the provisional row without changing old refs.
    let result = store.confirm_resource_content(changed, &key).unwrap();
    assert!(matches!(result, ResourceContentConfirmation::Confirmed { music_id, .. } if music_id == adopted.meta.id));
}
