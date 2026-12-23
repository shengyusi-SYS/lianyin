pub(crate) mod cache;
mod index;
mod preview;
use preview::PreviewTile;
pub(super) use preview::{PreviewRow, PreviewStyle, reconcile_preview};
pub(crate) mod song_detail;

use crate::ui::viewport::{ViewportSize, ViewportWidthLayout, WidthLayout};
use bevy::{
    picking::Pickable,
    prelude::*,
    text::{FontWeight, LineHeight},
};
use bevy_flair::prelude::ClassList;
use bevy_resvg::prelude::UiSvg;
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

use crate::{
    i18n::I18n,
    plugin::svg_icon::{ResSvgIcons, SvgIconsArc},
    router_setup::{
        PageArgs, PageLink, PageNavigationSet, PageNavigationState, R_ALBUMS, R_ARTISTS, R_AUDIO_CACHE, R_COLLECTED,
        R_LIBRARY, R_LIBRARY_DETAIL, R_MUSIC, R_MUSICLIST_DETAIL, R_MUSICLISTS, R_SONGS, library_detail_args,
        page_location,
    },
    ui::widget::catalog_cover::{CatalogCover, CatalogCoverFallback},
};

use crate::ui::{catalog_source::MusicView, player_state_cache::PlayerStateCache};
pub(crate) use index::personal_tracks;
use lianyin_share::structs::{
    invoke::SourceSortDescriptor,
    music::MusicMeta,
    music_list::{SortField, SortOrder},
};
pub(crate) fn play_personal_tracks(commands: &mut Commands, cache: Option<&PlayerStateCache>, first: &MusicMeta) {
    super::songs::play_from_catalog(
        commands,
        cache,
        first.id.clone(),
        Some(first.clone()),
        vec![first.id.clone()],
        true,
        SourceSortDescriptor {
            field: SortField::Title,
            order: SortOrder::Asc,
        },
    );
}

#[derive(Component)]
struct CollectedTab(usize);

pub(super) fn collected_tabs(i18n: &I18n, active: usize) -> impl Bundle + use<> {
    (
        catalog_tab_row(),
        children![(
            CollectedTab(active),
            ui_widget::compact_tab_bar(
                &[
                    &i18n.t("library-detail-tracks"),
                    &i18n.t("nav-albums"),
                    &i18n.t("nav-artists")
                ],
                active
            )
        )],
    )
}

fn switch_collected(
    ev: On<ui_widget::TabChanged>,
    mut tabs: Query<(&CollectedTab, &mut ui_widget::TabBar)>,
    mut nav: crate::router_setup::PageNavigator,
) {
    let Ok((tab, mut bar)) = tabs.get_mut(ev.tab_bar_entity) else {
        return;
    };
    // The router retains each directory, including the selected state of its own bar.
    bar.active_index = tab.0;
    let args = match ev.index {
        0 => PageArgs::new(),
        1 => PageArgs::from([("view", "albums")]),
        2 => PageArgs::from([("view", "artists")]),
        _ => return,
    };
    if let Err(error) = nav.replace(page_location(R_COLLECTED, args)) {
        warn!(?error, "collected navigation rejected");
    }
}

pub(crate) fn build_collected(world: &mut World, parent: Entity, args: &PageArgs) -> Entity {
    let scope = MusicView::Collected.args();
    match args.raw("view") {
        Some("albums") => super::albums::build(world, parent, &scope),
        Some("artists") => super::artists::build(world, parent, &scope),
        _ => super::songs::build(world, parent, &scope),
    }
}

pub(super) use crate::ui::widget::catalog_preview::track_count;
use crate::ui::widget::pooled_card_grid::{CardItem, detail_route_for_card};
pub(super) use index::preview_albums;
use index::{IndexPreview, Section};

#[derive(Clone, Copy)]
struct PreviewSlots {
    track_count: Entity,
    play: Entity,
    collected: preview::CollectedCard,
    songs: Entity,
    albums: Entity,
    artists: Entity,
    libraries: Entity,
    playlists: Entity,
}

#[derive(Component)]
struct MusicIndex {
    first: Option<Box<MusicMeta>>,
    slots: PreviewSlots,
    requests: [PreviewRequest; Section::ALL.len()],
    libraries: Option<Vec<PreviewRow>>,
}

#[derive(Clone, Copy)]
struct PreviewRequest {
    dirty: bool,
    running: bool,
}

#[derive(Component)]
pub(super) struct CatalogPlayAll(pub Entity);

fn update_play_all(
    cache: Option<Res<PlayerStateCache>>,
    buttons: Query<(Entity, &CatalogPlayAll, Has<bevy::ui::InteractionDisabled>)>,
    pages: Query<&crate::ui::widget::pooled_music_list::MusicListDataSource>,
    indexes: Query<&MusicIndex>,
    mut commands: Commands,
) {
    if buttons.is_empty() {
        return;
    }
    let allowed = crate::ui::observer::cache_actions::can_play(cache.as_deref());
    for (entity, button, disabled) in &buttons {
        let playable = allowed
            && (pages.get(button.0).is_ok_and(|rows| !rows.items.is_empty())
                || indexes.get(button.0).is_ok_and(|index| index.first.is_some()));
        if disabled == playable {
            if playable {
                commands.entity(entity).remove::<bevy::ui::InteractionDisabled>();
            } else {
                commands.entity(entity).insert(bevy::ui::InteractionDisabled);
            }
        }
    }
}

