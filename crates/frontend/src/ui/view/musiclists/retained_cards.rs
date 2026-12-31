//! Current-Tab ordinary cards. Nodes own action data; refreshes patch only values
//! and membership. The existing loader generations still own result acceptance.
use super::card::{
    FavoriteCardAction, MusiclistCardControl, MusiclistCardDisplayData, favorite_card_action,
    navigable_musiclist_card_bundle, patch_musiclist_card,
};
use super::{FavoriteMusiclistManualSyncUiState, musiclist_grid};
use crate::ui::view::musiclist_detail_dialog::{MusiclistDetailDialogTarget, OpenMusiclistDetailDialog};
use crate::ui::{
    source_label::SourceLabel,
    widget::{card_grid::CardGrid, empty_state},
};
use crate::{i18n::I18n, plugin::svg_icon::SvgIconsArc};
use bevy::{prelude::*, ui::InteractionDisabled};
use lianyin_share::structs::invoke::FavoritedMusiclistInfo;
use ui_widget::{TapActivate, ThemeTextColor, controls::toast::ShowToast, design_system as ds, retained, tokens};

#[derive(Component, PartialEq, Eq)]
struct PageCard {
    id: String,
    name: String,
    favorited: bool,
}
#[derive(Component)]
struct OriginText;
#[derive(Component)]
struct DetailButton(Entity);
#[derive(Component)]
struct SyncButton(Entity);
#[derive(Component, PartialEq, Eq)]
struct Actions(Option<FavoriteCardAction>);
struct CardData {
    body: MusiclistCardDisplayData,
    origin: Option<SourceLabel>,
    action: Option<FavoriteCardAction>,
    busy: bool,
}

fn open_detail(ev: On<TapActivate>, buttons: Query<&DetailButton>, cards: Query<&PageCard>, mut commands: Commands) {
    let Ok(button) = buttons.get(ev.entity) else {
        return;
    };
    let Ok(card) = cards.get(button.0) else {
        return;
    };
    let target = if card.favorited {
        MusiclistDetailDialogTarget::Favorited {
            musiclist_id: card.id.clone(),
            musiclist_name: card.name.clone(),
        }
    } else {
        MusiclistDetailDialogTarget::Local {
            musiclist_id: card.id.clone(),
            musiclist_name: card.name.clone(),
        }
    };
    commands.trigger(OpenMusiclistDetailDialog { target });
}
fn sync_favorite(
    ev: On<TapActivate>,
    buttons: Query<&SyncButton>,
    cards: Query<&PageCard>,
    mut state: ResMut<FavoriteMusiclistManualSyncUiState>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let Ok(button) = buttons.get(ev.entity) else {
        return;
    };
    let Ok(card) = cards.get(button.0) else {
        return;
    };
    if !state.in_flight.insert(card.id.clone()) {
        commands.trigger(ShowToast::warning(i18n.t("musiclist-sync-already-syncing")).duration_ms(4000));
        return;
    }
    commands.entity(ev.entity).insert(InteractionDisabled);
    commands.trigger(super::loaders::sync_favorited_musiclist_card_task(
        card.id.clone(),
        i18n.clone(),
    ));
}

