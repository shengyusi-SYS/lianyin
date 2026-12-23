use super::*;
use lianyin_share::structs::zone_control::ZoneQueueSubmission;

impl Handler {
    pub(crate) async fn ordered_entries_for_view(
        &self,
        playlist_id: &str,
        _resolved_view: ResolvedPlaylistTrackOrderView,
    ) -> Result<Vec<PlaylistTrackEntry>> {
        self.music_player_controller
            .commit_selection(|| self.db.ensure_queue_working_order_initialized(playlist_id))?;
        let (_, total) = self.db.query_queue_working_order_tracks(playlist_id, 0, 0)?;
        let (entries, _) =
            self.db
                .query_queue_working_order_tracks(playlist_id, 0, total.min(u32::MAX as u64) as u32)?;
        if total == 0 || entries.is_empty() {
            let working_order_meta = self.db.get_queue_working_order_meta(playlist_id)?;
            let snapshot_count = self
                .db
                .get_music_list(playlist_id)?
                .map(|list| list.music_count.max(0) as u64)
                .unwrap_or(0);
            warn!(
                playlist_id,
                snapshot_count,
                total,
                entry_count = entries.len(),
                current_epoch = working_order_meta.as_ref().map(|meta| meta.current_epoch),
                authority_revision = working_order_meta.as_ref().map(|meta| meta.authority_revision),
                baseline_revision = working_order_meta.as_ref().map(|meta| meta.baseline_revision),
                origin = ?working_order_meta.as_ref().map(|meta| meta.origin.clone()),
                current_base_kind = ?working_order_meta.as_ref().map(|meta| meta.current_base_kind),
                "ordered_entries_for_view resolved empty queue working order"
            );
        }
        Ok(entries)
    }
    pub(crate) async fn resolve_playlist_entries_for_write(
        &self,
        playlist_id: &str,
        _requested_view: Option<ResolvedPlaylistTrackOrderView>,
    ) -> Result<(Vec<PlaylistTrackEntry>, ResolvedPlaylistTrackOrderView, String)> {
        let (zone_id, _) = self.require_current_authority_zone_binding().await?;
        let resolved_view = ResolvedPlaylistTrackOrderView::QueueWorkingOrder;
        let entries = self
            .ordered_entries_for_view(playlist_id, resolved_view.clone())
            .await?;
        Ok((entries, resolved_view, zone_id))
    }
    pub(super) fn explicit_play_cursors_for_entries(
        &self,
        entries: &[PlaylistTrackEntry],
    ) -> Vec<lianyin_share::structs::query::PlayCursor> {
        entries
            .iter()
            .map(|entry| lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                entry_id: entry.entry_id.clone(),
            })
            .collect()
    }
    fn queue_playback_order_mode(queue_playback_state: Option<&QueuePlaybackState>) -> PlaybackOrderMode {
        queue_playback_state
            .map(|queue_playback_state| queue_playback_state.order_mode)
            .unwrap_or(PlaybackOrderMode::Sequential)
    }
    pub(super) fn queue_resume_entry<'a>(
        entries: &'a [PlaylistTrackEntry],
        state: Option<&QueuePlaybackState>,
    ) -> Option<&'a PlaylistTrackEntry> {
        state
            .into_iter()
            .flat_map(|state| [state.current_entry_id.as_ref(), state.last_entry_id.as_ref()])
            .flatten()
            .find_map(|id| entries.iter().find(|entry| &entry.entry_id == id))
            .or_else(|| entries.first())
    }
    pub(crate) async fn load_queue_playlist_order_into_zone(
        &self,
        zone_id: &str,
        playlist: MusicList,
        entries: &[PlaylistTrackEntry],
        start_music_id: Option<MusicId>,
        start_play_cursor: Option<PlayCursor>,
        publication_permit: crate::queue_working_order::QueueOrderPublicationPermit,
    ) -> Result<()> {
        let started_at = Instant::now();
        let playlist_id = playlist.id.clone();
        let queue_playback_state = self.db.get_queue_playback_state(&playlist.id)?;
        let ordered_music_ids = entries.iter().map(|entry| entry.music_id.clone()).collect();
        let ordered_play_cursors = self.explicit_play_cursors_for_entries(entries);
        let fallback_play_cursor = if start_music_id.is_none() {
            Self::queue_resume_entry(entries, queue_playback_state.as_ref()).map(|entry| PlayCursor::ExplicitEntry {
                entry_id: entry.entry_id.clone(),
            })
        } else {
            None
        };

        if entries.is_empty() {
            let working_order_meta = self.db.get_queue_working_order_meta(&playlist.id)?;
            warn!(
                zone_id,
                queue_id = %playlist_id,
                queue_source_type = ?playlist.source_type,
                playlist_music_count = playlist.music_count,
                snapshot_count = playlist.music_count.max(0) as u64,
                current_epoch = working_order_meta.as_ref().map(|meta| meta.current_epoch),
                authority_revision = working_order_meta.as_ref().map(|meta| meta.authority_revision),
                baseline_revision = working_order_meta.as_ref().map(|meta| meta.baseline_revision),
                origin = ?working_order_meta.as_ref().map(|meta| meta.origin.clone()),
                current_base_kind = ?working_order_meta.as_ref().map(|meta| meta.current_base_kind),
                current_entry_id = ?queue_playback_state.as_ref().and_then(|state| state.current_entry_id.clone()),
                "load_queue_playlist_order_into_zone received empty ordered entries"
            );
        }

        let zone_id = zone_id.to_string();
        let grant = self
            .precise_operation_grant(&zone_id, PreciseGrantEntryPoint::PlaylistTrackReplacement)
            .await?;
        let load_result = self
            .music_player_controller
            .load_queue_with_publication_permit(
                zone_id.clone(),
                playlist,
                start_music_id,
                start_play_cursor.or(fallback_play_cursor),
                ordered_music_ids,
                ordered_play_cursors,
                Some(grant),
                publication_permit,
            )
            .await;
        load_result.map_err(|error| {
            warn!(
                zone_id,
                queue_id = %playlist_id,
                entry_count = entries.len(),
                elapsed_ms = started_at.elapsed().as_millis() as u64,
                error = %error,
                "load_queue_playlist_order_into_zone failed during load_music_list_with_override"
            );
            error
        })?;
        // Selected requests stage mode together with the queue before I/O.
        // Do not overwrite edits made during preparation with this old snapshot.
        if self.music_player_controller.selection_guard().is_none() {
            self.music_player_controller
                .set_playback_order_mode(
                    zone_id.to_string(),
                    Self::queue_playback_order_mode(queue_playback_state.as_ref()),
                )
                .await
                .map_err(|error| {
                    warn!(
                        zone_id,
                        queue_id = %playlist_id,
                        entry_count = entries.len(),
                        elapsed_ms = started_at.elapsed().as_millis() as u64,
                        error = %error,
                        "load_queue_playlist_order_into_zone failed during set_playback_order_mode"
                    );
                    error
                })?;
        }

        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        if elapsed_ms > 200 {
            warn!(
                zone_id,
                queue_id = %playlist_id,
                entry_count = entries.len(),
                elapsed_ms,
                "load_queue_playlist_order_into_zone completed slowly"
            );
        } else {
            debug!(
                zone_id,
                queue_id = %playlist_id,
                entry_count = entries.len(),
                elapsed_ms,
                "load_queue_playlist_order_into_zone completed"
            );
        }

        Ok(())
    }
    pub(crate) async fn reload_zone_playlist_order(
        &self,
        zone_id: &str,
        playlist: MusicList,
        entries: &[PlaylistTrackEntry],
    ) -> Result<()> {
        let queue_playback_state = self.db.get_queue_playback_state(&playlist.id)?;
        self.music_player_controller
            .refresh_queue(
                zone_id.to_string(),
                playlist,
                entries.iter().map(|entry| entry.music_id.clone()).collect(),
                self.explicit_play_cursors_for_entries(entries),
                Self::queue_playback_order_mode(queue_playback_state.as_ref()),
            )
            .await
    }
    pub(crate) async fn queue_holders_by_music_list(&self) -> Result<HashMap<String, Vec<String>>> {
        let started_at = Instant::now();
        let mut holders_by_music_list = HashMap::new();
        let zones = self.music_player_controller.get_all_zones().await?;
        let zone_count = zones.len();
        for zone in zones {
            let zone_id = zone.id.clone();
            let state = self
                .music_player_controller
                .get_player_state_snapshot(zone_id.clone())
                .await?;
            if let Some(music_list_id) = state.music_list_id {
                let holders = holders_by_music_list.entry(music_list_id).or_insert_with(Vec::new);
                if !holders.iter().any(|holder| holder == &zone_id) {
                    holders.push(zone_id.clone());
                }
            }

            let workspace_state = self
                .queue_working_order_runtime
                .build_persisted_workspace_state(zone_id.as_str())
                .await;
            for item in workspace_state.items {
                let holders = holders_by_music_list.entry(item.queue_id).or_insert_with(Vec::new);
                if !holders.iter().any(|holder| holder == &zone_id) {
                    holders.push(zone_id.clone());
                }
            }
        }
        let elapsed_ms = started_at.elapsed().as_millis() as u64;
        if elapsed_ms > 100 {
            warn!(
                zone_count,
                holder_queue_count = holders_by_music_list.len(),
                elapsed_ms,
                "queue_holders_by_music_list completed slowly"
            );
        } else {
            debug!(
                zone_count,
                holder_queue_count = holders_by_music_list.len(),
                elapsed_ms,
                "queue_holders_by_music_list completed"
            );
        }
        Ok(holders_by_music_list)
    }
    pub(crate) fn fork_queue_from_source_queue(
        &self,
        source_queue: &MusicList,
        entries: &[PlaylistTrackEntry],
    ) -> Result<(MusicList, HashMap<MusicListEntryId, MusicListEntryId>)> {
        self.music_player_controller.commit_selection(|| {
            let mut playlist = source_queue.clone();
            playlist.id = Uuid::now_v7().to_string();
            playlist.shared = false;
            let working_entry_ids = entries.iter().map(|entry| entry.entry_id.clone()).collect::<Vec<_>>();
            let copied = self.db.copy_queue_tx(&source_queue.id, &playlist, &working_entry_ids)?;
            Ok((copied.playlist, copied.entry_id_map))
        })
    }
    /// Only the current Zone's own Queue is mutable here. A shared,
    /// foreign or unheld candidate follows the normal creation path.
    pub(super) fn select_source_queue_candidate(
        current_zone_id: &str,
        candidates: impl IntoIterator<Item = (MusicList, Vec<String>)>,
    ) -> Option<MusicList> {
        candidates.into_iter().find_map(|(queue, holders)| {
            (!holders.is_empty() && holders.iter().all(|id| id == current_zone_id)).then_some(queue)
        })
    }

    fn build_source_queue(
        &self,
        queue_name: String,
        source_type: SourceType,
        source_filter: serde_json::Value,
        music_count: usize,
    ) -> MusicList {
        MusicList {
            id: Uuid::now_v7().to_string(),
            kind: ListKind::Queue,
            name: queue_name,
            source_type,
            source_filter: Some(source_filter),
            music_count: music_count as i64,
            ..Default::default()
        }
    }
    pub(crate) async fn reuse_or_create_source_queue(
        &self,
        current_zone_id: &str,
        queue_name: String,
        source_type: SourceType,
        source_filter: serde_json::Value,
        content: &ZoneQueueSubmission,
        policy: SourceQueueReusePolicy,
    ) -> Result<(MusicList, crate::queue_working_order::QueueOrderPublicationPermit)> {
        let started_at = Instant::now();
        let local_endpoint = self.local_endpoint_id().parse()?;
        let (source_type, source_filter) = lianyin_share::structs::zone_control::ZoneQueueSource::from_scope(
            local_endpoint,
            source_type,
            source_filter,
            policy,
        )?
        .queue_scope(local_endpoint)?;
        let holders_by_music_list = self.queue_holders_by_music_list().await?;
        let candidates = self
            .db
            .find_queues_by_source(&source_type, &source_filter)?
            .into_iter()
            .map(|candidate| {
                let holders = holders_by_music_list.get(&candidate.id).cloned().unwrap_or_default();
                (candidate, holders)
            });

        if let Some(mut queue) = Self::select_source_queue_candidate(current_zone_id, candidates) {
            let permit = self
                .queue_working_order_runtime
                .acquire_publication_permit(&queue.id)
                .await;
            queue.name = queue_name;
            self.music_player_controller.commit_selection(|| {
                self.db
                    .reuse_or_replace_queue_tx(&queue, content, local_endpoint, policy)
            })?;
            return Ok((queue, permit));
        }

        let queue = self.build_source_queue(queue_name, source_type, source_filter, content.entries.len());
        self.music_player_controller
            .commit_selection(|| self.db.replace_list_submission_tx(&queue, content, local_endpoint))?;
        let permit = self
            .queue_working_order_runtime
            .acquire_publication_permit(&queue.id)
            .await;
        info!(
            current_zone_id,
            queue_id = %queue.id,
            source_type = ?queue.source_type,
            action = "create_new",
            owner_boundary = "new_current_zone",
            reject_reason = "no_owned_candidate",
            source_count = content.entries.len(),
            elapsed_ms = started_at.elapsed().as_millis() as u64,
            "reuse_or_create_source_queue created queue"
        );
        Ok((queue, permit))
    }
}

