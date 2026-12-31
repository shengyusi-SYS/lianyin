//! The control bar and the player can miss the same image. Share their retry
//! budget, but retain the exact source of a different Zone's expanded card.
use super::{PlaybackMediaSource, RemotePlaybackCover, UiControlBarCover};
use crate::{
    invoke_sender::InvokeSender,
    plugin::AsyncTask,
    ui::{
        playback_projection::current_zone::CurrentZonePlaybackProjection,
        player_state_cache::PlayerStateCache,
        view::player::PlayerPageCover,
        widget::missing_covers::{CoverRetry, CoverWindow},
    },
};
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{emit::CoverDemand, invoke::CoverTemporarilyUnavailable, music::MusicId};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Request {
    source: PlaybackMediaSource,
    hash: String,
    music_id: Option<MusicId>,
}

impl Request {
    pub(crate) fn new(source: PlaybackMediaSource, hash: String, music_id: Option<MusicId>) -> Self {
        Self { source, hash, music_id }
    }

    pub(crate) fn task(self) -> AsyncTask {
        AsyncTask::spawn(async move |sender| Ok(self.fetch(&sender).await))
    }

    pub(crate) async fn fetch(self, sender: &InvokeSender) -> CommandQueue {
        let mut queue = CommandQueue::default();
        let result = self
            .source
            .ensure_cover(sender, self.hash.clone(), self.music_id.clone())
            .await;
        if result.is_err_and(|error| error.is::<CoverTemporarilyUnavailable>()) {
            queue.push(move |world: &mut World| {
                if let Some(mut loads) = world.get_resource_mut::<super::PlaybackCoverLoads>() {
                    loads.retries.schedule(self);
                }
            });
        }
        queue
    }

    fn current(&self, projection: &CurrentZonePlaybackProjection) -> bool {
        if self.hash.is_empty() {
            projection.displayed_cover().is_none()
                && projection
                    .snapshot()
                    .is_some_and(|state| state.music_id == self.music_id)
        } else {
            projection.displayed_cover() == Some(self.hash.as_str())
        }
    }
}

#[derive(Default)]
pub(super) struct Retries(Vec<(Request, CoverRetry)>);

impl Retries {
    fn schedule(&mut self, request: Request) {
        if let Some((_, retry)) = self.0.iter_mut().find(|(existing, _)| existing == &request) {
            retry.schedule();
        } else {
            let mut retry = CoverRetry::default();
            retry.schedule();
            self.0.push((request, retry));
        }
    }

    // Local demand is batched. Individual temporary failures arrive in the same
    // notification as successful hashes, not as a failure of the whole batch.
    pub(super) fn published(
        &mut self,
        msg: &lianyin_share::structs::emit::RemoteCoversDownloadedMsg,
        current: Option<&CurrentZonePlaybackProjection>,
    ) {
        self.0.retain(|(request, _)| !msg.cover_hashes.contains(&request.hash));
        let Some(projection) = current else { return };
        for failed in &msg.retryable {
            let request = match failed {
                CoverDemand::Hash {
                    hash,
                    endpoint_id: None,
                } => Request::new(PlaybackMediaSource::Local, hash.clone(), None),
                CoverDemand::Track(id) => Request::new(PlaybackMediaSource::Local, String::new(), Some(id.clone())),
                _ => continue,
            };
            if request.current(projection) {
                self.schedule(request);
            }
        }
    }
}

pub(in crate::ui::widget) fn retry_visible(
    mut loads: ResMut<super::PlaybackCoverLoads>,
    mut window: CoverWindow,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    cache: Option<Res<PlayerStateCache>>,
    covers: Query<
        (Entity, &InheritedVisibility, Option<&RemotePlaybackCover>),
        Or<(
            With<UiControlBarCover>,
            With<PlayerPageCover>,
            With<RemotePlaybackCover>,
        )>,
    >,
    mut commands: Commands,
) {
    if !loads.retries.0.iter().any(|(_, retry)| retry.pending()) {
        return;
    }
    let current = PlaybackMediaSource::from_projection(cache.as_deref(), projection.as_deref());
    loads.retries.0.retain_mut(|(request, retry)| {
        let active = current == request.source && projection.as_deref().is_some_and(|p| request.current(p));
        let visible = covers.iter().find(|(entity, visibility, remote)| {
            let matches = match remote {
                Some(card) => {
                    card.active && card.available && card.source == request.source && card.hash == request.hash
                }
                None => active,
            };
            matches && window.visible(*entity, visibility)
        });
        let Some((entity, visibility, _)) = visible else {
            return false;
        };
        if window.due(retry, entity, visibility) {
            retry.resume();
            commands.trigger(request.clone().task());
        }
        true
    });
}