pub(crate) struct MusicIndexPlugin;

impl Plugin for MusicIndexPlugin {
    fn build(&self, app: &mut App) {
        use crate::ui::ui_event::{
            CatalogPositionsChanged, CatalogScopeChanged, FavoritedContentChanged, MusiclistChangedEvent,
        };
        super::songs::install_controls(app);
        app.add_systems(
            Update,
            (refresh_preview.after(PageNavigationSet::Published), update_play_all),
        )
        .add_observer(switch_collected)
        .add_observer(|_: On<CatalogScopeChanged>, mut pages: Query<&mut MusicIndex>| {
            invalidate_preview(&mut pages, &Section::CATALOG, false);
        })
        .add_observer(|_: On<CatalogPositionsChanged>, mut pages: Query<&mut MusicIndex>| {
            invalidate_preview(&mut pages, &Section::CATALOG, false);
        })
        .add_observer(|_: On<MusiclistChangedEvent>, mut pages: Query<&mut MusicIndex>| {
            invalidate_preview(&mut pages, &[Section::Playlists], true);
        })
        .add_observer(|_: On<FavoritedContentChanged>, mut pages: Query<&mut MusicIndex>| {
            invalidate_preview(&mut pages, &[Section::Libraries, Section::Playlists], true);
        });
    }
}

fn invalidate_preview(pages: &mut Query<&mut MusicIndex>, sections: &[Section], membership: bool) {
    for mut index in pages.iter_mut() {
        for &section in sections {
            index.requests[section as usize].dirty = true;
        }
        if membership {
            for section in [Section::Songs, Section::Albums, Section::Artists] {
                index.requests[section as usize].dirty = true;
            }
        }
    }
}

fn refresh_preview(navigation: Res<PageNavigationState>, mut pages: Query<&mut MusicIndex>, mut commands: Commands) {
    let Some(page) = navigation
        .current()
        .filter(|page| page.route_id == R_MUSIC)
        .and_then(|page| page.instance())
    else {
        return;
    };
    let Ok(mut index) = pages.get_mut(page) else { return };
    for section in Section::ALL {
        let request = index.requests[section as usize];
        if request.dirty && !request.running {
            index.requests[section as usize] = PreviewRequest {
                dirty: false,
                running: true,
            };
            commands.trigger(index::load(page, section));
        }
    }
}

/// Native catalog workspace and header geometry from the frozen Music prototype.
pub(super) fn catalog_workspace() -> Node {
    Node {
        width: Val::Percent(100.0),
        height: Val::Percent(100.0),
        margin: UiRect::horizontal(Val::Auto),
        align_self: AlignSelf::Center,
        flex_direction: FlexDirection::Column,
        overflow: Overflow::hidden(),
        ..default()
    }
}

pub(super) fn catalog_header() -> (Node, ViewportWidthLayout) {
    (
        Node {
            width: Val::Percent(100.0),
            min_height: Val::Px(72.0),
            align_items: AlignItems::Center,
            column_gap: Val::Px(4.0),
            padding: UiRect::axes(Val::Px(16.0), Val::Px(12.0)),
            flex_shrink: 0.0,
            ..default()
        },
        ViewportWidthLayout(|node, width, size| {
            let gutter = crate::ui::layout::ordinary_page_inset(width, size);
            node.padding.left = Val::Px(gutter);
            node.padding.right = Val::Px(gutter);
        }),
    )
}

pub(super) fn catalog_heading() -> Node {
    Node {
        flex_grow: 1.0,
        min_width: Val::ZERO,
        flex_basis: Val::ZERO,
        overflow: Overflow::clip_x(),
        flex_direction: FlexDirection::Column,
        row_gap: Val::Px(3.0),
        ..default()
    }
}

pub(super) fn catalog_tab_row() -> (Node, ViewportWidthLayout) {
    (
        Node {
            min_width: Val::ZERO,
            flex_shrink: 0.0,
            margin: UiRect::new(Val::Px(16.0), Val::Px(16.0), Val::ZERO, Val::Px(8.0)),
            ..default()
        },
        ViewportWidthLayout(|node, width, size| {
            let gutter = crate::ui::layout::ordinary_page_inset(width, size);
            node.margin.left = Val::Px(gutter);
            node.margin.right = Val::Px(gutter);
        }),
    )
}

pub(super) fn catalog_sort_button(i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    (
        ds::icon_button_root(i18n.t("sort-dialog-title"), ButtonKind::Ghost),
        Node::default(),
        children![(
            icons.arrow_down_wide_narrow(),
            Node {
                width: Val::Px(20.0),
                height: Val::Px(20.0),
                ..default()
            },
            TextColor::default(),
            Pickable::IGNORE,
        )],
    )
}

