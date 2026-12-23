use iroh::SecretKey;
use lianyin_share::structs::{
    invoke::{
        GetMusicLikeStateReturn, MusicLikeState, MusicLikeUnavailableReason, QueueInsertPosition, SetMusicLikedReturn,
    },
    music::{Music, MusicId},
    sharing::{
        AvailabilityState, ContentSource, ContentSyncState, FavoriteAccessState, FavoriteSourceState,
        SharedContentMode, SubscriptionState, TrackResolutionSummary,
    },
};

use super::*;
use crate::db::{AppDb, MusiclistPublicationMutationError, default_favorites_musiclist_id};
use crate::favorite_sync::revision_store::{MusiclistRevisionStatus, MusiclistRevisionStore};

fn test_music_id(seed: &str) -> MusicId {
    let mut bytes = [0_u8; 16];
    for (index, byte) in seed.bytes().enumerate() {
        let primary = index % 16;
        let secondary = (index * 7 + 3) % 16;
        bytes[primary] = bytes[primary].wrapping_add(byte);
        bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).into()
}

fn music_id_vec(seeds: &[&str]) -> Vec<MusicId> {
    seeds.iter().map(|seed| test_music_id(seed)).collect()
}

fn memory_store() -> SqliteStore {
    let auth_public_key = SecretKey::generate().public();
    let db_path = std::path::Path::new(":memory:");
    SqliteStore::new(db_path, auth_public_key).unwrap()
}

#[test]
fn library_file_modified_sort_playlist_query_rejects_private_file_mtime() {
    let store = memory_store();

    let error = store
        .query_playlist_tracks_for_sort("playlist", &SortField::FileModified, &SortOrder::Desc)
        .expect_err("private file mtime must not enter playlist sorting");

    assert!(error.to_string().contains("playlist sort is not supported"));
}

#[test]
fn library_file_modified_sort_list_tracks_query_rejects_private_file_mtime_before_list_read() {
    let store = memory_store();

    let error = store
        .query_list_tracks(
            "missing-list",
            0,
            20,
            Some(&SortField::FileModified),
            Some(&SortOrder::Desc),
        )
        .expect_err("private file mtime must be rejected before reading a list");

    assert!(error.to_string().contains("list tracks sort is not supported"));
}

fn collection(id: &str, visible: bool) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind: ListKind::Collection,
        name: format!("list-{id}"),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: visible,
        ..Default::default()
    }
}

fn like_test_db() -> (tempfile::TempDir, AppDb) {
    let temp_dir = tempfile::tempdir().expect("isolated liked-state fixture");
    let db = AppDb::new_for_test(temp_dir.path()).expect("initialize isolated AppDb");
    (temp_dir, db)
}

