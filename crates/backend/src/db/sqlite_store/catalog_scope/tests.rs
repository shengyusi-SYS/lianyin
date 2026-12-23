use super::*;
use iroh::SecretKey;
use lianyin_share::structs::{
    catalog_metadata::{CatalogGroupChoice, MetadataGroup},
    invoke::ParentFilter,
    library::Library,
    music::{MusicListEntryId, MusicMeta},
    music_list::{SortField, SortOrder},
};
use rusqlite_migration::{M, Migrations};

fn fixture() -> (tempfile::TempDir, SqliteStore, CatalogUpdateTarget, ContentSource) {
    let directory = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&directory.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let source = ContentSource {
        origin_endpoint_id: "source-a".into(),
        origin_id: "remote-scope".into(),
        mode: SharedContentMode::Favorited,
        subscription_state: SubscriptionState::Subscribed,
        ..Default::default()
    };
    let mut library = Library::empty("adopted-scope".into());
    library.meta.name = "Adopted".into();
    library.meta.path = "remote://source-a/scope".into();
    library.private.source = Some(source.clone());
    library.private.shared = true;
    store.create_library(&library).unwrap();
    (directory, store, CatalogUpdateTarget::Library(library.meta.id), source)
}

fn other_subscription(store: &SqliteStore, source: &ContentSource) -> (CatalogUpdateTarget, ContentSource) {
    let second_source = ContentSource {
        origin_id: "other".into(),
        ..source.clone()
    };
    let mut other = Library::empty("other".into());
    other.meta.name = "Other".into();
    other.meta.path = "remote://source-a/other".into();
    other.private.source = Some(second_source.clone());
    other.private.shared = true;
    let second = CatalogUpdateTarget::Library(other.meta.id.clone());
    store.create_library(&other).unwrap();
    (second, second_source)
}

fn completed(target: &CatalogUpdateTarget, source: &ContentSource) -> CatalogUpdateView {
    CatalogUpdateView {
        operation_id: "settlement".into(),
        request_id: "full".into(),
        target: target.clone(),
        display_name: "Scope".into(),
        source: lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer {
            endpoint_id: source.origin_endpoint_id.clone(),
        },
        revision: 1,
        phase: CatalogUpdatePhase::Finished,
        counts: Default::default(),
        enumeration_complete: true,
        failure: None,
        differences: Vec::new(),
        failed_scopes: Vec::new(),
    }
}

fn summary(remote: MusicId, title: &str) -> SharedMusicSummary {
    let meta = MusicMeta {
        id: remote.clone(),
        title: title.into(),
        album: "Release".into(),
        artist: "Artist".into(),
        ..Default::default()
    };
    SharedMusicSummary {
        requested_music_id: remote.clone(),
        resolved_music_id: remote,
        catalog_metadata: Some(CatalogMetadata {
            meta: meta.clone(),
            ..Default::default()
        }),
        meta,
        known_empty_groups: Vec::new(),
    }
}

#[test]
fn catalog_scope_admitted_metadata_can_be_queried_and_reshared_without_audio() {
    let (_directory, store, target, source) = fixture();
    let input = summary(MusicId::new(), "Admitted track");
    let committed = store
        .prepare_catalog_update_page(&target, &source, &[input.clone()])
        .unwrap();
    let id = committed.localization.local_music_ids[0].clone();
    assert!(committed.differences.is_empty());
    store.prepare_catalog_update_page(&target, &source, &[input]).unwrap();
    let CatalogUpdateTarget::Library(library_id) = &target else {
        unreachable!()
    };
    let page = store
        .query_library_musics(library_id, None, 10, &SortField::Title, &SortOrder::Asc, false, true)
        .unwrap();
    let public = store
        .query_public_shared_library_musics(library_id, None, 10, &SortField::Title, &SortOrder::Asc, false, true)
        .unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(public.items.iter().map(|meta| &meta.id).collect::<Vec<_>>(), vec![&id]);
    assert_eq!(store.search_public_shared_musics("Admitted", 0, 10).unwrap().total, 1);
    assert!(store.get_public_exact_music_scopes(&[id.clone()]).unwrap()[0].is_inside_public_shared_library_scope);
    let libraries = store
        .get_list_library(Some(vec![library_id.clone()]), &ParentFilter::Any)
        .unwrap();
    assert_eq!(libraries[0].stats.music_count, 1);
    assert_eq!(libraries[0].stats.total_size, 0);
    assert_eq!(
        store
            .query_library_musics("", None, 10, &SortField::Title, &SortOrder::Asc, true, true)
            .unwrap()
            .total,
        0
    );
    assert_eq!(
        store
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM music_resource_instance", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        0
    );
    store.delete_library(library_id.clone()).unwrap();
    assert_eq!(
        store.get_music_file_detail(&id).unwrap().unwrap().meta.title,
        "Admitted track"
    );
    assert!(!store.get_public_exact_music_scopes(&[id]).unwrap()[0].is_inside_public_shared_library_scope);
}