impl Handler {
    #[tracing::instrument(skip_all, fields(zone_id = %params.zone_target.zone_id, queue_id = %params.queue_id))]
    pub async fn add_search_music_to_playlist(
        &self,
        params: AddSearchMusicToPlaylistInvoke,
    ) -> Result<AddSearchMusicToPlaylistReturn> {
        use lianyin_share::structs::{
            resource::ResourceReadConstraint,
            sharing::RemoteSource,
            zone_control::{ZoneQueueEdit, ZoneQueueRef, ZoneQueueSourceReference, ZoneQueueSubmissionEntry},
        };
        let content = match params.source {
            ZoneQueueAddSource::Music {
                music_id,
                endpoint_id,
                selection,
            } => {
                let local_music_id = self
                    .localize_search_music_ids(endpoint_id.as_deref(), std::slice::from_ref(&music_id))
                    .await?
                    .into_iter()
                    .next()
                    .ok_or_else(|| anyhow!("search_playlist_add_music_not_localized"))?;
                let original = if let Some(endpoint_id) = endpoint_id {
                    Some(ZoneQueueSourceReference {
                        source: RemoteSource {
                            endpoint_id,
                            remote_id: music_id,
                        },
                        resource: ResourceReadConstraint {
                            content_key: self.db.music_resource_content_key(&local_music_id)?,
                            ..Default::default()
                        },
                    })
                } else {
                    None
                };
                let member = self.selected_member(&local_music_id, selection.as_ref())?;
                let mut entry = ZoneQueueSubmissionEntry::track(local_music_id, member);
                entry.original_sources.extend(original);
                self.prepare_zone_queue_submission(vec![entry])?
            }
            ZoneQueueAddSource::Entry { entry } => {
                let content = self
                    .zone_queue_content(lianyin_share::structs::zone_control::ZoneQueueContentRequest {
                        queue: ZoneQueueRef {
                            target: entry.target,
                            queue_id: entry.queue_id,
                        },
                        read: lianyin_share::structs::zone_control::ZoneQueueContentRead::Entries {
                            entry_ids: vec![entry.entry_id],
                        },
                        expected_version: None,
                    })
                    .await?;
                self.prepare_zone_queue_content(content).await?
            }
        };
        self.edit_zone_queue(
            ZoneQueueRef {
                target: params.zone_target,
                queue_id: params.queue_id,
            },
            params.remote,
            ZoneQueueEdit::Append {
                content,
                position: params.position,
            },
        )
        .await
    }

