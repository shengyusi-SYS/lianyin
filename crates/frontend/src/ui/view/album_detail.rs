//! 专辑详情页面
//!
//! 按目录对象与来源 scope 分批加载专辑信息、关联艺术家与曲目，滚动时继续追加。

use super::catalog_detail::{self, Page, Presentation, play_first};
use crate::plugin::svg_icon::{ResSvgIcons, SvgIconsArc};
use crate::router_setup::*;
use crate::ui::catalog_refresh::{self, CatalogResults};
use crate::ui::catalog_source::{CatalogSource, DetailKind, DetailRouteTarget, detail_route};
use crate::ui::widget::{
    catalog_cover::CatalogCover,
    pooled_music_list::{CATALOG_MUSIC_ITEM_GAP, CATALOG_MUSIC_ITEM_HEIGHT, MusicListDataSource},
};
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
};
use lianyin_share::structs::query::{AlbumInfo, ArtistInfo};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{PooledListBundle, ThemeTextColor, tokens};

#[derive(Debug, Clone, PartialEq, Eq)]
struct RelatedArtistProjection {
    catalog: Option<lianyin_share::structs::query::CatalogObjectRef>,
    raw_name: String,
    display_name: String,
    cover_hash: String,
}

impl RelatedArtistProjection {
    fn route(&self) -> (&'static str, PageArgs) {
        detail_route(
            DetailRouteTarget::Artist { name: &self.raw_name },
            self.catalog.as_ref(),
            &self.cover_hash,
        )
    }
}

pub(super) fn artist_credit(caption: String, link: Option<PageLink>, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
        if let Some(link) = link {
            parent.spawn((
                Name::new("album_artist_link"),
                ds::wrapping_button(caption, ButtonKind::Ghost, icon, "ordinary-catalog-artist-link"),
                link,
            ));
        } else {
            parent.spawn((
                Text::new(caption),
                TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                ui_widget::ui_text_font(14.0),
                bevy::text::LineHeight::Px(20.0),
                ThemeTextColor(tokens::TEXT_MUTED),
            ));
        }
    }))
}

fn update_primary_credit(
    world: &mut World,
    root: Entity,
    caption: String,
    link: Option<PageLink>,
    icons: &SvgIconsArc,
) {
    if let Some(child) = world.get::<Children>(root).and_then(|children| children.iter().next()) {
        let linked = world.get::<PageLink>(child);
        match (&link, linked) {
            (None, None) => {
                super::music::set_catalog_text(world, child, caption);
                return;
            }
            (Some(link), Some(previous)) => {
                if link != previous {
                    world.entity_mut(child).insert(link.clone());
                }
                ds::set_wrapping_button_caption(world, child, caption);
                return;
            }
            _ => ui_widget::focus::leave_subtree(world, child, root),
        }
    }
    world
        .entity_mut(root)
        .despawn_children()
        .insert(artist_credit(caption, link, icons.arrow_up_right()));
}