#[test]
fn catalog_subscription_choices_are_stable_and_protected_empty_requires_explicit_override() {
    let (_directory, store, target, source) = fixture();
    let remote = MusicId::new();
    let initial = store
        .prepare_catalog_update_page(&target, &source, &[summary(remote.clone(), "Original")])
        .unwrap();
    let id = initial.localization.local_music_ids[0].clone();
    let changed = summary(remote.clone(), "Changed");
    let page = store
        .prepare_catalog_update_page(&target, &source, &[changed.clone()])
        .unwrap();
    let kept = store
        .decide_catalog_update_page(
            &target,
            &source,
            &page.differences,
            &CatalogUpdateDecision::KeepRemaining,
        )
        .unwrap();
    assert!(kept.differences.is_empty());
    assert_eq!(kept.counts.kept_groups, 1);
    assert!(
        store
            .prepare_catalog_update_page(&target, &source, &[changed])
            .unwrap()
            .differences
            .is_empty()
    );
    let mut empty = summary(remote.clone(), "");
    empty.known_empty_groups = vec![MetadataGroup::Title];
    let page = store.prepare_catalog_update_page(&target, &source, &[empty]).unwrap();
    let accepted = store
        .decide_catalog_update_page(
            &target,
            &source,
            &page.differences,
            &CatalogUpdateDecision::AcceptRemaining,
        )
        .unwrap();
    assert_eq!(accepted.counts.accepted_groups, 1);
    assert!(store.get_music_file_detail(&id).unwrap().unwrap().meta.title.is_empty());
    let page = store
        .prepare_catalog_update_page(&target, &source, &[summary(remote.clone(), "New source title")])
        .unwrap();
    assert!(
        page.differences[0]
            .groups
            .iter()
            .any(|group| group.group == MetadataGroup::Title && group.protected)
    );
    let kept = store
        .decide_catalog_update_page(
            &target,
            &source,
            &page.differences,
            &CatalogUpdateDecision::AcceptRemaining,
        )
        .unwrap();
    assert_eq!(kept.counts.protected_groups, 1);
    assert!(store.get_music_file_detail(&id).unwrap().unwrap().meta.title.is_empty());
    let observed: String = store
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT json_extract(p.evidence,'$.title') FROM catalog_position_member p
         JOIN catalog_position_library l ON l.member_id=p.id WHERE l.music_id=?1",
            [&id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        observed, "New source title",
        "a protected empty display value is not the source evidence"
    );
    // A genuinely different input is offered again; explicitly choosing that
    // protected group can replace it, while its manual protection remains.
    let page = store
        .prepare_catalog_update_page(&target, &source, &[summary(remote.clone(), "Explicit title")])
        .unwrap();
    store
        .decide_catalog_update_page(
            &target,
            &source,
            &page.differences,
            &CatalogUpdateDecision::Groups(vec![CatalogGroupChoice {
                remote_music_id: remote,
                group: MetadataGroup::Title,
                accept: true,
            }]),
        )
        .unwrap();
    assert_eq!(
        store.get_music_file_detail(&id).unwrap().unwrap().meta.title,
        "Explicit title"
    );
    assert_eq!(store.search_public_shared_musics("Explicit", 0, 10).unwrap().total, 1);
    assert_eq!(store.search_public_shared_musics("Original", 0, 10).unwrap().total, 0);
}

