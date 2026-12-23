//! Shared, small catalog previews. The parent owns data reads and section state.
use super::icon_size;
use crate::{
    plugin::svg_icon::{ResSvgIcons, SvgIconsArc},
    router_setup::PageLink,
    ui::{
        layout::ordinary_page_inset,
        viewport::{ViewportSize, ViewportWidthLayout},
        widget::catalog_cover::{CatalogCover, CatalogCoverFallback},
    },
};
use bevy::{picking::Pickable, prelude::*, text::LineHeight};
use bevy_flair::prelude::ClassList;
use bevy_resvg::prelude::UiSvg;
use ui_widget::{
    ThemeBackgroundColor, ThemeTextColor,
    design_system::{self as ds, ButtonKind},
    tokens,
};

pub(super) fn preview_button(class: &'static str, title: &str) -> impl Bundle + use<> {
    let (button, hovered, tab, _, accessibility) = ds::icon_button_root(title.to_owned(), ButtonKind::Ghost);
    let mut classes = ClassList::new("button ghost");
    classes.add("ordinary-music-preview");
    classes.add(class);
    (
        button,
        hovered,
        tab,
        classes,
        accessibility,
        Name::new(format!("music_preview:{title}")),
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::ui::view) enum PreviewTile {
    Song,
    Album,
    Playlist,
}

#[derive(Clone, PartialEq, Eq)]
pub(in crate::ui::view) enum PreviewStyle {
    Tile(PreviewTile, String),
    Artist(String),
    Library,
    External,
    Favorite,
    Live,
    Device,
    Link,
}

impl PreviewStyle {
    fn cover(&self) -> Option<&str> {
        match self {
            Self::Tile(_, hash) | Self::Artist(hash) => Some(hash),
            _ => None,
        }
    }

    fn same_layout(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Tile(left, _), Self::Tile(right, _)) => left == right,
            _ => std::mem::discriminant(self) == std::mem::discriminant(other),
        }
    }
}

#[derive(Component, Clone)]
pub(in crate::ui::view) struct PreviewRow {
    key: String,
    title: String,
    summary: Option<String>,
    link: PageLink,
    style: PreviewStyle,
    updated: bool,
}

impl PreviewRow {
    pub(in crate::ui::view) fn new(
        key: String,
        title: String,
        summary: Option<String>,
        link: PageLink,
        style: PreviewStyle,
    ) -> Self {
        Self {
            key,
            title,
            summary,
            link,
            style,
            updated: false,
        }
    }
    pub(super) fn with_update(mut self, updated: bool) -> Self {
        self.updated = updated;
        self
    }

    fn accessible_title(&self) -> String {
        if self.updated
            && let Some(summary) = &self.summary
        {
            return format!("{} · {}", self.title, summary);
        }
        self.title.clone()
    }
}

#[derive(Component)]
enum PreviewPart {
    Title,
    Summary,
}

#[derive(Component)]
struct PreviewMessage;

