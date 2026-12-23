use iroh::SecretKey;
use lianyin_share::structs::{
    music::{Music, MusicId},
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    resource::{FileContentKey, ResourceFileVersion},
};
use tempfile::TempDir;

use super::SqliteStore;
use crate::db::PlaylistImportDraftCommitOutcome;

fn music_id(value: u128) -> MusicId {
    uuid::Uuid::from_u128(value).into()
}

fn music(id: u128, title: &str, local_path: &str, canonical_id: Option<MusicId>) -> Music {
    let mut music = Music::default();
    music.meta.id = music_id(id);
    music.meta.title = title.to_string();
    music.private.local_path = local_path.to_string();
    music.private.canonical_id = canonical_id.map(|id| id.to_string());
    music
}

fn draft(id: &str) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind: ListKind::Collection,
        name: "Imported".to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        is_visible: false,
        ..MusicList::default()
    }
}

fn store() -> (TempDir, SqliteStore) {
    let temp = TempDir::new().unwrap();
    let store = SqliteStore::new(&temp.path().join("lianyin.db"), SecretKey::generate().public()).unwrap();
    (temp, store)
}

#[test]
fn playlist_import_candidate_snapshot_uses_each_confirmed_path_with_effective_identity() {
    let (temp, store) = store();
    let first_path = temp.path().join("first.flac").to_string_lossy().into_owned();
    let second_path = temp.path().join("second.flac").to_string_lossy().into_owned();
    let first = music(1, "Adopted title", &first_path, None);
    let second = music(2, "Other file tags", &second_path, None);
    let version = ResourceFileVersion {
        size: 0,
        modified_ns: Some(100),
    };
    let key =
        FileContentKey::from_blake3_hex("af1349b9f5f9a1a6a0404dea36dcc9499bcb25c9adc112b7cc9a93cae41f3262").unwrap();
    for music in [&first, &second] {
        let observation = store.observe_local_resource(music, version).unwrap();
        store.confirm_resource_content(observation, &key).unwrap();
    }
    store
        .batch_insert_music(vec![music(3, "Remote only", "", None)])
        .unwrap();
    let snapshot = store.get_playlist_import_candidate_snapshot().unwrap();
    let actual = snapshot
        .candidates
        .iter()
        .map(|candidate| {
            (
                candidate.music_id.clone(),
                candidate.title.clone(),
                candidate.local_path.clone(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            (
                music_id(1),
                "Adopted title".into(),
                lianyin_share::normalize_path_string(&first_path)
            ),
            (
                music_id(1),
                "Adopted title".into(),
                lianyin_share::normalize_path_string(&second_path)
            ),
        ]
    );
    assert_eq!(snapshot, store.get_playlist_import_candidate_snapshot().unwrap());
}

#[test]
fn playlist_import_legacy_display_route_preserves_its_file_target() {
    let (temp, store) = store();
    let target_path = temp.path().join("target.flac").to_string_lossy().into_owned();
    let legacy_path = temp.path().join("legacy.flac").to_string_lossy().into_owned();
    store
        .batch_insert_music(vec![
            music(1, "Retained display title", &target_path, None),
            music(2, "Original file title", &legacy_path, None),
        ])
        .unwrap();
    // DB component fixture: represent the post-004 legacy route. It says
    // nothing about equal bytes, so importing the old file must retain its ID.
    let conn = store.conn.lock().unwrap();
    conn.execute(
        "UPDATE music SET canonical_id = ?1 WHERE id = ?2",
        rusqlite::params![music_id(1), music_id(2)],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO music_identity_redirect(previous_id, effective_id, basis) VALUES (?1, ?2, 'legacy')",
        rusqlite::params![music_id(2), music_id(1)],
    )
    .unwrap();
    drop(conn);
    let snapshot = store.get_playlist_import_candidate_snapshot().unwrap();
    let actual = snapshot
        .candidates
        .into_iter()
        .map(|candidate| (candidate.music_id, candidate.title, candidate.local_path))
        .collect::<Vec<_>>();
    assert_eq!(
        actual,
        vec![
            (
                music_id(1),
                "Retained display title".into(),
                lianyin_share::normalize_path_string(&target_path)
            ),
            (
                music_id(2),
                "Retained display title".into(),
                lianyin_share::normalize_path_string(&legacy_path)
            ),
        ]
    );
}

#[test]
fn playlist_import_draft_commit_is_conditional_and_atomic() {
    let (_temp, store) = store();
    let first_path = _temp.path().join("first.flac").to_string_lossy().into_owned();
    store
        .batch_insert_music(vec![music(1, "First", &first_path, None)])
        .unwrap();
    let current = store.get_playlist_import_candidate_snapshot().unwrap();

    let created = draft("created-draft");
    assert_eq!(
        store
            .create_import_draft_if_candidates_unchanged(&created, &[music_id(1), music_id(1)], &current,)
            .unwrap(),
        PlaylistImportDraftCommitOutcome::Created
    );
    assert_eq!(
        store.get_list_music_ids(&created.id).unwrap(),
        vec![music_id(1), music_id(1)]
    );

    let stale = store.get_playlist_import_candidate_snapshot().unwrap();
    let second_path = _temp.path().join("second.flac").to_string_lossy().into_owned();
    store
        .batch_insert_music(vec![music(2, "Second", &second_path, None)])
        .unwrap();
    let rejected = draft("rejected-draft");
    assert_eq!(
        store
            .create_import_draft_if_candidates_unchanged(&rejected, &[music_id(1)], &stale)
            .unwrap(),
        PlaylistImportDraftCommitOutcome::CandidateSnapshotChanged
    );
    assert!(store.get_music_list_including_hidden(&rejected.id).unwrap().is_none());

    let failing = draft("failing-draft");
    let refreshed = store.get_playlist_import_candidate_snapshot().unwrap();
    assert!(
        store
            .create_import_draft_if_candidates_unchanged_fail_after_upsert(&failing, &[music_id(1)], &refreshed)
            .is_err()
    );
    assert!(store.get_music_list_including_hidden(&failing.id).unwrap().is_none());
}
