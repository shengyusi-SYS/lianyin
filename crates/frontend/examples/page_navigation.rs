//! Real frontend pages with synthetic data and an isolated temporary configuration.

#[cfg(all(debug_assertions, not(target_os = "android")))]
#[path = "page_navigation/connection.rs"]
mod page_navigation_connection;

#[cfg(all(debug_assertions, not(target_os = "android")))]
mod desktop {
    use super::page_navigation_connection::OrdinaryConnection;
    use std::path::{Path, PathBuf};

    use lianyin_frontend::ui_fixture::{self, PageFixture};
    use lianyin_share::structs::{
        commercial_authorization::{
            CommercialAccessView, CommercialAuthorizationView, CommercialCurrentLoginState, CommercialDeviceQuotaView,
            CommercialPrimaryAction, CommercialSessionView, CommercialTierView,
        },
        emit::{ControlAuthorityChangedMsg, Emt, ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
        filesystem::{FsEntry, StorageRoot},
        invoke::*,
        library::{
            Library, RootLibraryScrapeStatsSnapshot, RootScanActivity, RootScanOrigin, RootScanPhase, RootScanStatus,
            RootScanStopRejection, RootScanStopReturn,
        },
        music::{MusicId, MusicListEntryId, MusicMeta},
        music_list::MusicList,
        player_state::{
            AudioDeviceInfoSerializable, AudioPath, AudioPathOutput, AudioPathSource, PlaybackLoopMode,
            PlaybackOrderMode, PlaybackState, PlayerState, PrecisePlaybackProgress, QueuePlaybackState,
            ZoneAuthoritySummary, ZoneCapabilitySnapshot, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
            ZoneInfo, ZoneRosterEntry, ZoneSyncSnapshot, ZoneSyncState, ZoneTransportPreference,
        },
        playlist_order::{
            PlaylistEditableAuthoritySnapshot, PlaylistMoveAuthorityGuard, QueueWorkingOrderSummary,
            ResolvedPlaylistTrackOrderView, WorkingBaseKind, WorkingOrderAuthorityState, WorkingOrderOrigin,
            ZoneWorkspaceSnapshot,
        },
        query::PlayCursor,
        settings::{BackendSettings, FontSelection, FrontendSettings},
    };

    use lianyin_share::structs::zone_control::{
        ZoneCapabilities, ZoneClientMembership, ZoneEditOperationId, ZoneInputSession, ZoneMemberDetails,
        ZoneQueueEditCommit, ZoneQueueEditOutcome, ZoneQueueEditReceipt, ZoneQueueInfo, ZoneQueueReadVersion,
        ZoneQueueRef, ZoneQueueVersion, ZoneQueueVersionState, ZoneQueues, ZoneSharedSnapshot, ZoneTarget,
        ZoneWorkspaceEditCommit, ZoneWorkspaceEditOutcome, ZoneWorkspaceEditReceipt,
    };

    const PREVIEW_ZONE: &str = "fixture-room";
    const PREVIEW_HOST: &str = "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0";
    const RADIO_PEER: &str = "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c";
    const PREVIEW_PEER: &str = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";

    fn fixture_edit_id() -> ZoneEditOperationId {
        ZoneEditOperationId {
            session: ZoneInputSession {
                host_runtime_epoch: uuid::Uuid::from_u128(1),
                session_id: uuid::Uuid::from_u128(2),
                membership_id: uuid::Uuid::from_u128(3),
            },
            sequence: 1,
        }
    }
    fn workspace_receipt(
        target: ZoneTarget,
        expected_revision: u64,
        deleted_queue_ids: Vec<String>,
    ) -> ZoneWorkspaceEditOutcome {
        ZoneWorkspaceEditOutcome {
            source_sharing: None,
            receipt: ZoneWorkspaceEditReceipt {
                target,
                operation_id: fixture_edit_id(),
                result: Ok(ZoneWorkspaceEditCommit {
                    revision: expected_revision + 1,
                    changed: true,
                    deleted_queue_ids,
                    created_queue: None,
                }),
            },
            issues: vec![],
            superseded_zones: vec![],
        }
    }

    struct Data {
        external_source: Option<lianyin_share::structs::external_source::ExternalSourceSummary>,
        external_choices: bool,
        folder_browser: bool,
        track_file_details: bool,
        reject_track_refresh_once: bool,
        track_target_pickers: Option<OrdinaryTargetPickers>,
        reject_queue_target_once: bool,
        settings: FrontendSettings,
        backend_settings: BackendSettings,
        reject_port_save_once: bool,
        config_file: PathBuf,
        libraries: Vec<Library>,
        root_scan_activities: std::collections::HashMap<String, RootScanActivity>,
        catalog_tracks: Vec<MusicMeta>,
        catalog_updates: Vec<lianyin_share::structs::catalog_metadata::CatalogUpdateView>,
        queues: Vec<MusicList>,
        tracks: Vec<PlaylistTrackEntry>,
        queue_b_tracks: Vec<PlaylistTrackEntry>,
        grid_covers: Vec<String>,
        current_queue: String,
        playing_queue: Option<String>,
        current_track: usize,
        input_id: u64,
        player_preview: bool,
        lyrics_failure_once: bool,
        output_usage_failure_once: bool,
        channel_save_failure_once: bool,
        pairing_send_failure_once: bool,
        source_interrupted: bool,
        radio_preview: bool,
        radio_read_attempts: u32,
        preview_room_deleted: bool,
        paused: bool,
        position_ms: u64,
        liked: std::collections::HashSet<MusicId>,
        like_revision: u64,
        order_mode: PlaybackOrderMode,
        loop_mode: PlaybackLoopMode,
        order_epoch: u64,
        volume: f32,
        attached_outputs: Vec<String>,
        member_capabilities: ZoneCapabilities,
        transport_preference: lianyin_share::structs::player_state::ZoneTransportPreference,
        source_preference: lianyin_share::structs::player_state::ZoneSourcePreference,
        output_channels: lianyin_share::structs::player_state::ZoneOutputChannels,
        sync_version: u64,
        shared_revision: u64,
        observation_generation: u64,
        views: Option<lianyin_share::structs::zone_control::ZoneViewInterests>,
        ordinary_reference: Option<OrdinaryReferenceState>,
        connection_reference: Option<OrdinaryConnection>,
    }

    struct OrdinaryReferenceState {
        personal: Vec<usize>,
        collected: Vec<usize>,
        local_region: String,
        search_results: Vec<MusicMeta>,
        initial_playback_duration_ms: Option<u64>,
        initial_playback_lyrics: Vec<lianyin_share::structs::lyrics::LyricLine>,
        initial_track: usize,
        albums: Vec<lianyin_share::structs::query::AlbumInfo>,
        artists: Vec<lianyin_share::structs::query::ArtistInfo>,
        libraries: Vec<OrdinaryLibrary>,
        remote_libraries: Vec<OrdinaryLibrary>,
        collections: Vec<(MusicList, Vec<PlaylistTrackEntry>)>,
        sort_keys: std::collections::BTreeMap<String, (String, u8, String)>,
    }

    impl OrdinaryReferenceState {
        fn compare_text(&self, a: &str, b: &str) -> std::cmp::Ordering {
            match (self.sort_keys.get(a), self.sort_keys.get(b)) {
                (Some(a), Some(b)) => a.cmp(b),
                _ => a.cmp(b), // Legacy pilot fixtures did not contain sort metadata.
            }
        }
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryReference {
        #[serde(default)]
        personal: Option<Vec<usize>>,
        #[serde(default)]
        collected: Option<Vec<usize>>,
        tracks: Vec<OrdinaryTrack>,
        font_family: Option<String>,
        queues: [OrdinaryQueue; 2],
        initial_track: usize,
        search_indices: Vec<usize>,
        local_region: String,
        position_ms: u64,
        volume: f32,
        initial_playback_duration_ms: Option<u64>,
        #[serde(default)]
        initial_playback_lyrics: Vec<lianyin_share::structs::lyrics::LyricLine>,
        #[serde(default)]
        albums: Vec<OrdinaryAlbum>,
        #[serde(default)]
        artists: Vec<OrdinaryArtist>,
        #[serde(default)]
        libraries: Vec<OrdinaryLibrary>,
        #[serde(default)]
        remote_libraries: Vec<OrdinaryLibrary>,
        #[serde(default)]
        collections: Vec<OrdinaryCollection>,
        #[serde(default)]
        native_sort_keys: std::collections::BTreeMap<String, (String, u8, String)>,
        #[serde(default)]
        connection: Option<OrdinaryConnection>,
        #[serde(default)]
        external_choices: bool,
        #[serde(default)]
        folder_browser: bool,
        #[serde(default)]
        track_file_details: bool,
        #[serde(default)]
        track_target_pickers: Option<OrdinaryTargetPickers>,
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryTargetPickers {
        regions: Vec<OrdinaryTargetRegion>,
        queues: Vec<OrdinaryTargetQueue>,
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryTargetRegion {
        id: String,
        name: String,
        reachable: bool,
        preparing: bool,
        queue_editable: bool,
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryTargetQueue {
        id: String,
        region_id: String,
        name: String,
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryAlbum {
        id: String,
        name: String,
        artist: String,
        tracks: Vec<usize>,
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryArtist {
        id: String,
        name: String,
        tracks: Vec<usize>,
        albums: Vec<String>,
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryLibrary {
        id: String,
        name: String,
        path: String,
        main: bool,
        #[serde(default)]
        auto_watch: bool,
        #[serde(default)]
        subscribed: bool,
        #[serde(default)]
        external: Option<lianyin_share::structs::external_source::ExternalSourceKind>,
        parent: Option<String>,
        tracks: Vec<usize>,
        direct_tracks: Vec<usize>,
        cover_track: Option<usize>,
    }

    impl OrdinaryLibrary {
        fn model(&self, tree: &[OrdinaryLibrary], tracks: &[MusicMeta]) -> Library {
            use lianyin_share::structs::{external_source::ExternalLibrarySummary, sharing::*};
            let mut library = fixture_library(&self.id, &self.name, self.parent.as_deref());
            library.meta.path = self.path.clone();
            library.stats.music_count = self.tracks.len() as u64;
            library.stats.children_count = tree
                .iter()
                .filter(|child| child.parent.as_deref() == Some(&self.id))
                .count() as u64;
            if let Some(index) = self.cover_track {
                library.meta.cover_hash = tracks[index].cover_hash.clone();
            }
            library.private.is_default = self.main;
            library.private.scan_policy.auto_watch = self.auto_watch;
            let local = self.external.is_none() && !self.subscribed;
            library.private.scan_policy.watch_supported = local;
            if local && !library.private.scan_policy.network_mount {
                library.private.scan_policy.retention.inherited =
                    lianyin_share::structs::settings::AudioRetention::Direct;
            }
            library.private.enabled = true;
            library.private.scrape_ready = true;
            library.private.external = self.external.map(|kind| ExternalLibrarySummary {
                kind,
                auto_update: false,
                source_id: None,
            });
            library.private.source = self.subscribed.then(|| ContentSource {
                origin_endpoint_id: PREVIEW_HOST.into(),
                origin_id: self.id.clone(),
                origin_display_name: self.path.clone(),
                mode: SharedContentMode::Favorited,
                auto_update: false,
                availability_state: AvailabilityState::SourceOffline,
                ..Default::default()
            });
            library
        }
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryCollection {
        id: String,
        name: String,
        tracks: Vec<usize>,
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryTrack {
        title: String,
        artist: String,
        album: String,
        duration: u32,
        #[serde(default)]
        year: u16,
        thumbnail: PathBuf,
        #[serde(default)]
        remote: bool,
    }

    #[derive(serde::Deserialize)]
    struct OrdinaryQueue {
        name: String,
        tracks: Vec<usize>,
    }

    impl OrdinaryReference {
        fn install(self, path: &Path, data: &mut Data) -> anyhow::Result<()> {
            if let Some(family) = self.font_family {
                data.settings.font_selection = FontSelection::SystemFamily { family };
            }
            data.external_choices = self.external_choices;
            data.folder_browser = self.folder_browser;
            data.track_file_details = self.track_file_details;
            data.track_target_pickers = self.track_target_pickers;
            let directory = path.parent().unwrap_or(Path::new("."));
            let mut music = Vec::with_capacity(self.tracks.len());
            for (index, track) in self.tracks.into_iter().enumerate() {
                let hash = format!("ordinary-reference-{index:03}");
                let bytes = std::fs::read(directory.join(track.thumbnail))?;
                lianyin_share::save_cover_to_disk(&hash, &bytes)?;
                music.push(MusicMeta {
                    id: MusicId::new(),
                    title: track.title,
                    artist: track.artist.clone(),
                    album: track.album,
                    duration_ms: track.duration * 1000,
                    year: track.year,
                    album_artist: track.artist.clone(),
                    cover_hash: hash.into(),
                    origin_type: if track.remote { "Remote" } else { "Local" }.into(),
                    ..Default::default()
                });
            }
            let track = |index: usize| {
                music
                    .get(index)
                    .cloned()
                    .ok_or_else(|| anyhow::anyhow!("Missing reference track {index}"))
            };
            let primary_track = self.queues[0]
                .tracks
                .iter()
                .position(|index| *index == self.initial_track)
                .ok_or_else(|| anyhow::anyhow!("Reference queue has no starting track"))?;
            for (index, queue) in self.queues.into_iter().enumerate() {
                let entries = queue
                    .tracks
                    .into_iter()
                    .enumerate()
                    .map(|(position, index)| {
                        track(index).map(|music| PlaylistTrackEntry {
                            live_source: None,
                            entry_id: MusicListEntryId::new(),
                            sort_order: position as i64 + 1,
                            music_id: music.id.clone(),
                            music,
                        })
                    })
                    .collect::<anyhow::Result<Vec<_>>>()?;
                data.queues[index].name = queue.name;
                data.queues[index].music_count = entries.len() as i64;
                if index == 0 {
                    data.tracks = entries;
                } else {
                    data.queue_b_tracks = entries;
                }
            }
            // Install one complete catalog. Page sizes only bound responses below;
            // Home, Music and details all read the same identities and relations.
            let albums = self
                .albums
                .into_iter()
                .map(|album| {
                    let tracks = album
                        .tracks
                        .into_iter()
                        .map(track)
                        .collect::<anyhow::Result<Vec<_>>>()?;
                    let cover_hash = tracks.first().map(|music| music.cover_hash.clone()).unwrap_or_default();
                    Ok(lianyin_share::structs::query::AlbumInfo {
                        object_id: album.id,
                        album: album.name,
                        album_artist: album.artist,
                        cover_hash: cover_hash.clone(),
                        album_cover_hash: cover_hash,
                        track_count: tracks.len() as u32,
                        total_duration_ms: tracks.iter().map(|music| music.duration_ms as u64).sum(),
                        year: tracks.first().map_or(0, |music| music.year),
                        ..Default::default()
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            let artists = self
                .artists
                .into_iter()
                .map(|artist| {
                    let tracks = artist
                        .tracks
                        .into_iter()
                        .map(track)
                        .collect::<anyhow::Result<Vec<_>>>()?;
                    Ok(lianyin_share::structs::query::ArtistInfo {
                        object_id: artist.id,
                        artist: artist.name,
                        track_count: tracks.len() as u32,
                        preview_album: artist.albums.first().and_then(|id| {
                            albums
                                .iter()
                                .find(|release| &release.object_id == id)
                                .map(|release| release.album.clone())
                        }),
                        avatar_cover_hash: tracks
                            .iter()
                            .find(|track| !track.cover_hash.is_empty())
                            .map(|track| track.cover_hash.clone())
                            .unwrap_or_default(),
                        album_count: artist.albums.len() as u32,
                        total_duration_ms: tracks.iter().map(|music| music.duration_ms as u64).sum(),
                        ..Default::default()
                    })
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            for library in self.libraries.iter().chain(&self.remote_libraries) {
                for &index in library
                    .tracks
                    .iter()
                    .chain(&library.direct_tracks)
                    .chain(&library.cover_track)
                {
                    track(index)?;
                }
            }
            data.libraries = self
                .libraries
                .iter()
                .map(|source| source.model(&self.libraries, &music))
                .collect();
            let collections = self
                .collections
                .into_iter()
                .map(|list| {
                    let entries = list
                        .tracks
                        .into_iter()
                        .enumerate()
                        .map(|(position, index)| {
                            track(index).map(|music| PlaylistTrackEntry {
                                live_source: None,
                                entry_id: MusicListEntryId::new(),
                                sort_order: position as i64 + 1,
                                music_id: music.id.clone(),
                                music,
                            })
                        })
                        .collect::<anyhow::Result<Vec<_>>>()?;
                    let list = MusicList {
                        id: if list.id == "liked" {
                            format!("{PREVIEW_HOST}:Favorites")
                        } else {
                            list.id
                        },
                        name: list.name,
                        kind: lianyin_share::structs::music_list::ListKind::Collection,
                        creator: PREVIEW_HOST.into(),
                        sort_by: lianyin_share::structs::music_list::SortField::SortOrder,
                        music_count: entries.len() as i64,
                        ..Default::default()
                    };
                    Ok((list, entries))
                })
                .collect::<anyhow::Result<Vec<_>>>()?;
            data.liked = collections
                .iter()
                .filter(|(list, _)| list.id == format!("{PREVIEW_HOST}:Favorites"))
                .flat_map(|(_, entries)| entries.iter().map(|entry| entry.music_id.clone()))
                .collect();
            data.catalog_tracks = music.clone();
            if !self.native_sort_keys.is_empty() {
                for music in &music {
                    for field in [&music.title, &music.artist, &music.album] {
                        anyhow::ensure!(
                            self.native_sort_keys.contains_key(field),
                            "Missing synthetic sort key for {field}"
                        );
                    }
                }
            }
            let collected = self.collected.unwrap_or_else(|| (0..music.len()).collect());
            let personal = self.personal.unwrap_or_else(|| collected.clone());
            for &index in collected.iter().chain(&personal) {
                track(index)?;
            }
            data.ordinary_reference = Some(OrdinaryReferenceState {
                personal,
                collected,
                local_region: self.local_region,
                albums,
                artists,
                libraries: self.libraries,
                remote_libraries: self.remote_libraries,
                sort_keys: self.native_sort_keys,
                collections,
                initial_track: primary_track,
                initial_playback_duration_ms: self.initial_playback_duration_ms,
                initial_playback_lyrics: self.initial_playback_lyrics,
                search_results: self
                    .search_indices
                    .into_iter()
                    .map(track)
                    .collect::<anyhow::Result<_>>()?,
            });
            if std::env::var("LIANYIN_UI_FIXTURE_LOCALE").as_deref() != Ok("system") {
                data.settings.locale = Some("zh-CN".into());
            }
            data.settings.theme_id = "System".into();
            data.player_preview = true;
            data.current_track = primary_track;
            data.paused = true;
            data.position_ms = self.position_ms;
            data.volume = lianyin_share::volume::percent_to_gain(self.volume * 100.0);
            data.attached_outputs.clear();
            if std::env::var("LIANYIN_UI_FIXTURE_CONNECTION_REFERENCE").as_deref() == Ok("1") {
                let connection = self
                    .connection
                    .ok_or_else(|| anyhow::anyhow!("Connection batch fixture is missing"))?;
                connection.validate()?;
                if connection.inputs.background.is_some() {
                    data.paused = false;
                }
                data.attached_outputs = vec!["__default__".into()];
                data.connection_reference = Some(connection);
            }
            Ok(())
        }
    }

    // The real production loader reads the normal cover cache. Publish only
    // these two bundled synthetic samples under fresh identities and remove
    // exactly our files on exit; no user cover or media is read or changed.
    struct PreviewCovers(Vec<String>);
    impl Drop for PreviewCovers {
        fn drop(&mut self) {
            for hash in &self.0 {
                let path = lianyin_share::covers_dir()
                    .join(&hash[..3])
                    .join(format!("{hash}.webp"));
                let _ = std::fs::remove_file(path);
            }
        }
    }
    fn prepare_player(tracks: &mut [PlaylistTrackEntry]) -> anyhow::Result<PreviewCovers> {
        let reference: serde_json::Value =
            serde_json::from_str(include_str!("../workbench-assets/design-system/scene-reference.json"))?;
        let samples = [
            include_bytes!("../workbench-assets/design-system/assets/cover.webp").as_slice(),
            include_bytes!("../workbench-assets/design-system/assets/cover-alt.webp").as_slice(),
        ];
        let mut owned = PreviewCovers(Vec::new());
        for (offset, sample) in samples.into_iter().enumerate() {
            let hash = format!("ui-player-{}", uuid::Uuid::new_v4().simple());
            lianyin_share::save_cover_to_disk(&hash, sample)?;
            owned.0.push(hash.clone());
            let music = &mut tracks[39 + offset].music;
            let preset = &reference["presets"][offset * 2];
            music.title = preset["title"].as_str().unwrap().into();
            music.artist = preset["artist"].as_str().unwrap().into();
            music.album = "Synthetic scene preview".into();
            music.cover_hash = hash.into();
        }
        tracks[41].music.title = "No artwork".into();
        if std::env::var_os("LIANYIN_UI_FIXTURE_LONG_TITLE").is_some() {
            tracks[39].music.title = "沿着海岸走了很远才遇见第一盏灯".repeat(5).into();
            tracks[40].music.title = "AnUnbrokenTitleAcrossTheSilentSea".repeat(8).into();
        }
        Ok(owned)
    }

    fn fixture_library(id: &str, name: &str, parent: Option<&str>) -> Library {
        let mut library = Library::default();
        library.meta.id = id.into();
        library.meta.path = format!("/fixture/{name}");
        library.parent_id = parent.map(str::to_owned);
        library.meta.name = name.into();
        library.stats.music_count = 400;
        library.stats.children_count = u64::from(parent.is_none());
        library.private.scan_policy.watch_supported = true;
        library
    }

    fn fixture_scan_snapshot(
        library: &Library,
        reference: Option<&OrdinaryReferenceState>,
    ) -> RootLibraryScrapeStatsSnapshot {
        let record = reference.and_then(|data| data.libraries.iter().find(|row| row.id == library.meta.id));
        let failed_count = if record.is_some() { 0 } else { 4 };
        RootLibraryScrapeStatsSnapshot {
            root_library_id: library.meta.id.clone(),
            total_count: library.stats.music_count,
            direct_count: record.map_or(library.stats.music_count / 2, |row| row.direct_tracks.len() as u64),
            completed_count: library.stats.music_count.saturating_sub(failed_count),
            failed_count,
            is_busy: library.private.is_scanning,
            can_manual_scan: library.private.source.is_none() && !library.private.is_scanning,
        }
    }

    fn reviewing_subscription(id: &str, name: &str) -> lianyin_share::structs::catalog_metadata::CatalogUpdateView {
        use lianyin_share::structs::catalog_metadata::*;
        CatalogUpdateView {
            operation_id: uuid::Uuid::now_v7().to_string(),
            request_id: "fixture-request".into(),
            target: CatalogUpdateTarget::Library(id.into()),
            display_name: name.into(),
            source: CatalogUpdateSource::Peer {
                endpoint_id: "fixture-peer".into(),
            },
            revision: 1,
            phase: CatalogUpdatePhase::Reviewing,
            counts: CatalogUpdateCounts {
                obtained: 24,
                ..Default::default()
            },
            enumeration_complete: true,
            failure: None,
            differences: (0..24)
                .map(|index| {
                    let mut current = CatalogMetadata::default();
                    current.meta.title = format!("River song {}", index + 1);
                    current.meta.artist = "Fixture artist".into();
                    let mut incoming = current.clone();
                    incoming.meta.title = format!("River song {} (Live)", index + 1);
                    CatalogMetadataDifference {
                        music_id: MusicId::new(),
                        remote_music_id: MusicId::new(),
                        current,
                        incoming,
                        known_empty_groups: vec![],
                        groups: vec![CatalogGroupDifference {
                            group: MetadataGroup::Title,
                            protected: index == 1,
                        }],
                    }
                })
                .collect(),
            failed_scopes: Vec::new(),
        }
    }

    fn fixture_remote_musiclist() -> MusicList {
        MusicList {
            id: "fixture-snapshot".into(),
            name: "Remote collection".into(),
            kind: lianyin_share::structs::music_list::ListKind::Collection,
            source_type: lianyin_share::structs::music_list::SourceType::RemoteMusiclistSnapshot,
            source_filter: Some(serde_json::json!({
                "endpoint_id": "fixture-peer", "musiclist_id": "remote-collection",
                "origin_display_name": "Fixture desktop",
            })),
            ..Default::default()
        }
    }

    fn fixture_musiclist() -> MusicList {
        MusicList {
            id: "fixture-musiclist".into(),
            name: "Fixture musiclist".into(),
            kind: lianyin_share::structs::music_list::ListKind::Collection,
            description: "Synthetic collection for task-window layout".into(),
            ..Default::default()
        }
    }

    fn import_preview(path: &str) -> CreateMusiclistImportDraftReturn {
        CreateMusiclistImportDraftReturn::Ready {
            draft_musiclist_id: format!("draft:{path}"),
            preview: PlaylistImportPreview {
                detected_format: PlaylistImportFormat::M3u8,
                suggested_name: "Fixture import".into(),
                total_entries: 3,
                matched_entries: 3,
                title_matched_entries: 0,
                duplicate_entries: 0,
                remote_url_entries: 0,
                invalid_entries: 0,
                skipped_entries: 0,
                skip_breakdown: vec![],
                skipped_samples: vec![],
                warnings: vec![],
            },
        }
    }

    impl Data {
        fn zone_id(&self) -> &'static str {
            if self.player_preview
                && !self.preview_room_deleted
                && (self.ordinary_reference.is_none()
                    || matches!(fixture_profile().as_deref(), Some("path-pcm" | "zone-channels")))
            {
                PREVIEW_ZONE
            } else {
                "default"
            }
        }

        fn reference_remote_libraries(&self) -> &[OrdinaryLibrary] {
            self.ordinary_reference
                .as_ref()
                .map_or(&[], |sample| sample.remote_libraries.as_slice())
        }

        fn reference_cache(&self, page: GetAudioCachePageInvoke) -> anyhow::Result<GetAudioCachePageReturn> {
            if fixture_profile().as_deref() == Some("cache-empty") {
                return Ok(GetAudioCachePageReturn::default());
            }
            let track = self
                .catalog_tracks
                .iter()
                .find(|meta| meta.title == "飞蛾与传说")
                .ok_or_else(|| anyhow::anyhow!("missing cache fixture"))?;
            let detail = self.reference_file_detail(MusicFileDetailTarget::Music(track.id.clone()))?;
            let copy = detail
                .resources
                .into_iter()
                .find(|file| file.retention == lianyin_share::structs::resource::ResourceRetention::Cache)
                .ok_or_else(|| anyhow::anyhow!("missing cache copy"))?;
            let total_bytes = copy.observation.file_version.size;
            let file = CachedAudioRef {
                original_id: track.id.clone(),
                content_key: lianyin_share::structs::resource::FileContentKey::from_blake3_hex(&"a5".repeat(32))?,
                observation: copy.observation,
            };
            let items = (page.offset == 0 && page.limit > 0)
                .then(|| CachedAudio {
                    path: copy.local_path,
                    file,
                    meta: MusicMeta {
                        size: total_bytes,
                        ..track.clone()
                    },
                })
                .into_iter()
                .collect();
            Ok(GetAudioCachePageReturn {
                total: 1,
                total_bytes,
                items,
            })
        }

        fn reference_file_detail(&self, target: MusicFileDetailTarget) -> anyhow::Result<MusicFileDetail> {
            use lianyin_share::structs::{
                invoke::{LocalFileAvailability, LocalMusicFile},
                music::{Music, MusicDetail},
                resource::{ResourceFileVersion, ResourceInstanceId, ResourceObservation, ResourceRetention},
            };
            let meta = self
                .catalog_tracks
                .iter()
                .find(|track| track.title == "飞蛾与传说")
                .ok_or_else(|| anyhow::anyhow!("missing synthetic track detail"))?;
            let resources = [
                (
                    "音乐/Moths and Legends (Extended Studio Recording)/TheNocturnalChamberEnsembleStudioMasterCollection/第 2 碟",
                    Some("音乐库"),
                    ResourceRetention::Managed,
                    LocalFileAvailability::Available,
                ),
                (
                    "缓存",
                    Some("缓存"),
                    ResourceRetention::Cache,
                    LocalFileAvailability::Available,
                ),
                (
                    "备份",
                    Some("备份"),
                    ResourceRetention::Managed,
                    LocalFileAvailability::Missing,
                ),
                (
                    "外置存储/TheNocturnalChamberEnsembleStudioMasterArchive",
                    Some("外置存储 · TheNocturnalChamberEnsembleStudioMasterArchive"),
                    ResourceRetention::Managed,
                    LocalFileAvailability::Unavailable,
                ),
            ]
            .into_iter()
            .enumerate()
            .map(|(number, (directory, library, retention, availability))| {
                let instance_id: ResourceInstanceId = serde_json::from_value(serde_json::Value::String(format!(
                    "00000000-0000-0000-0000-0000000000{:02}",
                    number + 1
                )))
                .expect("fixture resource UUID");
                LocalMusicFile {
                        cache_origin: None,
                    save_to_library: None,
                    retention,
                    library_id: None,
                    library_name: library.map(str::to_owned),
                    availability,
                    local_path: format!("/demo/{directory}/{}.flac", meta.title),
                    observation: ResourceObservation {
                        instance_id,
                        revision: 1,
                        file_version: ResourceFileVersion {
                            size: if availability == LocalFileAvailability::Available { 34_821_500 } else { 0 },
                            modified_ns: None,
                        },
                    },
                }
            })
            .collect::<Vec<_>>();
            let selected_resource = match target {
                MusicFileDetailTarget::Music(id) if id == meta.id => None,
                MusicFileDetailTarget::Resource(id)
                    if resources.iter().any(|file| file.observation.instance_id == id) =>
                {
                    Some(id)
                }
                _ => return Err(anyhow::anyhow!("unmatched fixture track detail")),
            };
            let catalog = Music {
                meta: MusicMeta {
                    artists: vec!["空房间".into(), "灯塔弦乐四重奏".into()],
                    // The fixture has one indexed artist plus an unindexed guest credit.
                    artist_credit: lianyin_share::structs::music::ArtistCredit {
                        members: vec![lianyin_share::structs::music::ArtistCreditMember {
                            name: meta.artist.clone(),
                            ..Default::default()
                        }],
                        ..Default::default()
                    },
                    genre: "室内流行".into(),
                    track_number: 4,
                    disc_number: 2,
                    ..meta.clone()
                },
                detail: MusicDetail {
                    composer: "空房间、灯塔弦乐四重奏、The Nocturnal Chamber Ensemble".into(),
                    lyricist: "空房间".into(),
                    language: "中文".into(),
                    alias: vec![
                        "Moths and Legends (Extended Studio Recording)".into(),
                        "灯罩旁的传说".into(),
                    ],
                    comment: "拍翅声采自旧剧院后台。\n第二段弦乐保留了现场演奏中的停顿，混音时没有剪去。".into(),
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut music = catalog.clone();
            if let Some(file) = resources
                .iter()
                .find(|file| Some(file.observation.instance_id) == selected_resource)
            {
                music.private.local_path.clone_from(&file.local_path);
                music.meta.size = file.observation.file_version.size;
                music.detail.format = "FLAC".into();
                music.detail.sample_rate = 48000;
                if file.retention == ResourceRetention::Cache {
                    music.meta.title = "Moths and Legends".into();
                    music.detail.bitrate = 0;
                } else {
                    music.meta.title = "飞蛾与传说（录音室版）".into();
                    music.detail.bitrate = 974;
                }
            }
            let mut positions = Vec::new();
            if fixture_profile().as_deref() == Some("versions") {
                use lianyin_share::structs::{
                    invoke::{
                        CatalogPositionDetail, CatalogPositionEntry, CatalogPositionLocation, CatalogPositionSelection,
                    },
                    resource::ResourceSourceBasis,
                };
                for (member_id, album, files) in [(1, "Moths & Legends", &resources[..]), (2, "夜航 · 现场", &[][..])]
                {
                    positions.push(CatalogPositionDetail {
                        entries: vec![CatalogPositionEntry {
                            selection: CatalogPositionSelection {
                                member_id,
                                revision: format!("v{member_id}"),
                            },
                            music_id: meta.id.clone(),
                            basis: ResourceSourceBasis {
                                title: meta.title.clone(),
                                artist: "空房间".into(),
                                album: album.into(),
                                disc_number: if member_id == 1 { 2 } else { 1 },
                                track_number: if member_id == 1 { 4 } else { 1 },
                                release_date: "2026".into(),
                                ..Default::default()
                            },
                            quality: if files.is_empty() { String::new() } else { "FLAC".into() },
                            locations: files
                                .iter()
                                .map(|file| CatalogPositionLocation::Local {
                                    path: file.local_path.clone(),
                                    library: file.library_name.clone(),
                                    cached: file.retention == ResourceRetention::Cache,
                                })
                                .collect(),
                            save_to_library: None,
                        }],
                    });
                }
            }
            Ok(MusicFileDetail {
                positions,
                catalog_music_id: meta.id.clone(),
                catalog_music: selected_resource.map(|_| catalog),
                music,
                resources,
                selected_resource,
            })
        }

        fn has_reference_external_source(&self) -> bool {
            self.folder_browser
                || self.external_choices
                || self
                    .ordinary_reference
                    .as_ref()
                    .is_some_and(|reference| reference.libraries.iter().any(|library| library.external.is_some()))
        }

        fn target(&self) -> ZoneTarget {
            ZoneTarget {
                host_endpoint_id: self
                    .connection_reference
                    .as_ref()
                    .map_or(PREVIEW_HOST, |reference| reference.local_id.as_str())
                    .parse()
                    .unwrap(),
                zone_id: self.zone_id().into(),
            }
        }

        fn sync(&self) -> ZoneSyncSnapshot {
            if let Some(reference) = &self.connection_reference {
                return reference
                    .sync(&self.target())
                    .expect("connection fixture includes the selected local Zone");
            }
            ZoneSyncSnapshot {
                zone_id: self.zone_id().into(),
                snapshot_version: self.sync_version,
                transport_preference: self.transport_preference,
                source_preference: self.source_preference,
                execution_active: true,
                sync_state: ZoneSyncState::Locked,
                participants: self.attached_outputs.clone(),
                capability: ZoneCapabilitySnapshot {
                    eligible_device_ids: vec!["fixture-speaker".into()],
                    supports_precise_sync: true,
                    has_remote_participants: false,
                },
                ..Default::default()
            }
        }

        fn viewed_target(&self) -> ZoneTarget {
            self.connection_reference
                .as_ref()
                .and_then(OrdinaryConnection::input_target)
                .cloned()
                .unwrap_or_else(|| self.target())
        }

        fn authority(&self) -> ControlAuthorityChangedMsg {
            ControlAuthorityChangedMsg {
                publication_revision: self.sync_version,
                snapshot: ZoneControlAuthoritySnapshot {
                    local_endpoint_id: Some(self.target().host_endpoint_id),
                    control_authority_revision: 1 + u64::from(self.preview_room_deleted),
                    authority: ZoneControlAuthorityState::Active {
                        target: self.viewed_target(),
                    },
                    summaries: self
                        .connection_reference
                        .as_ref()
                        .map_or_else(
                            || vec![self.sync()],
                            |reference| {
                                reference
                                    .all_targets()
                                    .iter()
                                    .filter(|target| target.host_endpoint_id == self.target().host_endpoint_id)
                                    .filter_map(|target| reference.sync(target))
                                    .collect()
                            },
                        )
                        .into_iter()
                        .map(|sync| ZoneAuthoritySummary {
                            zone_id: sync.zone_id,
                            sync_state: sync.sync_state,
                            snapshot_version: Some(sync.snapshot_version),
                            can_accept_controls: true,
                            is_available: true,
                        })
                        .collect(),
                },
            }
        }

        fn zone(&self) -> ZoneInfo {
            if let Some(reference) = &self.connection_reference {
                return reference
                    .local_zones()
                    .into_iter()
                    .find(|zone| zone.id == self.zone_id())
                    .expect("connection fixture includes the default Zone");
            }
            ZoneInfo {
                id: self.zone_id().into(),
                name: if fixture_profile().as_deref() == Some("zone-channels") {
                    "书房".into()
                } else if let Some(reference) = &self.ordinary_reference {
                    reference.local_region.clone()
                } else if self.preview_room_deleted {
                    "Default".into()
                } else {
                    "Fixture room".into()
                },
                playback_state: self.player().playback_state.unwrap_or(PlaybackState::Stopped),
                current_track: None,
                volume: self.volume,
                devices: self.attached_outputs.clone(),
                output_device_names: if fixture_profile().as_deref() == Some("zone-channels") {
                    self.attached_outputs
                        .iter()
                        .cloned()
                        .zip(["书架音箱".into(), "窗边音箱".into()])
                        .collect()
                } else if fixture_profile().as_deref() == Some("path-pcm") {
                    [
                        ("fixture-speaker".into(), "书架音箱".into()),
                        (format!("remote:{PREVIEW_PEER}:phone"), "手机扬声器".into()),
                    ]
                    .into()
                } else {
                    [
                        ("fixture-speaker".into(), "Fixture speakers".into()),
                        ("fixture-headphones".into(), "Fixture headphones".into()),
                    ]
                    .into()
                },
                sort_order: 0,
            }
        }

        fn control_plane(&self) -> GetZoneControlPlaneSnapshotReturn {
            if let Some(reference) = &self.connection_reference {
                let zones = reference.local_zones();
                return GetZoneControlPlaneSnapshotReturn {
                    authority: self.authority().snapshot,
                    zone_sync_snapshots: reference
                        .all_targets()
                        .iter()
                        .filter(|target| target.host_endpoint_id == self.target().host_endpoint_id)
                        .filter_map(|target| reference.sync(target))
                        .collect(),
                    zones: zones
                        .into_iter()
                        .map(|zone| ZoneRosterEntry {
                            id: zone.id,
                            name: zone.name,
                            devices: zone.devices,
                            sort_order: zone.sort_order,
                        })
                        .collect(),
                };
            }
            GetZoneControlPlaneSnapshotReturn {
                authority: self.authority().snapshot,
                zones: if self.player_preview {
                    vec![ZoneRosterEntry {
                        id: self.zone_id().into(),
                        name: self.zone().name,
                        devices: self.zone().devices,
                        sort_order: 0,
                    }]
                } else {
                    vec![]
                },
                zone_sync_snapshots: if self.player_preview { vec![self.sync()] } else { vec![] },
            }
        }

        fn outputs(&self) -> Vec<AudioDeviceInfoSerializable> {
            if let Some(reference) = &self.connection_reference {
                return reference.outputs();
            }
            let channels;
            let phone;
            let channel_preview = fixture_profile().as_deref() == Some("zone-channels");
            let samples: &[(&str, &str)] = if channel_preview {
                phone = format!("remote:{PREVIEW_PEER}:phone");
                channels = [("fixture-speaker", "书架音箱"), (phone.as_str(), "窗边音箱")];
                &channels
            } else if self.ordinary_reference.is_some() {
                &[(lianyin_share::structs::player_state::DEFAULT_DEVICE_ID, "系统默认输出")]
            } else {
                &[
                    ("fixture-speaker", "Fixture speakers"),
                    ("fixture-headphones", "Fixture headphones"),
                ]
            };
            samples
                .into_iter()
                .map(|&(id, name)| {
                    let zone = if self.attached_outputs.iter().any(|attached| attached == id) {
                        self.zone_id()
                    } else {
                        "default"
                    };
                    serde_json::from_value(serde_json::json!({
                        "id":id, "name":name, "device_type":"speaker", "sample_rate":48000,
                        "channels":2, "is_default": id == lianyin_share::structs::player_state::DEFAULT_DEVICE_ID
                            || (channel_preview && id == "fixture-speaker"),
                        "enabled":true, "status":"Ready", "current_zone_id":zone,
                        "client_name": id.starts_with("remote:").then_some("客厅主机")
                    }))
                    .expect("the synthetic output DTO is valid")
                })
                .collect()
        }

        fn members(&self) -> Vec<ZoneClientMembership> {
            vec![ZoneClientMembership {
                endpoint_id: PREVIEW_PEER.parse().unwrap(),
                relationship_epoch: 1,
                membership_id: uuid::Uuid::from_u128(7),
                capabilities: self.member_capabilities,
            }]
        }

        fn path_overlay(&self) -> bool {
            self.ordinary_reference
                .as_ref()
                .is_some_and(|r| r.initial_track != self.current_track)
        }

        // Only a live observation carries the output path. The track retains
        // its own source format when a local pause releases the execution.
        fn audio_path(&self, progress: PrecisePlaybackProgress, source: AudioPathSource) -> Box<AudioPath> {
            use lianyin_share::structs::request::OutputDeviceFormat;
            let local = fixture_profile().as_deref() != Some("path-pcm");
            let rate = source.rate_hz;
            Box::new(AudioPath {
                execution_id: progress.execution_id,
                source_id: uuid::Uuid::from_u128(u128::from(self.input_id) + 100),
                source: Some(source),
                // The two-output sample declares its local file source explicitly.
                source_endpoint_id: (!local).then(|| self.target().host_endpoint_id),
                decoded_rate_hz: Some(rate),
                // The second local recording plays with an overlay.
                mixing: local && self.path_overlay(),
                supply: if local {
                    ZoneTransportPreference::Raw
                } else {
                    ZoneTransportPreference::Pcm
                },
                rate_hz: Some(rate),
                channels: Some(2),
                outputs: self
                    .attached_outputs
                    .iter()
                    .map(|device| {
                        let phone = device.starts_with("remote:");
                        AudioPathOutput {
                            device_id: device.clone(),
                            device_format: Some(OutputDeviceFormat {
                                rate_hz: if phone { 48_000 } else { rate },
                                channels: 2,
                                sample_format: if phone { "i16" } else { "f32" }.into(),
                                resampled: phone,
                                channel_conversion: false,
                            }),
                        }
                    })
                    .collect(),
            })
        }

        fn shared_snapshot(&self) -> ZoneSharedSnapshot {
            let player = self.player();
            let mut sync = self.sync();
            sync.audio_path = player
                .precise_progress
                .zip(player.source_format.clone())
                .map(|(progress, source)| self.audio_path(progress, source));
            ZoneSharedSnapshot {
                target: self.target(),
                host_runtime_epoch: uuid::Uuid::from_u128(9),
                snapshot_revision: self.shared_revision,
                input_id: self.input_id,
                playback_intent: player.playback_state.unwrap_or(PlaybackState::Stopped),
                name: self.zone().name,
                player,
                sync,
                devices: self.zone().devices,
                output_levels: Default::default(),
                output_device_names: self.zone().output_device_names,
                members: self.members(),
                overlay: None,
                caller_capabilities: ZoneCapabilities::ALL,
                workspace: ZoneQueues {
                    target: self.target(),
                    revision: self.workspace().revision,
                    queues: self
                        .queues
                        .iter()
                        .map(|queue| ZoneQueueInfo {
                            id: queue.id.clone(),
                            name: queue.name.clone(),
                        })
                        .collect(),
                },
                queues: self
                    .queues
                    .iter()
                    .map(|queue| ZoneQueueVersion {
                        queue_id: queue.id.clone(),
                        state: ZoneQueueVersionState::Available {
                            baseline_revision: 1,
                            working_order: self.queue_version(&queue.id).working_order,
                        },
                    })
                    .collect(),
                queue_metadata: None,
                cleanup: vec![],
            }
        }

        fn emit_shared(&mut self, emits: &tokio::sync::mpsc::UnboundedSender<Emt>) {
            if !self.player_preview {
                return;
            }
            if let Some(reference) = &self.connection_reference {
                self.observation_generation = self.observation_generation.max(1);
                self.shared_revision += 1;
                let mut targets = self
                    .views
                    .as_ref()
                    .map(|views| views.targets.clone())
                    .unwrap_or_default();
                targets.push(self.viewed_target());
                targets.sort_by(|a, b| {
                    a.host_endpoint_id
                        .cmp(&b.host_endpoint_id)
                        .then_with(|| a.zone_id.cmp(&b.zone_id))
                });
                targets.dedup();
                for target in targets {
                    let _ = emits.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                        target: target.clone(),
                        generation: self.observation_generation,
                        update: ZoneSharedObservationUpdate::Started,
                    }));
                    let update = if !reference.is_reachable(&target) {
                        ZoneSharedObservationUpdate::Unavailable(
                            lianyin_share::structs::zone_control::ZoneAccessError::HostUnavailable,
                        )
                    } else if let Some(snapshot) =
                        reference.snapshot(&target, self.shared_snapshot(), &self.catalog_tracks)
                    {
                        ZoneSharedObservationUpdate::Snapshot(Box::new(snapshot))
                    } else {
                        continue;
                    };
                    let _ = emits.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                        target,
                        generation: self.observation_generation,
                        update,
                    }));
                }
                return;
            }
            if self.observation_generation == 0 {
                self.observation_generation = 1;
                let _ = emits.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                    target: self.target(),
                    generation: 1,
                    update: ZoneSharedObservationUpdate::Started,
                }));
            }
            self.shared_revision += 1;
            let _ = emits.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                target: self.target(),
                generation: self.observation_generation,
                update: ZoneSharedObservationUpdate::Snapshot(Box::new(self.shared_snapshot())),
            }));
        }

        fn emit_baseline(
            &mut self,
            emits: &tokio::sync::mpsc::UnboundedSender<Emt>,
        ) -> lianyin_share::structs::emit::PlaybackBaselineProof {
            let authority = self.authority();
            let _ = emits.send(Emt::ControlAuthorityChanged(authority.clone()));
            let _ = emits.send(Emt::ZoneSyncChanged(lianyin_share::structs::emit::ZoneSyncChangedMsg {
                snapshot: self.sync(),
            }));
            let mut seed = self.player();
            seed.control_authority_publication_revision = Some(authority.publication_revision);
            seed.zone_sync_snapshot_version = Some(self.sync_version);
            let _ = emits.send(Emt::PlayerStateChanged(seed));
            self.emit_shared(emits);
            lianyin_share::structs::emit::PlaybackBaselineProof::LocalExact {
                publication_revision: authority.publication_revision,
                control_authority_revision: authority.control_authority_revision,
                snapshot_version: self.sync_version,
            }
        }

        fn emit_player(&mut self, emits: &tokio::sync::mpsc::UnboundedSender<Emt>) {
            let _ = emits.send(Emt::PlayerStateChanged(self.player()));
            self.emit_shared(emits);
        }

        fn step_track(&mut self, forward: bool) {
            let count = self
                .queue_items(self.playing_queue.as_deref().unwrap_or("queue-a"))
                .len();
            if count == 0 {
                return;
            }
            self.current_track = (self.current_track + if forward { 1 } else { count - 1 }) % count;
            self.input_id += 1;
            self.position_ms = 0;
        }

        fn queue_items(&self, queue: &str) -> &[PlaylistTrackEntry] {
            if queue == "queue-b" {
                &self.queue_b_tracks
            } else {
                &self.tracks
            }
        }

        fn queue_items_mut(&mut self, queue: &str) -> &mut Vec<PlaylistTrackEntry> {
            if queue == "queue-b" {
                &mut self.queue_b_tracks
            } else {
                &mut self.tracks
            }
        }

        fn select_entry(&mut self, queue: String, entry: MusicListEntryId) -> anyhow::Result<()> {
            let index = self
                .queue_items(&queue)
                .iter()
                .position(|item| item.entry_id == entry)
                .ok_or_else(|| anyhow::anyhow!("Synthetic entry not found"))?;
            self.playing_queue = Some(queue.clone());
            self.current_track = index;
            self.input_id += 1;
            self.position_ms = 0;
            eprintln!("fixture_queue_select={queue}:{entry}");
            Ok(())
        }

        fn queue_receipt(&self, target: ZoneTarget, queue: String) -> ZoneQueueEditOutcome {
            ZoneQueueEditOutcome {
                source_sharing: None,
                issues: vec![],
                superseded_zones: vec![],
                receipt: ZoneQueueEditReceipt {
                    queue: ZoneQueueRef {
                        target,
                        queue_id: queue.clone(),
                    },
                    operation_id: fixture_edit_id(),
                    result: Ok(ZoneQueueEditCommit {
                        inserted_entries: vec![],
                        version: Some(self.queue_version(&queue)),
                        changed: true,
                    }),
                },
            }
        }

        fn edit_queue(&mut self, queue: &str, edit: impl FnOnce(&mut Vec<PlaylistTrackEntry>)) {
            let current = self
                .playing_queue
                .as_deref()
                .filter(|playing| *playing == queue)
                .and_then(|_| self.queue_items(queue).get(self.current_track))
                .map(|item| item.entry_id.clone());
            edit(self.queue_items_mut(queue));
            self.order_epoch += 1;
            if let Some(current) = current {
                self.current_track = self
                    .queue_items(queue)
                    .iter()
                    .position(|item| item.entry_id == current)
                    .unwrap_or_else(|| self.current_track.min(self.queue_items(queue).len().saturating_sub(1)));
                if self.queue_items(queue).is_empty() {
                    self.playing_queue = None;
                }
            }
            let count = self.queue_items(queue).len() as i64;
            if let Some(meta) = self.queues.iter_mut().find(|meta| meta.id == queue) {
                meta.music_count = count;
            }
        }

        fn order(&self, queue: &str) -> QueueWorkingOrderSummary {
            QueueWorkingOrderSummary {
                queue_id: queue.into(),
                current_epoch: Some(self.order_epoch),
                origin: Some(WorkingOrderOrigin::BaselineMirrored),
                baseline_revision: 1,
                ..Default::default()
            }
        }

        fn queue_state(&self, queue: &str) -> QueuePlaybackState {
            QueuePlaybackState {
                queue_id: queue.into(),
                order_mode: self.order_mode,
                current_entry_id: (self.playing_queue.as_deref() == Some(queue))
                    .then(|| {
                        self.queue_items(queue)
                            .get(self.current_track)
                            .map(|item| item.entry_id.clone())
                    })
                    .flatten(),
                ..Default::default()
            }
        }

        fn player(&self) -> PlayerState {
            // This is a live publication. Bootstrap-only stamps belong to
            // a separately bound seed, not the real-time player stream.
            use lianyin_share::structs::player_state::{PlaybackBackgroundIdentity, PlaybackSourceProjection};
            let idle_case = fixture_profile().as_deref() == Some("player-idle");
            let Some(queue) = self.playing_queue.as_deref() else {
                let mut state = PlayerState::new()
                    .with_zone_id(self.zone_id().into())
                    .with_control_authority_revision(1)
                    .with_playback_state(PlaybackState::Stopped);
                if idle_case {
                    state.playback_source = Some(PlaybackSourceProjection {
                        background: PlaybackBackgroundIdentity::Idle,
                        can_seek: false,
                        live_program: None,
                    });
                }
                return state;
            };
            let track = &self.queue_items(queue)[self.current_track];
            let total_ms = self
                .ordinary_reference
                .as_ref()
                .filter(|reference| queue == "queue-a" && self.current_track == reference.initial_track)
                .and_then(|reference| reference.initial_playback_duration_ms)
                .unwrap_or(u64::from(track.music.duration_ms));
            let mut state = PlayerState::new()
                .with_zone_id(self.zone_id().into())
                .with_control_authority_revision(1)
                .with_music_list_id(queue.into())
                .with_loop_mode(self.loop_mode)
                .with_playback_order_mode(self.order_mode)
                .with_active_working_order(self.order(queue))
                .with_active_queue_playback_state(self.queue_state(queue))
                .with_playback_state(if self.paused {
                    PlaybackState::Paused
                } else {
                    PlaybackState::Playing
                })
                .with_playback_position(lianyin_share::structs::player_state::PlaybackPosition {
                    current_ms: self.position_ms,
                    total_ms,
                    ..Default::default()
                })
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: track.entry_id.clone(),
                })
                .with_music(&track.music);
            state.playback_input_id = Some(self.input_id);
            if let Some(reference) = &self.connection_reference {
                reference.project_input(&self.target(), &mut state);
            }
            if let Some(profile @ ("path-local" | "path-pcm" | "path-paused")) = fixture_profile().as_deref()
                && track.live_source.is_none()
            {
                let mp3 = profile == "path-pcm" || self.path_overlay();
                state.source_format = Some(AudioPathSource {
                    codec: Some(if mp3 { "mp3" } else { "flac" }.into()),
                    rate_hz: if mp3 { 44_100 } else { 48_000 },
                    channels: 2,
                    bits_per_sample: None,
                });
                if !self.paused && !self.attached_outputs.is_empty() {
                    state.precise_progress = Some(PrecisePlaybackProgress {
                        execution_id: uuid::Uuid::from_u128(self.input_id.into()),
                        advancing: true,
                    });
                }
            }
            if track.live_source.is_some() {
                state.playback_source = Some(PlaybackSourceProjection {
                    background: PlaybackBackgroundIdentity::Queue,
                    can_seek: false,
                    live_program: None,
                });
            }
            state.volume = Some(self.volume);
            if idle_case {
                state.playback_source = Some(PlaybackSourceProjection {
                    background: PlaybackBackgroundIdentity::Queue,
                    can_seek: true,
                    live_program: None,
                });
            }
            if fixture_profile().as_deref() == Some("source-interrupted") {
                use lianyin_share::structs::{
                    player_state::{
                        PlaybackControlAction, PlaybackControlProjection, SourceFailureNotice,
                        SourceFailureNoticeScope, SourceFailureProjection,
                    },
                    request::{PlaybackSourceCause, PlaybackSourceFailure, PlaybackSourceScope, PlaybackSourceStage},
                };
                state.playback_control = Some(PlaybackControlProjection {
                    next_action: if self.paused {
                        PlaybackControlAction::Play
                    } else {
                        PlaybackControlAction::Pause
                    },
                    waiting_for_playback: false,
                });
                state.source_failure = Some(SourceFailureProjection {
                    notices: self
                        .source_interrupted
                        .then(|| SourceFailureNotice {
                            notice_id: uuid::Uuid::from_u128(51),
                            scope: SourceFailureNoticeScope::CommonSource,
                            failure: PlaybackSourceFailure {
                                stage: PlaybackSourceStage::Read,
                                scope: PlaybackSourceScope::RemoteContentRange,
                                cause: PlaybackSourceCause::TransportConnection,
                            },
                        })
                        .into_iter()
                        .collect(),
                });
            }
            state
        }

        fn queue_version(&self, queue: &str) -> ZoneQueueReadVersion {
            ZoneQueueReadVersion {
                baseline_revision: 1,
                working_order: Some(lianyin_share::structs::playlist_order::QueueWorkingOrderMeta {
                    queue_id: queue.into(),
                    current_epoch: self.order_epoch,
                    authority_revision: 1,
                    origin: WorkingOrderOrigin::BaselineMirrored,
                    current_base_kind: WorkingBaseKind::DefaultBaseline,
                    baseline_revision: 1,
                }),
            }
        }

        fn queue_window(&self, args: GetZoneQueueWindowInvoke) -> GetZoneQueueWindowReturn {
            let tracks = self.queue_items(&args.queue_id);
            let total = tracks.len();
            let (items, has_more) = if let Some(anchor) = &args.after_entry_id {
                let rows = tracks
                    .iter()
                    .position(|track| &track.entry_id == anchor)
                    .map(|index| {
                        tracks[index + 1..]
                            .iter()
                            .chain(&tracks[..index])
                            .take(args.limit as usize)
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let more = rows.len() + 1 < total;
                (rows, more)
            } else {
                let start = (args.offset as usize).min(total);
                let end = (start + args.limit as usize).min(total);
                (tracks[start..end].to_vec(), end < total)
            };
            lianyin_share::structs::zone_control::ZoneQueueWindow {
                sort_field: lianyin_share::structs::music_list::SortField::SortOrder,
                sort_order: Default::default(),
                target: args.target,
                queue_id: args.queue_id.clone(),
                version: self.queue_version(&args.queue_id),
                editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                    guard: PlaylistMoveAuthorityGuard {
                        queue_id: args.queue_id.clone(),
                        working_order_epoch: self.order_epoch,
                        authority_revision: 1,
                        order_mode: self.order_mode,
                        working_state: WorkingOrderAuthorityState::Ready,
                        current_base_kind: WorkingBaseKind::DefaultBaseline,
                        shuffle_base_kind: None,
                    },
                }),
                metadata_revision: 1,
                metadata_epoch: uuid::Uuid::from_u128(1),
                resume_entry_id: if self.ordinary_reference.is_some() {
                    None
                } else {
                    self.queue_state(&args.queue_id).current_entry_id
                },
                items,
                total: total as u64,
                has_more,
            }
        }

        fn like_state(&self, music_id: MusicId) -> MusicLikeState {
            MusicLikeState {
                selection: None,
                requested_music_id: music_id.clone(),
                resolved_music_id: music_id.clone(),
                musiclist_id: if self.ordinary_reference.is_some() {
                    format!("{PREVIEW_HOST}:Favorites")
                } else {
                    "fixture-liked".into()
                },
                musiclist_revision: self.like_revision,
                is_liked: self.liked.contains(&music_id),
            }
        }

        fn save_settings(&self) -> anyhow::Result<()> {
            std::fs::write(&self.config_file, serde_json::to_vec_pretty(&self.settings)?)?;
            eprintln!("fixture_settings_saved={}", self.config_file.display());
            Ok(())
        }

        fn ordinary_catalog_page(&self, args: GetLibraryMusicsInvoke) -> GetLibraryMusicsReturn {
            let GetLibraryMusicsInvoke { query: args, filter } = args;
            use lianyin_share::structs::music_list::{SortField, SortOrder};
            let reference = self
                .ordinary_reference
                .as_ref()
                .expect("ordinary query uses installed catalog");
            let mut items: Vec<_> =
                if args.library_id.is_empty() && args.personal && fixture_profile().as_deref() == Some("credit") {
                    // A single personal track keeps the preview entry reproducible
                    // without changing the catalog or the queue's track indices.
                    vec![self.tracks[reference.initial_track].music.clone()]
                } else if args.library_id.is_empty() {
                    let scope = if args.personal {
                        &reference.personal
                    } else {
                        &reference.collected
                    };
                    scope.iter().map(|&index| self.catalog_tracks[index].clone()).collect()
                } else {
                    reference
                        .libraries
                        .iter()
                        .find(|library| library.id == args.library_id)
                        .map(|library| {
                            library
                                .direct_tracks
                                .iter()
                                .map(|&index| self.catalog_tracks[index].clone())
                                .collect()
                        })
                        .unwrap_or_default()
                };
            if !filter.is_empty() {
                let keyword = filter.to_lowercase();
                items.retain(|item| {
                    [&item.title, &item.artist, &item.album]
                        .into_iter()
                        .any(|field| field.to_lowercase().contains(&keyword))
                });
            }
            // Production uses romanized key, script bucket and script-local key.
            // Use fixed fixture metadata; never special-case Home or request size.
            items.sort_by(|a, b| {
                let order = match args.sort_by {
                    SortField::Artist => reference.compare_text(&a.artist, &b.artist),
                    SortField::Album => reference.compare_text(&a.album, &b.album),
                    SortField::Year => a.year.cmp(&b.year),
                    SortField::Duration => a.duration_ms.cmp(&b.duration_ms),
                    SortField::Genre => reference.compare_text(&a.genre, &b.genre),
                    SortField::DateAdded | SortField::SortOrder => a.id.to_string().cmp(&b.id.to_string()),
                    _ => reference.compare_text(&a.title, &b.title),
                };
                let order = order
                    .then_with(|| reference.compare_text(&a.title, &b.title))
                    .then_with(|| reference.compare_text(&a.artist, &b.artist))
                    .then_with(|| reference.compare_text(&a.album, &b.album))
                    .then_with(|| a.id.to_string().cmp(&b.id.to_string()));
                if args.sort_order == SortOrder::Desc {
                    order.reverse()
                } else {
                    order
                }
            });
            let total = items.len();
            let start = args
                .cursor
                .and_then(|cursor| items.iter().position(|music| music.id == cursor.id))
                .map_or(0, |index| index + 1);
            let end = (start + args.limit as usize).min(total);
            let page = items[start..end].to_vec();
            let next_cursor = if end < total {
                page.last().map(|music| lianyin_share::structs::query::MusicCursor {
                    member_id: None,
                    sort_value: match args.sort_by {
                        SortField::Artist => music.artist.clone(),
                        SortField::Album => music.album.clone(),
                        SortField::Duration => music.duration_ms.to_string(),
                        SortField::Year => music.year.to_string(),
                        _ => music.title.clone(),
                    },
                    id: music.id.clone(),
                })
            } else {
                None
            };
            GetLibraryMusicsReturn {
                items: page,
                total: total as u64,
                has_more: end < total,
                next_cursor,
                ..Default::default()
            }
        }

        fn ordinary_albums(&self, args: GetAlbumsInvoke, prefix: &str) -> GetAlbumsReturn {
            use lianyin_share::structs::{music_list::SortOrder, query::AlbumSortField};
            let reference = self
                .ordinary_reference
                .as_ref()
                .expect("ordinary query uses installed catalog");
            let mut items: Vec<_> = reference
                .albums
                .iter()
                .filter(|album| prefix.is_empty() || album.album.to_lowercase().starts_with(prefix))
                .filter(|album| {
                    args.library_id.is_empty()
                        || reference.libraries.iter().any(|library| {
                            library.id == args.library_id
                                && library.tracks.iter().any(|&index| {
                                    self.catalog_tracks[index].album == album.album
                                        && self.catalog_tracks[index].artist == album.album_artist
                                })
                        })
                })
                .cloned()
                .collect();
            items.sort_by(|a, b| {
                let order = match args.sort_by {
                    AlbumSortField::Artist => reference.compare_text(&a.album_artist, &b.album_artist),
                    AlbumSortField::TrackCount => a.track_count.cmp(&b.track_count),
                    AlbumSortField::Name => reference.compare_text(&a.album, &b.album),
                };
                let order = order
                    .then_with(|| reference.compare_text(&a.album, &b.album))
                    .then_with(|| reference.compare_text(&a.album_artist, &b.album_artist))
                    .then_with(|| a.object_id.cmp(&b.object_id));
                if args.sort_order == SortOrder::Desc {
                    order.reverse()
                } else {
                    order
                }
            });
            let total = items.len() as u64;
            let page = items
                .into_iter()
                .skip(args.offset as usize)
                .take(args.limit as usize)
                .collect();
            GetAlbumsReturn {
                items: page,
                total,
                has_more: (args.offset as u64 + args.limit as u64) < total,
            }
        }

        fn ordinary_artists(&self, args: GetArtistsInvoke) -> GetArtistsReturn {
            use lianyin_share::structs::{music_list::SortOrder, query::ArtistSortField};
            let reference = self
                .ordinary_reference
                .as_ref()
                .expect("ordinary query uses installed catalog");
            let mut items: Vec<_> = reference
                .artists
                .iter()
                .filter(|artist| {
                    args.library_id.is_empty()
                        || reference.libraries.iter().any(|library| {
                            library.id == args.library_id
                                && library
                                    .tracks
                                    .iter()
                                    .any(|&index| self.catalog_tracks[index].artist == artist.artist)
                        })
                })
                .cloned()
                .collect();
            items.sort_by(|a, b| {
                let order = match args.sort_by {
                    ArtistSortField::Name => reference.compare_text(&a.artist, &b.artist),
                    ArtistSortField::TrackCount => a.track_count.cmp(&b.track_count),
                };
                let order = order
                    .then_with(|| reference.compare_text(&a.artist, &b.artist))
                    .then_with(|| a.object_id.cmp(&b.object_id));
                if args.sort_order == SortOrder::Desc {
                    order.reverse()
                } else {
                    order
                }
            });
            let total = items.len() as u64;
            let page = items
                .into_iter()
                .skip(args.offset as usize)
                .take(args.limit as usize)
                .collect();
            GetArtistsReturn {
                items: page,
                total,
                has_more: (args.offset as u64 + args.limit as u64) < total,
            }
        }

        fn catalog_page(
            &self,
            cursor: Option<lianyin_share::structs::query::MusicCursor>,
            limit: u32,
        ) -> GetLibraryMusicsReturn {
            let start = cursor
                .and_then(|cursor| self.catalog_tracks.iter().position(|music| music.id == cursor.id))
                .map_or(0, |index| index + 1);
            let end = (start + limit as usize).min(self.catalog_tracks.len());
            let items = self.catalog_tracks[start..end].to_vec();
            let has_more = end < self.catalog_tracks.len();
            let next_cursor = has_more.then(|| lianyin_share::structs::query::MusicCursor {
                member_id: None,
                sort_value: end.to_string(),
                id: items.last().unwrap().id.clone(),
            });
            GetLibraryMusicsReturn {
                items,
                total: self.catalog_tracks.len() as u64,
                has_more,
                next_cursor,
                ..Default::default()
            }
        }

        fn albums(&self, start: u32, limit: u32) -> GetAlbumsReturn {
            let count = if self.catalog_tracks.is_empty() { 0 } else { 300 };
            let end = (start + limit).min(count);
            GetAlbumsReturn {
                items: (start..end)
                    .map(|i| lianyin_share::structs::query::AlbumInfo {
                        object_id: format!("album-{i}"),
                        album: format!("Fixture album {i:03}"),
                        album_artist: format!("Fixture artist {i:03}"),
                        album_cover_hash: self.grid_covers.get(i as usize).cloned().unwrap_or_default(),
                        track_count: 20,
                        ..Default::default()
                    })
                    .collect(),
                total: count as u64,
                has_more: end < count,
            }
        }

        fn artists(&self, start: u32, limit: u32) -> GetArtistsReturn {
            let count = if self.catalog_tracks.is_empty() { 0 } else { 300 };
            let end = (start + limit).min(count);
            GetArtistsReturn {
                items: (start..end)
                    .map(|i| lianyin_share::structs::query::ArtistInfo {
                        object_id: format!("artist-{i}"),
                        artist: format!("Fixture artist {i:03}"),
                        album_count: 12,
                        track_count: 20,
                        ..Default::default()
                    })
                    .collect(),
                total: count as u64,
                has_more: end < count,
            }
        }

        fn workspace(&self) -> ZoneWorkspaceSnapshot {
            ZoneWorkspaceSnapshot {
                revision: 0,
                zone_id: self.zone_id().into(),
                queues: self.queues.clone(),
                current_queue_id: self
                    .queues
                    .iter()
                    .find(|q| q.id == self.current_queue)
                    .map(|q| q.id.clone()),
                working_order: (!self.current_queue.is_empty()).then(|| self.order(&self.current_queue)),
                queue_playback_state: (!self.current_queue.is_empty()).then(|| self.queue_state(&self.current_queue)),
                resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            }
        }

        fn handle(&mut self, invoke: Ivk, emits: &tokio::sync::mpsc::UnboundedSender<Emt>) {
            match invoke {
                Ivk::Sequenced { request, .. } => self.handle(*request, emits),
                Ivk::SetZoneViewInterests(reply, mut views) if self.player_preview => {
                    views.normalize();
                    if self.views.as_ref().is_none_or(|old| views.generation > old.generation) {
                        if self.observation_generation > 0 {
                            self.observation_generation += 1;
                            let _ = emits.send(Emt::ZoneSharedObservationChanged(ZoneSharedObservationMsg {
                                target: self.target(),
                                generation: self.observation_generation,
                                update: ZoneSharedObservationUpdate::ScopeChanged,
                            }));
                        }
                        self.views = Some(views);
                        self.emit_shared(emits);
                    }
                    let _ = reply.send(Ok(()));
                }
                Ivk::GetZonePlaybackSnapshot(reply, args) if self.connection_reference.is_some() => {
                    let reference = self.connection_reference.as_ref().unwrap();
                    let result = reference
                        .snapshot(&args.target, self.shared_snapshot(), &self.catalog_tracks)
                        .filter(|_| reference.is_reachable(&args.target))
                        .ok_or_else(|| anyhow::anyhow!("synthetic Zone is unavailable"));
                    if reference.is_preparing(&args.target) {
                        // Let the other destinations settle while this synthetic host is still preparing.
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                            let _ = reply.send(result);
                        });
                    } else {
                        let _ = reply.send(result);
                    }
                }
                Ivk::GetZonePlaybackSnapshot(reply, args) if self.player_preview => {
                    let _ = reply.send(if args.target == self.target() {
                        Ok(self.shared_snapshot())
                    } else {
                        Err(anyhow::anyhow!("missing synthetic Zone"))
                    });
                }
                Ivk::GetZoneMemberDetails(reply, args) if self.connection_reference.is_some() => {
                    let reference = self.connection_reference.as_ref().unwrap();
                    let result = reference
                        .details(&args.target)
                        .filter(|_| reference.is_reachable(&args.target))
                        .ok_or_else(|| anyhow::anyhow!("synthetic Zone details are unavailable"));
                    let _ = reply.send(result);
                }
                Ivk::GetZoneMemberDetails(reply, args) if self.player_preview => {
                    let _ = reply.send(if args.target == self.target() {
                        Ok(ZoneMemberDetails {
                            target: self.target(),
                            revision: self.shared_revision,
                            info: self.zone(),
                            output_levels: Default::default(),
                            output_channels: self.output_channels.clone(),
                            output_device_names: self.zone().output_device_names,
                            members: self.members(),
                            joins: vec![],
                        })
                    } else {
                        Err(anyhow::anyhow!("missing synthetic Zone"))
                    });
                }
                Ivk::GetJoinedZones(reply) if self.player_preview => {
                    let _ = reply.send(Ok(self
                        .connection_reference
                        .as_ref()
                        .map(|reference| reference.joined())
                        .unwrap_or_default()));
                }
                Ivk::GetPendingZoneJoins(reply) if self.player_preview => {
                    let _ = reply.send(Ok(self
                        .connection_reference
                        .as_ref()
                        .map(|reference| reference.pending_joins())
                        .unwrap_or_default()));
                }
                Ivk::GetZoneSyncSnapshot(reply, args) if self.connection_reference.is_some() => {
                    let reference = self.connection_reference.as_ref().unwrap();
                    let result = reference
                        .all_targets()
                        .iter()
                        .find(|target| target.zone_id == args.zone_id)
                        .and_then(|target| reference.sync(target))
                        .ok_or_else(|| anyhow::anyhow!("missing synthetic Zone"));
                    let _ = reply.send(result);
                }
                Ivk::GetZoneSyncSnapshot(reply, args) if self.player_preview => {
                    let _ = reply.send(if args.zone_id == self.zone_id() {
                        Ok(self.sync())
                    } else {
                        Err(anyhow::anyhow!("missing synthetic Zone"))
                    });
                }
                Ivk::SetCurrentZone(reply, args) if self.player_preview => {
                    if args.target == self.target() {
                        let _ = emits.send(Emt::ControlAuthorityChanged(self.authority()));
                        self.emit_player(emits);
                        let _ = reply.send(Ok(()));
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("missing synthetic Zone")));
                    }
                }
                Ivk::SetZoneVolume(reply, args) if self.player_preview => {
                    if args.guard.target == self.target() {
                        self.volume = args.volume.clamp(0., 1.);
                        eprintln!("fixture_zone_volume={}", self.volume);
                        self.emit_player(emits);
                        let _ = reply.send(Ok(PlaybackReceipt::Handled {
                            zone_id: self.zone_id().into(),
                        }));
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("missing synthetic Zone")));
                    }
                }
                Ivk::ZonePopupSetVolume(reply, args) if self.player_preview => {
                    if args.zone_id == self.zone_id() {
                        self.volume = args.volume.clamp(0., 1.);
                        eprintln!("fixture_zone_volume={}", self.volume);
                        self.emit_player(emits);
                        let _ = reply.send(Ok(PlaybackReceipt::Handled {
                            zone_id: self.zone_id().into(),
                        }));
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("missing synthetic Zone")));
                    }
                }
                Ivk::ZonePopupPlayPause(reply, args) if self.player_preview && args.zone_id == self.zone_id() => {
                    self.paused = !self.paused;
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::ZonePopupNextMusic(reply, args) if self.player_preview && args.zone_id == self.zone_id() => {
                    self.step_track(true);
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::ZonePopupPrevMusic(reply, args) if self.player_preview && args.zone_id == self.zone_id() => {
                    self.step_track(false);
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::DeleteZone(reply, args) if self.player_preview => {
                    if args.zone_id == PREVIEW_ZONE && !self.preview_room_deleted {
                        self.preview_room_deleted = true;
                        self.attached_outputs.clear();
                        self.sync_version += 1;
                        let _ = emits.send(Emt::ZoneListChanged(vec![self.zone()]));
                        let _ = emits.send(Emt::ControlAuthorityChanged(self.authority()));
                        let _ = reply.send(Ok(()));
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("missing synthetic Zone")));
                    }
                }
                Ivk::AddDeviceToZone(reply, args) if self.player_preview => {
                    if args.zone_id == self.zone_id() && self.outputs().iter().any(|device| device.id == args.device_id)
                    {
                        if !self.attached_outputs.contains(&args.device_id) {
                            self.attached_outputs.push(args.device_id.clone());
                            self.sync_version += 1;
                        }
                        eprintln!("fixture_output_added={}", args.device_id);
                        let _ = reply.send(Ok(
                            lianyin_share::structs::zone_control::ZoneOutputJoinOutcome::Attached,
                        ));
                        self.emit_shared(emits);
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("missing synthetic Zone/output")));
                    }
                }
                Ivk::RemoveDeviceFromZone(reply, args) if self.player_preview => {
                    if args.zone_id == self.zone_id() {
                        self.attached_outputs.retain(|device| device != &args.device_id);
                        self.sync_version += 1;
                        eprintln!("fixture_output_removed={}", args.device_id);
                        let _ = reply.send(Ok(()));
                        self.emit_shared(emits);
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("missing synthetic Zone")));
                    }
                }
                Ivk::SetZoneClientCapabilities(reply, args) if self.player_preview => {
                    if args.target == self.target()
                        && args.client_endpoint_id.to_string() == PREVIEW_PEER
                        && args.membership_id == uuid::Uuid::from_u128(7)
                    {
                        self.member_capabilities = args.capabilities;
                        eprintln!("fixture_member_capabilities={:?}", args.capabilities);
                        let _ = reply.send(Ok(()));
                        self.emit_shared(emits);
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("missing synthetic membership")));
                    }
                }
                Ivk::SetZonePreference(reply, args) if self.player_preview => {
                    use lianyin_share::structs::player_state::ZonePreference;
                    match args.preference {
                        ZonePreference::Transport(value) => self.transport_preference = value,
                        ZonePreference::Source(value) => self.source_preference = value,
                        ZonePreference::Channels(changes) => {
                            if std::mem::take(&mut self.channel_save_failure_once) {
                                tokio::spawn(async move {
                                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                                    let _ = reply.send(Err(anyhow::anyhow!("fixture rejected channel save")));
                                });
                                return;
                            }
                            lianyin_share::structs::player_state::apply_channel_changes(
                                &mut self.output_channels,
                                &changes,
                            );
                        }
                    }
                    self.sync_version += 1;
                    let _ = emits.send(Emt::ControlAuthorityChanged(self.authority()));
                    let _ = emits.send(Emt::ZoneSyncChanged(lianyin_share::structs::emit::ZoneSyncChangedMsg {
                        snapshot: self.sync(),
                    }));
                    self.emit_player(emits);
                    let _ = reply.send(Ok(SetZonePreferenceOutcome::Accepted {
                        snapshot: self.sync(),
                        issues: vec![],
                    }));
                }
                Ivk::GetZoneQueueWindow(reply, args) => {
                    let _ = reply.send(Ok(self.queue_window(args)));
                }
                Ivk::LocalAudioReceiver(reply, args) => {
                    let receiver = self
                        .connection_reference
                        .as_mut()
                        .and_then(|connection| connection.receiver(args));
                    let _ = reply.send(Ok(receiver));
                }
                Ivk::GetZoneAudioInputs(reply, args) => {
                    let target = ZoneTarget {
                        host_endpoint_id: self.target().host_endpoint_id,
                        zone_id: args.zone_id,
                    };
                    let inputs = match &self.connection_reference {
                        Some(connection) if connection.input_target() == Some(&target) => connection.inputs.clone(),
                        _ => lianyin_share::structs::audio_input::ZoneAudioInputs {
                            zone_id: target.zone_id,
                            revision: 1,
                            ..Default::default()
                        },
                    };
                    let _ = reply.send(Ok(inputs));
                }
                Ivk::EnsureInputCover(reply, _) if self.connection_reference.is_some() => {
                    let _ = reply.send(Ok(()));
                }
                Ivk::StopAudioInput(reply, args) if let Some(connection) = &mut self.connection_reference => {
                    let local = connection.local_id.parse().expect("validated fixture endpoint");
                    let target = ZoneTarget {
                        host_endpoint_id: args.host.unwrap_or(local),
                        zone_id: args.zone_id,
                    };
                    let hosted = target.host_endpoint_id == local;
                    let inputs = &mut connection.inputs;
                    let removed = inputs.overlay.take_if(|overlay| {
                        (hosted || connection.can_stop_overlay)
                            && overlay.id == args.id
                            && overlay.target.as_ref() == Some(&target)
                    });
                    if removed.is_some() {
                        inputs.revision += 1;
                        if hosted {
                            let _ = emits.send(Emt::AudioInputsChanged(inputs.clone()));
                        } else {
                            self.emit_shared(emits);
                        }
                    }
                    let _ = reply.send(Ok(removed));
                }
                Ivk::InviteZoneClient(reply, args) if self.connection_reference.is_some() => {
                    let _ = reply.send(self.connection_reference.as_mut().unwrap().send_invitation(args));
                }
                Ivk::GetZonePeerPolicy(reply, _) if self.connection_reference.is_some() => {
                    let _ = reply.send(Ok(Default::default()));
                }
                Ivk::GetZoneDirectory(reply, args)
                    if args.endpoint_id.is_none() && self.connection_reference.is_some() =>
                {
                    use lianyin_share::structs::zone_control::{
                        ZONE_SHARING_SCHEMA_VERSION, ZoneDirectory, ZoneSummary,
                    };
                    let reference = self.connection_reference.as_ref().unwrap();
                    let zones = reference
                        .local_zones()
                        .into_iter()
                        .map(|zone| ZoneSummary {
                            target: ZoneTarget {
                                host_endpoint_id: self.target().host_endpoint_id,
                                zone_id: zone.id,
                            },
                            name: zone.name,
                        })
                        .collect();
                    let _ = reply.send(Ok(ZoneDirectory {
                        schema_version: ZONE_SHARING_SCHEMA_VERSION,
                        zones,
                    }));
                }
                Ivk::GetZoneDirectory(reply, _) if self.track_target_pickers.is_some() => {
                    use lianyin_share::structs::zone_control::{
                        ZONE_SHARING_SCHEMA_VERSION, ZoneDirectory, ZoneSummary,
                    };
                    let local = self.target();
                    let fixture = self.track_target_pickers.as_ref().expect("target picker fixture");
                    let zones = fixture
                        .regions
                        .iter()
                        .filter(|region| region.reachable && !region.preparing && region.queue_editable)
                        .map(|region| ZoneSummary {
                            target: if region.id == "local" {
                                local.clone()
                            } else {
                                ZoneTarget {
                                    host_endpoint_id: local.host_endpoint_id,
                                    zone_id: region.id.clone(),
                                }
                            },
                            name: region.name.clone(),
                        })
                        .collect();
                    let _ = reply.send(Ok(ZoneDirectory {
                        schema_version: ZONE_SHARING_SCHEMA_VERSION,
                        zones,
                    }));
                }
                Ivk::GetZoneDirectory(reply, args) if connection_feedback_fixture() => {
                    use lianyin_share::structs::zone_control::{
                        ZONE_SHARING_SCHEMA_VERSION, ZoneDirectory, ZoneSummary,
                    };
                    let result = args
                        .endpoint_id
                        .ok_or_else(|| anyhow::anyhow!("Expected a selected device"))
                        .map(|host_endpoint_id| ZoneDirectory {
                            schema_version: ZONE_SHARING_SCHEMA_VERSION,
                            zones: vec![ZoneSummary {
                                target: ZoneTarget {
                                    host_endpoint_id,
                                    zone_id: "fixture-device-room".into(),
                                },
                                name: "样例设备的播放区域".into(),
                            }],
                        });
                    let _ = reply.send(result);
                }
                Ivk::FixFirewall(reply) if connection_feedback_fixture() => {
                    let _ = reply.send(Ok(lianyin_share::structs::invoke::FixFirewallReturn {
                        status: "added".into(),
                        message: "Synthetic firewall result".into(),
                    }));
                }
                Ivk::GetZoneQueues(reply, args)
                    if self.track_target_pickers.is_some() && args.target != self.target() =>
                {
                    let fixture = self.track_target_pickers.as_ref().expect("target picker fixture");
                    let queues = fixture
                        .queues
                        .iter()
                        .filter(|queue| queue.region_id == args.target.zone_id)
                        .map(|queue| ZoneQueueInfo {
                            id: queue.id.clone(),
                            name: queue.name.clone(),
                        })
                        .collect::<Vec<_>>();
                    let browse_queue_id = queues.first().map(|queue| queue.id.clone());
                    let _ = reply.send(Ok(GetZoneQueuesReturn {
                        directory: ZoneQueues {
                            target: args.target,
                            revision: 1,
                            queues,
                        },
                        browse_queue_id,
                    }));
                }
                Ivk::GetZoneQueues(reply, args) => {
                    let _ = reply.send(Ok(GetZoneQueuesReturn {
                        directory: lianyin_share::structs::zone_control::ZoneQueues {
                            target: args.target,
                            revision: 1,
                            queues: self
                                .queues
                                .iter()
                                .map(|queue| lianyin_share::structs::zone_control::ZoneQueueInfo {
                                    id: queue.id.clone(),
                                    name: queue.name.clone(),
                                })
                                .collect(),
                        },
                        browse_queue_id: Some(self.current_queue.clone()),
                    }));
                }
                Ivk::SetZoneBrowseQueue(reply, args) => {
                    self.current_queue = args.queue_id;
                    eprintln!("fixture_queue_browse={}", self.current_queue);
                    let _ = reply.send(Ok(()));
                }
                Ivk::ControlZonePlayback(reply, args) if self.player_preview => {
                    use lianyin_share::structs::zone_control::ZoneCommand;
                    let result = match args.command {
                        ZoneCommand::SelectEntry { queue_id, entry_id } => self.select_entry(queue_id, entry_id),
                        ZoneCommand::Seek { position_ms, .. } => {
                            self.position_ms = position_ms;
                            Ok(())
                        }
                        ZoneCommand::Play => {
                            self.source_interrupted = false;
                            self.paused = false;
                            Ok(())
                        }
                        ZoneCommand::Pause => {
                            self.paused = true;
                            Ok(())
                        }
                        ZoneCommand::SetVolume { volume, .. } => {
                            self.volume = volume;
                            Ok(())
                        }
                        ZoneCommand::Next => {
                            self.step_track(true);
                            Ok(())
                        }
                        ZoneCommand::Previous => {
                            self.step_track(false);
                            Ok(())
                        }
                        _ => Err(anyhow::anyhow!("Synthetic command not supported")),
                    };
                    let _ = reply.send(result.map(|_| PlaybackReceipt::Handled {
                        zone_id: args.target.zone_id,
                    }));
                    self.emit_player(emits);
                }
                Ivk::MovePlaylistEntry(reply, args) if self.player_preview => {
                    use lianyin_share::structs::playlist_order::PlaylistMoveTarget;
                    eprintln!(
                        "fixture_queue_move={}:{}:{:?}",
                        args.queue_id, args.moved_entry_id, args.target
                    );
                    self.edit_queue(&args.queue_id, |tracks| {
                        let Some(from) = tracks.iter().position(|item| item.entry_id == args.moved_entry_id) else {
                            return;
                        };
                        let item = tracks.remove(from);
                        let to = match args.target {
                            PlaylistMoveTarget::Head => 0,
                            PlaylistMoveTarget::Tail => tracks.len(),
                            PlaylistMoveTarget::Before(ref anchor) => {
                                tracks.iter().position(|item| &item.entry_id == anchor).unwrap()
                            }
                            PlaylistMoveTarget::After(ref anchor) => {
                                tracks.iter().position(|item| &item.entry_id == anchor).unwrap() + 1
                            }
                        };
                        tracks.insert(to, item);
                    });
                    let _ = reply.send(Ok(self.queue_receipt(args.zone_target, args.queue_id)));
                    self.emit_player(emits);
                }
                Ivk::RemovePlaylistTrack(reply, args) if self.player_preview => {
                    eprintln!("fixture_queue_remove={}:{}", args.playlist_id, args.entry_id);
                    self.edit_queue(&args.playlist_id, |tracks| {
                        tracks.retain(|item| item.entry_id != args.entry_id)
                    });
                    let _ = reply.send(Ok(self.queue_receipt(args.zone_target, args.playlist_id)));
                    self.emit_player(emits);
                }
                Ivk::SetPlaybackOrderMode(reply, args) if self.player_preview => {
                    self.order_mode = args.mode;
                    self.order_epoch += 1;
                    self.emit_player(emits);
                    let _ = reply.send(Ok(ZoneQueueEditOutcome {
                        source_sharing: None,
                        issues: vec![],
                        superseded_zones: vec![],
                        receipt: ZoneQueueEditReceipt {
                            queue: ZoneQueueRef {
                                target: args.guard.target,
                                queue_id: args.queue_id.clone(),
                            },
                            operation_id: fixture_edit_id(),
                            result: Ok(ZoneQueueEditCommit {
                                inserted_entries: vec![],
                                version: Some(self.queue_version(&args.queue_id)),
                                changed: true,
                            }),
                        },
                    }));
                }
                Ivk::CyclePlaybackLoopMode(reply, _) if self.player_preview => {
                    self.loop_mode = match self.loop_mode {
                        PlaybackLoopMode::RepeatQueue => PlaybackLoopMode::RepeatOne,
                        PlaybackLoopMode::RepeatOne => PlaybackLoopMode::OneShotQueue,
                        PlaybackLoopMode::OneShotQueue => PlaybackLoopMode::RepeatQueue,
                    };
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::SwitchPlayPauseMusic(reply, _) if self.player_preview => {
                    self.source_interrupted = false;
                    self.paused = !self.paused;
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::SeekMusic(reply, args) if self.player_preview => {
                    self.position_ms = args.position_ms.min(180_000);
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::GetMusicLikeState(reply, args) if self.player_preview => {
                    let _ = reply.send(Ok(GetMusicLikeStateReturn::Available(self.like_state(args.music_id))));
                }
                Ivk::AddSearchMusicToPlaylist(reply, args) if self.track_target_pickers.is_some() => {
                    eprintln!(
                        "fixture_track_queue_target={} position={:?}",
                        args.queue_id, args.position
                    );
                    if std::mem::take(&mut self.reject_queue_target_once) {
                        let _ = reply.send(Err(anyhow::anyhow!("synthetic queue target rejected")));
                    } else {
                        let music = match &args.source {
                            ZoneQueueAddSource::Music { music_id, .. } => {
                                self.catalog_tracks.iter().find(|track| &track.id == music_id).cloned()
                            }
                            ZoneQueueAddSource::Entry { entry } => self
                                .queue_items(&entry.queue_id)
                                .iter()
                                .find(|track| track.entry_id == entry.entry_id)
                                .map(|track| track.music.clone()),
                        };
                        let result = music
                            .filter(|_| {
                                args.zone_target == self.target()
                                    && self.queues.iter().any(|queue| queue.id == args.queue_id)
                            })
                            .ok_or_else(|| anyhow::anyhow!("missing synthetic queue addition"))
                            .map(|music| {
                                self.edit_queue(&args.queue_id, |entries| {
                                    let index = if args.position == QueueInsertPosition::Next {
                                        0
                                    } else {
                                        entries.len()
                                    };
                                    entries.insert(
                                        index,
                                        PlaylistTrackEntry {
                                            live_source: None,
                                            entry_id: MusicListEntryId::new(),
                                            sort_order: index as i64 + 1,
                                            music_id: music.id.clone(),
                                            music,
                                        },
                                    );
                                });
                                self.queue_receipt(args.zone_target, args.queue_id)
                            });
                        let _ = reply.send(result);
                    }
                }
                Ivk::AppendMusiclistEntry(reply, args) if self.track_target_pickers.is_some() => {
                    let music = self
                        .catalog_tracks
                        .iter()
                        .find(|track| track.id == args.music_id)
                        .cloned();
                    let collection = self.ordinary_reference.as_mut().and_then(|fixture| {
                        fixture
                            .collections
                            .iter_mut()
                            .find(|(list, _)| list.id == args.musiclist_id)
                    });
                    let result = music
                        .zip(collection)
                        .ok_or_else(|| anyhow::anyhow!("missing synthetic collection addition"))
                        .map(|(music, (list, entries))| {
                            entries.push(PlaylistTrackEntry {
                                live_source: None,
                                entry_id: MusicListEntryId::new(),
                                sort_order: entries.len() as i64 + 1,
                                music_id: music.id.clone(),
                                music,
                            });
                            list.music_count = entries.len() as i64;
                        });
                    let _ = reply.send(result);
                }
                Ivk::SetMusicLiked(reply, args) if self.player_preview => {
                    let changed = if args.is_liked {
                        self.liked.insert(args.music_id.clone())
                    } else {
                        self.liked.remove(&args.music_id)
                    };
                    self.like_revision += u64::from(changed);
                    let _ = reply.send(Ok(SetMusicLikedReturn::Applied {
                        state: self.like_state(args.music_id),
                        changed,
                    }));
                }
                Ivk::NextMusic(reply, _) if self.player_preview => {
                    let count = self
                        .queue_items(self.playing_queue.as_deref().unwrap_or("queue-a"))
                        .len();
                    self.current_track = (self.current_track + 1) % count;
                    self.input_id += 1;
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::PrevMusic(reply, _) if self.player_preview => {
                    let count = self
                        .queue_items(self.playing_queue.as_deref().unwrap_or("queue-a"))
                        .len();
                    self.current_track = (self.current_track + count - 1) % count;
                    self.input_id += 1;
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::GetMusic(reply, args) if self.player_preview => {
                    let music = args
                        .ids
                        .iter()
                        .filter_map(|id| {
                            self.tracks
                                .iter()
                                .chain(&self.queue_b_tracks)
                                .find(|entry| &entry.music.id == id)
                                .map(|entry| lianyin_share::structs::music::Music {
                                    meta: entry.music.clone(),
                                    ..Default::default()
                                })
                        })
                        .collect();
                    let _ = reply.send(Ok(music));
                }
                Ivk::GetAudioCachePage(reply, args) if self.ordinary_reference.is_some() => {
                    let _ = reply.send(self.reference_cache(args));
                }
                Ivk::GetMusicFileDetail(reply, args)
                    if self.track_file_details
                        || (self.ordinary_reference.is_some()
                            && matches!(args.target, MusicFileDetailTarget::Resource(_))) =>
                {
                    let _ = reply.send(self.reference_file_detail(args.target));
                }
                Ivk::RefreshMusicMetadata(reply, args) if self.track_file_details => {
                    if std::mem::take(&mut self.reject_track_refresh_once) {
                        let _ = reply.send(Err(anyhow::anyhow!("synthetic track metadata refresh failure")));
                    } else {
                        let result = self
                            .reference_file_detail(MusicFileDetailTarget::Resource(args.observation.instance_id))
                            .map(|detail| lianyin_share::structs::invoke::RefreshMusicMetadataReturn {
                                detail,
                                warnings: Vec::new(),
                            });
                        let _ = reply.send(result);
                    }
                }
                Ivk::GetMusicFileDetail(reply, args) if self.player_preview => {
                    let detail = match args.target {
                        MusicFileDetailTarget::Music(id) => self
                            .tracks
                            .iter()
                            .chain(&self.queue_b_tracks)
                            .find(|entry| entry.music.id == id)
                            .map(|entry| MusicFileDetail {
                                positions: vec![],
                                catalog_music_id: id,
                                catalog_music: None,
                                music: lianyin_share::structs::music::Music {
                                    meta: entry.music.clone(),
                                    ..Default::default()
                                },
                                resources: vec![],
                                selected_resource: None,
                            })
                            .ok_or_else(|| anyhow::anyhow!("missing synthetic track")),
                        MusicFileDetailTarget::Resource(_) => Err(anyhow::anyhow!("the fixture has no local files")),
                    };
                    let _ = reply.send(detail);
                }
                Ivk::GetMusicLyrics(reply, args) if self.player_preview => {
                    use lianyin_share::structs::lyrics::*;
                    if std::mem::take(&mut self.lyrics_failure_once) {
                        let _ = reply.send(Err(anyhow::anyhow!("synthetic lyrics read failure")));
                        return;
                    }
                    let mut lyrics = MusicLyrics::empty(args.music_id.clone(), args.music_id.clone());
                    if fixture_profile().as_deref() == Some("lyrics-timed") {
                        use lianyin_media::lyrics::{LyricsCandidate, LyricsCandidateContent, parse_lyrics_candidate};
                        let parsed = parse_lyrics_candidate(LyricsCandidate {
                            content: LyricsCandidateContent::Text(include_str!(
                                "../../media/tests/fixtures/lyrics.ttml"
                            )),
                            source: LyricsSource::SidecarTtml,
                            path_extension: Some("ttml"),
                            embedded_hint: None,
                        });
                        lyrics.status = parsed.status;
                        lyrics.format = parsed.format;
                        lyrics.source = parsed.source;
                        lyrics.parse_status = parsed.parse_status;
                        lyrics.content_hash = parsed.content_hash;
                        lyrics.lines = parsed.lines;
                        let _ = reply.send(Ok(lyrics));
                        return;
                    }
                    if fixture_profile().as_deref() == Some("lyrics-empty") {
                        let _ = reply.send(Ok(lyrics));
                        return;
                    }
                    if let Some(reference) = &self.ordinary_reference
                        && !reference.initial_playback_lyrics.is_empty()
                        && self
                            .tracks
                            .get(reference.initial_track)
                            .is_some_and(|track| track.music.id == args.music_id)
                    {
                        lyrics.status = LyricsStatus::Synced;
                        lyrics.format = LyricsFormat::Lrc;
                        lyrics.parse_status = LyricsParseStatus::Ok;
                        lyrics.content_hash = format!("preview-{}", args.music_id);
                        lyrics.lines.clone_from(&reference.initial_playback_lyrics);
                        let _ = reply.send(Ok(lyrics));
                        return;
                    }
                    let reference: serde_json::Value =
                        serde_json::from_str(include_str!("../workbench-assets/design-system/scene-reference.json"))
                            .unwrap();
                    let title = self
                        .tracks
                        .iter()
                        .chain(&self.queue_b_tracks)
                        .find(|track| track.music.id == args.music_id)
                        .map(|track| track.music.title.as_str());
                    if let Some(preset) = [0, 2]
                        .into_iter()
                        .map(|index| &reference["presets"][index])
                        .find(|preset| preset["title"].as_str() == title && title.is_some())
                    {
                        lyrics.status = LyricsStatus::Synced;
                        lyrics.format = LyricsFormat::Lrc;
                        lyrics.parse_status = LyricsParseStatus::Ok;
                        lyrics.content_hash = format!("preview-{}", args.music_id);
                        lyrics.lines = ["lyric", "nextLyric"]
                            .into_iter()
                            .enumerate()
                            .map(|(i, key)| LyricLine {
                                start_ms: i as u64 * 30_000,
                                end_ms: None,
                                text: preset[key].as_str().unwrap().into(),
                                translation: None,
                                ..Default::default()
                            })
                            .collect();
                    }
                    let _ = reply.send(Ok(lyrics));
                }
                Ivk::SubscribeControlBar(reply) => {
                    self.emit_baseline(emits);
                    let _ = emits.send(Emt::PlaylistsChanged(self.queues.clone()));
                    let _ = reply.send(Ok(()));
                }
                Ivk::RefreshCurrentPlaybackBaseline(reply, args) => {
                    let proof = self.emit_baseline(emits);
                    let _ = emits.send(Emt::PlaybackBaselineRefreshed(
                        lianyin_share::structs::emit::PlaybackBaselineRefreshedMsg {
                            request_id: args.request_id,
                            target: Some(self.target()),
                            proof,
                        },
                    ));
                    let _ = reply.send(Ok(()));
                }
                Ivk::GetControlAuthoritySnapshot(reply) => {
                    let _ = reply.send(Ok(self.authority()));
                }
                Ivk::GetPlayerState(reply, _) => {
                    let _ = reply.send(Ok(self.player()));
                }
                Ivk::GetFrontendSettings(reply) => {
                    let _ = reply.send(Ok(self.settings.clone()));
                }
                Ivk::SetFrontendSettings(reply, args) => {
                    if matches!(args, SetFrontendSettingsInvoke::Theme { .. })
                        && std::env::var("LIANYIN_UI_FIXTURE_FAIL_THEME_SAVE").as_deref() == Ok("1")
                    {
                        let _ = reply.send(Err(anyhow::anyhow!("fixture rejected appearance save")));
                        return;
                    }
                    args.apply_to(&mut self.settings);
                    let _ = reply.send(self.save_settings());
                }
                Ivk::SetAppearancePreferences(reply, args) => {
                    let saved = args.normalized();
                    self.settings.player = saved.player;
                    self.settings.lyric_font.clone_from(&saved.lyric_font);
                    self.settings.shell_glass = saved.shell_glass;
                    let _ = reply.send(self.save_settings().map(|_| saved));
                }
                Ivk::SetUiScale(reply, args) => {
                    self.settings.ui_scale = args.ui_scale;
                    let _ = reply.send(self.save_settings());
                }
                Ivk::SetFontSelection(reply, args) => {
                    self.settings.font_selection = args.font_selection;
                    let _ = reply.send(self.save_settings());
                }
                Ivk::GetDesktopLoginAutostartStatus(reply) => {
                    let _ = reply.send(Ok(DesktopLoginAutostartStatus {
                        desired_enabled: false,
                        actual_state: DesktopLoginAutostartActualState::Disabled,
                        can_modify: self.ordinary_reference.is_some(),
                    }));
                }
                Ivk::GetBackendSettings(reply) => {
                    let _ = reply.send(Ok(self.backend_settings.clone()));
                }
                Ivk::SetNetworkPreferences(reply, args) => {
                    if args.port.is_some() && std::mem::take(&mut self.reject_port_save_once) {
                        let _ = reply.send(Err(anyhow::anyhow!("fixture rejected listen port save")));
                    } else {
                        args.apply(&mut self.backend_settings);
                        let _ = reply.send(Ok(lianyin_share::structs::invoke::NetworkServicesSettingsStatus::new(
                            &self.backend_settings,
                            lianyin_share::structs::lifecycle::NetworkStatus::Disabled,
                            None,
                        )));
                    }
                }
                Ivk::SetSkipLossyUpscales(reply, args) => {
                    self.backend_settings.skip_lossy_upscales = args.enabled;
                    let _ = reply.send(Ok(args.enabled));
                }
                Ivk::SetAuxiliaryPreference(reply, args) => {
                    if let Some(value) = args.automatic_fetch {
                        self.backend_settings.automatic_auxiliary_fetch = value;
                    }
                    if let Some(value) = args.retain_referenced_covers {
                        self.backend_settings.retain_referenced_covers = value;
                    }
                    let _ = reply.send(Ok(self.backend_settings.clone()));
                }
                Ivk::SetCatalogUpdatePolicy(reply, args) => {
                    if std::env::var("LIANYIN_UI_FIXTURE_FAIL_CATALOG_POLICY_SAVE").as_deref() == Ok("1") {
                        let _ = reply.send(Err(anyhow::anyhow!("fixture rejected catalog policy save")));
                        return;
                    }
                    self.backend_settings.catalog_update_policy = args.policy;
                    let _ = reply.send(Ok(args.policy));
                }
                Ivk::GetCommercialAuthorization(reply) => {
                    let activated = self.ordinary_reference.is_some()
                        && std::env::var("LIANYIN_UI_FIXTURE_ORDINARY_ACCOUNT").as_deref() == Ok("active");
                    let _ = reply.send(Ok(CommercialAuthorizationView {
                        session: if activated {
                            CommercialSessionView::SignedIn
                        } else {
                            CommercialSessionView::SignedOut
                        },
                        access: if activated {
                            CommercialAccessView::Active
                        } else {
                            CommercialAccessView::LocalOnly
                        },
                        tier: if activated {
                            CommercialTierView::Trial
                        } else {
                            CommercialTierView::None
                        },
                        trial_expires_at: activated
                            .then(|| std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_secs() + 14 * 86_400 - 60),
                        current_device_enabled: activated,
                        device_quota: activated.then_some(CommercialDeviceQuotaView { active: 1, limit: 3 }),
                        online_required_for_account_actions: true,
                        has_local_account_scope: activated,
                        primary_action: if activated {
                            CommercialPrimaryAction::OpenAccountCenter
                        } else {
                            CommercialPrimaryAction::SignIn
                        },
                    }));
                }
                Ivk::GetCurrentCommercialLogin(reply) => {
                    let _ = reply.send(Ok(CommercialCurrentLoginState::Idle));
                }
                Ivk::GetZoneControlPlaneSnapshot(reply, _) => {
                    let _ = reply.send(Ok(self.control_plane()));
                }
                Ivk::UpdatePeerNickname(reply, args) if self.connection_reference.is_some() => {
                    let result = self
                        .connection_reference
                        .as_mut()
                        .unwrap()
                        .rename_peer(&args.endpoint_id, args.nickname);
                    let _ = reply.send(result);
                }
                Ivk::GetAssistedActivation(reply) => {
                    let _ = reply.send(Ok(self
                        .connection_reference
                        .as_ref()
                        .map(|sample| sample.assisted_activation.clone())
                        .unwrap_or_default()));
                }
                Ivk::FindDevice(reply, args)
                    if self.connection_reference.is_some()
                        && matches!(&args.target, FindDeviceTarget::Address(address) if address == "not a valid address") =>
                {
                    let _ = reply.send(Ok(Err(FindDeviceFailure::InvalidTarget)));
                }
                Ivk::FindDevice(reply, args)
                    if matches!(
                        fixture_profile().as_deref(),
                        Some("pairing-retry" | "pairing-compare" | "pairing-waiting")
                    ) =>
                {
                    use lianyin_share::structs::invoke::FoundDevice;
                    let found = match args.target {
                        FindDeviceTarget::Endpoint { endpoint_id, .. } => self
                            .connection_reference
                            .as_ref()
                            .into_iter()
                            .flat_map(OrdinaryConnection::clients)
                            .find(|peer| peer.endpoint_id == endpoint_id)
                            .map(FoundDevice::Peer),
                        _ => None,
                    };
                    let _ = reply.send(Ok(found.ok_or(FindDeviceFailure::NotFound)));
                }
                Ivk::InitiatePairing(reply, args)
                    if matches!(
                        fixture_profile().as_deref(),
                        Some("pairing-retry" | "pairing-compare" | "pairing-waiting")
                    ) =>
                {
                    use lianyin_share::structs::{
                        emit::{PairingProgressMsg, PendingRequestsChangedMsg},
                        invoke::{
                            InitiatePairingReturn, PairingComparisonView, PairingFailure, PairingRecovery,
                            PairingStage, PendingCounterpartyDisplay, PendingRequestInfo, PendingRequestKind,
                        },
                    };
                    let sample = self.connection_reference.as_mut().unwrap();
                    let endpoint = args.target_endpoint_id;
                    if std::mem::take(&mut self.pairing_send_failure_once) {
                        let _ = emits.send(Emt::PairingProgress(PairingProgressMsg {
                            endpoint_id: endpoint,
                            operation_id: args.operation_id,
                            session: None,
                            status: PairingStatus::Failed {
                                stage: PairingStage::Request,
                                reason: PairingFailure::Unavailable,
                                recovery: PairingRecovery::Restart,
                            },
                        }));
                        let _ = reply.send(Err(anyhow::anyhow!("synthetic pairing send failure")));
                    } else {
                        let session = PairingSessionRef {
                            request_id: uuid::Uuid::from_u128(71),
                            pairing_session_id: uuid::Uuid::from_u128(72),
                        };
                        sample.pending_requests.push(PendingRequestInfo {
                            request_id: session.request_id,
                            endpoint_id: endpoint.clone(),
                            message: None,
                            elapsed_secs: 0,
                            counterparty_display: PendingCounterpartyDisplay::Resolved {
                                display_name: "平板".into(),
                                device_type: lianyin_share::structs::identity::DeviceType::Mobile,
                            },
                            kind: PendingRequestKind::PairingInitiator {
                                pairing_session_id: session.pairing_session_id,
                                comparison: PairingComparisonView {
                                    code: Some("024164".into()),
                                    status: PairingStatus::CompareCodes,
                                    locally_confirmed: false,
                                },
                            },
                        });
                        let _ = emits.send(Emt::PendingRequestsChanged(PendingRequestsChangedMsg {
                            count: sample.pending_requests.len(),
                        }));
                        let _ = reply.send(Ok(InitiatePairingReturn::Started { session }));
                    }
                }
                Ivk::PrepareAssistedActivationAccount(reply, args)
                    if fixture_profile().as_deref() == Some("assist-temporary-account") =>
                {
                    use lianyin_share::structs::commercial_authorization::{
                        AssistedActivationAccountChoice, AssistedActivationFailure, AssistedActivationPhase,
                    };
                    let view = &mut self.connection_reference.as_mut().unwrap().assisted_activation;
                    let result = match view.incoming.as_mut() {
                        Some(operation)
                            if operation.operation_id == args.operation_id
                                && args.choice == AssistedActivationAccountChoice::TemporaryLogin =>
                        {
                            operation.phase = AssistedActivationPhase::ConfirmAccount;
                            operation.account_ref = Some("synthetic-temporary-account".into());
                            view.revision += 1;
                            let _ = emits.send(Emt::AssistedActivationChanged(view.clone()));
                            Ok(())
                        }
                        _ => Err(AssistedActivationFailure::InvalidRequest),
                    };
                    let _ = reply.send(Ok(result));
                }
                Ivk::DecideAssistedActivation(reply, args) if self.connection_reference.is_some() => {
                    use lianyin_share::structs::commercial_authorization::{
                        AssistedActivationDecision, AssistedActivationPhase,
                    };
                    let view = &mut self.connection_reference.as_mut().unwrap().assisted_activation;
                    let result = (|| {
                        let operation = view
                            .incoming
                            .as_mut()
                            .filter(|operation| operation.operation_id == args.operation_id)
                            .ok_or_else(|| anyhow::anyhow!("fixture assisted activation request not found"))?;
                        let AssistedActivationDecision::Confirm { account_ref } = args.decision else {
                            anyhow::bail!("fixture expects confirmation");
                        };
                        anyhow::ensure!(
                            operation.phase == AssistedActivationPhase::ConfirmAccount
                                && operation.account_ref.as_deref() == Some(account_ref.as_str()),
                            "fixture assisted activation account changed"
                        );
                        operation.phase = AssistedActivationPhase::CredentialSent;
                        operation.account_ref = None;
                        view.revision += 1;
                        let _ = emits.send(Emt::AssistedActivationChanged(view.clone()));
                        Ok(Ok(()))
                    })();
                    let _ = reply.send(result);
                }
                Ivk::GetPairingStatus(reply, args) if self.connection_reference.is_some() => {
                    let sample = self.connection_reference.as_mut().unwrap();
                    let status = sample
                        .pairing_request(&args.endpoint_id, args.session)
                        .map(|comparison| comparison.status);
                    let _ = reply.send(Ok(status));
                }
                Ivk::ConfirmPairing(reply, args) if self.connection_reference.is_some() => {
                    let sample = self.connection_reference.as_mut().unwrap();
                    let result = sample
                        .pairing_request(&args.endpoint_id, args.session)
                        .filter(|comparison| comparison.code.is_some())
                        .map(|comparison| {
                            comparison.locally_confirmed = true;
                            comparison.status = PairingStatus::WaitingForPeer;
                        })
                        .ok_or_else(|| anyhow::anyhow!("fixture pairing is not ready"));
                    if result.is_ok() {
                        let _ = emits.send(Emt::PendingRequestsChanged(
                            lianyin_share::structs::emit::PendingRequestsChangedMsg {
                                count: sample.pending_requests.len(),
                            },
                        ));
                    }
                    let _ = reply.send(result);
                }
                Ivk::ContinuePairing(reply, args) if self.connection_reference.is_some() => {
                    let sample = self.connection_reference.as_mut().unwrap();
                    let result = sample
                        .pairing_request(&args.endpoint_id, args.session)
                        .map(|_| args.session)
                        .ok_or_else(|| anyhow::anyhow!("fixture pairing is not current"));
                    let _ = reply.send(result);
                }
                Ivk::GetPendingRequests(reply) => {
                    let result = self.connection_reference.as_mut().map_or_else(
                        || Ok(Vec::new()),
                        |sample| {
                            anyhow::ensure!(
                                sample.pending_read_results.pop_front().unwrap_or(true),
                                "synthetic pending read failure"
                            );
                            Ok(sample.pending_requests.clone())
                        },
                    );
                    let _ = reply.send(result.map(|requests| GetPendingRequestsReturn { requests }));
                }
                Ivk::ListPendingHwOccupyClaims(reply) => {
                    let _ = reply.send(Ok(self
                        .connection_reference
                        .as_ref()
                        .map(|reference| reference.claims())
                        .unwrap_or_default()));
                }
                Ivk::GetIrohRelayStatus(reply) if self.connection_reference.is_some() => {
                    let _ = reply.send(Ok(lianyin_share::structs::invoke::IrohRelayStatus::Connected));
                }
                Ivk::GetLocalRootLibraryScanSnapshots(reply) => {
                    let snapshots = self
                        .libraries
                        .iter()
                        .filter(|library| library.parent_id.is_none())
                        .map(|library| fixture_scan_snapshot(library, self.ordinary_reference.as_ref()))
                        .collect();
                    let _ = reply.send(Ok(snapshots));
                }
                Ivk::GetRootScanStatus(reply, args) => {
                    let status = self
                        .libraries
                        .iter()
                        .find(|library| library.meta.id == args.library_id)
                        .map(|library| RootScanStatus {
                            snapshot: fixture_scan_snapshot(library, self.ordinary_reference.as_ref()),
                            activity: self.root_scan_activities.get(&args.library_id).cloned(),
                        })
                        .ok_or_else(|| anyhow::anyhow!("fixture library disappeared"));
                    let _ = reply.send(status);
                }
                Ivk::RescanLibrary(reply, args) => {
                    if let Some(library) = self.libraries.iter_mut().find(|library| library.meta.id == args.id) {
                        library.private.is_scanning = true;
                    }
                    let activity_id = uuid::Uuid::now_v7().to_string();
                    self.root_scan_activities.insert(
                        args.id.clone(),
                        RootScanActivity {
                            activity_id: activity_id.clone(),
                            origin: RootScanOrigin::AcceptedScan,
                            phase: RootScanPhase::Enumerating,
                            scan_stopped: false,
                            scan_failure: None,
                            result: None,
                        },
                    );
                    let _ = reply.send(Ok(LibraryScanSubmission::Local { activity_id }));
                    let _ = emits.send(Emt::RootScanActivityChanged(args.id));
                }
                Ivk::StopRootScan(reply, args) => {
                    let result = if let Some(activity) = self.root_scan_activities.get_mut(&args.library_id)
                        && activity.activity_id == args.activity_id
                        && let Some(library) = self
                            .libraries
                            .iter_mut()
                            .find(|library| library.meta.id == args.library_id)
                    {
                        library.private.is_scanning = false;
                        activity.phase = RootScanPhase::Finished;
                        activity.scan_stopped = true;
                        activity.result = Some(fixture_scan_snapshot(library, self.ordinary_reference.as_ref()));
                        let _ = emits.send(Emt::RootScanActivityChanged(args.library_id));
                        RootScanStopReturn::EnumerationFinished(activity.clone())
                    } else {
                        RootScanStopReturn::Rejected(RootScanStopRejection::ActivityNotFound)
                    };
                    let _ = reply.send(Ok(result));
                }
                Ivk::UpdateLibraryShared(reply, args) => {
                    if let Some(library) = self
                        .libraries
                        .iter_mut()
                        .find(|library| library.meta.id == args.library_id)
                    {
                        library.private.shared = args.shared;
                    }
                    let _ = reply.send(Ok(()));
                }
                Ivk::SetLibraryScanPolicy(reply, args) => {
                    if let Some(library) = self
                        .libraries
                        .iter_mut()
                        .find(|library| library.meta.id == args.library_id)
                    {
                        if let Some(value) = args.basic_mode {
                            library.private.scan_policy.basic_mode = value;
                        }
                        if let Some(value) = args.auto_watch {
                            library.private.scan_policy.auto_watch = value;
                        }
                        let _ = reply.send(Ok(library.private.scan_policy));
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("missing fixture library")));
                    }
                }
                Ivk::GetDiscoveredClients(reply) if self.radio_preview => {
                    use lianyin_share::structs::{identity::PeerRelationViewKind, permission::Permissions};
                    if std::env::var("LIANYIN_UI_FIXTURE_PROFILE").as_deref() == Ok("radio-no-shares") {
                        let _ = reply.send(Ok(vec![]));
                        return;
                    }
                    let devices = [
                        (
                            PREVIEW_PEER,
                            "书房电脑",
                            Permissions::AUDIO_SOURCE_READ | Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL,
                        ),
                        (RADIO_PEER, "客厅设备", Permissions::AUDIO_SOURCE_READ),
                    ]
                    .into_iter()
                    .map(|(id, name, permissions)| {
                        let mut client: DiscoveredClientInfo = serde_json::from_value(serde_json::json!({
                            "endpoint_id": id, "display_name": name, "device_type": "Desktop", "is_reachable": true,
                        }))
                        .unwrap();
                        client.browse_availability = RemoteBrowseAvailability::Ready { publication: 1 };
                        client.relationship_view.facts.kinds = vec![PeerRelationViewKind::BoundDevice];
                        client.relationship_view.facts.effective_remote_permissions = Some(permissions);
                        client
                    })
                    .collect();
                    let _ = reply.send(Ok(devices));
                }
                Ivk::GetDiscoveredClients(reply) if self.connection_reference.is_some() => {
                    let _ = reply.send(Ok(self.connection_reference.as_ref().unwrap().clients()));
                }
                Ivk::GetRemoteOutputDevices(reply, args) if self.connection_reference.is_some() => {
                    let mut groups: std::collections::BTreeMap<String, Vec<AudioDeviceInfoSerializable>> =
                        Default::default();
                    for output in self.connection_reference.as_ref().unwrap().outputs() {
                        if let Some(endpoint) = output.endpoint_id {
                            let id = endpoint.to_string();
                            if args.endpoint_id.as_ref().is_none_or(|filter| filter == &id) {
                                groups.entry(id).or_default().push(output);
                            }
                        }
                    }
                    let _ = reply.send(Ok(groups.into_iter().collect()));
                }
                Ivk::GetDiscoveredClients(reply) => {
                    let _ = reply.send(Ok(if let Some(library) = self.reference_remote_libraries().first() {
                        use lianyin_share::structs::permission::Permissions;
                        let mut client: DiscoveredClientInfo = serde_json::from_value(serde_json::json!({
                            "endpoint_id": PREVIEW_PEER, "display_name": library.path,
                            "device_type": "Desktop", "is_reachable": true,
                        }))
                        .expect("the synthetic library owner DTO is valid");
                        client.browse_availability = RemoteBrowseAvailability::Ready { publication: 1 };
                        client.relationship_view.facts.effective_remote_permissions =
                            Some(Permissions::LIB_READ_META | Permissions::LIB_READ_DETAIL);
                        vec![client]
                    } else if self.player_preview && self.ordinary_reference.is_none() {
                        vec![
                            serde_json::from_value(serde_json::json!({
                                "endpoint_id": PREVIEW_PEER,
                                "display_name": "Fixture phone",
                                "device_type": "Mobile",
                                "is_reachable": true
                            }))
                            .expect("the synthetic client DTO is valid"),
                        ]
                    } else {
                        vec![]
                    }));
                }
                Ivk::GetDiscoveryCandidates(reply) => {
                    let _ = reply.send(Ok(Vec::new()));
                }
                Ivk::GetAllZones(reply) => {
                    let _ = reply.send(Ok(if let Some(reference) = &self.connection_reference {
                        reference.local_zones()
                    } else if self.player_preview {
                        vec![self.zone()]
                    } else {
                        vec![]
                    }));
                }
                Ivk::GetDeviceZoneJoinPolicy(reply, args) if self.connection_reference.is_some() => {
                    let _ = reply.send(Ok(lianyin_share::structs::zone_control::DeviceZoneJoinPolicy {
                        require_zone_membership: args.device_id == "study-speaker",
                        allow_provider_join_zone: false,
                    }));
                }
                Ivk::GetDeviceZoneUsage(reply, args) if self.connection_reference.is_some() => {
                    let reference = self.connection_reference.as_ref().unwrap();
                    let unavailable = args.device_id == "study-speaker"
                        && matches!(args.scope, lianyin_share::structs::invoke::DeviceZoneUsageScope::Local)
                        && std::mem::take(&mut self.output_usage_failure_once);
                    let mut usage = reference.device_usage(&args.device_id, args.scope);
                    usage.unavailable |= unavailable;
                    let _ = reply.send(Ok(usage));
                }
                Ivk::GetOutputDevices(reply) => {
                    let _ = reply.send(Ok(if self.player_preview { self.outputs() } else { vec![] }));
                }
                Ivk::ListPeerAudioSources(reply, args) if self.radio_preview => {
                    use lianyin_share::structs::audio_input::{AudioSourceKind, PublishedAudioSource};
                    let sources = match args.endpoint_id.as_str() {
                        PREVIEW_PEER => vec![PublishedAudioSource {
                            id: uuid::Uuid::from_u128(2),
                            name: "小城电台".into(),
                            kind: AudioSourceKind::Network,
                        }],
                        RADIO_PEER => vec![PublishedAudioSource {
                            id: uuid::Uuid::from_u128(3),
                            name: "夜间爵士电台".into(),
                            kind: AudioSourceKind::Network,
                        }],
                        _ => vec![],
                    };
                    let _ = reply.send(Ok(sources));
                }
                Ivk::PlayAudioSourceQueue(reply, args) if self.radio_preview => {
                    let (index, title, owner) = match args.source {
                        AudioSourceSelection::Saved {
                            endpoint_id: Some(id), ..
                        } if id.to_string() == RADIO_PEER => (1, "夜间爵士电台", Some(id)),
                        AudioSourceSelection::Saved {
                            endpoint_id: Some(id), ..
                        } => (1, "小城电台", Some(id)),
                        _ => (1, "示例电台", None),
                    };
                    let row = &mut self.tracks[index];
                    row.live_source = Some(QueueLiveSource { owner });
                    row.music.title = title.into();
                    row.music.artist.clear();
                    row.music.album.clear();
                    row.music.duration_ms = 0;
                    row.music.cover_hash.clear();
                    self.current_track = index;
                    self.paused = false;
                    self.position_ms = 0;
                    self.input_id += 1;
                    eprintln!("fixture_radio_played={title}");
                    self.emit_player(emits);
                    let _ = reply.send(Ok(PlaybackReceipt::Handled {
                        zone_id: self.zone_id().into(),
                    }));
                }
                Ivk::ListAudioSources(reply) => {
                    use lianyin_share::structs::audio_input::{AudioSource, AudioSourceLocation};
                    let profile = std::env::var("LIANYIN_UI_FIXTURE_PROFILE").unwrap_or_default();
                    self.radio_read_attempts += 1;
                    let sources = vec![AudioSource {
                        id: uuid::Uuid::from_u128(1),
                        name: "示例电台".into(),
                        location: AudioSourceLocation::Url {
                            url: "https://example.invalid/radio".into(),
                        },
                        default_zone_id: None,
                        published: profile == "radio-published",
                    }];
                    match profile.as_str() {
                        "radio-empty" => {
                            let _ = reply.send(Ok(vec![]));
                        }
                        "radio-read-error" if self.radio_read_attempts == 1 => {
                            let _ = reply.send(Err(anyhow::anyhow!("fixture audio source read failed")));
                        }
                        "radio-loading" => {
                            tokio::spawn(async move {
                                tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                                let _ = reply.send(Ok(sources));
                            });
                        }
                        _ => {
                            let _ = reply.send(Ok(sources));
                        }
                    }
                }
                Ivk::GetPlaylistsMeta(reply) => {
                    let _ = reply.send(Ok(self.queues.clone()));
                }
                Ivk::GetMusiclistsMeta(reply) if self.ordinary_reference.is_some() => {
                    let reference = self.ordinary_reference.as_ref().unwrap();
                    let _ = reply.send(Ok(reference
                        .collections
                        .iter()
                        .map(
                            |(list, entries)| lianyin_share::structs::musiclist_display::MusicListDisplayMeta {
                                music_list: list.clone(),
                                resolved_cover_hash: entries
                                    .first()
                                    .map(|entry| entry.music.cover_hash.clone())
                                    .unwrap_or_default(),
                                ..Default::default()
                            },
                        )
                        .collect()));
                }
                Ivk::GetMusiclistsMeta(reply) => {
                    let _ = reply.send(Ok(vec![
                        lianyin_share::structs::musiclist_display::MusicListDisplayMeta {
                            music_list: fixture_musiclist(),
                            ..Default::default()
                        },
                    ]));
                }
                Ivk::GetMusiclist(reply, args) if self.ordinary_reference.is_some() => {
                    let reference = self.ordinary_reference.as_ref().unwrap();
                    let result = reference
                        .collections
                        .iter()
                        .find(|(list, _)| list.id == args.id)
                        .map(|(list, entries)| GetMusiclistReturn {
                            music_list: list.clone(),
                            music_ids: entries.iter().map(|entry| entry.music_id.clone()).collect(),
                            resolved_cover_hash: entries
                                .first()
                                .map(|entry| entry.music.cover_hash.clone())
                                .unwrap_or_default(),
                            can_delete: list.id != format!("{PREVIEW_HOST}:Favorites"),
                            can_rename: list.id != format!("{PREVIEW_HOST}:Favorites"),
                        })
                        .ok_or_else(|| anyhow::anyhow!("Missing reference collection {}", args.id));
                    let _ = reply.send(result);
                }
                Ivk::GetMusiclist(reply, args) => {
                    let remote = args.id == "fixture-snapshot";
                    let _ = reply.send(Ok(GetMusiclistReturn {
                        music_list: if remote {
                            fixture_remote_musiclist()
                        } else {
                            fixture_musiclist()
                        },
                        music_ids: Vec::new(),
                        resolved_cover_hash: String::new(),
                        can_delete: true,
                        can_rename: true,
                    }));
                }
                Ivk::CreateMusiclistImportDraft(reply, args) => {
                    let _ = reply.send(Ok(import_preview(&args.file_path)));
                }
                Ivk::ScanMusiclistImportDirectory(reply, args) => {
                    let _ = reply.send(Ok(ScanMusiclistImportDirectoryReturn {
                        files: ["Sample.m3u8", "Second.m3u8"]
                            .into_iter()
                            .map(|name| MusiclistImportFile {
                                file_path: format!("{}/{name}", args.directory),
                                relative_path: name.into(),
                            })
                            .collect(),
                        unreadable_paths: Vec::new(),
                    }));
                }
                Ivk::PrepareMusiclistImportFile(reply, args) => {
                    let _ = reply.send(Ok(PrepareMusiclistImportFileReturn::Prepared(import_preview(
                        &args.file_path,
                    ))));
                }
                Ivk::ConfirmMusiclistImportDraft(reply, _) => {
                    let _ = reply.send(Ok(ConfirmMusiclistImportDraftReturn {
                        musiclist: fixture_musiclist(),
                    }));
                }
                Ivk::CancelMusiclistImportDraft(reply, _) => {
                    let _ = reply.send(Ok(()));
                }
                Ivk::GetFavoritedMusiclists(reply) => {
                    let _ = reply.send(Ok(Vec::new()));
                }
                Ivk::GetRemoteSharedLibraries(reply, args) if self.radio_preview => {
                    let content = if args.endpoint_id.as_deref().is_none_or(|id| id == PREVIEW_PEER) {
                        vec![lianyin_share::structs::emit::RemoteEndpointContent {
                            endpoint_id: PREVIEW_PEER.into(),
                            display_name: "书房电脑".into(),
                            items: Ok(vec![fixture_library("remote-root", "共享曲库", None)]),
                        }]
                    } else {
                        vec![]
                    };
                    let _ = reply.send(Ok(content));
                }
                Ivk::GetRemoteSharedLibraries(reply, _) => {
                    // Synthetic IO completes later; normal fixture startup keeps no remotes.
                    let content = if let Some(library) = self.reference_remote_libraries().first() {
                        vec![lianyin_share::structs::emit::RemoteEndpointContent {
                            endpoint_id: PREVIEW_PEER.into(),
                            display_name: library.path.clone(),
                            items: Ok(vec![
                                library.model(self.reference_remote_libraries(), &self.catalog_tracks),
                            ]),
                        }]
                    } else if self.catalog_tracks.is_empty() {
                        Vec::new()
                    } else {
                        vec![lianyin_share::structs::emit::RemoteEndpointContent {
                            endpoint_id: "fixture-peer".into(),
                            display_name: "Fixture desktop".into(),
                            items: Ok(vec![fixture_library("remote-root", "Shared music", None)]),
                        }]
                    };
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let _ = reply.send(Ok(content));
                    });
                }
                Ivk::GetRemoteSharedMusiclists(reply, _) => {
                    let items = if self.catalog_tracks.is_empty() {
                        Vec::new()
                    } else {
                        vec![lianyin_share::structs::emit::RemoteEndpointContent {
                            endpoint_id: "fixture-peer".into(),
                            display_name: "Fixture desktop".into(),
                            items: Ok(vec![lianyin_share::structs::musiclist_display::MusicListDisplayMeta {
                                music_list: MusicList {
                                    id: "remote-collection".into(),
                                    ..fixture_remote_musiclist()
                                },
                                ..Default::default()
                            }]),
                        }]
                    };
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let _ = reply.send(Ok(items));
                    });
                }
                Ivk::MaterializeRemoteMusiclistSnapshot(reply, _) => {
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let _ = reply.send(Ok(MaterializeRemoteMusiclistSnapshotReturn {
                            local_musiclist_id: "fixture-snapshot".into(),
                        }));
                    });
                }
                Ivk::GetRemoteMusiclistDetail(reply, _) => {
                    tokio::spawn(async move {
                        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                        let _ = reply.send(Ok(GetRemoteMusiclistDetailReturn {
                            music_list: fixture_remote_musiclist(),
                            music_ids: Vec::new(),
                            resolved_cover_hash: String::new(),
                            revision_id: "fixture-revision".into(),
                        }));
                    });
                }
                Ivk::GetNetworkAudioRetention(reply) => {
                    let _ = reply.send(Ok(Default::default()));
                }
                Ivk::GetExternalSources(reply) => {
                    let _ = reply.send(Ok(self.external_source.iter().cloned().collect()));
                }
                Ivk::SaveExternalSource(reply, args) if self.has_reference_external_source() => {
                    use lianyin_share::structs::external_source::{ExternalSourceError, ExternalSourceSummary};
                    let result = if args.connection.server_url == "https://example.invalid" {
                        Ok(ExternalSourceSummary {
                            id: "fixture-external-source".into(),
                            name: args.name,
                            kind: args.connection.kind,
                            server_url: args.connection.server_url,
                        })
                    } else {
                        Err(ExternalSourceError::Connection.into())
                    };
                    if let Ok(source) = &result {
                        self.external_source = Some(source.clone());
                    }
                    let _ = reply.send(result);
                }
                Ivk::BrowseExternalSource(reply, args) if self.folder_browser => {
                    use lianyin_share::structs::external_source::{BrowseExternalSourceReturn, ExternalSourceScope};
                    let path = args.path.as_deref().unwrap_or("/");
                    let names: &[&str] = match path {
                        "/" => &["音乐", "专辑"],
                        "/音乐" => &["现场", "单曲"],
                        "/专辑" => &["合辑"],
                        _ => &[],
                    };
                    let result = if args.source_id == "fixture-external-source" {
                        Ok(BrowseExternalSourceReturn {
                            bound_scope_ids: Default::default(),
                            current_path: path.into(),
                            parent_path: path
                                .rsplit_once('/')
                                .filter(|_| path != "/")
                                .map(|(parent, _)| if parent.is_empty() { "/".into() } else { parent.into() }),
                            entries: names
                                .iter()
                                .map(|name| ExternalSourceScope {
                                    id: format!("{}/{}", path.trim_end_matches('/'), name),
                                    name: (*name).into(),
                                })
                                .collect(),
                        })
                    } else {
                        Err(anyhow::anyhow!("unmatched fixture WebDAV source"))
                    };
                    let _ = reply.send(result);
                }
                Ivk::BrowseExternalSource(reply, args) if self.has_reference_external_source() => {
                    use lianyin_share::structs::external_source::{BrowseExternalSourceReturn, ExternalSourceScope};
                    let result = if args.source_id == "fixture-external-source" && args.path.is_none() {
                        Ok(BrowseExternalSourceReturn {
                            bound_scope_ids: Default::default(),
                            current_path: String::new(),
                            parent_path: None,
                            entries: vec![ExternalSourceScope {
                                id: "music".into(),
                                name: "音乐".into(),
                            }],
                        })
                    } else {
                        Err(anyhow::anyhow!("unmatched fixture external source"))
                    };
                    let _ = reply.send(result);
                }
                Ivk::AddExternalLibrary(reply, args) if self.external_choices => {
                    use lianyin_share::structs::external_source::{
                        AddExternalLibraryReturn, ExternalLibraryScope, ExternalLibrarySummary,
                    };
                    let result = if let Some(source) = self.external_source.as_ref().filter(|source| {
                        source.id == args.source_id && args.name == "音乐"
                            && matches!(&args.scope, ExternalLibraryScope::Navidrome { music_folder_id: Some(id) } if id == "music")
                    }) {
                        let library_id = "fixture-external-music".to_owned();
                        let mut library = fixture_library(&library_id, &args.name, None);
                        library.meta.path = format!("{} / {}", source.name, args.name);
                        library.private.external = Some(ExternalLibrarySummary {
                            kind: source.kind, auto_update: args.auto_update, source_id: Some(source.id.clone()),
                        });
                        self.libraries.push(library);
                        Ok(AddExternalLibraryReturn { library_id, update: None, update_start_failed: false })
                    } else {
                        Err(anyhow::anyhow!("unmatched fixture scope"))
                    };
                    let _ = reply.send(result);
                }
                Ivk::UpdateExternalLibraryAuth(reply, args) if self.has_reference_external_source() => {
                    use lianyin_share::structs::external_source::ExternalSourceError;
                    let result = if args.library_id == "demo-navidrome" && args.password == "fixture-repaired" {
                        Ok(())
                    } else {
                        Err(ExternalSourceError::Authentication.into())
                    };
                    let _ = reply.send(result);
                }
                Ivk::GetLibrary(reply, args) => {
                    let libraries = self
                        .libraries
                        .iter()
                        .filter(|library| {
                            args.ids.as_ref().is_none_or(|ids| ids.contains(&library.meta.id))
                                && match &args.parent_filter {
                                    ParentFilter::Any => true,
                                    ParentFilter::Root => library.parent_id.is_none(),
                                    ParentFilter::ChildOf(id) => library.parent_id.as_ref() == Some(id),
                                }
                        })
                        .cloned()
                        .collect();
                    let _ = reply.send(Ok(libraries));
                }
                Ivk::GetRemoteLibrary(reply, args) => {
                    let tree = self.reference_remote_libraries();
                    let (endpoint, libraries) = tree.first().map_or_else(
                        || {
                            (
                                if self.radio_preview {
                                    PREVIEW_PEER
                                } else {
                                    "fixture-peer"
                                },
                                vec![
                                    fixture_library(
                                        "remote-root",
                                        if self.radio_preview {
                                            "共享曲库"
                                        } else {
                                            "Shared music"
                                        },
                                        None,
                                    ),
                                    fixture_library("remote-child", "Shared folder", Some("remote-root")),
                                ],
                            )
                        },
                        |_| {
                            (
                                PREVIEW_PEER,
                                tree.iter()
                                    .map(|library| library.model(tree, &self.catalog_tracks))
                                    .collect(),
                            )
                        },
                    );
                    let libraries = libraries
                        .into_iter()
                        .filter(|library| {
                            args.ids.as_ref().is_none_or(|ids| ids.contains(&library.meta.id))
                                && match &args.parent_filter {
                                    ParentFilter::Any => true,
                                    ParentFilter::Root => library.parent_id.is_none(),
                                    ParentFilter::ChildOf(id) => library.parent_id.as_ref() == Some(id),
                                }
                        })
                        .collect();
                    let _ = reply.send(Ok(vec![(endpoint.into(), libraries)]));
                }
                Ivk::GetRemoteLibraryMusics(reply, args) => {
                    let items = self
                        .reference_remote_libraries()
                        .iter()
                        .find(|library| library.id == args.scope.library_id)
                        .map_or_else(
                            || self.catalog_tracks.clone(),
                            |library| {
                                library
                                    .direct_tracks
                                    .iter()
                                    .map(|&index| self.catalog_tracks[index].clone())
                                    .collect()
                            },
                        );
                    let _ = reply.send(Ok(GetRemoteLibraryMusicsReturn {
                        raw_total_count: items.len() as u64,
                        display_total_count: items.len() as u64,
                        items,
                        fully_loaded: true,
                    }));
                }
                Ivk::InvalidateRemoteLibraryRead(reply, _) => {
                    let _ = reply.send(Ok(()));
                }
                Ivk::FavoriteRemoteLibrary(reply, args) => {
                    use lianyin_share::structs::sharing::{ContentSource, SharedContentMode};
                    let id = format!("favorite-{}", args.library_id);
                    if self.libraries.iter().any(|lib| lib.meta.id == id) {
                        let _ = reply.send(Ok(CatalogLibraryCreated {
                            library_id: id,
                            initial_update: CatalogInitialUpdate::Existing,
                        }));
                    } else {
                        let matched_sample = self.reference_remote_libraries().iter().find(|library| {
                            library.id == args.library_id && fixture_profile().as_deref() == Some("subscription-review")
                        });
                        let name = matched_sample.map(|library| library.name.clone()).unwrap_or_else(|| {
                            if args.library_id == "remote-child" {
                                "Subscribed folder".into()
                            } else {
                                "Subscribed music".into()
                            }
                        });
                        let mut view = reviewing_subscription(&id, &name);
                        if let Some(library) = matched_sample {
                            use lianyin_share::structs::catalog_metadata::*;
                            view.source = CatalogUpdateSource::Peer {
                                endpoint_id: args.endpoint_id.clone(),
                            };
                            view.counts.obtained = library.tracks.len();
                            view.differences = library
                                .tracks
                                .iter()
                                .take(2)
                                .enumerate()
                                .map(|(index, &track)| {
                                    let mut current = CatalogMetadata {
                                        meta: self.catalog_tracks[track].clone(),
                                        ..Default::default()
                                    };
                                    if index == 1 {
                                        current.detail.comment = "手动备注".into();
                                    }
                                    let mut incoming = current.clone();
                                    incoming.detail.comment = format!("来自 {}", library.path);
                                    CatalogMetadataDifference {
                                        music_id: current.meta.id.clone(),
                                        remote_music_id: incoming.meta.id.clone(),
                                        current,
                                        incoming,
                                        known_empty_groups: vec![],
                                        groups: vec![CatalogGroupDifference {
                                            group: MetadataGroup::Comment,
                                            protected: index == 1,
                                        }],
                                    }
                                })
                                .collect();
                        }
                        let mut library = fixture_library(&id, &name, None);
                        library.private.source = Some(ContentSource {
                            origin_endpoint_id: args.endpoint_id,
                            origin_id: args.library_id,
                            origin_display_name: "Fixture desktop".into(),
                            mode: SharedContentMode::Favorited,
                            ..Default::default()
                        });
                        self.libraries.push(library);
                        if std::env::var_os("LIANYIN_UI_FIXTURE_CATALOG_FAILURE").is_some() {
                            use lianyin_share::structs::catalog_metadata::*;
                            view.phase = CatalogUpdatePhase::Finished;
                            view.differences.clear();
                            view.counts.failed = 2;
                            view.failure = Some(CatalogUpdateFailure::FetchFailed);
                            view.failed_scopes.push(CatalogUpdateFailedScope {
                                kind: CatalogUpdateFailedScopeKind::Details,
                                display_name: "Shared folder".into(),
                                count: 2,
                            });
                        }
                        self.catalog_updates.push(view.clone());
                        let _ = emits.send(Emt::CatalogScopeChanged(
                            lianyin_share::structs::emit::CatalogScopeChangedMsg {
                                library_id: Some(id.clone()),
                                ..Default::default()
                            },
                        ));
                        let _ = emits.send(Emt::CatalogUpdateChanged(view.clone()));
                        tokio::spawn(async move {
                            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                            let _ = reply.send(Ok(CatalogLibraryCreated {
                                library_id: id,
                                initial_update: CatalogInitialUpdate::Started(view),
                            }));
                        });
                    }
                }
                Ivk::GetCatalogUpdate(reply, args) => {
                    let _ = reply.send(Ok(self
                        .catalog_updates
                        .iter()
                        .find(|view| view.target == args.target)
                        .cloned()));
                }
                Ivk::ListCatalogUpdates(reply, _) => {
                    let _ = reply.send(Ok(self.catalog_updates.clone()));
                }
                Ivk::StartCatalogUpdate(reply, args) => {
                    use lianyin_share::structs::catalog_metadata::*;
                    let active = self
                        .catalog_updates
                        .iter()
                        .find(|view| {
                            view.target == args.target
                                && matches!(view.phase, CatalogUpdatePhase::Reviewing | CatalogUpdatePhase::Fetching)
                        })
                        .cloned();
                    let view = active.unwrap_or_else(|| {
                        let mut view = reviewing_subscription("", "Shared music");
                        view.target = args.target.clone();
                        view.request_id = args.request_id;
                        view.phase = CatalogUpdatePhase::Fetching;
                        view.counts.obtained = 0;
                        view.differences.clear();
                        view
                    });
                    self.catalog_updates.retain(|old| old.target != view.target);
                    self.catalog_updates.push(view.clone());
                    let _ = emits.send(Emt::CatalogUpdateChanged(view.clone()));
                    let _ = reply.send(Ok(view));
                }
                Ivk::RetryCatalogUpdate(reply, args) => {
                    let old = self
                        .catalog_updates
                        .iter()
                        .find(|view| view.operation_id == args.operation_id)
                        .cloned();
                    if let Some(old) = old {
                        let mut view = reviewing_subscription("", &old.display_name);
                        let failed_details: usize = old
                            .failed_scopes
                            .iter()
                            .filter(|scope| {
                                scope.kind
                                    == lianyin_share::structs::catalog_metadata::CatalogUpdateFailedScopeKind::Details
                            })
                            .map(|scope| scope.count)
                            .sum();
                        view.differences.truncate(failed_details);
                        view.counts.obtained = view.differences.len();
                        view.target = old.target;
                        view.request_id = args.request_id;
                        self.catalog_updates.retain(|current| current.target != view.target);
                        self.catalog_updates.push(view.clone());
                        let _ = emits.send(Emt::CatalogUpdateChanged(view.clone()));
                        let _ = reply.send(Ok(view));
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("expired")));
                    }
                }
                Ivk::DecideCatalogUpdate(reply, args) => {
                    use lianyin_share::structs::catalog_metadata::*;
                    if let Some(view) = self
                        .catalog_updates
                        .iter_mut()
                        .find(|view| view.operation_id == args.operation_id)
                    {
                        for difference in &mut view.differences {
                            difference.groups.retain(|group| {
                                let accept = match &args.decision {
                                    CatalogUpdateDecision::Groups(choices) => choices
                                        .iter()
                                        .find(|choice| {
                                            choice.remote_music_id == difference.remote_music_id
                                                && choice.group == group.group
                                        })
                                        .map(|choice| choice.accept),
                                    CatalogUpdateDecision::AcceptRemaining => Some(!group.protected),
                                    CatalogUpdateDecision::KeepRemaining => Some(false),
                                };
                                let Some(accept) = accept else {
                                    return true;
                                };
                                if accept {
                                    view.counts.accepted_groups += 1;
                                } else if group.protected {
                                    view.counts.protected_groups += 1;
                                } else {
                                    view.counts.kept_groups += 1;
                                }
                                false
                            });
                        }
                        view.differences.retain(|difference| !difference.groups.is_empty());
                        view.revision += 1;
                        if view.differences.is_empty() {
                            view.phase = CatalogUpdatePhase::Finished;
                        }
                        let _ = emits.send(Emt::CatalogUpdateChanged(view.clone()));
                        let _ = reply.send(Ok(view.clone()));
                    } else {
                        let _ = reply.send(Err(anyhow::anyhow!("expired")));
                    }
                }
                Ivk::CancelCatalogUpdate(reply, args) => {
                    let view = self
                        .catalog_updates
                        .iter_mut()
                        .find(|view| view.operation_id == args.operation_id)
                        .map(|view| {
                            view.revision += 1;
                            view.phase = lianyin_share::structs::catalog_metadata::CatalogUpdatePhase::Aborted;
                            view.differences.clear();
                            let _ = emits.send(Emt::CatalogUpdateChanged(view.clone()));
                            view.clone()
                        });
                    let _ = reply.send(Ok(view));
                }
                Ivk::SetCatalogSubscriptionAutoUpdate(reply, args) => {
                    if let lianyin_share::structs::catalog_metadata::CatalogUpdateTarget::Library(id) = args.target {
                        if let Some(library) = self.libraries.iter_mut().find(|library| library.meta.id == id) {
                            if let Some(source) = &mut library.private.source {
                                source.auto_update = args.enabled;
                            }
                            if let Some(source) = &mut library.private.external {
                                source.auto_update = args.enabled;
                            }
                        }
                    }
                    let _ = reply.send(Ok(()));
                }
                Ivk::GetLocalIdentity(reply) => {
                    let _ = reply.send(Ok(lianyin_share::structs::identity::LocalIdentityInfo {
                        public_key: self
                            .connection_reference
                            .as_ref()
                            .map_or(PREVIEW_HOST, |reference| reference.local_id.as_str())
                            .into(),
                        display_name: self
                            .connection_reference
                            .as_ref()
                            .map_or("Fixture desktop", |reference| reference.local_name.as_str())
                            .into(),
                        device_type: lianyin_share::structs::identity::DeviceType::Desktop,
                    }));
                }
                Ivk::GetMusiclistEntries(reply, args) if self.ordinary_reference.is_some() => {
                    let reference = self.ordinary_reference.as_ref().unwrap();
                    let result = reference
                        .collections
                        .iter()
                        .find(|(list, _)| list.id == args.musiclist_id)
                        .map(|(_, entries)| GetMusiclistEntriesReturn {
                            items: entries
                                .iter()
                                .skip(args.offset as usize)
                                .take(args.limit as usize)
                                .cloned()
                                .collect(),
                            total: entries.len() as u64,
                            has_more: (args.offset as usize + args.limit as usize) < entries.len(),
                        })
                        .ok_or_else(|| anyhow::anyhow!("Missing reference collection {}", args.musiclist_id));
                    let _ = reply.send(result);
                }
                Ivk::GetMusiclistEntries(reply, args) => {
                    let items = self
                        .tracks
                        .iter()
                        .skip(args.offset as usize)
                        .take(args.limit as usize)
                        .cloned()
                        .collect();
                    let _ = reply.send(Ok(GetMusiclistEntriesReturn {
                        items,
                        total: self.tracks.len() as u64,
                        has_more: false,
                    }));
                }
                Ivk::GetLibraryMusics(reply, args) if self.ordinary_reference.is_some() => {
                    let _ = reply.send(Ok(self.ordinary_catalog_page(args)));
                }
                Ivk::GetLibraryMusics(reply, args) => {
                    let _ = reply.send(Ok(self.catalog_page(args.query.cursor, args.query.limit)));
                }
                Ivk::SearchMusics(reply, args) if self.ordinary_reference.is_some() => {
                    let reference = self.ordinary_reference.as_ref().unwrap();
                    let items = if args.query.keyword.trim().eq_ignore_ascii_case("wdbm") {
                        reference.search_results.clone()
                    } else {
                        Vec::new()
                    };
                    let total = items.len() as u64;
                    let _ = reply.send(Ok(lianyin_share::structs::query::PaginatedMusics {
                        total,
                        items: items
                            .into_iter()
                            .skip(args.query.offset as usize)
                            .take(args.query.limit as usize)
                            .collect(),
                        has_more: (args.query.offset as u64 + args.query.limit as u64) < total,
                        ..Default::default()
                    }));
                }
                Ivk::SearchAlbums(reply, args) if self.ordinary_reference.is_some() => {
                    let _ = reply.send(Ok(self.ordinary_albums(
                        GetAlbumsInvoke {
                            personal: false,
                            library_id: String::new(),
                            has_file: false,
                            offset: args.offset,
                            limit: args.limit,
                            sort_by: args.sort_by,
                            sort_order: args.sort_order,
                        },
                        &args.keyword.trim().to_lowercase(),
                    )));
                }
                Ivk::GetAlbums(reply, args) if self.ordinary_reference.is_some() => {
                    let albums = if std::env::var_os("LIANYIN_UI_FIXTURE_EMPTY_ALBUMS").is_some() {
                        GetAlbumsReturn {
                            items: vec![],
                            total: 0,
                            has_more: false,
                        }
                    } else {
                        self.ordinary_albums(args, "")
                    };
                    let _ = reply.send(Ok(albums));
                }
                Ivk::GetAlbums(reply, args) => {
                    let _ = reply.send(Ok(self.albums(args.offset, args.limit)));
                }
                Ivk::GetArtists(reply, args) if self.ordinary_reference.is_some() => {
                    let _ = reply.send(Ok(self.ordinary_artists(args)));
                }
                Ivk::GetArtists(reply, args) => {
                    let _ = reply.send(Ok(self.artists(args.offset, args.limit)));
                }
                Ivk::GetAlbumTracks(reply, args) if self.ordinary_reference.is_some() => {
                    let reference = self.ordinary_reference.as_ref().unwrap();
                    let result = reference
                        .albums
                        .iter()
                        .find(|album| {
                            if args.object_id.is_empty() {
                                album.album == args.album && album.album_artist == args.album_artist
                            } else {
                                album.object_id == args.object_id
                            }
                        })
                        .map(|album| {
                            let scope = if args.scope.personal {
                                &reference.personal
                            } else {
                                &reference.collected
                            };
                            let all: Vec<_> = scope
                                .iter()
                                .map(|&index| &self.catalog_tracks[index])
                                .filter(|music| music.album == album.album && music.artist == album.album_artist)
                                .cloned()
                                .collect();
                            let artists: Vec<_> = reference
                                .artists
                                .iter()
                                .filter(|artist| all.iter().any(|music| music.artist == artist.artist))
                                .cloned()
                                .collect();
                            GetAlbumTracksReturn {
                                tracks: all
                                    .iter()
                                    .skip(args.offset as usize)
                                    .take(args.limit as usize)
                                    .cloned()
                                    .collect(),
                                total: all.len() as u64,
                                has_more: (args.offset as usize + args.limit as usize) < all.len(),
                                album: album.clone(),
                                related_total: artists.len() as u64,
                                related_has_more: (args.related_offset as usize + args.related_limit as usize)
                                    < artists.len(),
                                artists: artists
                                    .into_iter()
                                    .skip(args.related_offset as usize)
                                    .take(args.related_limit as usize)
                                    .collect(),
                                ..Default::default()
                            }
                        })
                        .ok_or_else(|| anyhow::anyhow!("Missing reference album {}", args.album));
                    let _ = reply.send(result);
                }
                Ivk::GetAlbumTracks(reply, args) => {
                    let tracks: Vec<_> = self
                        .catalog_tracks
                        .iter()
                        .skip(args.offset as usize)
                        .take(args.limit as usize)
                        .cloned()
                        .collect();
                    let _ = reply.send(Ok(GetAlbumTracksReturn {
                        has_more: args.offset as usize + tracks.len() < self.catalog_tracks.len(),
                        total: self.catalog_tracks.len() as u64,
                        tracks,
                        album: lianyin_share::structs::query::AlbumInfo {
                            album: args.album,
                            album_artist: args.album_artist,
                            ..Default::default()
                        },
                        ..Default::default()
                    }));
                }
                Ivk::GetArtistTracks(reply, args) if self.ordinary_reference.is_some() => {
                    let reference = self.ordinary_reference.as_ref().unwrap();
                    let result = reference
                        .artists
                        .iter()
                        .find(|artist| {
                            if args.object_id.is_empty() {
                                artist.artist == args.artist
                            } else {
                                artist.object_id == args.object_id
                            }
                        })
                        .map(|artist| {
                            let scope = if args.scope.personal {
                                &reference.personal
                            } else {
                                &reference.collected
                            };
                            let all: Vec<_> = scope
                                .iter()
                                .map(|&index| &self.catalog_tracks[index])
                                .filter(|music| music.artist == artist.artist)
                                .cloned()
                                .collect();
                            let albums: Vec<_> = reference
                                .albums
                                .iter()
                                .filter(|album| album.album_artist == artist.artist)
                                .cloned()
                                .map(|mut album| {
                                    album.is_primary_for_artist = Some(true);
                                    album
                                })
                                .collect();
                            GetArtistTracksReturn {
                                tracks: all
                                    .iter()
                                    .skip(args.offset as usize)
                                    .take(args.limit as usize)
                                    .cloned()
                                    .collect(),
                                total: all.len() as u64,
                                has_more: (args.offset as usize + args.limit as usize) < all.len(),
                                total_duration_ms: artist.total_duration_ms,
                                related_total: albums.len() as u64,
                                related_has_more: (args.related_offset as usize + args.related_limit as usize)
                                    < albums.len(),
                                albums: albums
                                    .into_iter()
                                    .skip(args.related_offset as usize)
                                    .take(args.related_limit as usize)
                                    .collect(),
                                ..Default::default()
                            }
                        })
                        .ok_or_else(|| anyhow::anyhow!("Missing reference artist {}", args.artist));
                    let _ = reply.send(result);
                }
                Ivk::GetArtistTracks(reply, args) => {
                    let albums = self.albums(args.related_offset, args.related_limit);
                    let tracks: Vec<_> = self
                        .catalog_tracks
                        .iter()
                        .skip(args.offset as usize)
                        .take(args.limit as usize)
                        .cloned()
                        .collect();
                    let _ = reply.send(Ok(GetArtistTracksReturn {
                        has_more: args.offset as usize + tracks.len() < self.catalog_tracks.len(),
                        total: self.catalog_tracks.len() as u64,
                        tracks,
                        albums: albums.items,
                        related_total: albums.total,
                        related_has_more: albums.has_more,
                        ..Default::default()
                    }));
                }
                Ivk::EnsureCovers(reply, _) => {
                    let _ = reply.send(Ok(()));
                }
                Ivk::AddLibrary(reply, args) => {
                    let result = Library::new(
                        format!("library-{}", self.libraries.len()),
                        std::path::Path::new(&args.folder_path),
                    )
                    .map(|library| {
                        let library_id = library.meta.id.clone();
                        self.libraries.push(library);
                        AddLibraryReturn {
                            msg: "Synthetic library added".into(),
                            library_id,
                            initial_scan: LibraryInitialScan::Started,
                            scan: None,
                        }
                    });
                    let _ = reply.send(result);
                }
                Ivk::GetStorageRoots(reply) if self.folder_browser => {
                    let _ = reply.send(Ok(vec![
                        StorageRoot {
                            name: "主目录".into(),
                            path: "/demo".into(),
                            kind: None,
                        },
                        StorageRoot {
                            name: "根目录".into(),
                            path: "/".into(),
                            kind: None,
                        },
                    ]));
                }
                Ivk::ListDirectory(reply, args) if self.folder_browser => {
                    let names: Vec<String> = match args.path.as_str() {
                        "/" => vec!["demo".into()],
                        "/demo" => ["下载", "文档", "音乐"].map(str::to_owned).to_vec(),
                        "/demo/下载" => (1..=40).map(|number| format!("下载文件夹 {number:02}")).collect(),
                        _ => vec![],
                    };
                    let entries = names
                        .into_iter()
                        .map(|name| FsEntry {
                            path: format!("{}/{}", args.path.trim_end_matches('/'), name),
                            name,
                            is_dir: true,
                            size: 0,
                            modified: 0,
                        })
                        .collect();
                    let parent_path = args
                        .path
                        .rsplit_once('/')
                        .filter(|_| args.path != "/")
                        .map(|(parent, _)| if parent.is_empty() { "/".into() } else { parent.into() });
                    // The large synthetic directory is separately registered to exercise
                    // the notice with a scrolled list. It is not in the reference screenshots.
                    let library_membership = args.check_library_membership.then(|| {
                        args.path == "/demo/下载" || self.libraries.iter().any(|library| library.meta.path == args.path)
                    });
                    let _ = reply.send(Ok(ListDirectoryReturn {
                        current_path: args.path,
                        parent_path,
                        entries,
                        library_membership,
                    }));
                }
                Ivk::GetStorageRoots(reply) => {
                    let _ = reply.send(Ok(vec![StorageRoot {
                        name: "Fixture storage".into(),
                        path: "/fixture".into(),
                        kind: None,
                    }]));
                }
                Ivk::ListDirectory(reply, args) => {
                    let mut entries: Vec<FsEntry> = if args.path == "/fixture" {
                        (0..24)
                            .map(|index| {
                                let name = if index == 0 {
                                    "Music".into()
                                } else {
                                    format!("Folder {index:02}")
                                };
                                FsEntry {
                                    path: format!("/fixture/{name}"),
                                    name,
                                    is_dir: true,
                                    size: 0,
                                    modified: 0,
                                }
                            })
                            .collect()
                    } else {
                        Vec::new()
                    };
                    entries.push(FsEntry {
                        name: "Sample.m3u8".into(),
                        path: format!("{}/Sample.m3u8", args.path),
                        is_dir: false,
                        size: 0,
                        modified: 0,
                    });
                    let _ = reply.send(Ok(ListDirectoryReturn {
                        parent_path: (args.path != "/fixture").then(|| "/fixture".into()),
                        current_path: args.path,
                        entries,
                        library_membership: args.check_library_membership.then_some(false),
                    }));
                }
                Ivk::RenamePlaylist(reply, args) => {
                    if let Some(queue) = self.queues.iter_mut().find(|q| q.id == args.playlist_id) {
                        queue.name = args.name;
                    }
                    let _ = reply.send(Ok(ZoneQueueEditOutcome {
                        source_sharing: None,
                        receipt: ZoneQueueEditReceipt {
                            queue: ZoneQueueRef {
                                target: args.zone_target,
                                queue_id: args.playlist_id,
                            },
                            operation_id: fixture_edit_id(),
                            result: Ok(ZoneQueueEditCommit {
                                inserted_entries: Vec::new(),
                                version: Some(ZoneQueueReadVersion {
                                    baseline_revision: 1,
                                    working_order: None,
                                }),
                                changed: true,
                            }),
                        },
                        issues: vec![],
                        superseded_zones: vec![],
                    }));
                    let _ = emits.send(Emt::PlaylistsChanged(self.queues.clone()));
                }
                Ivk::MoveZoneWorkspaceQueue(reply, args) => {
                    if let Some(index) = self.queues.iter().position(|q| q.id == args.playlist_id) {
                        let queue = self.queues.remove(index);
                        let target = args
                            .before_queue_id
                            .and_then(|id| self.queues.iter().position(|q| q.id == id))
                            .unwrap_or(self.queues.len());
                        self.queues.insert(target, queue);
                    }
                    let _ = reply.send(Ok(workspace_receipt(args.zone_target, args.expected_revision, vec![])));
                    let _ = emits.send(Emt::PlaylistsChanged(self.queues.clone()));
                }
                Ivk::DeletePlaylist(reply, args) => {
                    if self.playing_queue.as_ref() == Some(&args.playlist_id) {
                        self.playing_queue = None;
                    }
                    self.queues.retain(|q| q.id != args.playlist_id);
                    if self.current_queue == args.playlist_id {
                        self.current_queue = self.queues.first().map(|q| q.id.clone()).unwrap_or_default();
                    }
                    let _ = reply.send(Ok(workspace_receipt(
                        args.zone_target,
                        args.expected_revision,
                        vec![args.playlist_id],
                    )));
                    self.emit_player(emits);
                    let _ = emits.send(Emt::PlaylistsChanged(self.queues.clone()));
                }
                Ivk::DeleteOtherZoneQueues(reply, args) => {
                    let deleted = self
                        .queues
                        .iter()
                        .filter(|q| q.id != args.keep_playlist_id)
                        .map(|q| q.id.clone())
                        .collect();
                    if self
                        .playing_queue
                        .as_ref()
                        .is_some_and(|id| id != &args.keep_playlist_id)
                    {
                        self.playing_queue = None;
                    }
                    self.queues.retain(|q| q.id == args.keep_playlist_id);
                    self.current_queue = args.keep_playlist_id;
                    self.emit_player(emits);
                    let _ = reply.send(Ok(workspace_receipt(args.zone_target, args.expected_revision, deleted)));
                    let _ = emits.send(Emt::PlaylistsChanged(self.queues.clone()));
                }
                Ivk::GetZoneWorkspaceSnapshot(reply, _) => {
                    let _ = reply.send(Ok(self.workspace()));
                }
                Ivk::SetZoneWorkspaceCurrentQueue(reply, args) => {
                    self.current_queue = args.playlist_id.clone();
                    let _ = reply.send(Ok(QueueWorkspaceMutationOutcome {
                        zone_id: args.zone_id,
                        queue_id: args.playlist_id,
                        snapshot: None,
                        issues: Vec::new(),
                    }));
                }
                Ivk::GetPlaylist(reply, args) => {
                    let result = self
                        .queues
                        .iter()
                        .find(|queue| queue.id == args.id)
                        .cloned()
                        .map(|music_list| GetPlaylistReturn {
                            music_list,
                            music_ids: self
                                .queue_items(&args.id)
                                .iter()
                                .map(|track| track.music.id.clone())
                                .collect(),
                        })
                        .ok_or_else(|| anyhow::anyhow!("Synthetic queue not found"));
                    let _ = reply.send(result);
                }
                Ivk::GetPlaylistTracks(reply, args) => {
                    let tracks = self.queue_items(&args.playlist_id);
                    let items = tracks
                        .iter()
                        .skip(args.offset as usize)
                        .take(args.limit as usize)
                        .cloned()
                        .collect();
                    let _ = reply.send(Ok(GetPlaylistTracksReturn {
                        items,
                        total: tracks.len() as u64,
                        has_more: (args.offset as usize + args.limit as usize) < tracks.len(),
                        resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                        working_order: Some(self.order(&args.playlist_id)),
                        queue_playback_state: Some(self.queue_state(&args.playlist_id)),
                        editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                            guard: PlaylistMoveAuthorityGuard {
                                queue_id: args.playlist_id,
                                working_order_epoch: self.order_epoch,
                                authority_revision: 1,
                                order_mode: self.order_mode,
                                working_state: WorkingOrderAuthorityState::Ready,
                                current_base_kind: WorkingBaseKind::DefaultBaseline,
                                shuffle_base_kind: None,
                            },
                        }),
                    }));
                }
                Ivk::GetPlaylistTrackIndex(reply, args) => {
                    let _ = reply.send(Ok(GetPlaylistTrackIndexReturn {
                        index: self
                            .queue_items(&args.playlist_id)
                            .iter()
                            .position(|track| track.entry_id == args.entry_id)
                            .map(|index| index as u64),
                        resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                    }));
                }
                Ivk::GetDbStats(reply) => {
                    let cache = if self.ordinary_reference.is_some() {
                        self.reference_cache(GetAudioCachePageInvoke { offset: 0, limit: 0 })
                    } else {
                        Ok(GetAudioCachePageReturn::default())
                    };
                    let _ = reply.send(cache.map(|cache| DbStats {
                        music_count: self.tracks.len() as u64,
                        library_count: self.libraries.len() as u64,
                        music_list_count: self.queues.len() as u64,
                        device_config_count: 0,
                        zone_config_count: 1,
                        loudness_count: 0,
                        cover_cache_size_bytes: 0,
                        audio_cache: AudioCacheStats {
                            files: u64::from(cache.total),
                            bytes: cache.total_bytes,
                        },
                        main_library_audio: Default::default(),
                        main_shared: false,
                        audio_retention: self.backend_settings.audio_retention,
                        skip_lossy_upscales: self.backend_settings.skip_lossy_upscales,
                        automatic_auxiliary_fetch: self.backend_settings.automatic_auxiliary_fetch,
                        retain_referenced_covers: self.backend_settings.retain_referenced_covers,
                        catalog_update_policy: self.backend_settings.catalog_update_policy,
                        cleanup_libraries: self.libraries.iter().map(|library| library.meta.clone()).collect(),
                    }));
                }
                // No real scraping, audio, system settings, cleanup or network operations.
                Ivk::RequestScrape(reply, _) => {
                    let _ = reply.send(Ok(()));
                }
                other => unsupported(other),
            }
        }
    }

    macro_rules! unsupported_invoke {
        (@with_params { $( [$fn_p:ident, $var_p:ident, $param_p:ty, $ret_p:ty] ),* $(,)? }
         @no_params { $( [$fn_n:ident, $var_n:ident, $ret_n:ty] ),* $(,)? }) => {
            fn unsupported(invoke: Ivk) {
                match invoke {
                    Ivk::Sequenced { request, .. } => unsupported(*request),
                    $( Ivk::$var_p(reply, _) => { let _ = reply.send(Err(anyhow::anyhow!(concat!("Synthetic responder: unsupported ", stringify!($var_p))))); }, )*
                    $( Ivk::$var_n(reply) => { let _ = reply.send(Err(anyhow::anyhow!(concat!("Synthetic responder: unsupported ", stringify!($var_n))))); }, )*
                }
            }
        };
    }
    lianyin_share::with_invoke_table!(unsupported_invoke);

    fn connection_feedback_fixture() -> bool {
        std::env::var_os("LIANYIN_UI_FIXTURE_NETWORK_FEEDBACK").is_some()
    }

    fn fixture_profile() -> Option<String> {
        std::env::var("LIANYIN_UI_FIXTURE_PROFILE").ok()
    }

    pub fn run() -> anyhow::Result<()> {
        // Explicit system files supplement the engine collection; normal font selection remains in use.
        let font_paths: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
        anyhow::ensure!(
            font_paths.len() >= 2 && font_paths.iter().all(|path| path.is_file()),
            "Pass at least two readable system font files for preview/save validation"
        );
        let temporary = tempfile::tempdir()?;
        lianyin_share::initialize_data_dir(Some(temporary.path().join("profile")))?;
        let config_file = temporary.path().join("frontend.json");
        let grid_covers = if std::env::var_os("LIANYIN_UI_FIXTURE_GRID_COVERS").is_some() {
            let samples = [
                include_bytes!("../workbench-assets/design-system/assets/cover.webp").as_slice(),
                include_bytes!("../workbench-assets/design-system/assets/cover-alt.webp").as_slice(),
            ];
            (0..300)
                .map(|index| {
                    let hash = format!("grid-cover-{index:03}");
                    lianyin_share::save_cover_to_disk(&hash, samples[index % samples.len()])?;
                    Ok::<_, std::io::Error>(hash)
                })
                .collect::<Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };
        let locale = std::env::var("LIANYIN_UI_FIXTURE_LOCALE").unwrap_or_else(|_| "en".into());
        let settings = FrontendSettings {
            locale: (locale != "system").then_some(locale),
            check_updates: false,
            font_selection: FontSelection::Auto,
            ..Default::default()
        };
        let mut tracks: Vec<_> = (1..=80)
            .map(|index| {
                let music = MusicMeta {
                    id: MusicId::new(),
                    title: format!("Fixture track {index:02}"),
                    artist: "Synthetic artist".into(),
                    album: "Navigation study".into(),
                    duration_ms: 180_000,
                    origin_type: "Local".into(),
                    ..Default::default()
                };
                PlaylistTrackEntry {
                    live_source: None,
                    entry_id: MusicListEntryId::new(),
                    sort_order: index,
                    music_id: music.id.clone(),
                    music,
                }
            })
            .collect();
        let radio_preview = std::env::var_os("LIANYIN_UI_FIXTURE_RADIO").is_some();
        let player_preview = radio_preview || std::env::var_os("LIANYIN_UI_FIXTURE_PLAYER").is_some();
        let _preview_covers = player_preview.then(|| prepare_player(&mut tracks)).transpose()?;
        if radio_preview {
            tracks[1].live_source = Some(QueueLiveSource {
                owner: Some(RADIO_PEER.parse()?),
            });
            tracks[1].music.title = "夜间爵士电台".into();
            tracks[1].music.artist.clear();
            tracks[1].music.album.clear();
            tracks[1].music.duration_ms = 0;
            tracks[1].music.cover_hash.clear();
        }
        if fixture_profile().as_deref() == Some("queue-no-artist") {
            let sample = &mut tracks[3];
            sample.music.title = "只有标题的示例曲目".into();
            sample.music.artist.clear();
            sample.music.artists.clear();
            sample.music.artist_credit = Default::default();
            sample.music.album.clear();
        }
        let mut queue_b_tracks = if player_preview {
            let mut items = tracks[35..53].to_vec();
            // Same music, separate queue entry: search must preserve both identities.
            items.push(tracks[39].clone());
            items
        } else {
            tracks.clone()
        };
        for item in &mut queue_b_tracks {
            item.entry_id = MusicListEntryId::new();
        }
        let queues = ["a", "b"]
            .into_iter()
            .map(|suffix| MusicList {
                id: format!("queue-{suffix}"),
                name: format!("Fixture queue {}", suffix.to_uppercase()),
                music_count: if suffix == "b" {
                    queue_b_tracks.len()
                } else {
                    tracks.len()
                } as i64,
                baseline_revision: 1,
                ..Default::default()
            })
            .collect();
        let mut data = Data {
            external_source: None,
            external_choices: false,
            folder_browser: false,
            track_file_details: false,
            reject_track_refresh_once: true,
            track_target_pickers: None,
            reject_queue_target_once: true,
            settings,
            backend_settings: BackendSettings::default(),
            reject_port_save_once: std::env::var_os("LIANYIN_UI_FIXTURE_FAIL_LISTEN_PORT_SAVE").is_some(),
            config_file,
            libraries: if std::env::var_os("LIANYIN_UI_FIXTURE_LIBRARY_BROWSING").is_some() {
                vec![
                    {
                        let mut library = fixture_library("main-root", "主库", None);
                        library.private.is_default = true;
                        library
                    },
                    fixture_library("local-root", "Local music", None),
                    fixture_library("local-child", "Local folder", Some("local-root")),
                    {
                        let mut library = fixture_library("webdav-root", "WebDAV music", None);
                        library.private.external =
                            Some(lianyin_share::structs::external_source::ExternalLibrarySummary {
                                kind: lianyin_share::structs::external_source::ExternalSourceKind::WebDav,
                                auto_update: true,
                                source_id: None,
                            });
                        library.private.scan_policy.basic_mode = true;
                        library.private.scan_policy.watch_supported = false;
                        library
                    },
                ]
            } else {
                Vec::new()
            },
            root_scan_activities: Default::default(),
            catalog_tracks: if !grid_covers.is_empty()
                || std::env::var_os("LIANYIN_UI_FIXTURE_LIBRARY_BROWSING").is_some()
            {
                (0..400)
                    .map(|index| MusicMeta {
                        id: MusicId::new(),
                        title: format!("Browse track {index:03}"),
                        artist: "Fixture artist".into(),
                        album: "Fixture album".into(),
                        duration_ms: 180_000,
                        ..Default::default()
                    })
                    .collect()
            } else {
                Vec::new()
            },
            queues,
            queue_b_tracks,
            grid_covers,
            tracks,
            current_queue: "queue-a".into(),
            playing_queue: Some("queue-a".into()),
            current_track: 39,
            input_id: 1,
            player_preview,
            lyrics_failure_once: fixture_profile().as_deref() == Some("lyrics-retry"),
            output_usage_failure_once: fixture_profile().as_deref() == Some("output-retry"),
            channel_save_failure_once: fixture_profile().as_deref() == Some("zone-channels"),
            pairing_send_failure_once: fixture_profile().as_deref() == Some("pairing-retry"),
            source_interrupted: fixture_profile().as_deref() == Some("source-interrupted"),
            radio_preview,
            radio_read_attempts: 0,
            preview_room_deleted: false,
            paused: player_preview,
            position_ms: 10_000,
            liked: Default::default(),
            like_revision: 1,
            order_mode: Default::default(),
            loop_mode: Default::default(),
            order_epoch: 1,
            volume: 0.4,
            attached_outputs: vec!["fixture-speaker".into()],
            member_capabilities: ZoneCapabilities::ALL,
            transport_preference: Default::default(),
            source_preference: Default::default(),
            output_channels: Default::default(),
            sync_version: 1,
            shared_revision: 1,
            observation_generation: 0,
            views: None,
            catalog_updates: Vec::new(),
            ordinary_reference: None,
            connection_reference: None,
        };
        if let Some(path) = std::env::var_os("LIANYIN_UI_ORDINARY_REFERENCE") {
            let path = PathBuf::from(path);
            let reference: OrdinaryReference = serde_json::from_slice(&std::fs::read(&path)?)?;
            reference.install(&path, &mut data)?;
        }
        match fixture_profile().as_deref() {
            Some("player-idle") => data.playing_queue = None,
            Some("lyrics-timed") => {
                data.position_ms = 8_000;
                // A saved OpenSubsonic tag should select the TTML track labelled "en".
                data.settings.player.lyric_translation =
                    lianyin_share::structs::settings::LyricTranslation::Language("eng".parse().unwrap());
            }
            Some(profile @ ("path-local" | "path-paused")) => {
                data.paused = profile == "path-paused";
                data.attached_outputs = vec![lianyin_share::structs::player_state::DEFAULT_DEVICE_ID.into()]
            }
            Some(profile @ ("path-pcm" | "zone-channels")) => {
                data.paused = false;
                data.attached_outputs = vec!["fixture-speaker".into(), format!("remote:{PREVIEW_PEER}:phone")];
                if profile == "zone-channels" {
                    // Desktop reports the system route under its physical ID while the Zone follows the default.
                    data.attached_outputs[0] = lianyin_share::structs::player_state::DEFAULT_DEVICE_ID.into();
                    for (id, source) in data.attached_outputs.iter().zip(["L", "R"]) {
                        let map = serde_json::from_value(serde_json::json!({"1": [source], "2": [source]}))?;
                        data.output_channels.insert(id.clone(), map);
                    }
                }
            }
            _ => {}
        }
        data.save_settings()?;
        let runtime = tokio::runtime::Runtime::new()?;
        let (invoke_tx, mut invoke_rx) = tokio::sync::mpsc::channel(64);
        let (emit_tx, emit_rx) = tokio::sync::mpsc::unbounded_channel();
        if connection_feedback_fixture() {
            use lianyin_share::structs::lifecycle::NetworkStatus;
            emit_tx.send(Emt::NetworkStatusChanged(NetworkStatus::Running {
                port: data.backend_settings.listen_port,
            }))?;
        }
        let fixture_emits = emit_tx.clone();
        runtime.spawn(async move {
            while let Some(invoke) = invoke_rx.recv().await {
                data.handle(invoke, &emit_tx);
            }
        });
        ui_fixture::run(
            runtime.handle().clone(),
            invoke_tx,
            fixture_emits,
            emit_rx,
            PageFixture {
                config_dir: temporary.path().to_path_buf(),
                font_paths,
                touch: std::env::var("LIANYIN_UI_FIXTURE_TOUCH").as_deref() == Ok("1"),
                offscreen: std::env::var_os("LIANYIN_UI_FIXTURE_OFFSCREEN").is_some(),
                watch_assets: std::env::var("LIANYIN_UI_FIXTURE_WATCH").as_deref() != Ok("0"),
                setup_locale: std::env::var("LIANYIN_UI_FIXTURE_SETUP").ok(),
                blocked_network_permission: fixture_profile().as_deref() == Some("startup-permission"),
                exit_waiting: fixture_profile().as_deref() == Some("exit-progress"),
                post_setup_guide: std::env::var_os("LIANYIN_UI_FIXTURE_POST_SETUP_GUIDE").is_some(),
            },
        );
        Ok(())
    }
}

#[cfg(all(debug_assertions, not(target_os = "android")))]
fn main() -> anyhow::Result<()> {
    desktop::run()
}

#[cfg(not(all(debug_assertions, not(target_os = "android"))))]
fn main() {
    eprintln!("page_navigation requires a desktop debug build");
}