pub fn build(world: &mut World, parent: Entity, params: &PageArgs) -> Entity {
    catalog_detail::mount(world, parent, params, CatalogSource::album(params))
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum AlbumDetailPart {
    Cover,
    RelatedPanel,
    RelatedCards,
    Primary,
}

pub(super) fn render(cq: &mut CommandQueue, presentation: Presentation, detail: Page<AlbumInfo, ArtistInfo>) {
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
    let album_name = if source.name.trim().is_empty() {
        i18n.t("library-unknown-album")
    } else {
        source.name.clone()
    };
    let album_artist = match &source.kind {
        DetailKind::Album { album_artist } => album_artist.as_deref(),
        DetailKind::Artist => None,
    };
    // 提取关联艺术家
    let unknown_artist = i18n.t("library-unknown-artist");
    let artists: Vec<_> = detail
        .related
        .iter()
        .map(|artist| RelatedArtistProjection {
            raw_name: artist.artist.clone(),
            display_name: if artist.artist.trim().is_empty() {
                unknown_artist.clone()
            } else {
                artist.artist.clone()
            },
            cover_hash: artist.avatar_cover_hash.clone(),
            catalog: Some(lianyin_share::structs::query::CatalogObjectRef {
                object_id: artist.object_id.clone(),
                scope: artist.scope.clone(),
            }),
        })
        .collect();

    let cover_hash = if !detail.header.album_cover_hash.is_empty() {
        detail.header.album_cover_hash.clone()
    } else if !detail.header.cover_hash.is_empty() {
        detail.header.cover_hash.clone()
    } else {
        cover_hash_hint
    };
    let cover_endpoint = detail.header.scope.endpoint_id.clone();

    // 主艺术家
    let single_artist = artists.first().filter(|_| related_total == 1);
    let artist_link = single_artist
        .filter(|artist| !artist.raw_name.trim().is_empty())
        .map(|artist| {
            let (route, params) = artist.route();
            PageLink::push(page_location(route, params))
        });
    let mut primary_artist = single_artist
        .map(|artist| artist.display_name.clone())
        .or_else(|| album_artist.filter(|artist| !artist.is_empty()).map(str::to_owned))
        .or_else(|| (!detail.header.album_artist.trim().is_empty()).then(|| detail.header.album_artist.clone()))
        .unwrap_or_else(|| unknown_artist.clone());

    primary_artist = super::music::release_subtitle(&primary_artist, &detail.header.version);
    if let Some(expected) = detail.header.expected_tracks {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("known", detail.header.known_positions as i64);
        args.set("expected", expected as i64);
        primary_artist.push_str(&format!(" · {}", i18n.t_args("catalog-known-release-positions", &args)));
    }

    // 总时长
    let total_duration_ms = detail.header.total_duration_ms;

    let related_title = i18n.t("nav-artists");

    cq.push(move |world: &mut World| {
        if !token.is_current(world) {
            return;
        }
        let icons_res = world.resource::<ResSvgIcons>();
        let icons_c = icons_res.icons.clone();
        let artist_count = related_total;
        let stats_text = catalog_detail::statistics(
            &i18n,
            total_count,
            total_duration_ms,
            has_more && cover_endpoint.is_some(),
        );
        let related_header = super::music::catalog_related_header(related_title, &icons_c);
        let fallback = icons_c.user_round();
        let radius = Val::Percent(50.0);
        let related = artists
            .into_iter()
            .map(|artist| {
                let (route, params) = artist.route();
                super::music::CatalogRelatedCard {
                    link: PageLink::push(page_location(route, params)),
                    title: artist.display_name,
                    subtitle: None,
                    cover_hash: artist.cover_hash,
                    cover_endpoint: artist.catalog.and_then(|catalog| catalog.scope.endpoint_id),
                }
            })
            .collect::<Vec<_>>();
        if related_only {
            let children = catalog_refresh::descendants(world, container_id);
            let find = |part| {
                children
                    .iter()
                    .copied()
                    .find(|entity| world.get::<AlbumDetailPart>(*entity) == Some(&part))
            };
            let Some(cards) = find(AlbumDetailPart::RelatedCards) else {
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
                    .find(|entity| world.get::<AlbumDetailPart>(*entity) == Some(&part))
            };
            let (Some(cover), Some(statistics), Some(panel), Some(cards), Some(primary)) = (
                find(AlbumDetailPart::Cover),
                children
                    .iter()
                    .copied()
                    .find(|&id| world.get::<catalog_detail::TrackStatistics>(id).is_some()),
                find(AlbumDetailPart::RelatedPanel),
                find(AlbumDetailPart::RelatedCards),
                find(AlbumDetailPart::Primary),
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
            update_primary_credit(world, primary, primary_artist, artist_link, &icons_c);
            let display = if artist_count > 1 { Display::Flex } else { Display::None };
            if world.get::<Node>(panel).is_some_and(|node| node.display != display) {
                ui_widget::focus::set_display(world, panel, display, panel);
            }
            return;
        }

        let primary_credit = artist_credit(primary_artist, artist_link, icons_c.arrow_up_right());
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
                Name::new("album_detail_content"),
                catalog_refresh::catalog_scroll(container_id),
                super::music::catalog_scroll_style(),
                ui_widget::SmoothScroll,
                ScrollPosition(Vec2::ZERO),
            ));
            let scroll_entity = scroll_content.id();
            scroll_content.with_children(|spawner| {
                spawner.spawn((
                    Name::new("album_detail_toolbar"),
                    Node {
                        padding: UiRect::new(Val::ZERO, Val::ZERO, Val::Px(4.0), Val::Px(8.0)),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![super::music::catalog_back(&i18n, &icons_c)],
                ));
                spawner.spawn((
                    Name::new("album_detail_header"),
                    Node::default(),
                    bevy_flair::prelude::ClassList::new("ordinary-catalog-hero"),
                    children![
                        (
                            AlbumDetailPart::Cover,
                            catalog_detail::hero_cover(
                                cover_hash,
                                cover_endpoint,
                                BorderRadius::all(Val::Px(12.0)),
                                icons_c.disc_3()
                            ),
                        ),
                        (
                            Node::default(),
                            bevy_flair::prelude::ClassList::new("ordinary-catalog-hero-copy"),
                            children![
                                super::music::catalog_hero_title(album_name.clone()),
                                (
                                    AlbumDetailPart::Primary,
                                    Node::default(),
                                    bevy_flair::prelude::ClassList::new("ordinary-catalog-hero-credit"),
                                    primary_credit,
                                ),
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
                                        ds::button_label(i18n.t("album-detail-play-current"))
                                    ],
                                    bevy::ui_widgets::observe(play_first(container_id, source)),
                                ),
                            ],
                        ),
                    ],
                ));
                spawner.spawn((
                    Name::new("album_detail_tracks"),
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
                    Name::new("album_tracks_list"),
                    CatalogResults,
                    PooledListBundle::external(track_count, item_height, gap, scroll_entity, scroll_entity),
                    Node {
                        flex_direction: FlexDirection::Column,
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![(
                        Name::new("album_tracks_inner"),
                        crate::ui::widget::pooled_music_list::PooledMusicListContent {
                            catalog: Some(crate::ui::widget::pooled_music_list::CatalogMusicList { hide_album: true }),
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
                    AlbumDetailPart::RelatedPanel,
                    ui_widget::CollapsiblePanel { expanded: true },
                    Node {
                        display: if artist_count <= 1 {
                            Display::None
                        } else {
                            Display::Flex
                        },
                        flex_direction: FlexDirection::Column,
                        margin: UiRect::vertical(Val::Px(16.0)),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![
                        related_header,
                        (
                            AlbumDetailPart::RelatedCards,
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
            "AlbumDetail UI updated: {} tracks, {} artists",
            track_count, artist_count
        );
    });
}

#[cfg(test)]
mod tests {
    use crate::{
        plugin::AsyncTask,
        ui::{catalog_source::CatalogSource, player_state_cache::PlayerStateCache},
    };
    use bevy::ui_widgets::observe;
    use lianyin_share::structs::{
        invoke::Ivk,
        music::MusicMeta,
        player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState},
    };
    use lianyin_share::structs::{
        invoke::{CompleteSourceDescriptor, LianYinInvoke, PlaySourceContext, QueueSourceDescriptor},
        music::MusicId,
        music_list::{SortField, SortOrder},
    };
    use tokio::sync::mpsc;

    use super::*;
    use crate::invoke_sender::InvokeSender;

    #[derive(Resource, Default)]
    struct CapturedAlbumPlayTasks(Vec<AsyncTask>);

    fn capture_album_play_task(mut ev: On<AsyncTask>, mut tasks: ResMut<CapturedAlbumPlayTasks>) {
        tasks.0.push(AsyncTask(ev.0.take()));
    }

    #[tokio::test]
    async fn album_header_play_with_empty_album_artist_emits_exact_complete_source() {
        // T2: App is required to exercise the production entity observer -> AsyncTask -> generated Ivk boundary.
        let first_id = MusicId::new();
        let second_id = MusicId::new();
        let ordered_ids = vec![first_id.clone(), second_id.clone()];
        let mut cache = PlayerStateCache::default();
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a".to_string()),
            },
            summaries: Vec::new(),
        });

        let mut app = App::new();
        app.init_resource::<CapturedAlbumPlayTasks>()
            .insert_resource(cache)
            .add_observer(capture_album_play_task);
        let owner = app
            .world_mut()
            .spawn(MusicListDataSource::from_metas(vec![
                MusicMeta {
                    id: first_id.clone(),
                    title: "Disc one".to_string(),
                    ..Default::default()
                },
                MusicMeta {
                    id: second_id,
                    title: "Disc two".to_string(),
                    ..Default::default()
                },
            ]))
            .id();
        let play_button = app
            .world_mut()
            .spawn(observe(play_first(
                owner,
                CatalogSource {
                    kind: DetailKind::Album {
                        album_artist: Some(String::new()),
                    },
                    name: "Shared Name".into(),
                    catalog: None,
                },
            )))
            .id();

        app.world_mut().trigger(ui_widget::TapActivate { entity: play_button });
        app.world_mut().flush();

        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedAlbumPlayTasks>().0);
        let mut task = tasks
            .pop()
            .expect("production album header observer emits one play task");
        assert!(tasks.is_empty());
        let run = task.0.take().expect("album play task has a body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::Sequenced { request, .. } = ivk_rx.recv().await.expect("album play invoke is sent") else {
            panic!("expected ordered playback request");
        };
        let Ivk::LianYin(reply, params) = *request else {
            panic!("unexpected invoke");
        };
        let LianYinInvoke {
            selection: _,
            music_id,
            guard,
            source_context,
            source_descriptor,
            remote_context,
        } = params;
        assert_eq!(music_id, first_id);
        assert_eq!(guard.target, crate::zone_test_support::target("zone-a"));
        assert!(remote_context.is_none());
        let PlaySourceContext::Album { album_name, music_ids } = source_context else {
            panic!("album header play must keep the album source context");
        };
        assert_eq!(album_name, "Shared Name");
        assert_eq!(music_ids, ordered_ids);
        let Some(QueueSourceDescriptor::Complete(CompleteSourceDescriptor::Album {
            catalog,
            album_name,
            album_artist,
            sort,
            visible_music_ids_hint,
        })) = source_descriptor
        else {
            panic!("album header play must carry a complete album source descriptor");
        };
        assert!(catalog.is_none(), "legacy name-only request stays compatible");
        assert_eq!(album_name, "Shared Name");
        assert_eq!(album_artist.as_deref(), Some(""));
        assert_eq!(sort.field, SortField::Album);
        assert_eq!(sort.order, SortOrder::Asc);
        assert_eq!(visible_music_ids_hint, ordered_ids);

        reply
            .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                zone_id: guard.target.zone_id,
            }))
            .expect("reply album play success");
        invocation
            .await
            .expect("album play task does not panic")
            .expect("album play task succeeds");
    }
}