/// Rebind a small preview by identity, retaining the button, cover and focus.
pub(in crate::ui::view) fn reconcile_preview(
    world: &mut World,
    parent: Entity,
    rows: Vec<PreviewRow>,
    message: Option<(String, &'static str)>,
) {
    let previous: Vec<_> = world
        .get::<Children>(parent)
        .into_iter()
        .flat_map(|children| children.iter())
        .collect();
    let mut existing: std::collections::HashMap<_, _> = previous
        .iter()
        .filter_map(|&entity| world.get::<PreviewRow>(entity).map(|row| (row.key.clone(), entity)))
        .collect();
    let mut order = Vec::with_capacity(rows.len() + usize::from(message.is_some()));
    if let Some((message, class)) = message {
        let label = previous
            .iter()
            .copied()
            .find(|&entity| world.get::<PreviewMessage>(entity).is_some())
            .unwrap_or_else(|| {
                world
                    .spawn((
                        ChildOf(parent),
                        PreviewMessage,
                        Text::default(),
                        ClassList::new(class),
                        ui_widget::ui_text_font(12.0),
                        ThemeTextColor(tokens::TEXT_MUTED),
                        Pickable::IGNORE,
                    ))
                    .id()
            });
        if let Some(mut text) = world.get_mut::<Text>(label) {
            text.set_if_neq(Text::new(message));
        }
        order.push(label);
    }
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    for row in rows {
        let row_entity = existing.remove(&row.key).filter(|&entity| {
            world
                .get::<PreviewRow>(entity)
                .is_some_and(|previous| previous.style.same_layout(&row.style))
        });
        let entity = if let Some(entity) = row_entity {
            update_preview_row(world, entity, row);
            entity
        } else {
            spawn_preview_row(world, parent, row, &icons)
        };
        order.push(entity);
    }
    let retained: std::collections::HashSet<_> = order.iter().copied().collect();
    for entity in previous {
        if !retained.contains(&entity) {
            ui_widget::focus::leave_subtree(world, entity, parent);
            world.despawn(entity);
        }
    }
    if world
        .get::<Children>(parent)
        .is_none_or(|children| children.as_ref() != order.as_slice())
    {
        world.entity_mut(parent).replace_children(&order);
    }
}

fn update_preview_row(world: &mut World, entity: Entity, row: PreviewRow) {
    let Some(previous) = world.get::<PreviewRow>(entity) else {
        return;
    };
    let title_changed = previous.title != row.title;
    let summary_changed = previous.summary != row.summary || previous.updated != row.updated;
    let cover_changed = previous.style.cover() != row.style.cover();
    let link_changed = previous.link.location() != row.link.location();
    if !title_changed && !summary_changed && !cover_changed && !link_changed {
        return;
    }
    if title_changed || summary_changed {
        apply_preview_label(&mut world.entity_mut(entity), &row);
    }
    for child in crate::ui::catalog_refresh::descendants(world, entity) {
        match world.get::<PreviewPart>(child) {
            Some(PreviewPart::Title) if title_changed => {
                if let Some(mut text) = world.get_mut::<Text>(child) {
                    text.0.clone_from(&row.title);
                }
            }
            Some(PreviewPart::Summary) if summary_changed => {
                if let Some(mut text) = world.get_mut::<Text>(child) {
                    text.set_if_neq(Text::new(row.summary.clone().unwrap_or_default()));
                }
                set_preview_display(world, child, row.summary.as_ref().is_some_and(|text| !text.is_empty()));
            }
            _ if cover_changed && world.get::<CatalogCover>(child).is_some() => {
                CatalogCover::bind(world, child, row.style.cover().unwrap_or_default().to_owned(), None);
            }
            _ => {}
        }
    }
    if link_changed {
        world.entity_mut(entity).insert(row.link.clone());
    }
    world.entity_mut(entity).insert(row);
}

fn set_preview_display(world: &mut World, entity: Entity, visible: bool) {
    let display = if visible { Display::Flex } else { Display::None };
    if let Some(mut node) = world.get_mut::<Node>(entity)
        && node.display != display
    {
        node.display = display;
    }
}

fn spawn_preview_row(world: &mut World, parent: Entity, row: PreviewRow, icons: &SvgIconsArc) -> Entity {
    let title = row.title.clone();
    let summary = row.summary.clone();
    let mut node = match &row.style {
        PreviewStyle::Tile(kind, hash) => {
            let icon = if *kind == PreviewTile::Playlist {
                icons.scroll_text()
            } else {
                icons.disc_3()
            };
            spawn_tile(world, parent, *kind, title, summary, hash.clone(), icon)
        }
        PreviewStyle::Artist(hash) => spawn_list_preview(
            world,
            parent,
            title,
            summary,
            (
                ClassList::new("music-artist-avatar"),
                cover(
                    hash.clone(),
                    Node {
                        border_radius: BorderRadius::MAX,
                        ..square(Val::Px(28.0))
                    },
                    icons.users(),
                ),
            ),
        ),
        PreviewStyle::Library | PreviewStyle::Favorite | PreviewStyle::External => spawn_list_preview(
            world,
            parent,
            title,
            summary,
            (
                match row.style {
                    PreviewStyle::Favorite => icons.heart(),
                    PreviewStyle::External => icons.server(),
                    _ => icons.folder(),
                },
                icon_size(18.0),
                Pickable::IGNORE,
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
        ),
        PreviewStyle::Live => spawn_list_preview(world, parent, title, summary, ds::button_icon(icons.radio())),
        PreviewStyle::Device => spawn_device_preview(world, parent, title, summary.unwrap_or_default(), icons),
        PreviewStyle::Link => world.spawn((
            ChildOf(parent),
            preview_button("ordinary-library-overview-link", &title),
            Node::default(),
            children![(
                PreviewPart::Title,
                Text::new(title),
                TextLayout::no_wrap(),
                Pickable::IGNORE
            )],
        )),
    };
    apply_preview_label(&mut node, &row);
    node.insert((row.link.clone(), row)).id()
}

fn apply_preview_label(entity: &mut EntityWorldMut, row: &PreviewRow) {
    if let Some(mut node) = entity.get_mut::<bevy::a11y::AccessibilityNode>() {
        node.set_label(row.accessible_title());
    }
    if let Some(mut classes) = entity.get_mut::<ClassList>() {
        if row.updated {
            classes.add("music-has-update");
        } else {
            classes.remove("music-has-update");
        }
    }
}

/// Resolve squares before the grid measures their captions and hit areas.
fn preview_tile_art(width: f32, viewport: ViewportSize, kind: PreviewTile) -> f32 {
    let wide = viewport >= ViewportSize::Medium;
    let page_width = width - ordinary_page_inset(width, viewport) * 2.0;
    let (panel, columns, max_tile) = match kind {
        PreviewTile::Song if wide => return (width * 0.08).clamp(72.0, 104.0),
        PreviewTile::Playlist if wide => return 64.0,
        PreviewTile::Song => (page_width, 3.0, f32::INFINITY),
        PreviewTile::Playlist => (page_width, 3.0, 108.0),
        PreviewTile::Album if wide => ((page_width - 16.0) / 2.0, 3.0, 128.0),
        PreviewTile::Album if width < 468.0 => return 28.0,
        PreviewTile::Album => (
            (page_width - 12.0) / 2.0,
            if width < 620.0 { 2.0 } else { 3.0 },
            f32::INFINITY,
        ),
    };
    let (padding, gap) = if wide { (40.0, 16.0) } else { (28.0, 6.0) };
    let column = (panel - padding + 12.0 - (columns - 1.0) * gap) / columns;
    (column.min(max_tile) - 12.0).max(0.0)
}

fn preview_tile_cover(kind: PreviewTile) -> ViewportWidthLayout {
    ViewportWidthLayout(match kind {
        PreviewTile::Song => |node, width, viewport| set_preview_cover_size(node, width, viewport, PreviewTile::Song),
        PreviewTile::Album => |node, width, viewport| set_preview_cover_size(node, width, viewport, PreviewTile::Album),
        PreviewTile::Playlist => {
            |node, width, viewport| set_preview_cover_size(node, width, viewport, PreviewTile::Playlist)
        }
    })
}

fn set_preview_cover_size(node: &mut Node, width: f32, viewport: ViewportSize, kind: PreviewTile) {
    let size = px(preview_tile_art(width, viewport, kind));
    node.width = size;
    node.height = size;
}

fn spawn_tile(
    world: &mut World,
    parent: Entity,
    kind: PreviewTile,
    title: String,
    subtitle: Option<String>,
    hash: String,
    icon: UiSvg,
) -> EntityWorldMut<'_> {
    let single_line = subtitle.is_some();
    let mut tile = world.spawn((
        ChildOf(parent),
        preview_button("ordinary-music-preview-tile", &title),
        Node::default(),
        children![
            (cover(hash, square(Val::ZERO), icon), preview_tile_cover(kind)),
            (
                Pickable::IGNORE,
                ClassList::new("ordinary-music-preview-caption"),
                Node {
                    min_width: Val::ZERO,
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(2.0),
                    overflow: Overflow::clip(),
                    ..default()
                },
                Children::spawn(SpawnWith(move |caption: &mut ChildSpawner| {
                    caption.spawn((
                        PreviewPart::Title,
                        Text::new(title),
                        ClassList::new("music-preview-title"),
                        TextLayout::linebreak(if single_line {
                            bevy::text::LineBreak::NoWrap
                        } else {
                            bevy::text::LineBreak::WordOrCharacter
                        }),
                        Node {
                            width: percent(100),
                            max_height: px(if single_line { 20.0 } else { 40.0 }),
                            overflow: Overflow::clip(),
                            ..default()
                        },
                        Pickable::IGNORE,
                        LineHeight::Px(20.0),
                        ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
                    ));
                    let subtitle = subtitle.unwrap_or_default();
                    caption.spawn((
                        PreviewPart::Summary,
                        preview_part_node(!subtitle.is_empty()),
                        Text::new(subtitle),
                        Pickable::IGNORE,
                        TextLayout::no_wrap(),
                        ClassList::new("ordinary-music-preview-subtitle"),
                        ui_widget::ui_text_font(12.0),
                    ));
                })),
            )
        ],
    ));
    if kind == PreviewTile::Album {
        tile.with_child(divider());
    }
    tile
}

pub(super) fn divider() -> impl Bundle {
    (
        Pickable::IGNORE,
        ClassList::new("ordinary-music-preview-divider"),
        Node::default(),
    )
}

fn spawn_device_preview<'w>(
    world: &'w mut World,
    parent: Entity,
    title: String,
    summary: String,
    icons: &SvgIconsArc,
) -> EntityWorldMut<'w> {
    world.spawn((
        ChildOf(parent),
        preview_button("ordinary-library-device-row", &title),
        Node::default(),
        children![
            ds::button_icon(icons.monitor()),
            (
                ClassList::new("ordinary-library-overview-caption"),
                ui_widget::text_clip_node(),
                Pickable::IGNORE,
                children![
                    (
                        PreviewPart::Title,
                        Text::new(title),
                        TextLayout::no_wrap(),
                        Pickable::IGNORE,
                        ui_widget::ui_text_font(14.0),
                    ),
                    (
                        PreviewPart::Summary,
                        preview_part_node(!summary.is_empty()),
                        Text::new(summary),
                        TextLayout::no_wrap(),
                        Pickable::IGNORE,
                        ui_widget::ui_text_font(12.0),
                        ThemeTextColor(tokens::TEXT_MUTED),
                    ),
                ],
            ),
            ds::button_icon(icons.chevron_right()),
        ],
    ))
}