pub(super) fn update_local_cards(
    world: &mut World,
    content: Entity,
    data: Vec<MusiclistCardDisplayData>,
    icons: SvgIconsArc,
    mobile: bool,
) {
    if data.is_empty() {
        empty_state::show_message(world, content, "musiclist-empty-local", None);
        return;
    }
    let data = data
        .into_iter()
        .map(|body| CardData {
            body,
            origin: None,
            action: None,
            busy: false,
        })
        .collect();
    update_cards(world, content, data, icons, mobile);
}
pub(super) fn update_favorited_cards(
    world: &mut World,
    content: Entity,
    favorites: &[FavoritedMusiclistInfo],
    icons: SvgIconsArc,
    mobile: bool,
    i18n: &I18n,
) {
    if favorites.is_empty() {
        empty_state::show_message(world, content, "musiclist-empty", None);
        return;
    }
    let mut placeholder = fluent_bundle::FluentArgs::new();
    placeholder.set("name", "{source}");
    let template = i18n.t_args("musiclist-from-source", &placeholder);
    let (prefix, suffix) = template.split_once("{source}").unwrap_or(("", ""));
    let data = favorites
        .iter()
        .map(|favorite| {
            let busy = world
                .get_resource::<FavoriteMusiclistManualSyncUiState>()
                .is_some_and(|state| state.in_flight.contains(&favorite.meta.music_list.id));
            CardData {
                body: super::loaders::favorited_musiclist_card_display_data(favorite, i18n),
                origin: Some(
                    SourceLabel::source(&favorite.source)
                        .prefix(prefix.into())
                        .suffix(suffix.into()),
                ),
                action: favorite_card_action(&favorite.sync_meta),
                busy,
            }
        })
        .collect();
    update_cards(world, content, data, icons, mobile);
}

pub(super) fn grid(world: &mut World, content: Entity, mobile: bool) -> Entity {
    let mounted = retained::rows::<CardGrid>(world, content)
        .next()
        .map(|(entity, _)| entity);
    mounted.unwrap_or_else(|| {
        let grid = world.spawn(musiclist_grid(mobile)).id();
        retained::sync(world, content, &[grid], content);
        grid
    })
}

