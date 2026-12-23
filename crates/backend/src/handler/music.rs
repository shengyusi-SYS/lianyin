//! Resolve a user selection once. A queue occurrence refers to the requested
//! position even if playback later obtains bytes from another file.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    invoke::{
        CompleteSourceDescriptor, CorrectCatalogPositionInvoke, CorrectCatalogPositionReturn,
        DeleteMusicResourceFileInvoke, DeleteMusicResourceFileReturn, GetMusicFileDetailInvoke,
        GetMusicFileDetailReturn, GetMusicInvoke, GetMusicLyricsInvoke, GetMusicLyricsReturn, GetMusicReturn,
        LianYinInvoke, LibraryPlayScope, ParentFilter, PlaySourceContext, QueueSourceDescriptor, RemotePlayContext,
        SEARCH_WINDOW_DESCRIPTOR_LIMIT, SourceSortDescriptor,
    },
    lyrics::{LyricsStatus, MusicLyrics},
    music::{Music, MusicId},
    music_list::{ListKind, MusicList, SourceType},
    permission::Permissions,
    query::PlayCursor,
    sharing::{MusicOrigin, RemoteSource},
    zone_control::{ZoneAccessError, ZoneCommandError, ZoneQueueSubmission},
};
use tracing::{debug, info, warn};
#[cfg(test)]
use uuid::Uuid;

use crate::db::album_queue_source_filter;
use crate::handler::PreciseGrantEntryPoint;
use crate::handler::remote_music::localize_summaries;

use super::{
    Handler,
    playlist::{
        SourceQueueReusePolicy, queue_name_for_album, queue_name_for_all_songs, queue_name_for_artist,
        queue_name_for_library_scope, queue_name_for_remote_library_scope, queue_name_for_search,
        search_playback_source_filter,
    },
};

use lianyin_share::structs::identity::peer_display_name;

use crate::db::queue_source::source_sort_json;
use lianyin_share::structs::music::CatalogTrackRef;

const REMOTE_SCRAPE_BATCH_SIZE: usize = 5;

fn remote_scrape_batches(music_ids: &[MusicId]) -> Vec<Vec<MusicId>> {
    music_ids
        .chunks(REMOTE_SCRAPE_BATCH_SIZE)
        .map(|chunk| chunk.to_vec())
        .collect()
}

#[derive(Debug, Clone)]
struct LyricsRemoteCandidate {
    source: RemoteSource,
    is_exact_origin: bool,
}

#[derive(Debug, Clone)]
struct LyricsNoContentFold {
    folded: MusicLyrics,
    exact_deterministic: Option<MusicLyrics>,
}

pub(crate) fn is_lyrics_content_status(status: LyricsStatus) -> bool {
    matches!(
        status,
        LyricsStatus::Synced | LyricsStatus::Plain | LyricsStatus::ParseFailed
    )
}

fn adopt_remote_lyrics(
    mut lyrics: MusicLyrics,
    requested_music_id: &MusicId,
    resolved_music_id: &MusicId,
    endpoint_id: &str,
    auth_epoch: u64,
) -> MusicLyrics {
    lyrics.requested_music_id = requested_music_id.clone();
    lyrics.resolved_music_id = resolved_music_id.clone();
    lyrics.source_endpoint_id = Some(endpoint_id.to_owned());
    lyrics.source_auth_epoch = Some(auth_epoch);
    lyrics
}

fn lyrics_from_remote_error(
    error: &anyhow::Error,
    requested_music_id: &MusicId,
    resolved_music_id: &MusicId,
) -> MusicLyrics {
    let text = error.to_string();
    let mut lyrics = if text.contains("permission denied") || text.contains("HTTP 403") {
        MusicLyrics::permission_denied(requested_music_id.clone())
    } else {
        MusicLyrics::unavailable(requested_music_id.clone())
    };
    lyrics.resolved_music_id = resolved_music_id.clone();
    lyrics
}

fn permission_denied_lyrics(requested_music_id: &MusicId, resolved_music_id: &MusicId) -> MusicLyrics {
    let mut lyrics = MusicLyrics::permission_denied(requested_music_id.clone());
    lyrics.resolved_music_id = resolved_music_id.clone();
    lyrics
}

async fn authorized_lyrics_request_epoch(
    handler: &Handler,
    endpoint_id: &str,
    remote_music_id: &MusicId,
) -> Result<u64> {
    for attempt in 0..3 {
        let epoch = handler.ensure_lyrics_auth_epoch_visible(endpoint_id).await;
        handler.check_permission(endpoint_id, Permissions::LIB_READ_DETAIL)?;
        let confirmed_epoch = handler.current_lyrics_auth_epoch(endpoint_id).await;
        if confirmed_epoch == epoch {
            return Ok(epoch);
        }

        warn!(
            endpoint_id,
            remote_music_id = %remote_music_id,
            attempt,
            epoch,
            confirmed_epoch,
            "remote music lyrics authorization changed during preflight"
        );
    }

    Err(anyhow!(
        "remote music lyrics authorization changed repeatedly during preflight"
    ))
}

fn lyrics_no_content_rank(status: LyricsStatus) -> u8 {
    match status {
        LyricsStatus::PermissionDenied => 4,
        LyricsStatus::Unsupported => 3,
        LyricsStatus::Empty => 2,
        LyricsStatus::Unavailable => 1,
        LyricsStatus::Synced | LyricsStatus::Plain | LyricsStatus::ParseFailed => 0,
    }
}

fn prefer_no_content_lyrics(current: MusicLyrics, candidate: MusicLyrics) -> MusicLyrics {
    if lyrics_no_content_rank(candidate.status) > lyrics_no_content_rank(current.status) {
        candidate
    } else {
        current
    }
}

impl LyricsNoContentFold {
    fn new(requested_music_id: MusicId, resolved_music_id: MusicId) -> Self {
        let mut folded = MusicLyrics::unavailable(requested_music_id);
        folded.resolved_music_id = resolved_music_id;
        Self {
            folded,
            exact_deterministic: None,
        }
    }

    fn push(&mut self, candidate: MusicLyrics, is_exact_origin: bool) {
        if is_exact_origin
            && self.exact_deterministic.is_none()
            && matches!(candidate.status, LyricsStatus::Empty | LyricsStatus::Unsupported)
        {
            self.exact_deterministic = Some(candidate.clone());
        }
        self.folded = prefer_no_content_lyrics(self.folded.clone(), candidate);
    }

    fn finish(self) -> MusicLyrics {
        self.exact_deterministic.unwrap_or(self.folded)
    }
}

fn remote_lyrics_candidates(music: &Music) -> Vec<LyricsRemoteCandidate> {
    let MusicOrigin::Remote { endpoints } = &music.private.origin else {
        return Vec::new();
    };

    let mut candidates = Vec::with_capacity(endpoints.len());
    let mut seen = HashSet::with_capacity(endpoints.len());
    for (index, source) in endpoints.iter().enumerate() {
        if seen.insert((source.endpoint_id.clone(), source.remote_id.clone())) {
            candidates.push(LyricsRemoteCandidate {
                source: source.clone(),
                is_exact_origin: index == 0,
            });
        }
    }

    candidates
}

