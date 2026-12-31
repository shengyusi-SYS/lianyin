use bevy::{ecs::world::CommandQueue, picking::Pickable, prelude::*, text::FontWeight, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use ui_widget::design_system::{ButtonKind, labelled_button};
use ui_widget::{EnhancedScroll, TapActivate, ThemeBackgroundColor, ThemeTextColor, tokens};
use uuid::Uuid;

use super::{super::music::preview_albums, HomeContentLoadStatus, album_preview};
use crate::{
    i18n::I18n,
    invoke_sender::InvokeSender,
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::{
        catalog_refresh,
        ui_event::WarningEvent,
        widget::{
            catalog_cover::{CatalogCover, CatalogCoverCrop, CatalogCoverFallback},
            pooled_card_grid::AlbumCardItem,
        },
    },
};

const GROUP_SIZE: u32 = 6;

#[derive(Component)]
pub(super) struct HomeAlbums;

#[derive(Component)]
pub(super) struct HomeAlbumsLoad {
    pub(super) token: Uuid,
    pub(super) generation: u64,
    pub(super) status: HomeContentLoadStatus,
    pub(super) offset: u32,
    presented: Option<Shelf>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct ShelfAlbum {
    pub(super) release: AlbumCardItem,
    year: u16,
}

impl ShelfAlbum {
    pub(super) fn byline(&self) -> String {
        match (self.release.artist.as_str(), self.year) {
            (artist, 0) => artist.to_owned(),
            ("", year) => year.to_string(),
            (artist, year) => format!("{artist} · {year}"),
        }
    }
}

#[derive(PartialEq, Eq)]
struct Shelf {
    albums: Vec<ShelfAlbum>,
    next: Option<u32>,
}

pub(super) fn shelf(i18n: &I18n, token: Uuid, generation: u64) -> impl Bundle + use<> {
    (
        HomeAlbums,
        HomeAlbumsLoad {
            token,
            generation,
            status: HomeContentLoadStatus::Loading,
            offset: 0,
            presented: None,
        },
        Name::new("home_album_shelf"),
        ClassList::new("ordinary-home-albums"),
        Node {
            width: Val::Percent(100.0),
            min_width: Val::ZERO,
            flex_shrink: 0.0,
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(4.0),
            ..default()
        },
        children![(
            Text::new(i18n.t("loading")),
            ui_widget::ui_text_font(14.0),
            ThemeTextColor(tokens::TEXT_MUTED),
        )],
    )
}

pub(super) fn load_albums(token: Uuid, generation: u64, offset: u32) -> AsyncTask {
    AsyncTask::spawn(move |sender| query_albums(sender, token, generation, offset, true))
}

pub(super) fn refresh_shelf(world: &mut World, page: Entity) {
    let Some(owner) = catalog_refresh::descendants(world, page)
        .into_iter()
        .find(|&entity| world.get::<HomeAlbumsLoad>(entity).is_some())
    else {
        return;
    };
    let Some(token) = catalog_refresh::begin(world, page) else {
        return;
    };
    let mut state = world.get_mut::<HomeAlbumsLoad>(owner).unwrap();
    state.generation += 1;
    let (shelf_token, generation, offset) = (state.token, state.generation, state.offset);
    world.commands().trigger(catalog_refresh::spawn(token, move |sender| {
        query_albums(sender, shelf_token, generation, offset, false)
    }));
}

async fn query_albums(
    sender: InvokeSender,
    token: Uuid,
    generation: u64,
    offset: u32,
    report_error: bool,
) -> anyhow::Result<CommandQueue> {
    let mut offset = offset;
    let mut result = preview_albums(&sender, offset, GROUP_SIZE).await;
    if let Ok(page) = &mut result
        && offset > 0
        && page.next.is_none()
    {
        let missing = GROUP_SIZE - page.items.len() as u32;
        if missing == 0 {
            page.next = Some(0);
        } else if let Ok(mut first) = preview_albums(&sender, 0, missing).await {
            if let Some(start) = page.items.first() {
                // A catalog refresh can leave fewer covered albums than one group.
                first.next = first.next.filter(|&next| next < offset);
                if let Some(overlap) = first.items.iter().position(|item| item.object_id == start.object_id) {
                    first.items.truncate(overlap);
                }
            } else {
                offset = 0;
            }
            page.next = first.next;
            page.items.extend(first.items);
        } else {
            page.next = Some(0);
        }
    }
    let mut commands = CommandQueue::default();
    commands.push(move |world: &mut World| {
        let mut owners = world.query::<(Entity, &mut HomeAlbumsLoad)>();
        let Some((owner, mut state)) = owners
            .iter_mut(world)
            .find(|(_, state)| state.token == token && state.generation == generation)
        else {
            return;
        };
        let page = match result {
            Ok(page) => page,
            Err(error) => {
                warn!(%error, "home album query failed");
                if matches!(
                    state.status,
                    HomeContentLoadStatus::Ready | HomeContentLoadStatus::Stale
                ) {
                    state.status = HomeContentLoadStatus::Stale;
                    if report_error {
                        world.trigger(WarningEvent {
                            i18n_key: "home-albums-load-failed".into(),
                            args: default(),
                        });
                    }
                    return;
                }
                state.status = HomeContentLoadStatus::Error;
                let i18n = world.resource::<I18n>();
                let retry = i18n.t("home-albums-retry");
                world
                    .entity_mut(owner)
                    .despawn_children()
                    .with_child((labelled_button(retry, ButtonKind::Secondary, None), step(owner, 0)));
                return;
            }
        };
        let unknown = world.resource::<I18n>().t("library-unknown-album");
        let data = Shelf {
            next: page.next,
            albums: page
                .items
                .into_iter()
                .map(|album| ShelfAlbum {
                    year: album.year,
                    release: super::super::albums::album_card_item(album, &unknown, ""),
                })
                .collect(),
        };
        let Some(mut state) = world.get_mut::<HomeAlbumsLoad>(owner) else {
            return;
        };
        state.status = HomeContentLoadStatus::Ready;
        state.offset = offset;
        if state.presented.as_ref() == Some(&data) {
            return;
        }
        render(world, owner, &data);
        if let Some(mut state) = world.get_mut::<HomeAlbumsLoad>(owner) {
            state.presented = Some(data);
        }
    });
    Ok(commands)
}

fn render(world: &mut World, owner: Entity, data: &Shelf) {
    let display = if data.albums.is_empty() {
        Display::None
    } else {
        Display::Flex
    };
    if let Some(mut node) = world.get_mut::<Node>(owner)
        && node.display != display
    {
        node.display = display;
    }
    world.entity_mut(owner).despawn_children();
    let i18n = world.resource::<I18n>().clone();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    match data.albums.as_slice() {
        [] => {}
        [album] if data.next.is_none() => {
            world
                .entity_mut(owner)
                .with_child(feature(album.clone(), &i18n, &icons));
        }
        albums => {
            world.entity_mut(owner).with_children(|shelf| {
                let mut header = shelf.spawn((
                    ClassList::new("ordinary-home-album-header"),
                    Node {
                        min_height: Val::Px(36.0),
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::SpaceBetween,
                        ..default()
                    },
                ));
                header.with_child((
                    Text::new(i18n.t("nav-albums")),
                    ui_widget::ui_text_font(18.0).with_font_weight(FontWeight::SEMIBOLD),
                    bevy::text::LineHeight::RelativeToFont(1.4),
                    ThemeTextColor(tokens::TEXT_PRIMARY),
                ));
                if let Some(next) = data.next {
                    header.with_child((
                        Name::new("home_next_albums"),
                        labelled_button(i18n.t("home-albums-next"), ButtonKind::Ghost, Some(icons.refresh_cw())),
                        step(owner, next),
                    ));
                }
                shelf
                    .spawn((
                        Node {
                            width: Val::Percent(100.0),
                            max_width: Val::Px(188. * albums.len() as f32),
                            min_width: Val::ZERO,
                            padding: UiRect::vertical(Val::Px(4.0)),
                            overflow: Overflow::scroll_x(),
                            ..default()
                        },
                        ClassList::new("ordinary-home-album-rail"),
                        EnhancedScroll,
                        ui_widget::RevealFocusedChild,
                    ))
                    .with_children(|rows| {
                        for album in albums {
                            rows.spawn(tile(album.clone(), &icons));
                        }
                    });
            });
        }
    }
}

fn step(owner: Entity, offset: u32) -> impl Bundle {
    observe(
        move |_: On<TapActivate>, mut states: Query<&mut HomeAlbumsLoad>, mut commands: Commands| {
            if let Ok(mut state) = states.get_mut(owner) {
                state.offset = offset;
                state.generation = state.generation.wrapping_add(1);
                commands.trigger(load_albums(state.token, state.generation, offset));
            }
        },
    )
}

pub(super) fn album_art(album: &AlbumCardItem, icons: &SvgIconsArc, node: Node) -> impl Bundle + use<> {
    (
        Node {
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            flex_shrink: 0.0,
            border_radius: BorderRadius::all(Val::Px(8.0)),
            overflow: Overflow::clip(),
            ..node
        },
        ThemeBackgroundColor(tokens::BG_TERTIARY),
        CatalogCover::new(
            album.cover_hash.clone(),
            album
                .catalog
                .as_ref()
                .and_then(|reference| reference.scope.endpoint_id.clone()),
        ),
        Pickable::IGNORE,
        children![(
            icons.disc_3(),
            Node {
                width: Val::Px(24.0),
                height: Val::Px(24.0),
                ..default()
            },
            CatalogCoverFallback,
            ThemeTextColor(tokens::TEXT_MUTED),
            Pickable::IGNORE,
        )],
    )
}

fn tile(album: ShelfAlbum, icons: &SvgIconsArc) -> impl Bundle + use<> {
    let (button, hover, tab, mut classes) = ui_widget::design_system::button_root(ButtonKind::Ghost);
    classes.add("ordinary-home-album-tile");
    (
        button,
        hover,
        tab,
        classes,
        Node {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Stretch,
            justify_content: JustifyContent::Start,
            flex_shrink: 0.0,
            row_gap: Val::Px(8.0),
            padding: UiRect::bottom(Val::Px(2.0)),
            border_radius: BorderRadius::all(Val::Px(8.0)),
            overflow: Overflow::clip(),
            ..default()
        },
        children![
            (
                album_art(
                    &album.release,
                    icons,
                    Node {
                        width: Val::Percent(100.0),
                        aspect_ratio: Some(1.),
                        ..default()
                    }
                ),
                Name::new("home-album-art"),
                ClassList::new("ordinary-home-album-cover"),
                CatalogCoverCrop::default(),
            ),
            (
                Node {
                    min_width: Val::ZERO,
                    overflow: Overflow::clip_x(),
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(2.0),
                    padding: UiRect::horizontal(Val::Px(2.0)),
                    ..default()
                },
                children![
                    (
                        Text::new(album.release.name.clone()),
                        ClassList::new("home-album-name"),
                        TextLayout::no_wrap(),
                        ui_widget::ui_text_font(13.0).with_font_weight(FontWeight::SEMIBOLD),
                        bevy::text::LineHeight::RelativeToFont(1.45),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ),
                    (
                        Text::new(album.release.artist.clone()),
                        TextLayout::no_wrap(),
                        ui_widget::ui_text_font(12.0),
                        bevy::text::LineHeight::RelativeToFont(1.5),
                        ThemeTextColor(tokens::TEXT_MUTED)
                    ),
                ],
            ),
        ],
        album_preview::open(album),
    )
}

fn feature(album: ShelfAlbum, i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    (
        Node {
            column_gap: Val::Px(16.0),
            align_items: AlignItems::Center,
            padding: UiRect::all(Val::Px(16.0)),
            border_radius: BorderRadius::all(Val::Px(12.0)),
            ..default()
        },
        ThemeBackgroundColor(tokens::BG_CARD),
        children![
            (
                Node {
                    flex_basis: Val::ZERO,
                    flex_grow: 1.0,
                    min_width: Val::ZERO,
                    flex_direction: FlexDirection::Column,
                    align_items: AlignItems::Start,
                    row_gap: Val::Px(6.0),
                    ..default()
                },
                children![
                    (
                        Text::new(i18n.t("nav-albums")),
                        ui_widget::ui_text_font(12.0).with_font_weight(FontWeight::MEDIUM),
                        ThemeTextColor(tokens::TEXT_MUTED)
                    ),
                    (
                        Text::new(album.release.name.clone()),
                        ui_widget::ui_text_font(26.0).with_font_weight(FontWeight::SEMIBOLD)
                    ),
                    (
                        Text::new(album.byline()),
                        ui_widget::ui_text_font(12.0),
                        ThemeTextColor(tokens::TEXT_MUTED)
                    ),
                    (
                        ui_widget::design_system::touch_button(
                            i18n.t("home-view-album"),
                            ButtonKind::Secondary,
                            Some(icons.chevron_right())
                        ),
                        album_preview::open(album.clone())
                    ),
                ],
            ),
            album_art(
                &album.release,
                icons,
                Node {
                    width: Val::Vw(30.0),
                    min_width: Val::Px(92.0),
                    max_width: Val::Px(176.0),
                    aspect_ratio: Some(1.0),
                    ..default()
                }
            ),
        ],
    )
}
