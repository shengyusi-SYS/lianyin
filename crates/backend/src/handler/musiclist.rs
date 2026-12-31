//! # Musiclist 模块
//!
//! 提供歌单（Collection）相关的处理方法。
//!
//! ## 方法列表
//!
//! - [`Handler::get_musiclists_meta`] - 获取所有歌单
//! - [`Handler::get_musiclist`] - 获取指定歌单
//! - [`Handler::play_musiclist`] - 播放指定歌单
//! - [`Handler::update_musiclist`] - 更新歌单信息
//! - [`Handler::delete_musiclist`] - 删除歌单

pub(crate) use crate::db::{MusiclistDeletePolicy, musiclist_delete_policy};
use anyhow::{Result, anyhow};
use lianyin_share::structs::{
    emit::{EmitSenderTrait, MusiclistChangeKind, MusiclistChangedMsg},
    invoke::{
        AppendMusiclistEntryInvoke, AppendMusiclistEntryReturn, CreateMusiclistInvoke, CreateMusiclistReturn,
        DeleteMusiclistInvoke, DeleteMusiclistReturn, EditMusiclistFieldsInvoke, FavoritedMusiclistInfo,
        GetFavoritedMusiclistsReturn, GetMusicLikeStateInvoke, GetMusicLikeStateReturn, GetMusiclistEntriesInvoke,
        GetMusiclistEntriesReturn, GetMusiclistInvoke, GetMusiclistReturn, GetMusiclistsReturn, LianYinlistInvoke,
        MoveMusiclistEntryInvoke, RemoveMusiclistEntryInvoke, SavePlaylistAsMusiclistInvoke,
        SavePlaylistAsMusiclistReturn, SetMusicLikedInvoke, SetMusicLikedReturn, UpdateMusiclistInvoke,
        UpdateMusiclistReturn,
    },
    music::{MusicId, MusicListEntryId},
    music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
    musiclist_display::MusicListDisplayMeta,
    public_musiclist::public_musiclist_payload,
    query::PlayCursor,
    sharing::{
        FavoritedSyncMetaDto, SharedContentMode, SharedContentType, SharingAction, SharingNotification,
        SharingNotificationData,
    },
    zone_control::{ZoneCommandError, ZoneQueueSubmission},
};
use tracing::debug;
use uuid::Uuid;

use crate::handler::PreciseGrantEntryPoint;

use super::{
    Handler,
    playlist::{SourceQueueReusePolicy, queue_name_for_musiclist},
};

pub(crate) const SAVE_PLAYLIST_AS_MUSICLIST_EMPTY: &str = "save_playlist_as_musiclist_empty";

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SubscriberPreflightFailure {
    LookupFailed,
    EndpointUnavailable,
}

pub(crate) fn musiclist_queue_source_filter(musiclist_id: &str) -> serde_json::Value {
    serde_json::json!({
        "musiclist_id": musiclist_id,
    })
}

fn musiclist_sharing_notification(
    musiclist_id: String,
    action: SharingAction,
    updated_data: Option<MusicList>,
) -> SharingNotification {
    SharingNotification {
        content_type: SharedContentType::Musiclist,
        content_id: musiclist_id,
        action,
        updated_at: chrono::Utc::now(),
        updated_data: updated_data
            .as_ref()
            .map(public_musiclist_payload)
            .map(SharingNotificationData::Musiclist),
    }
}

#[cfg(test)]
fn build_queue_from_musiclist(musiclist: &MusicList, queue_id: String, music_count: usize) -> MusicList {
    MusicList {
        id: queue_id,
        kind: ListKind::Queue,
        name: queue_name_for_musiclist(&musiclist.name),
        cover: musiclist.cover.clone(),
        source_type: SourceType::Explicit,
        source_filter: Some(musiclist_queue_source_filter(&musiclist.id)),
        music_count: music_count as i64,
        ..Default::default()
    }
}

fn build_saved_collection(name: &str, music_count: usize) -> MusicList {
    MusicList {
        id: Uuid::now_v7().to_string(),
        kind: ListKind::Collection,
        name: name.to_string(),
        cover: String::new(),
        source_type: SourceType::Explicit,
        shared: false,
        music_count: music_count as i64,
        sort_by: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        ..Default::default()
    }
}

fn apply_musiclist_user_edit(existing: &MusicList, incoming: MusicList, can_rename: bool) -> MusicList {
    let mut updated = existing.clone();
    if is_favorited_musiclist(existing) {
        updated.note = incoming.note;
        return updated;
    }

    if can_rename {
        updated.name = incoming.name;
    }
    updated.description = incoming.description;
    updated.note = incoming.note;
    updated.cover = incoming.cover;
    updated.sort_by = incoming.sort_by;
    updated.sort_order = incoming.sort_order;
    updated
}

fn normalize_musiclist_user_edit(existing: &MusicList, mut incoming: MusicList, can_rename: bool) -> Result<MusicList> {
    if is_favorited_musiclist(existing) {
        incoming.note = lianyin_share::user_text::normalize_note(&incoming.note)?;
        return Ok(apply_musiclist_user_edit(existing, incoming, can_rename));
    }

    if can_rename {
        incoming.name = lianyin_share::user_text::normalize_required_name(&incoming.name)?;
    }
    incoming.description = lianyin_share::user_text::normalize_description(&incoming.description)?;
    incoming.note = lianyin_share::user_text::normalize_note(&incoming.note)?;
    Ok(apply_musiclist_user_edit(existing, incoming, can_rename))
}

// Decode outside the cover lock. Retention must see either the old state or the
// published file and its committed reference together.
async fn commit_musiclist_with_cover<T>(
    mut list: MusicList,
    path: Option<String>,
    commit: impl FnOnce(MusicList) -> Result<T>,
) -> Result<T> {
    let asset = if let Some(path) = path {
        if list.kind != ListKind::Collection
            || !list.is_visible
            || list.source_type != SourceType::Explicit
            || is_favorited_musiclist(&list)
        {
            anyhow::bail!("musiclist_cover_upload_unsupported");
        }
        Some(
            tokio::task::spawn_blocking(move || lianyin_media::import_musiclist_cover(std::path::Path::new(&path)))
                .await
                .map_err(|_| anyhow!("musiclist_cover_processing_failed"))??,
        )
    } else {
        None
    };
    if asset.is_none() && list.cover.is_empty() {
        return commit(list);
    }
    let files = lianyin_share::cover::cover_files()?;
    if let Some(asset) = asset {
        files.publish(&asset.cover_hash, &asset.webp_bytes)?;
        list.cover = asset.cover_hash;
    }
    commit(list)
}

fn is_favorited_musiclist(musiclist: &MusicList) -> bool {
    musiclist.kind == ListKind::Collection
        && (musiclist.source_mode.as_deref() == Some("Favorited")
            || musiclist
                .source_data
                .as_ref()
                .is_some_and(|source| source.mode == SharedContentMode::Favorited))
}

#[cfg(test)]
fn public_musiclist_edit_changed(before: &MusicList, after: &MusicList) -> bool {
    before.name != after.name
        || before.description != after.description
        || before.cover != after.cover
        || before.sort_by != after.sort_by
        || before.sort_order != after.sort_order
}

#[cfg(test)]
static MUSIC_LIKE_PUBLICATION_TEST_BARRIER: std::sync::OnceLock<
    std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<tokio::sync::oneshot::Sender<()>>>>,
> = std::sync::OnceLock::new();

#[cfg(test)]
static MUSICLIST_USER_EDIT_TEST_BARRIER: std::sync::OnceLock<
    std::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<tokio::sync::oneshot::Sender<()>>>>,
> = std::sync::OnceLock::new();

#[cfg(test)]
fn install_music_like_publication_test_barrier()
-> tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<()>> {
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    *MUSIC_LIKE_PUBLICATION_TEST_BARRIER
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("music like publication test barrier lock") = Some(sender);
    receiver
}

#[cfg(test)]
async fn wait_at_music_like_publication_test_barrier() {
    let sender = MUSIC_LIKE_PUBLICATION_TEST_BARRIER
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("music like publication test barrier lock")
        .take();
    let Some(sender) = sender else {
        return;
    };
    let (release_sender, release_receiver) = tokio::sync::oneshot::channel();
    if sender.send(release_sender).is_ok() {
        let _ = release_receiver.await;
    }
}

#[cfg(test)]
fn install_musiclist_user_edit_test_barrier() -> tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<()>>
{
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    *MUSICLIST_USER_EDIT_TEST_BARRIER
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("musiclist user edit test barrier lock") = Some(sender);
    receiver
}

#[cfg(test)]
async fn wait_at_musiclist_user_edit_test_barrier() {
    let sender = MUSICLIST_USER_EDIT_TEST_BARRIER
        .get_or_init(|| std::sync::Mutex::new(None))
        .lock()
        .expect("musiclist user edit test barrier lock")
        .take();
    let Some(sender) = sender else {
        return;
    };
    let (release_sender, release_receiver) = tokio::sync::oneshot::channel();
    if sender.send(release_sender).is_ok() {
        let _ = release_receiver.await;
    }
}

impl Handler {
    pub async fn get_musiclist_entries(&self, params: GetMusiclistEntriesInvoke) -> Result<GetMusiclistEntriesReturn> {
        self.db
            .query_musiclist_entries(&params.musiclist_id, params.offset, params.limit)
    }

    pub async fn append_musiclist_entry(
        &self,
        params: AppendMusiclistEntryInvoke,
    ) -> Result<AppendMusiclistEntryReturn> {
        let commit =
            self.db
                .append_musiclist_selection(&params.musiclist_id, &params.music_id, params.selection.as_ref())?;
        self.publish_musiclist_entry_mutation(&params.musiclist_id, commit)
            .await;
        Ok(())
    }

    pub async fn remove_musiclist_entry(&self, params: RemoveMusiclistEntryInvoke) -> Result<()> {
        let commit = self.db.remove_musiclist_entry(&params.musiclist_id, &params.entry_id)?;
        self.publish_musiclist_entry_mutation(&params.musiclist_id, commit)
            .await;
        Ok(())
    }

    pub async fn move_musiclist_entry(&self, params: MoveMusiclistEntryInvoke) -> Result<()> {
        let commit = self
            .db
            .move_musiclist_entry(&params.musiclist_id, &params.entry_id, &params.target)?;
        self.publish_musiclist_entry_mutation(&params.musiclist_id, commit)
            .await;
        Ok(())
    }

    async fn publish_musiclist_entry_mutation(
        &self,
        musiclist_id: &str,
        commit: crate::db::MusiclistEntryMutationCommit,
    ) {
        self.publish_musiclist_entry_mutation_inner(musiclist_id, commit).await;
    }

    async fn publish_musiclist_entry_mutation_inner(
        &self,
        musiclist_id: &str,
        commit: crate::db::MusiclistEntryMutationCommit,
    ) {
        if !commit.changed {
            return;
        }
        if commit
            .publication_meta
            .as_ref()
            .is_some_and(|meta| meta.music_list.shared && meta.music_list.can_be_shared())
        {
            self.broadcast_to_subscribers(
                "musiclist",
                musiclist_id,
                musiclist_sharing_notification(musiclist_id.to_string(), SharingAction::Updated, None),
                None,
            )
            .await;
        }
        let message = MusiclistChangedMsg {
            kind: MusiclistChangeKind::Updated,
            musiclist_id: musiclist_id.to_string(),
            musiclist: commit.publication_meta,
        };
        self.emit_sender.musiclist_changed(message).await;
    }

    pub(crate) fn musiclist_can_rename(&self, musiclist: &MusicList) -> Result<bool> {
        Ok(!self.db.is_default_favorites_musiclist_id(&musiclist.id)? && !is_favorited_musiclist(musiclist))
    }

    pub async fn get_music_like_state(&self, params: GetMusicLikeStateInvoke) -> Result<GetMusicLikeStateReturn> {
        self.db.selected_like_state(&params.music_id, params.selection.as_ref())
    }

    pub async fn set_music_liked(&self, params: SetMusicLikedInvoke) -> Result<SetMusicLikedReturn> {
        let result = self
            .db
            .set_selected_liked(&params.music_id, params.is_liked, params.selection.as_ref())?;
        let crate::db::SetMusicLikedDbResult {
            outcome,
            publication_meta,
        } = result;
        let SetMusicLikedReturn::Applied { state, changed: true } = &outcome else {
            return Ok(outcome);
        };

        let display_meta = publication_meta;
        #[cfg(test)]
        wait_at_music_like_publication_test_barrier().await;
        if display_meta
            .as_ref()
            .is_some_and(|meta| meta.music_list.shared && meta.music_list.can_be_shared())
        {
            self.broadcast_to_subscribers(
                "musiclist",
                &state.musiclist_id,
                musiclist_sharing_notification(state.musiclist_id.clone(), SharingAction::Updated, None),
                None,
            )
            .await;
        }
        self.emit_sender
            .musiclist_changed(MusiclistChangedMsg {
                kind: MusiclistChangeKind::Updated,
                musiclist_id: state.musiclist_id.clone(),
                musiclist: display_meta,
            })
            .await;
        Ok(outcome)
    }

    #[cfg(test)]
    fn install_music_like_publication_test_barrier()
    -> tokio::sync::mpsc::UnboundedReceiver<tokio::sync::oneshot::Sender<()>> {
        install_music_like_publication_test_barrier()
    }