fn synthetic_music(seed: &str, canonical_id: Option<MusicId>) -> Music {
    Music {
        meta: MusicMeta {
            id: test_music_id(seed),
            hash: format!("hash-{seed}"),
            title: format!("track-{seed}"),
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        private: lianyin_share::structs::music::MusicPrivate {
            canonical_id: canonical_id.map(String::from),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn applied(result: SetMusicLikedReturn) -> (MusicLikeState, bool) {
    match result {
        SetMusicLikedReturn::Applied { state, changed } => (state, changed),
        SetMusicLikedReturn::Rejected(reason) => panic!("unexpected liked-state rejection: {reason:?}"),
    }
}

#[test]
fn musiclist_revision_equal_sort_order_uses_entry_id_tiebreaker() {
    let (temp_dir, db) = like_test_db();
    let mut list = collection("revision-entry-tiebreaker", true);
    list.shared = true;
    let first_music = synthetic_music("revision-first-inserted", None);
    let second_music = synthetic_music("revision-second-inserted", None);
    db.batch_insert_music(vec![first_music.clone(), second_music.clone()])
        .unwrap();
    db.create_music_list_tx(&list, &[first_music.meta.id.clone(), second_music.meta.id.clone()])
        .unwrap();

    let inserted_entries = db.get_list_entry_ids(&list.id).unwrap();
    let lexical_entries = [
        "00000000-0000-4000-8000-000000000001",
        "00000000-0000-4000-8000-000000000002",
    ];
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute(
            "UPDATE list_music SET entry_id = ?1, sort_order = 7 WHERE entry_id = ?2",
            params![lexical_entries[1], &inserted_entries[0]],
        )
        .unwrap();
        conn.execute(
            "UPDATE list_music SET entry_id = ?1, sort_order = 7 WHERE entry_id = ?2",
            params![lexical_entries[0], &inserted_entries[1]],
        )
        .unwrap();
    }

    let expected_music_ids = vec![second_music.meta.id.clone(), first_music.meta.id.clone()];
    assert_eq!(
        db.get_list_first_music_id(&list.id).unwrap(),
        Some(second_music.meta.id.clone())
    );
    assert_eq!(db.get_list_first_music_id("absent-list").unwrap(), None);
    assert_eq!(db.get_list_music_ids(&list.id).unwrap(), expected_music_ids);
    assert_eq!(
        db.get_list_entry_ids(&list.id)
            .unwrap()
            .into_iter()
            .map(String::from)
            .collect::<Vec<_>>(),
        lexical_entries
    );

    db.update_shared_musiclist_and_refresh_revision(&list).unwrap();
    let transactional = db.get_musiclist_revision(&list.id).unwrap().unwrap();
    let MusiclistRevisionStatus::Available(refreshed) = db.refresh_revision(&list.id).unwrap() else {
        panic!("shared collection must expose a source revision")
    };
    assert_eq!(transactional.revision_id, refreshed.revision_id);
    assert_eq!(transactional.digest, refreshed.digest);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_first_like_appends_and_updates_count_and_revision() {
    let (temp_dir, db) = like_test_db();
    let music = synthetic_music("first-like", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();

    let (state, changed) = applied(db.set_music_liked(&music.meta.id, true).unwrap());

    assert!(changed);
    assert!(state.is_liked);
    assert_eq!(state.requested_music_id, music.meta.id);
    assert_eq!(state.resolved_music_id, music.meta.id);
    let list = db.get_music_list(&state.musiclist_id).unwrap().unwrap();
    assert_eq!(list.music_count, 1);
    assert_eq!(list.baseline_revision, 1);
    assert_eq!(state.musiclist_revision, 1);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_repeated_like_is_noop() {
    let (temp_dir, db) = like_test_db();
    let music = synthetic_music("repeated-like", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let (first, first_changed) = applied(db.set_music_liked(&music.meta.id, true).unwrap());
    let (second, second_changed) = applied(db.set_music_liked(&music.meta.id, true).unwrap());

    assert!(first_changed);
    assert!(!second_changed);
    assert_eq!(second.musiclist_revision, first.musiclist_revision);
    assert_eq!(
        db.get_list_music_ids(&second.musiclist_id).unwrap(),
        vec![music.meta.id]
    );

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_repeated_unlike_is_noop_without_metadata_changes() {
    let (temp_dir, db) = like_test_db();
    let music = synthetic_music("repeated-unlike", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let (liked, _) = applied(db.set_music_liked(&music.meta.id, true).unwrap());
    let (unliked, first_changed) = applied(db.set_music_liked(&music.meta.id, false).unwrap());
    let list_before_noop = db.get_music_list(&unliked.musiclist_id).unwrap().unwrap();
    let members_before_noop = db.get_list_music_ids(&unliked.musiclist_id).unwrap();

    let (repeated, repeated_changed) = applied(db.set_music_liked(&music.meta.id, false).unwrap());

    assert!(first_changed);
    assert!(!repeated_changed);
    assert!(!repeated.is_liked);
    assert!(unliked.musiclist_revision > liked.musiclist_revision);
    assert_eq!(repeated.musiclist_revision, unliked.musiclist_revision);
    assert_eq!(
        db.get_list_music_ids(&repeated.musiclist_id).unwrap(),
        members_before_noop
    );
    assert_eq!(
        db.get_music_list(&repeated.musiclist_id).unwrap().unwrap(),
        list_before_noop
    );

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_prepend_three_likes_publishes_latest_head_and_shared_order() {
    let (temp_dir, db) = like_test_db();
    let mut first = synthetic_music("prepend-first", None);
    first.meta.album_cover_hash = "COVER-FIRST".to_string();
    let mut second = synthetic_music("prepend-second", None);
    second.meta.album_cover_hash = "COVER-SECOND".to_string();
    let mut third = synthetic_music("prepend-third", None);
    third.meta.album_cover_hash = "COVER-THIRD".to_string();
    db.batch_insert_music(vec![first.clone(), second.clone(), third.clone()])
        .unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    db.update_musiclist_shared_and_refresh_revision(&list_id, true).unwrap();

    db.set_music_liked_with_publication(&first.meta.id, true).unwrap();
    db.set_music_liked_with_publication(&second.meta.id, true).unwrap();
    let commit = db.set_music_liked_with_publication(&third.meta.id, true).unwrap();

    assert_eq!(
        db.get_list_music_ids(&list_id).unwrap(),
        vec![third.meta.id.clone(), second.meta.id.clone(), first.meta.id.clone()]
    );
    assert_eq!(
        commit
            .publication_meta
            .as_ref()
            .expect("changed liked state publishes display metadata")
            .resolved_cover_hash,
        "COVER-THIRD"
    );

    let before = db.get_musiclist_revision(&list_id).unwrap().unwrap();
    let MusiclistRevisionStatus::Available(after) = db.refresh_revision(&list_id).unwrap() else {
        panic!("shared liked list has a source revision")
    };
    assert_eq!(before.revision_id, after.revision_id);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_prepend_repeated_like_does_not_move_or_publish() {
    let (temp_dir, db) = like_test_db();
    let first = synthetic_music("prepend-repeat-first", None);
    let second = synthetic_music("prepend-repeat-second", None);
    db.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();

    db.set_music_liked(&first.meta.id, true).unwrap();
    db.set_music_liked(&second.meta.id, true).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    let before_list = db.get_music_list(&list_id).unwrap().unwrap();
    let before_entries = db.get_list_entry_ids(&list_id).unwrap();
    let before_ranks = {
        let conn = db.sqlite.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT sort_order FROM list_music WHERE list_id = ?1 ORDER BY sort_order ASC, entry_id ASC")
            .unwrap();
        stmt.query_map(params![&list_id], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };

    let commit = db.set_music_liked_with_publication(&first.meta.id, true).unwrap();

    assert!(matches!(
        commit.outcome,
        SetMusicLikedReturn::Applied { changed: false, .. }
    ));
    assert!(commit.publication_meta.is_none());
    assert_eq!(db.get_list_entry_ids(&list_id).unwrap(), before_entries);
    assert_eq!(db.get_music_list(&list_id).unwrap().unwrap(), before_list);
    let after_ranks = {
        let conn = db.sqlite.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT sort_order FROM list_music WHERE list_id = ?1 ORDER BY sort_order ASC, entry_id ASC")
            .unwrap();
        stmt.query_map(params![&list_id], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(after_ranks, before_ranks);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_prepend_after_unlike_returns_to_head_with_new_entry() {
    let (temp_dir, db) = like_test_db();
    let first = synthetic_music("prepend-relike-first", None);
    let second = synthetic_music("prepend-relike-second", None);
    db.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();

    db.set_music_liked(&first.meta.id, true).unwrap();
    db.set_music_liked(&second.meta.id, true).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    let old_second_entry = db.get_list_entry_ids(&list_id).unwrap()[0].clone();
    db.set_music_liked(&second.meta.id, false).unwrap();
    let (state, changed) = applied(db.set_music_liked(&second.meta.id, true).unwrap());

    assert!(changed);
    assert!(state.is_liked);
    assert_eq!(
        db.get_list_music_ids(&list_id).unwrap(),
        vec![second.meta.id, first.meta.id]
    );
    let new_entries = db.get_list_entry_ids(&list_id).unwrap();
    assert_ne!(new_entries[0], old_second_entry);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_prepend_preserves_manual_order_of_existing_members() {
    let (temp_dir, db) = like_test_db();
    let first = synthetic_music("prepend-manual-first", None);
    let second = synthetic_music("prepend-manual-second", None);
    let third = synthetic_music("prepend-manual-third", None);
    let fourth = synthetic_music("prepend-manual-fourth", None);
    db.batch_insert_music(vec![first.clone(), second.clone(), third.clone(), fourth.clone()])
        .unwrap();

    db.set_music_liked(&first.meta.id, true).unwrap();
    db.set_music_liked(&second.meta.id, true).unwrap();
    db.set_music_liked(&third.meta.id, true).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    let entries = db.query_musiclist_entries(&list_id, 0, 10).unwrap().items;
    let first_entry = entries
        .iter()
        .find(|entry| entry.music.id == first.meta.id)
        .expect("first liked entry")
        .entry_id
        .clone();
    db.move_musiclist_entry(&list_id, &first_entry, &PlaylistMoveTarget::Head)
        .unwrap();

    db.set_music_liked(&fourth.meta.id, true).unwrap();

    assert_eq!(
        db.get_list_music_ids(&list_id).unwrap(),
        vec![fourth.meta.id, first.meta.id, third.meta.id, second.meta.id]
    );

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_prepend_near_rank_lower_bound_rebalances_once() {
    let (temp_dir, db) = like_test_db();
    let first = synthetic_music("prepend-lower-first", None);
    let second = synthetic_music("prepend-lower-second", None);
    let third = synthetic_music("prepend-lower-third", None);
    db.batch_insert_music(vec![first.clone(), second.clone(), third.clone()])
        .unwrap();
    db.set_music_liked(&first.meta.id, true).unwrap();
    db.set_music_liked(&second.meta.id, true).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    let before_revision = db.get_music_list(&list_id).unwrap().unwrap().baseline_revision;
    let existing_entries = db.get_list_entry_ids(&list_id).unwrap();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute(
            "UPDATE list_music SET sort_order = ?1 WHERE list_id = ?2 AND entry_id = ?3",
            params![i64::MIN, &list_id, &existing_entries[0]],
        )
        .unwrap();
        conn.execute(
            "UPDATE list_music SET sort_order = ?1 WHERE list_id = ?2 AND entry_id = ?3",
            params![i64::MIN + 1, &list_id, &existing_entries[1]],
        )
        .unwrap();
    }

    let (state, changed) = applied(db.set_music_liked(&third.meta.id, true).unwrap());

    assert!(changed);
    let list = db.get_music_list(&list_id).unwrap().unwrap();
    assert_eq!(list.music_count, 3);
    assert_eq!(list.baseline_revision, before_revision + 1);
    assert_eq!(state.musiclist_revision, list.baseline_revision);
    assert_eq!(
        db.get_list_music_ids(&list_id).unwrap(),
        vec![third.meta.id, second.meta.id, first.meta.id]
    );
    let ranks = {
        let conn = db.sqlite.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT sort_order FROM list_music WHERE list_id = ?1 ORDER BY sort_order ASC, entry_id ASC")
            .unwrap();
        stmt.query_map(params![&list_id], |row| row.get::<_, i64>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(ranks, vec![0, SORT_ORDER_GAP, SORT_ORDER_GAP * 2]);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_unlike_removes_all_alias_and_canonical_members() {
    let (temp_dir, db) = like_test_db();
    let canonical = synthetic_music("unlike-canonical", None);
    let alias = synthetic_music("unlike-alias", Some(canonical.meta.id.clone()));
    db.batch_insert_music(vec![canonical.clone(), alias.clone()]).unwrap();
    db.install_legacy_music_routes_for_test().unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    db.list_music_append(&list_id, &[alias.meta.id.clone(), canonical.meta.id.clone()])
        .unwrap();

    let (state, changed) = applied(db.set_music_liked(&canonical.meta.id, false).unwrap());

    assert!(changed);
    assert!(!state.is_liked);
    assert!(db.get_list_music_ids(&list_id).unwrap().is_empty());
    assert_eq!(db.get_music_list(&list_id).unwrap().unwrap().music_count, 0);

    // The historical reference has no publisher binding. Actual content
    // equality lets it join the current favorite, without copying its origin.
    let old = MusicId::new();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute("INSERT INTO music(id) VALUES(?1)", [&old]).unwrap();
        conn.execute(
            "INSERT INTO file_content_identity VALUES('blake3',?1,?2)",
            params![blake3::hash(b"favorite").to_hex().as_str(), canonical.meta.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO music_identity_redirect VALUES(?1,?2,'content')",
            params![old, canonical.meta.id],
        )
        .unwrap();
    }
    db.list_music_append(&list_id, &[old.clone(), canonical.meta.id.clone()])
        .unwrap();
    assert_eq!(db.sqlite.get_all_playlist_tracks(&list_id).unwrap().len(), 1);
    let GetMusicLikeStateReturn::Available(state) = db.get_music_like_state(&canonical.meta.id).unwrap() else {
        panic!("missing current favorite")
    };
    let result = db
        .sqlite
        .set_selected_liked(&list_id, &canonical.meta.id, false, state.selection.as_ref())
        .unwrap();
    assert!(applied(result.outcome).1);
    assert!(db.get_list_entry_ids(&list_id).unwrap().is_empty());

    // Both unbound favorites predate the byte match. Neither old menu may
    // silently remove the other's entry when the files converge.
    let unbound = [MusicId::new(), MusicId::new()];
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute("INSERT INTO music(id) VALUES(?1),(?2)", params![unbound[0], unbound[1]])
            .unwrap();
    }
    db.list_music_append(&list_id, &unbound).unwrap();
    let read = || {
        let GetMusicLikeStateReturn::Available(state) = db.get_music_like_state(&unbound[0]).unwrap() else {
            panic!("missing unbound favorite")
        };
        state
    };
    let before = read();
    assert!(before.selection.is_none());
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO file_content_identity VALUES('blake3',?1,?2)",
            params![blake3::hash(b"unbound").to_hex().as_str(), unbound[1]],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO music_identity_redirect VALUES(?1,?2,'content')",
            params![unbound[0], unbound[1]],
        )
        .unwrap();
    }
    let reject = db
        .sqlite
        .set_selected_liked(&list_id, &unbound[0], false, before.selection.as_ref())
        .unwrap();
    assert_eq!(
        reject.outcome,
        SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::SelectionChanged)
    );
    assert!(reject.publication_meta.is_none());
    assert_eq!(db.get_list_entry_ids(&list_id).unwrap().len(), 2);
    let after = read();
    let result = db
        .sqlite
        .set_selected_liked(&list_id, &unbound[0], false, after.selection.as_ref())
        .unwrap();
    assert!(applied(result.outcome).1);
    assert!(db.get_list_entry_ids(&list_id).unwrap().is_empty());

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_repeating_like_preserves_historical_members_and_order() {
    let (temp_dir, db) = like_test_db();
    let canonical = synthetic_music("collapse-canonical", None);
    let alias = synthetic_music("collapse-alias", Some(canonical.meta.id.clone()));
    db.batch_insert_music(vec![canonical.clone(), alias.clone()]).unwrap();
    db.install_legacy_music_routes_for_test().unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    db.list_music_append(&list_id, &[alias.meta.id.clone(), canonical.meta.id.clone()])
        .unwrap();
    let before = db.get_list_entries(&list_id).unwrap();
    let before_revision = db.get_music_list(&list_id).unwrap().unwrap().baseline_revision;

    let (state, changed) = applied(db.set_music_liked(&canonical.meta.id, true).unwrap());
    assert!(!changed);
    assert!(state.is_liked);
    assert_eq!(db.get_list_entries(&list_id).unwrap(), before);
    assert_eq!(state.musiclist_revision, before_revision);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_alias_and_canonical_share_one_state() {
    let (temp_dir, db) = like_test_db();
    let canonical = synthetic_music("shared-canonical", None);
    let alias = synthetic_music("shared-alias", Some(canonical.meta.id.clone()));
    db.batch_insert_music(vec![canonical.clone(), alias.clone()]).unwrap();
    db.install_legacy_music_routes_for_test().unwrap();

    let (applied_state, _) = applied(db.set_music_liked(&alias.meta.id, true).unwrap());
    let queried = db.get_music_like_state(&canonical.meta.id).unwrap();

    assert_eq!(applied_state.requested_music_id, alias.meta.id);
    assert_eq!(applied_state.resolved_music_id, canonical.meta.id);
    assert!(
        matches!(queried, GetMusicLikeStateReturn::Available(state) if state.is_liked && state.resolved_music_id == canonical.meta.id)
    );

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_rejects_missing_music_and_invalid_default_list() {
    let (temp_dir, db) = like_test_db();
    assert_eq!(
        db.get_music_like_state(&test_music_id("missing")).unwrap(),
        GetMusicLikeStateReturn::Unavailable(MusicLikeUnavailableReason::MusicNotLocalized)
    );
    assert_eq!(
        db.set_music_liked(&test_music_id("missing"), true).unwrap(),
        SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::MusicNotLocalized)
    );

    let music = synthetic_music("invalid-list", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute("UPDATE music_list SET kind = 'queue' WHERE id = ?1", params![list_id])
            .unwrap();
    }
    assert_eq!(
        db.set_music_liked(&music.meta.id, true).unwrap(),
        SetMusicLikedReturn::Rejected(MusicLikeUnavailableReason::DefaultMusiclistUnavailable)
    );
    assert_eq!(
        db.get_music_like_state(&music.meta.id).unwrap(),
        GetMusicLikeStateReturn::Unavailable(MusicLikeUnavailableReason::DefaultMusiclistUnavailable)
    );

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_stale_reads_preserve_committed_members_metadata_and_source_revision() {
    let (temp_dir, db) = like_test_db();
    let first = synthetic_music("stale-share-first", None);
    let second = synthetic_music("stale-share-second", None);
    db.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();

    let (first_state, first_changed) = applied(db.set_music_liked(&first.meta.id, true).unwrap());
    assert!(first_changed);
    db.update_music_list_user_edit(&list_id, |current| {
        Ok(MusicList {
            description: "public edit committed after stale share read".into(),
            ..current.clone()
        })
    })
    .unwrap();
    db.update_musiclist_shared_and_refresh_revision(&list_id, true).unwrap();

    let after_share = db.get_music_list(&list_id).unwrap().unwrap();
    assert_eq!(db.get_list_music_ids(&list_id).unwrap(), vec![first.meta.id.clone()]);
    assert_eq!(after_share.music_count, 1);
    assert_eq!(after_share.baseline_revision, first_state.musiclist_revision);
    assert_eq!(after_share.description, "public edit committed after stale share read");
    assert!(db.get_musiclist_revision(&list_id).unwrap().is_some());

    let (second_state, second_changed) = applied(db.set_music_liked(&second.meta.id, true).unwrap());
    assert!(second_changed);
    db.update_musiclist_shared_and_refresh_revision(&list_id, false)
        .unwrap();

    let after_unshare = db.get_music_list(&list_id).unwrap().unwrap();
    assert_eq!(
        db.get_list_music_ids(&list_id).unwrap(),
        vec![second.meta.id.clone(), first.meta.id.clone()]
    );
    assert_eq!(after_unshare.music_count, 2);
    assert_eq!(after_unshare.baseline_revision, second_state.musiclist_revision);
    assert_eq!(db.get_musiclist_revision(&list_id).unwrap(), None);

    db.update_musiclist_shared_and_refresh_revision(&list_id, true).unwrap();
    let mut stale_owner_edit = db.get_music_list(&list_id).unwrap().unwrap();
    let (unliked_state, unlike_changed) = applied(db.set_music_liked(&first.meta.id, false).unwrap());
    assert!(unlike_changed);
    db.update_music_list_user_edit(&list_id, |current| {
        Ok(MusicList {
            note: "local note committed after stale owner read".into(),
            ..current.clone()
        })
    })
    .unwrap();
    stale_owner_edit.description = "owner edit while still shared".to_string();
    db.update_shared_musiclist_and_refresh_revision(&stale_owner_edit)
        .unwrap();

    let after_shared_owner_edit = db.get_music_list(&list_id).unwrap().unwrap();
    assert_eq!(db.get_list_music_ids(&list_id).unwrap(), vec![second.meta.id.clone()]);
    assert_eq!(after_shared_owner_edit.music_count, 1);
    assert_eq!(
        after_shared_owner_edit.baseline_revision,
        unliked_state.musiclist_revision
    );
    assert_eq!(after_shared_owner_edit.description, "owner edit while still shared");
    assert_eq!(
        after_shared_owner_edit.note,
        "local note committed after stale owner read"
    );
    assert!(after_shared_owner_edit.shared);
    assert!(db.get_musiclist_revision(&list_id).unwrap().is_some());

    let mut rejected_stale_owner_edit = after_shared_owner_edit;
    rejected_stale_owner_edit.description = "rejected owner edit after unshare".to_string();
    db.update_musiclist_shared_and_refresh_revision(&list_id, false)
        .unwrap();
    let before_rejected_edit = db.get_music_list(&list_id).unwrap().unwrap();
    let before_rejected_members = db.get_list_music_ids(&list_id).unwrap();
    let before_rejected_revision = db.get_musiclist_revision(&list_id).unwrap();

    let error = db
        .update_shared_musiclist_and_refresh_revision(&rejected_stale_owner_edit)
        .expect_err("owner-side edit must reject a musiclist that became private");
    assert!(matches!(
        error.downcast_ref::<MusiclistPublicationMutationError>(),
        Some(MusiclistPublicationMutationError::NotPublic)
    ));

    assert_eq!(db.get_music_list(&list_id).unwrap(), Some(before_rejected_edit));
    assert_eq!(db.get_list_music_ids(&list_id).unwrap(), before_rejected_members);
    assert_eq!(db.get_musiclist_revision(&list_id).unwrap(), before_rejected_revision);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_share_enable_rejects_current_derived_state_without_writes() {
    let (temp_dir, db) = like_test_db();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    db.update_musiclist_shared_and_refresh_revision(&list_id, true).unwrap();
    let stale_shareable = db.get_music_list(&list_id).unwrap().unwrap();
    assert!(stale_shareable.can_be_shared());
    assert!(stale_shareable.shared);

    let mut current = stale_shareable;
    current.source_mode = Some("Favorited".to_string());
    db.update_music_list(&current).unwrap();
    let before = db.get_music_list(&list_id).unwrap().unwrap();
    let before_revision = db.get_musiclist_revision(&list_id).unwrap();

    let error = db
        .update_musiclist_shared_and_refresh_revision(&list_id, true)
        .expect_err("share-enable must reject a musiclist that became derived");
    assert!(matches!(
        error.downcast_ref::<MusiclistPublicationMutationError>(),
        Some(MusiclistPublicationMutationError::NotPublic)
    ));

    assert_eq!(db.get_music_list(&list_id).unwrap(), Some(before));
    assert_eq!(db.get_musiclist_revision(&list_id).unwrap(), before_revision);

    db.update_musiclist_shared_and_refresh_revision(&list_id, false)
        .expect("share-disable must remain allowed for a derived current row");
    let disabled = db.get_music_list(&list_id).unwrap().unwrap();
    assert!(!disabled.shared);
    assert_eq!(disabled.source_mode.as_deref(), Some("Favorited"));
    assert_eq!(db.get_musiclist_revision(&list_id).unwrap(), None);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_shared_revision_failure_rolls_back_member_count_and_baseline() {
    let (temp_dir, db) = like_test_db();
    let music = synthetic_music("shared-revision-rollback", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    db.update_musiclist_shared_and_refresh_revision(&list_id, true).unwrap();
    let before_list = db.get_music_list(&list_id).unwrap().unwrap();
    let before_members = db.get_list_music_ids(&list_id).unwrap();
    let before_revision = db.get_musiclist_revision(&list_id).unwrap();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_music_like_revision_upsert BEFORE INSERT ON musiclist_revision
             BEGIN SELECT RAISE(ABORT, 'injected liked-state revision failure'); END;",
        )
        .unwrap();
    }

    db.set_music_liked(&music.meta.id, true)
        .expect_err("source revision failure must roll back the complete liked transaction");

    assert_eq!(db.get_list_music_ids(&list_id).unwrap(), before_members);
    assert_eq!(db.get_music_list(&list_id).unwrap(), Some(before_list));
    assert_eq!(db.get_musiclist_revision(&list_id).unwrap(), before_revision);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_transaction_rolls_back_member_count_and_revision() {
    let (temp_dir, db) = like_test_db();
    let music = synthetic_music("rollback-like", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_music_like_list_update BEFORE UPDATE ON music_list
             BEGIN SELECT RAISE(ABORT, 'injected liked-state metadata failure'); END;",
        )
        .unwrap();
    }

    db.set_music_liked(&music.meta.id, true)
        .expect_err("metadata failure must roll back membership");

    let list = db.get_music_list(&list_id).unwrap().unwrap();
    assert!(db.get_list_music_ids(&list_id).unwrap().is_empty());
    assert_eq!(list.music_count, 0);
    assert_eq!(list.baseline_revision, 0);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_concurrent_same_target_has_one_logical_member() {
    let (temp_dir, db) = like_test_db();
    let music = synthetic_music("concurrent-same", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let mut threads = Vec::new();
    for _ in 0..2 {
        let db = db.clone();
        let music_id = music.meta.id.clone();
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            db.set_music_liked(&music_id, true).unwrap()
        }));
    }
    barrier.wait();
    let results = threads
        .into_iter()
        .map(|thread| applied(thread.join().unwrap()))
        .collect::<Vec<_>>();

    assert_eq!(results.iter().filter(|(_, changed)| *changed).count(), 1);
    let list_id = default_favorites_musiclist_id(&db).unwrap();
    assert_eq!(db.get_list_music_ids(&list_id).unwrap(), vec![music.meta.id]);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn music_like_store_concurrent_opposite_targets_follow_commit_order_and_return_own_snapshot() {
    let (temp_dir, db) = like_test_db();
    let music = synthetic_music("concurrent-opposite", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(3));
    let mut threads = Vec::new();
    for desired in [true, false] {
        let db = db.clone();
        let music_id = music.meta.id.clone();
        let barrier = barrier.clone();
        threads.push(std::thread::spawn(move || {
            barrier.wait();
            (desired, applied(db.set_music_liked(&music_id, desired).unwrap()))
        }));
    }
    barrier.wait();
    let mut commits = threads
        .into_iter()
        .map(|thread| thread.join().unwrap())
        .collect::<Vec<_>>();
    commits.sort_by_key(|(_, (state, _))| state.musiclist_revision);

    for (desired, (state, _)) in &commits {
        assert_eq!(state.is_liked, *desired);
    }
    let last = commits.last().unwrap();
    let final_state = db.get_music_like_state(&music.meta.id).unwrap();
    assert!(
        matches!(final_state, GetMusicLikeStateReturn::Available(state) if state.is_liked == last.0 && state.musiclist_revision == last.1.0.musiclist_revision)
    );

    drop(db);
    temp_dir.close().unwrap();
}

fn favorited_source(revision_id: &str) -> ContentSource {
    ContentSource {
        auto_update: true,
        origin_endpoint_id: "endpoint-a".to_string(),
        origin_id: "remote-list-a".to_string(),
        origin_display_name: "Endpoint A".to_string(),
        mode: SharedContentMode::Favorited,
        last_seen_revision_id: Some(revision_id.to_string()),
        ..Default::default()
    }
}

fn favorited_snapshot_input(id: &str, revision_id: &str, music_ids: Vec<MusicId>) -> FavoritedMusiclistSnapshotInput {
    let mut musiclist = collection(id, true);
    let mut source = favorited_source(revision_id);
    source.subscription_state = SubscriptionState::Subscribed;
    source.content_sync_state = ContentSyncState::Synced;
    source.updated_at = chrono::Utc::now();
    source.last_successful_sync_at = Some(source.updated_at);
    source.last_track_resolution = Some(TrackResolutionSummary {
        total_count: music_ids.len(),
        resolved_count: music_ids.len(),
        unavailable_count: 0,
    });
    musiclist.source_mode = Some("Favorited".to_string());
    musiclist.source_data = Some(source);
    musiclist.music_count = music_ids.len() as i64;

    FavoritedMusiclistSnapshotInput {
        musiclist,
        tracks: music_ids.into_iter().map(|id| (id, None)).collect(),
    }
}

fn remote_musiclist_snapshot(
    id: &str,
    creator: &str,
    display_name: &str,
    revision_id: &str,
    music_count: usize,
) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind: ListKind::Collection,
        name: "Remote list".to_string(),
        creator: creator.to_string(),
        source_type: SourceType::RemoteMusiclistSnapshot,
        source_filter: Some(serde_json::json!({
            "endpoint_id": "endpoint-a",
            "musiclist_id": "remote-list-a",
            "origin_display_name": display_name,
            "revision_id": revision_id,
        })),
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        source_mode: None,
        source_data: None,
        music_count: music_count as i64,
        is_visible: false,
        ..Default::default()
    }
}

#[test]
fn local_music_list_display_metas_only_include_visible_explicit_local_collections() {
    let store = memory_store();

    let local = collection("local-collection", true);
    let default_local = collection("local-public-key:Favorites", true);

    let mut favorited_by_mode = collection("favorited-by-mode", true);
    favorited_by_mode.source_mode = Some("Favorited".to_string());

    let mut favorited_by_source_data = collection("favorited-by-source-data", true);
    favorited_by_source_data.source_data = Some(favorited_source("sha256:favorited"));

    let hidden_local = collection("hidden-local", false);
    let hidden_remote_snapshot = remote_musiclist_snapshot(
        "hidden-remote-snapshot",
        "remote creator",
        "Remote endpoint",
        "sha256:remote",
        0,
    );
    let queue = queue("local-queue");

    for musiclist in [
        &local,
        &default_local,
        &favorited_by_mode,
        &favorited_by_source_data,
        &hidden_local,
        &hidden_remote_snapshot,
        &queue,
    ] {
        store.create_music_list(musiclist).unwrap();
    }

    let mut ids = store
        .get_local_music_list_display_metas()
        .unwrap()
        .into_iter()
        .map(|meta| meta.music_list.id)
        .collect::<Vec<_>>();
    ids.sort();

    assert_eq!(
        ids,
        vec!["local-collection".to_string(), "local-public-key:Favorites".to_string()]
    );
}

#[test]
fn delete_local_musiclist_tx_removes_all_owned_rows_and_returns_subscribers() {
    let store = memory_store();
    let list = collection("delete-local-atomic", true);
    let music_ids = music_id_vec(&["delete-track-a", "delete-track-b"]);
    store.create_music_list_tx(&list, &music_ids).unwrap();
    store
        .upsert_musiclist_revision(&MusiclistRevisionRecord {
            musiclist_id: list.id.clone(),
            revision_id: "sha256:delete-revision".to_string(),
            digest: "delete-digest".to_string(),
            updated_at: 1,
        })
        .unwrap();
    for endpoint_id in ["endpoint-b", "endpoint-a"] {
        store.add_subscriber("musiclist", &list.id, endpoint_id).unwrap();
    }

    let deleted = store
        .delete_local_musiclist_tx(&list.id, "another-public-key:Favorites")
        .unwrap();

    assert_eq!(deleted.musiclist.id, list.id);
    assert_eq!(deleted.musiclist.kind, ListKind::Collection);
    assert_eq!(deleted.musiclist.music_count, 2);
    assert_eq!(deleted.subscriber_endpoint_ids, vec!["endpoint-a", "endpoint-b"]);
    assert!(store.get_music_list_including_hidden(&list.id).unwrap().is_none());
    assert!(store.get_musiclist_revision(&list.id).unwrap().is_none());
    assert!(store.get_list_music_ids(&list.id).unwrap().is_empty());
    assert!(store.get_subscribers("musiclist", &list.id).unwrap().is_empty());
}

#[test]
fn delete_local_musiclist_tx_rolls_back_all_prior_deletes_when_transaction_fails() {
    let store = memory_store();
    let list = collection("delete-local-rollback", true);
    let music_ids = music_id_vec(&["rollback-track"]);
    store.create_music_list_tx(&list, &music_ids).unwrap();
    let revision = MusiclistRevisionRecord {
        musiclist_id: list.id.clone(),
        revision_id: "sha256:rollback-revision".to_string(),
        digest: "rollback-digest".to_string(),
        updated_at: 1,
    };
    store.upsert_musiclist_revision(&revision).unwrap();
    store
        .add_subscriber("musiclist", &list.id, "rollback-endpoint")
        .unwrap();
    let persisted_before_failure = store
        .get_music_list_including_hidden(&list.id)
        .unwrap()
        .expect("fixture must persist before failure injection");
    assert_eq!(persisted_before_failure.baseline_revision, 1);
    assert_eq!(persisted_before_failure.music_count, 1);
    {
        let conn = store.conn.lock().unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_delete_local_musiclist_subscribers
             BEFORE DELETE ON content_subscribers
             WHEN OLD.content_type = 'musiclist' AND OLD.content_id = 'delete-local-rollback'
             BEGIN
                 SELECT RAISE(ABORT, 'injected subscriber delete failure');
             END;",
        )
        .unwrap();
    }

    store
        .delete_local_musiclist_tx(&list.id, "another-public-key:Favorites")
        .expect_err("a mid-transaction subscriber-table failure must roll back earlier deletes");

    assert_eq!(
        store.get_music_list_including_hidden(&list.id).unwrap(),
        Some(persisted_before_failure)
    );
    assert_eq!(
        store.get_musiclist_revision(&revision.musiclist_id).unwrap(),
        Some(revision)
    );
    assert_eq!(store.get_list_music_ids("delete-local-rollback").unwrap(), music_ids);
    assert_eq!(
        store.get_subscribers("musiclist", "delete-local-rollback").unwrap(),
        vec!["rollback-endpoint"]
    );
}

#[test]
fn delete_local_musiclist_tx_rejects_policy_conflicts_without_writing() {
    let store = memory_store();
    let default_id = "local-public-key:Favorites";
    let mut favorited = collection("favorited-delete-conflict", true);
    favorited.source_mode = Some("Favorited".to_string());
    let queue = queue("queue-delete-conflict");
    let hidden = collection("hidden-delete-conflict", false);
    let remote = remote_musiclist_snapshot("remote-delete-conflict", "creator", "remote", "sha256:r", 0);

    for list in [collection(default_id, true), favorited, queue, hidden, remote] {
        store.create_music_list(&list).unwrap();
        let before = store.get_music_list_including_hidden(&list.id).unwrap();
        store
            .delete_local_musiclist_tx(&list.id, default_id)
            .expect_err("non-local or protected lists must be rejected inside the transaction");
        assert_eq!(store.get_music_list_including_hidden(&list.id).unwrap(), before);
    }
}

const REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID: &str = "7169fda913255a495dba32d63fffd3224871574ecced19482b4f89ff6679a15b";

#[test]
fn create_music_list_tx_rolls_back_shell_when_membership_insert_fails() {
    // T1: raw SQL is limited to a test-only abort trigger that exercises the transaction boundary.
    let store = SqliteStore::new(std::path::Path::new(":memory:"), SecretKey::generate().public())
        .expect("isolated in-memory store");
    let list = collection("create-rollback-on-membership-failure", true);
    let music_ids = music_id_vec(&["track-a", "track-b"]);
    {
        let conn = store.conn.lock().expect("store connection");
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_create_musiclist_membership_insert
             BEFORE INSERT ON list_music
             WHEN NEW.list_id = 'create-rollback-on-membership-failure'
             BEGIN
                 SELECT RAISE(ABORT, 'injected membership insert failure');
             END;",
        )
        .expect("install membership abort trigger");
    }

    store
        .create_music_list_tx(&list, &music_ids)
        .expect_err("membership failure must reject the whole create transaction");

    assert!(store.get_music_list_including_hidden(&list.id).unwrap().is_none());
    assert!(store.get_list_music_ids(&list.id).unwrap().is_empty());
}

#[test]
fn remote_musiclist_snapshot_materialize_upsert_preserves_creator_revision_and_duplicate_order() {
    let store = memory_store();
    let local_id = REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID;
    let first_ids = music_id_vec(&["track-a"]);
    let first = remote_musiclist_snapshot(local_id, "remote creator", "Living room", "sha256:old", first_ids.len());
    store
        .upsert_remote_musiclist_snapshot_tx(&first, &first_ids)
        .expect("first complete snapshot should persist");

    let replacement_ids = music_id_vec(&["track-b", "track-a", "track-b"]);
    let replacement = remote_musiclist_snapshot(
        local_id,
        "remote creator",
        "Renamed device",
        "sha256:new",
        replacement_ids.len(),
    );
    store
        .upsert_remote_musiclist_snapshot_tx(&replacement, &replacement_ids)
        .expect("same source identity should atomically replace the snapshot");

    let stored = store
        .get_music_list_including_hidden(local_id)
        .expect("read hidden snapshot")
        .expect("snapshot row");
    assert_eq!(stored.kind, ListKind::Collection);
    assert_eq!(stored.source_type, SourceType::RemoteMusiclistSnapshot);
    assert!(!stored.is_visible);
    assert!(!stored.shared);
    assert_eq!(stored.creator, "remote creator");
    assert_eq!(stored.source_mode, None);
    assert_eq!(stored.source_data, None);
    assert_eq!(stored.music_count, replacement_ids.len() as i64);
    assert_eq!(
        stored.source_filter,
        Some(serde_json::json!({
            "endpoint_id": "endpoint-a",
            "musiclist_id": "remote-list-a",
            "origin_display_name": "Renamed device",
            "revision_id": "sha256:new",
        }))
    );
    assert_eq!(store.get_list_music_ids(local_id).unwrap(), replacement_ids);
}

#[test]
fn remote_musiclist_snapshot_materialize_failure_keeps_previous_shell_and_membership() {
    let store = memory_store();
    let local_id = REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID;
    let before_ids = music_id_vec(&["old-a", "old-b"]);
    let before = remote_musiclist_snapshot(local_id, "original creator", "Device A", "sha256:old", before_ids.len());
    store
        .upsert_remote_musiclist_snapshot_tx(&before, &before_ids)
        .expect("baseline snapshot");
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "CREATE TRIGGER fail_remote_musiclist_snapshot_insert \
             BEFORE INSERT ON list_music \
             BEGIN SELECT RAISE(FAIL, 'injected remote snapshot insert failure'); END",
            [],
        )
        .unwrap();
    }

    let replacement_ids = music_id_vec(&["new-a", "new-b"]);
    let replacement = remote_musiclist_snapshot(
        local_id,
        "changed creator",
        "Device B",
        "sha256:new",
        replacement_ids.len(),
    );
    let result = store.upsert_remote_musiclist_snapshot_tx(&replacement, &replacement_ids);
    assert!(result.is_err());

    {
        let conn = store.conn.lock().unwrap();
        conn.execute("DROP TRIGGER fail_remote_musiclist_snapshot_insert", [])
            .unwrap();
    }
    let stored = store
        .get_music_list_including_hidden(local_id)
        .unwrap()
        .expect("previous snapshot remains");
    assert_eq!(stored.creator, "original creator");
    assert_eq!(stored.source_filter, before.source_filter);
    assert_eq!(stored.music_count, before.music_count);
    assert_eq!(store.get_list_music_ids(local_id).unwrap(), before_ids);
}

#[test]
fn remote_musiclist_snapshot_projection_hides_user_lists_but_allows_explicit_internal_read() {
    let store = memory_store();
    let local_id = REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID;
    let music_ids = music_id_vec(&["track-a"]);
    let snapshot = remote_musiclist_snapshot(local_id, "remote creator", "Device A", "sha256:rev", music_ids.len());
    store
        .upsert_remote_musiclist_snapshot_tx(&snapshot, &music_ids)
        .expect("persist hidden snapshot");

    assert!(store.get_music_list_visible(local_id).unwrap().is_none());
    assert!(
        store
            .get_music_lists_by_kind_visible(&ListKind::Collection)
            .unwrap()
            .iter()
            .all(|list| list.id != local_id)
    );
    assert!(store.get_favorited_music_lists().unwrap().is_empty());
    assert!(
        store
            .get_music_lists_by_kind_visible(&ListKind::Queue)
            .unwrap()
            .is_empty()
    );

    let internal = store
        .get_music_list_including_hidden(local_id)
        .unwrap()
        .expect("explicit internal read should recognize the snapshot source");
    assert_eq!(internal.source_type, SourceType::RemoteMusiclistSnapshot);
    assert_eq!(store.get_list_music_ids(local_id).unwrap(), music_ids);
}

#[test]
fn remote_musiclist_snapshot_materialize_rejects_stable_id_owned_by_non_snapshot() {
    let store = memory_store();
    let mut occupied = collection(REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID, true);
    occupied.name = "User collection".to_string();
    let occupied_ids = music_id_vec(&["user-track"]);
    store
        .create_music_list_tx(&occupied, &occupied_ids)
        .expect("occupy stable id with a user collection");

    let incoming_ids = music_id_vec(&["remote-track"]);
    let incoming = remote_musiclist_snapshot(
        REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID,
        "remote creator",
        "Device A",
        "sha256:new",
        incoming_ids.len(),
    );
    let result = store.upsert_remote_musiclist_snapshot_tx(&incoming, &incoming_ids);

    assert!(result.is_err());
    let stored = store
        .get_music_list_including_hidden(REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID)
        .unwrap()
        .expect("occupied row remains");
    assert_eq!(stored.source_type, SourceType::Explicit);
    assert_eq!(stored.name, "User collection");
    assert!(stored.is_visible);
    assert_eq!(
        store.get_list_music_ids(REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID).unwrap(),
        occupied_ids
    );
}

#[test]
fn remote_musiclist_snapshot_materialize_rejects_identity_change_for_existing_stable_id() {
    let store = memory_store();
    let before_ids = music_id_vec(&["before-track"]);
    let before = remote_musiclist_snapshot(
        REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID,
        "original creator",
        "Device A",
        "sha256:old",
        before_ids.len(),
    );
    store
        .upsert_remote_musiclist_snapshot_tx(&before, &before_ids)
        .expect("baseline snapshot");

    let replacement_ids = music_id_vec(&["replacement-track"]);
    let mut different_identity = remote_musiclist_snapshot(
        REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID,
        "other creator",
        "Device B",
        "sha256:new",
        replacement_ids.len(),
    );
    different_identity.source_filter = Some(serde_json::json!({
        "endpoint_id": "endpoint-b",
        "musiclist_id": "remote-list-b",
        "origin_display_name": "Device B",
        "revision_id": "sha256:new",
    }));
    let result = store.upsert_remote_musiclist_snapshot_tx(&different_identity, &replacement_ids);

    assert!(result.is_err());
    let stored = store
        .get_music_list_including_hidden(REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID)
        .unwrap()
        .expect("original snapshot remains");
    assert_eq!(stored.creator, "original creator");
    assert_eq!(stored.source_filter, before.source_filter);
    assert_eq!(
        store.get_list_music_ids(REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID).unwrap(),
        before_ids
    );
}

#[test]
fn remote_musiclist_snapshot_materialize_same_identity_forces_hidden_on_update() {
    let store = memory_store();
    let before_ids = music_id_vec(&["before-track"]);
    let before = remote_musiclist_snapshot(
        REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID,
        "remote creator",
        "Device A",
        "sha256:old",
        before_ids.len(),
    );
    store
        .upsert_remote_musiclist_snapshot_tx(&before, &before_ids)
        .expect("baseline snapshot");
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "UPDATE music_list SET is_visible = 1 WHERE id = ?1",
            params![REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID],
        )
        .expect("inject visible existing snapshot row");
    }
    assert!(
        store
            .get_music_list_including_hidden(REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID)
            .unwrap()
            .expect("injected existing snapshot")
            .is_visible
    );

    let replacement_ids = music_id_vec(&["replacement-track"]);
    let replacement = remote_musiclist_snapshot(
        REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID,
        "remote creator",
        "Device A",
        "sha256:new",
        replacement_ids.len(),
    );
    store
        .upsert_remote_musiclist_snapshot_tx(&replacement, &replacement_ids)
        .expect("same identity update should normalize existing visibility");

    let stored = store
        .get_music_list_including_hidden(REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID)
        .unwrap()
        .expect("updated snapshot");
    assert!(!stored.is_visible);
    assert_eq!(stored.source_filter, replacement.source_filter);
    assert_eq!(
        store.get_list_music_ids(REMOTE_MUSICLIST_SNAPSHOT_STABLE_ID).unwrap(),
        replacement_ids
    );
}

#[test]
fn create_and_get_music_list_preserves_description_and_note() {
    let store = memory_store();
    let mut list = collection("description-note-create", true);
    list.description = "public description".to_string();
    list.note = "local private note".to_string();

    store.create_music_list(&list).unwrap();

    let stored = store.get_music_list(&list.id).unwrap().unwrap();
    assert_eq!(stored.description, "public description");
    assert_eq!(stored.note, "local private note");
}

#[test]
fn create_music_list_upsert_update_preserves_description_and_note() {
    let store = memory_store();
    let mut list = collection("description-note-upsert", true);
    list.description = "before description".to_string();
    list.note = "before note".to_string();
    store.create_music_list(&list).unwrap();

    list.description = "after description".to_string();
    list.note = "after note".to_string();
    store.create_music_list(&list).unwrap();

    let stored = store.get_music_list(&list.id).unwrap().unwrap();
    assert_eq!(stored.description, "after description");
    assert_eq!(stored.note, "after note");
}

#[test]
fn music_list_user_edit_updates_description_and_note() {
    let store = memory_store();
    let mut list = collection("description-note-user-edit", true);
    list.description = "before description".to_string();
    list.note = "before note".to_string();
    store.create_music_list(&list).unwrap();

    store
        .update_music_list_user_edit(&list.id, |current| {
            Ok(MusicList {
                name: "after-name".into(),
                cover: "after-cover".into(),
                description: "after description".into(),
                note: "after note".into(),
                sort_by: SortField::Album,
                sort_order: SortOrder::Desc,
                ..current.clone()
            })
        })
        .unwrap();

    let stored = store.get_music_list(&list.id).unwrap().unwrap();
    assert_eq!(stored.name, "after-name");
    assert_eq!(stored.cover, "after-cover");
    assert_eq!(stored.description, "after description");
    assert_eq!(stored.note, "after note");
    assert_eq!(stored.sort_by, SortField::Album);
    assert_eq!(stored.sort_order, SortOrder::Desc);
}

#[test]
fn favorited_content_source_sync_fields_roundtrip_through_music_list_row() {
    let store = memory_store();
    let list = MusicList {
        id: "favorited-sync-meta".to_string(),
        kind: ListKind::Collection,
        name: "favorited-sync-meta".to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        source_mode: Some("Favorited".to_string()),
        source_data: Some(ContentSource {
            auto_update: true,
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "remote-list-a".to_string(),
            origin_display_name: "Endpoint A".to_string(),
            mode: SharedContentMode::Favorited,
            resolved_cover_hash_snapshot: Some("cover-a".to_string()),
            last_synced: None,
            updated_at: chrono::DateTime::UNIX_EPOCH,
            subscription_state: SubscriptionState::PendingSubscribe,
            content_sync_state: ContentSyncState::Dirty,
            availability_state: AvailabilityState::SourceOffline,
            source_state: FavoriteSourceState::Available,
            access_state: FavoriteAccessState::Allowed,
            last_seen_revision_id: Some("rev-a".to_string()),
            last_sync_error: None,
            last_sync_attempt_at: Some(chrono::DateTime::UNIX_EPOCH),
            last_successful_sync_at: None,
            next_auto_sync_after: None,
            last_track_resolution: Some(TrackResolutionSummary {
                total_count: 3,
                resolved_count: 2,
                unavailable_count: 1,
            }),
        }),
        is_visible: true,
        ..Default::default()
    };

    store.create_music_list(&list).unwrap();

    let roundtrip = store.get_music_list("favorited-sync-meta").unwrap().unwrap();
    let source = roundtrip.source_data.unwrap();

    assert_eq!(source.subscription_state, SubscriptionState::PendingSubscribe);
    assert_eq!(source.content_sync_state, ContentSyncState::Dirty);
    assert_eq!(source.availability_state, AvailabilityState::SourceOffline);
    assert_eq!(source.last_seen_revision_id.as_deref(), Some("rev-a"));
    assert_eq!(
        source.last_track_resolution,
        Some(TrackResolutionSummary {
            total_count: 3,
            resolved_count: 2,
            unavailable_count: 1,
        })
    );
}

#[test]
fn replace_favorited_musiclist_snapshot_tx_replaces_members_atomically_for_favorites_only() {
    let store = memory_store();
    let mut list = collection("favorite-snapshot", true);
    list.description = "before description".to_string();
    list.note = "local private note".to_string();
    list.source_mode = Some("Favorited".to_string());
    list.source_data = Some(ContentSource {
        auto_update: true,
        origin_endpoint_id: "endpoint-a".to_string(),
        origin_id: "remote-list-a".to_string(),
        origin_display_name: "Endpoint A".to_string(),
        mode: SharedContentMode::Favorited,
        resolved_cover_hash_snapshot: None,
        last_synced: None,
        updated_at: chrono::DateTime::UNIX_EPOCH,
        subscription_state: Default::default(),
        content_sync_state: Default::default(),
        availability_state: Default::default(),
        source_state: Default::default(),
        access_state: Default::default(),
        last_seen_revision_id: Some("rev-a".to_string()),
        last_sync_error: None,
        last_sync_attempt_at: None,
        last_successful_sync_at: None,
        next_auto_sync_after: None,
        last_track_resolution: None,
    });
    let initial_ids = music_id_vec(&["track-a", "track-b"]);
    let replacement_ids = music_id_vec(&["track-c"]);

    store.create_music_list_tx(&list, &initial_ids).unwrap();
    let mut remote_list = list.clone();
    remote_list.description = "remote description".to_string();
    remote_list.note = "remote note must not persist".to_string();
    store
        .replace_favorited_musiclist_snapshot_tx(&FavoritedMusiclistSnapshotInput {
            musiclist: remote_list,
            tracks: replacement_ids.iter().map(|id| (id.clone(), None)).collect(),
        })
        .unwrap();

    let roundtrip = store.get_music_list(&list.id).unwrap().unwrap();
    assert_eq!(roundtrip.description, "remote description");
    assert_eq!(roundtrip.note, "local private note");
    assert_eq!(roundtrip.music_count, 1);
    assert_eq!(store.get_list_music_ids(&list.id).unwrap(), replacement_ids);

    let mut local = collection("local-snapshot", true);
    local.source_mode = None;
    let err = store
        .replace_favorited_musiclist_snapshot_tx(&FavoritedMusiclistSnapshotInput {
            musiclist: local,
            tracks: Vec::new(),
        })
        .unwrap_err();
    assert!(
        err.to_string()
            .contains("replace_favorited_musiclist_snapshot_tx requires source_mode = Favorited")
    );
}

#[test]
fn favorite_snapshot_persist_is_atomic_with_source_and_track_resolution() {
    let store = memory_store();
    let mut before = collection("favorite-atomic-success", true);
    before.description = "before description".to_string();
    before.note = "local private note".to_string();
    before.source_mode = Some("Favorited".to_string());
    before.source_data = Some(favorited_source("rev-old"));
    store
        .create_music_list_tx(&before, &music_id_vec(&["old-track"]))
        .unwrap();

    let replacement_ids = music_id_vec(&["new-track-a", "new-track-b"]);
    let mut input = favorited_snapshot_input("favorite-atomic-success", "rev-new", replacement_ids.clone());
    input.musiclist.description = "remote description".to_string();
    input.musiclist.note = "remote note must not persist".to_string();
    let persist = GuardedFavoriteSnapshotPersist {
        input,
        attempt_baseline_source: before.source_data.clone().expect("baseline source"),
    };

    let persisted_source = store.replace_favorited_musiclist_snapshot_guarded_tx(&persist).unwrap();

    let stored = store.get_music_list("favorite-atomic-success").unwrap().unwrap();
    assert_eq!(stored.source_data.as_ref(), Some(&persisted_source));
    assert_eq!(stored.description, "remote description");
    assert_eq!(stored.note, "local private note");
    assert_eq!(persisted_source.last_seen_revision_id.as_deref(), Some("rev-new"));
    assert_eq!(persisted_source.content_sync_state, ContentSyncState::Synced);
    assert_eq!(
        persisted_source.last_track_resolution,
        Some(TrackResolutionSummary {
            total_count: 2,
            resolved_count: 2,
            unavailable_count: 0,
        })
    );
    assert_eq!(stored.music_count, 2);
    assert_eq!(store.get_list_music_ids(&stored.id).unwrap(), replacement_ids);
    drop(store);
}

#[test]
fn favorite_snapshot_persist_failure_rolls_back_source_snapshot_and_track_resolution() {
    let store = memory_store();
    let mut before = collection("favorite-atomic-fail", true);
    before.source_mode = Some("Favorited".to_string());
    before.source_data = Some(favorited_source("rev-old"));
    let before_ids = music_id_vec(&["old-track"]);
    before.music_count = before_ids.len() as i64;
    store.create_music_list_tx(&before, &before_ids).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "CREATE TRIGGER fail_favorite_snapshot_insert \
             BEFORE INSERT ON list_music \
             BEGIN SELECT RAISE(FAIL, 'injected favorite snapshot insert failure'); END",
            [],
        )
        .unwrap();
    }

    let persist = GuardedFavoriteSnapshotPersist {
        input: favorited_snapshot_input(
            "favorite-atomic-fail",
            "rev-new",
            music_id_vec(&["new-track-a", "new-track-b"]),
        ),
        attempt_baseline_source: before.source_data.clone().expect("baseline source"),
    };
    let result = store.replace_favorited_musiclist_snapshot_guarded_tx(&persist);

    assert!(result.is_err());
    {
        let conn = store.conn.lock().unwrap();
        conn.execute("DROP TRIGGER fail_favorite_snapshot_insert", []).unwrap();
    }
    let stored = store.get_music_list(&before.id).unwrap().unwrap();
    assert_eq!(stored.source_data, before.source_data);
    assert_eq!(stored.music_count, before.music_count);
    assert_eq!(store.get_list_music_ids(&stored.id).unwrap(), before_ids);
    drop(store);
}

#[test]
fn favorite_snapshot_guarded_missing_current_does_not_resurrect_deleted_favorite() {
    let store = memory_store();
    let mut before = collection("favorite-no-resurrect", true);
    before.source_mode = Some("Favorited".to_string());
    before.source_data = Some(favorited_source("rev-old"));
    store
        .create_music_list_tx(&before, &music_id_vec(&["old-track"]))
        .unwrap();
    store.delete_music_list(&before.id).unwrap();

    let result = store.replace_favorited_musiclist_snapshot_guarded_tx(&GuardedFavoriteSnapshotPersist {
        input: favorited_snapshot_input(&before.id, "rev-new", music_id_vec(&["new-track"])),
        attempt_baseline_source: before.source_data.clone().expect("baseline source"),
    });

    assert!(result.is_err());
    assert!(store.get_music_list(&before.id).unwrap().is_none());
    drop(store);
}

#[test]
fn favorite_source_guarded_only_updates_source_fields() {
    let store = memory_store();
    let mut before = collection("favorite-source-only", true);
    before.name = "before-name".to_string();
    before.cover = "before-cover".to_string();
    before.description = "before-description".to_string();
    before.note = "before-note".to_string();
    before.sort_by = SortField::Title;
    before.sort_order = SortOrder::Asc;
    before.source_mode = Some("Favorited".to_string());
    before.source_data = Some(favorited_source("rev-old"));
    before.music_count = 7;
    store.create_music_list(&before).unwrap();

    store
        .update_music_list_user_edit(&before.id, |current| {
            Ok(MusicList {
                name: "after-name".into(),
                cover: "after-cover".into(),
                description: "after-description".into(),
                note: "after-note".into(),
                sort_by: SortField::Album,
                sort_order: SortOrder::Desc,
                ..current.clone()
            })
        })
        .unwrap();

    let mut stale_list = before.clone();
    stale_list.name = "stale-name".to_string();
    stale_list.cover = "stale-cover".to_string();
    stale_list.description = "stale-description".to_string();
    stale_list.note = "stale-note".to_string();
    stale_list.sort_by = SortField::Artist;
    stale_list.sort_order = SortOrder::Asc;
    let mut incoming_source = favorited_source("rev-new");
    incoming_source.content_sync_state = ContentSyncState::SyncFailed;
    stale_list.source_data = Some(incoming_source.clone());

    let persisted_source = store
        .update_favorited_musiclist_source_guarded(&stale_list, before.source_data.as_ref().expect("baseline source"))
        .unwrap();

    let stored = store.get_music_list(&before.id).unwrap().unwrap();
    assert_eq!(stored.name, "after-name");
    assert_eq!(stored.cover, "after-cover");
    assert_eq!(stored.description, "after-description");
    assert_eq!(stored.note, "after-note");
    assert_eq!(stored.sort_by, SortField::Album);
    assert_eq!(stored.sort_order, SortOrder::Desc);
    assert_eq!(stored.music_count, before.music_count);
    assert_eq!(stored.source_data.as_ref(), Some(&persisted_source));
    assert_eq!(persisted_source.last_seen_revision_id.as_deref(), Some("rev-new"));
    drop(store);
}

#[test]
fn favorite_notify_guard_ignores_stale_notification_after_newer_source_write() {
    let store = memory_store();
    let newer = chrono::DateTime::UNIX_EPOCH + chrono::Duration::seconds(20);
    let older = chrono::DateTime::UNIX_EPOCH + chrono::Duration::seconds(10);
    let mut before = collection("favorite-notify-stale-guard", true);
    before.source_mode = Some("Favorited".to_string());
    let mut source = favorited_source("rev-current");
    source.updated_at = newer;
    source.content_sync_state = ContentSyncState::Dirty;
    source.source_state = FavoriteSourceState::SourceDeleted;
    source.last_track_resolution = Some(TrackResolutionSummary {
        total_count: 3,
        resolved_count: 2,
        unavailable_count: 1,
    });
    before.source_data = Some(source.clone());
    store.create_music_list(&before).unwrap();

    let result = store
        .apply_favorited_musiclist_notification_guarded(
            &before.id,
            &source.origin_endpoint_id,
            &source.origin_id,
            false,
            older,
        )
        .unwrap();

    assert_eq!(result, None);
    let stored = store.get_music_list(&before.id).unwrap().unwrap();
    assert_eq!(stored.source_data.as_ref(), Some(&source));
    drop(store);
}

#[test]
fn get_list_music_ids_propagates_row_decode_errors() {
    let store = memory_store();
    let list = collection("corrupt-list-music-row", true);
    store.create_music_list(&list).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO list_music (entry_id, list_id, music_id, sort_order) \
             VALUES (?1, ?2, x'80', 1000)",
            rusqlite::params![uuid::Uuid::now_v7().to_string(), &list.id],
        )
        .unwrap();
    }

    assert!(store.get_list_music_ids(&list.id).is_err());
}

#[test]
fn get_list_entry_ids_propagates_row_decode_errors() {
    let store = memory_store();
    let list = collection("corrupt-list-entry-row", true);
    store.create_music_list(&list).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO list_music (entry_id, list_id, music_id, sort_order) \
             VALUES (x'80', ?1, ?2, 1000)",
            rusqlite::params![&list.id, test_music_id("track-a")],
        )
        .unwrap();
    }

    assert!(store.get_list_entry_ids(&list.id).is_err());
}

fn queue(id: &str) -> MusicList {
    MusicList {
        id: id.to_string(),
        kind: ListKind::Queue,
        name: id.to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: true,
        ..Default::default()
    }
}

fn baseline_revision(store: &SqliteStore, list_id: &str) -> u64 {
    store
        .get_music_list_including_hidden(list_id)
        .unwrap()
        .unwrap()
        .baseline_revision
}

fn working_entry_ids(store: &SqliteStore, queue_id: &str) -> Vec<MusicListEntryId> {
    store
        .read_queue_working_order_window(queue_id, 0, 1000)
        .unwrap()
        .into_iter()
        .map(|(entry_id, _)| entry_id)
        .collect()
}

fn authority_revision(store: &SqliteStore, queue_id: &str) -> u64 {
    store
        .get_queue_working_order_meta(queue_id)
        .unwrap()
        .unwrap()
        .authority_revision
}

fn many_music_ids(prefix: &str, count: usize) -> Vec<MusicId> {
    (0..count)
        .map(|index| test_music_id(&format!("{prefix}-{index:02}")))
        .collect()
}

#[test]
fn default_baseline_move_updates_baseline_and_working_order_together() {
    let store = memory_store();
    let queue = queue("move-default-baseline");
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c", "track-d"]))
        .unwrap();
    let before_revision = baseline_revision(&store, &queue.id);
    let entries = store.get_list_entry_ids(&queue.id).unwrap();
    let moved = entries[3].clone();

    store
        .move_queue_entry_with_authority(
            &queue.id,
            &moved,
            &PlaylistMoveTarget::After(entries[0].clone()),
            QueueMoveWriteAuthority::DefaultBaseline,
        )
        .unwrap();

    let expected = vec![entries[0].clone(), moved, entries[1].clone(), entries[2].clone()];
    let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), expected);
    assert_eq!(working_entry_ids(&store, &queue.id), expected);
    assert_eq!(baseline_revision(&store, &queue.id), before_revision + 1);
    assert_eq!(meta.current_base_kind, WorkingBaseKind::DefaultBaseline);
    assert_eq!(meta.origin, WorkingOrderOrigin::BaselineMirrored);
}

#[test]
fn queue_move_advances_authority_revision() {
    let store = memory_store();
    let default_queue = queue("move-authority-default");
    store
        .create_music_list_tx(
            &default_queue,
            &music_id_vec(&["track-a", "track-b", "track-c", "track-d"]),
        )
        .unwrap();
    let entries = store.get_list_entry_ids(&default_queue.id).unwrap();
    let before_revision = authority_revision(&store, &default_queue.id);

    store
        .move_queue_entry_with_authority(
            &default_queue.id,
            &entries[3],
            &PlaylistMoveTarget::Head,
            QueueMoveWriteAuthority::DefaultBaseline,
        )
        .unwrap();

    assert_eq!(authority_revision(&store, &default_queue.id), before_revision + 1);

    let sorted_queue = queue("move-authority-sorted");
    store
        .create_music_list_tx(
            &sorted_queue,
            &music_id_vec(&["track-e", "track-f", "track-g", "track-h"]),
        )
        .unwrap();
    let default_entries = store.get_list_entry_ids(&sorted_queue.id).unwrap();
    let sorted_entries = default_entries.iter().rev().cloned().collect::<Vec<_>>();
    store
        .replace_queue_sorted_baseline_with_entries(
            &sorted_queue.id,
            &sorted_entries,
            &SortField::Title,
            &SortOrder::Desc,
            baseline_revision(&store, &sorted_queue.id),
        )
        .unwrap();
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &sorted_queue.id,
            &sorted_entries,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::SortedBaseline),
        )
        .unwrap();
    let before_revision = authority_revision(&store, &sorted_queue.id);
    store
        .move_queue_entry_with_authority(
            &sorted_queue.id,
            &sorted_entries[3],
            &PlaylistMoveTarget::Head,
            QueueMoveWriteAuthority::SortedBaseline,
        )
        .unwrap();
    assert_eq!(authority_revision(&store, &sorted_queue.id), before_revision + 1);

    let shuffle_queue = queue("move-authority-working-only");
    store
        .create_music_list_tx(
            &shuffle_queue,
            &music_id_vec(&["track-i", "track-j", "track-k", "track-l"]),
        )
        .unwrap();
    let working_entries = store.get_list_entry_ids(&shuffle_queue.id).unwrap();
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &shuffle_queue.id,
            &working_entries.iter().rev().cloned().collect::<Vec<_>>(),
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::DefaultBaseline),
        )
        .unwrap();
    let before_revision = authority_revision(&store, &shuffle_queue.id);
    store
        .move_queue_entry_with_authority(
            &shuffle_queue.id,
            &working_entries[3],
            &PlaylistMoveTarget::Head,
            QueueMoveWriteAuthority::WorkingOrderOnly,
        )
        .unwrap();
    assert_eq!(authority_revision(&store, &shuffle_queue.id), before_revision + 1);
}

