//! 歌单数据异步加载任务

use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{
    invoke::{FavoritedMusiclistInfo, InvokeSenderTrait, SyncFavoritedMusiclistInvoke},
    musiclist_display::MusicListDisplayMeta,
};
use ui_widget::controls::toast::ShowToast;

use crate::plugin::{AsyncTask, svg_icon::ResSvgIcons};

use super::{
    FavoriteMusiclistManualSyncUiState, MusiclistImportState, MusiclistTabContent,
    card::{MusiclistCardDisplayData, musiclist_card_display_data, musiclist_card_display_data_with_remote_context},
};
use crate::ui::widget::pooled_card_grid::RemoteCoverContext;

pub(super) fn favorited_musiclist_card_display_data(
    favorite: &FavoritedMusiclistInfo,
    i18n: &crate::i18n::I18n,
) -> MusiclistCardDisplayData {
    musiclist_card_display_data_with_remote_context(
        &favorite.meta,
        Some(RemoteCoverContext {
            endpoint_id: favorite.source.origin_endpoint_id.clone(),
            remote_library_id: favorite.source.origin_id.clone(),
        }),
        i18n,
    )
}

pub(super) fn sync_favorited_musiclist_card_task(musiclist_id: String, i18n: crate::i18n::I18n) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .sync_favorited_musiclist(SyncFavoritedMusiclistInvoke {
                musiclist_id: musiclist_id.clone(),
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Some(mut state) = world.get_resource_mut::<FavoriteMusiclistManualSyncUiState>() {
                state.in_flight.remove(&musiclist_id);
            }

            super::retained_cards::settle_sync(world, &musiclist_id);
            match result {
                Ok(result) => {
                    world.trigger(crate::ui::widget::catalog_update_dialog::PresentCatalogUpdate(result));
                }
                Err(error) => {
                    tracing::warn!(musiclist_id = %musiclist_id, error = %error, "Failed to sync favorited musiclist");
                    world
                        .commands()
                        .trigger(ShowToast::warning(i18n.t("musiclist-sync-failed")).duration_ms(5000));
                }
            }
        });
        Ok(cq)
    })
}

fn local_musiclists_load_target(world: &mut World, expected_generation: u64) -> Option<Entity> {
    let import_state = world.get_resource::<MusiclistImportState>()?;
    if import_state.active_tab != 0 || import_state.local_load_generation != expected_generation {
        return None;
    }

    let mut content_q = world.query_filtered::<Entity, With<MusiclistTabContent>>();
    content_q.iter(world).next()
}

fn favorited_musiclists_load_target(world: &mut World, expected_generation: u64) -> Option<Entity> {
    let import_state = world.get_resource::<MusiclistImportState>()?;
    if import_state.active_tab != 1 || import_state.favorited_load_generation != expected_generation {
        return None;
    }

    let mut content_q = world.query_filtered::<Entity, With<MusiclistTabContent>>();
    content_q.iter(world).next()
}

pub(super) fn load_local_musiclists_task(expected_generation: u64) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let local_lists: Vec<MusicListDisplayMeta> = ivk.get_musiclists_meta().await?;
        let identity = if local_lists
            .iter()
            .any(|meta| crate::ui::display_name::needs_local_name_identity(&meta.music_list))
        {
            ivk.get_local_identity().await.ok()
        } else {
            None
        };

        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(content_entity) = local_musiclists_load_target(world, expected_generation) else {
                return;
            };
            let icons = world.resource::<ResSvgIcons>().icons.clone();
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            let is_mobile =
                *world.resource::<crate::ui::viewport::ViewportSize>() < crate::ui::viewport::ViewportSize::Medium;

            let data = local_lists
                .iter()
                .map(|meta| {
                    musiclist_card_display_data(
                        meta,
                        &i18n,
                        identity
                            .as_ref()
                            .map(|identity| (identity.public_key.as_str(), meta.music_list.id.as_str())),
                    )
                })
                .collect();
            let (section, _) = crate::ui::widget::section_tabs::show_retained_section(
                world,
                content_entity,
                super::MusiclistSection::Local,
                content_entity,
            );
            super::retained_cards::update_local_cards(world, section, data, icons, is_mobile);
            world
                .entity_mut(section)
                .insert(super::LoadedMusiclistSection(expected_generation));
            world.flush();
        });
        Ok(cq)
    })
}

