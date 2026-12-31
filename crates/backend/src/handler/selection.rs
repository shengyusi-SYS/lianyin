//! Hand off a manual selection before metadata or queue preparation can wait.
//! The retained effect belongs to the Zone and is also its explicit retry path.
use std::sync::Arc;

use anyhow::Result;
use futures_util::FutureExt;
use lianyin_share::structs::{
    invoke::{
        LianYinInvoke, LianYinlistInvoke, PlayAudioSourceQueueInvoke, PlayLibraryInvoke, PlayPlaylistInvoke,
        PlayResourceFileInvoke, PlaySourceContext, PlaybackReceipt,
    },
    music::{MusicId, MusicListEntryId},
    query::PlayCursor,
    zone_control::ZoneEntryStart,
};

use super::Handler;
use crate::music_player::selection::{PreparedEntrySelection, SelectionRequest};

mod audio;
mod content;
mod files;

#[derive(Clone)]
pub(super) enum SelectionInput {
    Music(LianYinInvoke),
    Musiclist(LianYinlistInvoke),
    Library(PlayLibraryInvoke),
    Playlist(PlayPlaylistInvoke),
    Audio(PlayAudioSourceQueueInvoke),
    File(files::FileSelection),
}

impl Handler {
    /// Prepare only the existing host Queue identity before Zone admission.
    /// The effect belongs to the original selection owner after acceptance.
    pub(crate) fn existing_entry_selection(
        &self,
        zone_id: String,
        queue_id: String,
        entry_id: MusicListEntryId,
    ) -> Result<PreparedEntrySelection> {
        self.prepare_entry_start(zone_id, queue_id, entry_id, None)
    }

    pub(crate) fn prepare_entry_start(
        &self,
        zone_id: String,
        queue_id: String,
        entry_id: MusicListEntryId,
        start: Option<&ZoneEntryStart>,
    ) -> Result<PreparedEntrySelection> {
        use lianyin_share::structs::zone_control::{ZoneAccessError, ZoneCommandError};
        if let Some(start) = start {
            self.db.query_zone_queue_window(&queue_id, 0, 0, Some(&start.version))?;
        }
        let config = self
            .db
            .get_zone_config(zone_id.clone())?
            .ok_or(ZoneAccessError::ZoneGone)?;
        anyhow::ensure!(
            config
                .workspace_state
                .as_ref()
                .is_some_and(|workspace| workspace.items.iter().any(|item| item.queue_id == queue_id)),
            ZoneAccessError::InvalidRequest
        );
        let entry = self
            .db
            .resolve_zone_queue_entry(&queue_id, &entry_id)
            .map_err(|error| {
                if matches!(
                    error.downcast_ref::<lianyin_share::structs::zone_control::ZoneMediaError>(),
                    Some(lianyin_share::structs::zone_control::ZoneMediaError::EntryMissing)
                ) {
                    anyhow::Error::from(ZoneCommandError::StaleEntry)
                } else {
                    error
                }
            })?;
        let handler = self.clone();
        let start = start.cloned();
        Ok(PreparedEntrySelection {
            start: start.clone(),
            queue_id: queue_id.clone(),
            entry,
            effect: Arc::new(move |guard| {
                let mut handler = handler.clone();
                handler.music_player_controller = handler.music_player_controller.for_selection(guard.clone());
                let zone_id = zone_id.clone();
                let queue_id = queue_id.clone();
                let entry_id = entry_id.clone();
                let start = start.clone();
                async move {
                    let permit = handler
                        .queue_working_order_runtime
                        .acquire_publication_permit(&queue_id)
                        .await;
                    guard.commit(|| Ok(()))?;
                    let config = handler
                        .db
                        .get_zone_config(zone_id.clone())?
                        .ok_or(ZoneAccessError::ZoneGone)?;
                    anyhow::ensure!(
                        config
                            .workspace_state
                            .as_ref()
                            .is_some_and(|workspace| workspace.items.iter().any(|item| item.queue_id == queue_id)),
                        ZoneAccessError::InvalidRequest
                    );
                    if let Some(start) = &start {
                        handler
                            .db
                            .query_zone_queue_window(&queue_id, 0, 0, Some(&start.version))?;
                    }
                    let entry = handler.db.resolve_zone_queue_entry(&queue_id, &entry_id)?;
                    let playlist = handler
                        .db
                        .get_music_list(&queue_id)?
                        .ok_or(ZoneAccessError::InvalidRequest)?;
                    let entries = handler
                        .ordered_entries_for_view(
                            &queue_id,
                            lianyin_share::structs::playlist_order::ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                        )
                        .await?;
                    anyhow::ensure!(
                        entries
                            .iter()
                            .any(|current| current.entry_id == entry_id && current.music_id == entry.music_id),
                        ZoneCommandError::StaleEntry
                    );
                    handler
                        .load_queue_playlist_order_into_zone(
                            &zone_id,
                            playlist,
                            &entries,
                            Some(entry.music_id),
                            Some(PlayCursor::ExplicitEntry { entry_id }),
                            permit,
                        )
                        .await?;
                    if let Some(start) = start {
                        // The load already waited for admission, or deliberately stayed paused.
                        handler
                            .music_player_controller
                            .set_playback_loop_mode(zone_id.clone(), start.loop_mode)
                            .await?;
                    } else {
                        handler
                            .play_with_operation_gate(
                                zone_id.clone(),
                                crate::handler::PreciseGrantEntryPoint::MusicPlay,
                            )
                            .await?;
                    }
                    let mut permit = handler
                        .queue_working_order_runtime
                        .acquire_publication_permit(&queue_id)
                        .await;
                    handler
                        .best_effort_publish_queue_order_projection(&zone_id, &queue_id, &mut permit)
                        .await;
                    Ok(())
                }
                .boxed()
            }),
        })
    }

