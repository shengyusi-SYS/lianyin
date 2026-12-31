//! Read-only Zone adapters. SQLite owns Queue order; auxiliary owns media adoption.
use super::*;
use lianyin_share::structs::{
    emit::RemoteCoversDownloadedMsg,
    invoke::{
        CoverTemporarilyUnavailable, EnsureCoversInvoke, EnsureInputCoverInvoke, EnsureZoneEntryCoverInvoke,
        EnsureZoneEntryCoverReturn, GetMusicLyricsInvoke, GetZoneEntryLyricsInvoke, GetZoneEntryLyricsReturn,
        GetZoneQueueWindowInvoke, GetZoneQueueWindowReturn, GetZoneQueuesInvoke, GetZoneQueuesReturn,
        PlaylistTrackEntry, SetZoneBrowseQueueInvoke, SetZoneBrowseQueueReturn,
    },
    lyrics::LyricsStatus,
    zone_control::*,
};

impl Handler {
    pub async fn get_zone_queues(&self, params: GetZoneQueuesInvoke) -> Result<GetZoneQueuesReturn> {
        let directory = if self.media_is_local(&params.target) {
            self.read_zone_queues(None, params.target.clone()).await?
        } else {
            let member = self.media_joined_member(&params.target)?;
            let directory = self
                .endpoint_or_err()?
                .request_api()
                .zone_queues(params.target.clone())
                .await?;
            self.db
                .with_zone_playback_membership(&params.target, member, || Ok(()))?;
            anyhow::ensure!(directory.target == params.target, ZoneAccessError::InvalidRequest);
            directory
        };
        let browse_queue_id = self
            .db
            .get_zone_browse_queue(&params.target)?
            .filter(|id| directory.queues.iter().any(|queue| &queue.id == id));
        Ok(GetZoneQueuesReturn {
            directory,
            browse_queue_id,
        })
    }

    pub async fn set_zone_browse_queue(&self, params: SetZoneBrowseQueueInvoke) -> Result<SetZoneBrowseQueueReturn> {
        if self.media_is_local(&params.target) {
            self.media_scope(None, &params.target, &params.queue_id)?;
            let list = self
                .db
                .get_music_list(&params.queue_id)?
                .ok_or(ZoneAccessError::InvalidRequest)?;
            anyhow::ensure!(
                list.kind == lianyin_share::structs::music_list::ListKind::Queue && list.is_visible,
                ZoneAccessError::InvalidRequest
            );
        }
        // Membership/local ownership and the update share the original JSON lock.
        self.db.set_zone_browse_queue(&params)
    }

    pub(crate) async fn read_zone_queues(&self, client: Option<EndpointId>, target: ZoneTarget) -> Result<ZoneQueues> {
        let (member, zone) = self.media_zone_scope(client, &target)?;
        let directory = self.db.read_zone_queue_directory(target.clone())?;
        let (current_member, current_zone) = self.media_zone_scope(client, &target)?;
        anyhow::ensure!(current_member == member, ZoneAccessError::NotMember);
        anyhow::ensure!(
            current_zone
                .workspace_state
                .as_ref()
                .map_or(0, |workspace| workspace.revision)
                == directory.revision
                && zone.workspace_state.as_ref().map_or(0, |workspace| workspace.revision) == directory.revision,
            ZoneAccessError::StaleRevision
        );
        Ok(directory)
    }

    fn media_zone_scope(
        &self,
        client: Option<EndpointId>,
        target: &ZoneTarget,
    ) -> Result<(Option<Uuid>, lianyin_share::structs::player_state::ZoneConfig)> {
        anyhow::ensure!(self.media_is_local(target), ZoneAccessError::InvalidRequest);
        let member = client
            .map(|client| self.db.zone_control_member(&target.zone_id, client))
            .transpose()?;
        let zone = self
            .db
            .get_zone_config(target.zone_id.clone())?
            .ok_or(ZoneAccessError::ZoneGone)?;
        Ok((member.map(|member| member.membership_id), zone))
    }

    pub(crate) fn media_is_local(&self, target: &ZoneTarget) -> bool {
        target.host_endpoint_id.to_string() == self.local_endpoint_id()
    }

