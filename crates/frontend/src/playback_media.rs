//! Playback artwork and lyrics use the displayed entry's namespace. This is a
//! thin Invoke adapter; content caches and acquisition stay with their owners.
use crate::ui::{
    playback_projection::current_zone::CurrentZonePlaybackProjection, player_state_cache::PlayerStateCache,
};
use anyhow::{Result, ensure};
use lianyin_share::structs::{
    invoke::{
        EnsureCoversInvoke, EnsureZoneEntryCoverInvoke, GetMusicLyricsInvoke, GetZoneEntryLyricsInvoke,
        InvokeSenderTrait, PlaybackAuthorityGuard,
    },
    lyrics::MusicLyrics,
    music::MusicId,
    query::PlayCursor,
    zone_control::{ZoneAccessError, ZoneEntryIntent, ZoneEntryRef, ZoneTarget},
};
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum PlaybackMediaSource {
    #[default]
    Local,
    Shared {
        entry: ZoneEntryRef,
        host_runtime_epoch: Uuid,
    },
    Input {
        target: ZoneTarget,
        input_id: Uuid,
        track_id: Uuid,
    },
    Unavailable,
}

impl PlaybackMediaSource {
    pub(crate) fn from_shared_snapshot(snapshot: &lianyin_share::structs::zone_control::ZoneSharedSnapshot) -> Self {
        if let Some(input) = Self::input(&snapshot.target, snapshot.player.playback_source.as_ref()) {
            return input;
        }
        let (Some(queue), Some(cursor)) = (&snapshot.player.music_list_id, &snapshot.player.play_cursor) else {
            return Self::Unavailable;
        };
        Self::shared(&snapshot.target, snapshot.host_runtime_epoch, queue, cursor)
    }
    pub(crate) fn from_world(world: &bevy::prelude::World) -> Self {
        Self::from_projection(
            world.get_resource::<PlayerStateCache>(),
            world.get_resource::<CurrentZonePlaybackProjection>(),
        )
    }

    pub(crate) fn from_projection(
        cache: Option<&PlayerStateCache>,
        projection: Option<&CurrentZonePlaybackProjection>,
    ) -> Self {
        let Some(cache) = cache else {
            return Self::Local;
        };
        let Some(target) = cache.effective_current_target() else {
            return Self::Unavailable;
        };
        let local = cache
            .control_authority_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.local_endpoint_id);
        if local == Some(target.host_endpoint_id) {
            return Self::Local;
        }
        let Some(snapshot) = cache.shared_snapshot(target) else {
            return Self::Unavailable;
        };
        let Some(projection) = projection.filter(|projection| {
            projection.target() == Some(target) && projection.host_runtime_epoch() == Some(snapshot.host_runtime_epoch)
        }) else {
            return Self::Unavailable;
        };
        let Some(display) = projection.snapshot() else {
            return Self::Unavailable;
        };
        if let Some(input) = Self::input(target, display.playback_source.as_ref()) {
            return input;
        }
        let (Some(queue), Some(cursor)) = (&display.music_list_id, &display.play_cursor) else {
            // Pending selection has no committed entry yet. Do not fetch the
            // previous entry and relabel its lyrics with the pending title.
            return Self::Unavailable;
        };
        Self::shared(target, snapshot.host_runtime_epoch, queue, cursor)
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn from_guard(guard: Option<&PlaybackAuthorityGuard>, entry: Option<&ZoneEntryIntent>) -> Self {
        let Some(guard) = guard else {
            return Self::Unavailable;
        };
        let Some(remote) = guard.remote else {
            return Self::Local;
        };
        let Some(ZoneEntryIntent::Queue { queue_id, cursor, .. }) = entry else {
            return Self::Unavailable;
        };
        Self::shared(&guard.target, remote.host_runtime_epoch, queue_id, cursor)
    }

    pub(crate) fn input(
        target: &ZoneTarget,
        source: Option<&lianyin_share::structs::player_state::PlaybackSourceProjection>,
    ) -> Option<Self> {
        let (input_id, track_id) = source?.input_track()?;
        Some(Self::Input {
            target: target.clone(),
            input_id,
            track_id,
        })
    }

    fn shared(target: &ZoneTarget, host_runtime_epoch: Uuid, queue_id: &str, cursor: &PlayCursor) -> Self {
        let PlayCursor::ExplicitEntry { entry_id } = cursor else {
            return Self::Unavailable;
        };
        Self::Shared {
            entry: ZoneEntryRef {
                target: target.clone(),
                queue_id: queue_id.to_owned(),
                entry_id: entry_id.clone(),
            },
            host_runtime_epoch,
        }
    }

