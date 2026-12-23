#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Barrier, Mutex};

use lianyin_share::structs::{
    library::{Library, LibraryMeta, LibraryPrivate, LibraryStats},
    lyrics::{LyricsFormat, LyricsParseStatus, LyricsSource},
    music::{Music, MusicDetail, MusicId, MusicMeta, MusicPrivate, ScrapeStatus},
    sharing::{MusicOrigin, RemoteSource},
};

use crate::db::AppDb;
use crate::db::sqlite_store::MusicLyricsRow;
use crate::resource_publication::{CacheWriter, ResourcePublicationNotifier};

#[derive(Default)]
struct MockFinalizeNotifier {
    music_ids: Mutex<Vec<MusicId>>,
}

impl MockFinalizeNotifier {
    fn recorded_ids(&self) -> Vec<MusicId> {
        self.music_ids.lock().unwrap().clone()
    }
}

impl ResourcePublicationNotifier for MockFinalizeNotifier {
    fn resource_published(&self, confirmation: lianyin_share::structs::resource::ResourceContentConfirmation) {
        if let lianyin_share::structs::resource::ResourceContentConfirmation::Confirmed { music_id, redirects } =
            confirmation
        {
            let ids = std::iter::once(music_id)
                .chain(redirects.into_iter().map(|redirect| redirect.previous_id))
                .collect::<std::collections::BTreeSet<_>>();
            self.music_ids.lock().unwrap().extend(ids);
        }
    }
}

fn tmp_app_db() -> (AppDb, tempfile::TempDir) {
    let temp_dir = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(temp_dir.path()).unwrap();
    db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
        .unwrap();
    (db, temp_dir)
}

fn mk_library(id: &str, path: &Path, is_default: bool) -> Library {
    Library {
        meta: LibraryMeta {
            id: id.to_string(),
            path: lianyin_share::normalize_path(path),
            name: id.to_string(),
            cover_hash: String::new(),
        },
        stats: LibraryStats::default(),
        private: LibraryPrivate {
            scan_policy: Default::default(),
            external: None,
            enabled: true,
            shared: false,
            is_scanning: false,
            scrape_ready: true,
            last_scanned: None,
            source: None,
            is_default,
        },
        parent_id: None,
    }
}

fn mk_remote_music(id_seed: &str, hash: &str, endpoint_id: &str) -> Music {
    Music {
        meta: MusicMeta {
            id: MusicId::new(),
            hash: hash.to_string(),
            title: format!("remote-{id_seed}"),
            artist: "artist".to_string(),
            album: "album".to_string(),
            album_artist: "artist".to_string(),
            origin_type: "Remote".to_string(),
            ..Default::default()
        },
        detail: MusicDetail {
            format: "aac".to_string(),
            ..Default::default()
        },
        private: MusicPrivate {
            local_path: String::new(),
            library_id: None,
            scrape_status: ScrapeStatus::Completed,
            origin: MusicOrigin::Remote {
                endpoints: vec![RemoteSource {
                    endpoint_id: endpoint_id.to_string(),
                    remote_id: MusicId::new(),
                }],
            },
            ..Default::default()
        },
    }
}

fn mk_local_music(
    id_seed: &str,
    hash: &str,
    library_id: &str,
    local_path: &Path,
    format: &str,
    status: ScrapeStatus,
) -> Music {
    Music {
        meta: MusicMeta {
            id: MusicId::new(),
            hash: hash.to_string(),
            title: format!("local-{id_seed}"),
            artist: "artist".to_string(),
            album: "album".to_string(),
            album_artist: "artist".to_string(),
            origin_type: "Local".to_string(),
            ..Default::default()
        },
        detail: MusicDetail {
            format: format.to_string(),
            ..Default::default()
        },
        private: MusicPrivate {
            local_path: lianyin_share::normalize_path(local_path),
            library_id: Some(library_id.to_string()),
            scrape_status: status,
            origin: MusicOrigin::Local,
            ..Default::default()
        },
    }
}

