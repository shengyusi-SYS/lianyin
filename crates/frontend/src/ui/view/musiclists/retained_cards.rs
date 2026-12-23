//! Current-Tab ordinary cards. Nodes own action data; refreshes patch only values
//! and membership. The existing loader generations still own result acceptance.
use super::card::{
    FavoriteCardAction, MusiclistCardControl, MusiclistCardDisplayData, favorite_card_action,
    navigable_musiclist_card_bundle, patch_musiclist_card,
};
use super::{FavoriteMusiclistManualSyncUiState, musiclist_grid};
use crate::ui::view::musiclist_detail_dialog::{MusiclistDetailDialogTarget, OpenMusiclistDetailDialog};
use crate::{i18n::I18n, plugin::svg_icon::SvgIconsArc};
use bevy::{prelude::*, ui::InteractionDisabled};
use lianyin_share::structs::invoke::FavoritedMusiclistInfo;
use std::collections::HashMap;
use ui_widget::{TapActivate, ThemeTextColor, controls::toast::ShowToast, tokens};

#[derive(Component, PartialEq, Eq)]
struct PageCard {
    id: String,
    name: String,
    favorited: bool,
}
#[derive(Component)]
struct PageGrid;
#[derive(Component)]
struct FavoriteEmpty;
#[derive(Component)]
struct OriginText;
#[derive(Component)]
struct DetailButton(Entity);
#[derive(Component)]
struct SyncButton(Entity);
#[derive(Component, PartialEq, Eq)]
struct Actions {
    action: Option<FavoriteCardAction>,
    caption: Option<String>,
}
struct CardData {
    body: MusiclistCardDisplayData,
    origin: Option<String>,
    source_label: crate::ui::source_label::SourceLabel,
    actions: Actions,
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
    let data = data
        .into_iter()
        .map(|body| CardData {
            body,
            origin: None,
            source_label: Default::default(),
            actions: Actions {
                action: None,
                caption: None,
            },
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
        let empty = world.get::<Children>(content).and_then(|children| {
            children
                .iter()
                .find(|child| world.get::<FavoriteEmpty>(*child).is_some())
        });
        let caption = i18n.t("musiclist-empty");
        if let Some(empty) = empty {
            let text = world
                .get::<Children>(empty)
                .and_then(|children| children.iter().find(|child| world.get::<Text>(*child).is_some()));
            if let Some(text) = text {
                if let Some(mut current) = world.get_mut::<Text>(text) {
                    if current.0 != caption {
                        current.0 = caption;
                    }
                }
            }
        } else {
            world.entity_mut(content).despawn_children();
            world.spawn((
                ChildOf(content),
                FavoriteEmpty,
                Node {
                    flex_direction: FlexDirection::Column,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    padding: UiRect::vertical(Val::Px(64.0)),
                    row_gap: Val::Px(16.0),
                    column_gap: Val::Px(16.0),
                    ..default()
                },
                children![
                    (
                        icons.heart(),
                        Node {
                            width: Val::Px(56.0),
                            height: Val::Px(56.0),
                            ..default()
                        },
                        ThemeTextColor(tokens::TEXT_MUTED)
                    ),
                    (
                        Text::new(caption),
                        TextFont {
                            font_size: bevy::text::FontSize::Px(14.0),
                            ..default()
                        },
                        ThemeTextColor(tokens::TEXT_MUTED)
                    ),
                ],
            ));
        }
        return;
    }
    let data = favorites
        .iter()
        .map(|favorite| {
            let action = favorite_card_action(&favorite.sync_meta);
            let caption = match action {
                Some(FavoriteCardAction::SourceDeleted) => Some(i18n.t("musiclist-favorite-source-deleted")),
                _ => None,
            };
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("name", favorite.source.origin_display_name.clone());
            let busy = world
                .get_resource::<FavoriteMusiclistManualSyncUiState>()
                .is_some_and(|state| state.in_flight.contains(&favorite.meta.music_list.id));
            CardData {
                body: super::loaders::favorited_musiclist_card_display_data(favorite, i18n),
                origin: Some(i18n.t_args("musiclist-from-source", &args)),
                source_label: {
                    let mut placeholder = fluent_bundle::FluentArgs::new();
                    placeholder.set("name", "{source}");
                    let template = i18n.t_args("musiclist-from-source", &placeholder);
                    let (prefix, suffix) = template.split_once("{source}").unwrap_or(("", ""));
                    crate::ui::source_label::SourceLabel::source(&favorite.source)
                        .prefix(prefix.into())
                        .suffix(suffix.into())
                },
                actions: Actions { action, caption },
                busy,
            }
        })
        .collect();
    update_cards(world, content, data, icons, mobile);
}

fn grid(world: &mut World, content: Entity, mobile: bool) -> Option<Entity> {
    let viewport = world
        .get::<Children>(content)
        .and_then(|children| children.iter().find(|child| world.get::<PageGrid>(*child).is_some()));
    Some(viewport.unwrap_or_else(|| {
        world.entity_mut(content).despawn_children();
        world.spawn((ChildOf(content), PageGrid, musiclist_grid(mobile))).id()
    }))
}
fn update_cards(world: &mut World, content: Entity, data: Vec<CardData>, icons: SvgIconsArc, mobile: bool) {
    let Some(grid) = grid(world, content, mobile) else {
        return;
    };
    let old_order: Vec<_> = world
        .get::<Children>(grid)
        .into_iter()
        .flat_map(|children| children.iter())
        .collect();
    let mut old: HashMap<_, _> = old_order
        .iter()
        .filter_map(|entity| world.get::<PageCard>(*entity).map(|card| (card.id.clone(), *entity)))
        .collect();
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
                if world.get::<OriginText>(child).is_some() {
                    if data.origin.is_some() {
                        let origin = data.source_label.text(world);
                        if world.get::<crate::ui::source_label::SourceLabel>(child) != Some(&data.source_label) {
                            world.entity_mut(child).insert(data.source_label.clone());
                        }
                        if let Some(mut text) = world.get_mut::<Text>(child) {
                            if text.0 != origin {
                                text.0 = origin;
                            }
                        }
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
                    data.source_label.clone(),
                    Text::new(origin.clone()),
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
            update_actions(world, controls, entity, &data, &icons);
            entity
        };
        order.push(entity);
    }
    for (_, entity) in old {
        world.despawn(entity);
    }
    if old_order != order {
        world.entity_mut(grid).replace_children(&order);
    }
}
fn update_actions(world: &mut World, controls: Entity, owner: Entity, data: &CardData, icons: &SvgIconsArc) {
    if world.get::<Actions>(controls) != Some(&data.actions) {
        world.entity_mut(controls).despawn_children();
        match data.actions.action {
            Some(FavoriteCardAction::Refreshable) => {
                world.spawn((
                    ChildOf(controls),
                    SyncButton(owner),
                    ui_widget::design_system::icon_button_root(
                        world.resource::<I18n>().t("musiclist-sync"),
                        ui_widget::design_system::ButtonKind::Ghost,
                    ),
                    children![ui_widget::design_system::button_icon(icons.refresh_cw())],
                    bevy::ui_widgets::observe(sync_favorite),
                ));
            }
            Some(FavoriteCardAction::SourceDeleted) => {
                world.spawn((
                    ChildOf(controls),
                    icons.info(),
                    Node {
                        width: Val::Px(14.0),
                        height: Val::Px(14.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED),
                ));
                world.spawn((
                    ChildOf(controls),
                    Text::new(data.actions.caption.clone().unwrap_or_default()),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(10.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED),
                ));
            }
            None => {}
        }
        let detail_parent = if data.origin.is_some() {
            world
                .spawn((
                    ChildOf(controls),
                    Node {
                        display: Display::Flex,
                        margin: UiRect::left(Val::Auto),
                        ..default()
                    },
                ))
                .id()
        } else {
            controls
        };
        world.spawn((
            ChildOf(detail_parent),
            DetailButton(owner),
            Name::new("musiclist_card_more"),
            ui_widget::design_system::icon_button_root(
                world.resource::<I18n>().t("musiclist-detail"),
                ui_widget::design_system::ButtonKind::Ghost,
            ),
            Node::default(),
            children![ui_widget::design_system::button_icon(icons.more())],
            bevy::ui_widgets::observe(open_detail),
        ));
        world.entity_mut(controls).insert(Actions {
            action: data.actions.action,
            caption: data.actions.caption.clone(),
        });
    }
    let buttons: Vec<_> = world
        .get::<Children>(controls)
        .into_iter()
        .flat_map(|children| children.iter())
        .filter(|child| world.get::<SyncButton>(*child).is_some())
        .collect();
    for button in buttons {
        if world.get::<InteractionDisabled>(button).is_some() != data.busy {
            if data.busy {
                world.entity_mut(button).insert(InteractionDisabled);
            } else {
                world.entity_mut(button).remove::<InteractionDisabled>();
            }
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
