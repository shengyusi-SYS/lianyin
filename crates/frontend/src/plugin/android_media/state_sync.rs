use lianyin_share::{
    load_cover_from_disk,
    structs::{
        emit::{ControlAuthorityChangedMsg, ControlAuthorityPublicationDisposition, RemoteCoversDownloadedMsg},
        music::MusicMeta,
        player_state::{PlaybackState, PlayerState},
    },
};

use crate::plugin::system_media::projection::{
    ArtworkResult, NotificationSnapshot, NotificationState, NotificationUpdate,
};
use crate::plugin::system_media::publish_token::player_state_should_enter_publish_ingress;

use super::cache::{
    TOKIO_RT, active_invoke_sender, active_publish_token, publish_cache_update, sync_active_zone_authority, with_cache,
};

fn dispatch_update(update: impl FnOnce(&mut NotificationState) -> NotificationUpdate) {
    if let Some(request) = publish_cache_update(update) {
        spawn_artwork_load(request);
    }
}

fn publish_snapshot(update: impl FnOnce(&mut NotificationState) -> Option<NotificationSnapshot>) {
    dispatch_update(|cache| NotificationUpdate {
        snapshot: update(cache),
        artwork_request: None,
    });
}

fn spawn_artwork_load(request: crate::plugin::system_media::projection::ArtworkRequest) {
    let Some(rt) = TOKIO_RT.get() else {
        tracing::warn!(music_id = %request.music_id, cover_hash = %request.cover_hash, "android_media: TOKIO_RT not set, drop artwork load");
        return;
    };

    rt.spawn(async move {
        let cover_hash = request.cover_hash.clone();
        let artwork_bytes = match tokio::task::spawn_blocking(move || load_cover_from_disk(&cover_hash)).await {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::warn!(
                    music_id = %request.music_id,
                    cover_hash = %request.cover_hash,
                    generation = request.generation,
                    error = %error,
                    "android_media: artwork load task failed"
                );
                return;
            }
        };
        let Some(artwork_bytes) = artwork_bytes else {
            tracing::debug!(
                music_id = %request.music_id,
                cover_hash = %request.cover_hash,
                generation = request.generation,
                "android_media: artwork bytes not found on disk"
            );

            let Some(invoke_sender) = active_invoke_sender() else {
                tracing::debug!(
                    music_id = %request.music_id,
                    cover_hash = %request.cover_hash,
                    generation = request.generation,
                    "android_media: no active frontend for artwork miss"
                );
                return;
            };

            tracing::debug!(
                music_id = %request.music_id,
                cover_hash = %request.cover_hash,
                generation = request.generation,
                "android_media: request ensure_covers after artwork miss"
            );

            let source = request.input.clone().unwrap_or_else(|| {
                crate::playback_media::PlaybackMediaSource::from_guard(
                    request.publish_token.guard.as_ref(),
                    request.publish_token.entry.as_ref(),
                )
            });
            if let Err(error) = source
                .ensure_cover(
                    &invoke_sender,
                    request.cover_hash.clone(),
                    Some(request.music_id.clone()),
                )
                .await
            {
                tracing::warn!(
                    music_id = %request.music_id,
                    cover_hash = %request.cover_hash,
                    generation = request.generation,
                    error = %error,
                    "android_media: ensure_covers failed after artwork miss"
                );
            }

            return;
        };

        publish_snapshot(|cache| {
            cache.apply_artwork_result(ArtworkResult {
                music_id: request.music_id.clone(),
                cover_hash: request.cover_hash.clone(),
                generation: request.generation,
                publish_token: request.publish_token.clone(),
                artwork_bytes,
            })
        });
    });
}

pub fn sync_music_metadata_background(musics: &[MusicMeta]) {
    let Some(accepted) = super::cache::sync_local_metadata(musics) else {
        return;
    };
    let publish_token = accepted.publish_token;
    dispatch_update(|cache| cache.apply_music_metadata_update(musics, &publish_token));
}

pub fn sync_remote_covers_downloaded_background(downloaded: &RemoteCoversDownloadedMsg) {
    let publish_token = active_publish_token();
    dispatch_update(|cache| cache.apply_remote_cover_downloaded(downloaded, &publish_token));
}

pub fn sync_control_authority_background(publication: &ControlAuthorityChangedMsg) {
    let outcome = sync_active_zone_authority(publication);
    if outcome.disposition != ControlAuthorityPublicationDisposition::Apply {
        return;
    }

    if outcome.previous.active_zone_id != outcome.current.active_zone_id
        || outcome.previous.publish_token != outcome.current.publish_token
    {
        dispatch_update(|cache| cache.adopt_publish_token(outcome.current.publish_token.clone()));
    }
    publish_snapshot(|cache| cache.apply_capabilities(outcome.current.capabilities, &outcome.current.publish_token));
}

pub fn sync_player_state_background(player_state: &PlayerState) {
    let Some(accepted) = super::cache::sync_local_player(player_state) else {
        return;
    };
    let publish_token = accepted.publish_token;
    if accepted
        .publication
        .as_ref()
        .is_some_and(|publication| publication.snapshot.local_zone_id().is_none())
    {
        return;
    }
    if !player_state_should_enter_publish_ingress(accepted.active_zone_id.as_deref(), &publish_token, player_state) {
        tracing::debug!(
            zone_id = %player_state.zone_id,
            player_state_revision = ?player_state.control_authority_revision,
            active_revision = publish_token.authority_revision,
            "android_media: drop stale player state for non-current authority generation"
        );
        return;
    }

    dispatch_update(|cache| cache.adopt_publish_token(publish_token.clone()));
    publish_snapshot(|cache| cache.apply_capabilities(accepted.capabilities, &publish_token));
    let effective_state = with_cache(|cache| cache.playback_state.or(player_state.playback_state));
    let is_playing = effective_state == Some(PlaybackState::Playing);
    let needs_calibration =
        with_cache(|cache| is_playing && cache.playback_state.is_some() && player_state.playback_state.is_none());

    dispatch_update(|cache| cache.apply_player_state(player_state, &publish_token));

    if needs_calibration {
        publish_snapshot(|cache| {
            cache.playback_refresh_snapshot(player_state.playback_position.as_ref(), &publish_token)
        });
    }
}

pub fn sync_zone_sync_background(snapshot: &lianyin_share::structs::player_state::ZoneSyncSnapshot) {
    let Some(accepted) = super::cache::sync_local_sync(snapshot) else {
        return;
    };
    dispatch_update(|cache| cache.adopt_publish_token(accepted.publish_token.clone()));
    publish_snapshot(|cache| cache.apply_capabilities(accepted.capabilities, &accepted.publish_token));
}

pub fn sync_shared_observation_background(observation: &lianyin_share::structs::emit::ZoneSharedObservationMsg) {
    let Some((accepted, player)) = super::cache::sync_shared_observation(observation) else {
        return;
    };
    dispatch_update(|cache| {
        if player.is_some() {
            cache.adopt_publish_token(accepted.publish_token.clone())
        } else {
            cache.clear_for_authority_change(accepted.publish_token.clone())
        }
    });
    publish_snapshot(|cache| cache.apply_capabilities(accepted.capabilities, &accepted.publish_token));
    if let Some(mut player) = player {
        player.title = Some(player.title.unwrap_or_default());
        player.artist = Some(player.artist.unwrap_or_default());
        player.album = Some(player.album.unwrap_or_default());
        player.cover_hash = Some(player.cover_hash.unwrap_or_default());
        dispatch_update(|cache| cache.apply_player_state(&player, &accepted.publish_token));
    }
}