fn lyrics_row(music_id: MusicId, source: LyricsSource, content_hash: &str) -> MusicLyricsRow {
    MusicLyricsRow {
        music_id,
        format: LyricsFormat::Lrc,
        source,
        raw_text: "[00:01.000]line one".to_string(),
        raw_size: 18,
        content_hash: content_hash.to_string(),
        parse_status: LyricsParseStatus::Ok,
        last_error: String::new(),
        sidecar_path: "/tmp/song.lrc".to_string(),
        sidecar_mtime_ms: 7,
        sidecar_size: 8,
        updated_at_ms: 9,
    }
}

fn fetch_music(db: &AppDb, music_id: &MusicId) -> Option<Music> {
    db.get_list_music(vec![music_id.clone()]).unwrap().into_iter().next()
}

fn ensure_default_library(db: &AppDb, root: &Path) -> PathBuf {
    let library_dir = root.join("library");
    fs::create_dir_all(&library_dir).unwrap();
    db.create_library(&mk_library("main", &library_dir, true)).unwrap();
    library_dir
}

pub(in crate::music_player) fn minimal_wav_payload() -> Vec<u8> {
    vec![
        b'R', b'I', b'F', b'F', 36, 0, 0, 0, b'W', b'A', b'V', b'E', b'f', b'm', b't', b' ', 16, 0, 0, 0, 1, 0, 1, 0,
        0x44, 0xAC, 0, 0, 0x88, 0x58, 0x01, 0, 2, 0, 16, 0, b'd', b'a', b't', b'a', 0, 0, 0, 0,
    ]
}

/// Generate a minimal, legal AIFF container: mono 16-bit PCM, 8 frames at 8 kHz.
fn minimal_aiff_pcm_payload() -> Vec<u8> {
    let sample_data = [0_u8; 16];
    let form_size = 4 + (8 + 18) + (8 + 8 + sample_data.len()) as u32;
    let mut bytes = Vec::with_capacity(form_size as usize + 8);
    bytes.extend_from_slice(b"FORM");
    bytes.extend_from_slice(&form_size.to_be_bytes());
    bytes.extend_from_slice(b"AIFF");
    bytes.extend_from_slice(b"COMM");
    bytes.extend_from_slice(&18_u32.to_be_bytes());
    bytes.extend_from_slice(&1_u16.to_be_bytes());
    bytes.extend_from_slice(&8_u32.to_be_bytes());
    bytes.extend_from_slice(&16_u16.to_be_bytes());
    bytes.extend_from_slice(&[0x40, 0x0b, 0xfa, 0, 0, 0, 0, 0, 0, 0]);
    bytes.extend_from_slice(b"SSND");
    bytes.extend_from_slice(&(8_u32 + sample_data.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&0_u32.to_be_bytes());
    bytes.extend_from_slice(&0_u32.to_be_bytes());
    bytes.extend_from_slice(&sample_data);
    bytes
}

fn invalid_audio_payload() -> Vec<u8> {
    b"not-audio-format".to_vec()
}

fn part_files(library_dir: &Path) -> Vec<PathBuf> {
    let tmp_dir = library_dir.join(".tmp");
    if !tmp_dir.exists() {
        return Vec::new();
    }
    fs::read_dir(tmp_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("part"))
        .collect()
}

fn write_complete(writer: &mut CacheWriter, bytes: &[u8]) {
    writer.write_chunk(0, bytes);
    assert!(writer.is_complete());
}

// T2: a complete stream can make a catalog-only pending entry readable.
// Exercise the default notifier, sleeping workers and final persisted metadata.
#[tokio::test]
async fn startup_complete_cache_wakes_metadata_without_rehashing() {
    use crate::{emit_sender::EmitSender, handler::scrape::ScrapeScheduler};
    use lianyin_share::structs::emit::Emt;
    use tokio::time::{Duration, timeout};
    use tokio_util::sync::CancellationToken;
    let (db, dir) = tmp_app_db();
    ensure_default_library(&db, dir.path());
    let mut remote = mk_remote_music("pending-cache", "", "synthetic-source");
    remote.private.scrape_status = ScrapeStatus::Pending;
    let id = remote.meta.id.clone();
    db.batch_insert_music(vec![remote]).unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let shutdown = CancellationToken::new();
    let scheduler = ScrapeScheduler::new(db.clone(), Arc::new(EmitSender { emt_tx: tx }), shutdown.clone(), None);
    scheduler.prepare().await.unwrap();
    let workers = scheduler.start_workers();
    let result = timeout(Duration::from_secs(5), async {
        while !matches!(rx.recv().await, Some(Emt::LibScrapeReadyChanged(_))) {}
        let bytes = minimal_wav_payload();
        let mut writer = CacheWriter::new(db.clone(), Some(id.clone()), None, bytes.len() as u64, None).unwrap();
        write_complete(&mut writer, &bytes);
        assert!(writer.try_finalize().is_some());
        loop {
            if let Some(Emt::MusicMetadataUpdated(update)) = rx.recv().await {
                if update.metas.iter().any(|meta| meta.id == id)
                    && fetch_music(&db, &id).unwrap().private.scrape_status == ScrapeStatus::Completed
                {
                    break;
                }
            }
        }
        let current = fetch_music(&db, &id).unwrap();
        assert_eq!(current.meta.title, "remote-pending-cache");
        assert!(current.meta.content_key.is_some());
        assert!(db.claim_next_resource_hash().unwrap().is_none());
    })
    .await;
    shutdown.cancel();
    for worker in workers {
        worker.await.unwrap();
    }
    result.expect("complete-cache publication must wake the real metadata consumer");
}

// T2: file acquisition, format probing and real AppDb registration must agree.
#[test]
fn catalog_resource_cache_writer_publishes_actual_file_without_readopting_metadata() {
    let (db, dir) = tmp_app_db();
    let library_dir = ensure_default_library(&db, dir.path());
    let notifier = Arc::new(MockFinalizeNotifier::default());
    let remote = mk_remote_music("remote-root", "", "endpoint-a");
    let remote_id = remote.meta.id.clone();
    db.batch_insert_music(vec![remote]).unwrap();
    let mut before = fetch_music(&db, &remote_id).unwrap();
    let bytes = minimal_wav_payload();
    before.meta.content_key = Some(
        lianyin_share::structs::resource::FileContentKey::from_blake3_hex(blake3::hash(&bytes).to_hex().as_str())
            .unwrap(),
    );
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(remote_id.clone()),
        None,
        bytes.len() as u64,
        None,
        notifier.clone(),
    )
    .unwrap();
    write_complete(&mut writer, &bytes);
    let path = writer.try_finalize().unwrap();
    assert_eq!(path.parent(), Some(library_dir.as_path()));
    assert_eq!(path.extension().unwrap(), "wav");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fetch_music(&db, &remote_id).unwrap(), before);
    assert_local_instance(&db, &remote_id, &path);
    assert!(writer.try_finalize().is_none());
    assert_eq!(notifier.recorded_ids(), vec![remote_id]);
    assert!(part_files(db.audio_cache_dir()).is_empty());
}