fn spawn_list_preview<'w>(
    world: &'w mut World,
    parent: Entity,
    title: String,
    summary: Option<String>,
    icon: impl Bundle,
) -> EntityWorldMut<'w> {
    let summary = summary.unwrap_or_default();
    let subtitle = (
        PreviewPart::Summary,
        ClassList::new("ordinary-music-preview-subtitle"),
        preview_part_node(!summary.is_empty()),
        Text::new(summary),
        TextLayout::no_wrap(),
        Pickable::IGNORE,
        ui_widget::ui_text_font(12.0),
        ThemeTextColor(tokens::TEXT_MUTED),
    );
    world.spawn((ChildOf(parent), list_row(title, icon, subtitle)))
}

pub(super) fn list_row(title: String, icon: impl Bundle, summary: impl Bundle) -> impl Bundle {
    (
        preview_button("ordinary-music-preview-row", &title),
        Node::default(),
        children![
            icon,
            (
                Pickable::IGNORE,
                ui_widget::flex_text_clip_node(),
                children![(
                    PreviewPart::Title,
                    Text::new(title),
                    Pickable::IGNORE,
                    TextLayout::no_wrap(),
                    ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
                )],
            ),
            summary,
            divider(),
        ],
    )
}

fn preview_part_node(visible: bool) -> Node {
    Node {
        display: if visible { Display::Flex } else { Display::None },
        ..default()
    }
}

