use crate::router_setup::{R_ALBUM_DETAIL, R_ARTIST_DETAIL};
use crate::ui::catalog_source::{DetailRouteTarget, detail_route};
use crate::ui::widget::pooled_card_grid::{AlbumCardItem, ArtistCardItem, CardItem, detail_route_for_card};

#[test]
fn detail_page_contract_related_cards_use_shared_detail_route_helper() {
    let reference = lianyin_share::structs::query::CatalogObjectRef {
        object_id: "album-object".into(),
        scope: lianyin_share::structs::query::CatalogViewScope {
            personal: false,
            endpoint_id: Some("peer".into()),
            library_id: "root".into(),
            has_file: false,
        },
    };
    let album_item = CardItem::Album(AlbumCardItem {
        catalog: Some(reference.clone()),
        name: "display-album".into(),
        artist: "display-artist".into(),
        album_name: "album-name".into(),
        album_artist: "artist-name".into(),
        song_count: 3,
        cover_hash: "cover".into(),
    });
    let artist_item = CardItem::Artist(ArtistCardItem {
        catalog: None,
        name: "artist-name".into(),
        artist_name: "artist-name".into(),
        song_count: 5,
        preview_album: None,
        avatar_cover_hash: "avatar".into(),
    });

    let (album_route, album_params) = detail_route(
        DetailRouteTarget::Album {
            album_name: "album-name",
            album_artist: "artist-name",
        },
        None,
        "",
    );
    let (artist_route, artist_params) = detail_route(DetailRouteTarget::Artist { name: "artist-name" }, None, "");

    assert_eq!(album_route, R_ALBUM_DETAIL);
    assert_eq!(album_params.raw("name"), Some("album-name"));
    assert_eq!(album_params.raw("album_artist"), Some("artist-name"));
    assert_eq!(artist_route, R_ARTIST_DETAIL);
    assert_eq!(artist_params.raw("name"), Some("artist-name"));

    let (album_card_route, album_card_params) = detail_route_for_card(&album_item);
    let (artist_card_route, artist_card_params) = detail_route_for_card(&artist_item);

    assert_eq!(album_card_route, album_route);
    assert_eq!(album_card_params.raw("name"), Some("album-object"));
    assert_eq!(album_card_params.raw("object_id"), Some("album-object"));
    assert_eq!(album_card_params.raw("display_name"), Some("album-name"));
    assert_eq!(album_card_params.raw("endpoint_id"), Some("peer"));
    assert_eq!(album_card_params.raw("library_id"), Some("root"));
    assert_eq!(album_card_params.raw("has_file"), Some("false"));
    assert_eq!(album_card_params.raw("album_artist"), Some("artist-name"));
    assert_eq!(artist_card_route, artist_route);
    assert_eq!(artist_card_params.raw("name"), artist_params.raw("name"));
}

#[test]
fn artist_route_identity_detail_card_uses_raw_empty_artist_name() {
    let artist_item = CardItem::Artist(ArtistCardItem {
        catalog: None,
        name: "unknown".into(),
        artist_name: String::new(),
        song_count: 1,
        preview_album: None,
        avatar_cover_hash: String::new(),
    });

    let (route, params) = detail_route_for_card(&artist_item);

    assert_eq!(route, R_ARTIST_DETAIL);
    assert_eq!(params.raw("name"), Some(""));
}