#[test]
fn default_baseline_move_rebalances_local_rank_gap() {
    let store = memory_store();
    let queue = queue("move-default-rank-gap");
    store
        .create_music_list_tx(&queue, &many_music_ids("default-gap", 180))
        .unwrap();
    let initial_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let anchor = initial_entries[0].clone();

    for moved in initial_entries.iter().rev().take(140) {
        store
            .move_queue_entry_with_authority(
                &queue.id,
                moved,
                &PlaylistMoveTarget::After(anchor.clone()),
                QueueMoveWriteAuthority::DefaultBaseline,
            )
            .unwrap();
    }

    let reordered_entries = store.get_list_entry_ids(&queue.id).unwrap();
    assert_eq!(reordered_entries.len(), initial_entries.len());
    assert_eq!(reordered_entries.first(), Some(&anchor));
    assert_eq!(working_entry_ids(&store, &queue.id), reordered_entries);
}

#[test]
fn default_baseline_rebalance_expands_when_bounded_window_is_dense() {
    let store = memory_store();
    let queue = queue("move-default-dense-window");
    store
        .create_music_list_tx(&queue, &many_music_ids("default-dense", 180))
        .unwrap();
    let entries = store.get_list_entry_ids(&queue.id).unwrap();
    {
        let conn = store.conn.lock().unwrap();
        for (index, entry_id) in entries.iter().enumerate() {
            conn.execute(
                "UPDATE list_music SET sort_order = ?3 WHERE list_id = ?1 AND entry_id = ?2",
                params![&queue.id, entry_id, index as i64 + 1],
            )
            .unwrap();
        }
    }

    store
        .move_queue_entry_with_authority(
            &queue.id,
            &entries[179],
            &PlaylistMoveTarget::After(entries[80].clone()),
            QueueMoveWriteAuthority::DefaultBaseline,
        )
        .unwrap();

    let reordered_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let anchor_index = reordered_entries
        .iter()
        .position(|entry_id| entry_id == &entries[80])
        .unwrap();
    assert_eq!(reordered_entries.get(anchor_index + 1), Some(&entries[179]));
}