    fn collect_musiclist_submission(
        &self,
        musiclist: &MusicList,
        source_entries: &[(MusicListEntryId, MusicId)],
    ) -> Result<ZoneQueueSubmission> {
        let entries = self.db.read_list_submission_entries(&musiclist.id)?;
        anyhow::ensure!(
            entries.len() == source_entries.len()
                && entries
                    .iter()
                    .zip(source_entries)
                    .all(|((id, entry), (expected_id, expected_music))| id == expected_id
                        && &entry.music_id == expected_music),
            "musiclist_content_changed"
        );
        self.prepare_zone_queue_submission(entries.into_iter().map(|(_, entry)| entry).collect())
    }

    /// Collect occurrences without creating a playback Queue or rebinding control.
    pub(super) fn collect_musiclist_selection_content(
        &self,
        musiclist_id: &str,
        selected: Option<(&MusicListEntryId, &MusicId)>,
    ) -> Result<(
        String,
        ZoneQueueSubmission,
        usize,
        lianyin_share::structs::zone_control::ZoneQueueSource,
    )> {
        let musiclist = self
            .db
            .get_music_list_for_playback(musiclist_id)?
            .ok_or_else(|| anyhow!("Musiclist with ID {} not found", musiclist_id))?;
        let entries = self.db.get_list_entries(musiclist_id)?;
        anyhow::ensure!(!entries.is_empty(), "Musiclist {} is empty", musiclist_id);
        let selected_index = selected
            .map(|(entry_id, music_id)| {
                entries
                    .iter()
                    .position(|(entry, music)| entry == entry_id && music == music_id)
                    .ok_or_else(|| anyhow!(ZoneCommandError::StaleEntry))
            })
            .transpose()?
            .unwrap_or(0);
        let content = self.collect_musiclist_submission(&musiclist, &entries)?;
        let source = lianyin_share::structs::zone_control::ZoneQueueSource::from_scope(
            self.local_endpoint_id().parse()?,
            SourceType::Explicit,
            musiclist_queue_source_filter(musiclist_id),
            if selected.is_some() {
                SourceQueueReusePolicy::SameBaselineSequence
            } else {
                SourceQueueReusePolicy::SameMembers
            },
        )?;
        Ok((
            queue_name_for_musiclist(&musiclist.name),
            content,
            selected_index,
            source,
        ))
    }

    pub(crate) async fn get_or_create_queue_for_musiclist(
        &self,
        current_zone_id: &str,
        musiclist: &MusicList,
        source_entries: &[(MusicListEntryId, MusicId)],
        selected_entry_id: Option<&MusicListEntryId>,
    ) -> Result<(
        MusicList,
        Option<PlayCursor>,
        crate::queue_working_order::QueueOrderPublicationPermit,
    )> {
        let selected_index = selected_entry_id
            .map(|selected| {
                source_entries
                    .iter()
                    .position(|(entry_id, _)| entry_id == selected)
                    .ok_or_else(|| anyhow!("Musiclist entry {} not found in {}", selected, musiclist.id))
            })
            .transpose()?;
        let policy = if selected_index.is_some() {
            SourceQueueReusePolicy::SameBaselineSequence
        } else {
            SourceQueueReusePolicy::SameMembers
        };
        let music_ids = source_entries
            .iter()
            .map(|(_, music_id)| music_id.clone())
            .collect::<Vec<_>>();
        let content = self.collect_musiclist_submission(musiclist, source_entries)?;
        let source_filter = musiclist_queue_source_filter(&musiclist.id);
        let (mut queue, permit) = self
            .reuse_or_create_source_queue(
                current_zone_id,
                queue_name_for_musiclist(&musiclist.name),
                SourceType::Explicit,
                source_filter,
                &content,
                policy,
            )
            .await?;
        if queue.cover != musiclist.cover {
            queue.cover = musiclist.cover.clone();
            self.music_player_controller
                .commit_selection(|| self.db.update_music_list(&queue))?;
        }
        debug!(list_id = %queue.id, musiclist_id = %musiclist.id, count = music_ids.len(), "Prepared musiclist playback queue");
        let cursor = selected_index
            .map(|index| {
                let baseline_entries = self.db.get_list_entry_ids(&queue.id)?;
                let entry_id = baseline_entries
                    .get(index)
                    .cloned()
                    .ok_or_else(|| anyhow!("Queue {} has no mapped entry at {}", queue.id, index))?;
                Ok::<_, anyhow::Error>(PlayCursor::ExplicitEntry { entry_id })
            })
            .transpose()?;
        Ok((queue, cursor, permit))
    }

    /// 获取所有歌单（Collection）
    #[tracing::instrument(skip_all)]
    pub async fn get_musiclists_meta(&self) -> Result<GetMusiclistsReturn> {
        debug!("Received get_musiclists_meta request");
        let collections = self.db.get_local_collection_display_metas()?;
        Ok(collections)
    }

    /// 获取所有收藏的歌单
    #[tracing::instrument(skip_all)]
    pub async fn get_favorited_musiclists(&self) -> Result<GetFavoritedMusiclistsReturn> {
        debug!("Received get_favorited_musiclists request");
        let collections = self.db.get_favorited_collection_display_metas()?;
        Ok(collections
            .into_iter()
            .filter_map(|m| {
                let source = m.music_list.source_data.clone()?;
                let sync_meta = FavoritedSyncMetaDto::from_source(&source).unwrap_or_default();
                Some(FavoritedMusiclistInfo {
                    meta: m,
                    source,
                    sync_meta,
                })
            })
            .collect())
    }

    /// 获取指定歌单的完整信息（含关联的 music_ids）
    pub async fn get_musiclist(&self, params: GetMusiclistInvoke) -> Result<GetMusiclistReturn> {
        debug!(musiclist_id = %params.id, "Received get_musiclist request");
        let musiclist = self
            .db
            .get_music_list_display_meta_for_detail(&params.id)?
            .ok_or_else(|| anyhow!("Musiclist with ID {} not found", params.id))?;
        if musiclist.music_list.kind != ListKind::Collection {
            anyhow::bail!("expected a playlist, got a playback queue");
        }
        let music_ids = self.db.get_list_music_ids(&params.id)?;
        let default_musiclist_id = crate::db::default_favorites_musiclist_id(&self.db)?;
        let can_delete =
            musiclist_delete_policy(&musiclist.music_list, &default_musiclist_id) == MusiclistDeletePolicy::Allowed;
        let can_rename = self.musiclist_can_rename(&musiclist.music_list)?;
        Ok(GetMusiclistReturn {
            music_list: musiclist.music_list,
            music_ids,
            resolved_cover_hash: musiclist.resolved_cover_hash,
            can_delete,
            can_rename,
        })
    }

    /// 创建歌单
    #[tracing::instrument(skip_all)]
    pub async fn create_musiclist(&self, params: CreateMusiclistInvoke) -> Result<CreateMusiclistReturn> {
        let name = lianyin_share::user_text::normalize_required_name(&params.name)?;
        let description = lianyin_share::user_text::normalize_description(&params.description)?;
        let note = lianyin_share::user_text::normalize_note(&params.note)?;

        let musiclist = MusicList {
            id: Uuid::now_v7().to_string(),
            kind: ListKind::Collection,
            name,
            description,
            note,
            source_type: SourceType::Explicit,
            shared: false,
            music_count: 0,
            ..Default::default()
        };

        let musiclist = commit_musiclist_with_cover(musiclist, params.cover_upload_path, |list| {
            self.db.create_music_list(&list)?;
            Ok(list)
        })
        .await?;

        self.emit_sender
            .musiclist_changed(MusiclistChangedMsg {
                kind: MusiclistChangeKind::Created,
                musiclist_id: musiclist.id.clone(),
                musiclist: Some(MusicListDisplayMeta {
                    music_list: musiclist.clone(),
                    resolved_cover_hash: musiclist.cover.clone(),
                }),
            })
            .await;

        Ok(CreateMusiclistReturn { musiclist })
    }

    #[tracing::instrument(skip_all, fields(playlist_id = %params.queue.queue_id))]
    pub async fn save_playlist_as_musiclist(
        &self,
        params: SavePlaylistAsMusiclistInvoke,
    ) -> Result<SavePlaylistAsMusiclistReturn> {
        let name = lianyin_share::user_text::normalize_required_name(&params.name)?;

        let content = self
            .collect_zone_queue_content(params.queue, params.expected_version)
            .await?;
        if content.entry_ids.is_empty() {
            return Err(anyhow!(SAVE_PLAYLIST_AS_MUSICLIST_EMPTY));
        }
        let submission = self.prepare_zone_queue_content(content).await?;
        let musiclist = build_saved_collection(&name, submission.entries.len());
        self.db
            .replace_list_submission_tx(&musiclist, &submission, self.local_endpoint_id().parse()?)?;

        self.emit_sender
            .musiclist_changed(MusiclistChangedMsg {
                kind: MusiclistChangeKind::Created,
                musiclist_id: musiclist.id.clone(),
                musiclist: Some(MusicListDisplayMeta {
                    music_list: musiclist.clone(),
                    resolved_cover_hash: String::new(),
                }),
            })
            .await;

        Ok(SavePlaylistAsMusiclistReturn { musiclist })
    }

    /// 播放指定歌单
    pub(crate) async fn prepare_play_musiclist(&self, params: LianYinlistInvoke) -> Result<()> {
        let musiclist_id = params.musiclist_id;
        debug!(musiclist_id, "Received play_musiclist request");

        // 1. 获取歌单信息
        let musiclist = self
            .db
            .get_music_list_for_playback(&musiclist_id)?
            .ok_or(anyhow!("Musiclist with ID {} not found", musiclist_id))?;
        debug!(musiclist_id, "Musiclist found");

        // 2. 查询歌单中的曲目
        let entries = self.db.get_list_entries(&musiclist_id)?;
        if entries.is_empty() {
            return Err(anyhow!("Musiclist {} is empty", musiclist_id));
        }
        debug!(count = entries.len(), "Found music files to play");

        let current_zone_id = self
            .require_control_authority_for_playback_action(&params.guard.target.zone_id, "play")
            .await?;

        // 3. 创建或复用带来源记录的 Queue MusicList
        let (ml, _, publication_permit) = self
            .get_or_create_queue_for_musiclist(current_zone_id.as_str(), &musiclist, &entries, None)
            .await?;
        self.emit_playlists_changed_snapshot().await?;
        let queue_id = ml.id.clone();

        // 4. 加载 MusicList 并开始播放
        self.queue_working_order_runtime
            .set_workspace_current_queue_for_selection(
                current_zone_id.clone(),
                ml.id.clone(),
                self.music_player_controller.selection_guard(),
            )
            .await?;
        self.persist_zone_workspace_state(current_zone_id.as_str()).await?;
        let queue_entries = self
            .ordered_entries_for_view(
                &ml.id,
                lianyin_share::structs::playlist_order::ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            )
            .await?;
        let start_music_id = queue_entries.first().map(|entry| entry.music.id.clone());
        let start_play_cursor =
            queue_entries
                .first()
                .map(|entry| lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                    entry_id: entry.entry_id.clone(),
                });
        self.load_queue_playlist_order_into_zone(
            current_zone_id.as_str(),
            ml,
            &queue_entries,
            start_music_id,
            start_play_cursor,
            publication_permit,
        )
        .await?;
        self.play_with_operation_gate(current_zone_id.clone(), PreciseGrantEntryPoint::MusiclistPlay)
            .await?;

        let mut publication_permit = self
            .queue_working_order_runtime
            .acquire_publication_permit(&queue_id)
            .await;
        self.best_effort_publish_queue_order_projection(&current_zone_id, &queue_id, &mut publication_permit)
            .await;