    pub async fn play_music(&self, params: LianYinInvoke) -> Result<PlaybackReceipt> {
        if let PlaySourceContext::Playlist {
            source,
            expected_version,
            entry_id,
        } = &params.source_context
            && (source.target != params.guard.target || params.guard.remote.is_some())
        {
            // Queue rows carry occurrence identity; their catalog IDs are not
            // interpreted in the receiving client's private namespace.
            anyhow::ensure!(
                entry_id.is_some(),
                lianyin_share::structs::zone_control::ZoneAccessError::InvalidRequest
            );
            return self
                .play_playlist(PlayPlaylistInvoke {
                    guard: params.guard,
                    source: source.clone(),
                    expected_version: expected_version.clone(),
                    entry_id: entry_id.clone(),
                })
                .await;
        }
        self.accept_manual_selection(SelectionInput::Music(params)).await
    }

    pub async fn play_musiclist(&self, params: LianYinlistInvoke) -> Result<PlaybackReceipt> {
        self.accept_manual_selection(SelectionInput::Musiclist(params)).await
    }

    pub async fn play_library(&self, params: PlayLibraryInvoke) -> Result<PlaybackReceipt> {
        self.accept_manual_selection(SelectionInput::Library(params)).await
    }

    pub async fn play_playlist(&self, params: PlayPlaylistInvoke) -> Result<PlaybackReceipt> {
        self.accept_manual_selection(SelectionInput::Playlist(params)).await
    }

    pub async fn play_audio_source_queue(&self, params: PlayAudioSourceQueueInvoke) -> Result<PlaybackReceipt> {
        self.accept_manual_selection(SelectionInput::Audio(params)).await
    }

    pub async fn play_resource_file(&self, params: PlayResourceFileInvoke) -> Result<PlaybackReceipt> {
        let id = self.music_player_controller.request_sequence();
        let input = self.prepare_file_selection(params).await?;
        self.accept_ordered_selection(input, id).await
    }

    async fn accept_manual_selection(&self, input: SelectionInput) -> Result<PlaybackReceipt> {
        self.accept_ordered_selection(input, self.music_player_controller.request_sequence())
            .await
    }