// T2: normal chunked acquisition installs its full identity immediately and
// acquiring those bytes again reuses the already readable physical copy.
#[test]
fn catalog_resource_cache_writer_saves_stream_identity_and_reuses_complete_copy() {
    use lianyin_media::file_identity::{FileIdentityCheck, hash_file_for_observation, resource_file_version};
    use lianyin_share::structs::resource::{ResourceLocator, ResourceRetention};
    let (db, dir) = tmp_app_db();
    let library_dir = ensure_default_library(&db, dir.path());
    // A regular library original may disappear with a removable drive.
    // Reuse the independent cache, and later the saved main-library copy.
    db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Cache)
        .unwrap();
    let remote = mk_remote_music("stream-key-reuse", "", "endpoint-a");
    let id = remote.meta.id.clone();
    db.batch_insert_music(vec![remote]).unwrap();
    let bytes = minimal_wav_payload();
    // Independent one-shot fixture identity; SUT receives only streaming chunks.
    let other = dir.path().join("other");
    fs::create_dir(&other).unwrap();
    db.create_library(&mk_library("other", &other, false)).unwrap();
    let add_folder = |root: &str, path: &Path, name: &str| {
        let folder = path.join(name);
        fs::create_dir(&folder).unwrap();
        let mut child = mk_library(name, &folder, false);
        child.parent_id = Some(root.into());
        db.create_library(&child).unwrap();
        folder
    };
    let source = add_folder("other", &other, "managed").join("source.wav");
    fs::write(&source, &bytes).unwrap();
    let version = resource_file_version(&fs::metadata(&source).unwrap()).unwrap();
    let FileIdentityCheck::Verified {
        content_key: expected, ..
    } = hash_file_for_observation(&source, version).unwrap()
    else {
        panic!("fixture is unchanged")
    };
    let register = |library: &str, path: &Path| {
        let music = mk_local_music(library, library, library, path, "wav", ScrapeStatus::Completed);
        db.batch_insert_music(vec![music.clone()]).unwrap();
        let version = resource_file_version(&fs::metadata(path).unwrap()).unwrap();
        let observation = db.observe_local_resources(&[(music, version)]).unwrap()[0];
        db.confirm_resource_content(observation, &expected).unwrap();
    };
    register("managed", &source);
    let acquire = || {
        let mut writer = CacheWriter::new_with_notifier(
            db.clone(),
            Some(id.clone()),
            None,
            bytes.len() as u64,
            None,
            Arc::new(MockFinalizeNotifier::default()),
        )
        .unwrap();
        for (index, chunk) in bytes.chunks(7).enumerate() {
            writer.write_chunk((index * 7) as u64, chunk);
        }
        writer.try_finalize().unwrap()
    };
    let first = acquire();
    let second = acquire();
    let candidates = db.resolve_music_resources(&id).unwrap();
    let copy = candidates
        .iter()
        .find(|candidate| {
            matches!(&candidate.locator,
        ResourceLocator::LocalFile { path } if Path::new(path) == first)
        })
        .unwrap();
    assert_eq!(copy.content_key.as_ref(), Some(&expected));
    assert!(
        first.starts_with(db.audio_cache_dir()),
        "the original is not an independent copy"
    );
    assert_eq!(second, first, "identical complete acquisition reuses the physical copy");
    assert_eq!(copy.library_id, None);
    assert_eq!(copy.retention, Some(ResourceRetention::Cache));
    assert_eq!(fs::read(first).unwrap(), bytes);
    assert!(published_files(&library_dir).is_empty());
    assert!(
        db.claim_next_resource_hash().unwrap().is_none(),
        "a full stream must not need a second read for identity"
    );
    assert!(part_files(db.audio_cache_dir()).is_empty());

    let nested = add_folder("main", &library_dir, "album").join("saved.wav");
    fs::write(&nested, &bytes).unwrap();
    register("album", &nested);
    db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Save)
        .unwrap();
    let saved = acquire();
    assert_eq!(saved, nested, "reuse a confirmed copy anywhere under the main root");
    assert_eq!(acquire(), saved, "the main copy satisfies later saves");
    assert_eq!(fs::read(source).unwrap(), bytes, "other library keeps its original");
}