pub(super) fn release_subtitle(credit: &str, version: &str) -> String {
    match (credit.is_empty(), version.is_empty()) {
        (_, true) => credit.to_owned(),
        (true, false) => version.to_owned(),
        (false, false) => format!("{credit} · {version}"),
    }
}

pub(super) fn catalog_related_rail() -> impl Bundle {
    (
        ui_widget::controls::scroll::horizontal_scroll_container(),
        ui_widget::RevealFocusedChild,
        ClassList::new("ordinary-catalog-related-rail"),
    )
}

pub(super) fn catalog_related_header(title: String, icons: &SvgIconsArc) -> impl Bundle + use<> {
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("ordinary-catalog-related-header");
    (
        button,
        hovered,
        tab,
        classes,
        Name::new("catalog_related_header"),
        ui_widget::CollapsibleHeader,
        Node::default(),
        children![
            ds::button_label(title),
            (ui_widget::CollapsibleChevron, ds::button_icon(icons.chevron_down())),
        ],
    )
}

pub(super) struct CatalogRelatedCard {
    pub link: PageLink,
    pub title: String,
    pub subtitle: Option<String>,
    pub cover_hash: String,
    pub cover_endpoint: Option<String>,
}

impl CatalogRelatedCard {
    pub(super) fn bundle(self, border_radius: Val, fallback: UiSvg) -> impl Bundle {
        let Self {
            link,
            title,
            subtitle,
            cover_hash,
            cover_endpoint,
        } = self;
        catalog_related_card(
            link,
            title,
            subtitle,
            CatalogCover::new(cover_hash, cover_endpoint),
            border_radius,
            fallback,
        )
    }
}

pub(super) fn reconcile_catalog_related_cards(
    world: &mut World,
    panel: Entity,
    strip: Entity,
    cards: Vec<CatalogRelatedCard>,
    border_radius: Val,
    fallback: UiSvg,
) {
    let previous: Vec<_> = world
        .get::<Children>(strip)
        .into_iter()
        .flat_map(Children::iter)
        .collect();
    let mut existing: std::collections::HashMap<_, _> = previous
        .iter()
        .filter_map(|&card| Some((world.get::<PageLink>(card)?.location()?.clone(), card)))
        .collect();
    let mut ordered = Vec::with_capacity(cards.len());
    for card in cards {
        let retained = card
            .link
            .location()
            .and_then(|route| existing.remove(route))
            .and_then(|entity| {
                let mut children = world.get::<Children>(entity)?.iter();
                Some((entity, children.next()?, children.next()?))
            });
        let entity = if let Some((entity, cover, copy)) = retained {
            CatalogCover::bind(world, cover, card.cover_hash, card.cover_endpoint);
            let mut labels = world.get::<Children>(copy).into_iter().flat_map(Children::iter);
            let title = labels.next();
            let subtitle = labels.next();
            if let Some(title) = title {
                set_catalog_text(world, title, card.title);
            }
            if let (Some(label), Some(value)) = (subtitle, card.subtitle) {
                set_catalog_text(world, label, value);
            }
            entity
        } else {
            world
                .spawn((card.bundle(border_radius, fallback.clone()), ChildOf(strip)))
                .id()
        };
        ordered.push(entity);
    }
    if previous != ordered {
        let focus_target = world
            .get::<Children>(panel)
            .into_iter()
            .flat_map(Children::iter)
            .find(|&child| world.get::<ui_widget::CollapsibleHeader>(child).is_some())
            .unwrap_or(panel);
        let retained: std::collections::HashSet<_> = ordered.iter().copied().collect();
        for entity in previous.into_iter().filter(|entity| !retained.contains(entity)) {
            ui_widget::focus::leave_subtree(world, entity, focus_target);
            world.despawn(entity);
        }
        world.entity_mut(strip).replace_children(&ordered);
    }
}

pub(super) fn set_catalog_text(world: &mut World, entity: Entity, value: String) {
    if let Some(mut text) = world.get_mut::<Text>(entity)
        && text.0 != value
    {
        text.0 = value;
    }
}