    async fn accept_ordered_selection(&self, mut input: SelectionInput, id: u64) -> Result<PlaybackReceipt> {
        let captured = input.guard();
        self.db.with_current_playback_selection(captured, || Ok(()))?;
        if captured.remote.is_some() {
            #[cfg(feature = "local-preview")]
            return Err(Self::sharing_disabled());
            #[cfg(not(feature = "local-preview"))]
            return self.accept_remote_content_selection(input, id).await;
        }
        anyhow::ensure!(
            self.local_endpoint_id() == captured.target.host_endpoint_id.to_string() && captured.remote.is_none(),
            lianyin_share::structs::zone_control::ZoneAccessError::InvalidRequest
        );
        let authority_revision = captured.control_authority_revision;
        let zone_id = self
            .require_control_authority_for_playback_action(&captured.target.zone_id, "play")
            .await?;
        // Preserve the exact occurrence (including duplicates) when the local
        // selection is already browsable. Remote requests keep their provider
        // identity and search window; a miss uses normal search playback.
        if let SelectionInput::Music(params) = &mut input
            && params.remote_context.is_none()
            && matches!(
                &params.source_context,
                PlaySourceContext::Search { endpoint_id: None, .. }
            )
            && let Some((source, entry_id)) = self.db.browsed_track_occurrence(
                &params.guard.target,
                &params.music_id,
                params.selection.as_ref().map(|s| s.member_id),
            )?
        {
            params.source_context = PlaySourceContext::Playlist {
                source,
                entry_id: Some(entry_id),
                expected_version: None,
            };
            params.source_descriptor = None;
        }
        let captured = input.guard();
        let (music_id, queue_id, cursor, key): (Option<MusicId>, _, _, _) = match &input {
            SelectionInput::Music(params) => {
                let (queue, cursor) = match &params.source_context {
                    PlaySourceContext::Playlist { source, entry_id, .. } if source.target == captured.target => (
                        Some(source.queue_id.clone()),
                        entry_id.as_ref().map(|entry_id| PlayCursor::ExplicitEntry {
                            entry_id: entry_id.clone(),
                        }),
                    ),
                    _ => (None, None),
                };
                (
                    Some(params.music_id.clone()),
                    queue,
                    cursor,
                    format!(
                        "music:{:?}:{:?}:{:?}:{:?}:{:?}",
                        params.music_id,
                        params.selection,
                        params.source_context,
                        params.source_descriptor,
                        params.remote_context
                    ),
                )
            }
            SelectionInput::Musiclist(params) => {
                let first = self
                    .db
                    .get_list_first_music_id(&params.musiclist_id)?
                    .ok_or_else(|| anyhow::anyhow!("Musiclist {} is empty", params.musiclist_id))?;
                (Some(first), None, None, format!("musiclist:{}", params.musiclist_id))
            }
            SelectionInput::Library(params) => (
                params.music_ids.first().cloned(),
                None,
                None,
                format!(
                    "library:{}:{:?}:{:?}",
                    params.library_id, params.source_descriptor, params.music_ids
                ),
            ),
            SelectionInput::Playlist(params) => {
                if params.source.target != captured.target {
                    return self.accept_local_queue_content_selection(input, id).await;
                }
                let playlist = self
                    .db
                    .get_music_list(&params.source.queue_id)?
                    .ok_or_else(|| anyhow::anyhow!("Playlist with ID {} not found", params.source.queue_id))?;
                anyhow::ensure!(
                    playlist.source_type != lianyin_share::structs::music_list::SourceType::RemoteLibraryBrowseMirror,
                    "remote_library_snapshot_not_ready"
                );
                (
                    None,
                    Some(params.source.queue_id.clone()),
                    None,
                    format!("playlist:{:?}:{:?}", params.source, params.entry_id),
                )
            }
            SelectionInput::Audio(_) | SelectionInput::File(_) => {
                return self.accept_local_queue_content_selection(input, id).await;
            }
        };
        let member = match &input {
            SelectionInput::Music(params) => params.selection.as_ref().map(|s| s.member_id),
            _ => None,
        };
        let music = music_id
            .as_ref()
            .map(|id| self.db.playback_music(id, cursor.as_ref(), member, None))
            .transpose()?
            .flatten()
            .map(|music| music.meta);
        if let SelectionInput::Music(params) = &input {
            let can_resolve_remote = params.remote_context.is_some()
                || matches!(
                    &params.source_context,
                    PlaySourceContext::Search {
                        endpoint_id: Some(_),
                        ..
                    }
                );
            anyhow::ensure!(
                music.is_some() || can_resolve_remote,
                "Music with ID {} not found",
                params.music_id
            );
        }
        let handler = self.clone();
        let request = SelectionRequest {
            id,
            authority: crate::music_player::input_authority::InputAuthority::LocalSelection {
                revision: authority_revision,
            },
            activate: true,
            position_ms: 0,
            reuse_loaded_track: true,
            key,
            music_id,
            music,
            queue_id,
            cursor,
            content: None,
            effect: Arc::new(move |guard| {
                let mut handler = handler.clone();
                handler.music_player_controller = handler.music_player_controller.for_selection(guard);
                let input = input.clone();
                async move {
                    handler.music_player_controller.commit_selection(|| Ok(()))?;
                    match input {
                        SelectionInput::Music(params) => handler.prepare_play_music(params).await,
                        SelectionInput::Musiclist(params) => handler.prepare_play_musiclist(params).await,
                        SelectionInput::Library(params) => handler.prepare_play_library(params).await,
                        SelectionInput::Playlist(params) => handler.prepare_play_playlist(params).await,
                        SelectionInput::Audio(_) | SelectionInput::File(_) => {
                            unreachable!("audio selection is prepared by the Zone Queue")
                        }
                    }
                }
                .boxed()
            }),
        };
        self.music_player_controller
            .select_track(zone_id.clone(), request)
            .await?;
        Ok(PlaybackReceipt::Prepared { zone_id })
    }
}