#[test]
fn cache_writer_finalizes_generated_aiff_with_canonical_extension() {
    let (db, dir) = tmp_app_db();
    let library_dir = ensure_default_library(&db, dir.path());
    let remote = mk_remote_music("remote-aiff", "old-tags", "endpoint-a");
    let remote_id = remote.meta.id.clone();
    db.batch_insert_music(vec![remote]).unwrap();
    let bytes = minimal_aiff_pcm_payload();
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(remote_id.clone()),
        Some("mp3".into()),
        bytes.len() as u64,
        None,
        Arc::new(MockFinalizeNotifier::default()),
    )
    .unwrap();
    write_complete(&mut writer, &bytes);
    let path = writer.try_finalize().unwrap();
    assert_eq!(path.parent(), Some(library_dir.as_path()));
    assert_eq!(path.extension().unwrap(), "aiff");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fetch_music(&db, &remote_id).unwrap().detail.format, "aac");
    assert_local_instance(&db, &remote_id, &path);
}

#[test]
fn cache_writer_preserves_complete_part_when_container_probe_fails() {
    for hint in [None, Some("mpeg".into())] {
        let (db, dir) = tmp_app_db();
        let library_dir = ensure_default_library(&db, dir.path());
        let notifier = Arc::new(MockFinalizeNotifier::default());
        let remote = mk_remote_music("remote-unknown", "", "endpoint-a");
        let id = remote.meta.id.clone();
        db.batch_insert_music(vec![remote]).unwrap();
        let before = fetch_music(&db, &id).unwrap();
        let bytes = invalid_audio_payload();
        let mut writer = CacheWriter::new_with_notifier(
            db.clone(),
            Some(id.clone()),
            hint,
            bytes.len() as u64,
            None,
            notifier.clone(),
        )
        .unwrap();
        write_complete(&mut writer, &bytes);
        assert!(writer.try_finalize().is_none());
        drop(writer);
        assert!(published_files(&library_dir).is_empty());
        let parts = part_files(db.audio_cache_dir());
        assert_eq!(parts.len(), 1);
        assert_eq!(fs::read(&parts[0]).unwrap(), bytes);
        assert!(notifier.recorded_ids().is_empty());
        assert_eq!(fetch_music(&db, &id).unwrap(), before);
        let candidates = db.resolve_music_resources(&id).unwrap();
        assert_eq!(candidates.len(), 1);
        assert!(matches!(
            candidates[0].locator,
            lianyin_share::structs::resource::ResourceLocator::PeerMusic { .. }
        ));
    }
}

