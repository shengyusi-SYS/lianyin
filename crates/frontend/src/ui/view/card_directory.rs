//! 专辑、艺术家目录共用偏移分页、排序、失败重试和卡片网格。
use crate::router_setup::*;
use crate::ui::catalog_refresh::{
    self, CatalogCountText, CatalogEmptyState, CatalogQueryState, CatalogQueryToken, CatalogResults, RefreshCatalogView,
};
use crate::{
    invoke_sender::InvokeSender,
    ui::widget::{
        empty_state::catalog_empty,
        pooled_card_grid::{
            CardItem, LocalCardItems, PooledCardGridBundle, PooledCardGridInner, append_card_items,
            card_grid_content_height, create_catalog_card, initial_card_visible_range, replace_card_items,
        },
        sort_dialog::{OpenSortDialog, SortDialogOption, SortSelected},
    },
};
use anyhow::Result;
use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
};
use lianyin_share::structs::{
    invoke::{GetAlbumsInvoke, GetArtistsInvoke, InvokeSenderTrait},
    music_list::SortOrder,
    query::{AlbumSortField, ArtistSortField},
};
use ui_widget::{TapActivate, ThemeTextColor, tokens};

const BATCH: usize = 200;

#[derive(Component, Clone, Copy, PartialEq)]
pub(in crate::ui) enum DirectorySort {
    Album(AlbumSortField, SortOrder),
    Artist(ArtistSortField, SortOrder),
}

impl DirectorySort {
    fn tag(self) -> &'static str {
        match self {
            Self::Album(..) => "albums",
            Self::Artist(..) => "artists",
        }
    }

    fn count_key(self) -> &'static str {
        match self {
            Self::Album(..) => "catalog-album-count",
            Self::Artist(..) => "catalog-artist-count",
        }
    }

    fn options(self) -> &'static [(Self, &'static str)] {
        use DirectorySort::{Album, Artist};
        use SortOrder::{Asc, Desc};
        match self {
            Album(..) => &[
                (Album(AlbumSortField::Name, Asc), "sort-name-asc"),
                (Album(AlbumSortField::Name, Desc), "sort-name-desc"),
                (Album(AlbumSortField::Artist, Asc), "sort-artist-asc"),
                (Album(AlbumSortField::Artist, Desc), "sort-artist-desc"),
                (Album(AlbumSortField::TrackCount, Asc), "sort-track-count-asc"),
                (Album(AlbumSortField::TrackCount, Desc), "sort-track-count-desc"),
            ],
            Artist(..) => &[
                (Artist(ArtistSortField::Name, Asc), "sort-name-asc"),
                (Artist(ArtistSortField::Name, Desc), "sort-name-desc"),
                (Artist(ArtistSortField::TrackCount, Asc), "sort-track-count-asc"),
                (Artist(ArtistSortField::TrackCount, Desc), "sort-track-count-desc"),
            ],
        }
    }
}

#[derive(Clone, Copy)]
enum Window {
    Refresh,
    Append(u32),
    Sort,
}

// The visible sort is committed on success. Retry keeps the failed request.
#[derive(Component, Clone, Copy)]
struct Request {
    sort: DirectorySort,
    window: Window,
}

pub(super) fn mount(
    world: &mut World,
    parent: Entity,
    view: crate::ui::catalog_source::MusicView,
    sort: DirectorySort,
) -> Entity {
    let entity = world
        .spawn((
            ChildOf(parent),
            Name::new(format!("{}_page", sort.tag())),
            super::music::catalog_workspace(),
            view,
            sort,
            CatalogQueryState::default(),
            catalog_refresh::CatalogBrowserRecovery,
        ))
        .observe(refresh)
        .observe(retry)
        .observe(append)
        .id();
    catalog_refresh::show_initial_loading(world, entity);
    request(
        world,
        entity,
        Request {
            sort,
            window: Window::Refresh,
        },
    );
    entity
}

