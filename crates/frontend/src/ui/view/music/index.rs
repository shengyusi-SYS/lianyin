use std::{
    hash::{BuildHasher, RandomState},
    sync::LazyLock,
};

use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{
    invoke::{GetAlbumsInvoke, GetArtistsInvoke, GetLibraryInvoke, InvokeSenderTrait, ParentFilter},
    library::Library,
    music::MusicMeta,
    music_list::{MusicList, SortField, SortOrder},
    query::{AlbumInfo, AlbumSortField, ArtistSortField, PaginatedAlbums, PaginatedArtists},
    sharing::{ContentSource, ContentSyncState, FavoriteAccessState, FavoriteSourceState, SharedContentMode},
};

use crate::{invoke_sender::InvokeSender, plugin::AsyncTask, ui::display_name};

#[derive(Clone, Copy)]
pub(super) enum Section {
    Songs,
    Albums,
    Artists,
    Libraries,
    Playlists,
    Collected,
}

impl Section {
    pub(super) const ALL: [Self; 6] = [
        Self::Songs,
        Self::Albums,
        Self::Artists,
        Self::Libraries,
        Self::Playlists,
        Self::Collected,
    ];
    pub(super) const CATALOG: [Self; 5] = [
        Self::Collected,
        Self::Songs,
        Self::Albums,
        Self::Artists,
        Self::Libraries,
    ];
}

pub(super) enum IndexPreview {
    Songs(Option<SongPreview>),
    Collected(Option<CollectedPreview>),
    Albums(Option<AlbumPreview>),
    Artists(Option<PaginatedArtists>),
    Libraries(Option<Vec<Library>>),
    Playlists(Option<Vec<PlaylistPreview>>, Option<String>),
}

pub(super) struct CollectedPreview {
    pub tracks: u64,
    pub albums: u64,
    pub artists: u64,
    pub covers: Vec<String>,
}

pub(super) struct PlaylistPreview {
    pub list: MusicList,
    pub cover: String,
    pub updated: bool,
}

const PREVIEW_COUNT: usize = 3;
const CANDIDATE_LIMIT: u32 = 32;
static STARTUP_RANKING: LazyLock<RandomState> = LazyLock::new(RandomState::new);

pub(super) struct SongPreview {
    pub total: u64,
    pub first: Option<Box<MusicMeta>>,
    pub items: Vec<MusicMeta>,
}

pub(in crate::ui::view) struct AlbumPreview {
    pub items: Vec<AlbumInfo>,
    pub total: u64,
    pub next: Option<u32>,
}

// A catalog hash may only be a remote reference. Stat the few candidates we
// need, off the UI thread, without decoding or requesting any missing artwork.
async fn with_local_covers<T: Send + 'static>(
    select: impl FnOnce(&dyn Fn(&str) -> bool) -> T + Send + 'static,
) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(move || {
        let files = lianyin_share::cover::cover_files()?;
        Ok(select(&|hash| !hash.is_empty() && files.exists(hash)))
    })
    .await?
}

fn select_cover(primary: &mut String, fallback: &mut String, exists: &dyn Fn(&str) -> bool) -> bool {
    if exists(primary) {
        return true;
    }
    if primary != fallback && exists(fallback) {
        *primary = std::mem::take(fallback);
        return true;
    }
    false
}

async fn song_preview(sender: &InvokeSender) -> anyhow::Result<SongPreview> {
    let (total, mut items) = personal_tracks(sender, CANDIDATE_LIMIT).await?;
    // Play all starts at the first catalog track, regardless of its artwork.
    let first = items.first().cloned().map(Box::new);
    items.sort_by_cached_key(|track| STARTUP_RANKING.hash_one(&track.id));
    with_local_covers(move |exists| {
        let items = items
            .into_iter()
            .filter_map(|mut track| {
                select_cover(&mut track.cover_hash, &mut track.album_cover_hash, exists).then_some(track)
            })
            .take(PREVIEW_COUNT)
            .collect();
        SongPreview { total, first, items }
    })
    .await
}

async fn artist_preview(sender: &InvokeSender) -> anyhow::Result<PaginatedArtists> {
    let mut page = sender
        .get_artists(GetArtistsInvoke {
            personal: true,
            library_id: String::new(),
            offset: 0,
            limit: CANDIDATE_LIMIT,
            has_file: false,
            sort_by: ArtistSortField::Name,
            sort_order: SortOrder::Asc,
        })
        .await?;
    page.items
        .sort_by_cached_key(|artist| STARTUP_RANKING.hash_one((&artist.object_id, &artist.artist)));
    with_local_covers(move |exists| {
        page.items = page
            .items
            .into_iter()
            .filter(|artist| exists(&artist.avatar_cover_hash))
            .take(PREVIEW_COUNT)
            .collect();
        page
    })
    .await
}

