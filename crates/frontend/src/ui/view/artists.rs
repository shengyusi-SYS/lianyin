use super::card_directory::DirectorySort;
use crate::router_setup::PageArgs;
use crate::ui::widget::pooled_card_grid::ArtistCardItem;
use bevy::prelude::*;
use lianyin_share::structs::{music_list::SortOrder, query::ArtistSortField};

pub fn build(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    super::card_directory::mount(
        world,
        parent,
        crate::ui::catalog_source::MusicView::read(params),
        DirectorySort::Artist(ArtistSortField::Name, SortOrder::Asc),
    )
}

pub(super) fn artist_card_item_from_info(
    info: lianyin_share::structs::query::ArtistInfo,
    unknown_artist: &str,
) -> ArtistCardItem {
    let artist_name = info.artist;
    ArtistCardItem {
        catalog: Some(lianyin_share::structs::query::CatalogObjectRef {
            object_id: info.object_id,
            scope: info.scope,
        }),
        name: if artist_name.is_empty() {
            unknown_artist.to_string()
        } else {
            artist_name.clone()
        },
        artist_name,
        song_count: info.track_count as usize,
        preview_album: info.preview_album,
        avatar_cover_hash: info.avatar_cover_hash,
    }
}

#[cfg(test)]
mod tests {
    use super::artist_card_item_from_info;
    use lianyin_share::structs::query::ArtistInfo;

    #[test]
    fn artist_card_item_preserves_avatar_cover_hash() {
        let item = artist_card_item_from_info(
            ArtistInfo {
                object_id: Default::default(),
                scope: Default::default(),
                artist: "artist".into(),
                artist_letter: "A".into(),
                avatar_cover_hash: "avatar-hash".into(),
                preview_album: Some("First release".into()),
                album_count: 2,
                track_count: 8,
                total_duration_ms: 0,
            },
            "unknown",
        );

        assert_eq!(item.name, "artist");
        assert_eq!(item.artist_name, "artist");
        assert_eq!(item.avatar_cover_hash, "avatar-hash");
        assert_eq!(item.preview_album.as_deref(), Some("First release"));
    }

    #[test]
    fn artist_route_identity_artists_mapping_preserves_raw_empty_artist() {
        let item = artist_card_item_from_info(
            ArtistInfo {
                object_id: Default::default(),
                scope: Default::default(),
                artist: String::new(),
                artist_letter: String::new(),
                avatar_cover_hash: String::new(),
                preview_album: None,
                album_count: 0,
                track_count: 1,
                total_duration_ms: 0,
            },
            "unknown",
        );

        assert_eq!(item.name, "unknown");
        assert!(item.artist_name.is_empty());
    }
}