pub(in crate::ui) fn on_sort_selected(
    ev: On<SortSelected>,
    mut commands: Commands,
    sorts: Query<&DirectorySort>,
    navigation: Res<PageNavigationState>,
) {
    let Some(entity) = navigation.current().and_then(|page| page.instance()) else {
        return;
    };
    let Ok(current) = sorts.get(entity) else { return };
    if ev.event().page_tag != current.tag() {
        return;
    }
    let Some(&(sort, _)) = current.options().get(ev.event().index) else {
        return;
    };
    commands.queue(move |world: &mut World| {
        request(
            world,
            entity,
            Request {
                sort,
                window: Window::Sort,
            },
        )
    });
}

fn refresh(ev: On<RefreshCatalogView>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        if let Some(&sort) = world.get::<DirectorySort>(entity) {
            request(
                world,
                entity,
                Request {
                    sort,
                    window: Window::Refresh,
                },
            );
        }
    });
}

fn retry(ev: On<catalog_refresh::RetryCatalogWindow>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        if let Some(&target) = world.get::<Request>(entity) {
            request(world, entity, target);
        }
    });
}

fn append(ev: On<catalog_refresh::AppendCatalog>, mut commands: Commands) {
    let entity = ev.entity;
    commands.queue(move |world: &mut World| {
        if let Some(browse) = world.get::<catalog_refresh::CatalogBrowse>(entity)
            && browse.has_more
            && let Some(&sort) = world.get::<DirectorySort>(entity)
        {
            let window = Window::Append(browse.loaded as u32);
            request(world, entity, Request { sort, window });
        }
    });
}

fn request(world: &mut World, entity: Entity, target: Request) {
    let initial = !catalog_refresh::has_results(world, entity);
    let load_count = match target.window {
        Window::Refresh if !initial => world
            .get::<catalog_refresh::CatalogBrowse>(entity)
            .map_or(BATCH, |source| source.loaded.max(BATCH)),
        _ => BATCH,
    };
    let Some(token) = catalog_refresh::begin(world, entity) else {
        return;
    };
    let personal = world
        .get::<crate::ui::catalog_source::MusicView>(entity)
        .copied()
        .unwrap_or_default()
        .personal();
    world.entity_mut(entity).insert(target);
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    world.commands().trigger(catalog_refresh::spawn(token, move |ivk| {
        load(ivk, token, target, initial, load_count, i18n, personal)
    }));
}