#[test]
fn sorted_baseline_move_updates_sorted_baseline_and_working_order_together() {
    let store = memory_store();
    let queue = queue("move-sorted-baseline");
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c", "track-d"]))
        .unwrap();
    let default_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let sorted_entries = default_entries.iter().rev().cloned().collect::<Vec<_>>();
    store
        .replace_queue_sorted_baseline_with_entries(
            &queue.id,
            &sorted_entries,
            &SortField::Title,
            &SortOrder::Desc,
            baseline_revision(&store, &queue.id),
        )
        .unwrap();
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &sorted_entries,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::SortedBaseline),
        )
        .unwrap();
    let before_revision = baseline_revision(&store, &queue.id);
    let moved = sorted_entries[3].clone();

    store
        .move_queue_entry_with_authority(
            &queue.id,
            &moved,
            &PlaylistMoveTarget::After(sorted_entries[0].clone()),
            QueueMoveWriteAuthority::SortedBaseline,
        )
        .unwrap();

    let expected = vec![
        sorted_entries[0].clone(),
        moved,
        sorted_entries[1].clone(),
        sorted_entries[2].clone(),
    ];
    let meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), default_entries);
    assert_eq!(store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap(), expected);
    assert_eq!(working_entry_ids(&store, &queue.id), expected);
    assert_eq!(baseline_revision(&store, &queue.id), before_revision);
    assert_eq!(meta.current_base_kind, WorkingBaseKind::SortedBaseline);
    assert_eq!(meta.origin, WorkingOrderOrigin::Custom);
}