fn play_source_context_tag(source_context: &PlaySourceContext) -> &'static str {
    match source_context {
        PlaySourceContext::Playlist { .. } => "playlist",
        PlaySourceContext::Library { .. } => "library",
        PlaySourceContext::Musiclist { .. } => "musiclist",
        PlaySourceContext::AllSongs { .. } => "all_songs",
        PlaySourceContext::Album { .. } => "album",
        PlaySourceContext::Artist { .. } => "artist",
        PlaySourceContext::Search { .. } => "search",
    }
}

fn required_localized_search_target(localized_ids: Vec<MusicId>) -> Result<MusicId> {
    localized_ids
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("Search music could not be localized"))
}

fn search_window_or_target<T: Clone>(
    target_music_id: &T,
    localized_window: Result<Vec<T>>,
    mut on_window_failure: impl FnMut(&anyhow::Error),
) -> Vec<T> {
    match localized_window {
        Ok(music_ids) => music_ids,
        Err(error) => {
            on_window_failure(&error);
            vec![target_music_id.clone()]
        }
    }
}

fn remote_library_display_label(handler: &Handler, endpoint_id: &str, library_name: &str) -> String {
    let peers = handler.db.get_peers().unwrap_or_default();
    let peer = peers.iter().find(|peer| peer.public_key.to_string() == endpoint_id);
    format!("{}/{}", peer_display_name(peer, endpoint_id), library_name)
}

impl Handler {
    #[tracing::instrument(skip_all)]
    pub async fn delete_music_resource_file(
        &self,
        request: DeleteMusicResourceFileInvoke,
    ) -> Result<DeleteMusicResourceFileReturn> {
        let db = self.db.clone();
        let result = tokio::task::spawn_blocking(move || db.delete_music_resource_file(request.observation)).await??;
        if let Some(detail) = &result.detail {
            self.scrape_scheduler
                .publish_resource_ids([detail.catalog_music_id.clone()])
                .await;
        }
        self.publish_retention_scope_changes().await?;
        Ok(result)
    }

    /// 获取指定音乐的详细信息
    ///
    /// # 参数
    ///
    /// - `params.ids` - 音乐 ID 列表
    ///
    /// # 返回值
    ///
    /// 返回匹配的音乐详情列表（不包含封面数据，封面通过 cover_hash 从磁盘懒加载）
    pub async fn get_music(&self, params: GetMusicInvoke) -> Result<GetMusicReturn> {
        let musics = self.db.get_list_music(params.ids)?;
        // 封面数据不再随 Music 返回，前端通过 cover_hash 按需从磁盘加载
        Ok(musics)
    }