    pub(super) async fn refresh_committed_queue_holders(
        &self,
        zone_ids: Vec<String>,
        queue: MusicList,
        entries: &[PlaylistTrackEntry],
        publication_permit: &mut crate::queue_working_order::QueueOrderPublicationPermit,
    ) -> Vec<QueueMutationIssue> {
        let mut issues = Vec::new();
        for zone_id in zone_ids {
            match self
                .music_player_controller
                .get_player_state_snapshot(zone_id.clone())
                .await
            {
                Ok(player_state) if player_state.music_list_id.as_deref() == Some(queue.id.as_str()) => {}
                Ok(_) => continue,
                Err(error) => {
                    issues.push(QueueMutationIssue {
                        kind: QueueMutationIssueKind::ProjectionRefresh,
                        zone_id: Some(zone_id),
                        reason: error.to_string(),
                    });
                    continue;
                }
            };
            if let Err(error) = self.reload_zone_playlist_order(&zone_id, queue.clone(), entries).await {
                issues.push(QueueMutationIssue {
                    kind: QueueMutationIssueKind::PlaybackHandoff,
                    zone_id: Some(zone_id),
                    reason: error.to_string(),
                });
                continue;
            }
            if let Err(error) = self
                .publish_queue_order_projection(&zone_id, &queue.id, publication_permit)
                .await
            {
                issues.push(QueueMutationIssue {
                    kind: QueueMutationIssueKind::ProjectionRefresh,
                    zone_id: Some(zone_id),
                    reason: error.to_string(),
                });
            }
        }
        issues
    }
}