#[test]
fn sorted_baseline_move_rebalances_local_rank_gap() {
    let store = memory_store();
    let queue = queue("move-sorted-rank-gap");
    store
        .create_music_list_tx(&queue, &many_music_ids("sorted-gap", 180))
        .unwrap();
    let default_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let sorted_entries = default_entries.iter().rev().cloned().collect::<Vec<_>>();
    store
        .replace_queue_sorted_baseline_with_entries(
            &queue.id,
            &sorted_entries,
            &SortField::Title,
            &SortOrder::Desc,
            baseline_revision(&store, &queue.id),
        )
        .unwrap();
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &sorted_entries,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::SortedBaseline),
        )
        .unwrap();
    let anchor = sorted_entries[0].clone();

    for moved in sorted_entries.iter().rev().take(140) {
        store
            .move_queue_entry_with_authority(
                &queue.id,
                moved,
                &PlaylistMoveTarget::After(anchor.clone()),
                QueueMoveWriteAuthority::SortedBaseline,
            )
            .unwrap();
    }

    let reordered_entries = store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap();
    assert_eq!(reordered_entries.len(), sorted_entries.len());
    assert_eq!(reordered_entries.first(), Some(&anchor));
    assert_eq!(working_entry_ids(&store, &queue.id), reordered_entries);
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), default_entries);
}

#[test]
fn sorted_baseline_rebalance_expands_when_bounded_window_is_dense() {
    let store = memory_store();
    let queue = queue("move-sorted-dense-window");
    store
        .create_music_list_tx(&queue, &many_music_ids("sorted-dense", 180))
        .unwrap();
    let default_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let sorted_entries = default_entries.iter().rev().cloned().collect::<Vec<_>>();
    store
        .replace_queue_sorted_baseline_with_entries(
            &queue.id,
            &sorted_entries,
            &SortField::Title,
            &SortOrder::Desc,
            baseline_revision(&store, &queue.id),
        )
        .unwrap();
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &sorted_entries,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::SortedBaseline),
        )
        .unwrap();
    {
        let conn = store.conn.lock().unwrap();
        let revision: i64 = conn
            .query_row(
                "SELECT current_revision FROM queue_sorted_baseline_meta WHERE queue_id = ?1",
                params![&queue.id],
                |row| row.get(0),
            )
            .unwrap();
        for (index, entry_id) in sorted_entries.iter().enumerate() {
            conn.execute(
                    "UPDATE queue_sorted_baseline_entry SET rank = ?4 WHERE queue_id = ?1 AND revision = ?2 AND entry_id = ?3",
                    params![&queue.id, revision, entry_id, index as i64 + 1],
                )
                .unwrap();
        }
    }

    store
        .move_queue_entry_with_authority(
            &queue.id,
            &sorted_entries[179],
            &PlaylistMoveTarget::After(sorted_entries[80].clone()),
            QueueMoveWriteAuthority::SortedBaseline,
        )
        .unwrap();

    let reordered_entries = store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap();
    let anchor_index = reordered_entries
        .iter()
        .position(|entry_id| entry_id == &sorted_entries[80])
        .unwrap();
    assert_eq!(reordered_entries.get(anchor_index + 1), Some(&sorted_entries[179]));
}

#[test]
fn shuffle_ready_move_updates_only_working_order() {
    let store = memory_store();
    let queue = queue("move-shuffle-ready");
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c", "track-d"]))
        .unwrap();
    let default_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let shuffled_entries = vec![
        default_entries[2].clone(),
        default_entries[0].clone(),
        default_entries[3].clone(),
        default_entries[1].clone(),
    ];
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &shuffled_entries,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::DefaultBaseline),
        )
        .unwrap();
    let before_revision = baseline_revision(&store, &queue.id);
    let sorted_before = store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap();
    let moved = shuffled_entries[3].clone();

    store
        .move_queue_entry_with_authority(
            &queue.id,
            &moved,
            &PlaylistMoveTarget::Head,
            QueueMoveWriteAuthority::WorkingOrderOnly,
        )
        .unwrap();

    let expected_working = vec![
        moved,
        shuffled_entries[0].clone(),
        shuffled_entries[1].clone(),
        shuffled_entries[2].clone(),
    ];
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), default_entries);
    assert_eq!(
        store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap(),
        sorted_before
    );
    assert_eq!(working_entry_ids(&store, &queue.id), expected_working);
    assert_eq!(baseline_revision(&store, &queue.id), before_revision);
}

#[test]
fn move_target_head_and_tail_resolve_without_anchor_entry() {
    let store = memory_store();
    let queue = queue("move-head-tail");
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c"]))
        .unwrap();
    let entries = store.get_list_entry_ids(&queue.id).unwrap();

    store
        .move_queue_entry_with_authority(
            &queue.id,
            &entries[2],
            &PlaylistMoveTarget::Head,
            QueueMoveWriteAuthority::DefaultBaseline,
        )
        .unwrap();
    store
        .move_queue_entry_with_authority(
            &queue.id,
            &entries[2],
            &PlaylistMoveTarget::Tail,
            QueueMoveWriteAuthority::DefaultBaseline,
        )
        .unwrap();

    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), entries);
}

#[test]
fn current_playback_queue_move_preserves_stored_order_and_current_entry_anchor() {
    let store = memory_store();
    let queue = queue("move-current-anchor");
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c", "track-d"]))
        .unwrap();
    let entries = store.get_list_entry_ids(&queue.id).unwrap();
    let mut queue_playback_state = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    queue_playback_state.current_entry_id = Some(entries[1].clone());
    store.upsert_queue_playback_state(&queue_playback_state).unwrap();

    store
        .move_queue_entry_with_authority(
            &queue.id,
            &entries[3],
            &PlaylistMoveTarget::Head,
            QueueMoveWriteAuthority::DefaultBaseline,
        )
        .unwrap();

    let queue_playback_state = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    assert_eq!(queue_playback_state.current_entry_id, Some(entries[1].clone()));
    assert_eq!(working_entry_ids(&store, &queue.id).first(), Some(&entries[3]));
}

#[test]
fn shuffle_ready_move_is_discarded_when_order_mode_returns_to_baseline() {
    let store = memory_store();
    let queue = queue("move-shuffle-discard");
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c", "track-d"]))
        .unwrap();
    let default_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let shuffled_entries = vec![
        default_entries[2].clone(),
        default_entries[0].clone(),
        default_entries[3].clone(),
        default_entries[1].clone(),
    ];
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &shuffled_entries,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::DefaultBaseline),
        )
        .unwrap();
    store
        .move_queue_entry_with_authority(
            &queue.id,
            &shuffled_entries[3],
            &PlaylistMoveTarget::Head,
            QueueMoveWriteAuthority::WorkingOrderOnly,
        )
        .unwrap();

    store.reset_queue_working_order_to_baseline(&queue.id).unwrap();

    assert_eq!(working_entry_ids(&store, &queue.id), default_entries);
}

#[test]
fn queue_baseline_revision_defaults_on_creation() {
    let store = memory_store();
    let queue = queue("revision-default");

    store.create_music_list(&queue).unwrap();

    assert_eq!(baseline_revision(&store, &queue.id), 0);
}

#[test]
fn fresh_schema_has_baseline_revision_column() {
    let store = memory_store();
    let conn = store.conn.lock().unwrap();
    let exists: bool = conn
        .prepare("PRAGMA table_info(music_list)")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(1))
        .unwrap()
        .filter_map(Result::ok)
        .any(|column| column == "baseline_revision");

    assert!(exists);
}

#[test]
fn add_playlist_track_bumps_baseline_revision() {
    let store = memory_store();
    let queue = queue("revision-append");
    store.create_music_list(&queue).unwrap();

    store.list_music_append(&queue.id, &music_id_vec(&["track-a"])).unwrap();

    assert_eq!(baseline_revision(&store, &queue.id), 1);
}

#[test]
fn search_playlist_add_db_next_uses_selected_queue_current_entry_and_end_appends() {
    let store = memory_store();
    let queue = queue("search-add-position");
    store
        .batch_insert_music(vec![
            synthetic_music("track-next", None),
            synthetic_music("track-end", None),
        ])
        .unwrap();
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c"]))
        .unwrap();
    let original_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let mut playback = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    playback.current_entry_id = Some(original_entries[1].clone());
    store.upsert_queue_playback_state(&playback).unwrap();

    let next_entry = store
        .insert_queue_music_with_position(&queue.id, &test_music_id("track-next"), QueueInsertPosition::Next)
        .unwrap();
    let end_entry = store
        .insert_queue_music_with_position(&queue.id, &test_music_id("track-end"), QueueInsertPosition::End)
        .unwrap();

    assert_eq!(
        working_entry_ids(&store, &queue.id),
        vec![
            original_entries[0].clone(),
            original_entries[1].clone(),
            next_entry.clone(),
            original_entries[2].clone(),
            end_entry.clone(),
        ]
    );
    assert_eq!(
        store.get_list_entry_ids(&queue.id).unwrap(),
        vec![
            original_entries[0].clone(),
            original_entries[1].clone(),
            next_entry,
            original_entries[2].clone(),
            end_entry,
        ]
    );
    assert_eq!(
        store
            .get_queue_playback_state(&queue.id)
            .unwrap()
            .unwrap()
            .current_entry_id,
        Some(original_entries[1].clone())
    );
}

#[test]
fn search_playlist_add_db_next_without_valid_current_falls_back_to_same_queue_end() {
    let store = memory_store();
    let queue = queue("search-add-no-current");
    store
        .batch_insert_music(vec![synthetic_music("track-next", None)])
        .unwrap();
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b"]))
        .unwrap();
    let original_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let mut playback = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    playback.current_entry_id = None;
    store.upsert_queue_playback_state(&playback).unwrap();
    let playback_before = playback.clone();

    let inserted = store
        .insert_queue_music_with_position(&queue.id, &test_music_id("track-next"), QueueInsertPosition::Next)
        .unwrap();

    assert_eq!(
        working_entry_ids(&store, &queue.id),
        vec![original_entries[0].clone(), original_entries[1].clone(), inserted]
    );
    assert_eq!(
        store.get_queue_playback_state(&queue.id).unwrap(),
        Some(playback_before)
    );
}

#[test]
fn search_playlist_add_db_next_with_foreign_queue_current_falls_back_to_selected_queue_end() {
    let store = memory_store();
    let selected_queue = queue("search-add-invalid-current-selected");
    let foreign_queue = queue("search-add-invalid-current-foreign");
    store
        .batch_insert_music(vec![synthetic_music("track-next", None)])
        .unwrap();
    store
        .create_music_list_tx(&selected_queue, &music_id_vec(&["track-a", "track-b"]))
        .unwrap();
    store
        .create_music_list_tx(&foreign_queue, &music_id_vec(&["track-foreign"]))
        .unwrap();
    let selected_entries = store.get_list_entry_ids(&selected_queue.id).unwrap();
    let foreign_entry = store.get_list_entry_ids(&foreign_queue.id).unwrap().remove(0);
    let mut playback = store.get_queue_playback_state(&selected_queue.id).unwrap().unwrap();
    playback.current_entry_id = Some(foreign_entry);
    store.upsert_queue_playback_state(&playback).unwrap();
    let playback_before = playback.clone();

    let inserted = store
        .insert_queue_music_with_position(
            &selected_queue.id,
            &test_music_id("track-next"),
            QueueInsertPosition::Next,
        )
        .unwrap();

    assert_eq!(
        working_entry_ids(&store, &selected_queue.id),
        vec![selected_entries[0].clone(), selected_entries[1].clone(), inserted]
    );
    assert_eq!(
        store.get_queue_playback_state(&selected_queue.id).unwrap(),
        Some(playback_before)
    );
}

#[test]
fn search_playlist_add_db_empty_queue_keeps_missing_playback_anchor() {
    let store = memory_store();
    let queue = queue("search-add-empty");
    store
        .batch_insert_music(vec![synthetic_music("track-next", None)])
        .unwrap();
    store.create_music_list(&queue).unwrap();
    let playback_before = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    assert_eq!(playback_before.current_entry_id, None);

    let inserted = store
        .insert_queue_music_with_position(&queue.id, &test_music_id("track-next"), QueueInsertPosition::Next)
        .unwrap();

    assert_eq!(working_entry_ids(&store, &queue.id), vec![inserted]);
    assert_eq!(
        store.get_queue_playback_state(&queue.id).unwrap(),
        Some(playback_before)
    );
}

#[test]
fn search_playlist_add_db_next_uses_sorted_baseline_authority() {
    let store = memory_store();
    let queue = queue("search-add-sorted");
    store
        .batch_insert_music(vec![synthetic_music("track-next", None)])
        .unwrap();
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c"]))
        .unwrap();
    let default_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let sorted_entries = default_entries.iter().rev().cloned().collect::<Vec<_>>();
    store
        .replace_queue_sorted_baseline_with_entries(
            &queue.id,
            &sorted_entries,
            &SortField::Title,
            &SortOrder::Desc,
            baseline_revision(&store, &queue.id),
        )
        .unwrap();
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &sorted_entries,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::SortedBaseline),
        )
        .unwrap();
    let mut playback = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    playback.current_entry_id = Some(sorted_entries[1].clone());
    store.upsert_queue_playback_state(&playback).unwrap();

    let inserted = store
        .insert_queue_music_with_position(&queue.id, &test_music_id("track-next"), QueueInsertPosition::Next)
        .unwrap();

    let expected_authority = vec![
        sorted_entries[0].clone(),
        sorted_entries[1].clone(),
        inserted.clone(),
        sorted_entries[2].clone(),
    ];
    assert_eq!(working_entry_ids(&store, &queue.id), expected_authority);
    assert_eq!(
        store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap(),
        expected_authority
    );
    assert_eq!(
        store.get_list_entry_ids(&queue.id).unwrap(),
        vec![
            default_entries[0].clone(),
            default_entries[1].clone(),
            default_entries[2].clone(),
            inserted,
        ]
    );
}

#[test]
fn search_playlist_add_db_next_uses_shuffle_working_order_authority() {
    let store = memory_store();
    let queue = queue("search-add-shuffle");
    store
        .batch_insert_music(vec![synthetic_music("track-next", None)])
        .unwrap();
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c"]))
        .unwrap();
    let default_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let shuffled_entries = vec![
        default_entries[2].clone(),
        default_entries[0].clone(),
        default_entries[1].clone(),
    ];
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &shuffled_entries,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::DefaultBaseline),
        )
        .unwrap();
    let mut playback = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    playback.order_mode = PlaybackOrderMode::Shuffle;
    playback.current_entry_id = Some(shuffled_entries[1].clone());
    playback.shuffle_seed = Some(7);
    playback.shuffle_base_kind = Some(WorkingBaseKind::DefaultBaseline);
    store.upsert_queue_playback_state(&playback).unwrap();

    let inserted = store
        .insert_queue_music_with_position(&queue.id, &test_music_id("track-next"), QueueInsertPosition::Next)
        .unwrap();

    assert_eq!(
        working_entry_ids(&store, &queue.id),
        vec![
            shuffled_entries[0].clone(),
            shuffled_entries[1].clone(),
            inserted.clone(),
            shuffled_entries[2].clone(),
        ]
    );
    assert_eq!(
        store.get_list_entry_ids(&queue.id).unwrap(),
        vec![
            default_entries[0].clone(),
            default_entries[1].clone(),
            default_entries[2].clone(),
            inserted,
        ]
    );
    let playback = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    assert_eq!(playback.order_mode, PlaybackOrderMode::Shuffle);
    assert_eq!(playback.current_entry_id, Some(shuffled_entries[1].clone()));
    assert_eq!(playback.shuffle_seed, Some(7));
    assert_eq!(playback.shuffle_base_kind, Some(WorkingBaseKind::DefaultBaseline));
}