#[test]
fn catalog_subscription_preview_and_commit_recheck_actual_source_and_rollback_choices() {
    let (_directory, store, target, source) = fixture();
    let remote = MusicId::new();
    let initial = store
        .prepare_catalog_update_page(&target, &source, &[summary(remote.clone(), "Original")])
        .unwrap();
    let id = initial.localization.local_music_ids[0].clone();
    let page = store
        .prepare_catalog_update_page(&target, &source, &[summary(remote.clone(), "Incoming")])
        .unwrap();
    // Raw SQL is confined to this storage test to inject a real transaction
    // failure after adopted fields would have been written.
    store.conn.lock().unwrap().execute_batch("CREATE TRIGGER fail_decision BEFORE INSERT ON music_metadata_decision BEGIN SELECT RAISE(ABORT, 'synthetic disk boundary'); END;").unwrap();
    assert!(
        store
            .decide_catalog_update_page(
                &target,
                &source,
                &page.differences,
                &CatalogUpdateDecision::AcceptRemaining
            )
            .is_err()
    );
    assert_eq!(
        store.get_music_file_detail(&id).unwrap().unwrap().meta.title,
        "Original"
    );
    assert_eq!(store.search_public_shared_musics("Incoming", 0, 10).unwrap().total, 0);
    store
        .conn
        .lock()
        .unwrap()
        .execute_batch("DROP TRIGGER fail_decision")
        .unwrap();
    let other = store
        .prepare_catalog_update_page(&target, &source, &[summary(remote, "Another adopted value")])
        .unwrap();
    store
        .decide_catalog_update_page(
            &target,
            &source,
            &other.differences,
            &CatalogUpdateDecision::AcceptRemaining,
        )
        .unwrap();
    let stale = store
        .decide_catalog_update_page(
            &target,
            &source,
            &page.differences,
            &CatalogUpdateDecision::AcceptRemaining,
        )
        .unwrap();
    assert!(stale.stale);
    assert_eq!(
        store.get_music_file_detail(&id).unwrap().unwrap().meta.title,
        "Another adopted value"
    );
    let CatalogUpdateTarget::Library(library_id) = &target else {
        unreachable!()
    };
    store.delete_library(library_id.clone()).unwrap();
    assert!(
        store
            .decide_catalog_update_page(
                &target,
                &source,
                &stale.differences,
                &CatalogUpdateDecision::KeepRemaining
            )
            .is_err()
    );
    let unknown = summary(MusicId::new(), "Late admission");
    assert!(
        store
            .prepare_catalog_update_page(&target, &source, &[unknown.clone()])
            .is_err()
    );
    assert!(
        store
            .get_local_ids_by_remote_ids(&source.origin_endpoint_id, &[unknown.requested_music_id.as_str()])
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.get_music_file_detail(&id).unwrap().unwrap().meta.title,
        "Another adopted value"
    );
}

#[test]
fn catalog_subscription_migration_preserves_explicit_remote_scope_and_reopens_after_rollback() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("old.db");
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
        M::up_with_hook(
            include_str!("../../../../migrations/006_search_original_text.sql"),
            super::super::search_index::migrate,
        ),
        M::up(include_str!("../../../../migrations/007_metadata_maintenance.sql")),
    ])
    .to_latest(&mut conn)
    .unwrap();
    let source = serde_json::to_string(&ContentSource::default()).unwrap();
    conn.execute(
        "INSERT INTO library(id, source) VALUES ('remote-library', ?1), ('retired-local', NULL)",
        [source],
    )
    .unwrap();
    let admitted = MusicId::new();
    let retired = MusicId::new();
    conn.execute("INSERT INTO music(id, library_id, title) VALUES (?1, 'remote-library', 'Retained'), (?2, 'retired-local', 'Detached')", params![admitted, retired]).unwrap();
    for id in [&admitted, &retired] {
        conn.execute(
            "INSERT INTO music_source_locator(endpoint_id, remote_music_id, music_id) VALUES ('peer', ?1, ?1)",
            [id],
        )
        .unwrap();
    }
    conn.execute_batch("CREATE VIEW catalog_library_member AS SELECT id FROM library")
        .unwrap();
    drop(conn);
    assert!(SqliteStore::new(&path, SecretKey::generate().public()).is_err());
    let conn = Connection::open(&path).unwrap();
    assert_eq!(
        conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))
            .unwrap(),
        7
    );
    assert_eq!(
        conn.query_row("SELECT title FROM music WHERE id = ?1", [&admitted], |row| row
            .get::<_, String>(0))
            .unwrap(),
        "Retained"
    );
    conn.execute_batch("DROP VIEW catalog_library_member").unwrap();
    drop(conn);
    for _ in 0..2 {
        let store = SqliteStore::new(&path, SecretKey::generate().public()).unwrap();
        assert_eq!(
            store.get_library_music_ids("remote-library").unwrap(),
            vec![admitted.clone()]
        );
        assert!(store.get_library_music_ids("retired-local").unwrap().is_empty());
        assert_eq!(
            store.get_music_file_detail(&retired).unwrap().unwrap().meta.title,
            "Detached"
        );
    }
}

