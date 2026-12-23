//! 艺术家详情页面

use super::catalog_detail::{self, Page, Presentation, play_first};
use crate::plugin::svg_icon::ResSvgIcons;
use crate::router_setup::*;
use crate::ui::catalog_refresh::{self, CatalogResults};
use crate::ui::catalog_source::{CatalogSource, DetailRouteTarget, detail_route};
use crate::ui::widget::{
    catalog_cover::CatalogCover,
    pooled_music_list::{CATALOG_MUSIC_ITEM_GAP, CATALOG_MUSIC_ITEM_HEIGHT, MusicListDataSource},
};
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
};
use lianyin_share::structs::query::AlbumInfo;
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{PooledListBundle, ThemeTextColor, tokens};

pub fn build(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    catalog_detail::mount(world, parent, params, CatalogSource::artist(params))
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum ArtistDetailPart {
    Cover,
    RelatedPanel,
    RelatedCards,
}

pub(super) fn render(cq: &mut CommandQueue, presentation: Presentation, detail: Page<(String, u64), AlbumInfo>) {
    let Presentation {
        token,
        initial,
        related_only,
        source,
        cover_hash_hint,
        i18n,
    } = presentation;
    let container_id = token.entity();
    let related_total = detail.related_total as usize;
    let tracks = detail.tracks;
    let track_count = tracks.len();
    let total_count = detail.total as usize;
    let has_more = detail.has_more;
    let display_artist_name = if source.name.is_empty() {
        i18n.t("library-unknown-artist")
    } else {
        source.name.clone()
    };
    // 提取关联专辑（含封面哈希）
    let albums: Vec<_> = detail
        .related
        .iter()
        .map(|album| {
            let cover = if album.album_cover_hash.is_empty() {
                album.cover_hash.clone()
            } else {
                album.album_cover_hash.clone()
            };
            (
                album.album.clone(),
                album.album_artist.clone(),
                super::music::release_subtitle(
                    &i18n.t(if album.is_primary_for_artist == Some(true) {
                        "catalog-primary-release"
                    } else {
                        "catalog-participation-release"
                    }),
                    &album.version,
                ),
                cover,
                lianyin_share::structs::query::CatalogObjectRef {
                    object_id: album.object_id.clone(),
                    scope: album.scope.clone(),
                },
            )
        })
        .collect();

    let (avatar, total_duration_ms) = detail.header;
    let cover_hash = if avatar.is_empty() { cover_hash_hint } else { avatar };
    let cover_endpoint = source.catalog.as_ref().and_then(|c| c.scope.endpoint_id.clone());

    let related_title = i18n.t("nav-albums");

    cq.push(move |world: &mut World| {
        if !token.is_current(world) {
            return;
        }
        let icons_res = world.resource::<ResSvgIcons>();
        let icons_c = icons_res.icons.clone();

        let album_count = related_total;
        let stats_text = catalog_detail::statistics(
            &i18n,
            total_count,
            total_duration_ms,
            has_more && cover_endpoint.is_some(),
        );
        let related_header = super::music::catalog_related_header(related_title, &icons_c);
        let fallback = icons_c.disc_3();
        let radius = Val::Px(8.0);
        let related = albums
            .into_iter()
            .map(|(album_name, album_artist, subtitle, cover_hash, reference)| {
                let (route_id, params) = detail_route(
                    DetailRouteTarget::Album {
                        album_name: &album_name,
                        album_artist: &album_artist,
                    },
                    Some(&reference),
                    &cover_hash,
                );
                super::music::CatalogRelatedCard {
                    link: PageLink::push(page_location(route_id, params)),
                    title: if album_name.trim().is_empty() {
                        i18n.t("library-unknown-album")
                    } else {
                        album_name
                    },
                    subtitle: Some(subtitle),
                    cover_hash,
                    cover_endpoint: reference.scope.endpoint_id,
                }
            })
            .collect::<Vec<_>>();
        if related_only {
            let children = catalog_refresh::descendants(world, container_id);
            let find = |part| {
                children
                    .iter()
                    .copied()
                    .find(|entity| world.get::<ArtistDetailPart>(*entity) == Some(&part))
            };
            let Some(cards) = find(ArtistDetailPart::RelatedCards) else {
                return;
            };
            world.entity_mut(cards).with_children(|parent| {
                for card in related {
                    parent.spawn(card.bundle(radius, fallback.clone()));
                }
            });
            return;
        }
        let mut data_source = MusicListDataSource::from_metas(tracks);
        data_source.layout_loaded_only = true;
        data_source.total_count = total_count;
        data_source.fully_loaded = !has_more;
        world.entity_mut(container_id).insert(catalog_refresh::CatalogBrowse {
            loaded: data_source.len(),
            has_more,
        });
        if !initial {
            let children = catalog_refresh::descendants(world, container_id);
            let find = |part| {
                children
                    .iter()
                    .copied()
                    .find(|entity| world.get::<ArtistDetailPart>(*entity) == Some(&part))
            };
            let (Some(cover), Some(statistics), Some(panel), Some(cards)) = (
                find(ArtistDetailPart::Cover),
                children
                    .iter()
                    .copied()
                    .find(|&id| world.get::<catalog_detail::TrackStatistics>(id).is_some()),
                find(ArtistDetailPart::RelatedPanel),
                find(ArtistDetailPart::RelatedCards),
            ) else {
                return;
            };
            let Some(list) = children
                .into_iter()
                .find(|entity| world.get::<ui_widget::PooledList>(*entity).is_some())
            else {
                return;
            };
            crate::ui::widget::pooled_music_list::replace_music_list_source(world, list, data_source);
            CatalogCover::bind(world, cover, cover_hash, cover_endpoint);
            super::music::set_catalog_text(world, statistics, stats_text);
            super::music::reconcile_catalog_related_cards(world, panel, cards, related, radius, fallback);
            let display = if album_count != 0 { Display::Flex } else { Display::None };
            if world.get::<Node>(panel).is_some_and(|node| node.display != display) {
                ui_widget::focus::set_display(world, panel, display, panel);
            }
            return;
        }

        let related_cards = Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            for card in related {
                parent.spawn(card.bundle(radius, fallback.clone()));
            }
        }));

        // 池化列表参数
        let item_height = CATALOG_MUSIC_ITEM_HEIGHT;
        let gap = CATALOG_MUSIC_ITEM_GAP;

        let stats = catalog_detail::track_statistics(cover_endpoint.as_deref(), stats_text);
        world.entity_mut(container_id).insert(data_source);

        let content = SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
            let mut scroll_content = parent.spawn((
                Name::new("artist_detail_content"),
                catalog_refresh::catalog_scroll(container_id),
                super::music::catalog_scroll_style(),
                ui_widget::SmoothScroll,
                ScrollPosition(Vec2::ZERO),
            ));
            let scroll_entity = scroll_content.id();
            scroll_content.with_children(|spawner| {
                spawner.spawn((
                    Name::new("artist_detail_toolbar"),
                    Node {
                        padding: UiRect::new(Val::ZERO, Val::ZERO, Val::Px(4.0), Val::Px(8.0)),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![super::music::catalog_back(&i18n, &icons_c)],
                ));
                spawner.spawn((
                    Name::new("artist_detail_header"),
                    Node::default(),
                    bevy_flair::prelude::ClassList::new("ordinary-catalog-hero"),
                    children![
                        (
                            ArtistDetailPart::Cover,
                            catalog_detail::hero_cover(
                                cover_hash,
                                cover_endpoint,
                                BorderRadius::MAX,
                                icons_c.user_round()
                            ),
                        ),
                        (
                            Node::default(),
                            bevy_flair::prelude::ClassList::new("ordinary-catalog-hero-copy"),
                            children![
                                super::music::catalog_hero_title(display_artist_name.clone()),
                                stats,
                                (
                                    super::music::CatalogPlayAll(container_id),
                                    ds::button_root(ButtonKind::Primary),
                                    Node {
                                        margin: UiRect::top(Val::Px(4.0)),
                                        ..default()
                                    },
                                    children![
                                        ds::button_icon(icons_c.play_filled()),
                                        ds::button_label(i18n.t("artist-detail-play-current"))
                                    ],
                                    bevy::ui_widgets::observe(play_first(container_id, source)),
                                ),
                            ],
                        ),
                    ],
                ));
                spawner.spawn((
                    Name::new("artist_detail_songs"),
                    Node {
                        min_height: Val::Px(44.0),
                        align_items: AlignItems::Center,
                        margin: UiRect::bottom(Val::Px(4.0)),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![(
                        Text::new(i18n.t("library-detail-tracks")),
                        ui_widget::ui_text_font(16.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                        bevy::text::LineHeight::RelativeToFont(1.5),
                        ThemeTextColor(tokens::TEXT_PRIMARY)
                    )],
                ));
                spawner.spawn((
                    Name::new("artist_tracks_list"),
                    CatalogResults,
                    PooledListBundle::external(track_count, item_height, gap, scroll_entity, scroll_entity),
                    Node {
                        flex_direction: FlexDirection::Column,
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![(
                        Name::new("artist_tracks_inner"),
                        crate::ui::widget::pooled_music_list::PooledMusicListContent {
                            catalog: Some(crate::ui::widget::pooled_music_list::CatalogMusicList { hide_album: false }),
                            ..default()
                        },
                        Node {
                            position_type: PositionType::Relative,
                            width: Val::Percent(100.0),
                            flex_shrink: 0.0,
                            ..default()
                        },
                    )],
                ));
                spawner.spawn((
                    ArtistDetailPart::RelatedPanel,
                    ui_widget::CollapsiblePanel { expanded: true },
                    Node {
                        display: if album_count == 0 { Display::None } else { Display::Flex },
                        flex_direction: FlexDirection::Column,
                        margin: UiRect::vertical(Val::Px(16.0)),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![
                        related_header,
                        (
                            ArtistDetailPart::RelatedCards,
                            catalog_refresh::RelatedCatalogResults,
                            ui_widget::CollapsibleContent,
                            super::music::catalog_related_rail(),
                            related_cards
                        ),
                    ],
                ));
            });
            parent.spawn(ui_widget::scrollbar(scroll_entity));
        });

        let mut container = world.entity_mut(container_id);
        container.despawn_children().insert(Children::spawn(content));
        info!(
            "ArtistDetail UI updated: {} tracks, {} albums",
            track_count, album_count
        );
    });
}