async fn load(
    ivk: InvokeSender,
    token: CatalogQueryToken,
    target: Request,
    initial: bool,
    load_count: usize,
    i18n: crate::i18n::I18n,
    personal: bool,
) -> Result<CommandQueue> {
    let Request { sort, window } = target;
    let mut offset = match window {
        Window::Append(start) => start,
        _ => 0,
    };
    let unknown = i18n.t(match sort {
        DirectorySort::Album(..) => "library-unknown-album",
        DirectorySort::Artist(..) => "library-unknown-artist",
    });
    let mut items = Vec::new();
    let (total, has_more) = loop {
        let limit = (load_count - items.len()).min(BATCH) as u32;
        let before = items.len();
        let (total, more) = match sort {
            DirectorySort::Album(sort_by, sort_order) => {
                let page = ivk
                    .get_albums(GetAlbumsInvoke {
                        personal,
                        library_id: String::new(),
                        offset,
                        limit,
                        has_file: false,
                        sort_by,
                        sort_order,
                    })
                    .await?;
                items.extend(
                    page.items
                        .into_iter()
                        .map(|info| CardItem::Album(super::albums::album_card_item(info, &unknown))),
                );
                (page.total, page.has_more)
            }
            DirectorySort::Artist(sort_by, sort_order) => {
                let page = ivk
                    .get_artists(GetArtistsInvoke {
                        personal,
                        library_id: String::new(),
                        offset,
                        limit,
                        has_file: false,
                        sort_by,
                        sort_order,
                    })
                    .await?;
                items.extend(
                    page.items
                        .into_iter()
                        .map(|info| CardItem::Artist(super::artists::artist_card_item_from_info(info, &unknown))),
                );
                (page.total, page.has_more)
            }
        };
        anyhow::ensure!(!more || items.len() > before, "catalog batch made no progress");
        if !more || items.len() >= load_count || matches!(window, Window::Append(_)) {
            break (total as usize, more);
        }
        offset = items.len() as u32;
    };
    let mut cq = CommandQueue::default();
    cq.push(move |world: &mut World| {
        if !token.is_current(world) {
            return;
        }
        let entity = token.entity();
        let loaded = items.len();
        let loaded = if initial {
            mount_results(world, entity, sort, items, total, i18n);
            loaded
        } else {
            let Some(grid) = catalog_refresh::card_grid(world, entity) else {
                return;
            };
            let count = match window {
                Window::Append(_) => {
                    let Some(count) = append_card_items(world, grid, items) else {
                        return;
                    };
                    count
                }
                Window::Sort | Window::Refresh => {
                    if matches!(window, Window::Sort) {
                        catalog_refresh::reset_scroll(world, entity);
                    }
                    replace_card_items(world, grid, items);
                    catalog_refresh::show_empty_state(world, entity, loaded == 0);
                    loaded
                }
            };
            super::music::update_category_count(world, entity, total, sort.count_key());
            count
        };
        world
            .entity_mut(entity)
            .remove::<Request>()
            .insert((sort, catalog_refresh::CatalogBrowse { loaded, has_more }));
    });
    Ok(cq)
}

