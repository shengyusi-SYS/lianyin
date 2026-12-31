//! Current remote source: retain ordinary cards and their live action owners.
use super::*;
use crate::plugin::svg_icon::SvgIconsArc;
use crate::ui::view::musiclists::card::patch_musiclist_card;
use crate::ui::{view::browse_refresh, widget::empty_state};

#[derive(Component, PartialEq, Eq)]
struct RemoteCard {
    endpoint_id: String,
    display_name: String,
    musiclist_id: String,
    name: String,
}

#[derive(Component)]
struct RemoteActionButton {
    owner: Entity,
    action: RemoteMusiclistCardAction,
}
#[derive(Component)]
struct RemoteDetailButton(Entity);

fn run_card_action(
    ev: On<TapActivate>,
    buttons: Query<&RemoteActionButton>,
    cards: Query<&RemoteCard>,
    mut action_state: ResMut<RemoteMusiclistCardActionState>,
    i18n: Res<crate::i18n::I18n>,
    mut commands: Commands,
) {
    let Ok(button) = buttons.get(ev.entity) else { return };
    let Ok(card) = cards.get(button.owner) else { return };
    let key = RemoteMusiclistCardActionKey {
        endpoint_id: card.endpoint_id.clone(),
        musiclist_id: card.musiclist_id.clone(),
        action: button.action,
    };
    if !try_begin_remote_musiclist_card_action(&mut action_state, key.clone()) {
        return;
    }
    commands.entity(ev.entity).insert(InteractionDisabled);
    commands.trigger(remote_musiclist_card_action_task(
        card.endpoint_id.clone(),
        card.musiclist_id.clone(),
        button.action == RemoteMusiclistCardAction::Favorite,
        ev.entity,
        key,
        i18n.clone(),
    ));
}

fn open_detail(
    ev: On<TapActivate>,
    buttons: Query<&RemoteDetailButton>,
    cards: Query<&RemoteCard>,
    mut commands: Commands,
) {
    let Ok(button) = buttons.get(ev.entity) else { return };
    let Ok(card) = cards.get(button.0) else { return };
    commands.trigger(OpenMusiclistDetailDialog {
        target: MusiclistDetailDialogTarget::Remote {
            endpoint_id: card.endpoint_id.clone(),
            display_name: card.display_name.clone(),
            musiclist_id: card.musiclist_id.clone(),
            musiclist_name: card.name.clone(),
            loaded_detail: None,
        },
    });
}

pub(super) fn update(
    world: &mut World,
    content: Entity,
    endpoint_id: &str,
    display_name: &str,
    lists: &[MusicListDisplayMeta],
    i18n: &crate::i18n::I18n,
    icons: SvgIconsArc,
    mobile: bool,
) {
    if lists.is_empty() {
        let mut args = FluentArgs::new();
        args.set("name", display_name);
        let caption = i18n.t_args("musiclist-no-remote", &args);
        if let Some(panel) = empty_state::current(world, content) {
            browse_refresh::patch_remote_empty_caption(world, panel, caption);
        } else {
            let unread = world
                .get::<ChildOf>(content)
                .is_some_and(|parent| world.get::<browse_refresh::RefreshOwner>(parent.parent()).is_some());
            let label = browse_refresh::remote_empty_caption(
                browse_refresh::BrowseKind::Musiclists,
                endpoint_id.to_owned(),
                caption,
                i18n,
                unread,
            );
            let panel = world.spawn(empty_state::catalog_status(label, None)).id();
            empty_state::show(world, content, panel);
        }
        return;
    }
    let grid = super::super::retained_cards::grid(world, content, mobile);
    let mut old = ui_widget::retained::by_key(world, grid, |card: &RemoteCard| card.musiclist_id.clone());
    let mut order = Vec::with_capacity(lists.len());
    for list in lists {
        let body = musiclist_card_display_data_with_remote_context(
            list,
            Some(RemoteCoverContext {
                endpoint_id: endpoint_id.to_owned(),
                remote_library_id: list.music_list.id.clone(),
            }),
            i18n,
        );
        let data = RemoteCard {
            endpoint_id: endpoint_id.to_owned(),
            display_name: display_name.to_owned(),
            musiclist_id: body.musiclist_id.clone(),
            name: body.name.clone(),
        };
        let row = if let Some(row) = old.remove(&body.musiclist_id) {
            if world.get::<RemoteCard>(row) != Some(&data) {
                world.entity_mut(row).insert(data);
            }
            let card = world.get::<Children>(row).and_then(|children| {
                children
                    .iter()
                    .find(|child| world.get::<RemoteMusiclistCardTarget>(*child).is_some())
            });
            if let Some(card) = card {
                patch_musiclist_card(world, card, &body);
            }
            row
        } else {
            let row = world
                .spawn((
                    ChildOf(grid),
                    data,
                    bevy::ui::Node {
                        flex_direction: bevy::ui::FlexDirection::Column,
                        width: bevy::ui::Val::Percent(100.0),
                        row_gap: bevy::ui::Val::Px(4.0),
                        column_gap: bevy::ui::Val::Px(4.0),
                        ..Default::default()
                    },
                ))
                .id();
            world.spawn((
                ChildOf(row),
                remote_musiclist_card_bundle(body, endpoint_id.to_owned(), mobile, icons.clone()),
            ));
            let controls = world
                .spawn((
                    ChildOf(row),
                    MusiclistCardControl,
                    bevy::ui::Node {
                        align_items: bevy::ui::AlignItems::Center,
                        row_gap: bevy::ui::Val::Px(6.0),
                        column_gap: bevy::ui::Val::Px(6.0),
                        min_height: bevy::ui::Val::Px(42.0),
                        padding: bevy::ui::UiRect::horizontal(bevy::ui::Val::Px(2.0)),
                        ..Default::default()
                    },
                ))
                .id();
            let actions = world
                .spawn((
                    ChildOf(controls),
                    bevy::ui::Node {
                        align_items: bevy::ui::AlignItems::Center,
                        row_gap: bevy::ui::Val::Px(6.0),
                        column_gap: bevy::ui::Val::Px(6.0),
                        ..Default::default()
                    },
                ))
                .id();
            for action in [RemoteMusiclistCardAction::Favorite, RemoteMusiclistCardAction::Clone] {
                let (icon, label) = if action == RemoteMusiclistCardAction::Favorite {
                    (icons.heart(), "musiclist-favorite")
                } else {
                    (icons.copy(), "musiclist-clone")
                };
                world.spawn((
                    ChildOf(actions),
                    RemoteActionButton { owner: row, action },
                    ui_widget::design_system::icon_button_bundle(
                        i18n.t(label),
                        icon,
                        ui_widget::design_system::ButtonKind::Ghost,
                    ),
                    bevy::ui_widgets::observe(run_card_action),
                ));
            }
            let detail = world
                .spawn((
                    ChildOf(controls),
                    Node {
                        display: Display::Flex,
                        margin: UiRect::left(Val::Auto),
                        ..default()
                    },
                ))
                .id();
            world.spawn((
                ChildOf(detail),
                RemoteDetailButton(row),
                ui_widget::design_system::icon_button_bundle(
                    i18n.t("musiclist-detail"),
                    icons.more(),
                    ui_widget::design_system::ButtonKind::Ghost,
                ),
                bevy::ui_widgets::observe(open_detail),
            ));
            row
        };
        order.push(row);
    }
    ui_widget::retained::sync(world, grid, &order, grid);
}