#[test]
fn remove_playlist_track_bumps_baseline_revision() {
    let store = memory_store();
    let queue = queue("revision-remove");
    store.create_music_list(&queue).unwrap();
    store
        .list_music_append(&queue.id, &music_id_vec(&["track-a", "track-b"]))
        .unwrap();
    let entry = store.get_list_entry_ids(&queue.id).unwrap().remove(0);

    assert!(store.remove_list_entry_from_playlist(&queue.id, &entry).unwrap());

    assert_eq!(baseline_revision(&store, &queue.id), 2);
}

#[test]
fn playlist_authority_rejects_non_queue_and_hidden_queue_without_writes() {
    let store = memory_store();
    let mut collection = collection("playlist-authority-collection", true);
    let mut hidden_queue = queue("playlist-authority-hidden");
    hidden_queue.is_visible = false;
    store.create_music_list(&collection).unwrap();
    store.create_music_list(&hidden_queue).unwrap();
    store
        .list_music_append(&hidden_queue.id, &music_id_vec(&["hidden-track"]))
        .unwrap();
    let hidden_entry = store.get_list_entry_ids(&hidden_queue.id).unwrap().remove(0);

    for list in [&mut collection, &mut hidden_queue] {
        let before = store.get_music_list_including_hidden(&list.id).unwrap();
        let error = store
            .delete_visible_queue_tx(&list.id)
            .expect_err("non-Queue and hidden Queue must be rejected");
        assert!(error.to_string().contains("playlist_delete_requires_visible_queue"));
        assert_eq!(store.get_music_list_including_hidden(&list.id).unwrap(), before);
    }
    let hidden_before_remove = store.get_music_list_including_hidden(&hidden_queue.id).unwrap();
    let error = store
        .remove_visible_queue_entry_tx(&hidden_queue.id, &hidden_entry)
        .expect_err("hidden Queue track removal must be rejected");
    assert!(error.to_string().contains("playlist_delete_requires_visible_queue"));
    assert_eq!(
        store.get_music_list_including_hidden(&hidden_queue.id).unwrap(),
        hidden_before_remove
    );
    assert_eq!(store.get_list_entry_ids(&hidden_queue.id).unwrap(), vec![hidden_entry]);
}

#[test]
fn playlist_authority_allows_visible_source_backed_queues() {
    let store = memory_store();
    let mut album_queue = queue("playlist-authority-album");
    album_queue.source_type = SourceType::Album;
    album_queue.source_mode = Some("Derived".to_string());
    album_queue.source_data = Some(favorited_source("sha256:source-backed"));
    let mut library_queue = queue("playlist-authority-library");
    library_queue.source_type = SourceType::Library;
    store.create_music_list(&album_queue).unwrap();
    store.create_music_list(&library_queue).unwrap();
    store
        .list_music_append(
            &library_queue.id,
            &music_id_vec(&["library-track-a", "library-track-b"]),
        )
        .unwrap();
    let library_entry = store.get_list_entry_ids(&library_queue.id).unwrap().remove(0);

    store.delete_visible_queue_tx(&album_queue.id).unwrap();
    let outcome = store
        .remove_visible_queue_entry_tx(&library_queue.id, &library_entry)
        .unwrap();

    assert!(
        store
            .get_music_list_including_hidden(&album_queue.id)
            .unwrap()
            .is_none()
    );
    assert_eq!(
        outcome,
        crate::db::RemoveQueueEntryOutcome::QueueUpdated { remaining_count: 1 }
    );
}

#[test]
fn playlist_authority_allows_local_queue_delete() {
    let store = memory_store();
    let queue = queue("playlist-authority-local");
    store.create_music_list(&queue).unwrap();
    store.list_music_append(&queue.id, &music_id_vec(&["track-a"])).unwrap();

    store.delete_visible_queue_tx(&queue.id).unwrap();

    assert!(store.get_music_list_including_hidden(&queue.id).unwrap().is_none());
    assert!(store.get_list_entry_ids(&queue.id).unwrap().is_empty());
}

#[test]
fn playlist_track_authority_is_atomic_and_deletes_last_local_queue_entry() {
    let store = memory_store();
    let queue = queue("playlist-track-authority");
    let collection = collection("playlist-track-collection", true);
    store.create_music_list(&queue).unwrap();
    store.create_music_list(&collection).unwrap();
    store
        .list_music_append(&queue.id, &music_id_vec(&["queue-track"]))
        .unwrap();
    store
        .list_music_append(&collection.id, &music_id_vec(&["collection-track"]))
        .unwrap();
    let queue_entry = store.get_list_entry_ids(&queue.id).unwrap().remove(0);
    let collection_entry = store.get_list_entry_ids(&collection.id).unwrap().remove(0);

    let error = store
        .remove_visible_queue_entry_tx(&collection.id, &collection_entry)
        .expect_err("Collection entry removal must be rejected");
    assert!(error.to_string().contains("playlist_delete_requires_visible_queue"));
    assert_eq!(
        store.get_list_entry_ids(&collection.id).unwrap(),
        vec![collection_entry]
    );

    let outcome = store.remove_visible_queue_entry_tx(&queue.id, &queue_entry).unwrap();
    assert_eq!(outcome, crate::db::RemoveQueueEntryOutcome::QueueDeleted);
    assert!(store.get_music_list_including_hidden(&queue.id).unwrap().is_none());
}

#[test]
fn playlist_track_removal_atomically_updates_all_queue_projections() {
    let store = memory_store();
    let queue = queue("playlist-track-projections");
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c"]))
        .unwrap();
    let entries = store.get_list_entry_ids(&queue.id).unwrap();
    let reversed = entries.iter().rev().cloned().collect::<Vec<_>>();
    store
        .replace_queue_sorted_baseline_with_entries(
            &queue.id,
            &reversed,
            &SortField::Title,
            &SortOrder::Desc,
            baseline_revision(&store, &queue.id),
        )
        .unwrap();
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &reversed,
            WorkingOrderOrigin::Custom,
            Some(WorkingBaseKind::SortedBaseline),
        )
        .unwrap();
    let mut playback = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    playback.current_entry_id = Some(entries[1].clone());
    playback.last_entry_id = Some(entries[2].clone());
    store.upsert_queue_playback_state(&playback).unwrap();
    let revision_before = baseline_revision(&store, &queue.id);

    let outcome = store.remove_visible_queue_entry_tx(&queue.id, &entries[1]).unwrap();

    assert_eq!(
        outcome,
        crate::db::RemoveQueueEntryOutcome::QueueUpdated { remaining_count: 2 }
    );
    assert_eq!(
        store.get_list_entry_ids(&queue.id).unwrap(),
        vec![entries[0].clone(), entries[2].clone()]
    );
    assert_eq!(
        working_entry_ids(&store, &queue.id),
        vec![entries[2].clone(), entries[0].clone()]
    );
    assert_eq!(
        store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap(),
        vec![entries[2].clone(), entries[0].clone()]
    );
    assert_eq!(baseline_revision(&store, &queue.id), revision_before + 1);
    let stored = store.get_music_list_including_hidden(&queue.id).unwrap().unwrap();
    assert_eq!(stored.music_count, 2);
    let playback = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    assert_eq!(playback.current_entry_id, Some(entries[0].clone()));
    assert_eq!(playback.last_entry_id, Some(entries[2].clone()));
}

#[test]
fn unfavorite_authority_revalidates_favorited_state_before_delete() {
    let store = memory_store();
    let favorited = favorited_snapshot_input("unfavorite-authority", "sha256:favorite", vec![]).musiclist;
    store.create_music_list(&favorited).unwrap();

    let mut converted = favorited.clone();
    converted.source_mode = None;
    converted.source_data = None;
    store.update_music_list(&converted).unwrap();

    let error = store
        .delete_favorited_musiclist_tx(&converted.id, favorited.source_data.as_ref().unwrap())
        .expect_err("converted local Collection must survive late unfavorite completion");
    assert!(error.to_string().contains("musiclist_unfavorite_requires_favorited"));
    assert_eq!(
        store.get_music_list_including_hidden(&converted.id).unwrap(),
        Some(converted)
    );
}

#[test]
fn unfavorite_authority_rejects_a_changed_favorite_source_without_deleting() {
    let store = memory_store();
    let favorited = favorited_snapshot_input("unfavorite-source-cas", "sha256:source-a", vec![]).musiclist;
    let expected_source = favorited.source_data.clone().unwrap();
    store.create_music_list(&favorited).unwrap();
    let mut changed = favorited.clone();
    let mut source_b = expected_source.clone();
    source_b.origin_endpoint_id = "endpoint-b".to_string();
    source_b.origin_id = "remote-list-b".to_string();
    changed.source_data = Some(source_b);
    store.update_music_list(&changed).unwrap();

    let error = store
        .delete_favorited_musiclist_tx(&changed.id, &expected_source)
        .expect_err("late unfavorite for source A must not delete source B");

    assert!(error.to_string().contains("musiclist_unfavorite_source_changed"));
    assert_eq!(
        store.get_music_list_including_hidden(&changed.id).unwrap(),
        Some(changed)
    );
}

#[test]
fn atomic_musiclist_subscribe_requires_a_public_shareable_target() {
    let store = memory_store();
    let private = collection("atomic-subscribe-private", true);
    let mut shared = collection("atomic-subscribe-shared", true);
    shared.shared = true;
    store.create_music_list(&private).unwrap();
    store.create_music_list(&shared).unwrap();

    assert_eq!(
        store.subscribe_shared_musiclist_tx(&private.id, "subscriber-a"),
        Err(crate::db::MusiclistSubscribeError::NotSubscribable)
    );
    assert!(store.get_subscribers("musiclist", &private.id).unwrap().is_empty());
    store.subscribe_shared_musiclist_tx(&shared.id, "subscriber-a").unwrap();
    store.subscribe_shared_musiclist_tx(&shared.id, "subscriber-a").unwrap();
    assert_eq!(
        store.get_subscribers("musiclist", &shared.id).unwrap(),
        vec!["subscriber-a"]
    );
}

#[test]
fn atomic_musiclist_subscribe_and_delete_are_linearized_without_orphans() {
    let store = memory_store();
    let mut shared = collection("atomic-subscribe-delete", true);
    shared.shared = true;
    store.create_music_list(&shared).unwrap();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

    std::thread::scope(|scope| {
        let subscribe_store = store.clone();
        let delete_store = store.clone();
        let shared_id = shared.id.clone();
        let subscribe_barrier = barrier.clone();
        let delete_barrier = barrier.clone();
        let delete_id = shared.id.clone();
        let subscribe = scope.spawn(move || {
            subscribe_barrier.wait();
            subscribe_store.subscribe_shared_musiclist_tx(&shared_id, "subscriber-race")
        });
        let delete = scope.spawn(move || {
            delete_barrier.wait();
            delete_store.delete_local_musiclist_tx(&delete_id, "different-default-id")
        });
        let subscribe_result = subscribe.join().unwrap();
        delete.join().unwrap().unwrap();
        assert!(
            subscribe_result.is_ok() || subscribe_result == Err(crate::db::MusiclistSubscribeError::NotSubscribable)
        );
    });

    assert!(store.get_music_list_including_hidden(&shared.id).unwrap().is_none());
    assert!(store.get_subscribers("musiclist", &shared.id).unwrap().is_empty());
}

#[test]
fn replace_all_bumps_baseline_revision() {
    let store = memory_store();
    let queue = queue("revision-replace-all");
    store.create_music_list(&queue).unwrap();

    store
        .list_music_replace_all(&queue.id, &music_id_vec(&["track-a"]))
        .unwrap();

    assert_eq!(baseline_revision(&store, &queue.id), 1);
}

#[test]
fn replace_all_syncs_music_count_metadata() {
    let store = memory_store();
    let queue = queue("revision-replace-all-count");
    store.create_music_list(&queue).unwrap();

    store
        .list_music_replace_all(&queue.id, &music_id_vec(&["track-a", "track-b"]))
        .unwrap();

    let updated = store.get_music_list_including_hidden(&queue.id).unwrap().unwrap();
    assert_eq!(updated.music_count, 2);

    store.list_music_replace_all(&queue.id, &[]).unwrap();

    let cleared = store.get_music_list_including_hidden(&queue.id).unwrap().unwrap();
    assert_eq!(cleared.music_count, 0);
}

#[test]
fn replace_all_snapshot_only_skips_queue_runtime_sync() {
    let store = memory_store();
    let queue = queue("snapshot-only-browse-mirror");
    store.create_music_list(&queue).unwrap();

    store
        .list_music_replace_all_snapshot_only(&queue.id, &music_id_vec(&["track-a", "track-b"]))
        .unwrap();

    assert_eq!(
        store.get_list_music_ids(&queue.id).unwrap(),
        music_id_vec(&["track-a", "track-b"])
    );
    assert_eq!(baseline_revision(&store, &queue.id), 1);
    assert!(working_entry_ids(&store, &queue.id).is_empty());
    assert_eq!(
        store
            .get_queue_playback_state(&queue.id)
            .unwrap()
            .unwrap()
            .current_entry_id,
        None
    );
}

#[test]
fn save_playlist_as_musiclist_initializes_baseline_revision() {
    let store = memory_store();
    let collection = collection("revision-collection", true);

    store
        .create_music_list_tx(&collection, &music_id_vec(&["track-a", "track-b"]))
        .unwrap();

    assert_eq!(baseline_revision(&store, &collection.id), 1);
}

#[test]
fn remote_library_workspace_snapshot_initializes_independent_baseline_revision() {
    let store = memory_store();
    let source = MusicList {
        id: "remote-source".to_string(),
        source_type: SourceType::RemoteLibraryBrowseMirror,
        ..queue("remote-source")
    };
    let snapshot = MusicList {
        id: "remote-snapshot".to_string(),
        source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
        ..queue("remote-snapshot")
    };
    store
        .create_music_list_tx(&source, &music_id_vec(&["track-a"]))
        .unwrap();
    store
        .create_music_list_tx(&snapshot, &music_id_vec(&["track-a", "track-b"]))
        .unwrap();

    assert_eq!(baseline_revision(&store, &source.id), 1);
    assert_eq!(baseline_revision(&store, &snapshot.id), 1);
}

#[test]
fn copy_to_zone_snapshot_initializes_independent_baseline_revision() {
    let store = memory_store();
    let source = queue("copy-source");
    let snapshot = queue("copy-snapshot");
    store
        .create_music_list_tx(&source, &music_id_vec(&["track-a"]))
        .unwrap();
    store
        .create_music_list_tx(&snapshot, &music_id_vec(&["track-a", "track-b"]))
        .unwrap();

    assert_eq!(baseline_revision(&store, &source.id), 1);
    assert_eq!(baseline_revision(&store, &snapshot.id), 1);
}

#[test]
fn replace_all_rebuilds_queue_state_back_to_default_baseline_contract() {
    let store = memory_store();
    let queue = queue("replace-all-resets-queue-state");
    store
        .create_music_list_tx(&queue, &music_id_vec(&["track-a", "track-b", "track-c"]))
        .unwrap();

    let initial_entries = store.get_list_entry_ids(&queue.id).unwrap();
    let reversed = initial_entries.iter().rev().cloned().collect::<Vec<_>>();
    store
        .replace_queue_sorted_baseline_with_entries(
            &queue.id,
            &reversed,
            &SortField::Title,
            &SortOrder::Desc,
            baseline_revision(&store, &queue.id),
        )
        .unwrap();
    store
        .replace_queue_working_order_with_entries_and_base_kind(
            &queue.id,
            &reversed,
            WorkingOrderOrigin::Custom,
            Some(lianyin_share::structs::playlist_order::WorkingBaseKind::SortedBaseline),
        )
        .unwrap();
    let mut playback_state = store.get_queue_playback_state(&queue.id).unwrap().unwrap();
    playback_state.order_mode = lianyin_share::structs::player_state::PlaybackOrderMode::Shuffle;
    playback_state.current_entry_id = reversed.first().cloned();
    playback_state.last_entry_id = reversed.get(1).cloned();
    playback_state.shuffle_seed = Some(7);
    playback_state.shuffle_base_kind = Some(lianyin_share::structs::playlist_order::WorkingBaseKind::SortedBaseline);
    store.upsert_queue_playback_state(&playback_state).unwrap();

    store
        .list_music_replace_all(&queue.id, &music_id_vec(&["track-d", "track-e"]))
        .unwrap();

    let working_meta = store.get_queue_working_order_meta(&queue.id).unwrap().unwrap();
    let working_entries = store.read_queue_working_order_window(&queue.id, 0, 10).unwrap();
    let sorted_meta = store.get_queue_sorted_baseline_meta(&queue.id).unwrap().unwrap();
    let sorted_entries = store.read_queue_sorted_baseline_entry_ids(&queue.id).unwrap();
    let queue_playback_state = store.get_queue_playback_state(&queue.id).unwrap().unwrap();

    assert_eq!(working_meta.origin, WorkingOrderOrigin::BaselineMirrored);
    assert_eq!(
        working_meta.current_base_kind,
        lianyin_share::structs::playlist_order::WorkingBaseKind::DefaultBaseline
    );
    assert_eq!(sorted_meta.sort_field, SortField::SortOrder);
    assert_eq!(sorted_meta.sort_order, SortOrder::Asc);
    assert_eq!(working_entries.len(), 2);
    assert_eq!(sorted_entries.len(), 2);
    assert_eq!(
        queue_playback_state.order_mode,
        lianyin_share::structs::player_state::PlaybackOrderMode::Sequential
    );
    assert!(queue_playback_state.current_entry_id.is_some());
    assert!(queue_playback_state.last_entry_id.is_none());
    assert_eq!(queue_playback_state.shuffle_base_kind, None);
    assert_eq!(queue_playback_state.shuffle_seed, None);
}

