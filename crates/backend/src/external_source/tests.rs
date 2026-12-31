//! T2: real protocol adapters, isolated SQLite, selected byte ranges and decoder.
//! Pure adapter fixtures cannot catch a catalog locator that never reaches audio.
//! Protocol bodies, credentials and WAV tags are synthetic fixture data. Only
//! ephemeral loopback services are used; no real external account is contacted.
use super::*;
use crate::{
    db::AppDb,
    music_player::{
        audio_input::test_samples::decode_fixture_samples,
        http_range_reader::{HttpRangeReader, SourceWorkerTasks},
    },
};
use axum::{
    Router,
    body::Body,
    extract::{Request, State},
    http::{StatusCode, header},
    response::Response,
};
use lianyin_share::structs::{external_source::ExternalSourceKind, invoke::ParentFilter, library::Library};
use std::{
    io::{Read, Seek, SeekFrom},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
};

// Per-operation observation only: the real scraper runs before the exit latch.
pub(crate) struct ExtractionObserver {
    pub(crate) started: tokio::sync::Notify,
    pub(crate) extracted: tokio::sync::Notify,
    pub(crate) release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    pub(crate) exited: AtomicBool,
    pub(crate) reader_workers_joined: AtomicBool,
}

// T2: the real DAV traversal, catalog owner, scope publication and byte reader
// must advance branch B and another connection while branch A's real scraper
// waits for a Range body. ProtocolFixture owns the synthetic loopback services;
// runtime shutdown cancels and joins the scraper before fixture teardown.
#[tokio::test]
async fn webdav_slow_extraction_keeps_other_branch_visible_and_playable() {
    use crate::{
        device_access::DeviceAccessCoordinator,
        emit_sender::EmitSender,
        handler::{
            Handler, RemoteLibraryReadRuntime, cover_download::CoverDownloadManager, new_lyrics_auth_epoch_runtime,
            relay::RemoteStreamRelayStore, scrape::ScrapeScheduler,
        },
        lifecycle::network::NetworkRuntimeCell,
        music_player::HermeticPlaybackFixture,
        pending_requests::PendingRequestStore,
        queue_working_order::QueueWorkingOrderRuntime,
    };
    use lianyin_share::structs::{
        emit::Emt,
        external_source::ExternalLibraryScope,
        invoke::{AddExternalLibraryInvoke, GetLibraryInvoke, SaveExternalSourceInvoke},
        music_list::{SortField, SortOrder},
    };
    use std::{collections::HashMap, time::Duration};

    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let player = HermeticPlaybackFixture::spawn().await.unwrap();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let emit = Arc::new(EmitSender { emt_tx: tx });
    let handler = Handler::new(
        db.clone(),
        None,
        NetworkRuntimeCell::disabled(),
        db.get_auth_identity().unwrap().secret_key().public().to_string(),
        0,
        emit.clone(),
        player.controller(),
        QueueWorkingOrderRuntime::new(),
        Arc::new(DeviceAccessCoordinator::new()),
        RemoteStreamRelayStore::new(),
        PendingRequestStore::new(),
        ScrapeScheduler::disabled_for_tests(db, emit.clone()),
        Arc::new(CoverDownloadManager::new(emit)),
        RemoteLibraryReadRuntime::default(),
        new_lyrics_auth_epoch_runtime(),
    );
    let fixture = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
    let other = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
    let page = |parent: &str, children: &[(&str, bool)]| {
        let mut entries = vec![(parent, true)];
        entries.extend_from_slice(children);
        let entries = entries.into_iter().map(|(href, directory)| {
            let kind = if directory { "<d:collection/>" } else { "" };
            format!("<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype>{kind}</d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>")
        }).collect::<String>();
        format!(r#"<d:multistatus xmlns:d="DAV:">{entries}</d:multistatus>"#)
    };
    *fixture.dav_pages.lock().unwrap() = Some(HashMap::from([
        ("/".into(), page("/", &[("/A/", true), ("/B/", true)])),
        ("/A/".into(), page("/A/", &[("/A/later.wav", false)])),
        ("/B/".into(), page("/B/", &[("/B/ready.wav", false)])),
    ]));
    fixture.dav_nested.store(true, Ordering::SeqCst);
    fixture.blocked_range.enabled.store(true, Ordering::SeqCst);
    let source = handler
        .save_external_source(SaveExternalSourceInvoke {
            name: "Branches".into(),
            connection: fixture.connection.clone(),
        })
        .await
        .unwrap();
    let added = handler
        .add_external_library(AddExternalLibraryInvoke {
            name: "Branches".into(),
            source_id: source.id,
            scope: ExternalLibraryScope::WebDav { path: "/".into() },
            auto_update: false,
        })
        .await
        .unwrap();
    let progress = tokio::time::timeout(Duration::from_secs(5), async {
        fixture.blocked_range.blocked.notified().await;
        // Start only after the first connection really holds an extraction slot.
        let source = handler
            .save_external_source(SaveExternalSourceInvoke {
                name: "Independent connection".into(),
                connection: other.connection.clone(),
            })
            .await
            .unwrap();
        let independent = handler
            .add_external_library(AddExternalLibraryInvoke {
                name: "Independent connection".into(),
                source_id: source.id,
                scope: ExternalLibraryScope::WebDav { path: "/".into() },
                auto_update: false,
            })
            .await
            .unwrap();
        let mut independent_scope_seen = false;
        let mut independent_metadata_seen = false;
        let mut scope_seen = false;
        let mut metadata_seen = false;
        loop {
            let event = rx.recv().await.expect("catalog event sender remains alive");
            let independent_page = handler
                .get_library_musics(lianyin_share::structs::query::GetLibraryMusicsQuery {
                    personal: false,
                    library_id: independent.library_id.clone(),
                    cursor: None,
                    limit: 200,
                    sort_by: SortField::Title,
                    sort_order: SortOrder::Asc,
                    has_file: false,
                    include_total: true,
                }.into())
                .await
                .unwrap();
            if let Some(music) = independent_page.items.iter().find(|music| music.file_name == "native-one.wav") {
                independent_scope_seen |= matches!(&event, Emt::CatalogScopeChanged(scope) if scope.library_id.as_ref() == Some(&independent.library_id));
                independent_metadata_seen |= matches!(&event, Emt::MusicMetadataUpdated(message) if message.metas.iter().any(|meta| meta.id == music.id));
                if independent_metadata_seen {
                    assert_eq!(independent_page.total, 1);
                    assert_eq!(music.title, "Embedded WebDAV title");
                }
            }
            let children = handler
                .get_library(GetLibraryInvoke {
                    ids: None,
                    parent_filter: ParentFilter::ChildOf(added.library_id.clone()),
                })
                .await
                .unwrap();
            let Some(branch) = children.iter().find(|library| library.meta.name == "B") else {
                continue;
            };
            let page = handler
                .get_library_musics(lianyin_share::structs::query::GetLibraryMusicsQuery {
                    personal: false,
                    library_id: branch.meta.id.clone(),
                    cursor: None,
                    limit: 200,
                    sort_by: SortField::Title,
                    sort_order: SortOrder::Asc,
                    has_file: false,
                    include_total: true,
                }.into())
                .await
                .unwrap();
            let Some(music) = page.items.iter().find(|music| music.file_name == "ready.wav") else {
                continue;
            };
            scope_seen |= matches!(&event, Emt::CatalogScopeChanged(scope) if scope.library_id.as_ref() == Some(&branch.meta.id));
            metadata_seen |= matches!(&event, Emt::MusicMetadataUpdated(message) if message.metas.iter().any(|meta| meta.id == music.id));
            if scope_seen && metadata_seen && independent_scope_seen && independent_metadata_seen {
                assert_eq!(page.total, 1);
                assert_eq!(music.title, "Embedded WebDAV title");
                let target = crate::resource_reader::open_external_resource(&handler.db, &music.id, &Default::default())
                    .await
                    .unwrap()
                    .unwrap();
                let reader = HttpRangeReader::new_external(handler.db.clone(), target, Default::default(), None, false)
                    .await
                    .unwrap();
                let pcm = tokio::task::spawn_blocking(move || decode_fixture_samples(reader, Some(1)))
                    .await
                    .unwrap();
                assert_eq!(pcm.samples, [0.0]);
                break;
            }
        }
    })
    .await;
    handler.favorite_sync_runtime.shutdown_catalog_updates().await;
    player.shutdown().await.unwrap();
    progress.expect("branch B must commit, notify and play, and another connection must publish before branch A exits");
}

#[derive(Default)]
pub(crate) struct BlockedRange {
    pub(crate) enabled: AtomicBool,
    /// Hold a single response at this absolute byte offset, after normal probing.
    pub(crate) hold_at: AtomicUsize,
    pub(crate) truncate_after: AtomicUsize,
    pub(crate) blocked: tokio::sync::Notify,
    pub(crate) release: tokio::sync::Notify,
}
#[derive(Default)]
struct ObserveLatch {
    enabled: AtomicBool,
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}
pub(crate) struct ProtocolFixture {
    observe_latch: Arc<ObserveLatch>,
    range_headers_latch: Arc<ObserveLatch>,
    pub(crate) connection: ExternalSourceConnection,
    pub(crate) bytes: Vec<u8>,
    pub(crate) version: Arc<AtomicUsize>,
    pub(crate) omit_etag: Arc<AtomicBool>,
    pub(crate) limit_ranges: Arc<AtomicBool>,
    pub(crate) navidrome_title: Arc<std::sync::Mutex<String>>,
    pub(crate) partial: Arc<AtomicBool>,
    pub(crate) missing: Arc<AtomicBool>,
    pub(crate) relocated: Arc<AtomicBool>,
    pub(crate) old_location_status: Arc<AtomicUsize>,
    pub(crate) root_propfinds: Arc<AtomicUsize>,
    pub(crate) dav_nested: Arc<AtomicBool>,
    pub(crate) listed_tracks: Arc<AtomicUsize>,
    pub(crate) invalid_listing: Arc<AtomicBool>,
    pub(crate) requests: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    pub(crate) ranges: Arc<std::sync::Mutex<Vec<(String, usize, usize)>>>,
    pub(crate) range_failure: Arc<AtomicBool>,
    failed_ranges: Arc<AtomicUsize>,
    dav_special_names: Arc<AtomicBool>,
    pub(crate) blocked_range: Arc<BlockedRange>,
    pub(crate) dav_pages: Arc<std::sync::Mutex<Option<std::collections::HashMap<String, String>>>>,
    pub(crate) blocked_propfind: Arc<BlockedRange>,
    task: tokio::task::JoinHandle<()>,
}
#[derive(Clone)]
struct Service {
    observe_latch: Arc<ObserveLatch>,
    range_headers_latch: Arc<ObserveLatch>,
    bytes: Arc<Vec<u8>>,
    artwork: Arc<Vec<u8>>,
    version: Arc<AtomicUsize>,
    omit_etag: Arc<AtomicBool>,
    limit_ranges: Arc<AtomicBool>,
    navidrome_title: Arc<std::sync::Mutex<String>>,
    partial: Arc<AtomicBool>,
    missing: Arc<AtomicBool>,
    relocated: Arc<AtomicBool>,
    old_location_status: Arc<AtomicUsize>,
    root_propfinds: Arc<AtomicUsize>,
    dav_nested: Arc<AtomicBool>,
    listed_tracks: Arc<AtomicUsize>,
    invalid_listing: Arc<AtomicBool>,
    requests: Arc<std::sync::Mutex<Vec<(String, String, String)>>>,
    ranges: Arc<std::sync::Mutex<Vec<(String, usize, usize)>>>,
    range_failure: Arc<AtomicBool>,
    failed_ranges: Arc<AtomicUsize>,
    dav_special_names: Arc<AtomicBool>,
    pub(crate) blocked_range: Arc<BlockedRange>,
    pub(crate) dav_pages: Arc<std::sync::Mutex<Option<std::collections::HashMap<String, String>>>>,
    pub(crate) blocked_propfind: Arc<BlockedRange>,
}
impl Drop for ProtocolFixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl ProtocolFixture {
    pub(crate) async fn new(kind: ExternalSourceKind) -> Self {
        Self::with_frames(kind, 800).await
    }
    pub(crate) async fn with_frames(kind: ExternalSourceKind, frames: u32) -> Self {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + frames * 2).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&8000u32.to_le_bytes());
        bytes.extend_from_slice(&16000u32.to_le_bytes());
        bytes.extend_from_slice(&2u16.to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        let title = b"Embedded WebDAV title\0";
        let artist = b"Protocol artist\0";
        bytes.extend_from_slice(b"LIST");
        let padded_title_len = (title.len() + 1) & !1;
        let padded_artist_len = (artist.len() + 1) & !1;
        bytes.extend_from_slice(&(20 + padded_title_len as u32 + padded_artist_len as u32).to_le_bytes());
        bytes.extend_from_slice(b"INFOINAM");
        bytes.extend_from_slice(&(title.len() as u32).to_le_bytes());
        bytes.extend_from_slice(title);
        if title.len() % 2 != 0 {
            bytes.push(0);
        }
        bytes.extend_from_slice(b"IART");
        bytes.extend_from_slice(&(artist.len() as u32).to_le_bytes());
        bytes.extend_from_slice(artist);
        if artist.len() % 2 != 0 {
            bytes.push(0);
        }
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&(frames * 2).to_le_bytes());
        for frame in 0..frames {
            // The short clip tests an audible resume after initial silence;
            // long clips expose real nonzero PCM from the first receiver chunk.
            let sample = if frames == 800 && frame < frames / 2 {
                0i16
            } else {
                8192i16
            };
            bytes.extend_from_slice(&sample.to_le_bytes());
        }
        let riff_size = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
        Self::with_bytes(kind, bytes).await
    }
    pub(crate) async fn with_bytes(kind: ExternalSourceKind, bytes: Vec<u8>) -> Self {
        Self::with_artwork(
            kind,
            bytes,
            vec![
                137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 2, 0, 0, 0,
                123, 64, 232, 221, 0, 0, 0, 15, 73, 68, 65, 84, 120, 156, 99, 48, 44, 90, 242, 81, 209, 24, 0, 9, 63,
                2, 141, 141, 18, 10, 94, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
            ],
        )
        .await
    }
    pub(crate) async fn with_artwork(kind: ExternalSourceKind, bytes: Vec<u8>, artwork: Vec<u8>) -> Self {
        let version = Arc::new(AtomicUsize::new(1));
        let omit_etag = Arc::new(AtomicBool::new(false));
        let limit_ranges = Arc::new(AtomicBool::new(false));
        let navidrome_title = Arc::new(std::sync::Mutex::new("Protocol song".to_owned()));
        let partial = Arc::new(AtomicBool::new(false));
        let missing = Arc::new(AtomicBool::new(false));
        let relocated = Arc::new(AtomicBool::new(false));
        let old_location_status = Arc::new(AtomicUsize::new(404));
        let root_propfinds = Arc::new(AtomicUsize::new(0));
        let dav_nested = Arc::new(AtomicBool::new(false));
        let listed_tracks = Arc::new(AtomicUsize::new(1));
        let invalid_listing = Arc::new(AtomicBool::new(false));
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ranges = Arc::new(std::sync::Mutex::new(Vec::new()));
        let range_failure = Arc::new(AtomicBool::new(false));
        let failed_ranges = Arc::new(AtomicUsize::new(0));
        let dav_special_names = Arc::new(AtomicBool::new(false));
        let blocked_range = Arc::new(BlockedRange::default());
        let blocked_propfind = Arc::new(BlockedRange::default());
        let dav_pages = Arc::new(std::sync::Mutex::new(None));
        let observe_latch = Arc::new(ObserveLatch::default());
        let range_headers_latch = Arc::new(ObserveLatch::default());
        let router = Router::new().fallback(service).with_state(Service {
            observe_latch: observe_latch.clone(),
            range_headers_latch: range_headers_latch.clone(),
            bytes: Arc::new(bytes.clone()),
            artwork: Arc::new(artwork),
            version: version.clone(),
            omit_etag: omit_etag.clone(),
            limit_ranges: limit_ranges.clone(),
            navidrome_title: navidrome_title.clone(),
            partial: partial.clone(),
            missing: missing.clone(),
            relocated: relocated.clone(),
            old_location_status: old_location_status.clone(),
            root_propfinds: root_propfinds.clone(),
            dav_nested: dav_nested.clone(),
            listed_tracks: listed_tracks.clone(),
            invalid_listing: invalid_listing.clone(),
            requests: requests.clone(),
            ranges: ranges.clone(),
            range_failure: range_failure.clone(),
            failed_ranges: failed_ranges.clone(),
            dav_special_names: dav_special_names.clone(),
            blocked_range: blocked_range.clone(),
            blocked_propfind: blocked_propfind.clone(),
            dav_pages: dav_pages.clone(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            observe_latch,
            range_headers_latch,
            connection: ExternalSourceConnection {
                kind,
                server_url: format!("http://{address}/"),
                username: "listener".into(),
                password: "synthetic-password".into(),
                music_folder_id: None,
            },
            bytes,
            version,
            omit_etag,
            limit_ranges,
            navidrome_title,
            partial,
            missing,
            relocated,
            old_location_status,
            root_propfinds,
            dav_nested,
            listed_tracks,
            invalid_listing,
            requests,
            ranges,
            range_failure,
            failed_ranges,
            dav_special_names,
            blocked_range,
            blocked_propfind,
            dav_pages,
            task,
        }
    }
    /// Probe the tail before the Zone opens the same version through GStreamer.
    /// A metadata reader may legitimately skip padding. The playback reader
    /// owns sequential acquisition and must preserve every received zero.
    pub(crate) async fn tagged_mp3_after_tail_probe(db: &AppDb) -> (Self, lianyin_share::structs::music::MusicId) {
        let mut bytes = b"ID3\x04\0\0\0\x40\0\0TIT2\0\0\0\x03\0\0\x03AB".to_vec();
        bytes.resize(10 + 1024 * 1024, 0);
        bytes.extend_from_slice(include_bytes!(
            "../../tests/fixtures/network_audio/unified-supply-vbr.mp3"
        ));
        let fixture = Self::with_bytes(ExternalSourceKind::WebDav, bytes).await;
        let resource = fixture.admit(db, "tagged-mp3").await;
        let target = http::ExternalReadTarget::open(
            db,
            resource.music_id.clone(),
            resource.instance_id,
            Default::default(),
            None,
        )
        .await
        .unwrap();
        let tasks = SourceWorkerTasks::default();
        let mut probe = HttpRangeReader::new_external(db.clone(), target, Default::default(), Some(&tasks), true)
            .await
            .unwrap();
        let tail = tokio::task::spawn_blocking(move || {
            probe.seek(SeekFrom::End(-16)).unwrap();
            let mut tail = [0u8; 16];
            probe.read_exact(&mut tail).unwrap();
            tail
        })
        .await
        .unwrap();
        tasks.join(true).await;
        assert_eq!(tail, fixture.bytes[fixture.bytes.len() - 16..]);
        (fixture, resource.music_id)
    }
    pub(crate) fn block_version_probe(&self) {
        self.observe_latch.enabled.store(true, Ordering::SeqCst);
    }

    pub(crate) async fn admit(&self, db: &AppDb, root: &str) -> crate::db::ExternalResource {
        let mut library = Library::empty(root.to_owned());
        library.meta.name = root.to_owned();
        db.create_external_library(
            &library,
            ExternalSourceConfig {
                connection: self.connection.clone(),
                auto_update: false,
            },
        )
        .unwrap();
        let entries = match self.connection.kind {
            ExternalSourceKind::Navidrome => {
                assert_eq!(navidrome::check(&self.connection).await.unwrap()[0].id, "one");
                navidrome::page(&self.connection, root, 0).await.unwrap()
            }
            ExternalSourceKind::WebDav => webdav::directory(&self.connection, "/").await.unwrap().files,
        };
        assert_eq!(entries.len(), 1);
        db.admit_external_entries(root, db.external_root_revision(root).unwrap().unwrap(), &entries)
            .unwrap()
            .resources
            .remove(0)
    }
}
async fn service(State(state): State<Service>, request: Request) -> Response {
    let path = request.uri().path().to_owned();
    if request.method().as_str() != "PROPFIND" {
        state.requests.lock().unwrap().push((
            request.method().to_string(),
            path.clone(),
            request.uri().query().unwrap_or_default().to_owned(),
        ));
    }
    let version = state.version.load(Ordering::SeqCst);
    let etag = format!("\"v{version}\"");
    if path.starts_with("/rest/") {
        let query: std::collections::HashMap<_, _> =
            url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
                .into_owned()
                .collect();
        let valid = query
            .get("s")
            .zip(query.get("t"))
            .is_some_and(|(salt, token)| *token == format!("{:x}", md5::compute(format!("synthetic-password{salt}"))));
        if !valid {
            return Response::builder().status(401).body(Body::empty()).unwrap();
        }
        if state.relocated.load(Ordering::SeqCst)
            && path.contains("stream")
            && query.get("id").map(String::as_str) == Some("native-one")
        {
            if state.old_location_status.load(Ordering::SeqCst) == 404 {
                return Response::builder()
                    .status(200)
                    .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
                    .body(Body::from(
                        r#"{"subsonic-response":{"status":"failed","error":{"code":70,"message":"data not found"}}}"#,
                    ))
                    .unwrap();
            }
            return Response::builder()
                .status(state.old_location_status.load(Ordering::SeqCst) as u16)
                .body(Body::empty())
                .unwrap();
        }
        if state.partial.load(Ordering::SeqCst)
            && path.contains("search3")
            && query.get("songOffset").map(String::as_str) != Some("0")
        {
            return Response::builder().status(503).body(Body::empty()).unwrap();
        }
        if path.contains("getCoverArt") {
            if state.partial.load(Ordering::SeqCst) {
                return Response::builder().status(503).body(Body::empty()).unwrap();
            }
            return Response::new(Body::from(state.artwork.as_ref().clone()));
        }
        let result = if path.contains("getSong") {
            serde_json::json!({"status":"ok","song":{"id":query.get("id").map(String::as_str).unwrap_or("native-one"),"coverArt":"art-one"}})
        } else if path.contains("getOpenSubsonicExtensions") {
            if state.partial.load(Ordering::SeqCst) {
                return Response::builder().status(503).body(Body::empty()).unwrap();
            }
            serde_json::json!({"status":"ok","openSubsonicExtensions":[{"name":"songLyrics","versions":[1,2]}]})
        } else if path.contains("getLyricsBySongId") {
            if state.partial.load(Ordering::SeqCst) && query.get("enhanced").map(String::as_str) == Some("true") {
                return Response::builder().status(503).body(Body::empty()).unwrap();
            }
            if query.get("enhanced").map(String::as_str) == Some("true") {
                serde_json::json!({"status":"ok","lyricsList":{"structuredLyrics":[
                    {"synced":true,"lang":"zho","offset":100,
                     "line":[{"start":1100,"value":"晚 风 风"},{"start":4100,"end":6100,"value":"晚 风 风"}],
                     "cueLine":[{"index":1,"value":"晚 风 风","cue":[
                         {"start":4100,"end":4600,"value":"晚","byteStart":0,"byteEnd":2},
                         {"start":5100,"end":5500,"value":"风","byteStart":8,"byteEnd":10}
                     ]}]},
                    {"kind":"translation","lang":"eng","synced":true,"line":[{"start":4000,"value":"Evening breeze"}]},
                    {"kind":"pronunciation","lang":"zh-Latn","synced":true,"line":[{"start":1000,"value":"wǎn"}]}
                ]}})
            } else {
                serde_json::json!({"status":"ok","lyricsList":{"structuredLyrics":[{"synced":true,"line":[{"start":0,"value":"On demand"}]}]}})
            }
        } else if path.contains("ping") {
            serde_json::json!({"status":"ok"})
        } else if path.contains("getMusicFolders") {
            serde_json::json!({"status":"ok","musicFolders":{"musicFolder":[{"id":"one","name":"Test folder"}]}})
        } else if path.contains("search3") {
            if state.invalid_listing.load(Ordering::SeqCst) {
                serde_json::json!({"status":"ok"})
            } else {
                let mut songs = Vec::new();
                if query.get("songOffset").map(String::as_str) == Some("0") {
                    for native in ["native-one", "native-two"]
                        .into_iter()
                        .take(state.listed_tracks.load(Ordering::SeqCst))
                    {
                        let mut song = serde_json::json!({"id":"native-one","title":"Protocol song","artist":"Alpha","displayArtist":"Alpha feat. Beta","artists":[{"id":"artist-a","name":"Alpha"},{"id":"artist-b","name":"Beta"}],"displayAlbumArtist":"Gamma","albumArtists":[{"id":"artist-g","name":"Gamma"}],"albumId":"release-one","musicBrainzId":"recording-only","album":"Album","size":state.bytes.len(),"suffix":"wav"});
                        song["title"] = serde_json::json!(*state.navidrome_title.lock().unwrap());
                        song["id"] =
                            serde_json::json!(if native == "native-one" && state.relocated.load(Ordering::SeqCst) {
                                "renamed"
                            } else {
                                native
                            });
                        if native == "native-one" && state.relocated.load(Ordering::SeqCst) {
                            // The recording ID carries this match when a new
                            // track number changes the source tag lookup key.
                            song["track"] = serde_json::json!(7);
                        }
                        songs.push(song);
                    }
                }
                serde_json::json!({"status":"ok","searchResult3":{"song":songs}})
            }
        } else {
            serde_json::Value::Null
        };
        if !result.is_null() {
            return Response::new(Body::from(serde_json::json!({"subsonic-response":result}).to_string()));
        }
        if query.get("format").map(String::as_str) != Some("raw") {
            return Response::builder().status(400).body(Body::empty()).unwrap();
        }
    } else if request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        != Some("Basic bGlzdGVuZXI6c3ludGhldGljLXBhc3N3b3Jk")
    {
        return Response::builder().status(401).body(Body::empty()).unwrap();
    }
    if request.method().as_str() == "PROPFIND" {
        let depth = request.headers()["Depth"].to_str().unwrap().to_owned();
        let body = axum::body::to_bytes(request.into_body(), 4096).await.unwrap();
        let body = std::str::from_utf8(&body).unwrap();
        state
            .requests
            .lock()
            .unwrap()
            .push(("PROPFIND".into(), path.clone(), body.to_owned()));
        assert!(body.contains("resourcetype"));
        assert!(!body.contains("getcontentlength") && !body.contains("getetag"));
        let collection = |href: &str| {
            format!(
                "<d:response><d:href>{href}</d:href><d:propstat><d:prop><d:resourcetype><d:collection/></d:resourcetype></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>"
            )
        };
        if depth == "0" {
            return Response::builder()
                .status(207)
                .body(Body::from(format!(
                    r#"<d:multistatus xmlns:d="DAV:">{}</d:multistatus>"#,
                    collection(&path)
                )))
                .unwrap();
        }
        assert_eq!(depth, "1");
        if state.blocked_propfind.enabled.load(Ordering::SeqCst) {
            state.blocked_propfind.blocked.notify_one();
            std::future::pending::<()>().await;
        }
        if let Some(pages) = state.dav_pages.lock().unwrap().as_ref() {
            return match pages.get(&path) {
                Some(xml) => Response::builder().status(207).body(Body::from(xml.clone())).unwrap(),
                None => Response::builder().status(404).body(Body::empty()).unwrap(),
            };
        }
        if state.dav_nested.load(Ordering::SeqCst) {
            let entries = if path == "/" {
                format!("{}{}", collection("/music/"), collection("/other/"))
            } else {
                ["native-one.wav","later.wav"].map(|name|format!("<d:response><d:href>/music/{name}</d:href><d:propstat><d:prop><d:resourcetype/></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>")).join("")
            };
            return Response::builder()
                .status(207)
                .body(Body::from(format!(
                    r#"<d:multistatus xmlns:d="DAV:">{}{entries}</d:multistatus>"#,
                    collection(&path)
                )))
                .unwrap();
        }
        if state.dav_special_names.load(Ordering::SeqCst) {
            let entries = ["Rock&amp;Roll.wav", "Plus+Name.wav", "Encoded%20Name.wav"].map(|name| format!("<d:response><d:href>/{name}</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>{}</d:getcontentlength></d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", state.bytes.len())).join("");
            return Response::builder()
                .status(207)
                .body(Body::from(format!(
                    r#"<d:multistatus xmlns:d="DAV:">{entries}</d:multistatus>"#
                )))
                .unwrap();
        }
        if path == "/" {
            state.root_propfinds.fetch_add(1, Ordering::SeqCst);
        }
        if state.invalid_listing.load(Ordering::SeqCst) {
            return Response::builder()
                .status(207)
                .body(Body::from(r#"<x:multistatus xmlns:x="DAV:"/>"#))
                .unwrap();
        }
        if path == "/unavailable/" {
            return Response::builder()
                .status(207)
                .body(Body::from(format!(
                    r#"<d:multistatus xmlns:d="DAV:">{}</d:multistatus>"#,
                    collection(&path)
                )))
                .unwrap();
        }
        let files = if path.ends_with(".wav") {
            vec![path.trim_start_matches('/').to_owned()]
        } else {
            ["native-one.wav", "native-two.wav"]
                .into_iter()
                .take(state.listed_tracks.load(Ordering::SeqCst))
                .map(str::to_owned)
                .collect()
        };
        let entry_tag = if state.omit_etag.load(Ordering::SeqCst) {
            String::new()
        } else {
            format!("<d:getetag>&quot;v{version}&quot;</d:getetag>")
        };
        let entries = files.into_iter().map(|name| {
            let name = if name == "native-one.wav" && state.relocated.load(Ordering::SeqCst) { "renamed.wav" } else { &name };
            format!("<d:response><d:href>/{name}</d:href><d:propstat><d:prop><d:resourcetype/><d:getcontentlength>{}</d:getcontentlength>{entry_tag}</d:prop><d:status>HTTP/1.1 200 OK</d:status></d:propstat></d:response>", state.bytes.len())
        }).collect::<String>();
        let own = if path.ends_with(".wav") {
            String::new()
        } else {
            collection(&path)
        };
        let xml = format!(r#"<d:multistatus xmlns:d="DAV:">{own}{entries}</d:multistatus>"#);
        let xml = if state.partial.load(Ordering::SeqCst) {
            xml.replace("</d:multistatus>","<d:response><d:href>/unavailable/</d:href><d:status>HTTP/1.1 503 Unavailable</d:status></d:response></d:multistatus>")
        } else {
            xml
        };
        return Response::builder().status(207).body(Body::from(xml)).unwrap();
    }
    if state.relocated.load(Ordering::SeqCst) && path == "/native-one.wav" {
        return Response::builder()
            .status(state.old_location_status.load(Ordering::SeqCst) as u16)
            .body(Body::empty())
            .unwrap();
    }
    if state.range_failure.load(Ordering::SeqCst)
        && request
            .headers()
            .get(header::RANGE)
            .is_some_and(|range| range != "bytes=0-0")
    {
        state.failed_ranges.fetch_add(1, Ordering::SeqCst);
        return Response::builder().status(503).body(Body::empty()).unwrap();
    }
    if state.missing.load(Ordering::SeqCst) {
        return Response::builder().status(404).body(Body::empty()).unwrap();
    }
    if state.partial.load(Ordering::SeqCst) && !path.starts_with("/rest/") {
        return Response::builder().status(503).body(Body::empty()).unwrap();
    }
    if request
        .headers()
        .get(header::IF_MATCH)
        .is_some_and(|value| value != etag.as_str())
    {
        return Response::builder().status(412).body(Body::empty()).unwrap();
    }
    let Some((start, end)) = request
        .headers()
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|v| v.strip_prefix("bytes="))
        .and_then(|v| v.split_once('-'))
        .and_then(|(a, b)| Some((a.parse::<usize>().ok()?, b.parse::<usize>().ok()?)))
    else {
        return Response::builder()
            .status(200)
            .body(Body::from(state.bytes.as_ref().clone()))
            .unwrap();
    };
    if end >= state.bytes.len()
        || start > end
        || (state.limit_ranges.load(Ordering::SeqCst) && end - start >= 1_048_576)
    {
        return Response::builder().status(416).body(Body::empty()).unwrap();
    }
    state.ranges.lock().unwrap().push((path.clone(), start, end));
    if start > 0 && state.range_headers_latch.enabled.swap(false, Ordering::SeqCst) {
        state.range_headers_latch.started.notify_one();
        state.range_headers_latch.release.notified().await;
    }
    if start == 0 && end == 0 && state.observe_latch.enabled.swap(false, Ordering::SeqCst) {
        state.observe_latch.started.notify_one();
        state.observe_latch.release.notified().await;
    }
    let prefix = state.blocked_range.truncate_after.load(Ordering::SeqCst);
    let truncate = prefix > 0 && end + 1 < state.bytes.len() && end - start >= prefix;
    let hold_at = state.blocked_range.hold_at.load(Ordering::SeqCst);
    let hold = hold_at > 0 && (start..=end).contains(&hold_at);
    let body = if truncate
        || hold
        || (state.blocked_range.enabled.load(Ordering::SeqCst)
            && end > start
            && (!state.dav_nested.load(Ordering::SeqCst) || path.ends_with("later.wav")))
    {
        // Hold the same response open until the test either cancels or resumes it.
        let data = state.bytes.clone();
        let blocked = state.blocked_range.clone();
        let next = if truncate {
            start + prefix
        } else if hold {
            hold_at
        } else {
            (start + 12).min(end + 1)
        };
        Body::from_stream(async_stream::stream! {
            yield Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(&data[start..next]));
            blocked.blocked.notify_one();
            blocked.release.notified().await;
            if !truncate && next <= end {
                yield Ok(bytes::Bytes::copy_from_slice(&data[next..=end]));
            }
        })
    } else {
        let mut bytes = state.bytes[start..=end].to_vec();
        if version == 2 && end + 1 == state.bytes.len() {
            // Same endpoint, instance and length. The replacement has different PCM.
            *bytes.last_mut().unwrap() ^= 0x40;
        }
        Body::from(bytes)
    };
    let mut response = Response::builder().status(StatusCode::PARTIAL_CONTENT);
    // A clean chunked EOF, so only the promised Content-Range exposes the lost bytes.
    if !truncate {
        response = response.header(header::CONTENT_LENGTH, end - start + 1);
    }
    if !state.omit_etag.load(Ordering::SeqCst) {
        response = response.header(header::ETAG, etag);
    }
    response
        .header(
            header::CONTENT_RANGE,
            format!("bytes {start}-{end}/{}", state.bytes.len()),
        )
        .body(body)
        .unwrap()
}

#[tokio::test]
async fn external_source_protocol_catalog_range_seek_and_version_pin() {
    for kind in [ExternalSourceKind::Navidrome, ExternalSourceKind::WebDav] {
        let fixture = ProtocolFixture::new(kind).await;
        let directory = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        let resource = fixture.admit(&db, "source").await;
        let healthy = ProtocolFixture::new(kind).await;
        let second = healthy.admit(&db, "second").await;
        if kind == ExternalSourceKind::Navidrome {
            let meta = db.get_music_file_detail(&resource.music_id).unwrap().unwrap().meta;
            assert_eq!(meta.artist_credit.display, "Alpha feat. Beta");
            assert_eq!(
                meta.artist_credit
                    .members
                    .iter()
                    .map(|member| member.name.as_str())
                    .collect::<Vec<_>>(),
                ["Alpha", "Beta"]
            );
            assert_eq!(meta.artist_credit.members[1].identifiers[0].value, "artist-b");
            assert_eq!(
                meta.artist_credit.members[1].identifiers[0].authority,
                "external:source"
            );
            assert_eq!(meta.release.credit.display, "Gamma");
            assert_eq!(meta.release.credit.members[0].name, "Gamma");
            assert!(meta.release.identifiers.iter().any(|id| id.value == "recording-only"
                && id.kind == lianyin_share::structs::music::CatalogIdentifierKind::Recording));
            assert!(
                !meta
                    .artist_credit
                    .members
                    .iter()
                    .flat_map(|member| &member.identifiers)
                    .any(|id| id.value == "recording-only")
            );
        }
        assert_ne!(resource.music_id, second.music_id, "native IDs are scoped to roots");
        assert_eq!(
            db.get_list_library(Some(vec!["source".into()]), &ParentFilter::Any)
                .unwrap()[0]
                .stats
                .music_count,
            1
        );
        let target = http::ExternalReadTarget::open(
            &db,
            resource.music_id.clone(),
            resource.instance_id,
            Default::default(),
            None,
        )
        .await
        .unwrap();
        let mut before = vec![db.get_music_file_detail(&resource.music_id).unwrap().unwrap().meta];
        db.attach_resource_facts(&mut before).unwrap();
        assert!(!before[0].resource_facts.is_empty());
        let repeated = http::ExternalReadTarget::open(
            &db,
            resource.music_id.clone(),
            resource.instance_id,
            target.resource.clone(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(repeated.resource, target.resource);
        let mut after = before.clone();
        db.attach_resource_facts(&mut after).unwrap();
        assert_eq!(
            after[0].resource_facts, before[0].resource_facts,
            "opening an unchanged external representation must not advance its scope facts"
        );
        let tasks = SourceWorkerTasks::default();
        let reader = HttpRangeReader::new_external(db.clone(), target.clone(), Default::default(), Some(&tasks), false)
            .await
            .unwrap();
        let expected = fixture.bytes[844..860].to_vec();
        let read = tokio::task::spawn_blocking(move || {
            let mut reader = reader;
            reader.seek(SeekFrom::Start(844)).unwrap();
            let mut actual = vec![0; 16];
            reader.read_exact(&mut actual).unwrap();
            actual
        })
        .await
        .unwrap();
        assert_eq!(read, expected);
        tasks.join(false).await;
        let reader = HttpRangeReader::new_external(db.clone(), target.clone(), Default::default(), None, false)
            .await
            .unwrap();
        let pcm = tokio::task::spawn_blocking(move || decode_fixture_samples(reader, Some(401)))
            .await
            .unwrap();
        assert_eq!(pcm.sample_rate, 8_000);
        assert_eq!(pcm.samples.get(400), Some(&0.25));
        // Only complete original bytes establish equality. Converging the two
        // roots must not leave a second adopted member after later replacement.
        let key = lianyin_share::structs::resource::FileContentKey::from_blake3_hex(
            &blake3::hash(&fixture.bytes).to_hex().to_string(),
        )
        .unwrap();
        let second_target = http::ExternalReadTarget::open(
            &db,
            second.music_id.clone(),
            second.instance_id,
            Default::default(),
            None,
        )
        .await
        .unwrap();
        db.confirm_external_content(&second_target, &key).unwrap();
        db.confirm_external_content(&target, &key).unwrap();
        // Real public response preparation: an absent solidified file and a
        // first external range failure may fall through to equal healthy bytes.
        let local_dir = directory.path().join("solidified");
        std::fs::create_dir(&local_dir).unwrap();
        let local_library = Library::new("solidified".into(), &local_dir).unwrap();
        db.update_library("solidified".into(), |_| Ok(local_library.clone()))
            .unwrap();
        let local_path = local_dir.join("copy.wav");
        std::fs::write(&local_path, &fixture.bytes).unwrap();
        db.register_acquired_music_resource(&crate::db::AcquiredMusicResourceInput {
            music_id: resource.music_id.clone(),
            library_id: Some("solidified".into()),
            retention: lianyin_share::structs::resource::ResourceRetention::Solidified,
            local_path: lianyin_share::normalize_path(&local_path),
            file_version: lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&local_path).unwrap())
                .unwrap(),
            content_key: key.clone(),
        })
        .unwrap();
        std::fs::remove_file(&local_path).unwrap();
        #[cfg(not(feature = "local-preview"))]
        check_shared_range_fallback(&db, &fixture, &healthy, &resource, &second, &key).await;

        let stats = db
            .get_list_library(Some(vec!["source".into()]), &ParentFilter::Any)
            .unwrap();
        assert_eq!(stats[0].stats.music_count, 1);
        assert_eq!(stats[0].stats.total_size, fixture.bytes.len() as u64);
        fixture.version.store(2, Ordering::SeqCst);
        assert!(
            target.range(&db, 844, 859).await.is_err(),
            "same-size changed representation must fail"
        );
        assert!(
            http::ExternalReadTarget::open(
                &db,
                resource.music_id.clone(),
                resource.instance_id,
                target.resource.clone(),
                Some(resource.revision),
            )
            .await
            .is_err()
        );
        let mut entries = match kind {
            ExternalSourceKind::Navidrome => navidrome::page(&fixture.connection, "source", 0).await.unwrap(),
            ExternalSourceKind::WebDav => webdav::directory(&fixture.connection, "/").await.unwrap().files,
        };
        entries[0].version = http::ExternalReadTarget::observe(&fixture.connection, &entries[0].native_id)
            .await
            .unwrap();
        let replacement = db
            .admit_external_entries("source", 1, &entries)
            .unwrap()
            .resources
            .remove(0);
        assert_eq!(replacement.instance_id, resource.instance_id);
        assert!(replacement.revision > resource.revision);
        assert_ne!(replacement.music_id, resource.music_id);
        assert!(
            db.get_music_file_detail(&resource.music_id).unwrap().is_some(),
            "saved catalog references survive replacement"
        );
        assert_eq!(
            db.external_resource(resource.instance_id).unwrap().unwrap().music_id,
            replacement.music_id
        );
        assert_eq!(
            db.get_list_library(Some(vec!["source".into()]), &ParentFilter::Any)
                .unwrap()[0]
                .stats
                .music_count,
            1
        );
        let target = http::ExternalReadTarget::open(
            &db,
            replacement.music_id,
            replacement.instance_id,
            Default::default(),
            None,
        )
        .await
        .unwrap();
        assert_eq!(
            target
                .range(&db, 844, 859)
                .await
                .unwrap()
                .bytes()
                .await
                .unwrap()
                .as_ref(),
            &fixture.bytes[844..860]
        );
        fixture.missing.store(true, Ordering::SeqCst);
        assert!(target.range(&db, 844, 859).await.is_err());
        assert!(
            db.external_resource(target.instance_id).unwrap().is_none(),
            "explicit GET 404 retires only the selected instance"
        );
        assert!(
            db.external_resource(second.instance_id).unwrap().is_some(),
            "other source instance remains indexed"
        );
        assert!(
            db.get_music_file_detail(&target.music_id).unwrap().is_some(),
            "missing bytes do not delete catalog references"
        );
        fixture.missing.store(false, Ordering::SeqCst);
        let rediscovered = db
            .admit_external_entries("source", 1, &entries)
            .unwrap()
            .resources
            .remove(0);
        assert_eq!(rediscovered.instance_id, target.instance_id);
        assert!(
            http::ExternalReadTarget::open(
                &db,
                rediscovered.music_id,
                rediscovered.instance_id,
                Default::default(),
                None
            )
            .await
            .is_ok()
        );
        if kind == ExternalSourceKind::WebDav {
            fixture.dav_special_names.store(true, Ordering::SeqCst);
            let names = webdav::directory(&fixture.connection, "/").await.unwrap().files;
            assert_eq!(
                names
                    .iter()
                    .map(|entry| entry.music.meta.file_name.as_str())
                    .collect::<Vec<_>>(),
                ["Rock&Roll.wav", "Plus+Name.wav", "Encoded Name.wav"]
            );
            assert_eq!(
                names.iter().map(|entry| entry.native_id.as_str()).collect::<Vec<_>>(),
                ["/Rock&Roll.wav", "/Plus+Name.wav", "/Encoded%20Name.wav"]
            );
            let admitted = db.admit_external_entries("source", 1, &names).unwrap().resources;
            for (resource, name) in admitted.iter().zip(names) {
                let music = db.get_music_file_detail(&resource.music_id).unwrap().unwrap();
                assert_eq!(music.meta.title, name.music.meta.file_name);
                assert_eq!(music.detail.format, "wav");
            }
        }
    }
}

#[tokio::test]
async fn complete_copy_lifecycle_external_decoder_retains_original_queue_after_source_loss() {
    // T2: real loopback Range response, sequential reader completion, container
    // probing and persisted resource retention must agree. Reuses E08's fixture.
    for (kind, enabled, missing_before_publication) in [
        (ExternalSourceKind::WebDav, false, false),
        (ExternalSourceKind::WebDav, true, true),
        (ExternalSourceKind::Navidrome, false, true),
        (ExternalSourceKind::Navidrome, true, false),
    ] {
        let fixture = ProtocolFixture::new(kind).await;
        let directory = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        let mut publication = crate::resource_publication::PublicationWork::new(&db);
        let destination = directory.path().join("retained");
        std::fs::create_dir(&destination).unwrap();
        let mut library = Library::new("retained".into(), &destination).unwrap();
        library.private.is_default = true;
        db.create_library(&library).unwrap();
        db.set_audio_retention(lianyin_share::structs::settings::AudioRetention::from_solidify(enabled))
            .unwrap();
        let resource = fixture.admit(&db, "source").await;
        db.create_music_list_tx(
            &lianyin_share::structs::music_list::MusicList {
                id: "cached-history".into(),
                kind: lianyin_share::structs::music_list::ListKind::Queue,
                ..Default::default()
            },
            &[resource.music_id.clone(), resource.music_id.clone()],
        )
        .unwrap();
        let history_entries = db.get_list_entry_ids("cached-history").unwrap();
        let target = http::ExternalReadTarget::open(
            &db,
            resource.music_id.clone(),
            resource.instance_id,
            Default::default(),
            None,
        )
        .await
        .unwrap();
        let tasks = SourceWorkerTasks::default();
        let (reader, _played) = HttpRangeReader::played_external(db.clone(), target, &tasks).await;
        let actual = tokio::task::spawn_blocking(move || decode_fixture_samples(reader, None).samples)
            .await
            .unwrap();
        tasks.join(false).await;
        assert_eq!(actual.len(), 800);
        assert_eq!(&actual[..400], &[0.0; 400]);
        assert_eq!(&actual[400..], &[0.25; 400]);
        if missing_before_publication {
            fixture.missing.store(true, Ordering::SeqCst);
            assert!(
                http::ExternalReadTarget::open(
                    &db,
                    resource.music_id.clone(),
                    resource.instance_id,
                    Default::default(),
                    None
                )
                .await
                .is_err()
            );
        }
        // Deterministically drive the actual lifecycle receiver after decoder
        // exit; no Drop publication, sleeps or manual resource registration.
        publication.drain().await;
        let key = lianyin_share::structs::resource::FileContentKey::from_blake3_hex(
            blake3::hash(&fixture.bytes).to_hex().as_str(),
        )
        .unwrap();
        let copies = db.local_resources_for_content_key(&key).unwrap();
        assert_eq!(copies.len(), 1);
        assert_eq!(
            copies[0].retention,
            Some(if enabled {
                lianyin_share::structs::resource::ResourceRetention::Solidified
            } else {
                lianyin_share::structs::resource::ResourceRetention::Cache
            })
        );
        let lianyin_share::structs::resource::ResourceLocator::LocalFile { path } = &copies[0].locator else {
            panic!("expected acquired local file")
        };
        assert_eq!(std::fs::read(path).unwrap(), fixture.bytes);
        fixture.missing.store(true, Ordering::SeqCst);
        let missing_target = http::ExternalReadTarget::open(
            &db,
            resource.music_id.clone(),
            resource.instance_id,
            Default::default(),
            None,
        )
        .await;
        assert!(missing_target.is_err());
        assert!(db.external_resource(resource.instance_id).unwrap().is_none());
        let saved = db.get_list_music_ids("cached-history").unwrap();
        let local = crate::resource_reader::open_local_resource(&db, &saved[0], &Default::default())
            .unwrap()
            .expect("a complete retained copy resolves the original saved reference");
        let local_samples = decode_fixture_samples(local.file, None).samples;
        assert_eq!(local_samples, actual);
        let metadata = db.get_list_music(vec![saved[0].clone()]).unwrap().remove(0).meta;
        assert!(
            db.search_musics(&metadata.title, 0, 20)
                .unwrap()
                .items
                .iter()
                .any(|music| music.id == metadata.id)
        );
        let local_view = db
            .query_library_musics(
                "",
                None,
                20,
                &lianyin_share::structs::music_list::SortField::Title,
                &lianyin_share::structs::music_list::SortOrder::Asc,
                true,
                true,
            )
            .unwrap();
        assert!(local_view.items.iter().any(|music| music.id == metadata.id));
        assert_eq!(db.get_list_entry_ids("cached-history").unwrap(), history_entries);
        let reopened = AppDb::new_for_test(directory.path()).unwrap();
        assert_eq!(
            reopened.get_backend_settings().unwrap().audio_retention,
            lianyin_share::structs::settings::AudioRetention::from_solidify(enabled)
        );
        assert_eq!(
            reopened.local_resources_for_content_key(&key).unwrap()[0].retention,
            copies[0].retention
        );
    }
}

#[tokio::test]
async fn catalog_resource_publication_scan_race_preserves_external_history() {
    // T2: real HTTP bytes -> source confirmation -> interleaved scan/publication
    // -> missing source -> saved reference -> local reader and decoder. The
    // filesystem/DB gap is scheduled here, without timing-dependent watcher sleeps.
    let fixture = ProtocolFixture::new(ExternalSourceKind::WebDav).await;
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let destination = directory.path().join("retained");
    std::fs::create_dir(&destination).unwrap();
    db.create_library(&Library::new("retained".into(), &destination).unwrap())
        .unwrap();
    db.set_library_scan_policy(&lianyin_share::structs::invoke::SetLibraryScanPolicyInvoke {
        library_id: "retained".to_string(),
        basic_mode: Some(true),
        auto_watch: Some(false),
        ..Default::default()
    })
    .unwrap();
    let resource = fixture.admit(&db, "source").await;
    db.create_music_list_tx(
        &lianyin_share::structs::music_list::MusicList {
            id: "scan-race-history".into(),
            kind: lianyin_share::structs::music_list::ListKind::Queue,
            ..Default::default()
        },
        &[resource.music_id.clone(), resource.music_id.clone()],
    )
    .unwrap();
    let entries = db.get_list_entry_ids("scan-race-history").unwrap();
    let target = http::ExternalReadTarget::open(
        &db,
        resource.music_id.clone(),
        resource.instance_id,
        Default::default(),
        None,
    )
    .await
    .unwrap();
    let tasks = SourceWorkerTasks::default();
    let reader = HttpRangeReader::new_external(db.clone(), target.clone(), Default::default(), Some(&tasks), false)
        .await
        .unwrap();
    let bytes = tokio::task::spawn_blocking(move || {
        let mut reader = reader;
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        bytes
    })
    .await
    .unwrap();
    tasks.join(false).await;
    assert_eq!(bytes, fixture.bytes);
    let key = lianyin_share::structs::resource::FileContentKey::from_blake3_hex(blake3::hash(&bytes).to_hex().as_str())
        .unwrap();
    db.confirm_external_content(&target, &key).unwrap();
    let path = destination.join("published.wav");
    std::fs::write(&path, &bytes).unwrap();
    let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
    let mut scanned = lianyin_share::structs::music::Music::default();
    scanned.meta.id = lianyin_share::structs::music::MusicId::new();
    scanned.private.local_path = lianyin_share::normalize_path(&path);
    scanned.private.library_id = Some("retained".into());
    db.observe_local_resources(&[(scanned.clone(), version)]).unwrap();
    assert!(
        db.claim_next_resource_hash().unwrap().is_none(),
        "basic mode must not repair publication by rehashing"
    );
    let confirmation = db
        .register_acquired_music_resource(&crate::db::AcquiredMusicResourceInput {
            music_id: resource.music_id.clone(),
            library_id: Some("retained".into()),
            retention: lianyin_share::structs::resource::ResourceRetention::Solidified,
            local_path: scanned.private.local_path.clone(),
            file_version: version,
            content_key: key,
        })
        .unwrap();
    assert!(
        matches!(confirmation, lianyin_share::structs::resource::ResourceContentConfirmation::Confirmed { music_id, redirects }
        if music_id == resource.music_id && redirects.iter().any(|route| route.previous_id == scanned.meta.id && route.effective_id == resource.music_id))
    );
    fixture.missing.store(true, Ordering::SeqCst);
    assert!(
        http::ExternalReadTarget::open(
            &db,
            resource.music_id.clone(),
            resource.instance_id,
            Default::default(),
            None
        )
        .await
        .is_err()
    );
    let saved = db.get_list_music_ids("scan-race-history").unwrap();
    assert_eq!(saved, vec![resource.music_id.clone(), resource.music_id.clone()]);
    assert_eq!(db.get_list_entry_ids("scan-race-history").unwrap(), entries);
    let local = crate::resource_reader::open_local_resource(&db, &saved[0], &Default::default())
        .unwrap()
        .expect("original reference retains the published file");
    let pcm = decode_fixture_samples(local.file, Some(401));
    assert_eq!(pcm.samples.get(400), Some(&0.25));
    let reopened = AppDb::new_for_test(directory.path()).unwrap();
    assert!(
        crate::resource_reader::open_local_resource(&reopened, &saved[0], &Default::default())
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn resource_continuity_external_open_rechecks_requested_catalog_after_network_observation() {
    for kind in [ExternalSourceKind::Navidrome, ExternalSourceKind::WebDav] {
        let fixture = ProtocolFixture::new(kind).await;
        let directory = tempfile::tempdir().unwrap();
        let db = AppDb::new_for_test(directory.path()).unwrap();
        let resource = fixture.admit(&db, "source").await;
        assert!(
            http::ExternalReadTarget::open(
                &db,
                lianyin_share::structs::music::MusicId::new(),
                resource.instance_id,
                Default::default(),
                Some(resource.revision)
            )
            .await
            .is_err()
        );
        let original_target = http::ExternalReadTarget::open(
            &db,
            resource.music_id.clone(),
            resource.instance_id,
            Default::default(),
            None,
        )
        .await
        .unwrap();
        assert!(original_target.resource.content_key.is_none());
        assert!(original_target.resource.version.is_some());
        fixture.observe_latch.enabled.store(true, Ordering::SeqCst);
        let task_db = db.clone();
        let selected = resource.clone();
        let open = tokio::spawn(async move {
            http::ExternalReadTarget::open(
                &task_db,
                selected.music_id,
                selected.instance_id,
                Default::default(),
                Some(selected.revision),
            )
            .await
        });
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            fixture.observe_latch.started.notified(),
        )
        .await
        .unwrap();
        let mut entries = match kind {
            ExternalSourceKind::Navidrome => navidrome::page(&fixture.connection, "source", 0).await.unwrap(),
            ExternalSourceKind::WebDav => webdav::directory(&fixture.connection, "/").await.unwrap().files,
        };
        entries[0].version.size = Some(resource.version.size.unwrap() + 1);
        let changed = db
            .admit_external_entries("source", 1, &entries)
            .unwrap()
            .resources
            .remove(0);
        assert_eq!(changed.instance_id, resource.instance_id);
        assert!(changed.revision > resource.revision);
        fixture.observe_latch.release.notify_one();
        let result = tokio::time::timeout(std::time::Duration::from_secs(3), open)
            .await
            .unwrap()
            .unwrap();
        assert!(result.is_err(), "a pre-await candidate cannot open a later observation");
        // A readable current representation is usable while metadata is still pending;
        // the old wire selection must nevertheless remain pinned to its version.
        fixture.observe_latch.enabled.store(false, Ordering::SeqCst);
        entries[0].version = http::ExternalReadTarget::observe(&fixture.connection, &entries[0].native_id)
            .await
            .unwrap();
        let current = db
            .admit_external_entries("source", 1, &entries)
            .unwrap()
            .resources
            .remove(0);
        assert_eq!(current.instance_id, original_target.instance_id);
        assert_eq!(current.music_id, original_target.music_id);
        assert!(
            http::ExternalReadTarget::open(
                &db,
                current.music_id.clone(),
                current.instance_id,
                original_target.resource.clone(),
                None
            )
            .await
            .is_err(),
            "wire version rejects a stale UUID selection without an expected_revision argument"
        );
        let fresh = crate::resource_reader::open_external_resource(&db, &current.music_id, &Default::default())
            .await
            .unwrap()
            .expect("current explicit external source is readable before metadata settles");
        assert_ne!(fresh.resource.version, original_target.resource.version);
    }
}

// T2: real HTTP status/body and connection failures must retain their category
// through the adapter, not become the same generic connection message.
#[tokio::test]
async fn webdav_connection_preserves_http_and_transport_failures() {
    use std::sync::atomic::AtomicU16;
    let status = Arc::new(AtomicU16::new(401));
    let current = status.clone();
    let app = Router::new().fallback(move || {
        let current = current.clone();
        async move {
            let value = current.load(Ordering::SeqCst);
            let body = if value == 207 {
                r#"<d:multistatus xmlns:d="DAV:"/>"#
            } else {
                "synthetic non-DAV response"
            };
            (StatusCode::from_u16(value).unwrap(), body)
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let connection = ExternalSourceConnection {
        kind: ExternalSourceKind::WebDav,
        server_url: format!("http://{address}/dav/"),
        username: "synthetic-reader".into(),
        password: "never-display-this-password".into(),
        music_folder_id: None,
    };
    for (code, expected) in [
        (401, ExternalSourceError::Authentication),
        (403, ExternalSourceError::Forbidden),
        (404, ExternalSourceError::Missing),
        (302, ExternalSourceError::HttpStatus(302)),
        (405, ExternalSourceError::HttpStatus(405)),
        (503, ExternalSourceError::HttpStatus(503)),
        (200, ExternalSourceError::Protocol),
    ] {
        status.store(code, Ordering::SeqCst);
        let error = webdav::directory(&connection, "/dav/")
            .await
            .err()
            .expect("must reject response");
        assert_eq!(error, expected);
        let display = error.to_string();
        assert!(!display.contains("synthetic-reader") && !display.contains("never-display-this-password"));
        assert!(!display.contains("http://"));
    }
    status.store(207, Ordering::SeqCst);
    assert!(webdav::directory(&connection, "/dav/").await.is_ok());
    task.abort();
    let _ = task.await;
    // A system proxy can turn a refused socket into its own HTTP 502. This
    // classifier boundary must use a direct socket, independent of host proxies.
    let error = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .get(format!("http://{address}/dav/"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(super::transport_error(error), ExternalSourceError::Connection);

    // The real reqwest deadline is shortened only at this boundary; no real network or sleep.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stalled = Router::new().fallback(|| async { std::future::pending::<StatusCode>().await });
    let task = tokio::spawn(async move { axum::serve(listener, stalled).await.unwrap() });
    let error = reqwest::Client::builder()
        .no_proxy()
        .timeout(std::time::Duration::from_millis(50))
        .build()
        .unwrap()
        .get(format!("http://{address}/"))
        .send()
        .await
        .unwrap_err();
    assert_eq!(super::transport_error(error), ExternalSourceError::Timeout);
    task.abort();
    let _ = task.await;
}

// T1: persisted legacy configuration and interrupted binding recovery go through
// the production AppDb transaction; no network or player is needed here.
#[test]
fn external_source_legacy_connections_recover_without_replacing_roots() {
    use lianyin_share::structs::external_source::ExternalLibraryScope;
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut library = Library::empty("preserved-root".into());
    library.meta.name = "Preserved".into();
    let config = ExternalSourceConfig {
        connection: ExternalSourceConnection {
            kind: ExternalSourceKind::WebDav,
            server_url: "https://example.invalid/music/".into(),
            username: "synthetic".into(),
            password: "synthetic-password".into(),
            music_folder_id: None,
        },
        auto_update: false,
    };
    db.create_external_library(&library, config.clone()).unwrap();
    let path = directory.path().join("config/external_sources.json");
    std::fs::write(
        &path,
        serde_json::to_vec(&std::collections::HashMap::from([("preserved-root", config)])).unwrap(),
    )
    .unwrap();
    drop(db);
    let db = AppDb::new_for_test(directory.path()).unwrap();
    assert_eq!(db.saved_external_sources().unwrap()[0].id, "preserved-root");
    assert_eq!(db.saved_external_sources().unwrap()[0].name, "Preserved");
    assert_eq!(
        db.external_source_config("preserved-root")
            .unwrap()
            .unwrap()
            .connection
            .server_url,
        "https://example.invalid/music/"
    );
    let scope = ExternalLibraryScope::WebDav { path: "/music/".into() };
    let binding = super::ExternalLibraryBinding {
        source_id: "preserved-root".into(),
        scope,
        auto_update: false,
    };
    // Simulate interruption after JSON was committed but before the root existed.
    let mut json: super::ExternalSourceStore = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    json.libraries.insert("interrupted".into(), binding.clone());
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    let retry = Library::empty("retry".into());
    assert_eq!(db.bind_external_library(&retry, binding).unwrap(), "preserved-root");
    assert!(db.external_root_revision("retry").unwrap().is_none());
    assert!(db.external_root_revision("preserved-root").unwrap().is_some());
    let json: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert!(json["libraries"].get("interrupted").is_none());
    assert!(db.remove_external_connection("preserved-root").is_err());
    db.update_external_password("preserved-root", "updated".into()).unwrap();
    drop(db);
    let db = AppDb::new_for_test(directory.path()).unwrap();
    assert_eq!(
        db.external_source_config("preserved-root")
            .unwrap()
            .unwrap()
            .connection
            .password,
        "updated"
    );
    assert_eq!(
        db.get_list_library(Some(vec!["preserved-root".into()]), &ParentFilter::Any)
            .unwrap()[0]
            .meta
            .name,
        "Preserved"
    );
    // An unused connection whose only binding was interrupted is removable.
    let mut json: super::ExternalSourceStore = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    json.connections
        .insert("unused".into(), json.connections["preserved-root"].clone());
    json.libraries.insert(
        "orphan".into(),
        super::ExternalLibraryBinding {
            source_id: "unused".into(),
            scope: ExternalLibraryScope::WebDav { path: "/music/".into() },
            auto_update: false,
        },
    );
    std::fs::write(&path, serde_json::to_vec(&json).unwrap()).unwrap();
    db.remove_external_connection("unused").unwrap();
    assert_eq!(db.saved_external_sources().unwrap().len(), 1);
}

#[tokio::test]
async fn complete_copy_lifecycle_decoder_after_tail_probe_keeps_nonsequential_coverage() {
    // More than one reader segment: container probes may visit the tail first.
    // The decoder subsequently reads normal PCM; no supplemental download is made.
    let fixture = ProtocolFixture::with_frames(ExternalSourceKind::WebDav, 600_000).await;
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut publication = crate::resource_publication::PublicationWork::new(&db);
    let resource = fixture.admit(&db, "source").await;
    let target = http::ExternalReadTarget::open(
        &db,
        resource.music_id.clone(),
        resource.instance_id,
        Default::default(),
        None,
    )
    .await
    .unwrap();
    let tasks = SourceWorkerTasks::default();
    let (reader, _played) = HttpRangeReader::played_external(db.clone(), target, &tasks).await;
    tokio::task::spawn_blocking(move || {
        let mut reader = reader;
        reader.seek(SeekFrom::End(-16)).unwrap();
        let mut tail = [0u8; 16];
        reader.read_exact(&mut tail).unwrap();
        assert_eq!(tail, [0, 32, 0, 32, 0, 32, 0, 32, 0, 32, 0, 32, 0, 32, 0, 32]);
        reader.seek(SeekFrom::Start(0)).unwrap();
        let pcm = decode_fixture_samples(reader, None);
        assert_eq!(pcm.samples.first(), Some(&0.25));
        assert_eq!(pcm.samples.len(), 600_000);
    })
    .await
    .unwrap();
    tasks.join(false).await;
    publication.drain().await;
    let mut local = crate::resource_reader::open_local_resource(&db, &resource.music_id, &Default::default())
        .unwrap()
        .expect("normal complete decoder acquisition survives probing seeks");
    let mut bytes = Vec::new();
    local.file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, fixture.bytes);
}

#[tokio::test]
async fn complete_copy_lifecycle_seek_cancels_pending_headers_without_abandoning_acquisition() {
    let fixture = ProtocolFixture::with_frames(ExternalSourceKind::WebDav, 600_000).await;
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let mut publication = crate::resource_publication::PublicationWork::new(&db);
    let resource = fixture.admit(&db, "source").await;
    let target = http::ExternalReadTarget::open(
        &db,
        resource.music_id.clone(),
        resource.instance_id,
        Default::default(),
        None,
    )
    .await
    .unwrap();
    let tasks = SourceWorkerTasks::default();
    let (mut reader, _played) = HttpRangeReader::played_external(db.clone(), target, &tasks).await;
    fixture.range_headers_latch.enabled.store(true, Ordering::SeqCst);
    reader.seek(SeekFrom::End(-16)).unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        fixture.range_headers_latch.started.notified(),
    )
    .await
    .unwrap();
    // The old response cannot succeed: keep its headers withheld until decoding
    // has finished. The second seek must cancel that generation and continue.
    reader.seek(SeekFrom::Start(0)).unwrap();
    let decoded = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::task::spawn_blocking(move || decode_fixture_samples(reader, None).samples.len()),
    )
    .await
    .unwrap()
    .unwrap();
    fixture.range_headers_latch.release.notify_one();
    assert_eq!(decoded, 600_000);
    tasks.join(false).await;
    publication.drain().await;
    let mut local = crate::resource_reader::open_local_resource(&db, &resource.music_id, &Default::default())
        .unwrap()
        .expect("obsolete header cancellation must preserve complete acquisition");
    let mut bytes = Vec::new();
    local.file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, fixture.bytes);
}

#[tokio::test]
async fn cache_range_reopen_only_fetches_unwritten_bytes() {
    let fixture = ProtocolFixture::with_frames(ExternalSourceKind::WebDav, 600_000).await;
    let directory = tempfile::tempdir().unwrap();
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let resource = fixture.admit(&db, "resume").await;
    let open = |db: AppDb| {
        let resource = &resource;
        async move {
            http::ExternalReadTarget::open(
                &db,
                resource.music_id.clone(),
                resource.instance_id,
                Default::default(),
                None,
            )
            .await
            .unwrap()
        }
    };
    let target = open(db.clone()).await;
    fixture.blocked_range.enabled.store(true, Ordering::SeqCst);
    let tasks = SourceWorkerTasks::default();
    let mut reader = HttpRangeReader::new_external(db.clone(), target, Default::default(), Some(&tasks), true)
        .await
        .unwrap();
    let mut prefix = [0; 12];
    reader.read_exact(&mut prefix).unwrap();
    assert_eq!(prefix, fixture.bytes[..12]);
    reader.shutdown().await;
    tasks.join(false).await;
    drop(db);

    fixture.blocked_range.enabled.store(false, Ordering::SeqCst);
    let db = AppDb::new_for_test(directory.path()).unwrap();
    let target = open(db.clone()).await;
    fixture.ranges.lock().unwrap().clear();
    let tasks = SourceWorkerTasks::default();
    let mut reader = HttpRangeReader::new_external(db.clone(), target, Default::default(), Some(&tasks), true)
        .await
        .unwrap();
    let bytes = tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        bytes
    })
    .await
    .unwrap();
    tasks.join(false).await;
    assert_eq!(bytes.len(), fixture.bytes.len());
    assert!(bytes == fixture.bytes);
    let ranges = fixture.ranges.lock().unwrap();
    assert_eq!(
        ranges.iter().map(|(_, start, end)| end + 1 - start).sum::<usize>(),
        bytes.len() - 12
    );
}

#[cfg(not(feature = "local-preview"))]
include!("private_tests/range_response.rs");