/// 构建加载收藏歌单的 AsyncTask
pub(super) fn load_favorited_musiclists_task(expected_generation: u64) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let favorites = ivk.get_favorited_musiclists().await?;

        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(content_entity) = favorited_musiclists_load_target(world, expected_generation) else {
                return;
            };
            let icons = world.resource::<ResSvgIcons>().icons.clone();
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            let is_mobile =
                *world.resource::<crate::ui::viewport::ViewportSize>() < crate::ui::viewport::ViewportSize::Medium;
            if let Some(mut state) = world.get_resource_mut::<FavoriteMusiclistManualSyncUiState>() {
                state.reconcile_favorites(favorites.iter().map(|favorite| favorite.meta.music_list.id.as_str()));
            }
            let (section, _) = crate::ui::widget::section_tabs::show_retained_section(
                world,
                content_entity,
                super::MusiclistSection::Favorites,
                content_entity,
            );
            super::retained_cards::update_favorited_cards(world, section, &favorites, icons, is_mobile, &i18n);
            world
                .entity_mut(section)
                .insert(super::LoadedMusiclistSection(expected_generation));
            world.flush();
        });
        Ok(cq)
    })
}

#[cfg(test)]
mod tests {
    use bevy::prelude::*;

    use super::{favorited_musiclists_load_target, local_musiclists_load_target};
    use crate::ui::view::musiclists::{MusiclistImportState, MusiclistTabContent};

    fn stale_local_load_world(active_tab: usize) -> (World, Entity) {
        let mut world = World::default();
        world.insert_resource(MusiclistImportState {
            active_tab,
            local_load_generation: 2,
            ..Default::default()
        });
        let content = world.spawn(MusiclistTabContent).id();
        let sentinel = world.spawn((Name::new("sentinel"), ChildOf(content))).id();
        (world, sentinel)
    }

    #[test]
    fn local_musiclist_load_generation_ignores_stale_result_on_favorites_tab() {
        let (mut world, sentinel) = stale_local_load_world(1);

        assert_eq!(local_musiclists_load_target(&mut world, 1), None);

        assert!(world.get_entity(sentinel).is_ok());
    }

    #[test]
    fn local_musiclist_load_generation_ignores_stale_result_on_remote_tab() {
        let (mut world, sentinel) = stale_local_load_world(2);

        assert_eq!(local_musiclists_load_target(&mut world, 1), None);

        assert!(world.get_entity(sentinel).is_ok());
    }

    fn stale_favorited_load_world(active_tab: usize) -> (World, Entity) {
        let mut world = World::default();
        world.insert_resource(MusiclistImportState {
            active_tab,
            favorited_load_generation: 7,
            ..Default::default()
        });
        let content = world.spawn(MusiclistTabContent).id();
        let sentinel = world.spawn((Name::new("sentinel"), ChildOf(content))).id();
        (world, sentinel)
    }

    #[test]
    fn favorited_musiclist_load_generation_ignores_stale_result_on_local_tab() {
        let (mut world, sentinel) = stale_favorited_load_world(0);

        assert_eq!(favorited_musiclists_load_target(&mut world, 7), None);

        assert!(world.get_entity(sentinel).is_ok());
    }

    #[test]
    fn favorited_musiclist_load_generation_ignores_stale_result_on_remote_tab() {
        let (mut world, sentinel) = stale_favorited_load_world(2);

        assert_eq!(favorited_musiclists_load_target(&mut world, 7), None);

        assert!(world.get_entity(sentinel).is_ok());
    }
}