#[test]
fn hidden_collection_is_filtered_from_get_collections() {
    let store = memory_store();

    store.create_music_list(&collection("visible", true)).unwrap();
    store.create_music_list(&collection("hidden", false)).unwrap();

    let collections = store.get_music_lists_by_kind(&ListKind::Collection).unwrap();
    let ids: Vec<_> = collections.into_iter().map(|ml| ml.id).collect();
    assert_eq!(ids, vec!["visible".to_string()]);

    let all = store
        .get_music_lists_by_kind_including_hidden(&ListKind::Collection)
        .unwrap();
    let all_ids: Vec<_> = all.into_iter().map(|ml| ml.id).collect();
    assert!(all_ids.contains(&"hidden".to_string()));
}

#[test]
fn hidden_collection_is_hidden_from_get_music_list_by_default() {
    let store = memory_store();

    let hidden = collection("hidden-detail", false);
    store.create_music_list(&hidden).unwrap();

    assert!(store.get_music_list("hidden-detail").unwrap().is_none());
    assert!(
        store
            .get_music_list_including_hidden("hidden-detail")
            .unwrap()
            .is_some()
    );
}

#[test]
fn hidden_collection_cannot_be_queried_via_public_track_query() {
    let store = memory_store();

    let hidden = collection("hidden-tracks", false);
    store.create_music_list(&hidden).unwrap();

    let err = store.query_list_tracks("hidden-tracks", 0, 10, None, None).unwrap_err();
    assert!(err.to_string().contains("MusicList not found"));
}

#[test]
fn visible_collection_update_does_not_change_visibility() {
    let store = memory_store();

    let mut visible = collection("visible-update", true);
    store.create_music_list(&visible).unwrap();

    visible.name = "updated-name".to_string();
    visible.is_visible = false;
    store.update_music_list(&visible).unwrap();

    let updated = store.get_music_list("visible-update").unwrap().unwrap();
    assert_eq!(updated.name, "updated-name");
    assert!(updated.is_visible);

    let updated = store
        .get_music_list_including_hidden("visible-update")
        .unwrap()
        .unwrap();
    assert_eq!(updated.name, "updated-name");
    assert!(updated.is_visible);
}

#[test]
fn music_list_user_edit_update_preserves_concurrent_semantic_changes() {
    let store = memory_store();

    let mut existing = collection("user-edit-update", true);
    existing.name = "before-edit".to_string();
    existing.cover = "before-cover".to_string();
    existing.sort_by = SortField::Title;
    existing.sort_order = SortOrder::Asc;
    existing.shared = false;
    existing.source_type = SourceType::Explicit;
    existing.source_filter = Some(serde_json::json!({ "state": "before" }));
    existing.source_mode = None;
    existing.source_data = None;
    existing.music_count = 1;
    store.create_music_list(&existing).unwrap();

    let mut concurrent = existing.clone();
    concurrent.shared = true;
    concurrent.source_type = SourceType::RemoteLibraryWorkspaceSnapshot;
    concurrent.source_filter = Some(serde_json::json!({ "state": "concurrent" }));
    concurrent.source_mode = Some("Favorited".to_string());
    concurrent.source_data = Some(ContentSource {
        auto_update: true,
        origin_endpoint_id: "endpoint-a".to_string(),
        origin_id: "remote-list-a".to_string(),
        origin_display_name: "Endpoint A".to_string(),
        mode: SharedContentMode::Favorited,
        ..Default::default()
    });
    concurrent.music_count = 7;
    store.update_music_list(&concurrent).unwrap();

    store
        .update_music_list_user_edit(&existing.id, |current| {
            Ok(MusicList {
                name: "after-edit".into(),
                cover: "after-cover".into(),
                description: "after-description".into(),
                note: "after-note".into(),
                sort_by: SortField::Album,
                sort_order: SortOrder::Desc,
                ..current.clone()
            })
        })
        .unwrap();

    let stored = store.get_music_list(&existing.id).unwrap().unwrap();
    assert_eq!(stored.name, "after-edit");
    assert_eq!(stored.cover, "after-cover");
    assert_eq!(stored.description, "after-description");
    assert_eq!(stored.note, "after-note");
    assert_eq!(stored.sort_by, SortField::Album);
    assert_eq!(stored.sort_order, SortOrder::Desc);
    assert!(stored.shared);
    assert_eq!(stored.source_type, SourceType::RemoteLibraryWorkspaceSnapshot);
    assert_eq!(stored.source_filter, Some(serde_json::json!({ "state": "concurrent" })));
    assert_eq!(stored.source_mode.as_deref(), Some("Favorited"));
    assert_eq!(stored.source_data, concurrent.source_data);
    assert_eq!(stored.music_count, 7);
    assert!(stored.is_visible);
}

#[test]
fn hidden_collection_cannot_be_updated_via_public_update() {
    let store = memory_store();

    let mut hidden = collection("hidden-blocked-update", false);
    store.create_music_list(&hidden).unwrap();

    hidden.name = "should-not-update".to_string();
    let err = store.update_music_list(&hidden).unwrap_err();
    assert!(err.to_string().contains("MusicList not found"));

    let stored = store
        .get_music_list_including_hidden("hidden-blocked-update")
        .unwrap()
        .unwrap();
    assert_eq!(stored.name, "list-hidden-blocked-update");
}

#[test]
fn hidden_collection_cannot_be_deleted_via_public_delete() {
    let store = memory_store();

    let hidden = collection("hidden-blocked-delete", false);
    store.create_music_list(&hidden).unwrap();

    let err = store.delete_music_list("hidden-blocked-delete").unwrap_err();
    assert!(err.to_string().contains("MusicList not found"));
    assert!(
        store
            .get_music_list_including_hidden("hidden-blocked-delete")
            .unwrap()
            .is_some()
    );
}

#[test]
fn cleanup_hidden_import_drafts_deletes_only_hidden_explicit_collections() {
    let store = memory_store();

    let hidden_import = collection("hidden-import", false);
    let visible_collection = collection("visible-collection", true);
    let hidden_queue = MusicList {
        id: "hidden-queue".to_string(),
        kind: ListKind::Queue,
        name: "hidden-queue".to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: false,
        ..Default::default()
    };
    let hidden_library_collection = MusicList {
        id: "hidden-library".to_string(),
        kind: ListKind::Collection,
        name: "hidden-library".to_string(),
        source_type: SourceType::Library,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: false,
        ..Default::default()
    };

    store.create_music_list(&hidden_import).unwrap();
    store.create_music_list(&visible_collection).unwrap();
    store.create_music_list(&hidden_queue).unwrap();
    store.create_music_list(&hidden_library_collection).unwrap();

    let deleted = store.delete_all_hidden_import_drafts().unwrap();
    assert_eq!(deleted, 1);
    assert!(
        store
            .get_music_list_including_hidden("hidden-import")
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .get_music_list_including_hidden("visible-collection")
            .unwrap()
            .is_some()
    );
    assert!(store.get_music_list_including_hidden("hidden-queue").unwrap().is_some());
    assert!(
        store
            .get_music_list_including_hidden("hidden-library")
            .unwrap()
            .is_some()
    );
}

#[test]
fn explicit_queue_snapshot_returns_ids_in_sort_order() {
    let store = memory_store();

    let queue = MusicList {
        id: "queue-snapshot".to_string(),
        kind: ListKind::Queue,
        name: "queue-snapshot".to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: true,
        ..Default::default()
    };

    store.create_music_list(&queue).unwrap();
    store
        .list_music_replace_all(&queue.id, &music_id_vec(&["track-b", "track-a", "track-c"]))
        .unwrap();

    let ids = store.get_list_music_ids(&queue.id).unwrap();
    assert_eq!(ids, music_id_vec(&["track-b", "track-a", "track-c"]));
}

#[test]
fn queue_track_query_uses_persisted_sort_order_for_library_queue() {
    let store = memory_store();

    store
        .batch_insert_music(vec![
            Music {
                meta: MusicMeta {
                    id: test_music_id("track-a"),
                    hash: "hash-a".to_string(),
                    title: "A Song".to_string(),
                    artist: "Artist A".to_string(),
                    album: "Album".to_string(),
                    album_artist: "Artist A".to_string(),
                    origin_type: "Local".to_string(),
                    ..Default::default()
                },
                detail: Default::default(),
                private: Default::default(),
            },
            Music {
                meta: MusicMeta {
                    id: test_music_id("track-b"),
                    hash: "hash-b".to_string(),
                    title: "B Song".to_string(),
                    artist: "Artist B".to_string(),
                    album: "Album".to_string(),
                    album_artist: "Artist B".to_string(),
                    origin_type: "Local".to_string(),
                    ..Default::default()
                },
                detail: Default::default(),
                private: Default::default(),
            },
        ])
        .unwrap();

    let queue = MusicList {
        id: "library-queue".to_string(),
        kind: ListKind::Queue,
        name: "library-queue".to_string(),
        source_type: SourceType::Library,
        sort_by: SortField::Title,
        sort_order: SortOrder::Desc,
        shared: false,
        is_visible: true,
        ..Default::default()
    };

    store.create_music_list(&queue).unwrap();
    store
        .list_music_replace_all(&queue.id, &music_id_vec(&["track-b", "track-a"]))
        .unwrap();

    let page = store.query_list_tracks(&queue.id, 0, 10, None, None).unwrap();
    let ids: Vec<_> = page.items.into_iter().map(|music| music.id).collect();
    assert_eq!(ids, music_id_vec(&["track-b", "track-a"]));
}

#[test]
fn explicit_collection_track_query_still_reads_junction_rows() {
    let store = memory_store();

    store
        .batch_insert_music(vec![
            Music {
                meta: MusicMeta {
                    id: test_music_id("track-c"),
                    hash: "hash-c".to_string(),
                    title: "C Song".to_string(),
                    artist: "Artist C".to_string(),
                    album: "Album".to_string(),
                    album_artist: "Artist C".to_string(),
                    origin_type: "Local".to_string(),
                    ..Default::default()
                },
                detail: Default::default(),
                private: Default::default(),
            },
            Music {
                meta: MusicMeta {
                    id: test_music_id("track-d"),
                    hash: "hash-d".to_string(),
                    title: "D Song".to_string(),
                    artist: "Artist D".to_string(),
                    album: "Album".to_string(),
                    album_artist: "Artist D".to_string(),
                    origin_type: "Local".to_string(),
                    ..Default::default()
                },
                detail: Default::default(),
                private: Default::default(),
            },
        ])
        .unwrap();

    let collection = MusicList {
        id: "explicit-collection".to_string(),
        kind: ListKind::Collection,
        name: "explicit-collection".to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: true,
        ..Default::default()
    };

    store.create_music_list(&collection).unwrap();
    store
        .list_music_replace_all(&collection.id, &music_id_vec(&["track-d", "track-c"]))
        .unwrap();

    let page = store.query_list_tracks(&collection.id, 0, 10, None, None).unwrap();
    let ids: Vec<_> = page.items.into_iter().map(|music| music.id).collect();
    assert_eq!(ids, music_id_vec(&["track-d", "track-c"]));
}

#[test]
fn explicit_queue_can_be_found_by_musiclist_source_filter() {
    let store = memory_store();

    let queue = MusicList {
        id: "musiclist-queue".to_string(),
        kind: ListKind::Queue,
        name: "Focus Mix".to_string(),
        source_type: SourceType::Explicit,
        source_filter: Some(serde_json::json!({
            "musiclist_id": "musiclist-1",
        })),
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: true,
        ..Default::default()
    };

    store.create_music_list(&queue).unwrap();

    let found = store
        .find_queue_by_source(
            &SourceType::Explicit,
            &serde_json::json!({
                "musiclist_id": "musiclist-1",
            }),
        )
        .unwrap()
        .unwrap();

    assert_eq!(found.id, queue.id);
    assert_eq!(found.source_filter, queue.source_filter);
}

#[test]
fn remote_library_source_lookup_distinguishes_browse_mirror_and_workspace_snapshot() {
    let store = memory_store();
    let source_filter = serde_json::json!({
        "endpoint_id": "endpoint-a",
        "library_id": "library-a",
    });
    let browse = MusicList {
        id: "remote-browse".to_string(),
        kind: ListKind::Queue,
        source_type: SourceType::RemoteLibraryBrowseMirror,
        source_filter: Some(source_filter.clone()),
        ..queue("remote-browse")
    };
    let snapshot = MusicList {
        id: "remote-snapshot".to_string(),
        kind: ListKind::Queue,
        source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
        source_filter: Some(source_filter.clone()),
        ..queue("remote-snapshot")
    };
    store.create_music_list(&browse).unwrap();
    store.create_music_list(&snapshot).unwrap();

    let found_browse = store
        .find_queue_by_source(&SourceType::RemoteLibraryBrowseMirror, &source_filter)
        .unwrap()
        .unwrap();
    let found_snapshot = store
        .find_queue_by_source(&SourceType::RemoteLibraryWorkspaceSnapshot, &source_filter)
        .unwrap()
        .unwrap();

    assert_eq!(found_browse.id, browse.id);
    assert_eq!(found_snapshot.id, snapshot.id);
}

#[test]
fn local_library_source_lookup_distinguishes_directory_and_all_subtree() {
    let store = memory_store();
    let directory_filter = serde_json::json!({
        "library_id": "library-a",
        "include_children": false,
        "play_scope": "directory",
    });
    let all_subtree_filter = serde_json::json!({
        "library_id": "library-a",
        "include_children": true,
        "play_scope": "all_subtree",
    });
    let directory = MusicList {
        id: "local-library-directory".to_string(),
        kind: ListKind::Queue,
        source_type: SourceType::Library,
        source_filter: Some(directory_filter.clone()),
        ..queue("local-library-directory")
    };
    let all_subtree = MusicList {
        id: "local-library-all-subtree".to_string(),
        kind: ListKind::Queue,
        source_type: SourceType::Library,
        source_filter: Some(all_subtree_filter.clone()),
        ..queue("local-library-all-subtree")
    };
    store.create_music_list(&directory).unwrap();
    store.create_music_list(&all_subtree).unwrap();

    let found_directory = store
        .find_queue_by_source(&SourceType::Library, &directory_filter)
        .unwrap()
        .unwrap();
    let found_all_subtree = store
        .find_queue_by_source(&SourceType::Library, &all_subtree_filter)
        .unwrap()
        .unwrap();

    assert_eq!(found_directory.id, directory.id);
    assert_eq!(found_all_subtree.id, all_subtree.id);
}

#[test]
fn remote_library_workspace_snapshot_lookup_distinguishes_directory_and_all_subtree() {
    let store = memory_store();
    let directory_filter = serde_json::json!({
        "endpoint_id": "endpoint-a",
        "library_id": "library-a",
        "include_children": false,
        "play_scope": "directory",
        "sort": {
            "field": "title",
            "order": "asc",
        },
    });
    let all_subtree_filter = serde_json::json!({
        "endpoint_id": "endpoint-a",
        "library_id": "library-a",
        "include_children": true,
        "play_scope": "all_subtree",
        "sort": {
            "field": "title",
            "order": "asc",
        },
    });
    let directory = MusicList {
        id: "remote-library-directory".to_string(),
        kind: ListKind::Queue,
        source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
        source_filter: Some(directory_filter.clone()),
        ..queue("remote-library-directory")
    };
    let all_subtree = MusicList {
        id: "remote-library-all-subtree".to_string(),
        kind: ListKind::Queue,
        source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
        source_filter: Some(all_subtree_filter.clone()),
        ..queue("remote-library-all-subtree")
    };
    store.create_music_list(&directory).unwrap();
    store.create_music_list(&all_subtree).unwrap();

    let found_directory = store
        .find_queue_by_source(&SourceType::RemoteLibraryWorkspaceSnapshot, &directory_filter)
        .unwrap()
        .unwrap();
    let found_all_subtree = store
        .find_queue_by_source(&SourceType::RemoteLibraryWorkspaceSnapshot, &all_subtree_filter)
        .unwrap()
        .unwrap();

    assert_eq!(found_directory.id, directory.id);
    assert_eq!(found_all_subtree.id, all_subtree.id);
}

#[test]
fn remote_library_workspace_snapshot_rows_are_queryable_without_legacy_migration() {
    let store = memory_store();
    let source_filter = serde_json::json!({
        "endpoint_id": "endpoint-a",
        "library_id": "library-a",
    });
    let snapshot = MusicList {
        id: "remote-snapshot-query".to_string(),
        kind: ListKind::Queue,
        name: "remote-snapshot-query".to_string(),
        source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
        source_filter: Some(source_filter.clone()),
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: true,
        ..Default::default()
    };

    store.create_music_list(&snapshot).unwrap();

    let found_snapshot = store
        .find_queue_by_source(&SourceType::RemoteLibraryWorkspaceSnapshot, &source_filter)
        .unwrap()
        .unwrap();

    assert_eq!(found_snapshot.id, snapshot.id);
}

#[test]
fn unknown_source_type_is_rejected_instead_of_falling_back_to_explicit() {
    let store = memory_store();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
                "INSERT INTO music_list (id, kind, name, cover, creator, source_type, source_filter, sort_by, sort_order_dir, baseline_revision, shared, source_mode, source_data, music_count, is_visible) \
                 VALUES (?1, 'queue', ?2, '', '', 'unexpected_source', NULL, 'sort_order', 'asc', 0, 0, NULL, NULL, 0, 1)",
                params!["invalid-source", "invalid-source"],
            )
            .unwrap();
    }

    let err = store.get_music_list_including_hidden("invalid-source").unwrap_err();
    assert!(
        err.to_string()
            .contains("Unknown music_list.source_type: unexpected_source")
    );
}