    pub async fn correct_catalog_position(
        &self,
        params: CorrectCatalogPositionInvoke,
    ) -> Result<CorrectCatalogPositionReturn> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || db.correct_catalog_position(params)).await?
    }

    pub async fn get_music_file_detail(&self, params: GetMusicFileDetailInvoke) -> Result<GetMusicFileDetailReturn> {
        self.db
            .get_music_resource_detail_for(&params.target, params.original_id.as_ref())?
            .ok_or_else(|| anyhow!("Music file not found"))
    }

    pub(crate) fn get_music_lyrics_local_only(&self, params: GetMusicLyricsInvoke) -> Result<GetMusicLyricsReturn> {
        let requested_music_id = params.music_id;
        let Some((resolved_music_id, row)) = self.db.resolve_music_lyrics_row(&requested_music_id)? else {
            return Ok(MusicLyrics::empty(requested_music_id.clone(), requested_music_id));
        };

        Ok(match row {
            Some(row) => row.project_music_lyrics(requested_music_id.clone(), resolved_music_id.clone()),
            None => MusicLyrics::empty(requested_music_id.clone(), resolved_music_id.clone()),
        })
    }

    pub async fn get_music_lyrics(&self, params: GetMusicLyricsInvoke) -> Result<GetMusicLyricsReturn> {
        let mut local_lyrics = self.get_music_lyrics_local_only(params)?;
        match self
            .refresh_lyrics_if_needed(&local_lyrics.resolved_music_id, &local_lyrics)
            .await
        {
            Ok(Some(current)) => local_lyrics = current,
            Ok(None) => {}
            Err(error) => {
                tracing::debug!(%error, "lyrics acquisition failed; request remains retryable");
                if !is_lyrics_content_status(local_lyrics.status) {
                    local_lyrics = MusicLyrics::unavailable(local_lyrics.requested_music_id.clone());
                }
            }
        }

        if is_lyrics_content_status(local_lyrics.status) {
            return Ok(local_lyrics);
        }

        let requested_music_id = local_lyrics.requested_music_id.clone();
        let resolved_music_id = local_lyrics.resolved_music_id.clone();
        let Some(music) = self
            .db
            .get_list_music(vec![resolved_music_id.clone()])?
            .into_iter()
            .next()
        else {
            return Ok(local_lyrics);
        };
        let candidates = remote_lyrics_candidates(&music);
        if candidates.is_empty() {
            return Ok(local_lyrics);
        }

        let Some(endpoint_server) = self.endpoint() else {
            let mut unavailable = MusicLyrics::unavailable(requested_music_id);
            unavailable.resolved_music_id = resolved_music_id;
            return Ok(unavailable);
        };

        let mut fold = LyricsNoContentFold::new(requested_music_id.clone(), resolved_music_id.clone());
        for candidate in candidates {
            let is_exact_origin = candidate.is_exact_origin;
            let source = candidate.source;
            let endpoint_id = source.endpoint_id.clone();
            let remote_music_id = source.remote_id.clone();
            let request_epoch = match authorized_lyrics_request_epoch(self, &endpoint_id, &remote_music_id).await {
                Ok(epoch) => epoch,
                Err(error) => {
                    warn!(
                        endpoint_id = %endpoint_id,
                        remote_music_id = %remote_music_id,
                        error = %error,
                        "remote music lyrics request denied before dispatch"
                    );
                    fold.push(
                        permission_denied_lyrics(&requested_music_id, &resolved_music_id),
                        is_exact_origin,
                    );
                    continue;
                }
            };

            let remote_lyrics = match endpoint_server
                .request_api()
                .get_music_lyrics(&endpoint_id, remote_music_id.clone())
                .await
            {
                Ok(lyrics) => adopt_remote_lyrics(
                    lyrics,
                    &requested_music_id,
                    &resolved_music_id,
                    &endpoint_id,
                    request_epoch,
                ),
                Err(error) => {
                    warn!(
                        endpoint_id = %endpoint_id,
                        remote_music_id = %remote_music_id,
                        error = %error,
                        "remote music lyrics request failed"
                    );
                    lyrics_from_remote_error(&error, &requested_music_id, &resolved_music_id)
                }
            };
            let current_epoch = self.current_lyrics_auth_epoch(&endpoint_id).await;
            if current_epoch != request_epoch {
                warn!(
                    endpoint_id = %endpoint_id,
                    remote_music_id = %remote_music_id,
                    request_epoch,
                    current_epoch,
                    "remote music lyrics authorization changed during request"
                );
                fold.push(
                    permission_denied_lyrics(&requested_music_id, &resolved_music_id),
                    is_exact_origin,
                );
                continue;
            }

            if is_lyrics_content_status(remote_lyrics.status) {
                return Ok(remote_lyrics);
            }
            fold.push(remote_lyrics, is_exact_origin);
        }

        Ok(fold.finish())
    }

    /// Capture the original source scope, without a local playback Queue.
    /// Playlist contexts require the explicit source Queue helper instead.
    pub(super) async fn collect_music_selection_content(
        &self,
        params: &LianYinInvoke,
    ) -> Result<(
        String,
        ZoneQueueSubmission,
        usize,
        lianyin_share::structs::zone_control::ZoneQueueSource,
    )> {
        use lianyin_share::structs::zone_control::ZoneQueueSource;
        anyhow::ensure!(
            !matches!(&params.source_context, PlaySourceContext::Playlist { .. }),
            ZoneAccessError::InvalidRequest
        );
        let (music_id, _) = self
            .collect_selection_music_target(params.music_id.clone(), &params.source_context, &params.remote_context)
            .await?;
        if let PlaySourceContext::Musiclist { musiclist_id, entry_id } = &params.source_context {
            let (name, content, mut index, source) = self
                .collect_musiclist_selection_content(musiclist_id, entry_id.as_ref().map(|entry| (entry, &music_id)))?;
            if entry_id.is_none() {
                index = content
                    .entries
                    .iter()
                    .position(|entry| entry.music_id == music_id)
                    .ok_or_else(|| anyhow!(ZoneCommandError::StaleEntry))?;
            }
            return Ok((name, content, index, source));
        }
        let (source_type, source_filter, name, tracks, index) = self.track_selection(params, &music_id).await?;
        let source = ZoneQueueSource::from_scope(
            self.local_endpoint_id().parse()?,
            source_type,
            source_filter,
            SourceQueueReusePolicy::SameMembers,
        )?;
        Ok((name, self.prepare_zone_tracks(tracks)?, index, source))
    }

    pub(super) fn selected_member(
        &self,
        music: &MusicId,
        selection: Option<&lianyin_share::structs::music::TrackSelection>,
    ) -> Result<Option<i64>> {
        let Some(selection) = selection else {
            return Ok(None);
        };
        anyhow::ensure!(
            self.db.selection_current(music, selection)?,
            ZoneCommandError::StaleEntry
        );
        Ok(Some(selection.member_id))
    }

    /// The local and remote Zone consume the same selected occurrence and
    /// ordered scope. Playlist/Musiclist use their own explicit entry cursors.
    async fn track_selection(
        &self,
        params: &LianYinInvoke,
        music_id: &MusicId,
    ) -> Result<(SourceType, serde_json::Value, String, Vec<CatalogTrackRef>, usize)> {
        let selected = CatalogTrackRef {
            music_id: music_id.clone(),
            member_id: self.selected_member(music_id, params.selection.as_ref())?,
        };
        let captured = |ids: &[MusicId]| {
            ids.iter()
                .cloned()
                .map(|id| CatalogTrackRef {
                    member_id: if &id == music_id { selected.member_id } else { None },
                    music_id: id,
                })
                .collect::<Vec<_>>()
        };
        let complete = match &params.source_context {
            PlaySourceContext::Library { .. }
            | PlaySourceContext::AllSongs { .. }
            | PlaySourceContext::Album { .. }
            | PlaySourceContext::Artist { .. } => match &params.source_descriptor {
                Some(QueueSourceDescriptor::Complete(descriptor)) => Some(descriptor),
                _ => None,
            },
            _ => None,
        };
        let (source_type, source_filter, name, tracks) = if let Some(descriptor) = complete {
            self.collect_complete_source_music(descriptor).await?
        } else {
            use lianyin_share::structs::music_list::{SortField, SortOrder};
            let sort = |field| SourceSortDescriptor {
                field,
                order: SortOrder::Asc,
            };
            match &params.source_context {
                PlaySourceContext::Library {
                    library_id,
                    play_scope,
                    music_ids,
                } => {
                    anyhow::ensure!(
                        params.remote_context.is_none(),
                        "远程单曲播放请求缺少 complete descriptor"
                    );
                    let library = self
                        .db
                        .get_current_list_library(Some(vec![library_id.clone()]), &ParentFilter::Any)?
                        .into_iter()
                        .next()
                        .ok_or_else(|| anyhow!("Library with ID {} not found", library_id))?;
                    let children = *play_scope == LibraryPlayScope::AllSubtree;
                    let tracks = if music_ids.is_empty() {
                        self.db
                            .resolve_complete_source_tracks(&CompleteSourceDescriptor::Library {
                                library_id: library_id.clone(),
                                include_children: children,
                                play_scope: *play_scope,
                                sort: sort(SortField::Title),
                                visible_music_ids_hint: vec![],
                            })?
                    } else {
                        captured(music_ids)
                    };
                    (
                        SourceType::Library,
                        serde_json::json!({"library_id":library_id,"include_children":children,"play_scope":play_scope}),
                        queue_name_for_library_scope(&library.meta.name, *play_scope),
                        tracks,
                    )
                }
                PlaySourceContext::AllSongs { music_ids } => (
                    SourceType::AllSongs,
                    serde_json::json!({"type":"all_songs"}),
                    queue_name_for_all_songs(),
                    if music_ids.is_empty() {
                        self.db
                            .resolve_complete_source_tracks(&CompleteSourceDescriptor::AllSongs {
                                filter: String::new(),
                                sort: sort(SortField::Title),
                                personal: false,
                                visible_music_ids_hint: vec![],
                            })?
                    } else {
                        captured(music_ids)
                    },
                ),
                PlaySourceContext::Album { album_name, music_ids } => (
                    SourceType::Album,
                    serde_json::json!({"album":album_name,"album_artist":""}),
                    queue_name_for_album(album_name),
                    if music_ids.is_empty() {
                        self.db
                            .resolve_complete_source_tracks(&CompleteSourceDescriptor::Album {
                                catalog: None,
                                album_name: album_name.clone(),
                                album_artist: None,
                                sort: sort(SortField::Album),
                                visible_music_ids_hint: vec![],
                            })?
                    } else {
                        captured(music_ids)
                    },
                ),
                PlaySourceContext::Artist { artist_name, music_ids } => (
                    SourceType::Artist,
                    serde_json::json!({"artist":artist_name}),
                    queue_name_for_artist(artist_name),
                    if music_ids.is_empty() {
                        self.db
                            .resolve_complete_source_tracks(&CompleteSourceDescriptor::Artist {
                                catalog: None,
                                artist_name: artist_name.clone(),
                                sort: sort(SortField::Album),
                                visible_music_ids_hint: vec![],
                            })?
                    } else {
                        captured(music_ids)
                    },
                ),
                PlaySourceContext::Search {
                    keyword,
                    endpoint_id,
                    match_mode,
                    target,
                    music_ids,
                } => {
                    let legacy;
                    let (keyword, endpoint, mode, target, tracks) = match &params.source_descriptor {
                        Some(QueueSourceDescriptor::SearchWindow(window)) => (
                            &window.keyword,
                            window.endpoint_id.as_deref(),
                            window.match_mode,
                            window.target,
                            &window.tracks,
                        ),
                        _ => {
                            legacy = captured(music_ids);
                            (keyword, endpoint_id.as_deref(), *match_mode, *target, &legacy)
                        }
                    };
                    anyhow::ensure!(
                        !tracks.is_empty() && tracks.len() <= SEARCH_WINDOW_DESCRIPTOR_LIMIT,
                        "search_window_descriptor_out_of_bounds"
                    );
                    let localized = search_window_or_target(
                        &selected,
                        self.localize_tracks(endpoint, tracks).await,
                        |error| warn!(%error,"search window localization failed after selected target was localized"),
                    );
                    (
                        SourceType::Explicit,
                        search_playback_source_filter(keyword, endpoint, mode, target),
                        queue_name_for_search(keyword),
                        localized,
                    )
                }
                PlaySourceContext::Musiclist { .. } | PlaySourceContext::Playlist { .. } => {
                    return Err(ZoneAccessError::InvalidRequest.into());
                }
            }
        };
        let index = tracks
            .iter()
            .position(|t| {
                &t.music_id == music_id && (selected.member_id.is_none() || t.member_id == selected.member_id)
            })
            .ok_or(ZoneCommandError::StaleEntry)?;
        Ok((source_type, source_filter, name, tracks, index))
    }

    async fn collect_selection_music_target(
        &self,
        music_id: MusicId,
        source_context: &PlaySourceContext,
        remote_context: &Option<RemotePlayContext>,
    ) -> Result<(MusicId, Music)> {
        let original_remote_id = music_id.clone();
        let music_id = if let PlaySourceContext::Search {
            endpoint_id: Some(endpoint_id),
            ..
        } = source_context
        {
            let localized_target_ids = self.localize_search_music_ids(Some(endpoint_id), &[music_id]).await?;
            required_localized_search_target(localized_target_ids)?
        } else {
            music_id
        };

        let music_id = if let Some(remote_ctx) = remote_context {
            match self
                .db
                .get_local_ids_by_remote_ids(&remote_ctx.endpoint_id, &[original_remote_id.as_str()])?
                .remove(original_remote_id.as_str())
            {
                Some(local_id) => local_id,
                None => {
                    self.resolve_remote_music_for_play(&original_remote_id, &remote_ctx.endpoint_id)
                        .await?
                        .meta
                        .id
                }
            }
        } else {
            music_id
        };

        // 1. 验证音乐存在（远程音乐经过 dedup 后已在本地 DB）
        //    本地记录不存在时，对远端音乐触发 fallback 补救
        let music = match self.db.get_list_music(vec![music_id.clone()])?.into_iter().next() {
            Some(m) => m,
            None => {
                if let Some(remote_ctx) = remote_context {
                    self.resolve_remote_music_for_play(&original_remote_id, &remote_ctx.endpoint_id)
                        .await?
                } else {
                    return Err(anyhow!("Music with ID {} not found", music_id));
                }
            }
        };

        Ok((music_id, music))
    }

    pub(crate) async fn prepare_play_music(&self, params: LianYinInvoke) -> Result<()> {
        let request_started_at = Instant::now();
        let playback_target = &params.guard.target;
        let source_context = &params.source_context;
        let zone_id = self
            .require_control_authority_for_playback_action(&playback_target.zone_id, "play")
            .await?;
        info!(music_id = %params.music_id, zone_id = %zone_id,source_kind = play_source_context_tag(source_context), "play_music pipeline started");
        let (music_id, _) = self
            .collect_selection_music_target(params.music_id.clone(), source_context, &params.remote_context)
            .await?;
        let mut requested_member = None;
        let mut start_play_cursor = match source_context {
            PlaySourceContext::Playlist {
                entry_id: Some(entry_id),
                ..
            } => Some(PlayCursor::ExplicitEntry {
                entry_id: entry_id.clone(),
            }),
            _ => None,
        };

        // 3. 根据来源上下文获取或创建 MusicList
        let (music_list, publication_permit) = match source_context {
            PlaySourceContext::Playlist {
                source,
                expected_version,
                ..
            } => {
                anyhow::ensure!(&source.target == playback_target, ZoneAccessError::InvalidRequest);
                let playlist_id = source.queue_id.as_str();
                self.db
                    .query_zone_queue_window(playlist_id, 0, 0, expected_version.as_ref())?;
                let playlist = self
                    .db
                    .get_music_list(playlist_id)?
                    .ok_or(anyhow!("Playlist with ID {} not found", playlist_id))?;
                let holders_by_music_list = self.queue_holders_by_music_list().await?;
                let held_by_other_zone = holders_by_music_list
                    .get(&playlist.id)
                    .is_some_and(|holders| holders.iter().any(|holder_zone_id| holder_zone_id != &zone_id));
                if matches!(playlist.kind, ListKind::Queue) && held_by_other_zone {
                    let queue_entries = self
                        .ordered_entries_for_view(
                            &playlist.id,
                            lianyin_share::structs::playlist_order::ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                        )
                        .await?;
                    let (forked_queue, entry_id_map) = self.fork_queue_from_source_queue(&playlist, &queue_entries)?;
                    if let Some(PlayCursor::ExplicitEntry { entry_id }) = start_play_cursor.as_mut()
                        && let Some(mapped_entry_id) = entry_id_map.get(entry_id)
                    {
                        *entry_id = mapped_entry_id.clone();
                    }
                    let permit = self
                        .queue_working_order_runtime
                        .acquire_publication_permit(&forked_queue.id)
                        .await;
                    self.emit_playlists_changed_snapshot().await?;
                    (forked_queue, permit)
                } else {
                    let permit = self
                        .queue_working_order_runtime
                        .acquire_publication_permit(&playlist.id)
                        .await;
                    (playlist, permit)
                }
            }
            PlaySourceContext::Musiclist { musiclist_id, entry_id } => {
                // 歌单 → 创建或复用带来源记录的 Queue
                if let Some(existing) = self.db.get_music_list_for_playback(musiclist_id)? {
                    let entries = self.db.get_list_entries(musiclist_id)?;
                    if let Some(selected) = entry_id {
                        anyhow::ensure!(
                            entries
                                .iter()
                                .any(|(entry, target)| entry == selected && target == &music_id),
                            "Musiclist entry {} does not target {}",
                            selected,
                            music_id
                        );
                    }
                    let (queue, mapped_cursor, permit) = self
                        .get_or_create_queue_for_musiclist(zone_id.as_str(), &existing, &entries, entry_id.as_ref())
                        .await?;
                    start_play_cursor = mapped_cursor;
                    self.emit_playlists_changed_snapshot().await?;
                    debug!(musiclist_id, list_id = %queue.id, "Using musiclist playback queue");
                    (queue, permit)
                } else {
                    return Err(anyhow!("Musiclist with ID {} not found", musiclist_id));
                }
            }
            _ => {
                let (kind, filter, name, tracks, index) = self.track_selection(&params, &music_id).await?;
                requested_member = tracks[index].member_id;
                self.materialize_tracks(&zone_id, kind, filter, name, tracks).await?
            }
        };

        info!(
            music_id = %music_id,
            queue_id = %music_list.id,
            queue_source_type = ?music_list.source_type,
            queue_kind = ?music_list.kind,
            queue_music_count = music_list.music_count,
            elapsed_ms = request_started_at.elapsed().as_millis() as u64,
            "play_music source queue ready"
        );

        if music_list.kind == ListKind::Queue {
            let snapshot_ids = self.get_or_materialize_queue_snapshot_ids(&music_list)?;
            debug!(
                queue_id = %music_list.id,
                snapshot_count = snapshot_ids.len(),
                elapsed_ms = request_started_at.elapsed().as_millis() as u64,
                "play_music queue snapshot ready"
            );
        }
        let queue_id = music_list.id.clone();

        // 4. 加载 MusicList 并开始播放
        self.queue_working_order_runtime
            .set_workspace_current_queue_for_selection(
                zone_id.clone(),
                music_list.id.clone(),
                self.music_player_controller.selection_guard(),
            )
            .await?;
        self.persist_zone_workspace_state(zone_id.as_str()).await?;
        let queue_entries = self
            .ordered_entries_for_view(
                &music_list.id,
                lianyin_share::structs::playlist_order::ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            )
            .await?;
        debug!(
            queue_id = %music_list.id,
            queue_entry_count = queue_entries.len(),
            elapsed_ms = request_started_at.elapsed().as_millis() as u64,
            "play_music queue entries ready"
        );
        if let Some(member) = requested_member {
            let entry = queue_entries
                .iter()
                .find(|e| e.music.selection.as_ref().is_some_and(|s| s.member_id == member))
                .ok_or(ZoneCommandError::StaleEntry)?;
            start_play_cursor = Some(PlayCursor::ExplicitEntry {
                entry_id: entry.entry_id.clone(),
            });
        }
        self.load_queue_playlist_order_into_zone(
            zone_id.as_str(),
            music_list,
            &queue_entries,
            Some(music_id.clone()),
            start_play_cursor,
            publication_permit,
        )
        .await
        .map_err(|error| {
            warn!(
                music_id = %music_id,
                zone_id,
                elapsed_ms = request_started_at.elapsed().as_millis() as u64,
                error = %error,
                "play_music failed while loading queue into zone"
            );
            error
        })?;

        self.play_with_operation_gate(zone_id.clone(), PreciseGrantEntryPoint::MusicPlay)
            .await
            .map_err(|error| {
                warn!(
                    music_id = %music_id,
                    zone_id,
                    elapsed_ms = request_started_at.elapsed().as_millis() as u64,
                    error = %error,
                    "play_music failed while dispatching play"
                );
                error
            })?;

        // 5. 等待 Zone 处理完 load/play 后再读取快照，避免向前端提前发送不完整 patch。
        let mut publication_permit = self
            .queue_working_order_runtime
            .acquire_publication_permit(&queue_id)
            .await;
        self.best_effort_publish_queue_order_projection(&zone_id, &queue_id, &mut publication_permit)
            .await;

        debug!(music_id = %music_id, "Music playback started");
        info!(
            music_id = %music_id,
            zone_id,
            elapsed_ms = request_started_at.elapsed().as_millis() as u64,
            "play_music pipeline completed"
        );
        Ok(())
    }

    async fn localize_tracks(
        &self,
        endpoint: Option<&str>,
        tracks: &[CatalogTrackRef],
    ) -> Result<Vec<CatalogTrackRef>> {
        let Some(endpoint) = endpoint else {
            return Ok(tracks.to_vec());
        };
        let ids = tracks.iter().map(|t| t.music_id.clone()).collect::<Vec<_>>();
        let local = self.localize_search_music_ids(Some(endpoint), &ids).await?;
        Ok(local
            .into_iter()
            .zip(tracks)
            .map(|(music_id, track)| CatalogTrackRef {
                music_id,
                member_id: track.member_id,
            })
            .collect())
    }

    pub(crate) async fn localize_search_music_ids(
        &self,
        endpoint_id: Option<&str>,
        music_ids: &[MusicId],
    ) -> Result<Vec<MusicId>> {
        let Some(endpoint_id) = endpoint_id else {
            return Ok(music_ids.to_vec());
        };
        if music_ids.is_empty() {
            return Ok(Vec::new());
        }

        let remote_ids: Vec<&str> = music_ids.iter().map(MusicId::as_str).collect();
        let mut local_by_remote = self.db.get_local_ids_by_remote_ids(endpoint_id, &remote_ids)?;
        let mut seen_missing = HashSet::new();
        let missing: Vec<MusicId> = music_ids
            .iter()
            .filter(|id| !local_by_remote.contains_key(id.as_str()) && seen_missing.insert((*id).clone()))
            .cloned()
            .collect();

        if !missing.is_empty() {
            let endpoint_server = self.endpoint_or_err()?;
            for chunk in remote_scrape_batches(&missing) {
                let response = tokio::time::timeout(
                    Duration::from_secs(15),
                    endpoint_server
                        .request_api()
                        .scrape_and_return(endpoint_id, chunk.clone()),
                )
                .await
                .map_err(|_| anyhow!("远端资料请求超时(15s)"))?
                .map_err(|error| anyhow!("远端资料请求失败: {error}"))?;
                let localized = localize_summaries(&self.db, endpoint_id, &chunk, &response.items)?;
                local_by_remote.extend(
                    localized
                        .local_ids_by_requested
                        .into_iter()
                        .map(|(remote_id, local_id)| (remote_id.to_string(), local_id)),
                );
                if !localized.updated_metas.is_empty() {
                    self.scrape_scheduler
                        .publish_metadata_updated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                            metas: localized.updated_metas,
                            redirects: localized.identity_redirects,
                            ..Default::default()
                        })
                        .await;
                }
            }
        }

        music_ids
            .iter()
            .map(|remote_id| {
                local_by_remote
                    .get(remote_id.as_str())
                    .cloned()
                    .ok_or_else(|| anyhow!("无法本地化远端音乐 {}", remote_id))
            })
            .collect()
    }

    /// 远端音乐本地无记录时的补救：请求远端刮削 + dedup + 返回本地记录
    #[tracing::instrument(skip_all, fields(remote_id = %remote_id, endpoint_id = %endpoint_id))]
    async fn resolve_remote_music_for_play(&self, remote_id: &str, endpoint_id: &str) -> Result<Music> {
        let endpoint_server = self.endpoint_or_err()?;
        let resp = tokio::time::timeout(
            Duration::from_secs(15),
            endpoint_server
                .request_api()
                .scrape_and_return(endpoint_id, vec![remote_id.parse()?]),
        )
        .await
        .map_err(|_| anyhow!("远端刮削超时(15s)"))?
        .map_err(|e| anyhow!("远端刮削失败: {e}"))?;

        let requested_music_id: MusicId = remote_id.parse()?;
        let localized = localize_summaries(
            &self.db,
            endpoint_id,
            std::slice::from_ref(&requested_music_id),
            &resp.items,
        )?;
        let local_id = localized
            .local_ids_by_requested
            .get(&requested_music_id)
            .cloned()
            .ok_or_else(|| anyhow!("远端未返回所请求音乐的资料"))?;
        if !localized.updated_metas.is_empty() {
            self.scrape_scheduler
                .publish_metadata_updated(lianyin_share::structs::emit::MusicMetadataUpdatedMsg {
                    metas: localized.updated_metas,
                    redirects: localized.identity_redirects,
                    ..Default::default()
                })
                .await;
        }

        self.db
            .get_list_music(vec![local_id])?
            .into_iter()
            .next()
            .ok_or_else(|| anyhow!("本地记录查找失败"))
    }

    /// Read and localize the existing complete source without publishing a Queue.
    pub(super) async fn collect_complete_source_music(
        &self,
        descriptor: &CompleteSourceDescriptor,
    ) -> Result<(SourceType, serde_json::Value, String, Vec<CatalogTrackRef>)> {
        let (source_type, source_filter, queue_name) = match descriptor {
            CompleteSourceDescriptor::Library {
                library_id,
                include_children,
                play_scope,
                sort,
                ..
            } => {
                let library = self
                    .db
                    .get_list_library(Some(vec![library_id.clone()]), &ParentFilter::Any)?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("Library with ID {} not found", library_id))?;
                (
                    SourceType::Library,
                    serde_json::json!({
                        "library_id": library_id,
                        "include_children": include_children,
                        "play_scope": match play_scope {
                            LibraryPlayScope::Directory => "directory",
                            LibraryPlayScope::AllSubtree => "all_subtree",
                        },
                        "sort": source_sort_json(sort),
                    }),
                    queue_name_for_library_scope(&library.meta.name, *play_scope),
                )
            }
            CompleteSourceDescriptor::AllSongs {
                sort, personal, filter, ..
            } => {
                let mut source =
                    serde_json::json!({"type":"all_songs","personal":personal,"sort":source_sort_json(sort)});
                if !filter.is_empty() {
                    source["filter"] = filter.clone().into();
                }
                (SourceType::AllSongs, source, queue_name_for_all_songs())
            }
            CompleteSourceDescriptor::Album {
                catalog,
                album_name,
                album_artist,
                sort,
                ..
            } => (
                SourceType::Album,
                {
                    let mut filter =
                        album_queue_source_filter(album_name, album_artist.as_deref(), source_sort_json(sort));
                    if let Some(reference) = catalog {
                        filter["catalog"] = serde_json::to_value(reference)?;
                    }
                    filter
                },
                queue_name_for_album(album_name),
            ),
            CompleteSourceDescriptor::Artist {
                artist_name,
                sort,
                catalog,
                ..
            } => (
                SourceType::Artist,
                serde_json::json!({
                    "artist": artist_name,
                    "catalog": catalog,
                    "sort": source_sort_json(sort),
                }),
                queue_name_for_artist(artist_name),
            ),
            CompleteSourceDescriptor::RemoteLibrary {
                endpoint_id,
                library_id,
                library_name,
                include_children,
                play_scope,
                sort,
                ..
            } => {
                super::sharing::remote_library_read::ensure_supported_remote_library_sort(sort)?;
                (
                    SourceType::RemoteLibraryWorkspaceSnapshot,
                    crate::db::queue_source::remote_filter(
                        endpoint_id,
                        library_id,
                        *include_children,
                        *play_scope,
                        sort,
                    ),
                    queue_name_for_remote_library_scope(
                        &remote_library_display_label(self, endpoint_id, library_name),
                        *play_scope,
                    ),
                )
            }
        };

        let music_ids = match descriptor {
            CompleteSourceDescriptor::Album {
                catalog: Some(reference),
                album_name,
                album_artist,
                ..
            } if reference.scope.endpoint_id.is_some() => {
                let mut offset = 0;
                let mut ids = Vec::new();
                let mut revision = None;
                let mut continuation = None;
                loop {
                    let page = self
                        .get_album_tracks(lianyin_share::structs::query::GetAlbumTracksQuery {
                            continuation,
                            object_id: reference.object_id.clone(),
                            scope: reference.scope.clone(),
                            album: album_name.clone(),
                            album_artist: album_artist.clone().unwrap_or_default(),
                            offset,
                            limit: 500,
                            related_offset: 0,
                            related_limit: 1,
                        })
                        .await?;
                    if let Some(expected) = &revision {
                        anyhow::ensure!(expected == &page.revision, "remote catalog changed; refresh required");
                    } else {
                        revision = Some(page.revision.clone());
                    }
                    continuation = page.continuation;
                    offset += page.tracks.len() as u32;
                    let empty = page.tracks.is_empty();
                    ids.extend(page.tracks.iter().map(CatalogTrackRef::from));
                    if !page.has_more {
                        break;
                    }
                    anyhow::ensure!(!empty, "remote catalog window did not advance; refresh required");
                }
                ids
            }
            CompleteSourceDescriptor::Artist {
                catalog: Some(reference),
                artist_name,
                ..
            } if reference.scope.endpoint_id.is_some() => {
                let mut offset = 0;
                let mut ids = Vec::new();
                let mut revision = None;
                let mut continuation = None;
                loop {
                    let page = self
                        .get_artist_tracks(lianyin_share::structs::query::GetArtistTracksQuery {
                            continuation,
                            object_id: reference.object_id.clone(),
                            scope: reference.scope.clone(),
                            artist: artist_name.clone(),
                            offset,
                            limit: 500,
                            related_offset: 0,
                            related_limit: 1,
                        })
                        .await?;
                    if let Some(expected) = &revision {
                        anyhow::ensure!(expected == &page.revision, "remote catalog changed; refresh required");
                    } else {
                        revision = Some(page.revision.clone());
                    }
                    continuation = page.continuation;
                    offset += page.tracks.len() as u32;
                    let empty = page.tracks.is_empty();
                    ids.extend(page.tracks.iter().map(CatalogTrackRef::from));
                    if !page.has_more {
                        break;
                    }
                    anyhow::ensure!(!empty, "remote catalog window did not advance; refresh required");
                }
                ids
            }
            CompleteSourceDescriptor::RemoteLibrary {
                endpoint_id,
                library_id,
                include_children,
                play_scope,
                sort,
                visible_tracks,
                ..
            } => {
                if !visible_tracks.is_empty() && !include_children && matches!(play_scope, LibraryPlayScope::Directory)
                {
                    self.localize_tracks(Some(endpoint_id), visible_tracks).await?
                } else if let Some(queue) = self
                    .db
                    .find_queue_by_source(&SourceType::RemoteLibraryWorkspaceSnapshot, &source_filter)?
                {
                    self.db
                        .read_list_submission_entries(&queue.id)?
                        .into_iter()
                        .map(|(_, e)| CatalogTrackRef {
                            music_id: e.music_id,
                            member_id: e.local_member_id,
                        })
                        .collect()
                } else {
                    self.fetch_remote_library_tracks(endpoint_id, library_id, *include_children, sort)
                        .await?
                }
            }
            _ => self.db.resolve_complete_source_tracks(descriptor)?,
        };
        if music_ids.is_empty() {
            anyhow::bail!("Complete source resolved to an empty queue");
        }

        Ok((source_type, source_filter, queue_name, music_ids))
    }

    pub(super) async fn materialize_complete_source_queue(
        &self,
        zone_id: &str,
        descriptor: &CompleteSourceDescriptor,
    ) -> Result<(MusicList, crate::queue_working_order::QueueOrderPublicationPermit)> {
        let (source_type, source_filter, queue_name, tracks) = self.collect_complete_source_music(descriptor).await?;
        self.materialize_tracks(zone_id, source_type, source_filter, queue_name, tracks)
            .await
    }

    async fn materialize_tracks(
        &self,
        zone_id: &str,
        source_type: SourceType,
        source_filter: serde_json::Value,
        queue_name: String,
        music_ids: Vec<CatalogTrackRef>,
    ) -> Result<(MusicList, crate::queue_working_order::QueueOrderPublicationPermit)> {
        let started_at = Instant::now();
        let resolved_music_count = music_ids.len();
        let mark_remote_library_played = source_type == SourceType::RemoteLibraryWorkspaceSnapshot;
        let (mut queue, permit) = self
            .reuse_or_create_source_queue(
                zone_id,
                queue_name,
                source_type,
                source_filter,
                &self.prepare_zone_tracks(music_ids)?,
                SourceQueueReusePolicy::SameMembers,
            )
            .await?;
        if mark_remote_library_played && queue.creator.is_empty() {
            queue.creator = "played".to_string();
            self.music_player_controller
                .commit_selection(|| self.db.update_music_list(&queue))?;
        }
        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        if elapsed_ms > 500 {
            warn!(
                zone_id,
                queue_id = %queue.id,
                queue_source_type = ?queue.source_type,
                resolved_music_count,
                elapsed_ms,
                "materialize_complete_source_queue completed slowly"
            );
        } else {
            info!(
                zone_id,
                queue_id = %queue.id,
                queue_source_type = ?queue.source_type,
                resolved_music_count,
                elapsed_ms,
                "materialize_complete_source_queue completed"
            );
        }
        Ok((queue, permit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::player_state::ZoneControlAuthorityState;

    fn make_remote_meta(id: &MusicId, hash: &str) -> lianyin_share::structs::music::MusicMeta {
        let mut meta = lianyin_share::structs::music::MusicMeta::default();
        meta.id = id.clone();
        meta.hash = hash.to_string();
        meta
    }

    fn make_empty_remote_music(endpoints: Vec<RemoteSource>) -> Music {
        Music {
            meta: Default::default(),
            detail: Default::default(),
            private: lianyin_share::structs::music::MusicPrivate {
                origin: MusicOrigin::Remote { endpoints },
                ..Default::default()
            },
        }
    }

    fn make_status_lyrics(status: LyricsStatus) -> MusicLyrics {
        let requested = Uuid::now_v7().to_string().parse().expect("valid music id");
        let resolved = Uuid::now_v7().to_string().parse().expect("valid music id");
        match status {
            LyricsStatus::Empty => MusicLyrics::empty(requested, resolved),
            LyricsStatus::PermissionDenied => MusicLyrics::permission_denied(requested),
            LyricsStatus::Unsupported => MusicLyrics::unsupported_sentinel(
                requested,
                resolved,
                lianyin_share::structs::lyrics::LyricsFormat::Unknown,
                lianyin_share::structs::lyrics::LyricsParseStatus::Unsupported,
                "unsupported-test",
                1,
            ),
            LyricsStatus::Unavailable => MusicLyrics::unavailable(requested),
            LyricsStatus::Synced | LyricsStatus::Plain | LyricsStatus::ParseFailed => MusicLyrics {
                requested_music_id: requested,
                resolved_music_id: resolved,
                source_endpoint_id: None,
                source_auth_epoch: None,
                status,
                format: lianyin_share::structs::lyrics::LyricsFormat::Plain,
                source: lianyin_share::structs::lyrics::LyricsSource::Embedded,
                content_hash: "content-test".to_string(),
                parse_status: lianyin_share::structs::lyrics::LyricsParseStatus::Ok,
                lines: Vec::new(),
                plain_text: "lyrics".to_string(),
                updated_at_ms: 1,
            },
        }
    }

    #[test]
    fn remote_lyrics_candidates_use_first_stored_origin_as_exact_and_dedup_in_order() {
        let requested: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let other_a: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let other_b: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let music = make_empty_remote_music(vec![
            RemoteSource {
                endpoint_id: "endpoint-a".to_string(),
                remote_id: other_a.clone(),
            },
            RemoteSource {
                endpoint_id: "endpoint-b".to_string(),
                remote_id: requested.clone(),
            },
            RemoteSource {
                endpoint_id: "endpoint-a".to_string(),
                remote_id: other_a.clone(),
            },
            RemoteSource {
                endpoint_id: "endpoint-c".to_string(),
                remote_id: other_b.clone(),
            },
        ]);

        let candidates = remote_lyrics_candidates(&music);

        let ordered: Vec<_> = candidates
            .into_iter()
            .map(|candidate| {
                (
                    candidate.source.endpoint_id,
                    candidate.source.remote_id,
                    candidate.is_exact_origin,
                )
            })
            .collect();
        assert_eq!(
            ordered,
            vec![
                ("endpoint-a".to_string(), other_a, true),
                ("endpoint-b".to_string(), requested, false),
                ("endpoint-c".to_string(), other_b, false),
            ]
        );
    }

    #[test]
    fn no_content_lyrics_fold_is_deterministic() {
        let unavailable = make_status_lyrics(LyricsStatus::Unavailable);
        let empty = make_status_lyrics(LyricsStatus::Empty);
        let unsupported = make_status_lyrics(LyricsStatus::Unsupported);
        let denied = make_status_lyrics(LyricsStatus::PermissionDenied);

        let folded = prefer_no_content_lyrics(unavailable, empty);
        assert_eq!(folded.status, LyricsStatus::Empty);

        let folded = prefer_no_content_lyrics(folded, unsupported);
        assert_eq!(folded.status, LyricsStatus::Unsupported);

        let folded = prefer_no_content_lyrics(folded, denied);
        assert_eq!(folded.status, LyricsStatus::PermissionDenied);
    }

    #[test]
    fn exact_origin_empty_is_not_overridden_by_later_permission_denied() {
        let requested: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let resolved: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let unacquired = MusicLyrics::empty(requested.clone(), resolved.clone());
        assert_eq!(unacquired.source_endpoint_id, None);
        assert_eq!(unacquired.source_auth_epoch, None);
        let empty = adopt_remote_lyrics(unacquired, &requested, &resolved, "endpoint-a", 9);
        let mut denied = MusicLyrics::permission_denied(requested.clone());
        denied.resolved_music_id = resolved.clone();

        let mut fold = LyricsNoContentFold::new(requested, resolved);
        fold.push(empty, true);
        fold.push(denied, false);

        let result = fold.finish();
        assert_eq!(result.status, LyricsStatus::Empty);
        assert_eq!(result.source_endpoint_id.as_deref(), Some("endpoint-a"));
        assert_eq!(result.source_auth_epoch, Some(9));
    }

    #[test]
    fn exact_origin_unsupported_is_not_overridden_by_later_unavailable() {
        let requested: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let resolved: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let unsupported = MusicLyrics::unsupported_sentinel(
            requested.clone(),
            resolved.clone(),
            lianyin_share::structs::lyrics::LyricsFormat::Unknown,
            lianyin_share::structs::lyrics::LyricsParseStatus::Unsupported,
            "exact-unsupported-test",
            1,
        );
        let mut unavailable = MusicLyrics::unavailable(requested.clone());
        unavailable.resolved_music_id = resolved.clone();

        let mut fold = LyricsNoContentFold::new(requested, resolved);
        fold.push(unsupported, true);
        fold.push(unavailable, false);

        assert_eq!(fold.finish().status, LyricsStatus::Unsupported);
    }

    #[test]
    fn remote_permission_error_folds_to_permission_denied() {
        let requested: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let resolved: MusicId = Uuid::now_v7().to_string().parse().expect("valid music id");
        let error = anyhow::anyhow!("get_music_lyrics returned HTTP 403: permission denied");

        let lyrics = lyrics_from_remote_error(&error, &requested, &resolved);

        assert_eq!(lyrics.status, LyricsStatus::PermissionDenied);
        assert_eq!(lyrics.source_endpoint_id, None);
        assert_eq!(lyrics.source_auth_epoch, None);
        assert_eq!(lyrics.requested_music_id, requested);
        assert_eq!(lyrics.resolved_music_id, resolved);
    }

    #[test]
    fn remote_lyrics_adoption_preserves_content_and_binds_local_ids_and_source() {
        let requested = MusicId::new();
        let resolved = MusicId::new();
        let adopted = adopt_remote_lyrics(
            make_status_lyrics(LyricsStatus::Plain),
            &requested,
            &resolved,
            "endpoint-a",
            9,
        );
        assert_eq!(adopted.requested_music_id, requested);
        assert_eq!(adopted.resolved_music_id, resolved);
        assert_eq!(adopted.status, LyricsStatus::Plain);
        assert_eq!(adopted.plain_text, "lyrics");
        assert_eq!(adopted.source_endpoint_id.as_deref(), Some("endpoint-a"));
        assert_eq!(adopted.source_auth_epoch, Some(9));
    }

    #[test]
    fn remote_scrape_batches_split_six_ids_into_five_plus_one() {
        let ids: Vec<MusicId> = (0..6)
            .map(|_| Uuid::now_v7().to_string().parse().expect("valid music id"))
            .collect();

        let chunks = remote_scrape_batches(&ids);

        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 5);
        assert_eq!(chunks[1].len(), 1);
        assert_eq!(chunks[0][0], ids[0]);
        assert_eq!(chunks[1][0], ids[5]);
    }

    #[test]
    fn remote_scrape_mapping_uses_requested_ids_instead_of_response_order() {
        use crate::handler::remote_music::map_available_summaries;
        use lianyin_share::structs::request::SharedMusicSummary;
        let requested_a = MusicId::new();
        let requested_b = MusicId::new();
        let canonical_a = MusicId::new();
        let canonical_b = MusicId::new();
        let mapped = map_available_summaries(
            &[requested_a.clone(), requested_b.clone()],
            &[
                SharedMusicSummary {
                    catalog_metadata: None,
                    known_empty_groups: Vec::new(),
                    requested_music_id: requested_b.clone(),
                    resolved_music_id: canonical_b.clone(),
                    meta: make_remote_meta(&canonical_b, ""),
                },
                SharedMusicSummary {
                    catalog_metadata: None,
                    known_empty_groups: Vec::new(),
                    requested_music_id: requested_a.clone(),
                    resolved_music_id: canonical_a.clone(),
                    meta: make_remote_meta(&canonical_a, ""),
                },
            ],
        )
        .unwrap();
        assert_eq!(mapped[&requested_a].meta.id, canonical_a);
        assert_eq!(mapped[&requested_b].meta.id, canonical_b);
    }

    #[test]
    fn remote_scrape_call_layer_keeps_partial_response_and_duplicate_requested_slots() {
        use lianyin_share::structs::request::SharedMusicSummary;
        let temp_dir = tempfile::tempdir().unwrap();
        let db = crate::db::AppDb::new_for_test(temp_dir.path()).unwrap();
        let requested = MusicId::new();
        let missing = MusicId::new();
        let resolved = MusicId::new();
        let localized = localize_summaries(
            &db,
            "endpoint-a",
            &[requested.clone(), missing.clone(), requested.clone()],
            &[SharedMusicSummary {
                catalog_metadata: None,
                known_empty_groups: Vec::new(),
                requested_music_id: requested.clone(),
                resolved_music_id: resolved.clone(),
                meta: make_remote_meta(&resolved, ""),
            }],
        )
        .unwrap();
        let local_id = localized.local_ids_by_requested[&requested].clone();
        assert!(!localized.local_ids_by_requested.contains_key(&missing));
        let aliases = db
            .get_local_ids_by_remote_ids("endpoint-a", &[requested.as_str(), resolved.as_str(), missing.as_str()])
            .unwrap();
        assert_eq!(aliases.get(requested.as_str()), Some(&local_id));
        assert_eq!(aliases.get(resolved.as_str()), Some(&local_id));
        assert!(!aliases.contains_key(missing.as_str()));
        assert_eq!(db.get_list_music(vec![local_id]).unwrap().len(), 1);
    }

    #[test]
    fn search_window_fallback_complete_window_preserves_order() {
        let selected: MusicId = Uuid::now_v7().to_string().parse().expect("valid selected id");
        let first: MusicId = Uuid::now_v7().to_string().parse().expect("valid first id");
        let last: MusicId = Uuid::now_v7().to_string().parse().expect("valid last id");
        let expected = vec![first, selected.clone(), last];

        let actual = search_window_or_target(&selected, Ok(expected.clone()), |_| {});

        assert_eq!(actual, expected);
    }

    #[test]
    fn search_window_fallback_window_failure_uses_only_localized_target() {
        let selected: MusicId = Uuid::now_v7().to_string().parse().expect("valid selected id");
        let mut warning_count = 0;

        let actual = search_window_or_target(
            &selected,
            Err(anyhow!("another remote window item is unavailable")),
            |_| warning_count += 1,
        );

        assert_eq!(actual, vec![selected]);
        assert_eq!(warning_count, 1);
    }

    #[test]
    fn search_window_fallback_missing_selected_target_remains_error() {
        let error = required_localized_search_target(Vec::new())
            .expect_err("missing selected target must not reach window fallback");

        assert!(error.to_string().contains("Search music could not be localized"));
    }

    #[test]
    fn play_music_requires_same_authority_as_playback_actions() {
        let authority = ZoneControlAuthorityState::Active {
            target: crate::test_harness::zone_target("zone-authority".to_string()),
        };

        assert_eq!(
            Handler::resolve_playback_action_authority(
                &authority,
                "zone-requested",
                "play",
                crate::test_harness::zone_target("").host_endpoint_id
            )
            .unwrap(),
            "zone-authority"
        );

        let frozen = ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::test_harness::zone_target("zone-last".to_string())),
        };
        let error = Handler::resolve_playback_action_authority(
            &frozen,
            "zone-requested",
            "play",
            crate::test_harness::zone_target("").host_endpoint_id,
        )
        .unwrap_err();
        assert!(error.to_string().contains("last zone zone-last"));
    }
}