// T1: settlement uses real source/membership/sequence tables in one transaction;
// UI/network enumeration is exercised by the existing Handler journey.
#[test]
fn catalog_subscription_current_members_settle_atomically_without_shrinking_independent_copies() {
    use lianyin_share::structs::resource::{FileContentKey, ResourceSourceBasis};
    for mode in [SharedContentMode::Favorited, SharedContentMode::Cloned] {
        let (_dir, store, target, mut source) = fixture();
        source.mode = mode.clone();
        let CatalogUpdateTarget::Library(id) = &target else {
            unreachable!()
        };
        store
            .update_library(id.clone(), |mut lib| {
                lib.private.source = Some(source.clone());
                Ok(lib)
            })
            .unwrap();
        let input = [summary(MusicId::new(), "First"), summary(MusicId::new(), "Second")];
        let ids = store
            .prepare_catalog_update_page(&target, &source, &input)
            .unwrap()
            .localization
            .local_music_ids;
        let mut view = completed(&target, &source);
        let observed = store
            .prepare_catalog_update_page(&target, &source, &input[..1])
            .unwrap();
        let seen = crate::db::CatalogLibraryInventory {
            music_ids: observed.localization.local_music_ids.into_iter().collect(),
            position_links: observed.position_links.into_iter().collect(),
        };
        store
            .settle_catalog_update_with_inventory(&source, &view, None)
            .unwrap();
        assert_eq!(
            store.get_library_music_ids(id).unwrap().len(),
            2,
            "partial retry is not a full observation"
        );
        view.counts.failed = 1;
        view.enumeration_complete = false;
        store
            .settle_catalog_update_with_inventory(&source, &view, Some(&seen))
            .unwrap();
        assert_eq!(
            store.get_library_music_ids(id).unwrap().len(),
            2,
            "failed enumeration cannot prune"
        );
        view.counts.failed = 0;
        view.enumeration_complete = true;
        // The relay already has a key. Learning it from the original
        // between page read and settlement coalesces two observations.
        if mode == SharedContentMode::Favorited {
            let mut original = input[0].meta.clone();
            let mut basis = ResourceSourceBasis::from_meta(&original);
            basis.origin = Some(CatalogEntryOrigin {
                issuer: source.origin_endpoint_id.clone(),
                entry: original.id.clone(),
                revision: 1,
            });
            original.set_shared_position_sources(vec![basis]);
            original.content_key = Some(FileContentKey::from_blake3_hex(&"4".repeat(64)).unwrap());
            let mut relay = original.clone();
            relay.id = MusicId::new();
            let receive = |peer: &str, meta: MusicMeta| {
                store
                    .localize_remote_music_batch(
                        peer,
                        &[RemoteMusicLocalizationInput {
                            requested_music_id: meta.id.clone(),
                            resolved_music_id: meta.id.clone(),
                            meta,
                        }],
                    )
                    .unwrap()
                    .local_music_ids
                    .remove(0)
            };
            let merged = receive("relay", relay);
            assert_ne!(merged, ids[0]);
            assert_eq!(receive(&source.origin_endpoint_id, original), merged);
        }
        {
            let conn = store.conn.lock().unwrap();
            conn.execute("INSERT INTO music_list(id,kind) VALUES ('saved','queue')", [])
                .unwrap();
            conn.execute(
                "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES (?2,'saved',?1,0)",
                params![ids[1], MusicListEntryId::new()],
            )
            .unwrap();
            // A terminal source write failure must roll back the earlier member diff.
            conn.execute_batch("CREATE TRIGGER reject_settlement BEFORE UPDATE OF source ON library BEGIN SELECT RAISE(ABORT,'synthetic terminal failure'); END;").unwrap();
        }
        assert!(
            store
                .settle_catalog_update_with_inventory(&source, &view, Some(&seen))
                .is_err()
        );
        assert_eq!(store.get_library_music_ids(id).unwrap().len(), 2);
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch("DROP TRIGGER reject_settlement")
            .unwrap();
        store
            .settle_catalog_update_with_inventory(&source, &view, Some(&seen))
            .unwrap();
        assert_eq!(
            store.get_library_music_ids(id).unwrap().len(),
            if mode == SharedContentMode::Favorited { 1 } else { 2 }
        );
        if mode == SharedContentMode::Favorited {
            let page = store
                .query_public_shared_library_musics(id, None, 10, &SortField::Title, &SortOrder::Asc, false, true)
                .unwrap();
            let entries = page.items[0].position_sources.as_ref().unwrap();
            assert_eq!(
                entries.len(),
                1,
                "the admitted original must survive content confirmation"
            );
            assert_eq!(entries[0].origin.as_ref().unwrap().entry, input[0].meta.id);
        }
        let root_stats = store.get_root_scrape_stats(id).unwrap();
        assert_eq!(
            root_stats.total_count,
            if mode == SharedContentMode::Favorited { 1 } else { 2 }
        );
        assert_eq!(root_stats.direct_count, root_stats.total_count);
        assert_eq!(
            root_stats.unfinished_count, 0,
            "adopted metadata does not create local scraper work"
        );
        assert!(store.get_music_file_detail(&ids[1]).unwrap().is_some());
        assert_eq!(store.query_playlist_tracks("saved", 0, 10).unwrap().total, 1);
        assert_eq!(
            store
                .get_list_library(Some(vec![id.clone()]), &ParentFilter::Any)
                .unwrap()[0]
                .stats
                .music_count,
            if mode == SharedContentMode::Favorited { 1 } else { 2 }
        );
        let mut newer = source.clone();
        newer.updated_at += chrono::Duration::seconds(1);
        store
            .update_library(id.clone(), |mut lib| {
                lib.private.source = Some(newer.clone());
                Ok(lib)
            })
            .unwrap();
        let empty = crate::db::CatalogLibraryInventory::default();
        store
            .settle_catalog_update_with_inventory(&source, &view, Some(&empty))
            .unwrap();
        assert_eq!(
            store.get_library_music_ids(id).unwrap().len(),
            if mode == SharedContentMode::Favorited { 1 } else { 2 },
            "a stale source observation cannot clear members"
        );
        store
            .settle_catalog_update_with_inventory(&newer, &view, Some(&empty))
            .unwrap();
        assert_eq!(
            store.get_library_music_ids(id).unwrap().len(),
            if mode == SharedContentMode::Favorited { 0 } else { 2 }
        );
        assert_eq!(store.query_playlist_tracks("saved", 0, 10).unwrap().total, 1);
    }
}