// Both shelves share a startup-ranked prefix. Keep the cursor in unfiltered
// catalog positions so a missing cover neither repeats nor skips the next tile.
pub(in crate::ui::view) async fn preview_albums(
    sender: &InvokeSender,
    offset: u32,
    limit: u32,
) -> anyhow::Result<AlbumPreview> {
    let page = album_candidates(sender, offset).await?;
    with_local_covers(move |exists| album_selection(page, offset, limit, exists)).await
}

async fn album_candidates(sender: &InvokeSender, offset: u32) -> anyhow::Result<PaginatedAlbums> {
    let start = if offset < CANDIDATE_LIMIT { 0 } else { offset };
    let mut page = sender
        .get_albums(GetAlbumsInvoke {
            personal: true,
            library_id: String::new(),
            offset: start,
            limit: CANDIDATE_LIMIT + (offset - start),
            has_file: false,
            sort_by: AlbumSortField::Name,
            sort_order: SortOrder::Asc,
        })
        .await?;
    if start == 0 {
        let end = page.items.len().min(CANDIDATE_LIMIT as usize);
        page.items[..end].sort_by_cached_key(|album| {
            STARTUP_RANKING.hash_one((&album.object_id, &album.album, &album.album_artist, &album.version))
        });
        page.items.drain(..(offset as usize).min(end));
    }
    Ok(page)
}

fn album_selection(page: PaginatedAlbums, offset: u32, limit: u32, exists: &dyn Fn(&str) -> bool) -> AlbumPreview {
    let mut covered = (offset..).zip(page.items).filter_map(|(position, mut album)| {
        select_cover(&mut album.album_cover_hash, &mut album.cover_hash, exists).then_some((position, album))
    });
    let items = covered.by_ref().take(limit as usize).map(|(_, album)| album).collect();
    // Additional catalog pages do not guarantee a single usable cover.
    let next = covered.next().map(|(position, _)| position);
    AlbumPreview {
        items,
        total: page.total,
        next,
    }
}

pub(super) fn has_update(source: &ContentSource) -> bool {
    source.mode == SharedContentMode::Favorited
        && source.source_state == FavoriteSourceState::Available
        && source.access_state == FavoriteAccessState::Allowed
        && source.content_sync_state == ContentSyncState::Dirty
}

async fn tracks(sender: &InvokeSender, personal: bool, limit: u32) -> anyhow::Result<(u64, Vec<MusicMeta>)> {
    let page = sender
        .get_library_musics(
            lianyin_share::structs::query::GetLibraryMusicsQuery {
                personal,
                library_id: String::new(),
                cursor: None,
                limit,
                sort_by: SortField::Title,
                sort_order: SortOrder::Asc,
                has_file: false,
                include_total: true,
            }
            .into(),
        )
        .await?;
    Ok((page.total, page.items))
}

pub(crate) async fn personal_tracks(sender: &InvokeSender, limit: u32) -> anyhow::Result<(u64, Vec<MusicMeta>)> {
    tracks(sender, true, limit).await
}

async fn collected_preview(sender: &InvokeSender) -> anyhow::Result<CollectedPreview> {
    let (songs, albums, artists) = tokio::join!(
        tracks(sender, false, 1),
        sender.get_albums(GetAlbumsInvoke {
            personal: false,
            library_id: String::new(),
            offset: 0,
            limit: CANDIDATE_LIMIT,
            has_file: false,
            sort_by: AlbumSortField::Name,
            sort_order: SortOrder::Asc,
        }),
        sender.get_artists(GetArtistsInvoke {
            personal: false,
            library_id: String::new(),
            offset: 0,
            limit: 1,
            has_file: false,
            sort_by: ArtistSortField::Name,
            sort_order: SortOrder::Asc,
        })
    );
    let albums = albums?;
    let covers = with_local_covers(move |exists| {
        albums
            .items
            .into_iter()
            .filter_map(|mut album| {
                select_cover(&mut album.album_cover_hash, &mut album.cover_hash, exists)
                    .then_some(album.album_cover_hash)
            })
            .take(PREVIEW_COUNT)
            .collect()
    })
    .await?;
    Ok(CollectedPreview {
        tracks: songs?.0,
        albums: albums.total,
        artists: artists?.total,
        covers,
    })
}