#[test]
fn catalog_resource_cache_writer_does_not_reuse_legacy_hash_named_bytes() {
    let (db, dir) = tmp_app_db();
    let library_dir = ensure_default_library(&db, dir.path());
    let remote = mk_remote_music("remote-reuse", "hash-reuse", "endpoint-a");
    let remote_id = remote.meta.id.clone();
    let existing_path = library_dir.join("hash-reuse.flac");
    fs::write(&existing_path, b"live-local-file").unwrap();
    let local = mk_local_music(
        "existing",
        "hash-reuse",
        "main",
        &existing_path,
        "flac",
        ScrapeStatus::Completed,
    );
    let local_id = local.meta.id.clone();
    db.batch_insert_music(vec![remote, local]).unwrap();
    let before = fetch_music(&db, &local_id).unwrap();
    let bytes = minimal_wav_payload();
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(remote_id.clone()),
        None,
        bytes.len() as u64,
        None,
        Arc::new(MockFinalizeNotifier::default()),
    )
    .unwrap();
    write_complete(&mut writer, &bytes);
    let path = writer.try_finalize().unwrap();
    assert_ne!(path, existing_path);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&existing_path).unwrap(), b"live-local-file");
    assert!(part_files(db.audio_cache_dir()).is_empty());
    assert_eq!(fetch_music(&db, &local_id).unwrap(), before);
    let music = fetch_music(&db, &remote_id).unwrap();
    assert_eq!(music.detail.format, "aac");
    assert!(music.private.local_path.is_empty());
    assert_local_instance(&db, &remote_id, &path);
}

#[test]
fn cache_writer_concurrent_files_with_same_legacy_tags_preserve_their_own_bytes() {
    let (db, dir) = tmp_app_db();
    let library_dir = ensure_default_library(&db, dir.path());
    let first = mk_remote_music("first", "same-tags", "endpoint-a");
    let second = mk_remote_music("second", "same-tags", "endpoint-b");
    let ids = [first.meta.id.clone(), second.meta.id.clone()];
    db.batch_insert_music(vec![first, second]).unwrap();
    let wav = |sample: u8| {
        let mut bytes = minimal_wav_payload();
        bytes[4..8].copy_from_slice(&38_u32.to_le_bytes());
        bytes[40..44].copy_from_slice(&2_u32.to_le_bytes());
        bytes.extend_from_slice(&[sample, 0]);
        bytes
    };
    let bytes_a = wav(0);
    let bytes_b = wav(1);
    let writer = |id: MusicId, bytes: &[u8]| {
        let mut writer = CacheWriter::new_with_notifier(
            db.clone(),
            Some(id),
            None,
            bytes.len() as u64,
            None,
            Arc::new(MockFinalizeNotifier::default()),
        )
        .unwrap();
        write_complete(&mut writer, bytes);
        writer
    };
    let mut first = writer(ids[0].clone(), &bytes_a);
    let mut second = writer(ids[1].clone(), &bytes_b);
    let barrier = Barrier::new(3);
    let (path_a, path_b) = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            barrier.wait();
            first.try_finalize().unwrap()
        });
        let b = scope.spawn(|| {
            barrier.wait();
            second.try_finalize().unwrap()
        });
        barrier.wait();
        (a.join().unwrap(), b.join().unwrap())
    });
    assert_ne!(path_a, path_b);
    assert_eq!(fs::read(&path_a).unwrap(), bytes_a);
    assert_eq!(fs::read(&path_b).unwrap(), bytes_b);
    assert_local_instance(&db, &ids[0], &path_a);
    assert_local_instance(&db, &ids[1], &path_b);
    assert_eq!(published_files(&library_dir).len(), 2);
    assert!(part_files(db.audio_cache_dir()).is_empty());
}