// T1: exact adoption reuses the real alias/adoption store and must never mutate
// the Queue or subscription membership that happens to reference these songs.
#[test]
fn zone_exact_catalog_adopts_existing_alias_title_and_cover_without_queue_writes() {
    let (_directory, store, target, source) = fixture();
    let remote = MusicId::new();
    let mut original = summary(remote.clone(), "Original");
    original.meta.cover_hash = "old-cover".into();
    original.catalog_metadata.as_mut().unwrap().meta = original.meta.clone();
    let initial = store
        .prepare_catalog_update_page(&target, &source, &[original])
        .unwrap();
    let local = initial.localization.local_music_ids[0].clone();
    let entry_a = MusicListEntryId::new();
    let entry_b = MusicListEntryId::new();
    {
        let conn = store.conn.lock().unwrap();
        conn.execute("INSERT INTO music_list(id,kind) VALUES ('exact-queue','queue')", [])
            .unwrap();
        for (entry, order) in [(&entry_a, 0), (&entry_b, 1)] {
            conn.execute(
                "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES (?1,'exact-queue',?2,?3)",
                params![entry, local, order],
            )
            .unwrap();
        }
    }
    let queue_rows = || {
        let conn = store.conn.lock().unwrap();
        conn.prepare(
            "SELECT entry_id,music_id,sort_order FROM list_music WHERE list_id='exact-queue' ORDER BY sort_order",
        )
        .unwrap()
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap()
    };
    let before = queue_rows();
    let mut incoming = summary(remote, "Updated title");
    incoming.meta.cover_hash = "new-cover".into();
    incoming.catalog_metadata.as_mut().unwrap().meta = incoming.meta.clone();
    let page = store
        .prepare_exact_catalog_update_page(&source.origin_endpoint_id, &[incoming])
        .unwrap();
    assert_eq!(page.localization.local_music_ids, vec![local.clone()]);
    assert!(!page.library_members_changed);
    assert_eq!(
        store.get_music_file_detail(&local).unwrap().unwrap().meta.title,
        "Original",
        "Ask must await an explicit decision"
    );
    let committed = store
        .decide_exact_catalog_update_page(
            &source.origin_endpoint_id,
            &page.differences,
            &CatalogUpdateDecision::AcceptRemaining,
        )
        .unwrap();
    assert_eq!(committed.counts.accepted_groups, 2);
    let adopted = store.get_music_file_detail(&local).unwrap().unwrap();
    assert_eq!(adopted.meta.title, "Updated title");
    assert_eq!(adopted.meta.cover_hash, "new-cover");
    assert_eq!(queue_rows(), before);
    assert_eq!(store.get_catalog_update_source(&target).unwrap(), Some(source));
    let CatalogUpdateTarget::Library(library) = target else {
        unreachable!()
    };
    assert_eq!(store.get_library_music_ids(&library).unwrap(), vec![local]);
}