pub(super) fn load(owner: Entity, section: Section) -> AsyncTask {
    AsyncTask::spawn(async move |sender| {
        let preview = match section {
            Section::Collected => IndexPreview::Collected(collected_preview(&sender).await.ok()),
            Section::Songs => IndexPreview::Songs(song_preview(&sender).await.ok()),
            Section::Albums => IndexPreview::Albums(preview_albums(&sender, 0, PREVIEW_COUNT as u32).await.ok()),
            Section::Artists => IndexPreview::Artists(artist_preview(&sender).await.ok()),
            Section::Libraries => IndexPreview::Libraries(
                sender
                    .get_library(GetLibraryInvoke {
                        ids: None,
                        parent_filter: ParentFilter::Root,
                    })
                    .await
                    .ok()
                    .map(|mut rows| {
                        rows.retain(|row| row.private.source.as_ref().is_none_or(has_update));
                        rows.sort_by_key(|row| !row.private.source.as_ref().is_some_and(has_update));
                        rows.truncate(PREVIEW_COUNT);
                        rows
                    }),
            ),
            Section::Playlists => {
                let (local, favorites) = tokio::join!(sender.get_musiclists_meta(), sender.get_favorited_musiclists());
                let previews = local.ok().zip(favorites.ok()).map(|(local, favorites)| {
                    let updated = favorites
                        .into_iter()
                        .filter(|item| has_update(&item.source))
                        .map(|mut item| {
                            item.meta.music_list.source_data = Some(item.source);
                            (item.meta, true)
                        });
                    let local = local
                        .into_iter()
                        .filter(|item| item.music_list.source_data.is_none())
                        .map(|item| (item, false));
                    updated
                        .chain(local)
                        .filter(|(item, _)| item.music_list.is_visible)
                        .take(PREVIEW_COUNT)
                        .map(|(item, updated)| PlaylistPreview {
                            list: item.music_list,
                            cover: item.resolved_cover_hash,
                            updated,
                        })
                        .collect::<Vec<_>>()
                });
                let owner = if previews.as_ref().is_some_and(|rows| {
                    rows.iter()
                        .any(|row| display_name::needs_local_name_identity(&row.list))
                }) {
                    sender
                        .get_local_identity()
                        .await
                        .ok()
                        .map(|identity| identity.public_key)
                } else {
                    None
                };
                IndexPreview::Playlists(previews, owner)
            }
        };
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| super::present(world, owner, section, preview));
        Ok(commands)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::invoke::Ivk;

    #[tokio::test]
    async fn album_preview_pages_keep_the_startup_order_across_the_candidate_boundary() {
        let (ivk_tx, mut requests) = tokio::sync::mpsc::channel(1);
        let sender = InvokeSender { ivk_tx };
        let catalog = tokio::spawn(async move {
            while let Some(Ivk::GetAlbums(reply, query)) = requests.recv().await {
                let end = (query.offset + query.limit).min(42);
                let items = (query.offset..end)
                    .map(|n| AlbumInfo {
                        year: n as u16,
                        object_id: n.to_string(),
                        album_cover_hash: if n % 3 == 0 { "local" } else { "missing" }.into(),
                        cover_hash: if n % 3 == 1 { "local" } else { "" }.into(),
                        ..default()
                    })
                    .collect();
                reply
                    .send(Ok(PaginatedAlbums {
                        items,
                        total: 42,
                        has_more: end < 42,
                    }))
                    .unwrap();
            }
        });
        let select = |page, offset, limit| album_selection(page, offset, limit, &|hash| hash == "local");
        let candidates = album_candidates(&sender, 0).await.unwrap();
        let music = select(candidates.clone(), 0, 3);
        assert_eq!(music.total, 42);
        assert!(album_selection(candidates, 0, 6, &|_| false).next.is_none());
        let mut home = Vec::new();
        let mut offset = 0;
        loop {
            let page = select(album_candidates(&sender, offset).await.unwrap(), offset, 6);
            assert!(page.items.iter().all(|album| album.album_cover_hash == "local"));
            home.extend(page.items.into_iter().map(|album| album.year));
            let Some(next) = page.next else { break };
            assert!(next > offset);
            offset = next;
        }
        assert_eq!(music.items.len(), 3);
        assert_eq!(
            home[..3],
            music.items.iter().map(|album| album.year).collect::<Vec<_>>()
        );
        home.sort_unstable();
        assert_eq!(home, (0..42).filter(|n| n % 3 != 2).collect::<Vec<_>>());
        drop(sender);
        catalog.await.unwrap();
    }
}