    pub(crate) fn media_joined_member(&self, target: &ZoneTarget) -> Result<Uuid> {
        let member = self
            .db
            .get_player_config()?
            .joined_zones
            .into_iter()
            .find(|joined| &joined.target == target)
            .ok_or(ZoneAccessError::NotMember)?;
        self.db
            .with_zone_playback_membership(target, member.membership_id, || Ok(()))?;
        Ok(member.membership_id)
    }

    // Each DB call releases its lock before auxiliary or network IO. Revalidation
    // compares the captured membership, so remove/rejoin cannot revive a read.
    pub(super) fn media_scope(
        &self,
        client: Option<EndpointId>,
        target: &ZoneTarget,
        queue_id: &str,
    ) -> Result<Option<Uuid>> {
        let (member, zone) = self.media_zone_scope(client, target)?;
        anyhow::ensure!(
            zone.workspace_state
                .as_ref()
                .is_some_and(|workspace| workspace.items.iter().any(|item| item.queue_id == queue_id)),
            ZoneAccessError::InvalidRequest
        );
        Ok(member)
    }

    fn media_entry(
        &self,
        client: Option<EndpointId>,
        entry: &ZoneEntryRef,
    ) -> Result<(Option<Uuid>, PlaylistTrackEntry)> {
        let member = self.media_scope(client, &entry.target, &entry.queue_id)?;
        Ok((
            member,
            self.db.resolve_zone_queue_entry(&entry.queue_id, &entry.entry_id)?,
        ))
    }

    fn recheck_media_entry(
        &self,
        client: Option<EndpointId>,
        entry: &ZoneEntryRef,
        member: Option<Uuid>,
        original: &PlaylistTrackEntry,
    ) -> Result<PlaylistTrackEntry> {
        let (current_member, current) = self.media_entry(client, entry)?;
        anyhow::ensure!(current_member == member, ZoneAccessError::NotMember);
        anyhow::ensure!(
            current.music_id == original.music_id && current.music.id == original.music.id,
            ZoneAccessError::StaleRevision
        );
        Ok(current)
    }

    pub async fn get_zone_queue_window(&self, params: GetZoneQueueWindowInvoke) -> Result<GetZoneQueueWindowReturn> {
        if self.media_is_local(&params.target) {
            return self.read_zone_queue_window(None, params).await;
        }
        let member = self.media_joined_member(&params.target)?;
        let response = self
            .endpoint_or_err()?
            .request_api()
            .zone_queue_window(params.clone())
            .await?;
        self.db
            .with_zone_playback_membership(&params.target, member, || Ok(()))?;
        anyhow::ensure!(
            response.target == params.target && response.queue_id == params.queue_id,
            ZoneAccessError::InvalidRequest
        );
        anyhow::ensure!(
            params
                .expected_version
                .as_ref()
                .is_none_or(|version| version == &response.version),
            ZoneAccessError::StaleRevision
        );
        Ok(response)
    }

    pub async fn ensure_input_cover(&self, params: EnsureInputCoverInvoke) -> Result<()> {
        if self.media_is_local(&params.target) {
            self.read_input_cover(None, params).await?;
            return Ok(());
        }
        let member = self.media_joined_member(&params.target)?;
        anyhow::ensure!(
            self.db.get_backend_settings()?.automatic_auxiliary_fetch,
            ZoneMediaError::SourceUnavailable
        );
        let _lease = self
            .music_player_controller
            .retain_input_cover(params.target.clone(), params.cover_hash.clone())
            .await?;
        let bytes = self
            .endpoint_or_err()?
            .request_api()
            .input_cover(params.clone())
            .await?;
        self.db
            .with_zone_playback_membership(&params.target, member, || Ok(()))?;
        lianyin_share::save_cover_to_disk(&params.cover_hash, &bytes)?;
        self.emit_sender
            .remote_covers_downloaded(RemoteCoversDownloadedMsg {
                cover_hashes: vec![params.cover_hash.clone()],
                settled_hashes: vec![params.cover_hash],
                ..Default::default()
            })
            .await;
        Ok(())
    }