#[test]
fn zone_exact_catalog_preserves_protection_and_remembers_keep_for_same_source_input() {
    let (_directory, store, target, source) = fixture();
    let remote = MusicId::new();
    let initial = store
        .prepare_catalog_update_page(&target, &source, &[summary(remote.clone(), "Original")])
        .unwrap();
    let local = initial.localization.local_music_ids[0].clone();
    // The original review creates an explicit protected empty title.
    let mut empty = summary(remote.clone(), "");
    empty.known_empty_groups = vec![MetadataGroup::Title];
    let page = store.prepare_catalog_update_page(&target, &source, &[empty]).unwrap();
    store
        .decide_catalog_update_page(
            &target,
            &source,
            &page.differences,
            &CatalogUpdateDecision::AcceptRemaining,
        )
        .unwrap();
    let mut incoming = summary(remote.clone(), "Source title");
    incoming.meta.album = "Incoming release".into();
    incoming.catalog_metadata.as_mut().unwrap().meta = incoming.meta.clone();
    let page = store
        .prepare_exact_catalog_update_page(&source.origin_endpoint_id, &[incoming.clone()])
        .unwrap();
    assert!(
        page.differences[0]
            .groups
            .iter()
            .any(|group| group.group == MetadataGroup::Title && group.protected)
    );
    let kept = store
        .decide_exact_catalog_update_page(
            &source.origin_endpoint_id,
            &page.differences,
            &CatalogUpdateDecision::KeepRemaining,
        )
        .unwrap();
    assert!(kept.differences.is_empty());
    assert!(
        store
            .prepare_exact_catalog_update_page(&source.origin_endpoint_id, &[incoming])
            .unwrap()
            .differences
            .is_empty()
    );
    let page = store
        .prepare_exact_catalog_update_page(&source.origin_endpoint_id, &[summary(remote, "Another title")])
        .unwrap();
    let accepted = store
        .decide_exact_catalog_update_page(
            &source.origin_endpoint_id,
            &page.differences,
            &CatalogUpdateDecision::AcceptRemaining,
        )
        .unwrap();
    assert_eq!(accepted.counts.protected_groups, 1);
    assert_eq!(store.get_music_file_detail(&local).unwrap().unwrap().meta.title, "");
    assert_eq!(
        store.get_music_file_detail(&local).unwrap().unwrap().meta.album,
        "Release"
    );
}

