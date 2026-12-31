use super::card_directory::DirectorySort;
use crate::router_setup::PageArgs;
use crate::ui::widget::pooled_card_grid::AlbumCardItem;
use bevy::prelude::*;
use lianyin_share::structs::{
    music_list::SortOrder,
    query::{AlbumInfo, AlbumSortField, CatalogObjectRef},
};

pub fn build(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    super::card_directory::mount(
        world,
        parent,
        crate::ui::catalog_source::MusicView::read(params),
        DirectorySort::Album(AlbumSortField::Name, SortOrder::Asc),
    )
}

pub(super) fn album_card_item(info: AlbumInfo, unknown_album: &str, unknown_artist: &str) -> AlbumCardItem {
    let credit = if info.album_artist.is_empty() {
        unknown_artist
    } else {
        &info.album_artist
    };
    let name = if info.album.is_empty() {
        unknown_album.to_owned()
    } else {
        info.album.clone()
    };
    AlbumCardItem {
        catalog: Some(CatalogObjectRef {
            object_id: info.object_id,
            scope: info.scope,
        }),
        name,
        artist: super::music::release_subtitle(credit, &info.version),
        album_name: info.album,
        album_artist: info.album_artist,
        song_count: info.track_count as usize,
        cover_hash: if info.album_cover_hash.is_empty() {
            info.cover_hash
        } else {
            info.album_cover_hash
        },
    }
}
