use bevy::{asset::AssetPlugin, prelude::*};
use bevy_resvg::prelude::SvgPlugin;
use lianyin_share::structs::{
    emit::RemoteEndpointContent,
    invoke::FavoritedMusiclistInfo,
    music_list::MusicList,
    musiclist_display::MusicListDisplayMeta,
    sharing::{ContentSource, SharedContentMode},
};

use super::{
    card::{
        MusiclistCardDisplayData, musiclist_card_bundle, musiclist_card_cover_hash, musiclist_card_display_data,
        musiclist_card_display_data_with_remote_context,
    },
    loaders::favorited_musiclist_card_display_data,
    observers::remote_musiclist_tab_cache_entries,
};
use crate::ui::widget::pooled_card_grid::{PooledCardCover, RemoteCoverContext};

fn sample_meta() -> MusicListDisplayMeta {
    MusicListDisplayMeta {
        music_list: MusicList {
            id: "musiclist-1".to_string(),
            name: "Mix".to_string(),
            cover: "persisted-cover".to_string(),
            music_count: 3,
            ..MusicList::default()
        },
        resolved_cover_hash: "display-cover".to_string(),
    }
}

fn spawn_card(world: &mut World, data: &MusiclistCardDisplayData) -> Entity {
    let asset_server = world.resource::<AssetServer>().clone();
    let icons = crate::plugin::svg_icon::Icons::new(asset_server);
    world
        .spawn(musiclist_card_bundle(data.clone(), false, icons, None))
        .id()
}

fn collect_descendants(world: &World, entity: Entity, out: &mut Vec<Entity>) {
    let Some(children) = world.get::<Children>(entity) else {
        return;
    };
    for child in children.iter() {
        out.push(child);
        collect_descendants(world, child, out);
    }
}

#[test]
fn local_musiclist_cards_bind_resolved_cover_hash_instead_of_placeholder_grid() {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins)
        .add_plugins(AssetPlugin::default())
        .add_plugins(SvgPlugin);

    let meta = sample_meta();
    let data = musiclist_card_display_data(&meta, &crate::i18n::build_i18n("en"), None);
    let card = spawn_card(app.world_mut(), &data);

    let mut cover_hashes = Vec::new();
    let mut has_grid_placeholder = false;
    let mut descendants = Vec::new();
    collect_descendants(app.world(), card, &mut descendants);
    for descendant in descendants {
        if let Some(cover) = app.world().get::<PooledCardCover>(descendant) {
            cover_hashes.push(cover.cover_hash.clone());
        }
        if let Some(node) = app.world().get::<Node>(descendant) {
            if node.display == Display::Grid {
                has_grid_placeholder = true;
            }
        }
    }

    assert_eq!(musiclist_card_cover_hash(&meta), "display-cover");
    assert_eq!(cover_hashes, vec!["display-cover".to_string()]);
    assert!(!has_grid_placeholder);
}

#[test]
fn favorites_tab_uses_display_meta_cover_without_local_rederivation() {
    let favorite = FavoritedMusiclistInfo {
        meta: MusicListDisplayMeta {
            music_list: MusicList {
                cover: String::new(),
                ..sample_meta().music_list
            },
            resolved_cover_hash: "favorite-snapshot".to_string(),
        },
        source: ContentSource {
            auto_update: true,
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "remote-list".to_string(),
            origin_display_name: "Remote Host".to_string(),
            mode: SharedContentMode::Favorited,
            resolved_cover_hash_snapshot: Some("favorite-snapshot".to_string()),
            last_synced: None,
            updated_at: chrono::Utc::now(),
            subscription_state: Default::default(),
            content_sync_state: Default::default(),
            availability_state: Default::default(),
            source_state: Default::default(),
            access_state: Default::default(),
            last_seen_revision_id: None,
            last_sync_error: None,
            last_sync_attempt_at: None,
            last_successful_sync_at: None,
            next_auto_sync_after: None,
            last_track_resolution: None,
        },
        sync_meta: Default::default(),
    };

    let data = favorited_musiclist_card_display_data(&favorite, &crate::i18n::build_i18n("en"));
    assert_eq!(data.resolved_cover_hash, "favorite-snapshot");
    assert_eq!(data.count, favorite.meta.music_list.music_count as usize);
    assert_eq!(
        data.remote_context,
        Some(RemoteCoverContext {
            endpoint_id: "endpoint-a".to_string(),
            remote_library_id: "remote-list".to_string(),
        })
    );
}

#[test]
fn musiclist_favorites_tab_uses_display_meta_cover_without_local_rederivation() {
    favorites_tab_uses_display_meta_cover_without_local_rederivation();
}

#[test]
fn remote_musiclist_tab_keeps_resolved_cover_hash_through_cache_and_render() {
    let payload = vec![RemoteEndpointContent {
        endpoint_id: "endpoint-a".to_string(),
        display_name: "Endpoint A".to_string(),
        items: vec![sample_meta()],
    }];

    let cached = remote_musiclist_tab_cache_entries(&payload);
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].2[0].resolved_cover_hash, "display-cover");

    let data = musiclist_card_display_data_with_remote_context(
        &cached[0].2[0],
        Some(RemoteCoverContext {
            endpoint_id: "endpoint-a".to_string(),
            remote_library_id: "musiclist-1".to_string(),
        }),
        &crate::i18n::build_i18n("en"),
    );
    assert_eq!(data.resolved_cover_hash, "display-cover");
    assert_eq!(
        data.remote_context,
        Some(RemoteCoverContext {
            endpoint_id: "endpoint-a".to_string(),
            remote_library_id: "musiclist-1".to_string(),
        })
    );
}
