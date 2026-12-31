//! Search feedback belongs to the mounted result list, never to a recycled slot.
use super::*;
use lianyin_share::structs::music::{CatalogTrackRef, MusicMeta, TrackSelection};

#[derive(Component, Default)]
pub(crate) struct SearchMusicList(Option<(CatalogTrackRef, String)>);

impl SearchMusicList {
    pub(crate) fn clear_feedback(world: &mut World, list: Entity) {
        if world.get::<Self>(list).is_some_and(|owner| owner.0.is_some()) {
            world
                .entity_mut(list)
                .insert((Self::default(), ui_widget::PooledListInvalidated));
        }
    }

    pub(crate) fn message(&self, music: &MusicMeta) -> Option<&str> {
        let (track, message) = self.0.as_ref()?;
        (track.music_id == music.id && track.member_id == music.selection.as_ref().map(|s| s.member_id))
            .then_some(message)
    }
}

#[derive(Clone)]
pub(crate) struct SearchRow {
    list: Entity,
    track: CatalogTrackRef,
}

impl SearchRow {
    pub(super) fn new(list: Entity, music: &MusicMeta) -> Self {
        Self {
            list,
            track: music.into(),
        }
    }

    pub(crate) fn report(self, world: &mut World, message: String) {
        let Some(mut list) = world.get_mut::<SearchMusicList>(self.list) else {
            return;
        };
        list.0 = Some((self.track, message));
        world.entity_mut(self.list).insert(ui_widget::PooledListInvalidated);
    }
}

#[derive(Component, Clone)]
pub(super) struct SearchLike {
    row: SearchRow,
    selection: Option<TrackSelection>,
    musiclist_id: String,
    desired: bool,
}

pub(super) fn load_like(commands: &mut Commands, popup: Entity, row: SearchRow, selection: Option<TrackSelection>) {
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        let Ok(GetMusicLikeStateReturn::Available(state)) = ivk
            .get_music_like_state(GetMusicLikeStateInvoke {
                selection,
                music_id: row.track.music_id.clone(),
            })
            .await
        else {
            return Ok(cq);
        };
        if state.requested_music_id != row.track.music_id {
            return Ok(cq);
        }
        cq.push(move |world: &mut World| {
            if world.get::<MusicItemMenuPopup>(popup).is_none() || world.get::<MusicItemMenuClosing>(popup).is_some() {
                return;
            }
            let label =
                world
                    .resource::<crate::i18n::I18n>()
                    .t(if state.is_liked { "player-unlike" } else { "player-like" });
            let action = world
                .spawn((
                    ds::labelled_menu_item(label, false),
                    SearchLike {
                        row,
                        selection: state.selection,
                        musiclist_id: state.musiclist_id,
                        desired: !state.is_liked,
                    },
                ))
                .id();
            let index = world
                .get::<Children>(popup)
                .map_or(0, |children| children.len().saturating_sub(1));
            world.entity_mut(popup).insert_children(index, &[action]);
        });
        Ok(cq)
    }));
}

pub(super) fn submit_like(commands: &mut Commands, action: SearchLike) {
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_music_liked(SetMusicLikedInvoke {
                selection: action.selection,
                music_id: action.row.track.music_id.clone(),
                is_liked: action.desired,
            })
            .await;
        let key = match result {
            Ok(SetMusicLikedReturn::Applied { state, .. })
                if state.requested_music_id == action.row.track.music_id
                    && state.musiclist_id == action.musiclist_id
                    && state.is_liked == action.desired =>
            {
                if state.is_liked {
                    "search-track-liked"
                } else {
                    "search-track-unliked"
                }
            }
            _ => "player-like-failed",
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let message = world.resource::<crate::i18n::I18n>().t(key);
            action.row.report(world, message);
        });
        Ok(cq)
    }));
}
