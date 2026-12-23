use super::{ArtistCardItem, CardItem};

#[test]
fn pooled_artist_cover_hash_comes_from_avatar_cover_hash() {
    let item = CardItem::Artist(ArtistCardItem {
        catalog: None,
        name: "artist".into(),
        artist_name: "artist".into(),
        song_count: 4,
        preview_album: None,
        avatar_cover_hash: "avatar-hash".into(),
    });

    assert_eq!(item.cover_hash(), "avatar-hash");
}

#[test]
fn pooled_artist_cover_hash_updates_with_new_avatar() {
    let before = CardItem::Artist(ArtistCardItem {
        catalog: None,
        name: "artist".into(),
        artist_name: "artist".into(),
        song_count: 4,
        preview_album: None,
        avatar_cover_hash: "old-avatar".into(),
    });
    let after = CardItem::Artist(ArtistCardItem {
        catalog: None,
        name: "artist".into(),
        artist_name: "artist".into(),
        song_count: 4,
        preview_album: None,
        avatar_cover_hash: "new-avatar".into(),
    });

    assert_eq!(before.cover_hash(), "old-avatar");
    assert_eq!(after.cover_hash(), "new-avatar");
}