#[test]
fn visible_list_query_fails_loud_on_unknown_source_type() {
    let store = memory_store();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
                "INSERT INTO music_list (id, kind, name, cover, creator, source_type, source_filter, sort_by, sort_order_dir, baseline_revision, shared, source_mode, source_data, music_count, is_visible) \
                 VALUES (?1, 'queue', ?2, '', '', 'unexpected_source', NULL, 'sort_order', 'asc', 0, 0, NULL, NULL, 0, 1)",
                params!["invalid-visible-source", "invalid-visible-source"],
            )
            .unwrap();
    }

    let err = store.get_music_lists_by_kind_visible(&ListKind::Queue).unwrap_err();
    assert!(
        err.to_string()
            .contains("Unknown music_list.source_type: unexpected_source")
    );
}

#[test]
fn visible_list_query_fails_loud_on_invalid_source_data_json() {
    let store = memory_store();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute(
                "INSERT INTO music_list (id, kind, name, cover, creator, source_type, source_filter, sort_by, sort_order_dir, baseline_revision, shared, source_mode, source_data, music_count, is_visible) \
                 VALUES (?1, 'collection', ?2, '', '', 'explicit', NULL, 'sort_order', 'asc', 0, 0, 'Favorited', '{invalid-json', 0, 1)",
                params!["invalid-source-data", "invalid-source-data"],
            )
            .unwrap();
    }

    let err = store
        .get_music_lists_by_kind_visible(&ListKind::Collection)
        .unwrap_err();
    assert!(err.to_string().contains("Invalid music_list.source_data"));
}

#[test]
fn playlist_track_index_returns_none_for_foreign_entry_and_delete_is_scoped() {
    let store = memory_store();

    let playlist_a = MusicList {
        id: "playlist-a".to_string(),
        kind: ListKind::Queue,
        name: "playlist-a".to_string(),
        source_type: SourceType::Explicit,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        shared: false,
        is_visible: true,
        ..Default::default()
    };
    let playlist_b = MusicList {
        id: "playlist-b".to_string(),
        name: "playlist-b".to_string(),
        ..playlist_a.clone()
    };

    store.create_music_list(&playlist_a).unwrap();
    store.create_music_list(&playlist_b).unwrap();
    store
        .list_music_replace_all(&playlist_a.id, &music_id_vec(&["track-a"]))
        .unwrap();
    store
        .list_music_replace_all(&playlist_b.id, &music_id_vec(&["track-b"]))
        .unwrap();

    let foreign_entry = store
        .get_list_entry_ids(&playlist_a.id)
        .unwrap()
        .into_iter()
        .next()
        .expect("playlist-a should have one entry");

    assert_eq!(
        store
            .get_playlist_track_index(&playlist_b.id, &foreign_entry)
            .unwrap()
            .index,
        None
    );
    assert!(
        !store
            .remove_list_entry_from_playlist(&playlist_b.id, &foreign_entry)
            .unwrap()
    );
    assert_eq!(
        store.get_list_music_ids(&playlist_a.id).unwrap(),
        music_id_vec(&["track-a"])
    );
}

#[test]
fn musiclist_entry_store_reads_by_rank_then_entry_id() {
    let (temp_dir, db) = like_test_db();
    let list = collection("entry-read-order", true);
    let first = synthetic_music("entry-read-first", None);
    let second = synthetic_music("entry-read-second", None);
    db.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    db.create_music_list_tx(&list, &[first.meta.id.clone(), second.meta.id.clone()])
        .unwrap();
    let entries = db.get_list_entry_ids(&list.id).unwrap();
    {
        let conn = db.sqlite.conn.lock().unwrap();
        conn.execute(
            "UPDATE list_music SET entry_id = ?1, sort_order = 7 WHERE entry_id = ?2",
            params!["00000000-0000-4000-8000-000000000002", &entries[0]],
        )
        .unwrap();
        conn.execute(
            "UPDATE list_music SET entry_id = ?1, sort_order = 7 WHERE entry_id = ?2",
            params!["00000000-0000-4000-8000-000000000001", &entries[1]],
        )
        .unwrap();
    }

    let page = db.query_musiclist_entries(&list.id, 0, 10).unwrap();
    assert_eq!(page.total, 2);
    assert!(!page.has_more);
    assert_eq!(page.items[0].music.id, second.meta.id);
    assert_eq!(page.items[1].music.id, first.meta.id);

    drop(db);
    temp_dir.close().unwrap();
}

// T1: entry reads preserve snapshot members without enabling entry mutations.
#[test]
fn musiclist_entry_store_reads_readonly_collection_snapshots_with_original_entries() {
    let (temp_dir, db) = like_test_db();
    let music = synthetic_music("readonly-entry-track", None);
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let members = vec![music.meta.id.clone(), music.meta.id.clone()];
    let mut favorite = collection("readonly-favorite", true);
    favorite.source_mode = Some("Favorited".into());
    favorite.source_data = Some(favorited_source("snapshot-revision"));
    db.create_music_list_tx(&favorite, &members).unwrap();
    let remote = remote_musiclist_snapshot("readonly-remote", "creator", "Remote", "revision", 2);
    db.sqlite
        .upsert_remote_musiclist_snapshot_tx(&remote, &members)
        .unwrap();

    for list_id in [&favorite.id, &remote.id] {
        let page = db.query_musiclist_entries(list_id, 0, 10).unwrap();
        assert_eq!(page.total, 2);
        assert!(!page.has_more);
        assert_eq!(
            page.items
                .iter()
                .map(|entry| entry.music_id.clone())
                .collect::<Vec<_>>(),
            members
        );
        assert_eq!(
            page.items
                .iter()
                .map(|entry| entry.entry_id.clone())
                .collect::<Vec<_>>(),
            db.get_list_entry_ids(list_id).unwrap(),
        );
        assert_ne!(page.items[0].entry_id, page.items[1].entry_id);
    }
    let hidden = collection("hidden-ordinary-entries", false);
    db.create_music_list_tx(&hidden, &members).unwrap();
    assert!(db.query_musiclist_entries(&hidden.id, 0, 10).is_err());

    drop(db);
    temp_dir.close().unwrap();
}

#[derive(Debug, PartialEq, Eq)]
struct MusiclistEntryMutationState {
    entry_ids: Vec<MusicListEntryId>,
    music_count: i64,
    baseline_revision: u64,
    revision: Option<MusiclistRevisionRecord>,
}

fn musiclist_entry_mutation_state(db: &AppDb, musiclist_id: &str) -> MusiclistEntryMutationState {
    let list = db.get_music_list(musiclist_id).unwrap().unwrap();
    MusiclistEntryMutationState {
        entry_ids: db.get_list_entry_ids(musiclist_id).unwrap(),
        music_count: list.music_count,
        baseline_revision: list.baseline_revision,
        revision: db.get_musiclist_revision(musiclist_id).unwrap(),
    }
}

#[test]
fn musiclist_entry_store_appends_duplicates_and_removes_exact_entry() {
    let (temp_dir, db) = like_test_db();
    let list = collection("entry-duplicates", true);
    let a = synthetic_music("entry-duplicate-a", None);
    let b = synthetic_music("entry-duplicate-b", None);
    db.batch_insert_music(vec![a.clone(), b.clone()]).unwrap();
    db.create_music_list_tx(&list, &[a.meta.id.clone(), b.meta.id.clone()])
        .unwrap();
    let before_append = musiclist_entry_mutation_state(&db, &list.id);
    assert!(db.append_musiclist_entry(&list.id, &a.meta.id).unwrap().changed);
    let after_append = musiclist_entry_mutation_state(&db, &list.id);
    assert_eq!(after_append.music_count, before_append.music_count + 1);
    assert_eq!(after_append.baseline_revision, before_append.baseline_revision + 1);
    let entries = db.query_musiclist_entries(&list.id, 0, 10).unwrap().items;
    assert_eq!(
        entries.iter().map(|entry| &entry.music.id).collect::<Vec<_>>(),
        vec![&a.meta.id, &b.meta.id, &a.meta.id]
    );
    let a2 = entries[2].entry_id.clone();

    let before_remove = musiclist_entry_mutation_state(&db, &list.id);
    assert!(db.remove_musiclist_entry(&list.id, &a2).unwrap().changed);
    let after_remove = musiclist_entry_mutation_state(&db, &list.id);
    assert_eq!(after_remove.music_count, before_remove.music_count - 1);
    assert_eq!(after_remove.baseline_revision, before_remove.baseline_revision + 1);
    let reread = db.query_musiclist_entries(&list.id, 0, 10).unwrap();
    assert_eq!(reread.total, 2);
    assert_eq!(db.get_music_list(&list.id).unwrap().unwrap().music_count, 2);
    assert_eq!(
        reread.items.iter().map(|entry| &entry.music.id).collect::<Vec<_>>(),
        vec![&a.meta.id, &b.meta.id]
    );

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn musiclist_entry_store_rejects_missing_music_without_revision_change() {
    let (temp_dir, db) = like_test_db();
    let mut list = collection("entry-missing-music", true);
    list.shared = true;
    db.create_music_list(&list).unwrap();
    db.refresh_revision(&list.id).unwrap();
    let before_list = db.get_music_list(&list.id).unwrap().unwrap();
    let before_revision = db.get_musiclist_revision(&list.id).unwrap().unwrap();

    assert!(
        db.append_musiclist_entry(&list.id, &test_music_id("entry-does-not-exist"))
            .is_err()
    );

    let after_list = db.get_music_list(&list.id).unwrap().unwrap();
    let after_revision = db.get_musiclist_revision(&list.id).unwrap().unwrap();
    assert_eq!(db.get_list_entry_ids(&list.id).unwrap(), Vec::<MusicListEntryId>::new());
    assert_eq!(after_list.music_count, before_list.music_count);
    assert_eq!(after_list.baseline_revision, before_list.baseline_revision);
    assert_eq!(after_revision.revision_id, before_revision.revision_id);

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn musiclist_entry_store_moves_local_and_default_favorites_entries() {
    let (temp_dir, db) = like_test_db();
    let list = collection("entry-move-local", true);
    let tracks = ["move-a", "move-b", "move-c"].map(|seed| synthetic_music(seed, None));
    db.batch_insert_music(tracks.to_vec()).unwrap();
    let ids = tracks.iter().map(|track| track.meta.id.clone()).collect::<Vec<_>>();
    db.create_music_list_tx(&list, &ids).unwrap();
    let entries = db.query_musiclist_entries(&list.id, 0, 10).unwrap().items;
    let before_local_move = musiclist_entry_mutation_state(&db, &list.id);
    assert!(
        db.move_musiclist_entry(&list.id, &entries[2].entry_id, &PlaylistMoveTarget::Head)
            .unwrap()
            .changed
    );
    let after_local_move = musiclist_entry_mutation_state(&db, &list.id);
    assert_eq!(after_local_move.music_count, before_local_move.music_count);
    assert_eq!(
        after_local_move.baseline_revision,
        before_local_move.baseline_revision + 1
    );
    assert_eq!(
        db.get_list_music_ids(&list.id).unwrap(),
        vec![ids[2].clone(), ids[0].clone(), ids[1].clone()]
    );

    let default_id = default_favorites_musiclist_id(&db).unwrap();
    for track in &tracks[..2] {
        db.set_music_liked(&track.meta.id, true).unwrap();
    }
    let favorites = db.query_musiclist_entries(&default_id, 0, 10).unwrap().items;
    assert_eq!(
        db.get_list_music_ids(&default_id).unwrap(),
        vec![ids[1].clone(), ids[0].clone()]
    );
    let before_favorites_move = musiclist_entry_mutation_state(&db, &default_id);
    assert!(
        db.move_musiclist_entry(&default_id, &favorites[1].entry_id, &PlaylistMoveTarget::Head)
            .unwrap()
            .changed
    );
    let after_favorites_move = musiclist_entry_mutation_state(&db, &default_id);
    assert_eq!(after_favorites_move.music_count, before_favorites_move.music_count);
    assert_eq!(
        after_favorites_move.baseline_revision,
        before_favorites_move.baseline_revision + 1
    );
    assert_eq!(
        db.get_list_music_ids(&default_id).unwrap(),
        vec![ids[0].clone(), ids[1].clone()]
    );

    drop(db);
    temp_dir.close().unwrap();
}

#[test]
fn musiclist_entry_store_rejects_non_editable_and_scopes_foreign_entries() {
    let (temp_dir, db) = like_test_db();
    let mut list_a = collection("entry-scope-a", true);
    list_a.shared = true;
    let mut list_b = collection("entry-scope-b", true);
    list_b.shared = true;
    let track = synthetic_music("entry-scope-track", None);
    db.batch_insert_music(vec![track.clone()]).unwrap();
    db.create_music_list_tx(&list_a, std::slice::from_ref(&track.meta.id))
        .unwrap();
    db.create_music_list_tx(&list_b, std::slice::from_ref(&track.meta.id))
        .unwrap();
    db.refresh_revision(&list_a.id).unwrap();
    db.refresh_revision(&list_b.id).unwrap();
    let foreign = db.query_musiclist_entries(&list_a.id, 0, 10).unwrap().items[0]
        .entry_id
        .clone();
    let list_a_before = musiclist_entry_mutation_state(&db, &list_a.id);
    let list_b_before = musiclist_entry_mutation_state(&db, &list_b.id);

    assert!(!db.remove_musiclist_entry(&list_b.id, &foreign).unwrap().changed);
    assert_eq!(musiclist_entry_mutation_state(&db, &list_a.id), list_a_before);
    assert_eq!(musiclist_entry_mutation_state(&db, &list_b.id), list_b_before);
    assert!(
        db.move_musiclist_entry(&list_b.id, &foreign, &PlaylistMoveTarget::Head)
            .is_err()
    );
    assert_eq!(musiclist_entry_mutation_state(&db, &list_a.id), list_a_before);
    assert_eq!(musiclist_entry_mutation_state(&db, &list_b.id), list_b_before);

    let default_id = default_favorites_musiclist_id(&db).unwrap();
    let default_before = musiclist_entry_mutation_state(&db, &default_id);
    assert!(db.append_musiclist_entry(&default_id, &track.meta.id).is_err());
    assert!(db.remove_musiclist_entry(&default_id, &foreign).is_err());
    assert_eq!(musiclist_entry_mutation_state(&db, &default_id), default_before);

    let mut queue = list_a.clone();
    queue.id = "entry-rejected-queue".to_string();
    queue.kind = ListKind::Queue;
    queue.shared = false;
    db.create_music_list(&queue).unwrap();
    let queue_before = musiclist_entry_mutation_state(&db, &queue.id);
    assert!(db.append_musiclist_entry(&queue.id, &track.meta.id).is_err());
    assert_eq!(musiclist_entry_mutation_state(&db, &queue.id), queue_before);

    let mut favorited = collection("entry-rejected-favorited", true);
    favorited.source_mode = Some("Favorited".to_string());
    db.create_music_list_tx(&favorited, std::slice::from_ref(&track.meta.id))
        .unwrap();
    let favorited_entry = db.get_list_entry_ids(&favorited.id).unwrap()[0].clone();
    let favorited_before = musiclist_entry_mutation_state(&db, &favorited.id);
    assert!(db.remove_musiclist_entry(&favorited.id, &favorited_entry).is_err());
    assert_eq!(musiclist_entry_mutation_state(&db, &favorited.id), favorited_before);

    let mut dynamic = collection("entry-rejected-dynamic", true);
    dynamic.source_type = SourceType::Album;
    db.create_music_list_tx(&dynamic, std::slice::from_ref(&track.meta.id))
        .unwrap();
    let dynamic_entry = db.get_list_entry_ids(&dynamic.id).unwrap()[0].clone();
    let dynamic_before = musiclist_entry_mutation_state(&db, &dynamic.id);
    assert!(
        db.move_musiclist_entry(&dynamic.id, &dynamic_entry, &PlaylistMoveTarget::Head)
            .is_err()
    );
    assert_eq!(musiclist_entry_mutation_state(&db, &dynamic.id), dynamic_before);

    drop(db);
    temp_dir.close().unwrap();
}

// T1: both guarded SQLite write paths must retain a preference saved after
// their source snapshot was read, without depending on a Dirty timestamp.
#[test]
fn catalog_subscription_guarded_results_keep_current_auto_update_setting() {
    let store = memory_store();
    let mut before = collection("favorite-setting", true);
    before.source_mode = Some("Favorited".to_string());
    before.source_data = Some(favorited_source("rev-old"));
    store.create_music_list(&before).unwrap();
    let baseline = before.source_data.clone().unwrap();
    store
        .set_catalog_subscription_auto_update(
            &lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Musiclist(before.id.clone()),
            false,
        )
        .unwrap();
    let persist = GuardedFavoriteSnapshotPersist {
        input: favorited_snapshot_input(&before.id, "rev-new", music_id_vec(&["new-track"])),
        attempt_baseline_source: baseline.clone(),
    };
    assert!(
        !store
            .replace_favorited_musiclist_snapshot_guarded_tx(&persist)
            .unwrap()
            .auto_update
    );
    let mut failed = before.clone();
    failed.source_data.as_mut().unwrap().content_sync_state = ContentSyncState::SyncFailed;
    assert!(
        !store
            .update_favorited_musiclist_source_guarded(&failed, &baseline)
            .unwrap()
            .auto_update
    );
    assert!(
        !store
            .get_music_list(&before.id)
            .unwrap()
            .unwrap()
            .source_data
            .unwrap()
            .auto_update
    );
}