fn mount_results(
    world: &mut World,
    container_id: Entity,
    sort: DirectorySort,
    card_items: Vec<CardItem>,
    scope_total: usize,
    i18n: crate::i18n::I18n,
) {
    let total_count = card_items.len();
    let artist = matches!(sort, DirectorySort::Artist(..));
    let tag = sort.tag();
    let (title, empty, hint) = if artist {
        ("artists-title", "artists-empty-title", "artists-empty-hint")
    } else {
        ("albums-title", "albums-empty-title", "albums-empty-hint")
    };
    let collected = world
        .get::<crate::ui::catalog_source::MusicView>(container_id)
        .is_some_and(|scope| !scope.personal());
    let title_label = i18n.t(if collected { "songs-title" } else { title });
    let empty_title = i18n.t(empty);
    let empty_hint = i18n.t(hint);
    let icons = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.clone();

    let empty_state = total_count == 0;
    let breakpoint = world.resource::<crate::ui::viewport::ViewportSize>();
    let layout = crate::ui::widget::pooled_card_grid::catalog_card_layout(breakpoint, 800.0, artist);
    let (columns, dims) = (layout.columns, layout.dims);
    let visible_range = initial_card_visible_range(total_count, columns, &dims);
    let data_source = LocalCardItems::new(card_items);
    let pooled_cards: Vec<_> = data_source
        .0
        .iter()
        .enumerate()
        .take(visible_range.end)
        .skip(visible_range.start)
        .map(|(i, item)| create_catalog_card(i, item, columns, &dims, &icons, &i18n, artist))
        .collect();
    let content_height = card_grid_content_height(total_count, columns, &dims);

    // 工具栏
    let toolbar = (
        Name::new(format!("{tag}_toolbar")),
        super::music::catalog_header(),
        children![
            super::music::catalog_back(&i18n, &icons),
            (
                Name::new(format!("{tag}_title_container")),
                super::music::catalog_heading(),
                children![
                    super::music::catalog_title(title_label.clone()),
                    (
                        CatalogCountText,
                        Text::new(super::music::category_count(&i18n, scope_total, sort.count_key())),
                        ui_widget::ui_text_font(13.0),
                        bevy::text::LineHeight::RelativeToFont(1.5),
                        ThemeTextColor(tokens::TEXT_MUTED),
                    ),
                ],
            ),
            // 排序按钮
            (
                super::music::catalog_sort_button(&i18n, &icons),
                bevy::ui_widgets::observe({
                    let i18n = i18n.clone();
                    move |ev: On<TapActivate>, mut commands: Commands, q: Query<&DirectorySort>| {
                        let current = q.get(container_id).ok();
                        let options: Vec<SortDialogOption> = sort
                            .options()
                            .iter()
                            .map(|(choice, key)| SortDialogOption {
                                label: i18n.t(key),
                                is_current: current == Some(choice),
                            })
                            .collect();
                        commands.trigger(OpenSortDialog {
                            opener: ev.entity,
                            presentation: crate::ui::widget::sort_dialog::SortDialogPresentation::Catalog,
                            options,
                            page_tag: tag,
                        });
                    }
                }),
            ),
        ],
    );

    let content = SpawnWith(move |parent: &mut RelatedSpawner<ChildOf>| {
        parent
            .spawn((
                Name::new(format!("{tag}_content")),
                Node {
                    flex_direction: FlexDirection::Column,
                    width: Val::Percent(100.0),
                    height: Val::Percent(100.0),
                    ..default()
                },
            ))
            .with_children(|builder| {
                builder.spawn(toolbar);
                if collected {
                    builder.spawn(super::music::collected_tabs(&i18n, if artist { 2 } else { 1 }));
                }
                {
                    builder.spawn((
                        CatalogEmptyState,
                        Name::new(format!("{tag}_empty_state")),
                        (
                            Node {
                                flex_direction: FlexDirection::Column,
                                flex_grow: 1.0,
                                flex_shrink: 1.0,
                                flex_basis: Val::Percent(0.0),
                                padding: UiRect::new(Val::Px(12.0), Val::Px(12.0), Val::ZERO, Val::Px(16.0)),
                                ..default()
                            },
                            crate::ui::viewport::WidthLayout(|node, viewport| {
                                node.padding.bottom = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                    Val::Px(24.0)
                                } else {
                                    Val::Px(16.0)
                                };
                                node.padding.left = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                    Val::Px(40.0)
                                } else {
                                    Val::Px(12.0)
                                };
                                node.padding.right = if viewport >= crate::ui::viewport::ViewportSize::Medium {
                                    Val::Px(40.0)
                                } else {
                                    Val::Px(12.0)
                                };
                            }),
                        ),
                        children![catalog_empty(empty_title, empty_hint)],
                    ));
                }
                {
                    let inner_content = (
                        Name::new(format!("{tag}_grid_inner")),
                        PooledCardGridInner,
                        Node {
                            position_type: PositionType::Relative,
                            width: Val::Percent(100.0),
                            height: Val::Px(content_height),
                            min_height: Val::Px(content_height),
                            flex_shrink: 0.0,
                            ..default()
                        },
                        Children::spawn(SpawnIter(pooled_cards.into_iter())),
                    );

                    let grid = (
                        Name::new(format!("{tag}_grid")),
                        data_source,
                        catalog_refresh::catalog_scroll(container_id),
                        PooledCardGridBundle::new(total_count, columns, dims).catalog(artist),
                        super::music::catalog_scroll_style(),
                        Children::spawn(Spawn(inner_content)),
                    );

                    builder.spawn((
                        CatalogResults,
                        ui_widget::scroll_viewport_frame(),
                        Children::spawn(SpawnWith(move |viewport: &mut ChildSpawner| {
                            let grid_entity = viewport.spawn(grid).id();
                            viewport.spawn(ui_widget::scrollbar(grid_entity));
                        })),
                    ));
                }
            });
    });

    let mut container = world.entity_mut(container_id);
    container.despawn_children().insert(Children::spawn(content));
    catalog_refresh::show_empty_state(world, container_id, empty_state);
}