pub(super) fn square(width: Val) -> Node {
    Node {
        width,
        aspect_ratio: Some(1.0),
        flex_shrink: 0.0,
        border_radius: BorderRadius::all(Val::Px(8.0)),
        overflow: Overflow::clip(),
        align_items: AlignItems::Center,
        justify_content: JustifyContent::Center,
        ..default()
    }
}

pub(super) fn cover(hash: String, node: Node, icon: UiSvg) -> impl Bundle {
    (
        node,
        Pickable::IGNORE,
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        CatalogCover::new(hash, None),
        children![(
            icon,
            icon_size(20.0),
            Pickable::IGNORE,
            ThemeTextColor(tokens::TEXT_MUTED),
            CatalogCoverFallback,
        )],
    )
}

#[derive(Clone, Copy)]
pub(super) struct CollectedCard {
    summary: Entity,
    covers: [Entity; 3],
}

impl CollectedCard {
    pub(super) fn update(self, world: &mut World, summary: String, covers: Vec<String>) {
        super::set_catalog_text(world, self.summary, summary);
        let mut hashes = covers.into_iter();
        for (i, entity) in self.covers.into_iter().enumerate() {
            let hash = hashes.next().unwrap_or_default();
            set_preview_display(world, entity, i == 0 || !hash.is_empty());
            CatalogCover::bind(world, entity, hash, None);
        }
    }
}