#[test]
fn catalog_correction_subscriptions_project_their_own_entries_for_one_locator() {
    use lianyin_share::structs::{
        invoke::MusicFileDetailTarget,
        resource::{
            CatalogEntryOrigin, DirectResourceFact, DirectResourceInstance, ResourceInstanceId, ResourceSourceBasis,
        },
    };
    let (_dir, store, first, source) = fixture();
    let (second, second_source) = other_subscription(&store, &source);
    let remote = MusicId::new();
    use crate::handler::remote_music::{library_detail, library_summary};
    let mut local = None;
    let entries = ["First", "Second"].map(|release| ResourceSourceBasis {
        origin: Some(CatalogEntryOrigin {
            issuer: source.origin_endpoint_id.clone(),
            entry: if release == "Second" {
                remote.clone()
            } else {
                MusicId::new()
            },
            revision: 1,
        }),
        album: release.into(),
        track_number: 1,
        ..Default::default()
    });
    // The public exact detail can include both libraries. Only the current
    // page says which originals belong to this particular subscription.
    let mut detail = summary(remote.clone(), "Same file");
    detail.meta.album = "First".into();
    let fact = |entry: &ResourceSourceBasis| {
        let mut tags = entry.clone();
        let origin = tags.origin.take().unwrap();
        DirectResourceFact {
            issuer: origin.issuer,
            scope: origin.entry,
            revision: 1,
            permanent_count: 1,
            single: Some(DirectResourceInstance {
                instance_id: ResourceInstanceId::new(),
                revision: 1,
                content_key: None,
                source_basis: Some(tags),
            }),
        }
    };
    detail.meta.resource_facts.push(fact(&entries[1]));
    detail.meta.resource_scope_updates.push(fact(&entries[0]));
    detail.meta.position_sources = Some(entries.to_vec());
    detail.catalog_metadata.as_mut().unwrap().meta = detail.meta.clone();
    for ((target, scope), entry) in [(&first, &source), (&second, &second_source)].into_iter().zip(entries) {
        let mut row = detail.meta.clone();
        let expected = entry.album.clone();
        row.set_shared_position_sources(vec![entry]);
        let item = library_summary(&row, Some(detail.clone()));
        let labels = item
            .meta
            .resource_facts
            .iter()
            .chain(&item.meta.resource_scope_updates)
            .filter_map(|fact| {
                fact.single
                    .as_ref()?
                    .source_basis
                    .as_ref()
                    .map(|tags| tags.album.clone())
            })
            .collect::<Vec<_>>();
        assert_eq!(labels, [expected], "file labels stay in the scope of the library page");
        let page = store.prepare_catalog_update_page(target, scope, &[item]).unwrap();
        let id = page.localization.local_music_ids[0].clone();
        if let Some(previous) = local.replace(id.clone()) {
            assert_eq!(previous, id);
        }
    }
    // The retry knows no new membership. It may refresh the first release
    // because the first library already admitted it, not the second one.
    let CatalogUpdateTarget::Library(library) = &first else {
        unreachable!()
    };
    let admitted = store
        .catalog_retry_origins(library, &source.origin_endpoint_id, std::slice::from_ref(&remote))
        .unwrap();
    let retry = library_detail(detail, admitted.get(&remote).into_iter().flatten());
    assert_eq!(retry.meta.resource_facts.len(), 1);
    assert_eq!(retry.meta.resource_scope_updates.len(), 1);
    let direct = &retry.meta.resource_facts[0];
    assert_eq!(direct.revision, 1);
    assert!(direct.single.as_ref().unwrap().source_basis.is_none());
    let retained = &retry.meta.resource_scope_updates[0];
    assert_eq!(retained.revision, 1);
    assert_eq!(
        retained.single.as_ref().unwrap().source_basis.as_ref().unwrap().album,
        "First"
    );
    store.prepare_catalog_update_page(&first, &source, &[retry]).unwrap();
    for (target, release) in [(first, "First"), (second, "Second")] {
        let CatalogUpdateTarget::Library(id) = target else {
            unreachable!()
        };
        let page = store
            .query_public_shared_library_musics(&id, None, 10, &SortField::Title, &SortOrder::Asc, false, true)
            .unwrap();
        let grants = page.items[0].position_sources.as_ref().unwrap();
        assert_eq!(grants.len(), 1);
        assert_eq!(grants[0].album, release);
        assert_eq!(page.items[0].album, release);
        assert!(page.items[0].selection.is_none());
    }
    let detail = store
        .get_music_resource_detail(&MusicFileDetailTarget::Music(local.unwrap()))
        .unwrap()
        .unwrap();
    assert_eq!(detail.positions.len(), 2);
    assert!(detail.positions.iter().all(|p| p.entries[0].locations.len() == 1));
    let count = |scope| {
        store
            .query_library_musics("", None, 10, &SortField::Title, &SortOrder::Asc, scope, true)
            .unwrap()
            .total
    };
    use crate::db::CatalogRange;
    assert_eq!(count(CatalogRange::Personal), 2);
    store.remove_library_subtree_tx("other").unwrap();
    assert_eq!(count(CatalogRange::Personal), 1);
    assert_eq!(count(CatalogRange::All), 2);
}