        debug!(musiclist_id, "Musiclist playback started on zone");
        Ok(())
    }

    /// 更新歌单信息
    pub async fn update_musiclist(&self, params: UpdateMusiclistInvoke) -> Result<UpdateMusiclistReturn> {
        let UpdateMusiclistInvoke {
            musiclist: incoming,
            cover_upload_path,
        } = params;
        let musiclist_id = incoming.id.clone();
        debug!(musiclist_id = %musiclist_id, "Received update_musiclist request");
        let existing = self
            .db
            .get_music_list(&musiclist_id)?
            .ok_or_else(|| anyhow!("Musiclist with ID {} not found", musiclist_id))?;
        let can_rename = self.musiclist_can_rename(&existing)?;
        let updated = normalize_musiclist_user_edit(&existing, incoming, can_rename)?;
        #[cfg(test)]
        wait_at_musiclist_user_edit_test_barrier().await;
        let commit = commit_musiclist_with_cover(updated, cover_upload_path, |list| {
            self.db.update_music_list_user_edit(&musiclist_id, |_| Ok(list))
        })
        .await?;
        self.publish_musiclist_edit(commit).await
    }

    /// Keep omitted fields, including a concurrently changed cover and sort order.
    pub async fn edit_musiclist_fields(&self, fields: EditMusiclistFieldsInvoke) -> Result<()> {
        let is_default = self.db.is_default_favorites_musiclist_id(&fields.musiclist_id)?;
        #[cfg(test)]
        wait_at_musiclist_user_edit_test_barrier().await;
        let commit = self.db.update_music_list_user_edit(&fields.musiclist_id, |current| {
            let favorite = is_favorited_musiclist(current);
            let mut edited = current.clone();
            if let Some(name) = fields.name {
                if is_default || favorite {
                    anyhow::bail!("musiclist_name_read_only");
                }
                edited.name = lianyin_share::user_text::normalize_required_name(&name)?;
            }
            if let Some(description) = fields.description {
                if favorite {
                    anyhow::bail!("musiclist_description_read_only");
                }
                edited.description = lianyin_share::user_text::normalize_description(&description)?;
            }
            if let Some(note) = fields.note {
                edited.note = lianyin_share::user_text::normalize_note(&note)?;
            }
            Ok(edited)
        })?;
        self.publish_musiclist_edit(commit).await
    }

    async fn publish_musiclist_edit(&self, commit: crate::db::MusiclistUserEditCommit) -> Result<()> {
        let updated = commit.musiclist;
        if commit.public_fields_changed && updated.shared && updated.can_be_shared() {
            self.broadcast_to_subscribers(
                "musiclist",
                &updated.id,
                musiclist_sharing_notification(updated.id.clone(), SharingAction::Updated, None),
                None,
            )
            .await;
        }

        let display_meta = self.db.get_music_list_display_meta(&updated.id)?;
        self.emit_sender
            .musiclist_changed(MusiclistChangedMsg {
                kind: MusiclistChangeKind::Updated,
                musiclist_id: updated.id.clone(),
                musiclist: display_meta,
            })
            .await;

        Ok(())
    }

    /// 删除歌单
    pub async fn delete_musiclist(&self, params: DeleteMusiclistInvoke) -> Result<DeleteMusiclistReturn> {
        let musiclist_id = params.musiclist_id;
        debug!(musiclist_id, "Received delete_musiclist request");
        let musiclist = self
            .db
            .get_music_list(&musiclist_id)?
            .ok_or_else(|| anyhow!("MusicList not found: {musiclist_id}"))?;
        let default_musiclist_id = crate::db::default_favorites_musiclist_id(&self.db)?;
        match musiclist_delete_policy(&musiclist, &default_musiclist_id) {
            MusiclistDeletePolicy::Allowed => {}
            MusiclistDeletePolicy::DefaultProtected => anyhow::bail!("default_musiclist_delete_forbidden"),
            MusiclistDeletePolicy::FavoritedRequiresUnfavorite => {
                anyhow::bail!("favorited_musiclist_requires_unfavorite")
            }
            MusiclistDeletePolicy::Unsupported => anyhow::bail!("musiclist_delete_unsupported"),
        }
        let deleted = self
            .db
            .delete_local_musiclist_tx(&musiclist_id, &default_musiclist_id)?;

        if deleted.musiclist.shared && deleted.musiclist.can_be_shared() {
            let notification =
                musiclist_sharing_notification(musiclist_id.clone(), SharingAction::Deleted, Some(deleted.musiclist));
            if let Some(endpoint_server) = self.endpoint() {
                for subscriber_id in deleted.subscriber_endpoint_ids {
                    let endpoint_server = endpoint_server.clone();
                    let notification = notification.clone();
                    tokio::spawn(async move {
                        if endpoint_server
                            .request_api()
                            .notify_sharing_update(&subscriber_id, notification)
                            .await
                            .is_err()
                        {
                            tracing::warn!("musiclist deletion subscriber notification failed");
                        }
                    });
                }
            }
        }

        self.emit_sender
            .musiclist_changed(MusiclistChangedMsg {
                kind: MusiclistChangeKind::Deleted,
                musiclist_id,
                musiclist: None,
            })
            .await;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{Arc, OnceLock},
        time::Duration,
    };

    use crate::{
        db::AppDb,
        db::sqlite_store::MusiclistRevisionRecord,
        device_access::DeviceAccessCoordinator,
        emit_sender::{EmitSender, EmitSenderArc},
        favorite_sync::revision_store::{MusiclistRevisionStatus, MusiclistRevisionStore},
        handler::{
            Handler, RemoteLibraryReadRuntime, cover_download::CoverDownloadManager, relay::RemoteStreamRelayStore,
            scrape::ScrapeScheduler,
        },
        lifecycle::network::NetworkRuntimeCell,
        music_player::{MusicPlayerController, types::SupervisorMessage},
        pending_requests::PendingRequestStore,
        queue_working_order::QueueWorkingOrderRuntime,
    };
    use lianyin_share::structs::{
        emit::{Emt, MusiclistChangeKind},
        invoke::{
            AppendMusiclistEntryInvoke, CreateMusiclistInvoke, DeleteMusiclistInvoke, EditMusiclistFieldsInvoke,
            GetListTracksInvoke, GetMusicLikeStateInvoke, GetMusicLikeStateReturn, GetMusiclistEntriesInvoke,
            GetMusiclistInvoke, MoveMusiclistEntryInvoke, RemoveMusiclistEntryInvoke, SavePlaylistAsMusiclistInvoke,
            SetMusicLikedInvoke, SetMusicLikedReturn, UpdateMusiclistInvoke,
        },
        music::{Music, MusicId, MusicMeta},
        music_list::{ListKind, MusicList, SortField, SortOrder, SourceType},
        playlist_order::PlaylistMoveTarget,
        sharing::{ContentSource, SharedContentMode, SharedContentType, SharingAction, SharingNotificationData},
    };
    use ractor::ActorRef;
    use serial_test::serial;
    use tokio::sync::{
        Mutex as AsyncMutex,
        mpsc::{UnboundedReceiver, unbounded_channel},
    };
    use uuid::Uuid;

    use super::{
        MusiclistDeletePolicy, apply_musiclist_user_edit, build_queue_from_musiclist, build_saved_collection,
        musiclist_delete_policy, musiclist_queue_source_filter, musiclist_sharing_notification,
        normalize_musiclist_user_edit, public_musiclist_edit_changed,
    };

    fn handler_test_lock() -> &'static AsyncMutex<()> {
        // Handler contexts share the globally registered music-player supervisor;
        // serialize lifecycle startup/shutdown even though each test uses an isolated AppDb.
        static LOCK: OnceLock<AsyncMutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| AsyncMutex::new(()))
    }

    struct HandlerTestContext {
        handler: Handler,
        _temp_dir: tempfile::TempDir,
        emit_sender: EmitSenderArc,
        emit_rx: UnboundedReceiver<Emt>,
    }

    impl HandlerTestContext {
        async fn new(name: &str) -> Self {
            Self::new_with_endpoint(name, false).await
        }

        async fn new_with_endpoint(name: &str, with_endpoint: bool) -> Self {
            let temp_dir = tempfile::Builder::new()
                .prefix(&format!("lianyin-musiclist-handler-test-{name}-"))
                .tempdir()
                .unwrap();
            let db = AppDb::new_for_test(temp_dir.path()).unwrap();
            let (emt_tx, emit_rx) = unbounded_channel();
            let emit_sender = Arc::new(EmitSender { emt_tx });
            let music_player_controller = MusicPlayerController::new().await.unwrap();
            music_player_controller
                .set_emit_sender(emit_sender.clone())
                .await
                .unwrap();
            let endpoint_server = crate::test_harness::handler_endpoint(&db, with_endpoint).await;
            let network = endpoint_server
                .as_ref()
                .map(|server| NetworkRuntimeCell::active(server.clone(), 0))
                .unwrap_or_else(NetworkRuntimeCell::disabled);
            let handler = Handler::new(
                db.clone(),
                endpoint_server,
                network,
                db.get_auth_identity().unwrap().secret_key().public().to_string(),
                0,
                emit_sender.clone(),
                music_player_controller,
                QueueWorkingOrderRuntime::new(),
                Arc::new(DeviceAccessCoordinator::new()),
                RemoteStreamRelayStore::new(),
                PendingRequestStore::new(),
                ScrapeScheduler::disabled_for_tests(db, emit_sender.clone()),
                Arc::new(CoverDownloadManager::new(emit_sender.clone())),
                RemoteLibraryReadRuntime::default(),
                crate::handler::new_lyrics_auth_epoch_runtime(),
            );
            Self {
                handler,
                _temp_dir: temp_dir,
                emit_sender,
                emit_rx,
            }
        }

        async fn cleanup(self) {
            let _ = self.handler.music_player_controller.shutdown().await;
            if let Some(supervisor) = ActorRef::<SupervisorMessage>::where_is("music_player_supervisor".to_string()) {
                let _ = supervisor.stop_and_wait(None, Some(Duration::from_secs(2))).await;
            }
            drop(self.emit_sender);
        }
    }

    fn content_source(origin_id: &str, mode: SharedContentMode) -> ContentSource {
        ContentSource {
            auto_update: true,
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: origin_id.to_string(),
            origin_display_name: "Remote A".to_string(),
            mode,
            ..Default::default()
        }
    }

    fn collection(id: &str, name: &str) -> MusicList {
        MusicList {
            id: id.to_string(),
            kind: ListKind::Collection,
            name: name.to_string(),
            source_type: SourceType::Explicit,
            ..Default::default()
        }
    }

    fn music_id() -> MusicId {
        Uuid::now_v7().into()
    }

    fn music(id: MusicId, title: &str, cover_hash: &str) -> Music {
        Music {
            meta: MusicMeta {
                id,
                hash: format!("hash-{title}"),
                title: title.to_string(),
                cover_hash: cover_hash.to_string(),
                origin_type: "Local".to_string(),
                ..Default::default()
            },
            ..Default::default()
        }
    }

    fn assert_single_musiclist_changed(emit_rx: &mut UnboundedReceiver<Emt>, musiclist_id: &str) {
        let Emt::MusiclistChanged(message) = emit_rx.try_recv().expect("real mutation emits MusiclistChanged") else {
            panic!("real mutation emitted wrong event")
        };
        assert_eq!(message.kind, MusiclistChangeKind::Updated);
        assert_eq!(message.musiclist_id, musiclist_id);
        assert!(emit_rx.try_recv().is_err(), "real mutation must emit exactly once");
    }

    #[tokio::test]
    #[serial]
    async fn musiclist_entry_handler_reads_and_mutates_exact_entries() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("entry-read-mutate").await;
        let list = collection("handler-entry-read-mutate", "Editable");
        let a = music(music_id(), "entry-a", "cover-a");
        let b = music(music_id(), "entry-b", "cover-b");
        ctx.handler.db.batch_insert_music(vec![a.clone(), b.clone()]).unwrap();
        ctx.handler
            .db
            .create_music_list_tx(&list, &[a.meta.id.clone(), b.meta.id.clone()])
            .unwrap();

        ctx.handler
            .append_musiclist_entry(AppendMusiclistEntryInvoke {
                selection: None,
                musiclist_id: list.id.clone(),
                music_id: a.meta.id.clone(),
            })
            .await
            .unwrap();
        assert_single_musiclist_changed(&mut ctx.emit_rx, &list.id);
        let entries = ctx
            .handler
            .get_musiclist_entries(GetMusiclistEntriesInvoke {
                musiclist_id: list.id.clone(),
                offset: 0,
                limit: 10,
            })
            .await
            .unwrap()
            .items;
        assert_eq!(
            entries.iter().map(|entry| &entry.music.id).collect::<Vec<_>>(),
            vec![&a.meta.id, &b.meta.id, &a.meta.id]
        );
        ctx.handler
            .remove_musiclist_entry(RemoveMusiclistEntryInvoke {
                musiclist_id: list.id.clone(),
                entry_id: entries[2].entry_id.clone(),
            })
            .await
            .unwrap();
        assert_single_musiclist_changed(&mut ctx.emit_rx, &list.id);
        ctx.handler
            .move_musiclist_entry(MoveMusiclistEntryInvoke {
                musiclist_id: list.id.clone(),
                entry_id: entries[1].entry_id.clone(),
                target: PlaylistMoveTarget::Head,
            })
            .await
            .unwrap();
        assert_single_musiclist_changed(&mut ctx.emit_rx, &list.id);
        let reread = ctx
            .handler
            .get_musiclist_entries(GetMusiclistEntriesInvoke {
                musiclist_id: list.id.clone(),
                offset: 0,
                limit: 10,
            })
            .await
            .unwrap();
        assert_eq!(
            reread.items.iter().map(|entry| &entry.music.id).collect::<Vec<_>>(),
            vec![&b.meta.id, &a.meta.id]
        );
        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn musiclist_entry_handler_rejects_non_editable_list_without_emit() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("entry-reject-no-emit").await;
        let track = music(music_id(), "entry-rejected", "");
        ctx.handler.db.batch_insert_music(vec![track.clone()]).unwrap();
        let default_id = crate::db::default_favorites_musiclist_id(&ctx.handler.db).unwrap();
        assert!(
            ctx.handler
                .append_musiclist_entry(AppendMusiclistEntryInvoke {
                    selection: None,
                    musiclist_id: default_id.clone(),
                    music_id: track.meta.id
                })
                .await
                .is_err()
        );
        assert!(
            ctx.handler
                .get_musiclist_entries(GetMusiclistEntriesInvoke {
                    musiclist_id: default_id,
                    offset: 0,
                    limit: 10
                })
                .await
                .unwrap()
                .items
                .is_empty()
        );
        assert!(ctx.emit_rx.try_recv().is_err());
        ctx.cleanup().await;
    }

    #[cfg(not(feature = "local-preview"))]
    include!("private_tests/musiclist.rs");

    #[tokio::test]
    #[serial]
    async fn music_like_handler_changed_emits_updated_meta_and_noop_stays_silent() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("liked-change-and-noop").await;
        let track = music(music_id(), "liked-track", "cover");
        ctx.handler.db.batch_insert_music(vec![track.clone()]).unwrap();

        let first = ctx
            .handler
            .set_music_liked(SetMusicLikedInvoke {
                selection: None,
                music_id: track.meta.id.clone(),
                is_liked: true,
            })
            .await
            .unwrap();
        let SetMusicLikedReturn::Applied { state, changed } = first else {
            panic!("localized track must be accepted")
        };
        assert!(changed);
        let Emt::MusiclistChanged(message) = ctx.emit_rx.try_recv().expect("changed like emits") else {
            panic!("changed like emitted wrong event")
        };
        assert_eq!(message.kind, MusiclistChangeKind::Updated);
        assert_eq!(message.musiclist_id, state.musiclist_id);
        assert_eq!(
            message
                .musiclist
                .expect("updated display meta")
                .music_list
                .baseline_revision,
            state.musiclist_revision
        );

        let second = ctx
            .handler
            .set_music_liked(SetMusicLikedInvoke {
                selection: None,
                music_id: track.meta.id.clone(),
                is_liked: true,
            })
            .await
            .unwrap();
        assert!(matches!(second, SetMusicLikedReturn::Applied { changed: false, .. }));
        assert!(ctx.emit_rx.try_recv().is_err(), "no-op must not emit");

        let unliked = ctx
            .handler
            .set_music_liked(SetMusicLikedInvoke {
                selection: None,
                music_id: track.meta.id,
                is_liked: false,
            })
            .await
            .unwrap();
        assert!(matches!(unliked, SetMusicLikedReturn::Applied { changed: true, .. }));
        let Emt::MusiclistChanged(message) = ctx.emit_rx.try_recv().expect("changed unlike emits") else {
            panic!("changed unlike emitted wrong event")
        };
        assert_eq!(message.kind, MusiclistChangeKind::Updated);
        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn music_like_handler_interleaved_writes_publish_their_own_transaction_snapshot() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("liked-publication-snapshot").await;
        let track = music(music_id(), "interleaved-liked-track", "cover");
        ctx.handler.db.batch_insert_music(vec![track.clone()]).unwrap();
        let mut barriers = Handler::install_music_like_publication_test_barrier();

        let first_handler = ctx.handler.clone();
        let first_music_id = track.meta.id.clone();
        let first_task = tokio::spawn(async move {
            first_handler
                .set_music_liked(SetMusicLikedInvoke {
                    selection: None,
                    music_id: first_music_id,
                    is_liked: true,
                })
                .await
        });
        let release_first = barriers
            .recv()
            .await
            .expect("first transaction reached publication boundary");

        let second = ctx
            .handler
            .set_music_liked(SetMusicLikedInvoke {
                selection: None,
                music_id: track.meta.id,
                is_liked: false,
            })
            .await
            .unwrap();
        let SetMusicLikedReturn::Applied {
            state: second_state,
            changed: true,
        } = second
        else {
            panic!("interleaved unlike must change state")
        };
        let second_message = loop {
            match ctx.emit_rx.try_recv().expect("second write emits first") {
                Emt::MusiclistChanged(message) => break message,
                _ => continue,
            }
        };
        assert_eq!(
            second_message
                .musiclist
                .expect("second write display meta")
                .music_list
                .baseline_revision,
            second_state.musiclist_revision
        );

        release_first.send(()).expect("release first publication");
        let first = first_task
            .await
            .expect("first task joins")
            .expect("first write succeeds");
        let SetMusicLikedReturn::Applied {
            state: first_state,
            changed: true,
        } = first
        else {
            panic!("first like must change state")
        };
        let first_message = loop {
            match ctx.emit_rx.try_recv().expect("first write emits after release") {
                Emt::MusiclistChanged(message) => break message,
                _ => continue,
            }
        };
        assert_eq!(
            first_message
                .musiclist
                .expect("first write display meta")
                .music_list
                .baseline_revision,
            first_state.musiclist_revision,
            "delayed publication must retain the first transaction's revision"
        );
        assert!(first_state.musiclist_revision < second_state.musiclist_revision);
        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn music_like_handler_query_preserves_typed_unavailable() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("liked-query-unavailable").await;
        let result = ctx
            .handler
            .get_music_like_state(GetMusicLikeStateInvoke {
                selection: None,
                music_id: music_id(),
            })
            .await
            .unwrap();
        assert!(matches!(result, GetMusicLikeStateReturn::Unavailable(_)));
        ctx.cleanup().await;
    }

    fn remote_musiclist_snapshot(id: &str, source_filter: Option<serde_json::Value>) -> MusicList {
        MusicList {
            id: id.to_string(),
            kind: ListKind::Collection,
            name: "Remote snapshot".to_string(),
            source_type: SourceType::RemoteMusiclistSnapshot,
            source_filter,
            sort_by: SortField::SortOrder,
            sort_order: SortOrder::Asc,
            is_visible: false,
            ..Default::default()
        }
    }

    #[test]
    fn musiclist_delete_policy_covers_the_complete_local_delete_matrix() {
        let default_id = "local-public-key:Favorites";
        let ordinary = collection("ordinary-local", "Ordinary");
        let mut shared = collection("shared-local", "Shared");
        shared.shared = true;
        let mut favorited = collection("favorited-local", "Favorited");
        favorited.source_mode = Some("Favorited".to_string());
        favorited.source_data = Some(content_source("remote-list", SharedContentMode::Favorited));
        let mut hidden = collection("hidden-local", "Hidden");
        hidden.is_visible = false;

        let cases = [
            (
                collection(default_id, "Favorites"),
                MusiclistDeletePolicy::DefaultProtected,
            ),
            (ordinary, MusiclistDeletePolicy::Allowed),
            (shared, MusiclistDeletePolicy::Allowed),
            (favorited, MusiclistDeletePolicy::FavoritedRequiresUnfavorite),
            (
                MusicList {
                    id: "queue".to_string(),
                    kind: ListKind::Queue,
                    source_type: SourceType::Explicit,
                    ..Default::default()
                },
                MusiclistDeletePolicy::Unsupported,
            ),
            (hidden, MusiclistDeletePolicy::Unsupported),
            (
                remote_musiclist_snapshot(
                    "remote-snapshot",
                    Some(serde_json::json!({
                        "endpoint_id": "endpoint-a", "musiclist_id": "remote-list"
                    })),
                ),
                MusiclistDeletePolicy::Unsupported,
            ),
        ];

        for (musiclist, expected) in cases {
            assert_eq!(
                musiclist_delete_policy(&musiclist, default_id),
                expected,
                "{}",
                musiclist.id
            );
        }
    }

    #[tokio::test]
    #[serial]
    async fn delete_musiclist_rejects_protected_and_unsupported_lists_without_writes() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("delete-policy-rejections").await;
        let default_id = crate::db::default_favorites_musiclist_id(&ctx.handler.db).unwrap();
        let mut favorited = collection("handler-favorited-delete", "Favorited");
        favorited.source_mode = Some("Favorited".to_string());
        favorited.source_data = Some(content_source("remote-list", SharedContentMode::Favorited));
        let queue = MusicList {
            id: "handler-queue-delete".to_string(),
            kind: ListKind::Queue,
            source_type: SourceType::Explicit,
            ..Default::default()
        };
        ctx.handler.db.create_music_list(&favorited).unwrap();
        ctx.handler.db.create_music_list(&queue).unwrap();

        for (id, stable_error) in [
            (default_id, "default_musiclist_delete_forbidden"),
            (favorited.id.clone(), "favorited_musiclist_requires_unfavorite"),
            (queue.id.clone(), "musiclist_delete_unsupported"),
        ] {
            let revision = MusiclistRevisionRecord {
                musiclist_id: id.clone(),
                revision_id: format!("sha256:{id}"),
                digest: format!("digest-{id}"),
                updated_at: 1,
            };
            ctx.handler.db.upsert_musiclist_revision(&revision).unwrap();
            ctx.handler
                .db
                .add_subscriber("musiclist", &id, "protected-endpoint")
                .unwrap();
            let before = ctx.handler.db.get_music_list(&id).unwrap();
            let error = ctx
                .handler
                .delete_musiclist(DeleteMusiclistInvoke {
                    musiclist_id: id.clone(),
                })
                .await
                .expect_err("policy rejection must be returned by the Handler");
            assert!(error.to_string().contains(stable_error), "{error:#}");
            assert_eq!(ctx.handler.db.get_music_list(&id).unwrap(), before);
            assert_eq!(ctx.handler.db.get_musiclist_revision(&id).unwrap(), Some(revision));
            assert_eq!(
                ctx.handler.db.get_subscribers("musiclist", &id).unwrap(),
                vec!["protected-endpoint"]
            );
            assert!(ctx.emit_rx.try_recv().is_err(), "rejected deletion must not emit");
        }
        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn delete_musiclist_deletes_an_ordinary_local_collection_and_emits_deleted() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("delete-local-success").await;
        let list = collection("handler-delete-local", "Delete me");
        ctx.handler.db.create_music_list(&list).unwrap();

        ctx.handler
            .delete_musiclist(DeleteMusiclistInvoke {
                musiclist_id: list.id.clone(),
            })
            .await
            .unwrap();

        assert!(ctx.handler.db.get_music_list(&list.id).unwrap().is_none());
        let Emt::MusiclistChanged(message) = ctx.emit_rx.try_recv().expect("successful delete must emit") else {
            panic!("successful delete emitted the wrong event")
        };
        assert_eq!(message.kind, MusiclistChangeKind::Deleted);
        assert_eq!(message.musiclist_id, list.id);
        assert!(message.musiclist.is_none());
        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn local_musiclist_handlers_filter_tabs_and_project_delete_policy() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("local-query-and-delete-projection").await;
        let default_id = crate::db::default_favorites_musiclist_id(&ctx.handler.db).unwrap();
        let ordinary = collection("handler-local-ordinary", "Ordinary");
        let mut favorited = collection("handler-local-favorited", "Favorited");
        favorited.source_mode = Some("Favorited".to_string());
        favorited.source_data = Some(content_source("remote-list", SharedContentMode::Favorited));
        let mut hidden = collection("handler-local-hidden", "Hidden");
        hidden.is_visible = false;
        let remote = remote_musiclist_snapshot(
            "handler-remote-snapshot",
            Some(serde_json::json!({
                "endpoint_id": "endpoint-a",
                "musiclist_id": "remote-list",
                "revision_id": "sha256:remote"
            })),
        );
        for musiclist in [&ordinary, &favorited, &hidden, &remote] {
            ctx.handler.db.create_music_list(musiclist).unwrap();
        }

        let queue = build_queue_from_musiclist(&ordinary, "visible-queue".into(), 0);
        ctx.handler.db.create_music_list(&queue).unwrap();
        assert!(
            ctx.handler
                .get_musiclist(GetMusiclistInvoke { id: queue.id.clone() })
                .await
                .is_err()
        );
        assert!(
            ctx.handler
                .edit_musiclist_fields(EditMusiclistFieldsInvoke {
                    musiclist_id: queue.id.clone(),
                    name: Some("not a playlist".into()),
                    description: None,
                    note: None
                })
                .await
                .is_err()
        );
        assert_eq!(
            ctx.handler.db.get_music_list(&queue.id).unwrap().unwrap().name,
            queue.name
        );

        let mut local_ids = ctx
            .handler
            .get_musiclists_meta()
            .await
            .unwrap()
            .into_iter()
            .map(|meta| meta.music_list.id)
            .collect::<Vec<_>>();
        local_ids.sort();
        let mut expected = vec![default_id.clone(), ordinary.id.clone()];
        expected.sort();
        assert_eq!(local_ids, expected);

        for (id, expected_can_delete) in [
            (ordinary.id.clone(), true),
            (default_id, false),
            (favorited.id.clone(), false),
            (remote.id.clone(), false),
        ] {
            let detail = ctx.handler.get_musiclist(GetMusiclistInvoke { id }).await.unwrap();
            assert_eq!(detail.can_delete, expected_can_delete);
        }
        assert!(
            ctx.handler
                .get_musiclist(GetMusiclistInvoke { id: hidden.id })
                .await
                .is_err(),
            "hidden local drafts have no detail projection and must fail closed"
        );
        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn default_favorites_rename_local_edit_preserves_name_and_projects_capability() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("default-rename-local").await;
        let default_id = crate::db::default_favorites_musiclist_id(&ctx.handler.db).unwrap();
        let existing = ctx.handler.db.get_music_list(&default_id).unwrap().unwrap();
        let mut incoming = existing.clone();
        incoming.name = "Renamed Favorites".to_string();
        incoming.description = "editable description".to_string();
        incoming.note = "editable note".to_string();
        incoming.cover = "editable-cover".to_string();
        incoming.sort_by = SortField::Album;
        incoming.sort_order = SortOrder::Desc;

        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: incoming,
                cover_upload_path: None,
            })
            .await
            .unwrap();

        let stored = ctx.handler.db.get_music_list(&default_id).unwrap().unwrap();
        assert_eq!(stored.name, existing.name);
        assert_eq!(stored.description, "editable description");
        assert_eq!(stored.note, "editable note");
        assert_eq!(stored.cover, "editable-cover");
        assert_eq!(stored.sort_by, SortField::Album);
        assert_eq!(stored.sort_order, SortOrder::Desc);
        let detail = ctx
            .handler
            .get_musiclist(GetMusiclistInvoke { id: default_id })
            .await
            .unwrap();
        assert!(!detail.can_delete);
        assert!(!detail.can_rename);

        let ordinary = collection("rename-capability-ordinary", "Ordinary");
        ctx.handler.db.create_music_list(&ordinary).unwrap();
        let ordinary_detail = ctx
            .handler
            .get_musiclist(GetMusiclistInvoke {
                id: ordinary.id.clone(),
            })
            .await
            .unwrap();
        assert!(ordinary_detail.can_rename);
        let mut ordinary_incoming = ordinary.clone();
        ordinary_incoming.name = "Ordinary Renamed".to_string();
        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: ordinary_incoming,
                cover_upload_path: None,
            })
            .await
            .unwrap();
        assert_eq!(
            ctx.handler.db.get_music_list(&ordinary.id).unwrap().unwrap().name,
            "Ordinary Renamed"
        );

        let mut favorited = collection("rename-capability-favorited", "Favorited");
        favorited.source_mode = Some("Favorited".to_string());
        favorited.source_data = Some(content_source("remote-list", SharedContentMode::Favorited));
        favorited.note = "before note".to_string();
        ctx.handler.db.create_music_list(&favorited).unwrap();
        let favorited_detail = ctx
            .handler
            .get_musiclist(GetMusiclistInvoke {
                id: favorited.id.clone(),
            })
            .await
            .unwrap();
        assert!(!favorited_detail.can_rename);
        let mut favorited_incoming = favorited.clone();
        favorited_incoming.name = "Favorited Renamed".to_string();
        favorited_incoming.note = "after note".to_string();
        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: favorited_incoming,
                cover_upload_path: None,
            })
            .await
            .unwrap();
        let stored_favorited = ctx.handler.db.get_music_list(&favorited.id).unwrap().unwrap();
        assert_eq!(stored_favorited.name, favorited.name);
        assert_eq!(stored_favorited.note, "after note");
        ctx.cleanup().await;
    }

    fn semantic_existing_musiclist() -> MusicList {
        MusicList {
            id: "musiclist-1".to_string(),
            kind: ListKind::Collection,
            name: "Existing".to_string(),
            description: String::new(),
            note: String::new(),
            cover: "existing-cover".to_string(),
            creator: "creator-a".to_string(),
            source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
            source_filter: Some(serde_json::json!({ "origin": "existing" })),
            sort_by: lianyin_share::structs::music_list::SortField::Title,
            sort_order: lianyin_share::structs::music_list::SortOrder::Asc,
            baseline_revision: 41,
            shared: true,
            source_mode: Some("Favorited".to_string()),
            source_data: Some(content_source("remote-list-a", SharedContentMode::Favorited)),
            music_count: 7,
            is_visible: false,
        }
    }

    fn semantic_incoming_musiclist(id: &str) -> MusicList {
        MusicList {
            id: id.to_string(),
            kind: ListKind::Queue,
            name: "Incoming".to_string(),
            description: String::new(),
            note: String::new(),
            cover: "incoming-cover".to_string(),
            creator: "creator-b".to_string(),
            source_type: SourceType::AllSongs,
            source_filter: Some(serde_json::json!({ "origin": "incoming" })),
            sort_by: lianyin_share::structs::music_list::SortField::Album,
            sort_order: lianyin_share::structs::music_list::SortOrder::Desc,
            baseline_revision: 99,
            shared: false,
            source_mode: None,
            source_data: Some(content_source("remote-list-b", SharedContentMode::Cloned)),
            music_count: 99,
            is_visible: true,
        }
    }

    #[test]
    fn musiclist_user_edit_allows_display_and_sort_fields() {
        let existing = collection("musiclist-1", "Existing");
        let incoming = semantic_incoming_musiclist(&existing.id);

        let updated = apply_musiclist_user_edit(&existing, incoming.clone(), true);

        assert_eq!(updated.name, incoming.name);
        assert_eq!(updated.cover, incoming.cover);
        assert_eq!(updated.sort_by, incoming.sort_by);
        assert_eq!(updated.sort_order, incoming.sort_order);
    }

    #[test]
    fn root_musiclist_user_edit_allows_description_note_and_sort_fields() {
        let mut existing = collection("root-musiclist-1", "Existing");
        existing.description = "before description".to_string();
        existing.note = "before note".to_string();
        existing.cover = "before-cover".to_string();
        existing.sort_by = SortField::Title;
        existing.sort_order = SortOrder::Asc;
        let mut incoming = existing.clone();
        incoming.name = "Incoming".to_string();
        incoming.description = "after description".to_string();
        incoming.note = "after note".to_string();
        incoming.cover = "after-cover".to_string();
        incoming.sort_by = SortField::Album;
        incoming.sort_order = SortOrder::Desc;

        let updated = apply_musiclist_user_edit(&existing, incoming.clone(), true);

        assert_eq!(updated.name, incoming.name);
        assert_eq!(updated.cover, incoming.cover);
        assert_eq!(updated.description, incoming.description);
        assert_eq!(updated.note, incoming.note);
        assert_eq!(updated.sort_by, incoming.sort_by);
        assert_eq!(updated.sort_order, incoming.sort_order);
    }

    #[test]
    fn favorited_musiclist_user_edit_only_allows_note() {
        let mut existing = semantic_existing_musiclist();
        existing.description = "remote description".to_string();
        existing.note = "before note".to_string();
        existing.sort_by = SortField::Title;
        existing.sort_order = SortOrder::Asc;
        let mut incoming = semantic_incoming_musiclist(&existing.id);
        incoming.description = "attempted local description".to_string();
        incoming.note = "after note".to_string();

        let updated = apply_musiclist_user_edit(&existing, incoming, true);

        assert_eq!(updated.name, existing.name);
        assert_eq!(updated.cover, existing.cover);
        assert_eq!(updated.description, existing.description);
        assert_eq!(updated.note, "after note");
        assert_eq!(updated.sort_by, existing.sort_by);
        assert_eq!(updated.sort_order, existing.sort_order);
    }

    #[test]
    fn user_text_musiclist_favorited_edit_ignores_invalid_stored_public_fields() {
        let mut existing = semantic_existing_musiclist();
        existing.name = "n".repeat(lianyin_share::user_text::NAME_MAX_CHARACTERS + 1);
        existing.description = format!("stored\u{202e}description");
        let mut incoming = semantic_incoming_musiclist(&existing.id);
        incoming.name = existing.name.clone();
        incoming.description = existing.description.clone();
        incoming.note = "  private note\r\nline  ".to_string();

        let updated = normalize_musiclist_user_edit(&existing, incoming, true).unwrap();

        assert_eq!(updated.name, existing.name);
        assert_eq!(updated.description, existing.description);
        assert_eq!(updated.note, "  private note\nline  ");
    }

    #[test]
    fn user_text_musiclist_edit_validates_only_writable_fields() {
        let existing = collection(
            "fixed-name",
            &"n".repeat(lianyin_share::user_text::NAME_MAX_CHARACTERS + 1),
        );
        let mut incoming = existing.clone();
        incoming.name = existing.name.clone();
        incoming.description = "description\rline".to_string();
        incoming.note = "note\u{202e}".to_string();

        let error = normalize_musiclist_user_edit(&existing, incoming.clone(), false)
            .expect_err("forbidden note character must be rejected");
        assert_eq!(
            error.downcast_ref::<lianyin_share::user_text::UserTextValidationError>(),
            Some(&lianyin_share::user_text::UserTextValidationError::ForbiddenCharacter)
        );
        incoming.note = "note".to_string();
        let updated = normalize_musiclist_user_edit(&existing, incoming, false).unwrap();
        assert_eq!(updated.name, existing.name);
        assert_eq!(updated.description, "description\nline");
    }

    #[tokio::test]
    async fn user_text_save_playlist_rejects_invalid_name_before_lookup_or_emit() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("save-invalid-name").await;

        let error = ctx
            .handler
            .save_playlist_as_musiclist(SavePlaylistAsMusiclistInvoke {
                queue: lianyin_share::structs::zone_control::ZoneQueueRef {
                    target: lianyin_share::structs::zone_control::ZoneTarget {
                        zone_id: "missing-zone".into(),
                        host_endpoint_id: ctx.handler.local_endpoint_id().parse().unwrap(),
                    },
                    queue_id: "missing-playlist".into(),
                },
                name: "unsafe\nname".to_string(),
                expected_version: None,
            })
            .await
            .expect_err("invalid name must be rejected");

        assert!(
            error
                .downcast_ref::<lianyin_share::user_text::UserTextValidationError>()
                .is_some(),
            "validation must precede playlist lookup"
        );
        assert!(ctx.emit_rx.try_recv().is_err(), "rejected save must not emit");
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn user_text_musiclist_handler_create_rejects_invalid_name_without_db_or_emit() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("create-invalid-name").await;
        let before = ctx.handler.db.get_collections().unwrap();

        let error = ctx
            .handler
            .create_musiclist(CreateMusiclistInvoke {
                name: "unsafe\nname".to_string(),
                description: "description".to_string(),
                note: "note".to_string(),
                cover_upload_path: None,
            })
            .await
            .expect_err("invalid create must fail");

        assert!(
            error
                .downcast_ref::<lianyin_share::user_text::UserTextValidationError>()
                .is_some()
        );
        assert_eq!(ctx.handler.db.get_collections().unwrap(), before);
        assert!(ctx.emit_rx.try_recv().is_err());
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn user_text_musiclist_handler_update_rejects_invalid_description_without_db_or_emit() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("update-invalid-description").await;
        let existing = collection("invalid-update-list", "Existing");
        ctx.handler.db.create_music_list(&existing).unwrap();
        let mut incoming = existing.clone();
        incoming.description = "unsafe\u{202e}description".to_string();

        let error = ctx
            .handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: incoming,
                cover_upload_path: None,
            })
            .await
            .expect_err("invalid update must fail");

        assert!(
            error
                .downcast_ref::<lianyin_share::user_text::UserTextValidationError>()
                .is_some()
        );
        assert_eq!(ctx.handler.db.get_music_list(&existing.id).unwrap(), Some(existing));
        assert!(ctx.emit_rx.try_recv().is_err());
        ctx.cleanup().await;
    }

    #[tokio::test]
    async fn musiclist_cover_upload_missing_file_does_not_update_or_emit() {
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("cover-upload-missing-file").await;
        let existing = collection("cover-upload-missing-file", "Existing");
        ctx.handler.db.create_music_list(&existing).unwrap();
        let mut incoming = existing.clone();
        incoming.description = "must not persist".to_string();
        let missing_path = ctx._temp_dir.path().join("missing-cover.png");
        let before = ctx.handler.db.get_collections().unwrap();
        ctx.handler
            .create_musiclist(CreateMusiclistInvoke {
                name: "No partial collection".into(),
                description: String::new(),
                note: String::new(),
                cover_upload_path: Some(missing_path.to_string_lossy().into_owned()),
            })
            .await
            .expect_err("a failed cover import must leave creation retryable");
        assert_eq!(ctx.handler.db.get_collections().unwrap(), before);

        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: incoming,
                cover_upload_path: Some(missing_path.to_string_lossy().into_owned()),
            })
            .await
            .expect_err("missing selected cover must fail the combined save");

        assert_eq!(ctx.handler.db.get_music_list(&existing.id).unwrap(), Some(existing));
        assert!(ctx.emit_rx.try_recv().is_err());
        ctx.cleanup().await;
    }

    #[test]
    fn cloned_musiclist_user_edit_behaves_like_local_copy() {
        let mut existing = collection("cloned-musiclist-1", "Existing");
        existing.source_mode = Some("Cloned".to_string());
        existing.source_data = Some(content_source("remote-list-a", SharedContentMode::Cloned));
        existing.description = "before description".to_string();
        existing.note = "before note".to_string();
        let mut incoming = semantic_incoming_musiclist(&existing.id);
        incoming.description = "after description".to_string();
        incoming.note = "after note".to_string();

        let updated = apply_musiclist_user_edit(&existing, incoming.clone(), true);

        assert_eq!(updated.name, incoming.name);
        assert_eq!(updated.cover, incoming.cover);
        assert_eq!(updated.description, incoming.description);
        assert_eq!(updated.note, incoming.note);
        assert_eq!(updated.sort_by, incoming.sort_by);
        assert_eq!(updated.sort_order, incoming.sort_order);
        assert_eq!(updated.source_mode, existing.source_mode);
        assert_eq!(updated.source_data, existing.source_data);
    }

    #[test]
    fn inconsistent_favorited_markers_are_treated_as_favorited() {
        let mut source_mode_favorited = collection("favorited-mode-only", "Existing");
        source_mode_favorited.source_mode = Some("Favorited".to_string());
        source_mode_favorited.source_data = Some(content_source("remote-list-a", SharedContentMode::Cloned));

        let mut source_data_favorited = collection("favorited-data-only", "Existing");
        source_data_favorited.source_mode = Some("Cloned".to_string());
        source_data_favorited.source_data = Some(content_source("remote-list-b", SharedContentMode::Favorited));

        for existing in [source_mode_favorited, source_data_favorited] {
            let mut incoming = semantic_incoming_musiclist(&existing.id);
            incoming.note = "after note".to_string();

            let updated = apply_musiclist_user_edit(&existing, incoming, true);

            assert_eq!(updated.name, existing.name);
            assert_eq!(updated.cover, existing.cover);
            assert_eq!(updated.description, existing.description);
            assert_eq!(updated.note, "after note");
            assert_eq!(updated.sort_by, existing.sort_by);
            assert_eq!(updated.sort_order, existing.sort_order);
        }
    }

    #[test]
    fn public_musiclist_edit_changed_tracks_public_fields_only() {
        let before = collection("public-change-list", "Before");

        let mut note_changed = before.clone();
        note_changed.note = "private note".to_string();
        assert!(!public_musiclist_edit_changed(&before, &note_changed));

        let mut description_changed = before.clone();
        description_changed.description = "public description".to_string();
        assert!(public_musiclist_edit_changed(&before, &description_changed));

        let mut sort_changed = before.clone();
        sort_changed.sort_by = SortField::Album;
        assert!(public_musiclist_edit_changed(&before, &sort_changed));
    }

    #[test]
    fn musiclist_user_edit_preserves_source_and_sharing_fields() {
        let existing = semantic_existing_musiclist();
        let incoming = semantic_incoming_musiclist(&existing.id);

        let updated = apply_musiclist_user_edit(&existing, incoming, true);

        assert_eq!(updated.kind, existing.kind);
        assert_eq!(updated.source_type, existing.source_type);
        assert_eq!(updated.source_filter, existing.source_filter);
        assert_eq!(updated.source_mode, existing.source_mode);
        assert_eq!(updated.source_data, existing.source_data);
        assert_eq!(updated.shared, existing.shared);
    }

    #[test]
    fn musiclist_user_edit_preserves_system_and_derived_fields() {
        let existing = semantic_existing_musiclist();
        let incoming = semantic_incoming_musiclist(&existing.id);

        let updated = apply_musiclist_user_edit(&existing, incoming, true);

        assert_eq!(updated.id, existing.id);
        assert_eq!(updated.creator, existing.creator);
        assert_eq!(updated.baseline_revision, existing.baseline_revision);
        assert_eq!(updated.music_count, existing.music_count);
        assert_eq!(updated.is_visible, existing.is_visible);
    }

    #[tokio::test]
    #[serial]
    async fn musiclist_user_edit_handler_preserves_semantic_fields() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("preserves-semantic-fields").await;
        let existing = MusicList {
            source_mode: None,
            source_data: None,
            source_type: SourceType::Explicit,
            is_visible: true,
            ..semantic_existing_musiclist()
        };
        let incoming = MusicList {
            is_visible: false,
            ..semantic_incoming_musiclist(&existing.id)
        };
        ctx.handler.db.create_music_list(&existing).unwrap();

        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: incoming.clone(),
                cover_upload_path: None,
            })
            .await
            .unwrap();

        let stored = ctx.handler.db.get_music_list(&existing.id).unwrap().unwrap();
        assert_eq!(stored.name, incoming.name);
        assert_eq!(stored.cover, incoming.cover);
        assert_eq!(stored.sort_by, incoming.sort_by);
        assert_eq!(stored.sort_order, incoming.sort_order);
        assert_eq!(stored.id, existing.id);
        assert_eq!(stored.kind, existing.kind);
        assert_eq!(stored.source_type, existing.source_type);
        assert_eq!(stored.source_filter, existing.source_filter);
        assert_eq!(stored.source_mode, existing.source_mode);
        assert_eq!(stored.source_data, existing.source_data);
        assert_eq!(stored.shared, existing.shared);
        assert_eq!(stored.creator, existing.creator);
        assert_eq!(stored.baseline_revision, existing.baseline_revision);
        assert_eq!(stored.music_count, existing.music_count);
        assert_eq!(stored.is_visible, existing.is_visible);

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn create_musiclist_persists_description_and_note() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("create-description-note").await;

        let result = ctx
            .handler
            .create_musiclist(CreateMusiclistInvoke {
                name: "New Mix".to_string(),
                description: "public description".to_string(),
                note: "private note".to_string(),
                cover_upload_path: None,
            })
            .await
            .unwrap();

        let stored = ctx
            .handler
            .db
            .get_music_list(&result.musiclist.id)
            .unwrap()
            .expect("created musiclist persisted");
        assert_eq!(result.musiclist.description, "public description");
        assert_eq!(result.musiclist.note, "private note");
        assert_eq!(stored.description, "public description");
        assert_eq!(stored.note, "private note");

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn favorited_musiclist_update_only_changes_note() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("favorited-update-note-only").await;
        let mut existing = MusicList {
            is_visible: true,
            ..semantic_existing_musiclist()
        };
        existing.description = "remote description".to_string();
        existing.note = "before note".to_string();
        existing.sort_by = SortField::Title;
        existing.sort_order = SortOrder::Asc;
        let mut incoming = semantic_incoming_musiclist(&existing.id);
        incoming.description = "attempted local description".to_string();
        incoming.note = "after note".to_string();
        ctx.handler.db.create_music_list(&existing).unwrap();

        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: incoming,
                cover_upload_path: None,
            })
            .await
            .unwrap();

        let stored = ctx.handler.db.get_music_list(&existing.id).unwrap().unwrap();
        assert_eq!(stored.name, existing.name);
        assert_eq!(stored.cover, existing.cover);
        assert_eq!(stored.description, "remote description");
        assert_eq!(stored.note, "after note");
        assert_eq!(stored.sort_by, existing.sort_by);
        assert_eq!(stored.sort_order, existing.sort_order);
        assert_eq!(stored.source_data, existing.source_data);

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn shared_root_musiclist_description_update_refreshes_revision() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("shared-description-refreshes-revision").await;
        let mut existing = collection("shared-description-list", "Shared");
        existing.shared = true;
        existing.description = "before description".to_string();
        ctx.handler.db.create_music_list(&existing).unwrap();
        let MusiclistRevisionStatus::Available(before) = ctx.handler.db.refresh_revision(&existing.id).unwrap() else {
            panic!("shared source musiclist should be revisionable");
        };
        let mut incoming = existing.clone();
        incoming.description = "after description".to_string();

        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: incoming,
                cover_upload_path: None,
            })
            .await
            .unwrap();

        let after = ctx
            .handler
            .db
            .get_musiclist_revision(&existing.id)
            .unwrap()
            .expect("revision exists after public edit");
        assert_ne!(before.revision_id, after.revision_id);

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn shared_root_musiclist_note_update_does_not_refresh_revision() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("shared-note-does-not-refresh-revision").await;
        let mut existing = collection("shared-note-list", "Shared");
        existing.shared = true;
        existing.description = "public description".to_string();
        existing.note = "before note".to_string();
        ctx.handler.db.create_music_list(&existing).unwrap();
        let MusiclistRevisionStatus::Available(before) = ctx.handler.db.refresh_revision(&existing.id).unwrap() else {
            panic!("shared source musiclist should be revisionable");
        };
        let sentinel_updated_at = -9_876_543_210_i64;
        ctx.handler
            .db
            .upsert_musiclist_revision(&MusiclistRevisionRecord {
                musiclist_id: before.musiclist_id.clone(),
                revision_id: before.revision_id.clone(),
                digest: before.digest.clone(),
                updated_at: sentinel_updated_at,
            })
            .unwrap();
        let mut incoming = existing.clone();
        incoming.note = "after note".to_string();

        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: incoming,
                cover_upload_path: None,
            })
            .await
            .unwrap();

        let stored = ctx.handler.db.get_music_list(&existing.id).unwrap().unwrap();
        let after = ctx
            .handler
            .db
            .get_musiclist_revision(&existing.id)
            .unwrap()
            .expect("revision remains after private edit");
        assert_eq!(stored.note, "after note");
        assert_eq!(before.revision_id, after.revision_id);
        assert_eq!(after.updated_at, sentinel_updated_at);

        ctx.cleanup().await;
    }

    #[test]
    fn build_queue_from_musiclist_records_musiclist_source() {
        let musiclist = collection("musiclist-1", "Focus Mix");

        let queue = build_queue_from_musiclist(&musiclist, "queue-1".to_string(), 3);

        assert_eq!(queue.kind, ListKind::Queue);
        assert_eq!(queue.source_type, SourceType::Explicit);
        assert_eq!(queue.name, "ML: Focus Mix");
        assert_eq!(queue.music_count, 3);
        assert_eq!(queue.source_filter, Some(musiclist_queue_source_filter("musiclist-1")));
    }

    #[tokio::test]
    #[serial]
    async fn remote_musiclist_snapshot_play_refresh_does_not_rewrite_materialized_queue() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("remote-snapshot-play-fixed-queue").await;
        let snapshot = remote_musiclist_snapshot(
            "remote-snapshot-play",
            Some(serde_json::json!({
                "endpoint_id": "endpoint-a",
                "musiclist_id": "remote-list-a",
                "revision_id": "sha256:revision-a",
            })),
        );
        let initial_music_ids = vec![music_id(), music_id()];
        ctx.handler
            .db
            .batch_insert_music(
                initial_music_ids
                    .iter()
                    .map(|id| music(id.clone(), "Snapshot track", ""))
                    .collect(),
            )
            .unwrap();
        ctx.handler
            .db
            .upsert_remote_musiclist_snapshot_tx(&snapshot, &initial_music_ids)
            .unwrap();

        let selected = ctx
            .handler
            .db
            .get_music_list_for_playback(&snapshot.id)
            .unwrap()
            .expect("a valid hidden remote snapshot should be playable");
        let (queue, _, _permit) = ctx
            .handler
            .get_or_create_queue_for_musiclist(
                "zone-a",
                &selected,
                &ctx.handler.db.get_list_entries(&selected.id).unwrap(),
                None,
            )
            .await
            .unwrap();

        let refreshed_music_ids = vec![music_id(), music_id(), music_id()];
        let refreshed = MusicList {
            source_filter: Some(serde_json::json!({
                "endpoint_id": "endpoint-a",
                "musiclist_id": "remote-list-a",
                "revision_id": "sha256:revision-b",
            })),
            ..snapshot
        };
        ctx.handler
            .db
            .upsert_remote_musiclist_snapshot_tx(&refreshed, &refreshed_music_ids)
            .unwrap();

        assert_eq!(
            ctx.handler.db.get_list_music_ids(&queue.id).unwrap(),
            initial_music_ids,
            "refreshing the hidden source must not rewrite an already materialized queue"
        );

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn remote_musiclist_snapshot_play_rejects_corrupt_identity_and_other_hidden_sources() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("remote-snapshot-play-rejection").await;
        let corrupt = remote_musiclist_snapshot(
            "remote-snapshot-corrupt",
            Some(serde_json::json!({ "musiclist_id": "remote-list-a" })),
        );
        ctx.handler.db.create_music_list(&corrupt).unwrap();

        let error = ctx
            .handler
            .db
            .get_music_list_for_playback(&corrupt.id)
            .expect_err("a damaged remote source identity must fail closed");
        assert!(error.to_string().contains("endpoint_id"));

        let other_hidden = MusicList {
            id: "other-hidden-source".to_string(),
            kind: ListKind::Collection,
            name: "Other hidden source".to_string(),
            source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
            is_visible: false,
            ..Default::default()
        };
        ctx.handler.db.create_music_list(&other_hidden).unwrap();
        assert!(
            ctx.handler
                .db
                .get_music_list_for_playback(&other_hidden.id)
                .unwrap()
                .is_none(),
            "only RemoteMusiclistSnapshot may cross the hidden playback read boundary"
        );

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn favorited_musiclist_local_play_keeps_visible_local_collection_playable() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("local-play-regression").await;
        let local = collection("local-play", "Local");
        let local_music_ids = vec![music_id(), music_id()];
        ctx.handler
            .db
            .batch_insert_music(
                local_music_ids
                    .iter()
                    .map(|id| music(id.clone(), "Local track", ""))
                    .collect(),
            )
            .unwrap();
        ctx.handler.db.create_music_list_tx(&local, &local_music_ids).unwrap();

        let selected = ctx
            .handler
            .db
            .get_music_list_for_playback(&local.id)
            .unwrap()
            .expect("visible local collection remains playable");
        assert_eq!(selected.id, local.id);
        assert!(selected.is_visible);
        let (queue, _, _permit) = ctx
            .handler
            .get_or_create_queue_for_musiclist(
                "zone-a",
                &selected,
                &ctx.handler.db.get_list_entries(&selected.id).unwrap(),
                None,
            )
            .await
            .unwrap();
        assert_eq!(queue.source_type, SourceType::Explicit);
        assert_eq!(ctx.handler.db.get_list_music_ids(&queue.id).unwrap(), local_music_ids);

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn remote_musiclist_snapshot_detail_read_returns_header_cover_and_ordered_duplicate_tracks() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("remote-snapshot-detail-read").await;
        let first_id = music_id();
        let second_id = music_id();
        ctx.handler
            .db
            .batch_insert_music(vec![
                music(first_id.clone(), "First", "first-cover"),
                music(second_id.clone(), "Second", "second-cover"),
            ])
            .unwrap();
        let mut snapshot = remote_musiclist_snapshot(
            "remote-snapshot-detail",
            Some(serde_json::json!({
                "endpoint_id": "endpoint-a",
                "musiclist_id": "remote-list-a",
                "revision_id": "sha256:revision-a",
            })),
        );
        snapshot.cover = "resolved-snapshot-cover".to_string();
        snapshot.creator = "Remote creator".to_string();
        let expected_ids = vec![first_id.clone(), second_id.clone(), first_id];
        ctx.handler
            .db
            .upsert_remote_musiclist_snapshot_tx(&snapshot, &expected_ids)
            .unwrap();

        let header = ctx
            .handler
            .get_musiclist(GetMusiclistInvoke {
                id: snapshot.id.clone(),
            })
            .await
            .expect("valid hidden remote snapshot header should use the existing detail DTO");
        assert_eq!(header.music_list.id, snapshot.id);
        assert_eq!(header.music_list.creator, "Remote creator");
        assert_eq!(header.music_ids, expected_ids);
        assert_eq!(header.resolved_cover_hash, "resolved-snapshot-cover");

        let tracks = ctx
            .handler
            .get_list_tracks(GetListTracksInvoke {
                list_id: snapshot.id,
                offset: 0,
                limit: u32::MAX,
                sort_by: Some(SortField::SortOrder),
                sort_order: Some(SortOrder::Asc),
            })
            .await
            .expect("valid hidden remote snapshot tracks should use the existing detail DTO");
        assert_eq!(
            tracks.items.into_iter().map(|track| track.id).collect::<Vec<_>>(),
            expected_ids
        );
        assert_eq!(tracks.total, 3);
        assert!(!tracks.has_more);

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn remote_musiclist_snapshot_detail_read_rejects_corrupt_identity_and_other_hidden_sources() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("remote-snapshot-detail-read-rejection").await;
        let corrupt = remote_musiclist_snapshot(
            "remote-snapshot-detail-corrupt",
            Some(serde_json::json!({ "musiclist_id": "remote-list-a" })),
        );
        ctx.handler.db.create_music_list(&corrupt).unwrap();

        let header_error = ctx
            .handler
            .get_musiclist(GetMusiclistInvoke { id: corrupt.id.clone() })
            .await
            .expect_err("damaged hidden snapshot header identity must fail closed");
        assert!(header_error.to_string().contains("endpoint_id"));
        let tracks_error = ctx
            .handler
            .get_list_tracks(GetListTracksInvoke {
                list_id: corrupt.id,
                offset: 0,
                limit: 10,
                sort_by: None,
                sort_order: None,
            })
            .await
            .expect_err("damaged hidden snapshot track identity must fail closed");
        assert!(tracks_error.to_string().contains("endpoint_id"));

        let other_hidden = MusicList {
            id: "other-hidden-detail-source".to_string(),
            kind: ListKind::Collection,
            name: "Other hidden source".to_string(),
            source_type: SourceType::RemoteLibraryWorkspaceSnapshot,
            is_visible: false,
            ..Default::default()
        };
        ctx.handler.db.create_music_list(&other_hidden).unwrap();
        assert!(
            ctx.handler
                .get_musiclist(GetMusiclistInvoke {
                    id: other_hidden.id.clone(),
                })
                .await
                .is_err()
        );
        assert!(
            ctx.handler
                .get_list_tracks(GetListTracksInvoke {
                    list_id: other_hidden.id,
                    offset: 0,
                    limit: 10,
                    sort_by: None,
                    sort_order: None,
                })
                .await
                .is_err()
        );

        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn remote_musiclist_snapshot_detail_read_keeps_visible_local_and_favorited_semantics() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("visible-musiclist-detail-read-regression").await;
        let local_id = music_id();
        let favorite_id = music_id();
        ctx.handler
            .db
            .batch_insert_music(vec![
                music(local_id.clone(), "Local", "local-track-cover"),
                music(favorite_id.clone(), "Favorite", "favorite-track-cover"),
            ])
            .unwrap();
        let local = collection("local-detail", "Local detail");
        let mut favorited = collection("favorited-detail", "Favorited detail");
        favorited.source_mode = Some("Favorited".to_string());
        favorited.source_data = Some(ContentSource {
            resolved_cover_hash_snapshot: Some("favorite-snapshot-cover".to_string()),
            ..content_source("remote-list-a", SharedContentMode::Favorited)
        });
        ctx.handler
            .db
            .create_music_list_tx(&local, std::slice::from_ref(&local_id))
            .unwrap();
        ctx.handler
            .db
            .create_music_list_tx(&favorited, std::slice::from_ref(&favorite_id))
            .unwrap();

        for (source, expected_id, expected_cover) in [
            (&local, local_id, "local-track-cover"),
            (&favorited, favorite_id, "favorite-snapshot-cover"),
        ] {
            let header = ctx
                .handler
                .get_musiclist(GetMusiclistInvoke { id: source.id.clone() })
                .await
                .unwrap();
            assert_eq!(header.music_list.id, source.id);
            assert_eq!(header.music_list.source_data, source.source_data);
            assert_eq!(header.music_ids, vec![expected_id.clone()]);
            assert_eq!(header.resolved_cover_hash, expected_cover);

            let tracks = ctx
                .handler
                .get_list_tracks(GetListTracksInvoke {
                    list_id: source.id.clone(),
                    offset: 0,
                    limit: 10,
                    sort_by: None,
                    sort_order: None,
                })
                .await
                .unwrap();
            assert_eq!(
                tracks.items.into_iter().map(|track| track.id).collect::<Vec<_>>(),
                vec![expected_id]
            );
        }

        ctx.cleanup().await;
    }

    #[test]
    fn save_playlist_as_musiclist_leaves_collection_cover_empty() {
        let musiclist = build_saved_collection("Saved Mix", 4);

        assert_eq!(musiclist.kind, ListKind::Collection);
        assert!(musiclist.cover.is_empty());
        assert_eq!(
            musiclist.sort_by,
            lianyin_share::structs::music_list::SortField::SortOrder
        );
        assert_eq!(musiclist.sort_order, lianyin_share::structs::music_list::SortOrder::Asc);
    }

    #[test]
    fn musiclist_update_notification_marks_dirty_without_payload() {
        let notification = musiclist_sharing_notification("musiclist-1".to_string(), SharingAction::Updated, None);

        assert_eq!(notification.content_type, SharedContentType::Musiclist);
        assert_eq!(notification.content_id, "musiclist-1");
        assert!(matches!(notification.action, SharingAction::Updated));
        assert!(notification.updated_data.is_none());
    }

    #[test]
    fn musiclist_update_notification_uses_public_payload_when_snapshot_is_present() {
        let mut musiclist = collection("musiclist-1", "Updated Mix");
        musiclist.description = "public description".to_string();
        musiclist.note = "private note".to_string();
        musiclist.source_mode = Some("Favorited".to_string());
        musiclist.source_data = Some(content_source("remote-list-a", SharedContentMode::Favorited));
        let notification =
            musiclist_sharing_notification(musiclist.id.clone(), SharingAction::Updated, Some(musiclist.clone()));

        let Some(SharingNotificationData::Musiclist(ref payload)) = notification.updated_data else {
            panic!("update notification should carry public musiclist snapshot");
        };
        assert_eq!(payload.id, musiclist.id);
        assert_eq!(payload.name, musiclist.name);
        let value = serde_json::to_value(&notification).expect("serialize update notification");
        assert_eq!(
            value["updated_data"]["Musiclist"]["description"],
            serde_json::json!("public description")
        );
        assert!(value["updated_data"]["Musiclist"].get("note").is_none());
        assert!(value["updated_data"]["Musiclist"].get("source_data").is_none());
        assert!(value["updated_data"]["Musiclist"].get("source_mode").is_none());
        assert!(!value.to_string().contains("private note"));
        assert!(!value.to_string().contains("remote-list-a"));
    }

    #[test]
    fn musiclist_delete_notification_keeps_deleted_snapshot_for_receivers() {
        let mut musiclist = collection("musiclist-1", "Deleted Mix");
        musiclist.description = "public description".to_string();
        musiclist.note = "private note".to_string();
        musiclist.source_mode = Some("Favorited".to_string());
        musiclist.source_data = Some(content_source("remote-list-a", SharedContentMode::Favorited));
        let notification =
            musiclist_sharing_notification(musiclist.id.clone(), SharingAction::Deleted, Some(musiclist.clone()));

        let Some(SharingNotificationData::Musiclist(ref payload)) = notification.updated_data else {
            panic!("delete notification should carry deleted musiclist snapshot");
        };
        assert_eq!(payload.id, musiclist.id);
        assert_eq!(payload.name, musiclist.name);
        let value = serde_json::to_value(&notification).expect("serialize delete notification");
        assert_eq!(
            value["updated_data"]["Musiclist"]["description"],
            serde_json::json!("public description")
        );
        assert!(value["updated_data"]["Musiclist"].get("note").is_none());
        assert!(value["updated_data"]["Musiclist"].get("source_data").is_none());
        assert!(value["updated_data"]["Musiclist"].get("source_mode").is_none());
        assert!(!value.to_string().contains("private note"));
        assert!(!value.to_string().contains("remote-list-a"));
    }

    #[test]
    fn play_musiclist_requires_same_authority_as_playback_actions() {
        let authority = lianyin_share::structs::player_state::ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::test_harness::zone_target("zone-last".to_string())),
        };

        assert_eq!(
            Handler::resolve_playback_action_authority(
                &authority,
                "zone-last",
                "play",
                crate::test_harness::zone_target("").host_endpoint_id
            )
            .unwrap(),
            "zone-last"
        );

        let error = Handler::resolve_playback_action_authority(
            &authority,
            "zone-other",
            "play",
            crate::test_harness::zone_target("").host_endpoint_id,
        )
        .unwrap_err();
        assert!(error.to_string().contains("last zone zone-last"));
    }
    #[tokio::test]
    #[serial]
    async fn navidrome_lyrics_retry_temporary_response_then_read_stored_document() {
        use lianyin_share::structs::{
            external_source::ExternalSourceKind,
            invoke::GetMusicLyricsInvoke,
            lyrics::{LyricRole, LyricsFormat, LyricsSource},
        };
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("navidrome-lyrics").await;
        let fixture = crate::external_source::tests::ProtocolFixture::new(ExternalSourceKind::Navidrome).await;
        let db = &ctx.handler.db;
        let id = fixture.admit(db, "lyrics").await.music_id;
        let request = || GetMusicLyricsInvoke { music_id: id.clone() };
        fixture.partial.store(true, std::sync::atomic::Ordering::SeqCst);
        let basic = ctx.handler.get_music_lyrics(request()).await.unwrap();
        assert_eq!(basic.lines[0].text, "On demand");
        // Temporary text must pass the same observation check without being stored.
        let mut stale = db.resolve_music_resources(&id).unwrap().remove(0);
        stale.external_revision = Some(stale.external_revision.unwrap() + 1);
        assert!(db.commit_auxiliary(&stale, None, None, false).is_err());
        assert!(db.get_music_lyrics_row(&id).unwrap().is_none());
        fixture.partial.store(false, std::sync::atomic::Ordering::SeqCst);
        let fresh = ctx.handler.get_music_lyrics(request()).await.unwrap();
        assert_eq!(fresh.source, LyricsSource::Navidrome);
        assert_eq!(fresh.format, LyricsFormat::Structured);
        assert_eq!(fresh.lines.len(), 2);
        assert_eq!(fresh.lines[0].variants[0].role, LyricRole::Pronunciation);
        let last = &fresh.lines[1];
        assert_eq!(last.start_ms, 4000);
        assert_eq!(last.end_ms, Some(6000));
        assert_eq!(last.variants[0].text, "Evening breeze");
        assert_eq!(last.variants[0].role, LyricRole::Translation);
        assert_eq!((last.cues[1].start_ms, last.cues[1].end_ms), (5000, Some(5400)));
        assert_eq!((last.cues[1].byte_start, last.cues[1].byte_end), (8, 11));
        assert_eq!(ctx.handler.get_music_lyrics(request()).await.unwrap(), fresh);
        {
            let requests = fixture.requests.lock().unwrap();
            assert_eq!(
                requests
                    .iter()
                    .filter(|(_, path, _)| path.contains("getOpenSubsonicExtensions"))
                    .count(),
                2
            );
            assert_eq!(
                requests
                    .iter()
                    .filter(|(_, path, _)| path.contains("getLyricsBySongId"))
                    .count(),
                2
            );
        }
        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn e10_auxiliary_parse_failed_sidecar_retries_without_discarding_old_text() {
        let _guard = handler_test_lock().lock().await;
        let ctx = HandlerTestContext::new("e10-lyrics-retry").await;
        let path = ctx._temp_dir.path().join("sidecar.flac");
        let bytes = crate::handler::scrape::metadata_refresh_tests::refresh_flac_fixture("Sidecar", "", &[]);
        std::fs::write(&path, &bytes).unwrap();
        let sidecar = path.with_extension("lrc");
        std::fs::write(&sidecar, "[broken]retained original text").unwrap();
        let track = lianyin_media::get_basic_music_info(&path).unwrap();
        let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
        ctx.handler
            .db
            .observe_local_resources(&[(track.clone(), version)])
            .unwrap();
        let request = || lianyin_share::structs::invoke::GetMusicLyricsInvoke {
            music_id: track.meta.id.clone(),
        };
        let failed = ctx.handler.get_music_lyrics(request()).await.unwrap();
        assert_eq!(failed.status, lianyin_share::structs::lyrics::LyricsStatus::ParseFailed);
        std::fs::remove_file(&path).unwrap();
        let retained = ctx.handler.get_music_lyrics(request()).await.unwrap();
        assert_eq!(retained, failed);
        std::fs::write(&path, bytes).unwrap();
        let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
        ctx.handler
            .db
            .observe_local_resources(&[(track.clone(), version)])
            .unwrap();
        std::fs::write(sidecar, "[00:00.00]Repaired text").unwrap();
        let repaired = ctx.handler.get_music_lyrics(request()).await.unwrap();
        assert_eq!(repaired.status, lianyin_share::structs::lyrics::LyricsStatus::Synced);
        assert!(
            ctx.handler
                .db
                .resolve_music_lyrics_row(&track.meta.id)
                .unwrap()
                .unwrap()
                .1
                .unwrap()
                .raw_text
                .contains("Repaired text")
        );
        ctx.cleanup().await;
    }

    #[tokio::test]
    #[serial]
    async fn e10_auxiliary_upload_demand_retention_and_retry_journey() {
        // T2: real Handler -> media -> publication -> adoption -> Emit, isolated DB/audio.
        // Retention clears physical covers. Select this nextest process's private
        // profile before any storage access, independent of host XDG settings.
        let profile = tempfile::tempdir().unwrap();
        lianyin_share::initialize_data_dir(Some(profile.path().to_owned())).unwrap();
        let _guard = handler_test_lock().lock().await;
        let mut ctx = HandlerTestContext::new("e10-journey").await;
        let png: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 2, 0, 0, 0, 123,
            64, 232, 221, 0, 0, 0, 15, 73, 68, 65, 84, 120, 156, 99, 48, 44, 90, 242, 81, 209, 24, 0, 9, 63, 2, 141,
            141, 18, 10, 94, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let selected = ctx._temp_dir.path().join("selected.png");
        std::fs::write(&selected, png).unwrap();
        let unsupported_queue = MusicList {
            id: "e10-upload-queue".into(),
            name: "Queue".into(),
            kind: ListKind::Queue,
            ..Default::default()
        };
        ctx.handler.db.create_music_list(&unsupported_queue).unwrap();
        let error = ctx
            .handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: unsupported_queue.clone(),
                cover_upload_path: Some(selected.to_string_lossy().into_owned()),
            })
            .await
            .unwrap_err();
        assert!(error.to_string().contains("musiclist_cover_upload_unsupported"));
        assert!(
            ctx.handler
                .db
                .get_music_list(&unsupported_queue.id)
                .unwrap()
                .unwrap()
                .cover
                .is_empty()
        );
        let list = ctx
            .handler
            .create_musiclist(CreateMusiclistInvoke {
                name: "Uploaded artwork".into(),
                description: String::new(),
                note: String::new(),
                cover_upload_path: Some(selected.to_string_lossy().into_owned()),
            })
            .await
            .unwrap()
            .musiclist;
        let Emt::MusiclistChanged(created) = ctx.emit_rx.try_recv().unwrap() else {
            panic!("creation must publish artwork with its first row");
        };
        let uploaded = ctx.handler.db.get_music_list(&list.id).unwrap().unwrap().cover;
        assert!(!uploaded.is_empty());
        assert_eq!(created.kind, MusiclistChangeKind::Created);
        assert_eq!(created.musiclist.unwrap().resolved_cover_hash, uploaded);
        let mut cloned = collection("e10-upload-cloned", "Cloned artwork");
        cloned.source_mode = Some("Cloned".into());
        cloned.source_data = Some(content_source("synthetic-origin", SharedContentMode::Cloned));
        ctx.handler.db.create_music_list(&cloned).unwrap();
        ctx.handler
            .update_musiclist(UpdateMusiclistInvoke {
                musiclist: cloned.clone(),
                cover_upload_path: Some(selected.to_string_lossy().into_owned()),
            })
            .await
            .unwrap();
        let saved_clone = ctx.handler.db.get_music_list(&cloned.id).unwrap().unwrap();
        assert_eq!(saved_clone.cover, uploaded);
        assert_eq!(saved_clone.source_data, cloned.source_data);
        std::fs::remove_file(selected).unwrap();
        let reopened = AppDb::new_for_test(ctx._temp_dir.path()).unwrap();
        assert_eq!(reopened.get_music_list(&list.id).unwrap().unwrap().cover, uploaded);
        assert!(lianyin_share::load_cover_from_disk(&uploaded).is_some());

        let path = ctx._temp_dir.path().join("demand.flac");
        std::fs::write(
            &path,
            crate::handler::scrape::metadata_refresh_tests::refresh_flac_fixture(
                "Kept title",
                "[00:00.00]On demand",
                png,
            ),
        )
        .unwrap();
        let track = lianyin_media::get_basic_music_info(&path).unwrap();
        let version = lianyin_media::file_identity::resource_file_version(&std::fs::metadata(&path).unwrap()).unwrap();
        ctx.handler
            .db
            .observe_local_resources(&[(track.clone(), version)])
            .unwrap();
        ctx.handler
            .db
            .update_backend_settings(|settings| {
                settings.automatic_auxiliary_fetch = false;
                Ok(())
            })
            .unwrap();
        ctx.handler
            .ensure_covers(lianyin_share::structs::invoke::EnsureCoversInvoke {
                music_ids: vec![track.meta.id.clone()],
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(
            ctx.handler
                .db
                .get_music_file_detail(&track.meta.id)
                .unwrap()
                .unwrap()
                .meta
                .cover_hash
                .is_empty()
        );
        ctx.handler
            .ensure_covers(lianyin_share::structs::invoke::EnsureCoversInvoke {
                music_ids: vec![track.meta.id.clone()],
                manual: true,
                ..Default::default()
            })
            .await
            .unwrap();
        let obtained = ctx.handler.db.get_music_file_detail(&track.meta.id).unwrap().unwrap();
        assert!(!obtained.meta.cover_hash.is_empty());
        assert_eq!(obtained.private.scrape_status, track.private.scrape_status);
        let lyrics = ctx
            .handler
            .get_music_lyrics(lianyin_share::structs::invoke::GetMusicLyricsInvoke {
                music_id: track.meta.id.clone(),
            })
            .await
            .unwrap();
        assert_eq!(lyrics.status, lianyin_share::structs::lyrics::LyricsStatus::Synced);
        let mut saw_terminal = false;
        while let Ok(event) = ctx.emit_rx.try_recv() {
            if let Emt::RemoteCoversDownloaded(result) = event {
                saw_terminal |= result.settled_music_ids.contains(&track.meta.id)
                    && result.cover_hashes.contains(&obtained.meta.cover_hash);
            }
        }
        assert!(saw_terminal);
        let bytes = lianyin_share::load_cover_from_disk(&uploaded).unwrap();
        let ordinary_key = format!("ordinary-{}", uuid::Uuid::now_v7());
        lianyin_share::save_cover_to_disk(&ordinary_key, &bytes).unwrap();
        let ordinary = music(music_id(), "Ordinary index", &ordinary_key);
        ctx.handler.db.batch_insert_music(vec![ordinary]).unwrap();
        let second_key = format!("member-{}", uuid::Uuid::now_v7());
        lianyin_share::save_cover_to_disk(&second_key, &bytes).unwrap();
        let second = music(music_id(), "Second member", &second_key);
        ctx.handler.db.batch_insert_music(vec![second.clone()]).unwrap();
        let queue = MusicList {
            id: "e10-retained-queue".into(),
            ..Default::default()
        };
        ctx.handler
            .db
            .create_music_list_tx(&queue, &[track.meta.id.clone(), second.meta.id.clone()])
            .unwrap();
        ctx.handler.clear_cover_cache().await.unwrap();
        assert!(lianyin_share::load_cover_from_disk(&uploaded).is_some());
        assert!(lianyin_share::load_cover_from_disk(&second_key).is_some());
        assert!(lianyin_share::load_cover_from_disk(&ordinary_key).is_none());
        let saved_path = lianyin_share::covers_dir()
            .join(&obtained.meta.cover_hash[..3])
            .join(format!("{}.webp", obtained.meta.cover_hash));
        std::fs::write(saved_path, b"damaged").unwrap();
        ctx.handler
            .ensure_covers(lianyin_share::structs::invoke::EnsureCoversInvoke {
                cover_hashes: vec![obtained.meta.cover_hash.clone()],
                manual: true,
                ..Default::default()
            })
            .await
            .unwrap();
        assert!(lianyin_share::load_cover_from_disk(&obtained.meta.cover_hash).is_some());
        // The automatic fill above must not confer independently adopted authority.
        // Real successful file refresh changes/removes artwork; a failed image keeps it.
        let replacement_png: &[u8] = &[
            137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 1, 8, 2, 0, 0, 0, 123,
            64, 232, 221, 0, 0, 0, 15, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 192, 240, 159, 1, 0, 7, 255, 1,
            255, 1, 127, 137, 167, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
        ];
        let mut maintained_hash = obtained.meta.cover_hash.clone();
        for (picture, preserve, empty) in [
            (replacement_png, false, false),
            (b"bad image".as_slice(), true, false),
            (&[][..], false, true),
        ] {
            std::fs::write(
                &path,
                crate::handler::scrape::metadata_refresh_tests::refresh_flac_fixture(
                    "Maintained title",
                    "[00:00.00]On demand",
                    picture,
                ),
            )
            .unwrap();
            let detail = ctx
                .handler
                .db
                .get_music_resource_detail(&lianyin_share::structs::invoke::MusicFileDetailTarget::Music(
                    track.meta.id.clone(),
                ))
                .unwrap()
                .unwrap();
            let observation = detail.selected_file().unwrap().observation;
            let refreshed = ctx
                .handler
                .refresh_music_metadata(lianyin_share::structs::invoke::RefreshMusicMetadataInvoke {
                    observation,
                    original_id: None,
                })
                .await
                .unwrap()
                .detail
                .music;
            assert_eq!(refreshed.meta.title, "Maintained title");
            if preserve {
                assert_eq!(refreshed.meta.cover_hash, maintained_hash);
            } else if empty {
                assert!(refreshed.meta.cover_hash.is_empty());
            } else {
                assert_ne!(refreshed.meta.cover_hash, maintained_hash);
                assert!(lianyin_share::load_cover_from_disk(&refreshed.meta.cover_hash).is_some());
            }
            maintained_hash = refreshed.meta.cover_hash;
        }

        // Actual protocol discovery -> resource admission -> Handler auxiliary -> file/lyrics commit.
        for kind in [
            lianyin_share::structs::external_source::ExternalSourceKind::Navidrome,
            lianyin_share::structs::external_source::ExternalSourceKind::WebDav,
        ] {
            let fixture = crate::external_source::tests::ProtocolFixture::with_bytes(
                kind,
                crate::handler::scrape::metadata_refresh_tests::refresh_flac_fixture(
                    "External title",
                    "[00:00.00]On demand",
                    png,
                ),
            )
            .await;
            let resource = fixture.admit(&ctx.handler.db, &format!("e10-{kind:?}")).await;
            let id = resource.music_id;
            if kind == lianyin_share::structs::external_source::ExternalSourceKind::Navidrome {
                fixture.partial.store(true, std::sync::atomic::Ordering::SeqCst);
                ctx.handler
                    .ensure_covers(lianyin_share::structs::invoke::EnsureCoversInvoke {
                        music_ids: vec![id.clone()],
                        manual: true,
                        ..Default::default()
                    })
                    .await
                    .unwrap();
                assert!(
                    ctx.handler
                        .db
                        .get_music_file_detail(&id)
                        .unwrap()
                        .unwrap()
                        .meta
                        .cover_hash
                        .is_empty()
                );
                fixture.partial.store(false, std::sync::atomic::Ordering::SeqCst);
            }
            // A different valid content key must not be adopted by a known-reference repair.
            let missing_key = format!("missing-{}", uuid::Uuid::now_v7());
            assert!(
                ctx.handler
                    .acquire_local_cover_reference(&id, &missing_key)
                    .await
                    .is_err()
            );
            ctx.handler
                .ensure_covers(lianyin_share::structs::invoke::EnsureCoversInvoke {
                    music_ids: vec![id.clone()],
                    manual: true,
                    ..Default::default()
                })
                .await
                .unwrap();
            let external = ctx.handler.db.get_music_file_detail(&id).unwrap().unwrap();
            assert!(!external.meta.cover_hash.is_empty());
            assert!(lianyin_share::load_cover_from_disk(&external.meta.cover_hash).is_some());
            let text = ctx
                .handler
                .get_music_lyrics(lianyin_share::structs::invoke::GetMusicLyricsInvoke { music_id: id })
                .await
                .unwrap();
            assert_eq!(text.status, lianyin_share::structs::lyrics::LyricsStatus::Synced);
        }
        ctx.cleanup().await;
    }
}