fn catalog_related_card(
    link: PageLink,
    title: String,
    subtitle: Option<String>,
    cover: CatalogCover,
    border_radius: Val,
    fallback: UiSvg,
) -> impl Bundle {
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Ghost);
    classes.add("ordinary-catalog-related-card");
    (
        button,
        hovered,
        tab,
        classes,
        Name::new("catalog_related_card"),
        Node::default(),
        link,
        children![
            (
                cover,
                Pickable::IGNORE,
                ThemeBackgroundColor(tokens::BG_TERTIARY),
                Node {
                    width: Val::Px(44.0),
                    height: Val::Px(44.0),
                    flex_shrink: 0.0,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    overflow: Overflow::clip(),
                    border_radius: BorderRadius::all(border_radius),
                    ..default()
                },
                children![(
                    CatalogCoverFallback,
                    fallback,
                    Pickable::IGNORE,
                    ThemeTextColor(tokens::TEXT_MUTED),
                    Node {
                        width: Val::Px(18.0),
                        height: Val::Px(18.0),
                        ..default()
                    }
                )],
            ),
            (
                Pickable::IGNORE,
                Node {
                    flex_grow: 1.0,
                    min_width: Val::ZERO,
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(2.0),
                    padding: UiRect::horizontal(Val::Px(2.0)),
                    overflow: Overflow::clip(),
                    ..default()
                },
                Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
                    parent.spawn((
                        Text::new(title),
                        TextLayout::no_wrap(),
                        Pickable::IGNORE,
                        ui_widget::ui_text_font(14.0).with_font_weight(FontWeight::SEMIBOLD),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ));
                    if let Some(subtitle) = subtitle {
                        parent.spawn((
                            Text::new(subtitle),
                            TextLayout::no_wrap(),
                            Pickable::IGNORE,
                            ui_widget::ui_text_font(12.0),
                            ThemeTextColor(tokens::TEXT_MUTED),
                        ));
                    }
                })),
            ),
        ],
    )
}

