use std::path::Path;

use iroh::SecretKey;
use lianyin_share::structs::{
    library::Library,
    music::{Music, ScrapeStatus},
    music_list::{ListKind, MusicList},
    resource::{ResourceContentConfirmation, ResourceLocator, ResourceRetention},
    sharing::{MusicOrigin, RemoteSource},
};
use rusqlite::params;

use super::*;
use crate::music_player::audio_input::test_samples::decode_fixture_samples;

fn store() -> (tempfile::TempDir, SqliteStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    let mut library = Library::new("main".into(), dir.path()).unwrap();
    library.private.is_default = true;
    store.create_library(&library).unwrap();
    (dir, store)
}

fn remote() -> Music {
    let mut music = Music::default();
    music.meta.id = MusicId::new();
    music.meta.hash = "legacy-tags".into();
    music.meta.title = "Adopted title".into();
    music.meta.cover_hash = "adopted-cover".into();
    music.detail.format = "aac".into();
    music.private.scrape_status = ScrapeStatus::Completed;
    music.private.origin = MusicOrigin::Remote {
        endpoints: vec![RemoteSource {
            endpoint_id: "peer-a".into(),
            remote_id: MusicId::new(),
        }],
    };
    music
}

fn publication(music: &Music, path: &Path) -> AcquiredMusicResourceInput {
    AcquiredMusicResourceInput {
        music_id: music.meta.id.clone(),
        library_id: Some("main".into()),
        retention: lianyin_share::structs::resource::ResourceRetention::Solidified,
        local_path: lianyin_share::normalize_path(path),
        file_version: lianyin_media::file_identity::resource_file_version(&std::fs::metadata(path).unwrap()).unwrap(),
        content_key: lianyin_share::structs::resource::FileContentKey::from_blake3_hex(
            blake3::hash(&std::fs::read(path).unwrap()).to_hex().as_str(),
        )
        .unwrap(),
    }
}

#[test]
fn catalog_resource_solidification_preserves_adopted_catalog_and_repeated_queue() {
    // T1: a DB registration adds an instance; it does not adopt its file tags.
    let (dir, store) = store();
    let music = remote();
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let mut before = store.get_music_file_detail(&music.meta.id).unwrap().unwrap();
    let queue = MusicList {
        id: "publication-queue".into(),
        kind: ListKind::Queue,
        ..Default::default()
    };
    let ids = vec![music.meta.id.clone(), music.meta.id.clone()];
    store.create_music_list_tx(&queue, &ids).unwrap();
    let entries = store.get_list_entry_ids(&queue.id).unwrap();
    store
        .conn
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO music_lyrics(music_id, raw_text) VALUES (?1, 'adopted lyrics')",
            [&music.meta.id],
        )
        .unwrap();
    let path = dir.path().join("publication.wav");
    std::fs::write(&path, b"acquired file").unwrap();
    before.meta.content_key = Some(publication(&music, &path).content_key);
    store
        .register_acquired_music_resource(&publication(&music, &path))
        .unwrap();
    assert_eq!(store.get_music_file_detail(&music.meta.id).unwrap().unwrap(), before);
    assert_eq!(
        store.get_music_lyrics_row(&music.meta.id).unwrap().unwrap().raw_text,
        "adopted lyrics"
    );
    assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), ids);
    assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), entries);
    let resources = store.resolve_music_resources(&music.meta.id).unwrap();
    assert_eq!(resources.len(), 2, "solidification retains the peer locator");
    let resources = resources
        .into_iter()
        .filter(|candidate| {
            matches!(
                &candidate.locator,
                lianyin_share::structs::resource::ResourceLocator::LocalFile { .. }
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(resources.len(), 1);
    assert_eq!(
        resources[0].locator,
        lianyin_share::structs::resource::ResourceLocator::LocalFile {
            path: lianyin_share::normalize_path(&path)
        }
    );
    assert_eq!(resources[0].retention, Some(ResourceRetention::Solidified));
    assert_eq!(resources[0].library_id.as_deref(), Some("main"));
    assert_eq!(
        resources[0].content_key.as_ref(),
        Some(&publication(&music, &path).content_key)
    );
    let conn = store.conn.lock().unwrap();
    let aliases: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM music_remote_alias WHERE music_id = ?1",
            [&music.meta.id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(aliases, 1);
}

#[test]
fn catalog_resource_solidification_keeps_live_and_missing_legacy_hash_matches_independent() {
    // T1: the old fingerprint grants no byte identity, even when a path exists.
    for live in [true, false] {
        let (dir, store) = store();
        let mut local = Music::default();
        local.meta.id = MusicId::new();
        local.meta.hash = "legacy-tags".into();
        local.meta.title = "Other catalog".into();
        let path = dir.path().join("existing.flac");
        local.private.local_path = lianyin_share::normalize_path(&path);
        local.private.library_id = Some("main".into());
        if live {
            std::fs::write(&path, b"other bytes").unwrap();
        }
        let remote = remote();
        store.batch_insert_music(vec![local.clone(), remote.clone()]).unwrap();
        let mut before = store
            .get_list_music(vec![local.meta.id.clone(), remote.meta.id.clone()])
            .unwrap();
        let queue = MusicList {
            id: "publication-queue".into(),
            kind: ListKind::Queue,
            ..Default::default()
        };
        let ids = vec![remote.meta.id.clone(), local.meta.id.clone(), remote.meta.id.clone()];
        store.create_music_list_tx(&queue, &ids).unwrap();
        let entries = store.get_list_entry_ids(&queue.id).unwrap();
        let acquired = dir.path().join("acquired.wav");
        std::fs::write(&acquired, b"acquired file").unwrap();
        before
            .iter_mut()
            .find(|music| music.meta.id == remote.meta.id)
            .unwrap()
            .meta
            .content_key = Some(publication(&remote, &acquired).content_key);
        store
            .register_acquired_music_resource(&publication(&remote, &acquired))
            .unwrap();
        assert_eq!(
            store
                .get_list_music(vec![local.meta.id.clone(), remote.meta.id.clone()])
                .unwrap(),
            before
        );
        assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), ids);
        assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), entries);
        assert_eq!(
            store.resolve_music_identity(&remote.meta.id).unwrap(),
            Some(remote.meta.id)
        );
        assert_eq!(path.exists(), live);
    }
}

