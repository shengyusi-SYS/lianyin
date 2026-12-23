#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use std::sync::Mutex;

use lianyin_share::structs::{
    emit::RemoteCoversDownloadedMsg,
    music::{MusicId, MusicMeta},
    player_state::{
        PlaybackBackgroundIdentity, PlaybackPosition, PlaybackSourceProjection, PlaybackState, PlayerState,
    },
};

use crate::plugin::system_media::publish_token::{
    PublishToken, publish_token_matches, restore_input_is_current_generation,
};
use crate::plugin::system_media::types::SystemMediaCapabilities;

use crate::playback_display::{
    PlaybackMetadataFields, display_album, merge_playback_metadata, retains_system_media_track,
    should_reset_playback_metadata, system_media_text, system_media_transport_patch,
};

pub(crate) const DIRTY_PLAYBACK: u32 = 1 << 0;
pub(crate) const DIRTY_METADATA: u32 = 1 << 1;
pub(crate) const DIRTY_ARTWORK: u32 = 1 << 2;
pub(crate) const DIRTY_MEDIA_IDENTITY: u32 = 1 << 3;
pub(crate) const DIRTY_CAPABILITIES: u32 = 1 << 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotificationSnapshot {
    pub(crate) dirty: u32,
    pub(crate) version: u64,
    pub(crate) media_identity_version: u64,
    pub(crate) publish_authority_revision: u64,
    pub(crate) publish_generation: u64,
    pub(crate) capabilities: SystemMediaCapabilities,
    pub(crate) is_playing: Option<bool>,
    pub(crate) waiting_for_playback: bool,
    pub(crate) can_seek: bool,
    pub(crate) position_ms: Option<u64>,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    pub(crate) artwork_bytes: Option<Vec<u8>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtworkRequest {
    pub(crate) input: Option<crate::playback_media::PlaybackMediaSource>,
    pub(crate) music_id: MusicId,
    pub(crate) cover_hash: String,
    pub(crate) generation: u64,
    pub(crate) publish_token: PublishToken,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ArtworkResult {
    pub(crate) music_id: MusicId,
    pub(crate) cover_hash: String,
    pub(crate) generation: u64,
    pub(crate) publish_token: PublishToken,
    pub(crate) artwork_bytes: Vec<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotificationUpdate {
    pub(crate) snapshot: Option<NotificationSnapshot>,
    pub(crate) artwork_request: Option<ArtworkRequest>,
}

#[derive(Debug, Default)]
pub(crate) struct NotificationState {
    pub(crate) publish_token: PublishToken,
    pub(crate) capabilities: SystemMediaCapabilities,
    pub(crate) playback_state: Option<PlaybackState>,
    pub(crate) playback_source: Option<PlaybackSourceProjection>,
    waiting_for_playback: bool,
    precise_progress_held: bool,
    retaining_track_details: bool,
    pub(crate) music_id: Option<MusicId>,
    pub(crate) cover_hash: Option<String>,
    pub(crate) title: Option<String>,
    pub(crate) artist: Option<String>,
    pub(crate) album: Option<String>,
    pub(crate) artwork_bytes: Option<Vec<u8>>,
    pub(crate) artwork_generation: Option<u64>,
    pub(crate) last_position_ms: Option<u64>,
    pub(crate) last_duration_ms: u64,
    pub(crate) version: u64,
    pub(crate) media_identity_version: u64,
}

/// Keep patch generation and synchronous publication in the original cache
/// critical section. Return IO work only after releasing it; the publisher must
/// not re-enter the cache or wait for the UI thread.
pub(crate) fn publish_notification_update(
    cache: &Mutex<Option<NotificationState>>,
    update: impl FnOnce(&mut NotificationState) -> NotificationUpdate,
    publish: impl FnOnce(&NotificationSnapshot),
) -> Option<ArtworkRequest> {
    let mut guard = cache.lock().unwrap_or_else(|error| error.into_inner());
    let update = update(guard.get_or_insert_with(NotificationState::default));
    if let Some(snapshot) = update.snapshot.as_ref() {
        publish(snapshot);
    }
    update.artwork_request
}

impl NotificationState {
    fn media_text(&self) -> (String, String) {
        system_media_text(
            self.playback_source.as_ref(),
            self.title.as_deref(),
            self.artist.as_deref(),
        )
    }

    fn native_waiting_for_playback(&self) -> bool {
        self.waiting_for_playback || (self.playback_state == Some(PlaybackState::Playing) && self.precise_progress_held)
    }

    fn can_seek(&self) -> bool {
        !self.retaining_track_details && self.playback_source.as_ref().is_none_or(|source| source.can_seek)
    }

    pub(crate) fn full_snapshot(&self) -> Option<NotificationSnapshot> {
        let input = self
            .playback_source
            .as_ref()
            .is_some_and(|source| matches!(source.background, PlaybackBackgroundIdentity::Input { .. }));
        if self.music_id.is_none() && !input {
            return None;
        }
        let (title, artist) = self.media_text();
        Some(NotificationSnapshot {
            dirty: DIRTY_PLAYBACK | DIRTY_METADATA | DIRTY_ARTWORK | DIRTY_MEDIA_IDENTITY | DIRTY_CAPABILITIES,
            version: self.version,
            media_identity_version: self.media_identity_version,
            publish_authority_revision: self.publish_token.authority_revision,
            publish_generation: self.publish_token.publish_generation,
            capabilities: self.capabilities,
            is_playing: Some(
                self.playback_state == Some(PlaybackState::Playing) && !self.native_waiting_for_playback(),
            ),
            waiting_for_playback: self.native_waiting_for_playback(),
            can_seek: self.can_seek(),
            position_ms: Some(self.last_position_ms.unwrap_or(0)),
            duration_ms: Some(self.last_duration_ms),
            title: Some(title),
            artist: Some(artist),
            album: Some(display_album(self.album.as_deref())),
            artwork_bytes: self.artwork_bytes.clone(),
        })
    }

    pub(crate) fn apply_capabilities(
        &mut self,
        capabilities: SystemMediaCapabilities,
        publish_token: &PublishToken,
    ) -> Option<NotificationSnapshot> {
        if !publish_token_matches(&self.publish_token, publish_token) || self.capabilities == capabilities {
            return None;
        }
        self.capabilities = capabilities;
        self.version += 1;
        Some(NotificationSnapshot {
            dirty: DIRTY_CAPABILITIES,
            version: self.version,
            media_identity_version: self.media_identity_version,
            publish_authority_revision: self.publish_token.authority_revision,
            publish_generation: self.publish_token.publish_generation,
            capabilities,
            is_playing: None,
            waiting_for_playback: self.native_waiting_for_playback(),
            can_seek: self.can_seek(),
            position_ms: None,
            duration_ms: None,
            title: None,
            artist: None,
            album: None,
            artwork_bytes: None,
        })
    }

    fn can_seed_from_player_state(player_state: &PlayerState) -> bool {
        player_state.playback_state.is_some()
            && (player_state.music_id.is_some()
                || player_state
                    .playback_source
                    .as_ref()
                    .is_some_and(|source| matches!(source.background, PlaybackBackgroundIdentity::Input { .. })))
    }

    /// Callback eligibility can change while the adopted display content remains
    /// current. Transfer unfinished artwork work to the new publication token.
    pub(crate) fn adopt_publish_token(&mut self, publish_token: PublishToken) -> NotificationUpdate {
        if self.publish_token == publish_token {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        }
        if publish_token.target.is_none() || self.publish_token.target != publish_token.target {
            return self.clear_for_authority_change(publish_token);
        }
        self.publish_token = publish_token;
        if self.publish_token.guard.is_none() {
            self.capabilities = SystemMediaCapabilities::default();
        }
        let token = self.publish_token.clone();
        let snapshot = self.playback_refresh_snapshot(None, &token);
        let artwork_request =
            if self.artwork_bytes.is_none() && self.cover_hash.as_ref().is_some_and(|hash| !hash.is_empty()) {
                self.issue_artwork_request()
            } else {
                None
            };
        NotificationUpdate {
            snapshot,
            artwork_request,
        }
    }

    pub(crate) fn clear_for_authority_change(&mut self, publish_token: PublishToken) -> NotificationUpdate {
        let token_changed = self.publish_token != publish_token;
        let capabilities_changed = self.capabilities != SystemMediaCapabilities::default();
        self.capabilities = SystemMediaCapabilities::default();
        let had_visible_state = self.playback_state.is_some()
            || self.music_id.is_some()
            || self.cover_hash.is_some()
            || self.title.is_some()
            || self.artist.is_some()
            || self.album.is_some()
            || self.artwork_bytes.is_some()
            || self.last_position_ms.is_some()
            || self.last_duration_ms > 0;

        self.playback_state = None;
        self.playback_source = None;
        self.waiting_for_playback = false;
        self.precise_progress_held = false;
        self.retaining_track_details = false;
        self.music_id = None;
        self.cover_hash = None;
        self.title = None;
        self.artist = None;
        self.album = None;
        self.artwork_bytes = None;
        self.artwork_generation = None;
        self.last_position_ms = None;
        self.last_duration_ms = 0;
        self.publish_token = publish_token;

        if !had_visible_state {
            if token_changed || capabilities_changed {
                self.version += 1;
                return NotificationUpdate {
                    snapshot: Some(NotificationSnapshot {
                        dirty: DIRTY_CAPABILITIES,
                        version: self.version,
                        media_identity_version: self.media_identity_version,
                        publish_authority_revision: self.publish_token.authority_revision,
                        publish_generation: self.publish_token.publish_generation,
                        capabilities: self.capabilities,
                        is_playing: None,
                        waiting_for_playback: self.native_waiting_for_playback(),
                        can_seek: self.can_seek(),
                        position_ms: None,
                        duration_ms: None,
                        title: None,
                        artist: None,
                        album: None,
                        artwork_bytes: None,
                    }),
                    artwork_request: None,
                };
            }
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        }

        self.version += 1;
        self.media_identity_version += 1;

        NotificationUpdate {
            snapshot: Some(NotificationSnapshot {
                dirty: DIRTY_PLAYBACK | DIRTY_METADATA | DIRTY_ARTWORK | DIRTY_MEDIA_IDENTITY | DIRTY_CAPABILITIES,
                version: self.version,
                media_identity_version: self.media_identity_version,
                publish_authority_revision: self.publish_token.authority_revision,
                publish_generation: self.publish_token.publish_generation,
                capabilities: self.capabilities,
                is_playing: Some(false),
                waiting_for_playback: self.native_waiting_for_playback(),
                can_seek: self.can_seek(),
                position_ms: Some(0),
                duration_ms: Some(0),
                title: Some(String::new()),
                artist: Some(String::new()),
                album: Some(String::new()),
                artwork_bytes: None,
            }),
            artwork_request: None,
        }
    }

    pub(crate) fn apply_player_state(
        &mut self,
        player_state: &PlayerState,
        publish_token: &PublishToken,
    ) -> NotificationUpdate {
        if !publish_token_matches(&self.publish_token, publish_token) {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        }

        let is_empty_state = self.playback_state.is_none()
            && self.music_id.is_none()
            && self.cover_hash.is_none()
            && self.title.is_none()
            && self.artist.is_none()
            && self.album.is_none()
            && self.artwork_bytes.is_none()
            && self.last_position_ms.is_none()
            && self.last_duration_ms == 0;
        if is_empty_state && !Self::can_seed_from_player_state(player_state) {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        }

        self.publish_token = publish_token.clone();
        let seek_before = self.can_seek();
        if player_state.selection.is_some() || player_state.playback_source.is_some() {
            self.retaining_track_details = retains_system_media_track(player_state);
        }
        let transport = self
            .retaining_track_details
            .then(|| system_media_transport_patch(player_state));
        let player_state = transport.as_ref().unwrap_or(player_state);
        let source_changed = player_state.playback_source.as_ref().is_some_and(|source| {
            self.playback_source.as_ref().map(|previous| &previous.background) != Some(&source.background)
        });
        let requires_reset = should_reset_playback_metadata(
            self.playback_source.as_ref().map(|source| &source.background),
            self.music_id.as_ref(),
            player_state,
        );
        let previous_input_track = self.playback_source.as_ref().and_then(|source| source.input_track());
        let program_changed = player_state.playback_source.as_ref().is_some_and(|source| {
            self.playback_source.as_ref().and_then(|old| old.live_program.as_ref()) != source.live_program.as_ref()
        });
        let input_track_changed = player_state
            .playback_source
            .as_ref()
            .is_some_and(|s| s.input_track() != previous_input_track);
        if let Some(source) = &player_state.playback_source {
            self.playback_source = Some(source.clone());
        }
        let is_song = self
            .playback_source
            .as_ref()
            .is_none_or(|source| source.background == PlaybackBackgroundIdentity::Queue);
        let input_track = self
            .playback_source
            .as_ref()
            .and_then(|source| source.input_track())
            .is_some();
        let requires_reset = requires_reset || input_track_changed;
        let effective_state = player_state.playback_state.or(self.playback_state);
        let waiting = player_state
            .playback_control
            .map(|control| control.waiting_for_playback)
            .unwrap_or_else(|| {
                player_state
                    .playback_state
                    .map(|state| state == PlaybackState::Buffering)
                    .unwrap_or(self.waiting_for_playback)
            });
        let precise_progress_held = if player_state.precise_progress.is_some() || player_state.playback_state.is_some()
        {
            player_state.playback_progress_held()
        } else {
            self.precise_progress_held
        };
        let state_changed = precise_progress_held != self.precise_progress_held
            || (player_state.playback_state.is_some() && self.playback_state != player_state.playback_state)
            || waiting != self.waiting_for_playback;
        self.waiting_for_playback = waiting;
        self.precise_progress_held = precise_progress_held;
        let track_changed = player_state.music_id.is_some() && self.music_id != player_state.music_id;
        let cover_changed = player_state.cover_hash.is_some() && self.cover_hash != player_state.cover_hash;
        let metadata_changed = requires_reset
            || track_changed
            || cover_changed
            || program_changed
            || player_state.title.is_some()
            || player_state.artist.is_some()
            || player_state.album.is_some()
            || player_state.cover_hash.is_some();
        let is_playing = effective_state == Some(PlaybackState::Playing) && !waiting && !precise_progress_held;
        let new_duration = player_state
            .playback_position
            .as_ref()
            .map(|pos| pos.total_ms)
            .unwrap_or(0);
        let new_position = player_state.playback_position.as_ref().map(|pos| pos.current_ms);
        let duration_changed = new_duration > 0 && new_duration != self.last_duration_ms;
        let position_changed = new_position.is_some() && new_position != self.last_position_ms;
        let is_playing_for_sync = if self.playback_state.is_none() && duration_changed {
            false
        } else {
            is_playing
        };

        let merged_metadata = merge_playback_metadata(
            &PlaybackMetadataFields {
                music_id: self.music_id.clone(),
                cover_hash: self.cover_hash.clone(),
                title: self.title.clone(),
                artist: self.artist.clone(),
                album: self.album.clone(),
            },
            player_state,
            requires_reset,
        );

        let mut dirty = 0;
        if input_track_changed
            || state_changed
            || duration_changed
            || position_changed
            || source_changed
            || seek_before != self.can_seek()
        {
            dirty |= DIRTY_PLAYBACK;
        }
        if metadata_changed {
            dirty |= DIRTY_METADATA;
        }
        if track_changed || requires_reset || cover_changed {
            dirty |= DIRTY_MEDIA_IDENTITY;
            dirty |= DIRTY_ARTWORK;
            self.artwork_bytes = None;
            self.artwork_generation = None;
        }

        if player_state.playback_state.is_some() {
            self.playback_state = player_state.playback_state;
        }
        self.music_id = if is_song { merged_metadata.music_id } else { None };
        self.cover_hash = if is_song || input_track {
            merged_metadata.cover_hash
        } else {
            None
        };
        self.title = merged_metadata.title;
        self.artist = if is_song { merged_metadata.artist } else { None };
        self.album = if is_song || input_track {
            merged_metadata.album
        } else {
            None
        };
        if new_duration > 0 {
            self.last_duration_ms = new_duration;
        } else if requires_reset || program_changed {
            self.last_duration_ms = 0;
        }
        if let Some(new_position) = new_position {
            self.last_position_ms = Some(new_position);
        } else if requires_reset {
            self.last_position_ms = None;
        }

        if dirty == 0 {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        }

        self.version += 1;
        if dirty & DIRTY_MEDIA_IDENTITY != 0 {
            self.media_identity_version += 1;
        }
        let media_text = (dirty & DIRTY_METADATA != 0).then(|| self.media_text());
        let (title, artist) = media_text.unzip();
        let snapshot = NotificationSnapshot {
            dirty,
            version: self.version,
            media_identity_version: self.media_identity_version,
            publish_authority_revision: self.publish_token.authority_revision,
            publish_generation: self.publish_token.publish_generation,
            capabilities: self.capabilities,
            is_playing: (dirty & DIRTY_PLAYBACK != 0).then_some(is_playing_for_sync),
            waiting_for_playback: self.native_waiting_for_playback(),
            can_seek: self.can_seek(),
            position_ms: (dirty & DIRTY_PLAYBACK != 0).then(|| self.last_position_ms.unwrap_or(0)),
            duration_ms: (dirty & DIRTY_PLAYBACK != 0).then_some(self.last_duration_ms),
            title,
            artist,
            album: (dirty & DIRTY_METADATA != 0).then(|| display_album(self.album.as_deref())),
            artwork_bytes: (dirty & DIRTY_ARTWORK != 0)
                .then(|| self.artwork_bytes.clone())
                .flatten(),
        };

        let artwork_request = if dirty & DIRTY_ARTWORK != 0 {
            self.issue_artwork_request()
        } else {
            None
        };

        NotificationUpdate {
            snapshot: Some(snapshot),
            artwork_request,
        }
    }

    pub(crate) fn apply_music_metadata_update(
        &mut self,
        musics: &[MusicMeta],
        publish_token: &PublishToken,
    ) -> NotificationUpdate {
        if !publish_token_matches(&self.publish_token, publish_token) {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        }

        let Some(current_music_id) = self.music_id.as_ref() else {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        };
        let Some(updated_music) = musics.iter().find(|music| music.id == *current_music_id) else {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        };

        let cover_changed = self.cover_hash.as_deref() != Some(updated_music.cover_hash.as_str());
        self.title = Some(updated_music.title.clone());
        self.artist = Some(updated_music.artist.clone());
        self.album = Some(updated_music.album.clone());
        self.cover_hash = (!updated_music.cover_hash.is_empty()).then(|| updated_music.cover_hash.clone());
        if cover_changed {
            self.artwork_bytes = None;
            self.artwork_generation = None;
        }

        let artwork_missing_for_current_cover =
            !cover_changed && self.artwork_bytes.is_none() && self.cover_hash.is_some();

        self.version += 1;
        let (title, artist) = self.media_text();
        let mut dirty = DIRTY_METADATA;
        if cover_changed {
            dirty |= DIRTY_ARTWORK;
        }
        let artwork_request = if cover_changed || artwork_missing_for_current_cover {
            self.issue_artwork_request()
        } else {
            None
        };
        NotificationUpdate {
            snapshot: Some(NotificationSnapshot {
                dirty,
                version: self.version,
                media_identity_version: self.media_identity_version,
                publish_authority_revision: self.publish_token.authority_revision,
                publish_generation: self.publish_token.publish_generation,
                capabilities: self.capabilities,
                is_playing: None,
                waiting_for_playback: self.native_waiting_for_playback(),
                can_seek: self.can_seek(),
                position_ms: None,
                duration_ms: None,
                title: Some(title),
                artist: Some(artist),
                album: Some(display_album(self.album.as_deref())),
                artwork_bytes: cover_changed.then(|| self.artwork_bytes.clone()).flatten(),
            }),
            artwork_request,
        }
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn playback_refresh_snapshot(
        &mut self,
        playback_position: Option<&PlaybackPosition>,
        publish_token: &PublishToken,
    ) -> Option<NotificationSnapshot> {
        if !publish_token_matches(&self.publish_token, publish_token) {
            return None;
        }

        if !self.retaining_track_details
            && let Some(playback_position) = playback_position
        {
            self.last_position_ms = Some(playback_position.current_ms);
            if playback_position.total_ms > 0 {
                self.last_duration_ms = playback_position.total_ms;
            }
        }

        self.version += 1;
        Some(NotificationSnapshot {
            dirty: DIRTY_PLAYBACK | DIRTY_CAPABILITIES,
            version: self.version,
            media_identity_version: self.media_identity_version,
            publish_authority_revision: self.publish_token.authority_revision,
            publish_generation: self.publish_token.publish_generation,
            capabilities: self.capabilities,
            is_playing: Some(
                self.playback_state == Some(PlaybackState::Playing) && !self.native_waiting_for_playback(),
            ),
            waiting_for_playback: self.native_waiting_for_playback(),
            can_seek: self.can_seek(),
            position_ms: Some(self.last_position_ms.unwrap_or(0)),
            duration_ms: Some(self.last_duration_ms),
            title: None,
            artist: None,
            album: None,
            artwork_bytes: None,
        })
    }

    pub(crate) fn apply_remote_cover_downloaded(
        &mut self,
        downloaded: &RemoteCoversDownloadedMsg,
        publish_token: &PublishToken,
    ) -> NotificationUpdate {
        if !publish_token_matches(&self.publish_token, publish_token) {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: None,
            };
        }

        if self
            .cover_hash
            .as_ref()
            .is_some_and(|hash| downloaded.cover_hashes.iter().any(|item| item == hash))
        {
            return NotificationUpdate {
                snapshot: None,
                artwork_request: self.issue_artwork_request(),
            };
        }

        NotificationUpdate {
            snapshot: None,
            artwork_request: None,
        }
    }

    pub(crate) fn apply_artwork_result(&mut self, result: ArtworkResult) -> Option<NotificationSnapshot> {
        let music_matches = self.artwork_identity().as_ref() == Some(&result.music_id);
        let cover_matches = self.cover_hash.as_deref() == Some(result.cover_hash.as_str());
        let generation_matches = self.artwork_generation == Some(result.generation);
        let publish_token_matches = restore_input_is_current_generation(&self.publish_token, &result.publish_token);
        if !music_matches || !cover_matches || !generation_matches || !publish_token_matches {
            tracing::debug!(
                request_music_id = %result.music_id,
                request_cover_hash = %result.cover_hash,
                request_generation = result.generation,
                request_publish_generation = result.publish_token.publish_generation,
                current_music_id = ?self.music_id,
                current_cover_hash = ?self.cover_hash,
                current_generation = ?self.artwork_generation,
                current_publish_generation = self.publish_token.publish_generation,
                music_matches,
                cover_matches,
                generation_matches,
                publish_token_matches,
                "android_media: drop artwork result because cache state no longer matches"
            );
            return None;
        }

        self.artwork_bytes = Some(result.artwork_bytes);
        self.version += 1;
        Some(NotificationSnapshot {
            dirty: DIRTY_ARTWORK,
            version: self.version,
            media_identity_version: self.media_identity_version,
            publish_authority_revision: self.publish_token.authority_revision,
            publish_generation: self.publish_token.publish_generation,
            capabilities: self.capabilities,
            is_playing: None,
            waiting_for_playback: self.native_waiting_for_playback(),
            can_seek: self.can_seek(),
            position_ms: None,
            duration_ms: None,
            title: None,
            artist: None,
            album: None,
            artwork_bytes: self.artwork_bytes.clone(),
        })
    }

    // Correlation key for the existing artwork worker only. Input artwork is
    // resolved by its Zone reference and never looked up as a library song.
    fn artwork_identity(&self) -> Option<MusicId> {
        self.music_id.clone().or_else(|| {
            let (_, id) = self.playback_source.as_ref()?.input_track()?;
            self.cover_hash.as_ref().filter(|h| !h.is_empty()).map(|_| id.into())
        })
    }

    fn issue_artwork_request(&mut self) -> Option<ArtworkRequest> {
        let music_id = self.artwork_identity()?;
        let cover_hash = self.cover_hash.clone().unwrap_or_default();
        let next_generation = self.artwork_generation.unwrap_or(0) + 1;
        self.artwork_generation = Some(next_generation);
        Some(ArtworkRequest {
            input: self.publish_token.target.as_ref().and_then(|target| {
                crate::playback_media::PlaybackMediaSource::input(target, self.playback_source.as_ref())
            }),
            music_id,
            cover_hash,
            generation: next_generation,
            publish_token: self.publish_token.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::{
        emit::RemoteCoversDownloadedMsg,
        music::MusicId,
        player_state::{PlaybackPosition, PlaybackState, PlayerState},
    };

    use crate::plugin::system_media::publish_token::PublishToken;

    use super::{
        ArtworkResult, DIRTY_ARTWORK, DIRTY_CAPABILITIES, DIRTY_MEDIA_IDENTITY, DIRTY_PLAYBACK, NotificationState,
    };

    #[test]
    fn audio_resource_notification_input_replaces_song_and_seeds_generation() {
        use lianyin_share::structs::player_state::{PlaybackBackgroundIdentity, PlaybackSourceProjection};
        let token = publish_token();
        let mut state = NotificationState::default();
        let song_update = state.apply_player_state(
            &PlayerState::new()
                .with_music_id(test_music_id("song"))
                .with_title("Old song".into())
                .with_artist("Old artist".into())
                .with_album("Old album".into())
                .with_cover_hash("old-cover".into())
                .with_playback_state(PlaybackState::Playing),
            &token,
        );
        let artwork = song_update.artwork_request.expect("song artwork request");
        state
            .apply_artwork_result(ArtworkResult {
                music_id: artwork.music_id,
                cover_hash: artwork.cover_hash,
                generation: artwork.generation,
                publish_token: artwork.publish_token,
                artwork_bytes: vec![1, 2, 3],
            })
            .expect("matching song artwork");
        let old_identity_version = state.media_identity_version;
        let mut input = PlayerState::new()
            .with_title("Live input".into())
            .with_playback_state(PlaybackState::Playing);
        input.playback_source = Some(PlaybackSourceProjection {
            background: PlaybackBackgroundIdentity::Input {
                id: uuid::Uuid::from_u128(17),
            },
            can_seek: false,
            live_program: None,
        });
        let update = state.apply_player_state(&input, &token);
        let snapshot = update.snapshot.expect("input snapshot");
        assert_eq!(snapshot.title.as_deref(), Some("Live input"));
        assert_eq!(snapshot.artist.as_deref(), Some(""));
        assert_eq!(snapshot.dirty & DIRTY_MEDIA_IDENTITY, DIRTY_MEDIA_IDENTITY);
        assert_eq!(snapshot.media_identity_version, old_identity_version + 1);
        assert_eq!(snapshot.album.as_deref(), Some(""));
        assert_eq!(snapshot.dirty & DIRTY_ARTWORK, DIRTY_ARTWORK);
        assert!(snapshot.artwork_bytes.is_none());
        assert!(state.music_id.is_none());
        assert!(state.album.is_none());
        assert!(state.cover_hash.is_none());
        assert!(state.artwork_bytes.is_none());
        assert!(update.artwork_request.is_none());
        assert!(!snapshot.can_seek);
        let full = state.full_snapshot().expect("input is visible without a MusicId");
        assert_eq!(full.title.as_deref(), Some("Live input"));
        assert_eq!(full.artist.as_deref(), Some(""));
        assert!(!full.can_seek);
        let identity_version = snapshot.media_identity_version;
        let mut tick = PlayerState::new().with_playback_position(PlaybackPosition {
            current_ms: 100,
            total_ms: 0,
            buffer_fill: 0.0,
        });
        tick.playback_source = input.playback_source.clone();
        let tick = state.apply_player_state(&tick, &token).snapshot.expect("position tick");
        assert_eq!(tick.media_identity_version, identity_version);
        assert_eq!(state.title.as_deref(), Some("Live input"));
        assert!(!tick.can_seek);
        let mut fresh = NotificationState::default();
        let snapshot = fresh
            .apply_player_state(&input, &token)
            .snapshot
            .expect("input baseline");
        assert_eq!(snapshot.title.as_deref(), Some("Live input"));
    }

    #[test]
    fn live_program_updates_system_metadata_for_the_same_station() {
        use lianyin_share::structs::player_state::{LiveProgram, PlaybackBackgroundIdentity, PlaybackSourceProjection};

        let token = publish_token();
        let mut state = NotificationState::default();
        let mut playback = PlayerState::new()
            .with_music_id(test_music_id("radio"))
            .with_title("Fixture FM".into())
            .with_playback_state(PlaybackState::Playing);
        playback.playback_source = Some(PlaybackSourceProjection {
            background: PlaybackBackgroundIdentity::Queue,
            can_seek: false,
            live_program: None,
        });
        let baseline = state.apply_player_state(&playback, &token).snapshot.unwrap();
        assert_eq!(baseline.title.as_deref(), Some("Fixture FM"));

        let mut patch = PlayerState::new();
        patch.playback_source = playback.playback_source.clone();
        patch.playback_source.as_mut().unwrap().live_program = Some(LiveProgram {
            track_id: None,
            title: "Artist A - Track A".into(),
            artist: None,
        });
        let first = state.apply_player_state(&patch, &token).snapshot.unwrap();
        assert_eq!(first.dirty, super::DIRTY_METADATA);
        assert_eq!(first.title.as_deref(), Some("Artist A - Track A"));
        assert_eq!(first.artist.as_deref(), Some("Fixture FM"));
        assert_eq!(first.media_identity_version, baseline.media_identity_version);
        assert!(state.apply_player_state(&patch, &token).snapshot.is_none());

        patch.playback_source.as_mut().unwrap().live_program = Some(LiveProgram {
            track_id: None,
            title: "Show B".into(),
            artist: Some("Host B".into()),
        });
        let next = state.apply_player_state(&patch, &token).snapshot.unwrap();
        assert_eq!(next.title.as_deref(), Some("Show B"));
        assert_eq!(next.artist.as_deref(), Some("Host B · Fixture FM"));
        assert_eq!(next.media_identity_version, baseline.media_identity_version);

        patch.playback_source = playback.playback_source;
        let cleared = state.apply_player_state(&patch, &token).snapshot.unwrap();
        assert_eq!(cleared.title.as_deref(), Some("Fixture FM"));
        assert_eq!(cleared.artist.as_deref(), Some(""));
    }

    #[test]
    fn live_program_updates_external_track_without_enabling_seek() {
        use lianyin_share::structs::player_state::{LiveProgram, PlaybackBackgroundIdentity, PlaybackSourceProjection};
        let mut state = NotificationState::default();
        let token = publish_token();
        let mut playback = PlayerState::new()
            .with_title("Audio".into())
            .with_playback_state(PlaybackState::Playing);
        let id = uuid::Uuid::now_v7();
        let track = |artist| PlaybackSourceProjection {
            background: PlaybackBackgroundIdentity::Input { id },
            can_seek: false,
            live_program: Some(LiveProgram {
                track_id: Some(uuid::Uuid::now_v7()),
                title: "Demo".into(),
                artist,
            }),
        };
        playback.playback_source = Some(track(Some("Artist".into())));
        playback.cover_hash = Some("live-demo".into());
        let first = state.apply_player_state(&playback, &token).snapshot.unwrap();
        assert_eq!(first.artist.as_deref(), Some("Artist"));
        assert!(!state.can_seek());
        playback.playback_source = Some(track(None));
        playback.cover_hash = None;
        let second = state.apply_player_state(&playback, &token).snapshot.unwrap();
        assert_eq!(second.title.as_deref(), Some("Demo"));
        assert_eq!(second.artist.as_deref(), Some(""));
        assert!(state.cover_hash.is_none());
        assert_ne!(first.media_identity_version, second.media_identity_version);
        assert_eq!(second.duration_ms, Some(0));
        playback.playback_source.as_mut().unwrap().live_program = None;
        let cleared = state.apply_player_state(&playback, &token).snapshot.unwrap();
        assert_ne!(cleared.dirty & super::DIRTY_ARTWORK, 0);
        assert_eq!(cleared.title.as_deref(), Some("Audio"));
    }
    fn test_music_id(seed: &str) -> MusicId {
        let mut bytes = [0_u8; 16];
        for (index, byte) in seed.bytes().enumerate() {
            let primary = index % 16;
            let secondary = (index * 7 + 3) % 16;
            bytes[primary] = bytes[primary].wrapping_add(byte);
            bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        uuid::Uuid::from_bytes(bytes).into()
    }

    fn build_meta(
        id: &str,
        title: &str,
        artist: &str,
        album: &str,
        cover_hash: &str,
    ) -> lianyin_share::structs::music::MusicMeta {
        lianyin_share::structs::music::MusicMeta {
            id: test_music_id(id),
            hash: format!("hash-{id}"),
            artist_credit: Default::default(),
            release: Default::default(),
            content_key: None,
            cover_hash: cover_hash.to_string(),
            album_cover_hash: String::new(),
            title: title.to_string(),
            artist: artist.to_string(),
            artists: vec![],
            album: album.to_string(),
            album_artist: String::new(),
            quality: String::new(),
            size: 0,
            duration_ms: 0,
            source: String::new(),
            track_number: 0,
            disc_number: 0,
            year: 0,
            genre: String::new(),
            artist_letter: String::new(),
            origin_type: String::new(),
            file_name: String::new(),
            ..Default::default()
        }
    }

    fn publish_token() -> PublishToken {
        PublishToken::default()
    }

    // T0: real reducer and the production publication critical section, with
    // a recording synchronous JNI boundary. No threads, timing or platform IO.
    #[test]
    fn android_notification_snapshot_publication_orders_capabilities_and_artwork() {
        use super::{DIRTY_CAPABILITIES, NotificationUpdate, SystemMediaCapabilities, publish_notification_update};
        use std::sync::{Mutex, TryLockError};
        for capability_first in [true, false] {
            let token = publish_token();
            let cache = Mutex::new(Some(NotificationState {
                publish_token: token.clone(),
                music_id: Some(test_music_id("same")),
                cover_hash: Some("cover".into()),
                artwork_generation: Some(1),
                title: Some("Same title".into()),
                last_position_ms: Some(120),
                ..Default::default()
            }));
            let mut published = Vec::new();
            for capability in [capability_first, !capability_first] {
                let request = publish_notification_update(
                    &cache,
                    |state| {
                        let snapshot = if capability {
                            state.apply_capabilities(
                                SystemMediaCapabilities {
                                    seek: true,
                                    ..Default::default()
                                },
                                &token,
                            )
                        } else {
                            state.apply_artwork_result(ArtworkResult {
                                music_id: test_music_id("same"),
                                cover_hash: "cover".into(),
                                generation: 1,
                                publish_token: token.clone(),
                                artwork_bytes: vec![7],
                            })
                        };
                        NotificationUpdate {
                            snapshot,
                            artwork_request: None,
                        }
                    },
                    |snapshot| {
                        assert!(
                            matches!(cache.try_lock(), Err(TryLockError::WouldBlock)),
                            "a later cache mutation must not overtake synchronous publication"
                        );
                        published.push(snapshot.clone());
                    },
                );
                assert!(request.is_none());
            }
            assert_eq!(published.iter().map(|s| s.version).collect::<Vec<_>>(), [1, 2]);
            let expected_dirty = if capability_first {
                [DIRTY_CAPABILITIES, DIRTY_ARTWORK]
            } else {
                [DIRTY_ARTWORK, DIRTY_CAPABILITIES]
            };
            assert_eq!(published.iter().map(|s| s.dirty).collect::<Vec<_>>(), expected_dirty);
            let guard = cache.try_lock().unwrap();
            let state = guard.as_ref().unwrap();
            assert_eq!(state.capabilities.command_bits(), 16);
            assert_eq!(state.artwork_bytes.as_deref(), Some([7].as_slice()));
            assert_eq!(state.title.as_deref(), Some("Same title"));
            assert_eq!(state.last_position_ms, Some(120));
        }
    }

    #[test]
    fn android_notification_snapshot_capability_only_update_preserves_playback_and_artwork() {
        use super::{DIRTY_CAPABILITIES, SystemMediaCapabilities};
        let token = PublishToken::new(3, 4, Some("zone-a".into()));
        let mut state = NotificationState {
            publish_token: token.clone(),
            playback_state: Some(PlaybackState::Playing),
            title: Some("Current song".into()),
            artwork_bytes: Some(vec![1, 2]),
            last_position_ms: Some(120),
            media_identity_version: 7,
            ..Default::default()
        };
        let capabilities = SystemMediaCapabilities {
            seek: true,
            ..Default::default()
        };
        let patch = state
            .apply_capabilities(capabilities, &token)
            .expect("permission update is published");
        assert_eq!(patch.dirty, DIRTY_CAPABILITIES);
        assert_eq!(patch.capabilities.command_bits(), 16, "JNI bit for Seek");
        assert_eq!(patch.media_identity_version, 7);
        assert_eq!(patch.publish_generation, 4);
        assert!(patch.is_playing.is_none() && patch.position_ms.is_none() && patch.artwork_bytes.is_none());
        assert_eq!(state.playback_state, Some(PlaybackState::Playing));
        assert_eq!(state.title.as_deref(), Some("Current song"));
        assert_eq!(state.last_position_ms, Some(120));
        assert_eq!(state.artwork_bytes.as_deref(), Some([1, 2].as_slice()));
        assert!(state.apply_capabilities(capabilities, &token).is_none());
        assert!(
            state
                .apply_capabilities(
                    SystemMediaCapabilities::default(),
                    &PublishToken::new(3, 3, Some("zone-a".into()))
                )
                .is_none()
        );
        assert_eq!(state.capabilities, capabilities);
    }

    #[test]
    fn android_notification_snapshot_music_metadata_update_only_applies_to_current_track() {
        let mut state = NotificationState::default();
        state.music_id = Some(test_music_id("music-a"));
        state.title = Some("Old".to_string());

        let update = state.apply_music_metadata_update(
            &[build_meta("music-b", "New", "Artist", "Album", "cover")],
            &publish_token(),
        );

        assert!(update.snapshot.is_none());
        assert_eq!(state.title.as_deref(), Some("Old"));
    }

    #[test]
    fn android_notification_snapshot_music_metadata_update_retries_artwork_when_same_cover_is_still_missing() {
        let mut state = NotificationState::default();
        state.music_id = Some(test_music_id("music-a"));
        state.cover_hash = Some("cover-a".to_string());
        state.artwork_generation = Some(1);

        let update = state.apply_music_metadata_update(
            &[build_meta("music-a", "New", "Artist", "Album", "cover-a")],
            &publish_token(),
        );

        let request = update.artwork_request.expect("artwork request");
        assert_eq!(request.music_id, test_music_id("music-a"));
        assert_eq!(request.cover_hash, "cover-a");
        assert_eq!(request.generation, 2);

        let snapshot = update.snapshot.expect("snapshot");
        assert_eq!(snapshot.dirty & DIRTY_ARTWORK, 0);
    }

    #[test]
    fn android_notification_snapshot_remote_cover_download_updates_cover_for_current_hash_only() {
        let mut state = NotificationState::default();
        state.music_id = Some(test_music_id("music-a"));
        state.cover_hash = Some("cover-a".to_string());

        let update = state.apply_remote_cover_downloaded(
            &RemoteCoversDownloadedMsg {
                cover_hashes: vec!["cover-a".to_string()],
                ..Default::default()
            },
            &publish_token(),
        );

        assert!(update.artwork_request.is_some());
    }

    #[test]
    fn android_notification_snapshot_player_state_patch_keeps_existing_metadata_until_reset() {
        let mut state = NotificationState::default();
        state.music_id = Some(test_music_id("music-a"));
        state.title = Some("Song A".to_string());
        state.artist = Some("Artist A".to_string());

        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_playback_state(PlaybackState::Playing),
            &publish_token(),
        );

        let snapshot = update.snapshot.expect("snapshot");
        assert_eq!(state.title.as_deref(), Some("Song A"));
        assert_eq!(snapshot.dirty & DIRTY_PLAYBACK, DIRTY_PLAYBACK);
    }

    #[test]
    fn android_notification_snapshot_prefers_artwork_bytes_over_cover_path_contract() {
        let mut state = NotificationState::default();
        state.music_id = Some(test_music_id("music-a"));
        state.cover_hash = Some("cover-a".to_string());
        state.artwork_generation = Some(1);

        let snapshot = state
            .apply_artwork_result(ArtworkResult {
                music_id: test_music_id("music-a"),
                cover_hash: "cover-a".to_string(),
                generation: 1,
                publish_token: publish_token(),
                artwork_bytes: vec![1, 2, 3],
            })
            .expect("snapshot");

        assert_eq!(snapshot.dirty, DIRTY_ARTWORK);
        assert_eq!(snapshot.artwork_bytes.as_deref(), Some(&[1, 2, 3][..]));
    }

    #[test]
    fn android_notification_snapshot_duration_only_update_does_not_mark_playing_without_cached_playback_state() {
        let mut state = NotificationState::default();
        state.music_id = Some(test_music_id("music-a"));
        state.cover_hash = Some("cover-a".to_string());
        state.title = Some("Song A".to_string());
        state.artist = Some("Artist A".to_string());
        state.album = Some("Album A".to_string());
        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_playback_position(lianyin_share::structs::player_state::PlaybackPosition {
                    current_ms: 12,
                    total_ms: 34,
                    buffer_fill: 0.0,
                }),
            &publish_token(),
        );

        let snapshot = update.snapshot.expect("snapshot");
        assert_eq!(snapshot.is_playing, Some(false));
    }

    #[test]
    fn android_notification_snapshot_buffering_reports_not_playing_and_position() {
        let mut state = NotificationState::default();

        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_music_id(test_music_id("music-a"))
                .with_playback_state(PlaybackState::Buffering)
                .with_playback_position(PlaybackPosition {
                    current_ms: 42_000,
                    total_ms: 180_000,
                    buffer_fill: 0.3,
                }),
            &publish_token(),
        );

        let snapshot = update.snapshot.expect("snapshot");
        assert_eq!(snapshot.dirty & DIRTY_PLAYBACK, DIRTY_PLAYBACK);
        assert_eq!(snapshot.is_playing, Some(false));
        assert_eq!(snapshot.position_ms, Some(42_000));
        assert_eq!(snapshot.duration_ms, Some(180_000));
        assert!(snapshot.waiting_for_playback);

        let paused = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_playback_state(PlaybackState::Paused),
            &publish_token(),
        );
        let snapshot = paused.snapshot.expect("pause clears pending playback intent");
        assert!(!snapshot.waiting_for_playback);
        assert_eq!(snapshot.is_playing, Some(false));
    }

    #[test]
    fn system_media_keeps_track_details_until_the_preparing_selection_is_known() {
        use lianyin_share::structs::player_state::{
            PlaybackBackgroundIdentity, PlaybackSelectionPhase, PlaybackSelectionProjection, PlaybackSourceProjection,
        };

        let mut state = NotificationState::default();
        let token = publish_token();
        let mut player = PlayerState {
            zone_id: "zone-a".into(),
            music_id: Some(test_music_id("a")),
            title: Some("Song A".into()),
            playback_source: Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Queue,
                can_seek: true,
                live_program: None,
            }),
            playback_state: Some(PlaybackState::Playing),
            playback_position: Some(PlaybackPosition {
                current_ms: 42_000,
                total_ms: 180_000,
                ..Default::default()
            }),
            ..Default::default()
        };
        state.apply_player_state(&player, &token);
        let first = state.full_snapshot().unwrap();

        player.selection = Some(PlaybackSelectionProjection {
            request_id: 1,
            phase: PlaybackSelectionPhase::Preparing,
            can_navigate: false,
        });
        player.playback_state = Some(PlaybackState::Buffering);
        player.playback_position = Some(PlaybackPosition::default());
        player.playback_source = Some(PlaybackSourceProjection {
            background: PlaybackBackgroundIdentity::Idle,
            can_seek: false,
            live_program: None,
        });
        player.music_id = None;
        player.title = Some(String::new());
        let waiting = state.apply_player_state(&player, &token).snapshot.unwrap();
        assert!(waiting.waiting_for_playback);
        assert_eq!(waiting.is_playing, Some(false));
        assert!(!waiting.can_seek);
        assert_eq!(waiting.position_ms, first.position_ms);
        assert_eq!(waiting.media_identity_version, first.media_identity_version);
        assert_eq!(state.full_snapshot().unwrap().title, first.title);

        player.title = Some("Song B preview".into());
        state.apply_player_state(&player, &token);
        assert_eq!(state.full_snapshot().unwrap().title, first.title);

        player.music_id = Some(test_music_id("b"));
        player.title = Some("Song B".into());
        player.playback_source.as_mut().unwrap().background = PlaybackBackgroundIdentity::Queue;
        player.playback_state = Some(PlaybackState::Paused);
        state.apply_player_state(&player, &token);
        let selected = state.full_snapshot().unwrap();
        assert_eq!(selected.title.as_deref(), Some("Song B"));
        assert_eq!(selected.position_ms, Some(0));
        assert!(!selected.waiting_for_playback);
    }

    #[test]
    fn notification_precise_hold_transition_publishes_without_position_or_intent_change() {
        use lianyin_share::structs::player_state::PrecisePlaybackProgress;

        let mut state = NotificationState::default();
        let mut player = PlayerState::new()
            .with_zone_id("zone-a".into())
            .with_music_id(test_music_id("music-a"))
            .with_playback_state(PlaybackState::Playing)
            .with_playback_position(PlaybackPosition {
                current_ms: 42_000,
                total_ms: 180_000,
                ..Default::default()
            });
        player.precise_progress = Some(PrecisePlaybackProgress {
            execution_id: uuid::Uuid::from_u128(1),
            advancing: false,
        });
        let held = state.apply_player_state(&player, &publish_token()).snapshot.unwrap();
        assert_eq!(held.is_playing, Some(false));
        assert!(held.waiting_for_playback);
        assert_eq!(held.position_ms, Some(42_000));
        let refreshed = state.playback_refresh_snapshot(None, &publish_token()).unwrap();
        assert_eq!(refreshed.is_playing, Some(false));
        assert!(refreshed.waiting_for_playback);

        player.precise_progress.as_mut().unwrap().advancing = true;
        player.music_id = None;
        player.playback_state = None;
        let advancing = state.apply_player_state(&player, &publish_token()).snapshot.unwrap();
        assert_eq!(advancing.dirty, DIRTY_PLAYBACK);
        assert_eq!(advancing.position_ms, held.position_ms);
        assert_eq!(advancing.is_playing, Some(true));
        assert!(!advancing.waiting_for_playback);

        player.precise_progress.as_mut().unwrap().advancing = false;
        state.apply_player_state(&player, &publish_token());
        player.precise_progress = None;
        player.playback_state = Some(PlaybackState::Paused);
        let paused = state.apply_player_state(&player, &publish_token()).snapshot.unwrap();
        assert_eq!(paused.is_playing, Some(false));
        assert!(!paused.waiting_for_playback);
    }

    #[test]
    fn android_notification_snapshot_same_state_position_calibration_marks_playback_dirty() {
        let mut state = NotificationState::default();

        let initial = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_music_id(test_music_id("music-a"))
                .with_playback_state(PlaybackState::Playing)
                .with_playback_position(PlaybackPosition {
                    current_ms: 10_000,
                    total_ms: 180_000,
                    buffer_fill: 0.0,
                }),
            &publish_token(),
        );
        assert!(initial.snapshot.is_some());

        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_playback_state(PlaybackState::Playing)
                .with_playback_position(PlaybackPosition {
                    current_ms: 12_000,
                    total_ms: 180_000,
                    buffer_fill: 0.0,
                }),
            &publish_token(),
        );

        let snapshot = update.snapshot.expect("position calibration snapshot");
        assert_eq!(snapshot.dirty, DIRTY_PLAYBACK);
        assert_eq!(snapshot.is_playing, Some(true));
        assert_eq!(snapshot.position_ms, Some(12_000));
        assert_eq!(snapshot.duration_ms, Some(180_000));
    }

    #[test]
    fn android_notification_snapshot_playback_refresh_uses_cached_position_when_patch_has_no_position() {
        let mut state = NotificationState {
            playback_state: Some(PlaybackState::Buffering),
            last_position_ms: Some(42_000),
            last_duration_ms: 180_000,
            ..Default::default()
        };

        let snapshot = state
            .playback_refresh_snapshot(None, &publish_token())
            .expect("refresh snapshot");

        assert_eq!(snapshot.dirty, DIRTY_PLAYBACK | DIRTY_CAPABILITIES);
        assert_eq!(snapshot.is_playing, Some(false));
        assert_eq!(snapshot.position_ms, Some(42_000));
        assert_eq!(snapshot.duration_ms, Some(180_000));
    }

    #[test]
    fn android_notification_snapshot_stale_artwork_result_is_dropped_when_generation_changed() {
        let mut state = NotificationState::default();
        state.music_id = Some(test_music_id("music-a"));
        state.cover_hash = Some("cover-a".to_string());
        state.version = 9;
        state.artwork_generation = Some(2);

        let snapshot = state.apply_artwork_result(ArtworkResult {
            music_id: test_music_id("music-a"),
            cover_hash: "cover-a".to_string(),
            generation: 1,
            publish_token: publish_token(),
            artwork_bytes: vec![9],
        });

        assert!(snapshot.is_none());
    }

    #[test]
    fn android_notification_snapshot_track_identity_change_rotates_media_item_uid() {
        let mut state = NotificationState::default();
        state.music_id = Some(test_music_id("music-a"));

        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_music_id(test_music_id("music-b"))
                .with_playback_state(PlaybackState::Playing),
            &publish_token(),
        );

        let snapshot = update.snapshot.expect("snapshot");
        assert_eq!(snapshot.dirty & DIRTY_MEDIA_IDENTITY, DIRTY_MEDIA_IDENTITY);
        assert_eq!(snapshot.media_identity_version, 1);
        assert_eq!(snapshot.publish_authority_revision, 0);
        assert_eq!(snapshot.publish_generation, 0);
    }

    #[test]
    fn android_notification_snapshot_keeps_publish_generation_on_player_state_snapshot() {
        let publish_token = PublishToken::new(5, 8, Some("zone-a".to_string()));
        let mut state = NotificationState {
            publish_token: publish_token.clone(),
            ..Default::default()
        };

        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_music_id(test_music_id("music-a"))
                .with_title("Song A".to_string())
                .with_playback_state(PlaybackState::Playing),
            &publish_token,
        );

        let snapshot = update.snapshot.expect("snapshot");
        assert_eq!(snapshot.publish_authority_revision, 5);
        assert_eq!(snapshot.publish_generation, 8);
    }

    #[test]
    fn android_notification_snapshot_empty_authority_clear_still_syncs_new_publish_generation() {
        let mut state = NotificationState::default();

        let update = state.clear_for_authority_change(PublishToken::new(0, 1, Some("zone-a".to_string())));

        let snapshot = update.snapshot.expect("snapshot");
        assert_eq!(snapshot.dirty, DIRTY_CAPABILITIES);
        assert_eq!(snapshot.publish_authority_revision, 0);
        assert_eq!(snapshot.publish_generation, 1);
    }

    #[test]
    fn android_notification_snapshot_drops_old_publish_generation_results() {
        let mut state = NotificationState {
            publish_token: PublishToken::new(2, 2, Some("zone-b".to_string())),
            music_id: Some(test_music_id("music-a")),
            cover_hash: Some("cover-a".to_string()),
            artwork_generation: Some(1),
            ..Default::default()
        };

        let snapshot = state.apply_artwork_result(ArtworkResult {
            music_id: test_music_id("music-a"),
            cover_hash: "cover-a".to_string(),
            generation: 1,
            publish_token: PublishToken::new(1, 1, Some("zone-a".to_string())),
            artwork_bytes: vec![1, 2, 3],
        });

        assert!(snapshot.is_none());
    }

    #[test]
    fn android_notification_snapshot_same_target_hands_off_artwork_without_clearing_display() {
        use lianyin_share::structs::{
            invoke::PlaybackAuthorityGuard, player_state::AuthorityLifecyclePhase, zone_control::ZoneEntryIntent,
        };
        let mut token = PublishToken::new(7, 1, Some("zone-a".into()));
        let guard = PlaybackAuthorityGuard {
            target: token.target.clone().unwrap(),
            remote: None,
            control_authority_revision: 7,
            authority_phase: AuthorityLifecyclePhase::Active,
        };
        token.guard = Some(guard.clone());
        token.entry = Some(ZoneEntryIntent::Queue {
            queue_id: "queue".into(),
            cursor: lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                entry_id: uuid::Uuid::from_u128(3).into(),
            },
            input_id: 4,
        });
        let mut state = NotificationState {
            publish_token: token.clone(),
            music_id: Some(test_music_id("music-a")),
            cover_hash: Some("cover-a".into()),
            title: Some("Retained title".into()),
            artist: Some("Retained artist".into()),
            playback_state: Some(PlaybackState::Paused),
            last_position_ms: Some(4200),
            last_duration_ms: 9000,
            ..Default::default()
        };
        let original = state.issue_artwork_request().unwrap();
        token.publish_generation += 1;
        token.guard = None;
        let disconnected = state.adopt_publish_token(token.clone());
        let offline_request = disconnected.artwork_request.unwrap();
        let published = disconnected.snapshot.unwrap();
        assert_eq!(
            published.dirty,
            DIRTY_PLAYBACK | DIRTY_CAPABILITIES,
            "callback rotation must not publish empty metadata or artwork"
        );
        assert_eq!(published.position_ms, Some(4200));
        assert_eq!(state.title.as_deref(), Some("Retained title"));
        assert_eq!(state.cover_hash.as_deref(), Some("cover-a"));
        token.publish_generation += 1;
        token.guard = Some(guard);
        let reconnected = state.adopt_publish_token(token.clone());
        let reconnect_request = reconnected.artwork_request.unwrap();
        assert_eq!(state.artist.as_deref(), Some("Retained artist"));
        token.publish_generation += 1;
        let Some(ZoneEntryIntent::Queue { input_id, .. }) = token.entry.as_mut() else {
            panic!("expected queue entry")
        };
        *input_id = 5;
        let new_input = state.adopt_publish_token(token.clone());
        let current = new_input.artwork_request.unwrap();
        for stale in [original, offline_request, reconnect_request] {
            assert!(
                state
                    .apply_artwork_result(ArtworkResult {
                        music_id: stale.music_id,
                        cover_hash: stale.cover_hash,
                        generation: stale.generation,
                        publish_token: stale.publish_token,
                        artwork_bytes: vec![1]
                    })
                    .is_none()
            );
        }
        assert!(
            state
                .apply_artwork_result(ArtworkResult {
                    music_id: current.music_id,
                    cover_hash: current.cover_hash,
                    generation: current.generation,
                    publish_token: current.publish_token,
                    artwork_bytes: vec![2, 3]
                })
                .is_some()
        );
        token.publish_generation += 1;
        token.guard = None;
        let loaded = state.adopt_publish_token(token);
        assert!(
            loaded.artwork_request.is_none(),
            "completed artwork remains valid for unchanged content"
        );
        assert_eq!(state.artwork_bytes, Some(vec![2, 3]));
        assert_eq!(state.title.as_deref(), Some("Retained title"));
    }

    #[test]
    fn android_notification_snapshot_partial_player_state_cannot_seed_empty_generation() {
        let mut state = NotificationState {
            publish_token: PublishToken::new(2, 2, Some("zone-a".to_string())),
            ..Default::default()
        };

        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_playback_state(PlaybackState::Playing),
            &PublishToken::new(2, 2, Some("zone-a".to_string())),
        );

        assert!(update.snapshot.is_none());
    }

    #[test]
    fn android_notification_snapshot_sparse_metadata_can_seed_empty_generation() {
        let mut state = NotificationState {
            publish_token: PublishToken::new(2, 2, Some("zone-a".to_string())),
            ..Default::default()
        };

        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_playback_state(PlaybackState::Playing)
                .with_music_id(test_music_id("music-a"))
                .with_title("Song A".to_string()),
            &PublishToken::new(2, 2, Some("zone-a".to_string())),
        );

        let snapshot = update.snapshot.expect("snapshot");
        assert_eq!(snapshot.is_playing, Some(true));
        assert_eq!(snapshot.title.as_deref(), Some("Song A"));
    }

    /// 非回归 gate：android_notification_snapshot 始终以 publish_token 为真源，
    /// 不依赖旧 current-zone truth。current-zone 删除不应影响 notification 发布。
    #[test]
    fn android_notification_snapshot_stays_publish_token_first_as_non_regression_gate() {
        let publish_token = PublishToken::new(5, 8, Some("zone-a".to_string()));
        let mut state = NotificationState {
            publish_token: publish_token.clone(),
            ..Default::default()
        };

        // notification snapshot 不访问任何 current-zone API
        let update = state.apply_player_state(
            &PlayerState::new()
                .with_zone_id("zone-b".to_string())
                .with_music_id(test_music_id("music-b"))
                .with_title("Song B".to_string())
                .with_playback_state(PlaybackState::Playing),
            &publish_token,
        );

        let snapshot = update.snapshot.expect("snapshot");
        // publish_token 中的 authority_revision 和 publish_generation 保持不变
        assert_eq!(snapshot.publish_authority_revision, 5);
        assert_eq!(snapshot.publish_generation, 8);
    }
}