pub(super) fn catalog_title(title: String) -> impl Bundle {
    (
        Text::new(title),
        TextLayout::no_wrap(),
        ClassList::new("ordinary-catalog-title"),
        ui_widget::ui_text_font(20.0).with_font_weight(FontWeight::SEMIBOLD),
        LineHeight::RelativeToFont(1.22),
        Node {
            overflow: Overflow::clip(),
            ..default()
        },
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

pub(super) fn catalog_hero_title(title: String) -> impl Bundle {
    (Text(title), ClassList::new("ordinary-catalog-hero-title"))
}

pub(super) fn catalog_back(i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    (
        Name::new("catalog-back"),
        ds::icon_button_root(i18n.t("library-detail-back"), ButtonKind::Ghost),
        PageLink::back(),
        Node {
            margin: UiRect::left(Val::Px(-8.0)),
            ..default()
        },
        children![(
            icons.chevron_left(),
            TextColor::default(),
            Pickable::IGNORE,
            Node {
                width: Val::Px(20.0),
                height: Val::Px(20.0),
                ..default()
            }
        )],
    )
}

pub(super) fn catalog_scroll_style() -> (Node, ViewportWidthLayout) {
    (
        Node {
            flex_direction: FlexDirection::Column,
            flex_grow: 1.0,
            flex_shrink: 1.0,
            flex_basis: Val::ZERO,
            padding: UiRect::new(Val::Px(16.0), Val::Px(26.0), Val::Px(4.0), Val::ZERO),
            overflow: Overflow {
                x: OverflowAxis::Hidden,
                y: OverflowAxis::Scroll,
            },
            ..default()
        },
        ViewportWidthLayout(|node, width, size| {
            let gutter = crate::ui::layout::ordinary_page_inset(width, size);
            node.padding.left = Val::Px(gutter);
            node.padding.right = Val::Px(gutter + 10.0);
        }),
    )
}

pub(super) fn category_count(i18n: &I18n, count: usize, key: &str) -> String {
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", count as i64);
    i18n.t_args(key, &args)
}

pub(super) fn catalog_track_summary(i18n: &I18n, count: usize, duration_ms: u64) -> String {
    let count = track_count(i18n, count as u64);
    if duration_ms == 0 {
        count
    } else {
        let duration = crate::ui::widget::statistics::format_duration(duration_ms);
        format!("{count} · {duration}")
    }
}

pub(super) fn update_category_count(world: &mut World, root: Entity, count: usize, key: &str) {
    let value = category_count(world.resource::<I18n>(), count, key);
    for entity in crate::ui::catalog_refresh::descendants(world, root) {
        if world
            .get::<crate::ui::catalog_refresh::CatalogCountText>(entity)
            .is_some()
            && let Some(mut text) = world.get_mut::<Text>(entity)
            && text.0 != value
        {
            text.0 = value.clone();
        }
    }
}

pub(crate) fn build(world: &mut World, parent: Entity, _args: &PageArgs) -> Entity {
    let view = MusicView::Personal;
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let page = world
        .spawn((
            Name::new("music-index"),
            ClassList::new("ordinary-music-index"),
            crate::ui::layout::ShellScrollStart,
            crate::ui::layout::ShellScrollEnd(24.0),
            ChildOf(parent),
            Node {
                width: Val::Percent(100.0),
                height: Val::Percent(100.0),
                align_items: AlignItems::Center,
                flex_direction: FlexDirection::Column,
                padding: UiRect::new(Val::Px(16.0), Val::Px(16.0), Val::Px(16.0), Val::Px(24.0)),
                overflow: Overflow {
                    x: OverflowAxis::Hidden,
                    y: OverflowAxis::Scroll,
                },
                ..default()
            },
            ViewportWidthLayout(|node, width, viewport| {
                let gutter = crate::ui::layout::ordinary_page_inset(width, viewport);
                node.padding.left = Val::Px(gutter);
                node.padding.right = Val::Px(gutter);
            }),
            ui_widget::EnhancedScroll,
        ))
        .id();

    let content = world
        .spawn((
            ChildOf(page),
            Node {
                width: Val::Percent(100.0),
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                row_gap: Val::Px(12.0),
                ..default()
            },
            WidthLayout(|node, viewport| {
                node.row_gap = Val::Px(if viewport >= ViewportSize::Medium { 16.0 } else { 12.0 });
            }),
        ))
        .id();
    let (heading, songs) = spawn_card(world, content, R_SONGS, i18n.t(view.title()), &icons, view.args());
    let track_count = world
        .spawn((
            Text::default(),
            ui_widget::ui_text_font(13.0),
            ClassList::new("ordinary-music-category-count"),
            ThemeTextColor(tokens::TEXT_MUTED),
            Pickable::IGNORE,
        ))
        .id();
    world.entity_mut(heading).insert_children(1, &[track_count]);
    let play = world
        .spawn((
            Name::new("music_index_play_all"),
            CatalogPlayAll(page),
            ds::icon_button_root(i18n.t("play-all"), ButtonKind::Secondary),
            Node {
                margin: UiRect::left(Val::Auto),
                display: Display::None,
                ..default()
            },
            children![ds::button_icon(icons.play_filled())],
            bevy::ui_widgets::observe(
                move |_: On<ui_widget::TapActivate>,
                      mut commands: Commands,
                      cache: Option<Res<PlayerStateCache>>,
                      pages: Query<&MusicIndex>| {
                    if let Ok(index) = pages.get(page)
                        && let Some(first) = &index.first
                    {
                        play_personal_tracks(&mut commands, cache.as_deref(), first);
                    }
                },
            ),
        ))
        .id();
    world.entity_mut(heading).add_child(play);
    let split = world
        .spawn((
            ChildOf(content),
            Node {
                column_gap: Val::Px(12.0),
                ..default()
            },
            WidthLayout(|node, viewport| {
                node.column_gap = Val::Px(if viewport >= ViewportSize::Medium { 16.0 } else { 12.0 });
            }),
        ))
        .id();
    let (_, albums) = spawn_card(world, split, R_ALBUMS, i18n.t("nav-albums"), &icons, view.args());
    let (_, artists) = spawn_card(world, split, R_ARTISTS, i18n.t("nav-artists"), &icons, view.args());
    let (_, libraries) = spawn_card(
        world,
        content,
        R_LIBRARY,
        i18n.t("nav-library"),
        &icons,
        PageArgs::new(),
    );
    let (_, playlists) = spawn_card(
        world,
        content,
        R_MUSICLISTS,
        i18n.t("nav-musiclists"),
        &icons,
        PageArgs::new(),
    );
    let library_panel = world.get::<ChildOf>(libraries).unwrap().parent();
    world.spawn((
        ChildOf(library_panel),
        preview::list_row(
            i18n.t("settings-data-audio-cache"),
            ds::button_icon(icons.download()),
            cache::summary(page),
        ),
        PageLink::push(page_location(R_AUDIO_CACHE, PageArgs::new())),
    ));
    let collected = preview::spawn_collected(
        world,
        content,
        i18n.t("songs-title"),
        PageLink::push(page_location(R_COLLECTED, PageArgs::new())),
        &icons,
    );
    world.entity_mut(page).insert(MusicIndex {
        first: None,
        slots: PreviewSlots {
            track_count,
            play,
            collected,
            songs,
            albums,
            artists,
            libraries,
            playlists,
        },
        requests: [PreviewRequest {
            dirty: true,
            running: false,
        }; Section::ALL.len()],
        libraries: None,
    });
    render_library_previews(world, page, libraries, &i18n);
    page
}

fn spawn_card(
    world: &mut World,
    parent: Entity,
    route: &'static str,
    title: String,
    icons: &SvgIconsArc,
    args: PageArgs,
) -> (Entity, Entity) {
    let compact = matches!(route, R_ALBUMS | R_ARTISTS);
    let (card, heading) = spawn_preview_panel(
        world,
        parent,
        title,
        PageLink::push(page_location(route, args)),
        icons,
        compact,
    );
    let preview_classes = match route {
        R_SONGS => "ordinary-music-previews ordinary-music-tiles ordinary-music-songs",
        R_ALBUMS => "ordinary-music-previews ordinary-music-tiles ordinary-music-albums",
        R_MUSICLISTS => "ordinary-music-previews ordinary-music-tiles ordinary-musiclists-preview",
        R_ARTISTS => "ordinary-music-previews ordinary-music-artists",
        _ => "ordinary-music-previews",
    };
    if route == R_SONGS {
        world
            .entity_mut(heading)
            .insert(ClassList::new("ordinary-music-songs-heading"));
    }
    let preview = world
        .spawn((
            ChildOf(card),
            ClassList::new(preview_classes),
            Pickable::IGNORE,
            Node {
                min_width: Val::ZERO,
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(2.0),
                column_gap: Val::Px(6.0),
                ..default()
            },
        ))
        .id();
    (heading, preview)
}

pub(super) fn spawn_preview_panel(
    world: &mut World,
    parent: Entity,
    title: String,
    link: PageLink,
    icons: &SvgIconsArc,
    compact: bool,
) -> (Entity, Entity) {
    let card = world
        .spawn((
            ChildOf(parent),
            Name::new("music_index_category"),
            ClassList::new("ordinary-music-category"),
            Pickable::IGNORE,
            Node {
                flex_basis: if compact { Val::ZERO } else { Val::Auto },
                flex_grow: if compact { 1.0 } else { 0.0 },
                flex_shrink: 0.0,
                min_width: Val::ZERO,
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(4.0),
                ..default()
            },
        ))
        .id();
    preview::spawn_category_hit(world, card, title.clone(), link);
    let heading = world
        .spawn((
            ChildOf(card),
            Name::new("music_category_heading"),
            Pickable::IGNORE,
            Node {
                min_width: Val::ZERO,
                min_height: Val::Px(44.0),
                align_items: AlignItems::Center,
                column_gap: Val::Px(8.0),
                ..default()
            },
            children![
                (
                    Text::new(title),
                    ClassList::new("ordinary-music-category-title"),
                    TextLayout::no_wrap(),
                    ui_widget::text_clip_node(),
                    Pickable::IGNORE
                ),
                (
                    icons.chevron_right(),
                    ClassList::new("music-category-chevron"),
                    icon_size(16.0),
                    ThemeTextColor(tokens::TEXT_MUTED),
                    Pickable::IGNORE
                )
            ],
        ))
        .id();
    (card, heading)
}

fn present(world: &mut World, page: Entity, section: Section, preview: IndexPreview) {
    let Some(mut index) = world.get_mut::<MusicIndex>(page) else {
        return;
    };
    let request = &mut index.requests[section as usize];
    request.running = false;
    if request.dirty {
        return;
    }
    let slots = index.slots;
    let i18n = world.resource::<I18n>().clone();
    let (parent, rows, empty): (Entity, Option<Vec<PreviewRow>>, Option<&str>) = match preview {
        IndexPreview::Collected(data) => {
            let summary = match &data {
                None => i18n.t("music-index-preview-unavailable"),
                Some(data) if data.tracks == 0 => i18n.t("music-index-collected-empty"),
                Some(data) => format!(
                    "{} · {} · {}",
                    track_count(&i18n, data.tracks),
                    category_count(&i18n, data.albums as usize, "catalog-album-count"),
                    category_count(&i18n, data.artists as usize, "catalog-artist-count")
                ),
            };
            slots
                .collected
                .update(world, summary, data.map(|data| data.covers).unwrap_or_default());
            return;
        }
        IndexPreview::Songs(mut tracks) => {
            let first = tracks.as_mut().and_then(|preview| preview.first.take());
            if let Some(mut node) = world.get_mut::<Node>(slots.play) {
                node.display = if first.is_some() { Display::Flex } else { Display::None };
            }
            world.get_mut::<MusicIndex>(page).unwrap().first = first;
            let count = tracks
                .as_ref()
                .filter(|preview| preview.total > 0)
                .map(|preview| track_count(&i18n, preview.total))
                .unwrap_or_default();
            if let Some(mut text) = world.get_mut::<Text>(slots.track_count) {
                text.set_if_neq(Text::new(count));
            }
            let empty = tracks.as_ref().is_some_and(|preview| preview.total == 0);
            let rows = tracks.map(|preview| {
                preview
                    .items
                    .into_iter()
                    .map(|track| {
                        let member = track.selection.as_ref().map(|s| s.member_id);
                        PreviewRow::new(
                            member.map_or_else(|| track.id.to_string(), |id| format!("{}-{id}", track.id)),
                            track.title,
                            Some(track.artist),
                            song_detail::link(&track.id, member),
                            PreviewStyle::Tile(PreviewTile::Song, track.cover_hash),
                        )
                    })
                    .collect()
            });
            (slots.songs, rows, empty.then_some("music-index-songs-empty"))
        }
        IndexPreview::Albums(albums) => {
            let unknown = i18n.t("library-unknown-album");
            let empty = albums.as_ref().is_some_and(|preview| preview.total == 0);
            let rows = albums.map(|preview| {
                preview
                    .items
                    .into_iter()
                    .map(|album| {
                        let album = super::albums::album_card_item(album, &unknown);
                        let link = detail_link(&CardItem::Album(album.clone()));
                        let id = album.catalog.as_ref().map_or_else(
                            || format!("{}\0{}", album.album_name, album.album_artist),
                            |object| object.object_id.clone(),
                        );
                        PreviewRow::new(
                            id,
                            album.name,
                            None,
                            link,
                            PreviewStyle::Tile(PreviewTile::Album, album.cover_hash),
                        )
                    })
                    .collect()
            });
            (slots.albums, rows, empty.then_some("albums-empty-title"))
        }
        IndexPreview::Artists(artists) => {
            let unknown = i18n.t("library-unknown-artist");
            let empty = artists.as_ref().is_some_and(|preview| preview.total == 0);
            let rows = artists.map(|preview| {
                preview
                    .items
                    .into_iter()
                    .map(|artist| {
                        let artist = super::artists::artist_card_item_from_info(artist, &unknown);
                        let link = detail_link(&CardItem::Artist(artist.clone()));
                        let id = artist
                            .catalog
                            .as_ref()
                            .map_or_else(|| artist.artist_name.clone(), |object| object.object_id.clone());
                        PreviewRow::new(
                            id,
                            artist.name,
                            None,
                            link,
                            PreviewStyle::Artist(artist.avatar_cover_hash),
                        )
                    })
                    .collect()
            });
            (slots.artists, rows, empty.then_some("artists-empty-title"))
        }
        IndexPreview::Libraries(libraries) => {
            let rows = libraries.map(|libraries| {
                libraries
                    .into_iter()
                    .map(|library| {
                        let updated = library.private.source.as_ref().is_some_and(index::has_update);
                        let name = crate::ui::display_name::library_display_name(&i18n, &library);
                        let link = PageLink::push(page_location(
                            R_LIBRARY_DETAIL,
                            library_detail_args(&library.meta, None),
                        ));
                        PreviewRow::new(
                            library.meta.id,
                            name,
                            Some(preview_summary(&i18n, library.stats.music_count, updated)),
                            link,
                            if updated {
                                PreviewStyle::Favorite
                            } else if library.private.external.is_some() {
                                PreviewStyle::External
                            } else {
                                PreviewStyle::Library
                            },
                        )
                        .with_update(updated)
                    })
                    .collect()
            });
            if let Some(mut index) = world.get_mut::<MusicIndex>(page) {
                index.libraries = rows;
            }
            render_library_previews(world, page, slots.libraries, &i18n);
            return;
        }
        IndexPreview::Playlists(lists, owner) => {
            let rows = lists.map(|lists| {
                lists
                    .into_iter()
                    .map(|preview| {
                        let list = preview.list;
                        let origin = owner.as_deref().map(|owner| (owner, list.id.as_str()));
                        let name = crate::ui::display_name::musiclist_display_name(&i18n, &list, origin);
                        let link = PageLink::push(page_location(
                            R_MUSICLIST_DETAIL,
                            PageArgs::from([("id", list.id.clone())]),
                        ));
                        PreviewRow::new(
                            list.id,
                            name,
                            Some(preview_summary(&i18n, list.music_count.max(0) as u64, preview.updated)),
                            link,
                            PreviewStyle::Tile(PreviewTile::Playlist, preview.cover),
                        )
                        .with_update(preview.updated)
                    })
                    .collect()
            });
            (slots.playlists, rows, Some("music-index-collections-empty"))
        }
    };
    let message = rows.as_ref().map_or(Some("music-index-preview-unavailable"), |rows| {
        empty.filter(|_| rows.is_empty())
    });
    reconcile_preview(
        world,
        parent,
        rows.unwrap_or_default(),
        message.map(|key| (i18n.t(key), "ordinary-music-preview-empty")),
    );
}

fn preview_summary(i18n: &I18n, count: u64, updated: bool) -> String {
    if updated {
        format!("• {}", i18n.t("music-index-update"))
    } else {
        track_count(i18n, count)
    }
}

fn render_library_previews(world: &mut World, page: Entity, parent: Entity, i18n: &I18n) {
    let Some(index) = world.get::<MusicIndex>(page) else {
        return;
    };
    let mut rows = index.libraries.clone().unwrap_or_default();
    let request = index.requests[Section::Libraries as usize];
    let message = (index.libraries.is_none() && !request.dirty && !request.running)
        .then(|| i18n.t("music-index-preview-unavailable"));
    if message.is_none() {
        rows.push(PreviewRow::new(
            "live-library".into(),
            i18n.t("library-tab-live"),
            None,
            PageLink::push(page_location(R_LIBRARY, PageArgs::from([("view", "live")]))),
            PreviewStyle::Live,
        ));
    }
    reconcile_preview(
        world,
        parent,
        rows,
        message.map(|text| (text, "ordinary-music-preview-empty")),
    );
}

fn detail_link(item: &CardItem) -> PageLink {
    let (route, args) = detail_route_for_card(item);
    PageLink::push(page_location(route, args))
}

fn icon_size(size: f32) -> Node {
    Node {
        width: Val::Px(size),
        height: Val::Px(size),
        flex_shrink: 0.0,
        ..default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        plugin::AsyncTask,
        router_setup::{
            TestNavigationPlugin, push_page_fixture, register_page_fixture, test_support::settle_navigation,
        },
    };
    use bevy::asset::AssetApp;
    use lianyin_share::structs::emit::{MusiclistChangeKind, MusiclistChangedMsg};

    #[test]
    fn music_index_displays_system_catalog_names_in_the_selected_language() {
        use lianyin_share::structs::{
            library::Library,
            music_list::{ListKind, MusicList},
        };

        for (locale, main, liked) in [("en", "Main library", "Liked music"), ("zh-CN", "主库", "喜欢的音乐")] {
            let mut app = App::new();
            app.add_plugins((MinimalPlugins, TestNavigationPlugin, MusicIndexPlugin))
                .init_asset::<bevy_resvg::prelude::SvgAsset>()
                .insert_resource(crate::i18n::build_i18n(locale))
                .add_observer(|_: On<AsyncTask>| {});
            let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
            app.insert_resource(ResSvgIcons { icons });
            register_page_fixture(&mut app, R_MUSIC, build);
            push_page_fixture(app.world_mut(), R_MUSIC, PageArgs::new());
            settle_navigation(&mut app);
            let world = app.world_mut();
            let page = world
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance()
                .unwrap();

            let mut library = Library::empty("main".into());
            library.private.is_default = true;
            library.meta.name = "主库".into();
            present(
                world,
                page,
                Section::Libraries,
                IndexPreview::Libraries(Some(vec![library])),
            );

            let preview = |id: &str| index::PlaylistPreview {
                list: MusicList {
                    id: id.into(),
                    kind: ListKind::Collection,
                    name: "喜欢的音乐".into(),
                    ..Default::default()
                },
                cover: String::new(),
                updated: false,
            };
            present(
                world,
                page,
                Section::Playlists,
                IndexPreview::Playlists(
                    Some(vec![preview("owner:Favorites"), preview("custom")]),
                    Some("owner".into()),
                ),
            );

            let mut texts = world.query::<&Text>();
            let texts = texts.iter(world).map(|text| text.0.as_str()).collect::<Vec<_>>();
            assert!(texts.contains(&main), "missing main library label for {locale}");
            assert_eq!(
                texts.iter().filter(|&&text| text == liked).count(),
                if locale == "en" { 1 } else { 2 }
            );
            assert_eq!(
                texts.iter().filter(|&&text| text == "喜欢的音乐").count(),
                if locale == "en" { 1 } else { 2 }
            );
        }
    }

    #[test]
    fn catalog_scope_position_music_index_refreshes_only_affected_sections() {
        // The real router publishes the mounted page before Update dispatches its reads.
        #[derive(Resource, Default)]
        struct Requests(usize);

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TestNavigationPlugin, MusicIndexPlugin))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<Requests>()
            .add_observer(|_: On<AsyncTask>, mut requests: ResMut<Requests>| requests.0 += 1);
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        register_page_fixture(&mut app, R_MUSIC, build);
        push_page_fixture(app.world_mut(), R_MUSIC, PageArgs::new());
        settle_navigation(&mut app);
        assert_eq!(app.world().resource::<Requests>().0, Section::ALL.len());

        let world = app.world_mut();
        let page = world
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        let library_card = world.get::<MusicIndex>(page).unwrap().slots.libraries;
        let live_list = page_location(R_LIBRARY, PageArgs::from([("view", "live")]));
        assert!(
            world
                .get::<Children>(library_card)
                .into_iter()
                .flat_map(|children| children.iter())
                .filter_map(|child| world.get::<PageLink>(child))
                .any(|link| link.location() == Some(&live_list)),
            "the music index offers the live library even before the catalog answers"
        );
        for section in Section::ALL {
            world.get_mut::<MusicIndex>(page).unwrap().requests[section as usize].running = false;
        }
        world.trigger(crate::ui::ui_event::MusiclistChangedEvent(MusiclistChangedMsg {
            kind: MusiclistChangeKind::Updated,
            musiclist_id: "list".into(),
            musiclist: None,
        }));
        app.update();

        let index = app.world().get::<MusicIndex>(page).unwrap();
        assert_eq!(app.world().resource::<Requests>().0, Section::ALL.len() + 4);
        assert!(index.requests[Section::Albums as usize].running);
        assert!(!index.requests[Section::Libraries as usize].running);
        let links: Vec<_> = crate::ui::catalog_refresh::descendants(app.world_mut(), page)
            .into_iter()
            .filter_map(|child| app.world().get::<PageLink>(child)?.location().cloned())
            .collect();
        assert!(links.contains(&page_location(R_COLLECTED, PageArgs::new())));
        assert!(links.contains(&page_location(R_AUDIO_CACHE, PageArgs::new())));
        assert!(links.contains(&page_location(R_SONGS, PageArgs::new())));
        push_page_fixture(app.world_mut(), R_ALBUMS, MusicView::Collected.args());
        settle_navigation(&mut app);
        let navigation = app.world().resource::<PageNavigationState>();
        let collected = navigation.current().unwrap();
        assert_eq!(collected.route_id, R_COLLECTED);
        assert_eq!(collected.params.raw("view"), Some("albums"));
        assert_eq!(collected.params.raw("scope"), None);
        assert!(crate::router_setup::with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        settle_navigation(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance(),
            Some(page)
        );
    }
}
