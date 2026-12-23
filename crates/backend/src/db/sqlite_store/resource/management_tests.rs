use iroh::SecretKey;
use lianyin_share::structs::{
    invoke::{LocalFileAvailability, MusicFileDetailTarget},
    music::{Music, MusicId},
    resource::{FileContentKey, ResourceFileVersion},
};

use super::SqliteStore;

#[test]
fn catalog_resource_file_details_select_actual_path_and_keep_missing_copies_visible() {
    // T1: stored observations and complete-key qualification drive file management.
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut original = Music::default();
    original.meta.id = MusicId::new();
    original.meta.title = "Adopted A".into();
    original.private.local_path = dir.path().join("first.flac").to_string_lossy().into_owned();
    let version = ResourceFileVersion {
        size: 0,
        modified_ns: Some(100),
    };
    let first = store.observe_local_resource(&original, version).unwrap();
    let mut copy = original.clone();
    copy.meta.id = MusicId::new();
    copy.meta.title = "File B".into();
    copy.private.local_path = dir.path().join("copy.flac").to_string_lossy().into_owned();
    let second = store.observe_local_resource(&copy, version).unwrap();
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    store.confirm_resource_content(first, &key).unwrap();
    store.confirm_resource_content(second, &key).unwrap();
    // A second, not-yet-hashed direct instance remains inspectable and refreshable.
    let mut extra = original.clone();
    extra.private.local_path = dir.path().join("extra.flac").to_string_lossy().into_owned();
    let third = store.observe_local_resource(&extra, version).unwrap();
    store.mark_local_resource_missing(first).unwrap();

    let detail = store
        .get_music_resource_detail(&MusicFileDetailTarget::Music(original.meta.id.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(detail.resources.len(), 3);
    assert!(
        detail.selected_resource.is_none(),
        "multiple direct files require a choice"
    );
    assert!(
        detail.music.private.local_path.is_empty(),
        "an unselected detail must not expose an arbitrary file"
    );
    let missing = detail
        .resources
        .iter()
        .find(|file| file.observation.instance_id == first.instance_id)
        .unwrap();
    assert_eq!(missing.availability, LocalFileAvailability::Missing);
    assert!(!missing.availability.allows_refresh());
    assert!(detail.resources.iter().any(|file| file.observation == third));
    let claim = store.claim_resource_metadata_for_refresh(third).unwrap().unwrap();
    assert_eq!(claim.local_path, extra.private.local_path);
    assert!(store.finish_resource_metadata(&claim, true).unwrap());
    let changed = ResourceFileVersion {
        modified_ns: Some(101),
        ..version
    };
    store.observe_local_resource(&extra, changed).unwrap();
    assert!(store.claim_resource_metadata_for_refresh(third).unwrap().is_none());

    let selected = store
        .get_music_resource_detail(&MusicFileDetailTarget::Resource(second.instance_id))
        .unwrap()
        .unwrap();
    assert_eq!(selected.catalog_music_id, original.meta.id);
    assert_eq!(selected.display_music().meta.title, "Adopted A");
    assert_eq!(selected.music.meta.id, copy.meta.id);
    assert_eq!(selected.music.meta.title, "File B");
    assert_eq!(selected.music.private.local_path, copy.private.local_path);
    assert_eq!(selected.selected_file().unwrap().observation, second);
    let own = store
        .get_music_resource_detail(&MusicFileDetailTarget::Music(copy.meta.id.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(
        own.selected_resource,
        Some(second.instance_id),
        "an unambiguous member target stays direct"
    );
}

#[test]
fn catalog_resource_file_details_do_not_borrow_a_legacy_display_targets_file() {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut first = Music::default();
    first.meta.id = MusicId::new();
    first.private.local_path = dir.path().join("first.flac").to_string_lossy().into_owned();
    let mut second = first.clone();
    second.meta.id = MusicId::new();
    second.meta.title = "Original B".into();
    second.private.local_path = dir.path().join("second.flac").to_string_lossy().into_owned();
    second.private.canonical_id = Some(first.meta.id.to_string());
    store.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    store.install_legacy_music_routes_for_test().unwrap();
    let detail = store
        .get_music_resource_detail(&MusicFileDetailTarget::Music(second.meta.id.clone()))
        .unwrap()
        .unwrap();
    assert_eq!(detail.catalog_music_id, first.meta.id);
    assert_eq!(detail.resources.len(), 1);
    assert_eq!(detail.selected_file().unwrap().local_path, second.private.local_path);
    assert_eq!(detail.music.meta.title, "Original B");
}
