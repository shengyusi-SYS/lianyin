use super::*;
use crate::db::RemoteMusicLocalizationInput;
use lianyin_share::structs::music::ScrapeStatus;
use rusqlite::params;

fn fixture() -> (tempfile::TempDir, SqliteStore, Music, ResourceFileVersion) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(
        &dir.path().join("continuity.sqlite"),
        iroh::SecretKey::generate().public(),
    )
    .unwrap();
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.title = "Original tags".into();
    music.meta.artist = "Artist".into();
    music.meta.album = "Album".into();
    music.meta.duration_ms = 180_000;
    music.detail.format = "flac".into();
    music.detail.sample_rate = 44100;
    music.private.local_path = dir.path().join("track.flac").to_string_lossy().into();
    let version = ResourceFileVersion {
        size: 100,
        modified_ns: Some(100),
    };
    store.observe_local_resource(&music, version).unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    let task = store.commit_resource_metadata(&task, &music).unwrap().unwrap();
    store.finish_resource_metadata(&task, true).unwrap();
    (dir, store, music, version)
}
fn key(digit: char) -> FileContentKey {
    FileContentKey::from_blake3_hex(&digit.to_string().repeat(64)).unwrap()
}
fn update(store: &SqliteStore, music: &Music, version: ResourceFileVersion, hash_first: bool) -> MusicId {
    let observation = store.observe_local_resource(music, version).unwrap();
    if hash_first {
        store.confirm_resource_content(observation, &key('b')).unwrap();
    }
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    let mut parsed = music.clone();
    parsed.meta.id = task.music_id.clone();
    let task = store.commit_resource_metadata(&task, &parsed).unwrap().unwrap();
    store.finish_resource_metadata(&task, true).unwrap();
    if !hash_first {
        store.confirm_resource_content(observation, &key('b')).unwrap();
    }
    task.music_id
}

#[test]
fn resource_continuity_catalog_reads_its_merged_file_after_tags_change_without_hashing() {
    let (_dir, store, music, version) = fixture();
    let mut catalog = music.clone();
    catalog.meta.id = MusicId::new();
    catalog.private.local_path.clear();
    {
        let mut conn = store.conn.lock().unwrap();
        let tx = conn.transaction().unwrap();
        SqliteStore::upsert_music_row(&tx, &catalog).unwrap();
        adopt_catalog_key_in_tx(&tx, &catalog.meta.id, &key('a'), &mut Vec::new()).unwrap();
        tx.commit().unwrap();
    }
    let prior = store.observe_local_resource(&music, version).unwrap();
    store.confirm_resource_content(prior, &key('a')).unwrap();
    assert_eq!(
        store.resolve_music_identity(&music.meta.id).unwrap(),
        Some(catalog.meta.id.clone())
    );

    let changed = store
        .observe_local_resource(
            &music,
            ResourceFileVersion {
                modified_ns: Some(200),
                ..version
            },
        )
        .unwrap();
    assert!(store.resolve_music_resources(&catalog.meta.id).unwrap().is_empty());
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    let task = store.commit_resource_metadata(&task, &music).unwrap().unwrap();
    store.finish_resource_metadata(&task, true).unwrap();

    let candidates = store.resolve_music_resources(&catalog.meta.id).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].observation, Some(changed));
    assert_eq!(candidates[0].content_key, None);
    assert_eq!(candidates[0].required_content_key, None);
}

#[test]
fn resource_continuity_tag_edit_preserves_references_in_both_worker_orders() {
    for hash_first in [true, false] {
        let (_dir, store, mut music, version) = fixture();
        let observed = store.observe_local_resource(&music, version).unwrap();
        store.confirm_resource_content(observed, &key('a')).unwrap();
        {
            let conn = store.conn.lock().unwrap();
            conn.execute_batch("INSERT INTO music_list(id,kind,name) VALUES ('liked','collection','Favorites'),('queue','queue','Queue');").unwrap();
            for (entry, list, order) in [("like", "liked", 0), ("one", "queue", 10), ("two", "queue", 20)] {
                conn.execute(
                    "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES (?1,?2,?3,?4)",
                    params![entry, list, music.meta.id, order],
                )
                .unwrap();
            }
            conn.execute_batch("INSERT INTO queue_playback_state(queue_id,order_mode,current_entry_id,last_entry_id) VALUES ('queue','sequential','two','one');").unwrap();
        }
        music.meta.title = "Corrected tags".into();
        let current = update(
            &store,
            &music,
            ResourceFileVersion {
                size: 120,
                modified_ns: Some(200),
            },
            hash_first,
        );
        assert_eq!(current, music.meta.id);
        assert_eq!(store.music_resource_content_key(&current).unwrap(), Some(key('b')));
        assert_eq!(
            store.resolve_music_resources(&current).unwrap()[0].content_key,
            Some(key('b'))
        );
        let conn = store.conn.lock().unwrap();
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM list_music WHERE music_id=?1", [&current], |r| r
                .get::<_, i64>(
                0
            ))
            .unwrap(),
            3
        );
        assert_eq!(
            conn.query_row(
                "SELECT current_entry_id FROM queue_playback_state WHERE queue_id='queue'",
                [],
                |r| r.get::<_, String>(0)
            )
            .unwrap(),
            "two"
        );
        assert_eq!(
            conn.query_row(
                "SELECT music_id FROM file_content_identity WHERE digest=?1",
                [key('a').digest()],
                |r| r.get::<_, Option<MusicId>>(0)
            )
            .unwrap(),
            None
        );
    }
}