    pub(crate) async fn read_input_cover(
        &self,
        client: Option<EndpointId>,
        params: EnsureInputCoverInvoke,
    ) -> Result<Vec<u8>> {
        use lianyin_share::structs::player_state::PlaybackBackgroundIdentity;
        let (member, _) = self.media_zone_scope(client, &params.target)?;
        let state = self
            .music_player_controller
            .get_player_state_snapshot(params.target.zone_id.clone())
            .await?;
        let source = state.playback_source.ok_or(ZoneAccessError::StaleRevision)?;
        anyhow::ensure!(
            source.background == (PlaybackBackgroundIdentity::Input { id: params.input_id })
                && source.live_program.and_then(|p| p.track_id) == Some(params.track_id)
                && state.cover_hash.as_ref() == Some(&params.cover_hash),
            ZoneAccessError::StaleRevision
        );
        let bytes = lianyin_share::load_cover_from_disk(&params.cover_hash).ok_or(ZoneMediaError::SourceUnavailable)?;
        anyhow::ensure!(
            self.media_zone_scope(client, &params.target)?.0 == member,
            ZoneAccessError::StaleRevision
        );
        Ok(bytes)
    }

    pub async fn ensure_zone_entry_cover(
        &self,
        params: EnsureZoneEntryCoverInvoke,
    ) -> Result<EnsureZoneEntryCoverReturn> {
        if self.media_is_local(&params.entry.target) {
            // The local owner already published and validated the file.
            self.read_zone_entry_cover(None, params.clone()).await?;
        } else {
            let member = self.media_joined_member(&params.entry.target)?;
            let missing = lianyin_share::load_cover_from_disk(&params.expected_cover_hash).is_none();
            let downloaded = if missing {
                anyhow::ensure!(
                    self.db.get_backend_settings()?.automatic_auxiliary_fetch,
                    ZoneMediaError::SourceUnavailable
                );
                Some(
                    self.endpoint_or_err()?
                        .request_api()
                        .zone_entry_cover(params.clone())
                        .await?,
                )
            } else {
                None
            };
            self.db
                .with_zone_playback_membership(&params.entry.target, member, || Ok(()))?;
            if let Some(bytes) = downloaded {
                lianyin_share::save_cover_to_disk(&params.expected_cover_hash, &bytes)?;
            }
        }
        self.emit_sender
            .remote_covers_downloaded(RemoteCoversDownloadedMsg {
                cover_hashes: vec![params.expected_cover_hash.clone()],
                settled_hashes: vec![params.expected_cover_hash.clone()],
                ..Default::default()
            })
            .await;
        Ok(ZoneEntryCover {
            entry: params.entry,
            cover_hash: params.expected_cover_hash,
        })
    }

    pub async fn get_zone_entry_lyrics(&self, params: GetZoneEntryLyricsInvoke) -> Result<GetZoneEntryLyricsReturn> {
        if self.media_is_local(&params.entry.target) {
            return self.read_zone_entry_lyrics(None, params).await;
        }
        let member = self.media_joined_member(&params.entry.target)?;
        let response = self
            .endpoint_or_err()?
            .request_api()
            .zone_entry_lyrics(params.clone())
            .await?;
        self.db
            .with_zone_playback_membership(&params.entry.target, member, || Ok(()))?;
        anyhow::ensure!(response.entry == params.entry, ZoneAccessError::InvalidRequest);
        Ok(response)
    }