fn update_cards(world: &mut World, content: Entity, data: Vec<CardData>, icons: SvgIconsArc, mobile: bool) {
    let grid = grid(world, content, mobile);
    let mut old = retained::by_key(world, grid, |card: &PageCard| card.id.clone());
    let mut order = Vec::with_capacity(data.len());
    for data in data {
        let page = PageCard {
            id: data.body.musiclist_id.clone(),
            name: data.body.name.clone(),
            favorited: data.origin.is_some(),
        };
        let entity = if let Some(entity) = old.remove(&page.id) {
            if world.get::<PageCard>(entity) != Some(&page) {
                world.entity_mut(entity).insert(page);
            }
            let children: Vec<_> = world
                .get::<Children>(entity)
                .into_iter()
                .flat_map(|children| children.iter())
                .collect();
            for child in children {
                if world.get::<super::card::MusiclistCardTarget>(child).is_some() {
                    patch_musiclist_card(world, child, &data.body);
                }
                if world.get::<OriginText>(child).is_some()
                    && let Some(source) = &data.origin
                    && world.get::<SourceLabel>(child) != Some(source)
                {
                    let text = source.text(world);
                    world.entity_mut(child).insert(source.clone());
                    if let Some(mut current) = world.get_mut::<Text>(child) {
                        current.set_if_neq(Text::new(text));
                    }
                }
                if world.get::<MusiclistCardControl>(child).is_some() {
                    update_actions(world, child, entity, &data, &icons);
                }
            }
            entity
        } else {
            let entity = world
                .spawn((
                    page,
                    ChildOf(grid),
                    Node {
                        flex_direction: FlexDirection::Column,
                        width: Val::Percent(100.0),
                        row_gap: Val::Px(4.0),
                        column_gap: Val::Px(4.0),
                        ..default()
                    },
                ))
                .id();
            world.spawn((
                ChildOf(entity),
                navigable_musiclist_card_bundle(
                    data.body.clone(),
                    mobile,
                    icons.clone(),
                    data.origin.as_ref().map(|_| icons.heart()),
                ),
            ));
            if let Some(origin) = &data.origin {
                world.spawn((
                    ChildOf(entity),
                    OriginText,
                    origin.clone(),
                    Text::new(origin.text(world)),
                    (
                        Node {
                            padding: UiRect::horizontal(Val::Px(2.0)),
                            ..default()
                        },
                        TextFont {
                            font_size: bevy::text::FontSize::Px(10.0),
                            ..default()
                        },
                    ),
                    ThemeTextColor(tokens::TEXT_MUTED),
                ));
            }
            let controls = world
                .spawn((
                    ChildOf(entity),
                    MusiclistCardControl,
                    if data.origin.is_some() {
                        Node {
                            align_items: AlignItems::Center,
                            column_gap: Val::Px(6.0),
                            min_height: Val::Px(44.0),
                            padding: UiRect::horizontal(Val::Px(2.0)),
                            ..default()
                        }
                    } else {
                        Node {
                            position_type: PositionType::Absolute,
                            right: Val::Px(-4.0),
                            bottom: Val::ZERO,
                            ..default()
                        }
                    },
                ))
                .id();
            if data.origin.is_none() {
                world
                    .entity_mut(entity)
                    .insert(bevy_flair::prelude::ClassList::new("ordinary-local-musiclist"));
            }
            world.spawn((
                ChildOf(controls),
                DetailButton(entity),
                Name::new("musiclist_card_more"),
                Node {
                    margin: UiRect::left(if data.origin.is_some() { Val::Auto } else { Val::ZERO }),
                    ..default()
                },
                ds::icon_button_bundle(
                    world.resource::<I18n>().t("musiclist-detail"),
                    icons.more(),
                    ds::ButtonKind::Ghost,
                ),
                bevy::ui_widgets::observe(open_detail),
            ));
            update_actions(world, controls, entity, &data, &icons);
            entity
        };
        order.push(entity);
    }
    retained::sync(world, grid, &order, grid);
}
fn update_actions(world: &mut World, controls: Entity, owner: Entity, data: &CardData, icons: &SvgIconsArc) {
    if world.get::<Actions>(controls).and_then(|current| current.0) != data.action {
        let Some((detail, _)) = retained::rows::<DetailButton>(world, controls).next() else {
            return;
        };
        let mut order = Vec::with_capacity(3);
        match data.action {
            Some(FavoriteCardAction::Refreshable) => {
                order.push(
                    world
                        .spawn((
                            SyncButton(owner),
                            ds::icon_button_bundle(
                                world.resource::<I18n>().t("musiclist-sync"),
                                icons.refresh_cw(),
                                ds::ButtonKind::Ghost,
                            ),
                            bevy::ui_widgets::observe(sync_favorite),
                        ))
                        .id(),
                );
            }
            Some(FavoriteCardAction::SourceDeleted) => {
                order.push(
                    world
                        .spawn((
                            icons.info(),
                            Node {
                                width: px(14),
                                height: px(14),
                                ..default()
                            },
                            ThemeTextColor(tokens::TEXT_MUTED),
                        ))
                        .id(),
                );
                order.push(
                    world
                        .spawn((
                            Text::new(world.resource::<I18n>().t("musiclist-favorite-source-deleted")),
                            ui_widget::ui_text_font(10.0),
                            ThemeTextColor(tokens::TEXT_MUTED),
                        ))
                        .id(),
                );
            }
            None => {}
        }
        order.push(detail);
        retained::sync(world, controls, &order, detail);
        world.entity_mut(controls).insert(Actions(data.action));
    }
    if data.action == Some(FavoriteCardAction::Refreshable) {
        let button = retained::rows::<SyncButton>(world, controls)
            .next()
            .map(|(entity, _)| entity);
        if let Some(button) = button {
            ds::set_disabled(world, button, data.busy);
        }
    }
}

#[cfg(test)]
#[path = "retained_cards_tests.rs"]
mod tests;

pub(super) fn settle_sync(world: &mut World, id: &str) {
    let buttons: Vec<_> = world
        .query::<(Entity, &SyncButton)>()
        .iter(world)
        .filter_map(|(entity, button)| {
            world
                .get::<PageCard>(button.0)
                .filter(|card| card.id == id)
                .map(|_| entity)
        })
        .collect();
    for button in buttons {
        world.entity_mut(button).remove::<InteractionDisabled>();
    }
}