#[test]
fn cache_writer_preserves_lyrics_when_complete_file_is_registered() {
    let (db, dir) = tmp_app_db();
    let library_dir = ensure_default_library(&db, dir.path());
    let notifier = Arc::new(MockFinalizeNotifier::default());
    let remote = mk_remote_music("remote-lyrics", "old-tags", "endpoint-a");
    let id = remote.meta.id.clone();
    db.batch_insert_music(vec![remote]).unwrap();
    let lyrics = lyrics_row(id.clone(), LyricsSource::SidecarLrc, "adopted-lyrics");
    db.upsert_music_lyrics(&lyrics).unwrap();
    let bytes = minimal_wav_payload();
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(id.clone()),
        None,
        bytes.len() as u64,
        None,
        notifier.clone(),
    )
    .unwrap();
    writer.write_chunk(0, &bytes[..4]);
    assert!(writer.try_finalize().is_none());
    assert!(published_files(&library_dir).is_empty());
    assert!(notifier.recorded_ids().is_empty());
    writer.write_chunk(4, &bytes[4..]);
    let path = writer.try_finalize().unwrap();
    assert_local_instance(&db, &id, &path);
    assert_eq!(
        fetch_music(&db, &id).unwrap().private.scrape_status,
        ScrapeStatus::Completed
    );
    assert_eq!(db.get_music_lyrics_row(&id).unwrap().unwrap(), lyrics);
    assert_eq!(notifier.recorded_ids(), vec![id]);
}

#[test]
fn cache_writer_registration_failure_returns_only_its_new_file_to_part() {
    let (db, dir) = tmp_app_db();
    let library_dir = ensure_default_library(&db, dir.path());
    let notifier = Arc::new(MockFinalizeNotifier::default());
    let existing = library_dir.join("existing.wav");
    fs::write(&existing, b"unrelated file").unwrap();
    let bytes = minimal_wav_payload();
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(MusicId::new()),
        None,
        bytes.len() as u64,
        None,
        notifier.clone(),
    )
    .unwrap();
    write_complete(&mut writer, &bytes);
    assert!(writer.try_finalize().is_none());
    drop(writer);
    assert_eq!(published_files(&library_dir), vec![existing.clone()]);
    assert_eq!(fs::read(existing).unwrap(), b"unrelated file");
    let parts = part_files(db.audio_cache_dir());
    assert_eq!(parts.len(), 1);
    assert_eq!(fs::read(&parts[0]).unwrap(), bytes);
    assert!(notifier.recorded_ids().is_empty());
}

#[test]
fn cache_writer_discards_writes_past_the_selected_extent() {
    for (offset, size) in [(1, 44), (0, 1)] {
        let (db, dir) = tmp_app_db();
        let library_dir = ensure_default_library(&db, dir.path());
        let mut writer = CacheWriter::new(db.clone(), Some(MusicId::new()), None, size, None).unwrap();
        writer.write_chunk(offset, &minimal_wav_payload());
        assert!(!writer.is_complete());
        assert!(writer.try_finalize().is_none());
        drop(writer);
        assert!(part_files(db.audio_cache_dir()).is_empty());
        assert!(published_files(&library_dir).is_empty());
    }
}

fn published_files(library_dir: &Path) -> Vec<PathBuf> {
    let mut files = fs::read_dir(library_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.is_file())
        .collect::<Vec<_>>();
    files.sort();
    files
}