#[test]
fn resource_continuity_failure_reopens_without_inventing_a_second_catalog() {
    let (dir, store, mut music, _) = fixture();
    music.meta.title = "Changed".into();
    let changed = ResourceFileVersion {
        size: 150,
        modified_ns: Some(300),
    };
    let observation = store.observe_local_resource(&music, changed).unwrap();
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    store.finish_resource_metadata(&task, false).unwrap();
    assert!(store.claim_next_resource_metadata().unwrap().is_none());
    drop(store);
    let store = SqliteStore::new(
        &dir.path().join("continuity.sqlite"),
        iroh::SecretKey::generate().public(),
    )
    .unwrap();
    assert_eq!(store.observe_local_resource(&music, changed).unwrap(), observation);
    let task = store.claim_next_resource_metadata().unwrap().unwrap();
    assert_eq!(task.music_id, music.meta.id);
    let task = store.commit_resource_metadata(&task, &music).unwrap().unwrap();
    store.finish_resource_metadata(&task, true).unwrap();
    assert_eq!(
        store
            .get_music_file_detail(&music.meta.id)
            .unwrap()
            .unwrap()
            .private
            .scrape_status,
        ScrapeStatus::Completed
    );
    assert_eq!(
        store
            .conn
            .lock()
            .unwrap()
            .query_row("SELECT COUNT(*) FROM music", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        1
    );
}

#[test]
fn resource_continuity_incompatible_encoding_and_other_permanent_copy_keep_old_catalog() {
    for other_copy in [true, false] {
        let (_dir, store, mut music, version) = fixture();
        let old = store.observe_local_resource(&music, version).unwrap();
        store.confirm_resource_content(old, &key('a')).unwrap();
        if other_copy {
            let mut copy = music.clone();
            copy.private.local_path.push_str(".copy");
            let observation = store.observe_local_resource(&copy, version).unwrap();
            store.confirm_resource_content(observation, &key('a')).unwrap();
            // Keep both copies online and change the one sorted after the
            // unchanged copy, so catalog-only scheduling cannot pass by luck.
            if observation.instance_id.to_string() > old.instance_id.to_string() {
                music = copy;
            }
        } else {
            music.detail.sample_rate = 48000;
        }
        let old_id = music.meta.id.clone();
        store
            .conn
            .lock()
            .unwrap()
            .execute_batch("INSERT INTO music_list(id,kind,name) VALUES ('queue','queue','Queue');")
            .unwrap();
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO list_music(entry_id,list_id,music_id,sort_order) VALUES ('retained','queue',?1,0)",
                [&old_id],
            )
            .unwrap();
        let changed_version = ResourceFileVersion {
            size: 200,
            modified_ns: Some(500),
        };
        let changed = store.observe_local_resource(&music, changed_version).unwrap();
        store.confirm_resource_content(changed, &key('b')).unwrap();
        if other_copy {
            let conn = store.conn.lock().unwrap();
            let (count, last): (i64, String) = conn
                .query_row(
                    "SELECT COUNT(*),MAX(id) FROM music_resource_instance WHERE music_id=?1
                 AND retention<>'cache' AND source_retired=0 AND availability IN ('unknown','available')",
                    [&old_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .unwrap();
            assert_eq!(count, 2);
            assert_eq!(last, changed.instance_id.to_string());
        }
        let task = store.claim_next_resource_metadata().unwrap().unwrap();
        assert_eq!(task.observation.instance_id, changed.instance_id);
        let task = store
            .prepare_resource_metadata(&task, changed_version)
            .unwrap()
            .unwrap();
        let task = store.commit_resource_metadata(&task, &music).unwrap().unwrap();
        let next = task.music_id.clone();
        assert!(store.finish_resource_metadata(&task, true).unwrap());
        assert_eq!(
            store
                .conn
                .lock()
                .unwrap()
                .query_row(
                    "SELECT continuity_pending FROM music_resource_instance WHERE id=?1",
                    [changed.instance_id],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
        assert_eq!(
            store
                .conn
                .lock()
                .unwrap()
                .query_row("SELECT music_id FROM list_music WHERE entry_id='retained'", [], |row| {
                    row.get::<_, MusicId>(0)
                })
                .unwrap(),
            old_id
        );
        assert_ne!(next, music.meta.id);
        assert_eq!(
            store.music_resource_content_key(&music.meta.id).unwrap(),
            Some(key('a'))
        );
        assert_eq!(store.music_resource_content_key(&next).unwrap(), Some(key('b')));
    }
}

fn summary(store: &SqliteStore, id: &MusicId) -> RemoteMusicLocalizationInput {
    let mut meta = store.get_music_file_detail(id).unwrap().unwrap().meta;
    meta.resource_facts = store
        .music_resource_facts(std::slice::from_ref(id))
        .unwrap()
        .remove(id)
        .unwrap();
    meta.resource_scope_updates = store
        .music_resource_scope_updates(std::slice::from_ref(id))
        .unwrap()
        .remove(id)
        .unwrap();
    RemoteMusicLocalizationInput {
        requested_music_id: id.clone(),
        resolved_music_id: id.clone(),
        meta,
    }
}

#[test]
fn resource_continuity_forwarded_instance_deduplicates_and_receiver_decides_from_own_copy() {
    for independent in [false, true] {
        let (_a_dir, a, mut music, version) = fixture();
        let observed = a.observe_local_resource(&music, version).unwrap();
        a.confirm_resource_content(observed, &key('a')).unwrap();
        let b_dir = tempfile::tempdir().unwrap();
        let c_dir = tempfile::tempdir().unwrap();
        let b = SqliteStore::new(&b_dir.path().join("b.sqlite"), iroh::SecretKey::generate().public()).unwrap();
        let c = SqliteStore::new(&c_dir.path().join("c.sqlite"), iroh::SecretKey::generate().public()).unwrap();
        let a_endpoint = a.auth_public_key.to_string();
        let b_endpoint = b.auth_public_key.to_string();
        let c_endpoint = c.auth_public_key.to_string();
        let initial = summary(&a, &music.meta.id);
        let b_id = b
            .localize_remote_music_batch(&a_endpoint, std::slice::from_ref(&initial))
            .unwrap()
            .local_music_ids
            .remove(0);
        let c_id = c
            .localize_remote_music_batch(&a_endpoint, &[initial])
            .unwrap()
            .local_music_ids
            .remove(0);
        b.localize_remote_music_batch(&c_endpoint, &[summary(&c, &c_id)])
            .unwrap();
        if independent {
            let mut copy = music.clone();
            copy.meta.id = b_id.clone();
            copy.private.local_path = b_dir.path().join("independent.flac").to_string_lossy().into();
            let observation = b.observe_local_resource(&copy, version).unwrap();
            b.confirm_resource_content(observation, &key('a')).unwrap();
        }
        music.meta.title = "Corrected".into();
        update(
            &a,
            &music,
            ResourceFileVersion {
                size: 130,
                modified_ns: Some(800),
            },
            true,
        );
        let current = summary(&a, &music.meta.id);
        let next = b
            .localize_remote_music_batch(&a_endpoint, std::slice::from_ref(&current))
            .unwrap()
            .local_music_ids
            .remove(0);
        if independent {
            assert_ne!(next, b_id);
            assert_eq!(b.music_resource_content_key(&b_id).unwrap(), Some(key('a')));
            // C has not refreshed yet. B's old catalog still has its own K1
            // copy while the accepted forwarded A scope already describes K2.
            let published = b
                .get_public_exact_music_scopes(std::slice::from_ref(&b_id))
                .unwrap()
                .remove(0);
            let meta = published.catalog_metadata.meta;
            assert_eq!(meta.content_key, Some(key('a')));
            assert!(meta.resource_facts.iter().any(|fact| fact.issuer == a_endpoint
                && fact.single.as_ref().and_then(|single| single.content_key.as_ref()) == Some(&key('b'))));
            assert!(meta.resource_facts.iter().any(|fact| fact.issuer == b_endpoint
                && fact.single.as_ref().and_then(|single| single.content_key.as_ref()) == Some(&key('a'))));
            let receiver_dir = tempfile::tempdir().unwrap();
            let receiver = SqliteStore::new(
                &receiver_dir.path().join("receiver.sqlite"),
                iroh::SecretKey::generate().public(),
            )
            .unwrap();
            let adopted = receiver
                .localize_remote_music_batch(
                    &b_endpoint,
                    &[RemoteMusicLocalizationInput {
                        requested_music_id: b_id.clone(),
                        resolved_music_id: meta.id.clone(),
                        meta,
                    }],
                )
                .unwrap();
            assert!(adopted.stale_requested_ids.is_empty());
            assert_eq!(
                receiver
                    .music_resource_content_key(&adopted.local_music_ids[0])
                    .unwrap(),
                Some(key('a'))
            );
        } else {
            assert_eq!(next, b_id);
        }
        c.localize_remote_music_batch(&a_endpoint, &[current]).unwrap();
        let forwarded = b
            .localize_remote_music_batch(&c_endpoint, &[summary(&c, &c_id)])
            .unwrap()
            .local_music_ids
            .remove(0);
        assert_eq!(forwarded, next);
    }
}

#[test]
fn resource_continuity_scope_correction_reaches_old_locators_after_rebind_and_cleanup() {
    let (_dir, a, mut music, version) = fixture();
    let observation = a.observe_local_resource(&music, version).unwrap();
    a.confirm_resource_content(observation, &key('a')).unwrap();
    let b_dir = tempfile::tempdir().unwrap();
    let b = SqliteStore::new(&b_dir.path().join("b.sqlite"), iroh::SecretKey::generate().public()).unwrap();
    let initial = summary(&a, &music.meta.id);
    let old = b
        .localize_remote_music_batch("a", &[initial.clone()])
        .unwrap()
        .local_music_ids
        .remove(0);
    b.localize_remote_music_batch("relay", &[initial]).unwrap();
    music.detail.sample_rate = 48000;
    let next = update(
        &a,
        &music,
        ResourceFileVersion {
            size: 160,
            modified_ns: Some(900),
        },
        true,
    );
    assert_ne!(next, music.meta.id);
    let changed = summary(&a, &next);
    let correction = changed
        .meta
        .resource_scope_updates
        .iter()
        .find(|f| f.scope == music.meta.id)
        .unwrap();
    assert_eq!(correction.permanent_count, 0);
    let revision = correction.revision;
    b.localize_remote_music_batch("a", &[changed]).unwrap();
    let old_facts = b
        .music_resource_facts(std::slice::from_ref(&old))
        .unwrap()
        .remove(&old)
        .unwrap();
    assert!(
        old_facts
            .iter()
            .any(|f| f.scope == music.meta.id && f.permanent_count == 0 && f.revision >= revision)
    );
    // The one prior-scope correction outlives ordinary removal of its empty catalog.
    a.conn
        .lock()
        .unwrap()
        .execute("DELETE FROM music WHERE id=?1", [&music.meta.id])
        .unwrap();
    let latest = summary(&a, &next);
    let correction = latest
        .meta
        .resource_scope_updates
        .iter()
        .find(|f| f.scope == music.meta.id)
        .unwrap();
    assert_eq!(correction.permanent_count, 0);
    assert!(correction.revision > revision);
}

#[test]
fn resource_continuity_explicit_library_exit_retires_work_until_rediscovered() {
    let (_dir, store, mut music, version) = fixture();
    store
        .conn
        .lock()
        .unwrap()
        .execute("INSERT INTO library(id,name) VALUES ('root','Root')", [])
        .unwrap();
    music.private.library_id = Some("root".into());
    let before = store.observe_local_resource(&music, version).unwrap();
    store.delete_library_tree("root").unwrap();
    let facts = store
        .music_resource_facts(std::slice::from_ref(&music.meta.id))
        .unwrap()
        .remove(&music.meta.id)
        .unwrap();
    assert_eq!(facts.iter().map(|f| f.permanent_count).sum::<u64>(), 0);
    assert!(store.claim_next_resource_hash().unwrap().is_none());
    assert!(store.claim_resource_metadata_for_refresh(before).unwrap().is_none());
    assert!(store.resolve_music_resources(&music.meta.id).unwrap().is_empty());
    music.private.library_id = None;
    let recovered = store.observe_local_resource(&music, version).unwrap();
    assert_eq!(recovered.instance_id, before.instance_id);
    let facts = store
        .music_resource_facts(std::slice::from_ref(&music.meta.id))
        .unwrap()
        .remove(&music.meta.id)
        .unwrap();
    assert_eq!(facts.iter().map(|f| f.permanent_count).sum::<u64>(), 1);
}