#[test]
fn catalog_resource_solidification_rejects_unmatched_observation_without_partial_writes() {
    // T1: legacy path admission without this precise observation cannot authorize publication.
    let (dir, store) = store();
    let mut local = Music::default();
    local.meta.id = MusicId::new();
    let path = dir.path().join("already-admitted.wav");
    std::fs::write(&path, b"existing file").unwrap();
    local.private.local_path = lianyin_share::normalize_path(&path);
    let remote = remote();
    store.batch_insert_music(vec![local.clone(), remote.clone()]).unwrap();
    let before = store
        .get_list_music(vec![local.meta.id.clone(), remote.meta.id.clone()])
        .unwrap();
    assert!(
        store
            .register_acquired_music_resource(&publication(&remote, &path))
            .is_err()
    );
    assert_eq!(
        store
            .get_list_music(vec![local.meta.id, remote.meta.id.clone()])
            .unwrap(),
        before
    );
    let resources = store.resolve_music_resources(&remote.meta.id).unwrap();
    assert_eq!(resources.len(), 1);
    assert!(matches!(
        resources[0].locator,
        lianyin_share::structs::resource::ResourceLocator::PeerMusic { .. }
    ));
    let count: i64 = store
        .conn
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM music_resource_instance", params![], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn catalog_resource_publication_converges_scan_admission_and_repeated_registration() {
    // T1: either scan/hash ordering must preserve references and count one physical file.
    for hash_first in [false, true] {
        let (dir, store) = store();
        let original = remote();
        store.batch_insert_music(vec![original.clone()]).unwrap();
        let queue = MusicList {
            id: "race-history".into(),
            kind: ListKind::Queue,
            ..Default::default()
        };
        let ids = vec![original.meta.id.clone(), original.meta.id.clone()];
        store.create_music_list_tx(&queue, &ids).unwrap();
        let entries = store.get_list_entry_ids(&queue.id).unwrap();
        let path = dir.path().join("published.wav");
        std::fs::write(&path, b"complete published bytes").unwrap();
        let input = publication(&original, &path);
        let mut scanned = Music::default();
        scanned.meta.id = MusicId::new();
        scanned.private.local_path = input.local_path.clone();
        scanned.private.library_id = input.library_id.clone();
        let observation = store.observe_local_resource(&scanned, input.file_version).unwrap();
        if hash_first {
            store.confirm_resource_content(observation, &input.content_key).unwrap();
        }
        let confirmed = store.register_acquired_music_resource(&input).unwrap();
        let ResourceContentConfirmation::Confirmed { music_id, redirects } = confirmed else {
            panic!("expected convergence")
        };
        let (old, effective) = if hash_first {
            (&original.meta.id, &scanned.meta.id)
        } else {
            (&scanned.meta.id, &original.meta.id)
        };
        assert_eq!(&music_id, effective);
        assert!(
            redirects
                .iter()
                .any(|route| &route.previous_id == old && &route.effective_id == effective)
        );
        assert_eq!(
            store.resolve_music_identity(&original.meta.id).unwrap().as_ref(),
            Some(effective)
        );
        assert_eq!(
            store.resolve_music_identity(&scanned.meta.id).unwrap().as_ref(),
            Some(effective)
        );
        assert_eq!(store.get_list_music_ids(&queue.id).unwrap(), ids);
        assert_eq!(store.get_list_entry_ids(&queue.id).unwrap(), entries);
        let repeated = store.register_acquired_music_resource(&input).unwrap();
        assert!(matches!(repeated, ResourceContentConfirmation::Confirmed { redirects, .. } if redirects.is_empty()));
        let local = store
            .resolve_music_resources(&original.meta.id)
            .unwrap()
            .into_iter()
            .filter(|candidate| {
                matches!(
                    candidate.locator,
                    lianyin_share::structs::resource::ResourceLocator::LocalFile { .. }
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(local.len(), 1);
        assert_eq!(local[0].observation, Some(observation));
        assert_eq!(local[0].content_key.as_ref(), Some(&input.content_key));
        assert_eq!(local[0].retention, Some(ResourceRetention::Solidified));
        let counts: (i64, i64) = store
            .conn
            .lock()
            .unwrap()
            .query_row(
                "SELECT music_count,total_size FROM catalog_library_summary WHERE id='main'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(counts, (1, input.file_version.size as i64));
    }
}

#[test]
fn catalog_resource_publication_rejects_changed_file_without_identity_or_retention_changes() {
    let (dir, store) = store();
    let original = remote();
    store.batch_insert_music(vec![original.clone()]).unwrap();
    let path = dir.path().join("changed.wav");
    std::fs::write(&path, b"original bytes").unwrap();
    let input = publication(&original, &path);
    let mut scanned = Music::default();
    scanned.meta.id = MusicId::new();
    scanned.private.local_path = input.local_path.clone();
    scanned.private.library_id = input.library_id.clone();
    store.observe_local_resource(&scanned, input.file_version).unwrap();
    std::fs::write(&path, b"replacement with different length").unwrap();
    assert!(store.register_acquired_music_resource(&input).is_err());
    assert_eq!(
        store.resolve_music_identity(&original.meta.id).unwrap(),
        Some(original.meta.id.clone())
    );
    assert_eq!(
        store.resolve_music_identity(&scanned.meta.id).unwrap(),
        Some(scanned.meta.id.clone())
    );
    assert!(
        store
            .get_music_file_detail(&original.meta.id)
            .unwrap()
            .unwrap()
            .meta
            .content_key
            .is_none()
    );
    let candidates = store.resolve_music_resources(&scanned.meta.id).unwrap();
    assert_eq!(candidates[0].retention, Some(ResourceRetention::Managed));
    assert!(candidates[0].content_key.is_none());
}

#[test]
fn catalog_resource_publication_compensation_retains_an_already_registered_file() {
    // T2: model another admission having committed before compensation; the
    // real DB owner must leave its actual filesystem resource in place.
    let (dir, store) = store();
    let music = remote();
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let path = dir.path().join("registered.wav");
    let part = dir.path().join("returned.part");
    std::fs::write(&path, b"registered file").unwrap();
    let input = publication(&music, &path);
    store.register_acquired_music_resource(&input).unwrap();
    let observation = store
        .resolve_music_resources(&music.meta.id)
        .unwrap()
        .into_iter()
        .find_map(|candidate| candidate.observation)
        .unwrap();
    assert_eq!(
        store.compensate_failed_resource_publication(&input, &part).unwrap(),
        ResourcePublicationCompensation::Retained
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"registered file");
    assert!(!part.exists());
    assert_eq!(
        store.resolve_music_resources(&music.meta.id).unwrap()[0].observation,
        Some(observation)
    );
}

#[test]
fn complete_copy_lifecycle_changed_catalog_publishes_old_bytes_independently_and_replays() {
    // T2: real identity transactions, publication, restart and readable audio.
    // The source-continuity owner has already replaced the catalog key when the
    // earlier acquisition reaches publication. Its new metadata is not evidence
    // about the old file.
    for known_old_owner in [false, true] {
        let (dir, store) = store();
        let original = remote();
        store.batch_insert_music(vec![original.clone()]).unwrap();
        let path = dir.path().join("earlier-acquisition.wav");
        let bytes: Vec<u8> = vec![
            b'R', b'I', b'F', b'F', 40, 0, 0, 0, b'W', b'A', b'V', b'E', b'f', b'm', b't', b' ', 16, 0, 0, 0, 1, 0, 1,
            0, 0x40, 0x1f, 0, 0, 0x80, 0x3e, 0, 0, 2, 0, 16, 0, b'd', b'a', b't', b'a', 4, 0, 0, 0, 0, 0, 0, 32,
        ];
        std::fs::write(&path, &bytes).unwrap();
        let input = publication(&original, &path);
        let newer_key = FileContentKey::from_blake3_hex(blake3::hash(b"new representation").to_hex().as_str()).unwrap();
        let old_owner = known_old_owner.then(|| {
            let mut owner = remote();
            owner.meta.title = "Known old content".into();
            owner
        });
        if let Some(owner) = &old_owner {
            store.batch_insert_music(vec![owner.clone()]).unwrap();
        }
        {
            let mut conn = store.conn.lock().unwrap();
            let tx = conn.transaction().unwrap();
            identity::adopt_catalog_key_in_tx(&tx, &original.meta.id, &input.content_key, &mut Vec::new()).unwrap();
            // Use the same identity withdrawal/adoption owners as continuity.
            continuity::withdraw_catalog_key(&tx, &original.meta.id).unwrap();
            identity::adopt_catalog_key_in_tx(&tx, &original.meta.id, &newer_key, &mut Vec::new()).unwrap();
            if let Some(owner) = &old_owner {
                identity::adopt_catalog_key_in_tx(&tx, &owner.meta.id, &input.content_key, &mut Vec::new()).unwrap();
            }
            tx.commit().unwrap();
        }
        let original_before = store.get_music_file_detail(&original.meta.id).unwrap().unwrap();
        let confirmed = store.register_acquired_music_resource(&input).unwrap();
        let ResourceContentConfirmation::Confirmed {
            music_id: acquired_id,
            redirects,
        } = confirmed
        else {
            panic!("independent complete copy must commit");
        };
        assert_ne!(acquired_id, original.meta.id);
        assert!(!redirects.iter().any(|route| route.previous_id == original.meta.id));
        assert_eq!(
            store.get_music_file_detail(&original.meta.id).unwrap().unwrap(),
            original_before
        );
        assert_eq!(
            store.music_resource_content_key(&original.meta.id).unwrap(),
            Some(newer_key.clone())
        );
        assert_eq!(
            store.music_resource_content_key(&acquired_id).unwrap(),
            Some(input.content_key.clone())
        );
        if let Some(owner) = &old_owner {
            assert_eq!(acquired_id, owner.meta.id);
            assert_eq!(
                store.get_music_file_detail(&acquired_id).unwrap().unwrap().meta.title,
                "Known old content"
            );
        } else {
            let independent = store.get_music_file_detail(&acquired_id).unwrap().unwrap();
            assert_ne!(independent.meta.title, original.meta.title);
            assert!(independent.meta.cover_hash.is_empty());
            let task = store
                .claim_next_resource_metadata()
                .unwrap()
                .expect("new independent file needs normal extraction");
            assert_eq!(task.music_id, acquired_id);
        }
        let candidates = store.local_resources_for_content_key(&input.content_key).unwrap();
        assert_eq!(candidates.len(), 1);
        let ResourceLocator::LocalFile { path: local } = &candidates[0].locator else {
            panic!("local copy")
        };
        let pcm = decode_fixture_samples(std::fs::File::open(local).unwrap(), None);
        assert_eq!(pcm.samples, [0.0, 0.25]);
        drop(store);
        let reopened = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
        let replay = reopened.register_acquired_music_resource(&input).unwrap();
        assert!(matches!(replay, ResourceContentConfirmation::Confirmed { music_id, .. } if music_id == acquired_id));
        assert_eq!(
            reopened
                .local_resources_for_content_key(&input.content_key)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            reopened.music_resource_content_key(&original.meta.id).unwrap(),
            Some(newer_key)
        );
        assert_eq!(
            reopened.resolve_music_identity(&original.meta.id).unwrap(),
            Some(original.meta.id)
        );
    }
}

#[test]
fn cache_publish_reopens_original_associations_and_merges_file_evidence() {
    use crate::db::AcquiredFileFacts;
    use lianyin_share::structs::resource::{FileDerivation, ResourceSourceBasis};

    let (dir, store) = store();
    let first = remote();
    let second = remote();
    store.batch_insert_music(vec![first.clone(), second.clone()]).unwrap();
    let path = dir.path().join("saved.wav");
    std::fs::write(&path, b"same complete bytes").unwrap();
    let input = publication(&first, &path);
    let key = &input.content_key;
    let facts = AcquiredFileFacts {
        origin_root: Some("first".into()),
        filtered_on_acquisition: Some(false),
        derivation: FileDerivation {
            lossy_source: Some(true),
            upscaled: None,
        },
        basis: Some(ResourceSourceBasis {
            track_number: 7,
            ..Default::default()
        }),
    };
    store
        .register_acquired_music_resource_with_facts(&input, &facts, None)
        .unwrap();
    let observation = observation_for_path(&store.conn.lock().unwrap(), &input.local_path).unwrap();
    let other = AcquiredFileFacts {
        origin_root: Some("second".into()),
        filtered_on_acquisition: None,
        derivation: FileDerivation {
            lossy_source: None,
            upscaled: Some(true),
        },
        basis: None,
    };
    store
        .adopt_readable_resource_with_facts(
            &second.meta.id,
            observation,
            key,
            crate::db::CopyPurpose::Acquisition {
                destination: ResourceRetention::Cache,
                facts: &other,
                promoting: None,
            },
        )
        .unwrap();
    let before_save = store.acquired_file_facts(observation.instance_id, key).unwrap();
    assert_eq!(before_save.len(), 1, "reading the same bytes is not a save");
    assert_eq!(before_save[0].1.origin_root, facts.origin_root);
    let originals = |store: &SqliteStore| {
        store
            .conn
            .lock()
            .unwrap()
            .prepare(
                "SELECT DISTINCT p.reference_id FROM catalog_position_scope s
             JOIN catalog_position_member p ON p.id=s.member_id WHERE s.library_id='main'",
            )
            .unwrap()
            .query_map([], |r| r.get::<_, MusicId>(0))
            .unwrap()
            .collect::<rusqlite::Result<std::collections::BTreeSet<_>>>()
            .unwrap()
    };
    assert_eq!(originals(&store), [first.meta.id.clone()].into());
    assert!(before_save[0].1.derivation.is_lossy_upscale());
    for evidence in [&other, &AcquiredFileFacts::default()] {
        store
            .adopt_readable_resource_with_facts(
                &second.meta.id,
                observation,
                key,
                crate::db::CopyPurpose::Acquisition {
                    destination: ResourceRetention::Solidified,
                    facts: evidence,
                    promoting: None,
                },
            )
            .unwrap();
    }
    drop(store);
    let reopened = SqliteStore::new(&dir.path().join("catalog.db"), SecretKey::generate().public()).unwrap();
    assert_eq!(
        originals(&reopened),
        [first.meta.id.clone(), second.meta.id.clone()].into()
    );
    let rows = reopened.acquired_file_facts(observation.instance_id, key).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|(_, fact)| fact.derivation.is_lossy_upscale()));
    assert!(rows.iter().any(|(id, fact)| id == &first.meta.id
        && fact.basis == facts.basis
        && fact.filtered_on_acquisition == Some(false)));
    assert!(
        rows.iter()
            .any(|(id, fact)| id == &second.meta.id && fact.basis.is_none())
    );
}

#[test]
fn cache_management_source_change_preserves_the_old_copy_without_rebinding_the_source() {
    // T2: the local transaction receives the same withdrawal as a confirmed
    // remote file change. The original entry can remain without a new hash.
    let (dir, store) = store();
    let music = remote();
    store.batch_insert_music(vec![music.clone()]).unwrap();
    let path = dir.path().join("previous.wav");
    std::fs::write(&path, b"previous bytes").unwrap();
    let mut previous = publication(&music, &path);
    previous.retention = ResourceRetention::Cache;
    previous.library_id = None;
    let key = &previous.content_key;
    let facts = crate::db::AcquiredFileFacts {
        basis: Some(lianyin_share::structs::resource::ResourceSourceBasis::from_music(
            &music,
        )),
        ..Default::default()
    };
    store
        .register_acquired_music_resource_with_facts(&previous, &facts, None)
        .unwrap();
    let cleanup = store
        .cleanup_catalog(&lianyin_share::structs::invoke::CleanupCatalogInvoke {
            library_id: None,
            limit: 10,
        })
        .unwrap();
    assert_eq!(
        cleanup.deleted, 0,
        "a cache page row still needs its playable catalog entry"
    );
    {
        let mut connection = store.conn.lock().unwrap();
        let tx = connection.transaction().unwrap();
        continuity::withdraw_catalog_key(&tx, &music.meta.id).unwrap();
        tx.commit().unwrap();
    }
    let copies = store.local_resources_for_content_key(key).unwrap();
    assert_eq!(copies.len(), 1, "registered cache still playable by its own file key");
    let copy = &copies[0];
    assert_ne!(copy.music_id, music.meta.id);
    assert!(
        store
            .resolve_music_resources(&music.meta.id)
            .unwrap()
            .iter()
            .all(|r| r.retention != Some(ResourceRetention::Cache))
    );
    let page = store
        .audio_cache_page(lianyin_share::structs::invoke::GetAudioCachePageInvoke { offset: 0, limit: 10 })
        .unwrap();
    let [cached] = &page.items[..] else {
        panic!("expected one cache row")
    };
    assert_eq!(page.total_bytes, cached.file.observation.file_version.size);
    assert_eq!(cached.file.original_id, music.meta.id);
    assert_eq!(cached.meta.title, music.meta.title);
    assert_eq!(store.verify_cached_audio(&cached.file).unwrap(), copy.music_id);
    let saved_path = dir.path().join("saved.wav");
    std::fs::copy(&path, &saved_path).unwrap();
    let saved = publication(&music, &saved_path);
    store
        .register_acquired_music_resource_with_facts(&saved, &facts, Some(cached.file.observation))
        .unwrap();
    assert!(store.music_resource_content_key(&music.meta.id).unwrap().is_none());
    let copies = store.local_resources_for_content_key(key).unwrap();
    let main = copies
        .iter()
        .find(|r| r.retention == Some(ResourceRetention::Solidified))
        .unwrap();
    assert_eq!(main.music_id, copy.music_id);
    let facts = store
        .acquired_file_facts(main.observation.unwrap().instance_id, key)
        .unwrap();
    assert_eq!(facts[0].0, music.meta.id);
}

#[test]
fn cache_publish_pending_external_version_never_borrows_the_previous_position() {
    use crate::external_source::{ExternalEntry, ExternalVersion};
    use lianyin_share::structs::{
        external_source::ExternalSourceKind,
        resource::{ResourceReadConstraint, ResourceReadVersion},
    };
    let (dir, store) = store();
    store
        .create_external_library(&Library::empty("webdav".into()), ExternalSourceKind::WebDav, false)
        .unwrap();
    let admit = |size| {
        let mut music = Music::default();
        music.meta.album = "Previous".into();
        store
            .admit_external_entries(
                "webdav",
                1,
                &[ExternalEntry {
                    native_id: "/track.wav".into(),
                    version: ExternalVersion {
                        size: Some(size),
                        ..Default::default()
                    },
                    music,
                }],
            )
            .unwrap()
            .resources
            .remove(0)
    };
    let first = admit(3);
    let pending = admit(7);
    assert_eq!(pending.music_id, first.music_id);
    assert_ne!(pending.revision, first.revision);
    let (original, facts) = store
        .acquisition_source(
            &pending.music_id,
            None,
            &ResourceReadConstraint {
                instance_id: Some(pending.instance_id),
                version: Some(ResourceReadVersion::External {
                    revision: pending.revision,
                }),
                ..Default::default()
            },
        )
        .unwrap();
    let mut music = Music::default();
    music.meta.id = original;
    let path = dir.path().join("pending.wav");
    std::fs::write(&path, b"version").unwrap();
    store
        .register_acquired_music_resource_with_facts(&publication(&music, &path), &facts, None)
        .unwrap();
    let members: i64 = store
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT count(*) FROM catalog_position_scope WHERE library_id='main'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!((facts.basis.is_some(), members), (false, 0));
}

#[test]
fn cache_publish_recovery_uses_original_tags_without_replaying_an_older_download() {
    use crate::db::RemoteMusicLocalizationInput;
    use lianyin_share::structs::resource::{
        DirectResourceFact, DirectResourceInstance, ResourceReadConstraint, ResourceSourceBasis,
    };
    let (dir, store) = store();
    let path = dir.path().join("received.wav");
    std::fs::write(&path, b"same version").unwrap();
    let mut song = remote();
    let mut file = publication(&song, &path);
    let remote = song.meta.id.clone();
    song.meta.content_key = Some(file.content_key.clone());
    song.meta.album = "Initial".into();
    let mut input = RemoteMusicLocalizationInput {
        requested_music_id: remote.clone(),
        resolved_music_id: remote.clone(),
        meta: song.meta,
    };
    let local = store
        .localize_remote_music_batch("peer", std::slice::from_ref(&input))
        .unwrap()
        .local_music_ids
        .remove(0);
    let selected = ResourceReadConstraint {
        content_key: input.meta.content_key.clone(),
        ..Default::default()
    };
    let (original, early) = store
        .acquisition_source(&local, Some(("peer", &remote)), &selected)
        .unwrap();
    file.music_id = original;
    input.meta.album = "Adopted".into();
    input.meta.resource_facts.push(DirectResourceFact {
        issuer: "peer".into(),
        scope: remote.clone(),
        revision: 1,
        permanent_count: 1,
        single: Some(DirectResourceInstance {
            instance_id: ResourceInstanceId::new(),
            revision: 1,
            content_key: input.meta.content_key.clone(),
            source_basis: Some(ResourceSourceBasis {
                album: "Original".into(),
                track_number: 7,
                ..Default::default()
            }),
        }),
    });
    store.localize_remote_music_batch("peer", &[input]).unwrap();
    let (_, latest) = store
        .acquisition_source(&local, Some(("peer", &remote)), &selected)
        .unwrap();
    let key = store.auth_public_key;
    drop(store);
    let store = SqliteStore::new(&dir.path().join("catalog.db"), key).unwrap();
    store
        .register_acquired_music_resource_with_facts(&file, &early, None)
        .unwrap();
    let saved: String = store
        .conn
        .lock()
        .unwrap()
        .query_row(
            "SELECT json_extract(p.evidence,'$.album') FROM catalog_position_member p
         JOIN catalog_position_scope s ON s.member_id=p.id WHERE s.library_id='main'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let basis = latest.basis.unwrap();
    assert_eq!(
        (basis.album, basis.track_number, saved),
        ("Original".to_string(), 7, "Original".to_string())
    );
}

// Forwarding needs both the response handler and the peer reader from the full build.
#[cfg(not(feature = "local-preview"))]
include!("private_tests/publication_tests.rs");