    pub(crate) async fn ensure_cover(
        &self,
        sender: &impl InvokeSenderTrait,
        cover_hash: String,
        music_id: Option<MusicId>,
    ) -> Result<()> {
        match self {
            Self::Local => {
                sender
                    .ensure_covers(EnsureCoversInvoke {
                        music_ids: music_id.filter(|_| cover_hash.is_empty()).into_iter().collect(),
                        cover_hashes: (!cover_hash.is_empty()).then_some(cover_hash).into_iter().collect(),
                        ..Default::default()
                    })
                    .await
            }
            Self::Input {
                target,
                input_id,
                track_id,
            } => {
                sender
                    .ensure_input_cover(lianyin_share::structs::invoke::EnsureInputCoverInvoke {
                        target: target.clone(),
                        input_id: *input_id,
                        track_id: *track_id,
                        cover_hash,
                    })
                    .await
            }
            Self::Shared { entry, .. } => {
                let result = sender
                    .ensure_zone_entry_cover(EnsureZoneEntryCoverInvoke {
                        entry: entry.clone(),
                        expected_cover_hash: cover_hash.clone(),
                    })
                    .await?;
                ensure!(
                    result.entry == *entry && result.cover_hash == cover_hash,
                    ZoneAccessError::StaleRevision
                );
                Ok(())
            }
            Self::Unavailable => Err(ZoneAccessError::HostUnavailable.into()),
        }
    }

    pub(crate) async fn lyrics(&self, sender: &impl InvokeSenderTrait, music_id: MusicId) -> Result<MusicLyrics> {
        match self {
            Self::Input { .. } => Err(ZoneAccessError::InvalidRequest.into()),
            Self::Local => sender.get_music_lyrics(GetMusicLyricsInvoke { music_id }).await,
            Self::Shared { entry, .. } => {
                let mut result = sender
                    .get_zone_entry_lyrics(GetZoneEntryLyricsInvoke { entry: entry.clone() })
                    .await?;
                ensure!(result.entry == *entry, ZoneAccessError::StaleRevision);
                // The original lyrics widget binds requested IDs to the displayed
                // track. A retained Queue ID may resolve to its adopted canonical
                // ID; the complete host entry remains the actual cache namespace.
                result.lyrics.requested_music_id = music_id;
                Ok(result.lyrics)
            }
            Self::Unavailable => Ok(MusicLyrics::unavailable(music_id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoke_sender::InvokeSender;
    use lianyin_share::structs::{
        invoke::{Ivk, RemoteZonePlaybackAuthority},
        player_state::AuthorityLifecyclePhase,
        zone_control::{ZoneEntryCover, ZoneEntryLyrics},
    };
    use std::time::Duration;
    use tokio::time::timeout;

    // T2: checks the actual generated Invoke boundary, without a backend or
    // filesystem. The response sender only substitutes the acquisition owner.
    #[tokio::test]
    async fn zone_shared_control_media_read_uses_entry_namespace() {
        let entry = ZoneEntryRef {
            target: crate::zone_test_support::target("room"),
            queue_id: "queue".into(),
            entry_id: Uuid::from_u128(7).into(),
        };
        let source = PlaybackMediaSource::from_guard(
            Some(&PlaybackAuthorityGuard {
                control_authority_revision: 3,
                target: entry.target.clone(),
                remote: Some(RemoteZonePlaybackAuthority {
                    host_runtime_epoch: Uuid::from_u128(1),
                    membership_id: Uuid::from_u128(2),
                }),
                authority_phase: AuthorityLifecyclePhase::Active,
            }),
            Some(&ZoneEntryIntent::Queue {
                queue_id: entry.queue_id.clone(),
                cursor: PlayCursor::ExplicitEntry {
                    entry_id: entry.entry_id.clone(),
                },
                input_id: 4,
            }),
        );
        let music_id: MusicId = Uuid::from_u128(42).into();
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let sender = InvokeSender { ivk_tx: tx };
        let request = source.lyrics(&sender, music_id.clone());
        let receive = async {
            let Ivk::GetZoneEntryLyrics(reply, params) = timeout(Duration::from_secs(1), rx.recv())
                .await
                .expect("adapter must dispatch")
                .expect("lyrics request")
            else {
                panic!("shared lyrics must read the host entry, never the local MusicId");
            };
            assert_eq!(params.entry, entry);
            reply
                .send(Ok(ZoneEntryLyrics {
                    entry: entry.clone(),
                    lyrics: MusicLyrics::empty(Uuid::from_u128(43).into(), music_id.clone()),
                }))
                .unwrap();
        };
        let (lyrics, ()) = tokio::join!(request, receive);
        assert_eq!(lyrics.unwrap().requested_music_id, music_id);

        let request = source.ensure_cover(&sender, "cover-v2".into(), Some(music_id));
        let receive = async {
            let Ivk::EnsureZoneEntryCover(reply, params) = timeout(Duration::from_secs(1), rx.recv())
                .await
                .expect("adapter must dispatch")
                .expect("cover request")
            else {
                panic!("shared cover must use the same host entry");
            };
            assert_eq!(params.entry, entry);
            assert_eq!(params.expected_cover_hash, "cover-v2");
            reply
                .send(Ok(ZoneEntryCover {
                    entry: entry.clone(),
                    cover_hash: "cover-v2".into(),
                }))
                .unwrap();
        };
        let (cover, ()) = tokio::join!(request, receive);
        cover.unwrap();
    }
}