fn assert_local_instance(db: &AppDb, id: &MusicId, path: &Path) {
    let candidates = db
        .resolve_music_resources(id)
        .unwrap()
        .into_iter()
        .filter(|candidate| {
            matches!(
                &candidate.locator,
                lianyin_share::structs::resource::ResourceLocator::LocalFile { .. }
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(candidates.len(), 1);
    assert_eq!(
        candidates[0].locator,
        lianyin_share::structs::resource::ResourceLocator::LocalFile {
            path: lianyin_share::normalize_path(path)
        }
    );
    assert_eq!(
        candidates[0].observation.unwrap().file_version.size,
        fs::metadata(path).unwrap().len()
    );
    assert_eq!(
        candidates[0].retention,
        Some(lianyin_share::structs::resource::ResourceRetention::Solidified)
    );
}

#[test]
fn resource_retention_writer_freezes_policy_and_unifies_complete_bytes() {
    // T2: acquisition/probe, real file locks, JSON persistence and SQLite must
    // agree. A pure policy test cannot establish the actual published bytes.
    use lianyin_share::structs::resource::ResourceRetention;
    let (db, dir) = tmp_app_db();
    let music = mk_remote_music("retention", "", "peer");
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let bytes = minimal_wav_payload();
    let notifier = Arc::new(MockFinalizeNotifier::default());
    assert_eq!(
        db.get_backend_settings().unwrap().audio_retention,
        lianyin_share::structs::settings::AudioRetention::Save
    );
    // No configured library: normal complete acquisition remains available.
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(music.meta.id.clone()),
        None,
        bytes.len() as u64,
        None,
        notifier.clone(),
    )
    .unwrap();
    let library = ensure_default_library(&db, dir.path());
    writer.write_chunk(0, &bytes);
    let cached = writer.try_finalize().unwrap();
    assert!(cached.starts_with(dir.path().join("audio-cache")));
    assert_eq!(fs::read(&cached).unwrap(), bytes);
    let copies = db
        .local_resources_for_content_key(
            &lianyin_share::structs::resource::FileContentKey::from_blake3_hex(blake3::hash(&bytes).to_hex().as_str())
                .unwrap(),
        )
        .unwrap();
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].retention, Some(ResourceRetention::Cache));
    assert_eq!(copies[0].library_id, None);
    // The next writer freezes a real long-term target even if toggled off later.
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(music.meta.id.clone()),
        None,
        bytes.len() as u64,
        None,
        notifier.clone(),
    )
    .unwrap();
    let mut stale = db.get_backend_settings().unwrap();
    db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::Cache)
        .unwrap();
    stale.gapless = false;
    db.set_backend_settings(&stale).unwrap();
    assert_eq!(
        db.get_backend_settings().unwrap().audio_retention,
        lianyin_share::structs::settings::AudioRetention::Cache
    );
    assert!(!db.get_backend_settings().unwrap().gapless);
    writer.write_chunk(0, &bytes);
    let retained = writer.try_finalize().unwrap();
    assert_ne!(retained, cached);
    assert!(retained.starts_with(&library));
    assert_eq!(fs::read(&retained).unwrap(), bytes);
    let reopened = AppDb::new_for_test(dir.path()).unwrap();
    assert_eq!(
        reopened.get_backend_settings().unwrap().audio_retention,
        lianyin_share::structs::settings::AudioRetention::Cache
    );
    // A later cache-only acquisition reuses the readable long-term copy first.
    let mut writer = CacheWriter::new_with_notifier(
        reopened.clone(),
        Some(music.meta.id.clone()),
        None,
        bytes.len() as u64,
        None,
        notifier,
    )
    .unwrap();
    writer.write_chunk(0, &bytes);
    assert_eq!(writer.try_finalize().unwrap(), retained);
    assert!(!cached.exists(), "a successful save retires the previous private copy");
    let result = reopened.clear_audio_cache().unwrap();
    assert_eq!(result.deleted_files, 0);
    assert_eq!(result.deleted_bytes, 0);
    assert!(retained.exists());
}