pub(super) fn spawn_collected(
    world: &mut World,
    parent: Entity,
    title: String,
    link: PageLink,
    icons: &SvgIconsArc,
) -> CollectedCard {
    let card = world
        .spawn((
            ChildOf(parent),
            Name::new("music_index_category"),
            ClassList::new("ordinary-music-category music-collected"),
            Node::default(),
            Pickable::IGNORE,
        ))
        .id();
    spawn_category_hit(world, card, title.clone(), link);
    let stack = world
        .spawn((
            ChildOf(card),
            Node {
                flex_shrink: 0.0,
                ..default()
            },
            Pickable::IGNORE,
        ))
        .id();
    let covers = std::array::from_fn(|i| {
        world
            .spawn((
                ChildOf(stack),
                ClassList::new("music-collected-art"),
                cover(
                    String::new(),
                    Node {
                        display: if i == 0 { Display::Flex } else { Display::None },
                        ..square(px(44))
                    },
                    icons.disc_3(),
                ),
            ))
            .id()
    });
    let caption = world
        .spawn((
            ChildOf(card),
            ClassList::new("music-collected-caption"),
            Node::default(),
            Pickable::IGNORE,
        ))
        .id();
    world.spawn((
        ChildOf(caption),
        Text::new(title),
        ClassList::new("ordinary-music-category-title"),
        Pickable::IGNORE,
    ));
    let summary = world
        .spawn((
            ChildOf(caption),
            Text::default(),
            ClassList::new("music-collected-summary"),
            Pickable::IGNORE,
        ))
        .id();
    world.spawn((
        ChildOf(card),
        icons.chevron_right(),
        icon_size(16.0),
        ThemeTextColor(tokens::TEXT_MUTED),
        Pickable::IGNORE,
    ));
    CollectedCard { summary, covers }
}

pub(super) fn spawn_category_hit(world: &mut World, card: Entity, title: String, link: PageLink) {
    let (button, hovered, tab, _, accessibility) = ds::icon_button_root(title, ButtonKind::Ghost);
    world.spawn((
        ChildOf(card),
        button,
        hovered,
        tab,
        accessibility,
        Node::default(),
        ClassList::new("button ghost ordinary-music-category-hit"),
        link,
    ));
}