#[test]
fn catalog_correction_withdrawn_origin_does_not_follow_a_new_download() {
    use lianyin_share::structs::resource::{
        DirectResourceFact, DirectResourceInstance, FileContentKey, ResourceReadConstraint, ResourceRetention,
        ResourceSourceBasis,
    };
    let (dir, store, first, source) = fixture();
    let (other, other_source) = other_subscription(&store, &source);
    let mut main = Library::new("main".into(), dir.path()).unwrap();
    main.private.is_default = true;
    main.private.shared = true;
    store.create_library(&main).unwrap();
    let remote = MusicId::new();
    let key = FileContentKey::from_blake3_hex(blake3::hash(b"one file").to_hex().as_str()).unwrap();
    let entry = |id, album: &str| ResourceSourceBasis {
        album: album.into(),
        origin: Some(CatalogEntryOrigin {
            issuer: source.origin_endpoint_id.clone(),
            entry: id,
            revision: 1,
        }),
        ..Default::default()
    };
    let a = entry(remote.clone(), "First");
    let b = entry(MusicId::new(), "Second");
    let mut direct = a.clone();
    direct.origin = None;
    let mut file = summary(remote.clone(), "Same file");
    file.meta.content_key = Some(key.clone());
    file.meta.resource_facts.push(DirectResourceFact {
        issuer: source.origin_endpoint_id.clone(),
        scope: remote.clone(),
        revision: 1,
        permanent_count: 1,
        single: Some(DirectResourceInstance {
            instance_id: ResourceInstanceId::new(),
            revision: 1,
            content_key: Some(key.clone()),
            source_basis: Some(direct),
        }),
    });
    let refresh = |target: &CatalogUpdateTarget, peer: &ContentSource, entries: Vec<ResourceSourceBasis>| {
        let mut item = file.clone();
        item.meta.set_shared_position_sources(entries);
        item.catalog_metadata.as_mut().unwrap().meta = item.meta.clone();
        let page = store.prepare_catalog_update_page(target, peer, &[item]).unwrap();
        let local = page.localization.local_music_ids[0].clone();
        store
            .settle_catalog_update_with_inventory(
                peer,
                &completed(target, peer),
                Some(&crate::db::CatalogLibraryInventory {
                    music_ids: [local.clone()].into(),
                    position_links: page.position_links.into_iter().collect(),
                }),
            )
            .unwrap();
        local
    };
    let local = refresh(&first, &source, vec![a.clone()]);
    let acquire = || {
        store
            .acquisition_source(
                &local,
                Some((&source.origin_endpoint_id, &remote)),
                &ResourceReadConstraint {
                    content_key: Some(key.clone()),
                    ..Default::default()
                },
            )
            .unwrap()
    };
    assert_eq!(acquire().1.origin_root.as_deref(), Some("adopted-scope"));
    refresh(&other, &other_source, vec![a.clone()]);
    assert_eq!(acquire().1.origin_root, None, "two roots must use the host default");
    refresh(&first, &source, vec![]);
    let remaining = acquire().1;
    assert_eq!(remaining.origin_root.as_deref(), Some("other"));
    assert_eq!(
        remaining.basis,
        Some(a.clone()),
        "another library still grants the same entry"
    );
    refresh(&other, &other_source, vec![]);
    let (original, facts) = acquire();
    let path = dir.path().join("received.wav");
    std::fs::write(&path, b"one file").unwrap();
    let copy = crate::db::AcquiredMusicResourceInput {
        music_id: original,
        library_id: Some("main".into()),
        retention: ResourceRetention::Solidified,
        local_path: lianyin_share::normalize_path(&path),
        file_version: lianyin_media::file_identity::resource_file_version(&std::fs::metadata(path).unwrap()).unwrap(),
        content_key: key.clone(),
    };
    store
        .register_acquired_music_resource_with_facts(&copy, &facts, None)
        .unwrap();
    let public = store
        .query_public_shared_library_musics("main", None, 10, &SortField::Title, &SortOrder::Asc, false, true)
        .unwrap();
    assert_eq!(public.total, 1);
    refresh(&first, &source, vec![a]);
    refresh(&first, &source, vec![b.clone()]);
    assert_eq!(
        (
            facts.basis,
            public.items[0].position_sources.as_deref(),
            acquire().1.basis
        ),
        (None, Some([].as_slice()), Some(b))
    );
}