#[test]
fn resource_retention_incomplete_writer_holds_temporary_file_until_exit() {
    // T2: real writer lifetime and cleanup owner must coordinate on the File,
    // including before any resource row exists.
    let (db, _dir) = tmp_app_db();
    let music = mk_remote_music("partial", "", "peer");
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let bytes = minimal_wav_payload();
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(music.meta.id.clone()),
        None,
        bytes.len() as u64,
        None,
        Arc::new(MockFinalizeNotifier::default()),
    )
    .unwrap();
    writer.write_chunk(0, &bytes[..20]);
    let part = fs::read_dir(db.audio_cache_dir().join(".tmp"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let competing_reader = fs::File::open(part).unwrap();
    assert!(matches!(
        competing_reader.try_lock_shared(),
        Err(fs::TryLockError::WouldBlock)
    ));
    drop(competing_reader);
    assert!(writer.try_finalize().is_none());
    let result = db.clear_audio_cache().unwrap();
    assert_eq!(result.busy, 1);
    assert_eq!(result.deleted_files, 0);
    assert!(
        db.resolve_music_resources(&music.meta.id)
            .unwrap()
            .iter()
            .all(|candidate| candidate.observation.is_none())
    );
    drop(writer);
    assert_eq!(
        db.clear_audio_cache().unwrap(),
        lianyin_share::structs::invoke::ClearAudioCacheReturn::default()
    );
}

#[test]
fn resource_retention_published_handle_remains_locked_through_completion_handoff() {
    // T2: block only the existing notification dependency after real file/DB
    // publication. Cleanup must observe the actual published File still locked.
    struct CompletionLatch {
        entered: std::sync::mpsc::Sender<()>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }
    impl ResourcePublicationNotifier for CompletionLatch {
        fn resource_published(&self, _: lianyin_share::structs::resource::ResourceContentConfirmation) {
            self.entered.send(()).unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
        }
    }
    let (db, _directory) = tmp_app_db();
    let music = mk_remote_music("in-flight", "", "peer");
    db.batch_insert_music(vec![music.clone()]).unwrap();
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let bytes = minimal_wav_payload();
    let mut writer = CacheWriter::new_with_notifier(
        db.clone(),
        Some(music.meta.id),
        None,
        bytes.len() as u64,
        None,
        Arc::new(CompletionLatch {
            entered: entered_tx,
            release: Mutex::new(release_rx),
        }),
    )
    .unwrap();
    writer.write_chunk(0, &bytes);
    let publishing = std::thread::spawn(move || writer.try_finalize().unwrap());
    entered_rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
    let key = lianyin_share::structs::resource::FileContentKey::from_blake3_hex(blake3::hash(&bytes).to_hex().as_str())
        .unwrap();
    let candidates = db.local_resources_for_content_key(&key).unwrap();
    let lianyin_share::structs::resource::ResourceLocator::LocalFile { path } = &candidates[0].locator else {
        panic!("published local file");
    };
    // Publication now permits independent readers while still excluding cleanup.
    let reader = fs::File::open(path).unwrap();
    reader.try_lock_shared().unwrap();
    assert_eq!(fs::read(path).unwrap(), bytes);
    drop(reader);
    let active = db.clear_audio_cache().unwrap();
    release_tx.send(()).unwrap();
    let path = publishing.join().unwrap();
    assert_eq!(active.busy, 1);
    assert_eq!(active.deleted_bytes, 0);
    assert!(path.exists());
    let finished = db.clear_audio_cache().unwrap();
    assert_eq!((finished.deleted_files, finished.deleted_bytes), (1, 44));
    assert!(!path.exists());
}

#[test]
fn cache_range_tail_first_keeps_published_bytes_and_real_zeroes() {
    use std::io::Read;
    let (db, _dir) = tmp_app_db();
    let mut writer = CacheWriter::new(db, Some(MusicId::new()), None, 10, None).unwrap();
    let mut reader = writer.open_read_handle().unwrap();
    assert!(writer.write_chunk(6, b"tail"));
    assert!(writer.write_chunk(0, b"a\0b"));
    assert!(!writer.is_complete());
    assert!(writer.write_chunk(2, b"XXYZ!"));
    assert!(writer.is_complete());
    let mut actual = Vec::new();
    std::io::Seek::rewind(&mut reader).unwrap();
    reader.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, b"a\0bXYZtail");
}