    pub(crate) async fn read_zone_queue_window(
        &self,
        client: Option<EndpointId>,
        params: GetZoneQueueWindowInvoke,
    ) -> Result<GetZoneQueueWindowReturn> {
        let member = self.media_scope(client, &params.target, &params.queue_id)?;
        // A lower bound on the published metadata this read includes. Later
        // publications overlay the window; unrelated edits do not reject it.
        let metadata_revision = self.db.metadata_publication_revision();
        let snapshot = self.db.query_zone_queue_page(&params)?;
        anyhow::ensure!(
            self.media_scope(client, &params.target, &params.queue_id)? == member,
            ZoneAccessError::NotMember
        );
        let editable_authority = if self
            .queue_working_order_runtime
            .pending_summary(&params.queue_id)
            .await
            .is_none()
        {
            Self::editable_authority_snapshot(
                &params.queue_id,
                snapshot.working_order_meta.as_ref(),
                snapshot.playback_state.as_ref(),
            )
        } else {
            None
        };
        Ok(ZoneQueueWindow {
            sort_field: snapshot.sort_field,
            sort_order: snapshot.sort_order,
            editable_authority,
            target: params.target,
            queue_id: params.queue_id,
            has_more: u64::from(params.offset)
                + snapshot.items.len() as u64
                + u64::from(params.after_entry_id.is_some())
                < snapshot.total,
            items: snapshot.items,
            total: snapshot.total,
            version: snapshot.read_version,
            metadata_revision,
            metadata_epoch: self.db.metadata_publication_epoch(),
            resume_entry_id: snapshot.resume_entry_id,
        })
    }

    pub(crate) async fn read_zone_entry_cover(
        &self,
        client: Option<EndpointId>,
        params: EnsureZoneEntryCoverInvoke,
    ) -> Result<Vec<u8>> {
        let (member, original) = self.media_entry(client, &params.entry)?;
        let matches_hash = |entry: &PlaylistTrackEntry| {
            entry.music.cover_hash == params.expected_cover_hash
                || (!params.expected_cover_hash.is_empty()
                    && entry.music.album_cover_hash == params.expected_cover_hash)
        };
        anyhow::ensure!(matches_hash(&original), ZoneAccessError::StaleRevision);
        let mut bytes = lianyin_share::load_cover_from_disk(&params.expected_cover_hash);
        let mut temporary = false;
        if bytes.is_none() && self.db.get_backend_settings()?.automatic_auxiliary_fetch {
            // This owner publishes adopted metadata. An empty-hash request never
            // succeeds with a newly discovered hash; the updated projection retries.
            let mut demand = EnsureCoversInvoke::default();
            if params.expected_cover_hash.is_empty() {
                demand.music_ids.push(original.music_id.clone());
            } else {
                demand.cover_hashes.push(params.expected_cover_hash.clone());
            }
            temporary = self.fill_covers(demand).await?;
            bytes = lianyin_share::load_cover_from_disk(&params.expected_cover_hash);
        }
        let current = self.recheck_media_entry(client, &params.entry, member, &original)?;
        anyhow::ensure!(matches_hash(&current), ZoneAccessError::StaleRevision);
        anyhow::ensure!(bytes.is_some() || !temporary, CoverTemporarilyUnavailable);
        bytes.ok_or_else(|| ZoneMediaError::SourceUnavailable.into())
    }

    pub(crate) async fn read_zone_entry_lyrics(
        &self,
        client: Option<EndpointId>,
        params: GetZoneEntryLyricsInvoke,
    ) -> Result<GetZoneEntryLyricsReturn> {
        let (member, original) = self.media_entry(client, &params.entry)?;
        let result = self
            .get_music_lyrics(GetMusicLyricsInvoke {
                music_id: original.music_id.clone(),
            })
            .await;
        self.recheck_media_entry(client, &params.entry, member, &original)?;
        let lyrics = result.map_err(|_| ZoneMediaError::SourceUnavailable)?;
        anyhow::ensure!(
            !matches!(
                lyrics.status,
                LyricsStatus::PermissionDenied | LyricsStatus::Unsupported | LyricsStatus::Unavailable
            ),
            ZoneMediaError::SourceUnavailable
        );
        // The legacy local reader also uses Empty for not-yet-acquired lyrics.
        // Only an adopted empty row (or an explicit upstream empty response) is
        // a successful empty result in the exact-entry protocol.
        if lyrics.status == LyricsStatus::Empty && lyrics.source_endpoint_id.is_none() {
            anyhow::ensure!(
                self.db
                    .resolve_music_lyrics_row(&original.music_id)?
                    .is_some_and(|(_, row)| row.is_some()),
                ZoneMediaError::SourceUnavailable
            );
        }
        Ok(ZoneEntryLyrics {
            entry: params.entry,
            lyrics,
        })
    }
}
