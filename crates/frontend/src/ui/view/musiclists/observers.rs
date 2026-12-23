//! 歌单页面的所有 Observer

#[cfg(test)]
#[path = "open_tests.rs"]
mod open_tests;
#[path = "remote_cards.rs"]
mod remote_cards;

use std::collections::{HashMap, HashSet};

use crate::router_setup::*;
use crate::ui::viewport::ViewportSize;
use bevy::{
    ecs::world::CommandQueue,
    picking::events::{PointerClick, PointerPress, PointerRelease},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::Activate,
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::emit::{FavoriteContentUpdateKind, MusiclistChangeKind};
use lianyin_share::structs::invoke::{
    CancelMusiclistImportDraftInvoke, CloneRemoteMusiclistInvoke, CreateMusiclistImportDraftInvoke,
    CreateMusiclistImportDraftReturn, CreateMusiclistInvoke, FavoriteRemoteMusiclistInvoke, InvokeSenderTrait,
};
use lianyin_share::structs::musiclist_display::MusicListDisplayMeta;
use lianyin_share::structs::sharing::SharedContentType;
use ui_widget::{
    TapActivate, ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, controls::toast::ShowToast, tokens,
};

use crate::{
    plugin::{
        AsyncTask,
        back_navigation::PrivateBackReadiness,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    router_setup::R_MUSICLIST_DETAIL,
    ui::{
        popup::PopupLayer,
        ui_event::{FavoritedContentChanged, MusiclistChangedEvent, RemoteSharedMusiclistsChanged, WarningEvent},
        view::content_actions::{
            MusiclistImportPathSelected, ReportMusiclistImportActionFailed, musiclist_import_origin_is_current,
        },
        view::musiclist_detail_dialog::{
            MusiclistDetailDialogTarget, OpenMusiclistDetailDialog, dialog_field_with_hint, remote_clone_notice,
        },
        widget::pooled_card_grid::RemoteCoverContext,
    },
};

use super::{
    MusiclistImportState, MusiclistTabBar, MusiclistTabContent, OpenCreateMusiclistDialog, OpenMusiclistImportDialog,
    RemoteMusiclistTabData,
    card::{
        MusiclistCardControl, MusiclistCardTarget, RemoteMusiclistCardTarget,
        musiclist_card_display_data_with_remote_context, remote_musiclist_card_bundle,
    },
    loaders::{load_favorited_musiclists_task, load_local_musiclists_task},
    musiclist_grid,
};

pub(super) fn remote_musiclist_tab_cache_entries(
    payload: &[lianyin_share::structs::emit::RemoteEndpointContent<
        Vec<lianyin_share::structs::musiclist_display::MusicListDisplayMeta>,
    >],
) -> Vec<(
    String,
    String,
    Vec<lianyin_share::structs::musiclist_display::MusicListDisplayMeta>,
)> {
    payload
        .iter()
        .map(|content| {
            (
                content.endpoint_id.clone(),
                content.display_name.clone(),
                content.items.clone(),
            )
        })
        .collect()
}

#[derive(Component)]
struct CreateMusiclistNameInput;

#[derive(Component)]
struct CreateMusiclistDescriptionInput;

#[derive(Component)]
struct CreateMusiclistNoteInput;

#[derive(Component)]
pub(super) struct CreateMusiclistDialogOverlay;

#[derive(Resource, Default)]
pub(super) struct CreateMusiclistDialogState {
    open: bool,
    submitting: bool,
}

#[derive(Event)]
pub(super) struct DismissCreateMusiclistDialog;

fn warning_event(key: &str) -> WarningEvent {
    WarningEvent {
        i18n_key: key.to_string(),
        args: HashMap::new(),
    }
}

fn create_musiclist_submit_payload(
    name: Option<&str>,
    description: Option<&str>,
    note: Option<&str>,
) -> Result<CreateMusiclistInvoke, lianyin_share::user_text::UserTextValidationError> {
    Ok(CreateMusiclistInvoke {
        name: lianyin_share::user_text::normalize_required_name(name.unwrap_or_default())?,
        description: lianyin_share::user_text::normalize_description(description.unwrap_or_default())?,
        note: lianyin_share::user_text::normalize_note(note.unwrap_or_default())?,
    })
}

fn finish_create_musiclist_success(world: &mut World, musiclist_name: String) {
    {
        let mut state = world.resource_mut::<CreateMusiclistDialogState>();
        state.submitting = false;
    }

    let i18n = world.resource::<crate::i18n::I18n>();
    let mut args = FluentArgs::new();
    args.set("name", musiclist_name);
    let message = i18n.t_args("musiclist-create-success", &args);

    world.commands().trigger(DismissCreateMusiclistDialog);
    world.commands().trigger(ShowToast::success(message).duration_ms(5000));
}

fn finish_create_musiclist_failure(world: &mut World, submit_button: Entity) {
    {
        let mut state = world.resource_mut::<CreateMusiclistDialogState>();
        state.submitting = false;
    }
    if let Ok(mut entity) = world.get_entity_mut(submit_button) {
        entity.remove::<InteractionDisabled>();
    }
    world.commands().trigger(warning_event("musiclist-create-failed"));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum RemoteMusiclistCardAction {
    Favorite,
    Clone,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct RemoteMusiclistCardActionKey {
    endpoint_id: String,
    musiclist_id: String,
    action: RemoteMusiclistCardAction,
}

#[derive(Resource, Default)]
pub(super) struct RemoteMusiclistCardActionState {
    in_flight: HashSet<RemoteMusiclistCardActionKey>,
}

fn try_begin_remote_musiclist_card_action(
    action_state: &mut RemoteMusiclistCardActionState,
    key: RemoteMusiclistCardActionKey,
) -> bool {
    action_state.in_flight.insert(key)
}

fn finish_remote_musiclist_card_action(world: &mut World, button_entity: Entity, key: &RemoteMusiclistCardActionKey) {
    if let Some(mut action_state) = world.get_resource_mut::<RemoteMusiclistCardActionState>() {
        action_state.in_flight.remove(key);
    }
    if let Ok(mut entity) = world.get_entity_mut(button_entity) {
        entity.remove::<InteractionDisabled>();
    }
}

fn apply_remote_musiclist_card_clone_completion(
    world: &mut World,
    button_entity: Entity,
    key: &RemoteMusiclistCardActionKey,
    i18n: &crate::i18n::I18n,
    complete: bool,
) {
    finish_remote_musiclist_card_action(world, button_entity, key);
    world.commands().trigger(remote_clone_notice(i18n, complete));
}

fn remote_musiclist_card_action_task(
    endpoint_id: String,
    musiclist_id: String,
    favorite: bool,
    button_entity: Entity,
    action_key: RemoteMusiclistCardActionKey,
    i18n: crate::i18n::I18n,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = if favorite {
            ivk.favorite_remote_musiclist(FavoriteRemoteMusiclistInvoke {
                endpoint_id,
                musiclist_id,
            })
            .await
            .map(Some)
        } else {
            ivk.clone_remote_musiclist(CloneRemoteMusiclistInvoke {
                endpoint_id,
                musiclist_id,
            })
            .await
            .map(|_| None)
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if favorite {
                finish_remote_musiclist_card_action(world, button_entity, &action_key);
                match result {
                    Ok(created) => {
                        if let Some(created) = created {
                            crate::ui::widget::catalog_update_dialog::present_initial_update(
                                world,
                                created.initial_update,
                            );
                        }
                        world
                            .commands()
                            .trigger(ShowToast::success(i18n.t("musiclist-favorite-success")).duration_ms(4000));
                    }
                    Err(error) => {
                        tracing::warn!(error = %error, "Failed to run remote musiclist card action");
                        world
                            .commands()
                            .trigger(ShowToast::warning(i18n.t("musiclist-favorite-failed")).duration_ms(5000));
                    }
                }
            } else {
                if let Err(error) = &result {
                    tracing::warn!(error = %error, "Failed to run remote musiclist card action");
                }
                apply_remote_musiclist_card_clone_completion(world, button_entity, &action_key, &i18n, result.is_ok());
            }
        });
        Ok(cq)
    })
}

pub(super) fn on_musiclist_card_click(
    ev: On<TapActivate>,
    cards: Query<&MusiclistCardTarget>,
    mut router: PageNavigator,
) {
    let Ok(target) = cards.get(ev.entity) else {
        return;
    };

    let params = PageArgs::from([("id", target.0.as_str())]);
    if let Err(error) = router.push(page_location(R_MUSICLIST_DETAIL, params)) {
        tracing::warn!(musiclist_id = %target.0, error = %error, "Failed to navigate to musiclist detail");
    }
}

pub(super) fn on_remote_musiclist_card_click(
    ev: On<TapActivate>,
    cards: Query<&RemoteMusiclistCardTarget>,
    mut navigator: PageNavigator,
) {
    let Ok(target) = cards.get(ev.entity) else { return };
    if navigator.has_pending() {
        return;
    }
    let params = PageArgs::from([
        ("id", target.musiclist_id.as_str()),
        ("endpoint_id", target.endpoint_id.as_str()),
    ]);
    if let Err(error) = navigator.push(page_location(R_MUSICLIST_DETAIL, params)) {
        warn!(%error, "Failed to open remote musiclist detail");
    }
}

pub(super) fn block_musiclist_card_control_press(
    mut ev: On<PointerPress>,
    controls: Query<(), With<MusiclistCardControl>>,
) {
    if controls.contains(ev.entity) {
        ev.propagate(false);
    }
}

pub(super) fn block_musiclist_card_control_click(
    mut ev: On<PointerClick>,
    controls: Query<(), With<MusiclistCardControl>>,
) {
    if controls.contains(ev.entity) {
        ev.propagate(false);
    }
}

pub(super) fn block_musiclist_card_control_release(
    mut ev: On<PointerRelease>,
    controls: Query<(), With<MusiclistCardControl>>,
) {
    if controls.contains(ev.entity) {
        ev.propagate(false);
    }
}

pub(super) fn dismiss_create_dialog(
    _ev: On<DismissCreateMusiclistDialog>,
    mut commands: Commands,
    mut dialog_state: ResMut<CreateMusiclistDialogState>,
    overlays: Query<Entity, With<CreateMusiclistDialogOverlay>>,
) {
    dialog_state.open = false;
    dialog_state.submitting = false;

    for entity in &overlays {
        commands.entity(entity).despawn();
    }
}

pub(super) fn resolve_create_musiclist_private_back_with_query(
    world: &World,
    overlays: &mut QueryState<Entity, With<CreateMusiclistDialogOverlay>>,
) -> PrivateBackReadiness {
    let Some(state) = world.get_resource::<CreateMusiclistDialogState>() else {
        return PrivateBackReadiness::Absent;
    };
    let open = state.open;
    let submitting = state.submitting;
    if submitting {
        return PrivateBackReadiness::Block;
    }

    let overlay_exists = overlays.iter(world).next().is_some();
    match (open, overlay_exists) {
        (true, true) | (false, true) => PrivateBackReadiness::Dismiss,
        (true, false) => PrivateBackReadiness::Block,
        (false, false) => PrivateBackReadiness::Absent,
    }
}

pub(super) fn trigger_create_musiclist_private_back(world: &mut World) {
    world.commands().trigger(DismissCreateMusiclistDialog);
}

pub(super) fn on_import_file_selected(ev: On<MusiclistImportPathSelected>, mut commands: Commands) {
    commands.trigger(create_musiclist_import_draft_task(ev.path.clone(), ev.origin));
}

fn create_musiclist_import_draft_task(
    file_path: String,
    origin: crate::ui::view::content_actions::ContentActionOrigin,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        match ivk
            .create_musiclist_import_draft(CreateMusiclistImportDraftInvoke { file_path })
            .await
        {
            Ok(result) => {
                cq.push(move |world: &mut World| {
                    if !musiclist_import_origin_is_current(world, origin) {
                        if let CreateMusiclistImportDraftReturn::Ready {
                            draft_musiclist_id: musiclist_id,
                            ..
                        } = result
                        {
                            world.commands().trigger(AsyncTask::spawn(async move |ivk| {
                                ivk.cancel_musiclist_import_draft(CancelMusiclistImportDraftInvoke { musiclist_id })
                                    .await?;
                                Ok(CommandQueue::default())
                            }));
                        }
                        return;
                    }
                    let mut state = world.resource_mut::<MusiclistImportState>();
                    state.pending_draft = Some(result);
                    state.action_origin = Some(origin);
                    world.commands().trigger(OpenMusiclistImportDialog);
                });
            }
            Err(_) => {
                tracing::warn!("Failed to create musiclist import draft");
                cq.push(move |world: &mut World| {
                    if !musiclist_import_origin_is_current(world, origin) {
                        return;
                    }
                    let mut state = world.resource_mut::<MusiclistImportState>();
                    state.pending_draft = None;
                    state.action_origin = None;
                    world.commands().trigger(ReportMusiclistImportActionFailed(origin));
                });
            }
        }
        Ok(cq)
    })
}

/// 打开新建歌单弹窗
pub(super) fn open_create_dialog(
    _ev: On<OpenCreateMusiclistDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
    create_overlays: Query<Entity, With<CreateMusiclistDialogOverlay>>,
    mut dialog_state: ResMut<CreateMusiclistDialogState>,
) {
    if dialog_state.open || dialog_state.submitting || !create_overlays.is_empty() {
        return;
    }

    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let title = i18n.t("musiclist-new");
    let field_name = i18n.t("musiclist-field-name");
    let name_placeholder = i18n.t("musiclist-name-placeholder");
    let field_desc = i18n.t("musiclist-field-description");
    let desc_placeholder = i18n.t("musiclist-description-placeholder");
    let field_note = i18n.t("musiclist-field-note");
    let note_placeholder = i18n.t("musiclist-note-placeholder");
    let desc_hint = i18n.t("musiclist-description-public-hint");
    let note_hint = i18n.t("musiclist-note-private-hint");
    let cover_label = i18n.t("musiclist-cover");
    let select_image_label = i18n.t("musiclist-select-image");
    let cancel_label = i18n.t("cancel");
    let create_label = i18n.t("create");
    let close_icon = icons.icons.x();
    let icons_c = icons.icons.clone();

    dialog_state.open = true;

    let (root, _, slots) = ui_widget::spawn_dialog_slots(&mut commands, popup_layer, 480.0);
    commands
        .entity(root)
        .insert((
            Name::new("CreateMusiclistDialogOverlay"),
            CreateMusiclistDialogOverlay,
            ui_widget::ManagedDialogClose,
        ))
        .observe(
            |_: On<ui_widget::RequestDialogClose>, mut commands: Commands, state: Res<CreateMusiclistDialogState>| {
                if !state.submitting {
                    commands.trigger(DismissCreateMusiclistDialog);
                }
            },
        );
    commands
        .entity(slots.header)
        .insert(ui_widget::design_system::dialog_heading(
            title,
            i18n.t("close"),
            close_icon,
        ));
    commands.entity(slots.body).insert(children![
        ui_widget::dialog_field(
            field_name.as_str(),
            (
                CreateMusiclistNameInput,
                ui_widget::dialog_input(ui_widget::TextInputProps {
                    placeholder: name_placeholder,
                    ..crate::ui::widget::user_text_input::required_name()
                })
            ),
        ),
        dialog_field_with_hint(
            field_desc,
            desc_hint,
            (
                CreateMusiclistDescriptionInput,
                ui_widget::dialog_input(ui_widget::TextInputProps {
                    placeholder: desc_placeholder,
                    min_rows: Some(3),
                    ..crate::ui::widget::user_text_input::description()
                }),
            ),
        ),
        dialog_field_with_hint(
            field_note,
            note_hint,
            (
                CreateMusiclistNoteInput,
                ui_widget::dialog_input(ui_widget::TextInputProps {
                    placeholder: note_placeholder,
                    min_rows: Some(3),
                    ..crate::ui::widget::user_text_input::note()
                }),
            ),
        ),
        (
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(6.0),
                column_gap: Val::Px(6.0),
                ..default()
            },
            children![
                (
                    Text::new(cover_label),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        weight: bevy::text::FontWeight::SEMIBOLD,
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_SECONDARY),
                ),
                (
                    Node {
                        align_items: AlignItems::Center,
                        row_gap: Val::Px(12.0),
                        column_gap: Val::Px(12.0),
                        ..default()
                    },
                    children![
                        (
                            Node {
                                display: Display::Flex,
                                width: Val::Px(64.0),
                                height: Val::Px(64.0),
                                border_radius: BorderRadius::all(Val::Px(8.0)),
                                border: UiRect::all(Val::Px(1.0)),
                                justify_content: JustifyContent::Center,
                                align_items: AlignItems::Center,
                                flex_shrink: 0.0,
                                ..Default::default()
                            },
                            ThemeBackgroundColor(tokens::BG_TERTIARY),
                            ThemeBorderColor(tokens::BORDER),
                            children![(
                                icons_c.heart(),
                                Node {
                                    width: Val::Px(24.0),
                                    height: Val::Px(24.0),
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_SECONDARY),
                            )],
                        ),
                        ui_widget::design_system::labelled_button(
                            (select_image_label).into(),
                            ui_widget::design_system::ButtonKind::Secondary,
                            None
                        ),
                    ],
                ),
            ],
        ),
    ]);
    commands.entity(slots.footer).insert(children![
        (
            ui_widget::design_system::labelled_button(
                (cancel_label).into(),
                ui_widget::design_system::ButtonKind::Secondary,
                None
            ),
            bevy::ui_widgets::observe(
                |_ev: On<Activate>, mut commands: Commands, dialog_state: Res<CreateMusiclistDialogState>| {
                    if dialog_state.submitting {
                        return;
                    }
                    commands.trigger(DismissCreateMusiclistDialog);
                },
            )
        ),
        (
            ui_widget::design_system::labelled_button(
                (create_label).into(),
                ui_widget::design_system::ButtonKind::Primary,
                None
            ),
            bevy::ui_widgets::observe(
                move |ev: On<Activate>,
                      mut commands: Commands,
                      mut dialog_state: ResMut<CreateMusiclistDialogState>,
                      name_inputs: Query<&ui_widget::TextInputValue, With<CreateMusiclistNameInput>>,
                      desc_inputs: Query<&ui_widget::TextInputValue, With<CreateMusiclistDescriptionInput>>,
                      note_inputs: Query<&ui_widget::TextInputValue, With<CreateMusiclistNoteInput>>,
                      i18n: Res<crate::i18n::I18n>| {
                    if dialog_state.submitting {
                        return;
                    }

                    let payload = create_musiclist_submit_payload(
                        name_inputs.iter().next().map(|input| input.0.as_str()),
                        desc_inputs.iter().next().map(|input| input.0.as_str()),
                        note_inputs.iter().next().map(|input| input.0.as_str()),
                    );
                    let payload = match payload {
                        Ok(payload) => payload,
                        Err(_) => {
                            crate::ui::widget::user_text_input::show_invalid_warning(&mut commands, &i18n);
                            return;
                        }
                    };

                    dialog_state.submitting = true;

                    commands.entity(ev.entity).insert(InteractionDisabled);

                    let submit_button = ev.entity;
                    commands.trigger(AsyncTask::spawn(async move |ivk| {
                        let mut cq = CommandQueue::default();
                        match ivk.create_musiclist(payload).await {
                            Ok(result) => {
                                cq.push(move |world: &mut World| {
                                    finish_create_musiclist_success(world, result.musiclist.name.clone());
                                });
                            }
                            Err(error) => {
                                tracing::warn!(error = %error, "Failed to create musiclist");
                                cq.push(move |world: &mut World| {
                                    finish_create_musiclist_failure(world, submit_button);
                                });
                            }
                        }
                        Ok(cq)
                    }));
                },
            )
        ),
    ]);
}

// ─── 远程歌单更新 Observer ─────────────────────────────────────────────────

fn active_remote_musiclist_endpoint(
    data: &RemoteMusiclistTabData,
    import_state: &MusiclistImportState,
) -> Option<String> {
    import_state
        .active_tab
        .checked_sub(2)
        .and_then(|remote_index| data.tabs.get(remote_index))
        .map(|(endpoint_id, _, _)| endpoint_id.clone())
}

fn reconcile_remote_musiclist_active_tab(
    data: &RemoteMusiclistTabData,
    import_state: &mut MusiclistImportState,
    previous_active_endpoint: Option<&str>,
) -> bool {
    let tab_count = data.tabs.len() + 2;
    let active_index = if let Some(endpoint_id) = previous_active_endpoint {
        data.tabs
            .iter()
            .position(|(candidate, _, _)| candidate == endpoint_id)
            .map(|remote_index| remote_index + 2)
            .unwrap_or(0)
    } else {
        import_state.active_tab.min(tab_count.saturating_sub(1))
    };
    let active_remote_disappeared = previous_active_endpoint.is_some() && active_index == 0;
    import_state.active_tab = active_index;
    active_remote_disappeared
}

fn sync_remote_musiclist_tab_bar(
    commands: &mut Commands,
    tab_bar_entity: Entity,
    i18n: &crate::i18n::I18n,
    data: &RemoteMusiclistTabData,
    active_index: usize,
) {
    let mut tab_labels = vec![i18n.t("library-tab-local"), i18n.t("musiclist-tab-favorites")];
    tab_labels.extend(data.tabs.iter().map(|(_, display_name, _)| display_name.clone()));
    commands.queue(move |world: &mut World| {
        if world.get_entity(tab_bar_entity).is_err() {
            return;
        }
        let bar = world.get::<Children>(tab_bar_entity).and_then(|children| {
            children
                .iter()
                .find(|child| world.get::<ui_widget::TabBar>(*child).is_some())
        });
        if !bar.is_some_and(|bar| ui_widget::update_tab_labels(world, bar, &tab_labels, active_index)) {
            let refs: Vec<_> = tab_labels.iter().map(String::as_str).collect();
            world
                .entity_mut(tab_bar_entity)
                .despawn_children()
                .insert(Children::spawn(Spawn(ui_widget::compact_tab_bar(&refs, active_index))));
        }
    });
}

pub(super) fn on_remote_musiclists_changed(
    ev: On<RemoteSharedMusiclistsChanged>,
    mut commands: Commands,
    mut data: ResMut<RemoteMusiclistTabData>,
    mut import_state: ResMut<MusiclistImportState>,
    i18n: Res<crate::i18n::I18n>,
    tab_bar_q: Query<Entity, With<MusiclistTabBar>>,
    content_q: Query<(Entity, Option<&Children>), With<MusiclistTabContent>>,
    sections: Query<&crate::ui::widget::section_tabs::RetainedSection<super::MusiclistSection>>,
    icons: Option<Res<ResSvgIcons>>,
    breakpoint: Option<Res<ViewportSize>>,
) {
    let active_remote_endpoint_id = active_remote_musiclist_endpoint(&data, &import_state);

    let active_content_unchanged = active_remote_endpoint_id.as_deref().is_some_and(|endpoint| {
        data.tabs
            .iter()
            .find(|(id, _, _)| id == endpoint)
            .is_some_and(|(_, name, lists)| {
                ev.0.iter()
                    .find(|content| content.endpoint_id == endpoint)
                    .is_some_and(|content| content.display_name == *name && content.items == *lists)
            })
    });
    let all_unchanged = data.tabs.len() == ev.0.len()
        && data.tabs.iter().zip(&ev.0).all(|((id, name, lists), content)| {
            *id == content.endpoint_id && *name == content.display_name && *lists == content.items
        });
    if !all_unchanged {
        data.tabs = remote_musiclist_tab_cache_entries(&ev.0);
    }
    let active_remote_disappeared =
        reconcile_remote_musiclist_active_tab(&data, &mut import_state, active_remote_endpoint_id.as_deref());
    let active_index = import_state.active_tab;

    if let Ok(tab_bar_entity) = tab_bar_q.single() {
        sync_remote_musiclist_tab_bar(&mut commands, tab_bar_entity, &i18n, &data, active_index);
    }

    if let Ok((content, _)) = content_q.single() {
        if !all_unchanged {
            let endpoints: HashSet<_> = data.tabs.iter().map(|(id, _, _)| id.clone()).collect();
            commands.queue(move |world: &mut World| {
                crate::ui::widget::section_tabs::prune_retained_sections(
                    world,
                    content,
                    |key| !matches!(key, super::MusiclistSection::Remote(id) if !endpoints.contains(id)),
                    content,
                );
            });
        }
        if active_remote_disappeared {
            commands.queue(move |world: &mut World| {
                crate::ui::catalog_refresh::reset_scroll_viewport(world, content);
            });
            select_local_musiclist_section(&mut commands, content, 0, content);
            return;
        }
    }

    if active_index >= 2 {
        let Some((endpoint_id, display_name, lists)) = data.tabs.get(active_index - 2) else {
            return;
        };
        let Ok((content_entity, children)) = content_q.single() else {
            return;
        };
        if active_content_unchanged
            && children.is_some_and(|children| {
                children.iter().any(|child| {
                    sections.get(child).is_ok_and(
                        |section| matches!(&section.0, super::MusiclistSection::Remote(id) if id == endpoint_id),
                    )
                })
            })
        {
            return;
        }
        let (Some(icons), Some(breakpoint)) = (icons, breakpoint) else {
            return;
        };
        render_remote_musiclist_tab_content(
            &mut commands,
            content_entity,
            endpoint_id.clone(),
            display_name.clone(),
            lists.clone(),
            &i18n,
            icons.icons.clone(),
            *breakpoint < ViewportSize::Medium,
        );
    }
}

fn select_local_musiclist_section(commands: &mut Commands, content: Entity, index: usize, bar: Entity) {
    commands.queue(move |world: &mut World| {
        if world.get_entity(content).is_err() {
            return;
        }
        let state = world.resource::<MusiclistImportState>();
        if state.active_tab != index {
            return;
        }
        let (key, version) = if index == 0 {
            (super::MusiclistSection::Local, state.local_load_generation)
        } else {
            (super::MusiclistSection::Favorites, state.favorited_load_generation)
        };
        let focus = crate::ui::widget::section_tabs::indexed_tab_focus(world, bar, index);
        let (section, _) = crate::ui::widget::section_tabs::show_retained_section(world, content, key, focus);
        if world
            .get::<super::LoadedMusiclistSection>(section)
            .is_some_and(|loaded| loaded.0 == version)
        {
            return;
        }
        let scope = if index == 0 {
            super::super::browse_refresh::LocalScope::Musiclists
        } else {
            super::super::browse_refresh::LocalScope::Favorites
        };
        let task = super::refresh_task(world, scope);
        world.commands().trigger(task);
    });
}

fn render_remote_musiclist_tab_content(
    commands: &mut Commands,
    content_entity: Entity,
    endpoint_id: String,
    display_name: String,
    lists: Vec<MusicListDisplayMeta>,
    i18n: &crate::i18n::I18n,
    icons: SvgIconsArc,
    is_mobile: bool,
) {
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| {
        if world.get_entity(content_entity).is_err() || super::remote_endpoint(world).as_ref() != Some(&endpoint_id) {
            return;
        }
        let (section, _) = crate::ui::widget::section_tabs::show_retained_section(
            world,
            content_entity,
            super::MusiclistSection::Remote(endpoint_id.clone()),
            content_entity,
        );
        remote_cards::update(world, section, endpoint_id, display_name, lists, i18n, icons, is_mobile);
    });
}

/// 歌单 Tab 切换：index 0 → 本地，index 1 → 收藏，index 2+ → 远程来源
pub(super) fn on_musiclist_tab_changed(
    ev: On<ui_widget::TabChanged>,
    mut commands: Commands,
    mut import_state: ResMut<MusiclistImportState>,
    tab_bar_q: Query<&Children, With<MusiclistTabBar>>,
    content_q: Query<Entity, With<MusiclistTabContent>>,
    remote_data: Option<Res<RemoteMusiclistTabData>>,
    i18n: Res<crate::i18n::I18n>,
    icons: Res<ResSvgIcons>,
    breakpoint: Res<ViewportSize>,
) {
    let is_ours = tab_bar_q
        .single()
        .is_ok_and(|children| children.iter().any(|c| c == ev.tab_bar_entity));
    if !is_ours {
        return;
    }

    let switched = import_state.active_tab != ev.index;
    import_state.active_tab = ev.index;

    let Ok(content_entity) = content_q.single() else {
        return;
    };

    if switched {
        commands.queue(move |world: &mut World| {
            crate::ui::catalog_refresh::reset_scroll_viewport(world, content_entity);
            if let Some(owner) = world
                .get::<super::super::browse_refresh::RefreshOwner>(content_entity)
                .map(|owner| owner.0)
            {
                super::super::browse_refresh::selection_changed(world, owner);
            }
        });
    }
    if switched && ev.index >= 2 {
        commands.queue(move |world: &mut World| {
            if let Some(owner) = world
                .get::<super::super::browse_refresh::RefreshOwner>(content_entity)
                .map(|owner| owner.0)
            {
                super::super::browse_refresh::request_remote(world, owner);
            }
        });
    }

    if ev.index < 2 {
        select_local_musiclist_section(&mut commands, content_entity, ev.index, ev.tab_bar_entity);
    } else {
        let remote_index = ev.index - 2;
        let Some(ref data) = remote_data else {
            return;
        };
        let Some((endpoint_id, display_name, lists)) = data.tabs.get(remote_index) else {
            return;
        };

        render_remote_musiclist_tab_content(
            &mut commands,
            content_entity,
            endpoint_id.clone(),
            display_name.clone(),
            lists.clone(),
            &i18n,
            icons.icons.clone(),
            *breakpoint < ViewportSize::Medium,
        );
    }
}

/// 收藏内容变更时刷新收藏 Tab
pub(super) fn on_favorited_content_changed(
    ev: On<FavoritedContentChanged>,
    mut commands: Commands,
    mut import_state: ResMut<MusiclistImportState>,
    content_q: Query<Entity, With<MusiclistTabContent>>,
) {
    let msg = &ev.0;
    if msg.content_type != SharedContentType::Musiclist {
        return;
    }
    if !matches!(
        msg.update_kind,
        FavoriteContentUpdateKind::Created
            | FavoriteContentUpdateKind::DirtyMarked
            | FavoriteContentUpdateKind::SyncMetaChanged
            | FavoriteContentUpdateKind::SnapshotUpdated
            | FavoriteContentUpdateKind::Unfavorited
    ) {
        return;
    }

    import_state.favorited_load_generation = import_state.favorited_load_generation.wrapping_add(1);
    if import_state.active_tab == 1 && content_q.single().is_ok() {
        commands.trigger(load_favorited_musiclists_task(import_state.favorited_load_generation));
    }
}

/// 本地歌单变更时刷新当前可见的本地 Tab 内容。
pub(super) fn on_musiclist_changed(
    ev: On<MusiclistChangedEvent>,
    mut commands: Commands,
    state: Res<MusiclistImportState>,
) {
    // Directory imports settle together, including confirmations recovered by ID.
    if ev.0.kind == MusiclistChangeKind::Imported && state.batch.is_some() && state.import_confirm_in_flight {
        return;
    }
    commands.queue(refresh_local_musiclists);
}

pub(super) fn refresh_local_musiclists(world: &mut World) {
    let mut state = world.resource_mut::<MusiclistImportState>();
    let generation = state.bump_local_load_generation();
    if state.active_tab == 0
        && world
            .query_filtered::<Entity, With<MusiclistTabContent>>()
            .single(world)
            .is_ok()
    {
        world.commands().trigger(load_local_musiclists_task(generation));
    }
}

#[cfg(test)]
mod tests {
    use bevy::ui::InteractionDisabled;
    use bevy::{asset::AssetPlugin, prelude::*, ui_widgets::Activate};
    use bevy_resvg::prelude::SvgPlugin;
    use lianyin_share::structs::{
        emit::{
            FavoriteContentUpdateKind, FavoritedContentUpdatedMsg, MusiclistChangeKind, MusiclistChangedMsg,
            RemoteEndpointContent,
        },
        invoke::{CreateMusiclistImportDraftReturn, Ivk, PlaylistImportFormat, PlaylistImportPreview},
        music_list::MusicList,
        musiclist_display::MusicListDisplayMeta,
        sharing::SharedContentType,
    };
    use ui_widget::controls::toast::{ShowToast, ToastLevel};

    use super::{
        CreateMusiclistDialogOverlay, CreateMusiclistDialogState, CreateMusiclistNameInput,
        DismissCreateMusiclistDialog, RemoteMusiclistCardAction, RemoteMusiclistCardActionKey,
        RemoteMusiclistCardActionState, dismiss_create_dialog, finish_create_musiclist_failure,
        finish_create_musiclist_success, finish_remote_musiclist_card_action, on_favorited_content_changed,
        on_import_file_selected, on_musiclist_changed, on_remote_musiclists_changed, open_create_dialog,
        try_begin_remote_musiclist_card_action,
    };
    use crate::{
        i18n::build_i18n,
        invoke_sender::InvokeSender,
        plugin::{
            AsyncTask,
            svg_icon::{Icons, ResSvgIcons},
        },
        ui::{
            ui_event::{FavoritedContentChanged, MusiclistChangedEvent, RemoteSharedMusiclistsChanged, WarningEvent},
            view::content_actions::{
                ContentActionOrigin, ContentActionsPlugin, MusiclistImportPathSelected, RequestMusiclistImport,
            },
            view::musiclists::{MusiclistImportState, MusiclistsPlugin, OpenMusiclistImportDialog},
            widget::folder_browser::{BrowserSelected, PathBrowserPurpose},
        },
    };

    #[derive(Resource, Default)]
    struct CapturedAsyncTasks(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct ImportDialogOpenCount(usize);

    fn capture_async_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedAsyncTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    fn descendants(world: &World, root: Entity, out: &mut Vec<Entity>) {
        let Some(children) = world.get::<Children>(root) else {
            return;
        };
        for child in children.iter() {
            out.push(child);
            descendants(world, child, out);
        }
    }

    #[test]
    fn user_text_musiclist_submit_create_observer_rejects_invalid_input_without_async_task() {
        let mut app = App::new();
        app.add_plugins(MinimalPlugins)
            .add_plugins(AssetPlugin::default())
            .add_plugins(SvgPlugin)
            .init_resource::<Assets<Image>>()
            .init_resource::<CreateMusiclistDialogState>()
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<WarningCount>()
            .insert_resource(build_i18n("en"))
            .add_plugins(ui_widget::DialogPlugin)
            .add_observer(open_create_dialog)
            .add_observer(dismiss_create_dialog)
            .add_observer(capture_async_task)
            .add_observer(|_: On<ShowToast>, mut count: ResMut<WarningCount>| count.0 += 1);
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.world_mut().spawn(crate::ui::popup::PopupLayer);
        app.world_mut().trigger(super::OpenCreateMusiclistDialog);
        app.update();
        let overlay = app
            .world_mut()
            .query_filtered::<Entity, With<CreateMusiclistDialogOverlay>>()
            .single(app.world())
            .expect("create overlay");
        let name_input = app
            .world_mut()
            .query_filtered::<Entity, With<CreateMusiclistNameInput>>()
            .single(app.world())
            .expect("name input");
        app.world_mut()
            .entity_mut(name_input)
            .get_mut::<ui_widget::TextInputValue>()
            .expect("name value")
            .0 = "invalid\nname".to_string();
        let mut descendants_list = Vec::new();
        descendants(app.world(), overlay, &mut descendants_list);
        let submit = descendants_list
            .into_iter()
            .find(|entity| {
                app.world()
                    .get::<bevy_flair::prelude::ClassList>(*entity)
                    .is_some_and(|classes| {
                        classes.contains("button") && !classes.contains("soft") && !classes.contains("ghost")
                    })
            })
            .expect("submit button");

        app.world_mut().trigger(Activate { entity: submit });
        app.update();
        app.update();

        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
        assert_eq!(app.world().resource::<WarningCount>().0, 1);
        assert!(!app.world().resource::<CreateMusiclistDialogState>().submitting);
        assert!(!app.world().entity(submit).contains::<InteractionDisabled>());

        app.world_mut().trigger(Activate { entity: overlay });
        app.update();
        assert!(app.world().get_entity(overlay).is_err());
        assert!(!app.world().resource::<CreateMusiclistDialogState>().open);
    }

    #[test]
    fn musiclist_import_request_handler_does_not_require_musiclists_page_host() {
        let mut app = App::new();
        let owner = app.world_mut().spawn_empty().id();
        app.init_resource::<AsyncTaskCount>()
            .add_observer(on_import_file_selected)
            .add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| count.0 += 1);
        app.world_mut().trigger(MusiclistImportPathSelected {
            origin: ContentActionOrigin { owner, generation: 1 },
            path: "C:/import/list.m3u8".to_string(),
        });
        app.update();
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 1);
    }

    #[tokio::test]
    // T2: this exercises observer/CommandQueue/content-action scheduling and cannot be reduced to a pure projection test.
    async fn musiclist_import_overlay_owner_late_ready_is_cancelled_and_late_no_matches_is_dropped() {
        let mut app = App::new();
        app.add_plugins(ContentActionsPlugin)
            .init_resource::<MusiclistImportState>()
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<ImportDialogOpenCount>()
            .add_observer(on_import_file_selected)
            .add_observer(capture_async_task)
            .add_observer(
                |_: On<OpenMusiclistImportDialog>, mut count: ResMut<ImportDialogOpenCount>| {
                    count.0 += 1;
                },
            );
        app.update();
        let owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic.m3u8".to_string(),
        });
        app.update();
        app.world_mut().entity_mut(owner).despawn();
        app.update();

        let mut draft_task = app
            .world_mut()
            .resource_mut::<CapturedAsyncTasks>()
            .0
            .pop()
            .expect("draft task");
        let run_draft = draft_task.0.take().expect("draft task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("create draft invoke") {
                Ivk::CreateMusiclistImportDraft(reply, _) => reply
                    .send(Ok(CreateMusiclistImportDraftReturn::Ready {
                        draft_musiclist_id: "draft-a".to_string(),
                        preview: PlaylistImportPreview {
                            detected_format: PlaylistImportFormat::M3u8,
                            suggested_name: "Draft".to_string(),
                            total_entries: 1,
                            matched_entries: 1,
                            title_matched_entries: 0,
                            duplicate_entries: 0,
                            remote_url_entries: 0,
                            invalid_entries: 0,
                            skipped_entries: 0,
                            skip_breakdown: Vec::new(),
                            skipped_samples: Vec::new(),
                            warnings: Vec::new(),
                        },
                    }))
                    .expect("reply draft"),
                _ => panic!("expected CreateMusiclistImportDraft"),
            }
        });
        let mut cq = run_draft(InvokeSender { ivk_tx }).await.expect("draft command queue");
        responder.await.expect("draft responder");
        cq.apply(app.world_mut());
        app.update();

        assert_eq!(app.world().resource::<ImportDialogOpenCount>().0, 0);
        assert!(app.world().resource::<MusiclistImportState>().pending_draft.is_none());
        let mut cancel_task = app
            .world_mut()
            .resource_mut::<CapturedAsyncTasks>()
            .0
            .pop()
            .expect("stale draft cancel task");
        let run_cancel = cancel_task.0.take().expect("cancel task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("cancel draft invoke") {
                Ivk::CancelMusiclistImportDraft(reply, params) => {
                    assert_eq!(params.musiclist_id, "draft-a");
                    reply.send(Ok(())).expect("reply cancel");
                }
                _ => panic!("expected CancelMusiclistImportDraft"),
            }
        });
        let _ = run_cancel(InvokeSender { ivk_tx }).await.expect("cancel command queue");
        responder.await.expect("cancel responder");

        let owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic-no-matches.m3u8".to_string(),
        });
        app.update();
        app.world_mut().entity_mut(owner).despawn();
        app.update();

        let mut draft_task = app
            .world_mut()
            .resource_mut::<CapturedAsyncTasks>()
            .0
            .pop()
            .expect("no-matches draft task");
        let run_draft = draft_task.0.take().expect("no-matches draft task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("create no-matches invoke") {
                Ivk::CreateMusiclistImportDraft(reply, _) => reply
                    .send(Ok(CreateMusiclistImportDraftReturn::NoMatches {
                        preview: PlaylistImportPreview {
                            detected_format: PlaylistImportFormat::M3u8,
                            suggested_name: "No matches".to_string(),
                            total_entries: 1,
                            matched_entries: 0,
                            title_matched_entries: 0,
                            duplicate_entries: 0,
                            remote_url_entries: 0,
                            invalid_entries: 0,
                            skipped_entries: 1,
                            skip_breakdown: Vec::new(),
                            skipped_samples: Vec::new(),
                            warnings: Vec::new(),
                        },
                        library_empty: true,
                    }))
                    .expect("reply no matches"),
                _ => panic!("expected CreateMusiclistImportDraft"),
            }
        });
        let mut cq = run_draft(InvokeSender { ivk_tx })
            .await
            .expect("no-matches command queue");
        responder.await.expect("no-matches responder");
        cq.apply(app.world_mut());
        app.update();

        assert_eq!(app.world().resource::<ImportDialogOpenCount>().0, 0);
        assert!(app.world().resource::<MusiclistImportState>().pending_draft.is_none());
        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
    }

    #[derive(Resource, Default)]
    struct ToastMessages(Vec<String>);

    #[derive(Resource, Default, Debug, PartialEq, Eq)]
    struct CloneNotices(Vec<(ToastLevel, String, u64)>);

    #[derive(Resource, Default)]
    struct WarningCount(u32);

    #[derive(Resource, Default)]
    struct AsyncTaskCount(u32);

    fn sample_meta(id: &str, name: &str) -> MusicListDisplayMeta {
        MusicListDisplayMeta {
            music_list: MusicList {
                id: id.to_string(),
                name: name.to_string(),
                ..MusicList::default()
            },
            resolved_cover_hash: format!("{id}-cover"),
        }
    }

    fn remote_endpoint(endpoint_id: &str, display_name: &str) -> RemoteEndpointContent<Vec<MusicListDisplayMeta>> {
        RemoteEndpointContent {
            endpoint_id: endpoint_id.to_string(),
            display_name: display_name.to_string(),
            items: vec![sample_meta(
                &format!("{endpoint_id}-musiclist"),
                &format!("{display_name} Mix"),
            )],
        }
    }

    fn remote_musiclists_msg_with_one_source() -> Vec<RemoteEndpointContent<Vec<MusicListDisplayMeta>>> {
        vec![remote_endpoint("endpoint-a", "Endpoint A")]
    }

    fn favorited_musiclist_msg(update_kind: FavoriteContentUpdateKind) -> FavoritedContentChanged {
        FavoritedContentChanged(FavoritedContentUpdatedMsg {
            update_kind,
            content_type: SharedContentType::Musiclist,
            local_musiclist_id: Some("favorite-local".to_string()),
            origin_endpoint_id: "endpoint-a".to_string(),
            origin_id: "musiclist-a".to_string(),
            favorite: None,
            sync_meta: None,
            track_resolution: None,
        })
    }

    fn local_musiclist_changed_msg(kind: MusiclistChangeKind) -> MusiclistChangedEvent {
        MusiclistChangedEvent(MusiclistChangedMsg {
            kind,
            musiclist_id: "musiclist-a".to_string(),
            musiclist: None,
        })
    }

    fn spawn_musiclist_tab_bar(world: &mut World, active_index: usize) -> Entity {
        world
            .spawn((
                super::MusiclistTabBar,
                Children::spawn(Spawn(ui_widget::tab_bar(
                    &["Local", "Favorites", "Endpoint A", "Endpoint B"],
                    active_index,
                ))),
            ))
            .id()
    }

    fn spawn_musiclist_content(world: &mut World) -> Entity {
        world.spawn(super::super::musiclist_viewport()).id()
    }

    fn spawn_musiclist_content_with_sentinel(world: &mut World) -> (Entity, Entity) {
        let content = world.spawn(super::super::musiclist_viewport()).id();
        let index = world.resource::<super::MusiclistImportState>().active_tab;
        let key = match index {
            0 => super::super::MusiclistSection::Local,
            1 => super::super::MusiclistSection::Favorites,
            _ => super::super::MusiclistSection::Remote(
                world.resource::<super::RemoteMusiclistTabData>().tabs[index - 2]
                    .0
                    .clone(),
            ),
        };
        let (section, _) = crate::ui::widget::section_tabs::show_retained_section(world, content, key, content);
        let sentinel = world.spawn((Name::new("sentinel"), ChildOf(section))).id();
        (content, sentinel)
    }

    fn child_tab_bar_active_index(world: &mut World) -> usize {
        world
            .query_filtered::<&ui_widget::TabBar, Without<super::MusiclistTabBar>>()
            .single(world)
            .expect("expected child ui_widget::TabBar")
            .active_index
    }

    fn musiclists_observer_test_app() -> App {
        let mut app = App::new();
        app.init_resource::<super::MusiclistImportState>()
            .init_resource::<super::RemoteMusiclistTabData>()
            .insert_resource(build_i18n("en"))
            .add_observer(on_remote_musiclists_changed)
            .add_observer(on_musiclist_changed)
            .add_observer(on_favorited_content_changed);
        app
    }

    fn remote_musiclist_tab_lifecycle_app() -> App {
        let mut app = App::new();
        app.add_plugins(MusiclistsPlugin)
            .insert_resource(build_i18n("en"))
            .insert_resource(AsyncTaskCount::default())
            .add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| {
                count.0 += 1;
            });
        app
    }

    #[test]
    fn remote_musiclists_changed_preserves_active_remote_tab() {
        let mut app = musiclists_observer_test_app();
        app.world_mut().resource_mut::<super::MusiclistImportState>().active_tab = 2;
        spawn_musiclist_tab_bar(app.world_mut(), 2);
        spawn_musiclist_content(app.world_mut());

        app.world_mut()
            .trigger(RemoteSharedMusiclistsChanged(remote_musiclists_msg_with_one_source()));
        app.update();

        assert_eq!(app.world().resource::<super::MusiclistImportState>().active_tab, 2);
        assert_eq!(child_tab_bar_active_index(app.world_mut()), 2);
    }

    // T2: real notification, builders, action tasks and CQ; synthetic backend
    // notifications/replies only, without media cache or device access.
    #[tokio::test]
    async fn remote_musiclist_notifications_retain_tabs_cards_and_scroll() {
        #[derive(Resource, Default)]
        struct Details(Vec<super::MusiclistDetailDialogTarget>);
        let mut app = musiclists_observer_test_app();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), SvgPlugin))
            .init_resource::<Assets<Image>>()
            .init_resource::<RemoteMusiclistCardActionState>()
            .init_resource::<CapturedAsyncTasks>()
            .init_resource::<Details>()
            .add_observer(capture_async_task)
            .add_observer(
                |event: On<super::OpenMusiclistDetailDialog>, mut details: ResMut<Details>| {
                    details.0.push(event.target.clone());
                },
            )
            .insert_resource(crate::ui::viewport::ViewportSize::Medium);
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        app.world_mut().resource_mut::<MusiclistImportState>().active_tab = 2;
        let tabs = spawn_musiclist_tab_bar(app.world_mut(), 2);
        let content = spawn_musiclist_content(app.world_mut());
        let payload = vec![
            remote_endpoint("endpoint-a", "Endpoint A"),
            remote_endpoint("endpoint-b", "Endpoint B"),
        ];
        app.world_mut().trigger(RemoteSharedMusiclistsChanged(payload.clone()));
        app.update();
        let bar = app.world().get::<Children>(tabs).unwrap()[0];
        let card = app
            .world_mut()
            .query_filtered::<Entity, With<super::RemoteMusiclistCardTarget>>()
            .single(app.world())
            .unwrap();
        let scroll = app
            .world_mut()
            .query_filtered::<Entity, With<bevy_ui_router::prelude::RouteScroll>>()
            .single(app.world())
            .unwrap();
        let owner = app.world().get::<ChildOf>(card).unwrap().parent();
        let controls = app.world().get::<Children>(owner).unwrap()[1];
        let actions = app.world().get::<Children>(controls).unwrap()[0];
        let favorite = app.world().get::<Children>(actions).unwrap()[0];
        let clone = app.world().get::<Children>(actions).unwrap()[1];
        let detail_wrapper = app.world().get::<Children>(controls).unwrap()[1];
        let detail = app.world().get::<Children>(detail_wrapper).unwrap()[0];
        app.world_mut().trigger(ui_widget::TapActivate { entity: favorite });
        app.world_mut().flush();
        assert!(app.world().get::<InteractionDisabled>(favorite).is_some());
        app.world_mut().get_mut::<ScrollPosition>(scroll).unwrap().y = 58.0;
        app.world_mut().clear_trackers();
        app.world_mut().trigger(RemoteSharedMusiclistsChanged(payload.clone()));
        app.world_mut().flush();
        assert!(
            !app.world_mut()
                .query::<Ref<Text>>()
                .iter(app.world())
                .any(|text| text.is_changed()),
            "equal notification leaves actual text unchanged"
        );
        assert!(
            app.world().get_entity(bar).is_ok(),
            "equal notification retains the actual Tab widget"
        );
        assert!(
            app.world().get_entity(card).is_ok(),
            "equal notification retains the remote card"
        );
        assert_eq!(app.world().get::<ScrollPosition>(scroll).unwrap().y, 58.0);
        let mut changed = payload;
        changed[1].items[0].music_list.name = "Other source update".into();
        app.world_mut().trigger(RemoteSharedMusiclistsChanged(changed.clone()));
        app.update();
        assert!(app.world().get_entity(bar).is_ok());
        assert!(
            app.world().get_entity(card).is_ok(),
            "inactive source changes do not rebuild the active content"
        );
        changed[0].display_name = "Renamed endpoint".into();
        changed[0].items[0].music_list.name = "Updated active list".into();
        changed[0].items[0].music_list.music_count = 7;
        app.world_mut().trigger(RemoteSharedMusiclistsChanged(changed.clone()));
        app.update();
        assert!(
            app.world().get_entity(card).is_ok(),
            "active metadata changes patch the same card"
        );
        assert_eq!(app.world().get::<ScrollPosition>(scroll).unwrap().y, 58.0);
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Updated active list")
        );
        app.world_mut().trigger(ui_widget::TapActivate { entity: detail });
        app.world_mut().trigger(ui_widget::TapActivate { entity: clone });
        app.world_mut().flush();
        assert!(
            matches!(&app.world().resource::<Details>().0[0], super::MusiclistDetailDialogTarget::Remote {
            endpoint_id, display_name, musiclist_id, musiclist_name, ..
        } if endpoint_id == "endpoint-a" && display_name == "Renamed endpoint" && musiclist_id == "endpoint-a-musiclist" && musiclist_name == "Updated active list")
        );
        assert!(
            app.world().get::<InteractionDisabled>(favorite).is_some(),
            "refresh retains the in-flight button"
        );
        let tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedAsyncTasks>().0);
        assert_eq!(tasks.len(), 2);
        for mut task in tasks {
            let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
            let execute = task.0.take().unwrap()(InvokeSender { ivk_tx });
            let respond = async {
                match ivk_rx.recv().await.unwrap() {
                    Ivk::FavoriteRemoteMusiclist(reply, args) => {
                        assert_eq!(args.endpoint_id, "endpoint-a");
                        assert_eq!(args.musiclist_id, "endpoint-a-musiclist");
                        reply
                            .send(Ok(lianyin_share::structs::invoke::CatalogMusiclistCreated {
                                musiclist_id: "favorited".into(),
                                initial_update: lianyin_share::structs::invoke::CatalogInitialUpdate::StartFailed,
                            }))
                            .unwrap();
                    }
                    Ivk::CloneRemoteMusiclist(reply, args) => {
                        assert_eq!(args.endpoint_id, "endpoint-a");
                        assert_eq!(args.musiclist_id, "endpoint-a-musiclist");
                        reply.send(Ok("cloned".into())).unwrap();
                    }
                    _ => panic!("expected actual Favorite/Clone invoke"),
                }
            };
            let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
                tokio::join!(execute, respond)
            })
            .await
            .unwrap();
            result.unwrap().apply(app.world_mut());
            app.world_mut().flush();
        }
        assert!(
            app.world()
                .resource::<RemoteMusiclistCardActionState>()
                .in_flight
                .is_empty()
        );
        assert!(app.world().get::<InteractionDisabled>(favorite).is_none());
        assert!(app.world().get::<InteractionDisabled>(clone).is_none());
        // A new actual subtree still initializes even if the cached payload is equal.
        app.world_mut().entity_mut(content).despawn_children();
        app.world_mut().trigger(RemoteSharedMusiclistsChanged(changed.clone()));
        app.update();
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "Updated active list")
        );
        changed[0].items.clear();
        app.world_mut().trigger(RemoteSharedMusiclistsChanged(changed.clone()));
        app.update();
        assert!(
            app.world_mut()
                .query::<&super::RemoteMusiclistCardTarget>()
                .iter(app.world())
                .next()
                .is_none()
        );
        let empty = app.world().get::<Children>(content).unwrap()[0];
        app.world_mut().trigger(RemoteSharedMusiclistsChanged(changed));
        app.update();
        assert_eq!(app.world().get::<Children>(content).unwrap()[0], empty);
    }

    #[test]
    fn remote_musiclists_changed_reorder_preserves_endpoint_identity() {
        let mut app = musiclists_observer_test_app();
        app.world_mut().resource_mut::<super::MusiclistImportState>().active_tab = 3;
        app.world_mut().resource_mut::<super::RemoteMusiclistTabData>().tabs = vec![
            (
                "endpoint-a".to_string(),
                "Endpoint A".to_string(),
                vec![sample_meta("musiclist-a", "A")],
            ),
            (
                "endpoint-b".to_string(),
                "Endpoint B".to_string(),
                vec![sample_meta("musiclist-b", "B")],
            ),
        ];
        spawn_musiclist_tab_bar(app.world_mut(), 3);
        spawn_musiclist_content(app.world_mut());

        app.world_mut().trigger(RemoteSharedMusiclistsChanged(vec![
            remote_endpoint("endpoint-b", "Endpoint B"),
            remote_endpoint("endpoint-a", "Endpoint A"),
        ]));
        app.update();

        assert_eq!(app.world().resource::<super::MusiclistImportState>().active_tab, 2);
        assert_eq!(child_tab_bar_active_index(app.world_mut()), 2);
    }

    // T2: validates confirmed source loss -> observer -> Tab/UI event flow.
    #[test]
    fn remote_musiclist_tab_lifecycle_expiring_inactive_endpoint_prunes_only_that_tab() {
        let mut app = remote_musiclist_tab_lifecycle_app();
        app.world_mut().resource_mut::<super::MusiclistImportState>().active_tab = 3;
        app.world_mut().resource_mut::<super::RemoteMusiclistTabData>().tabs = vec![
            (
                "endpoint-a".to_string(),
                "Endpoint A".to_string(),
                vec![sample_meta("musiclist-a", "A")],
            ),
            (
                "endpoint-b".to_string(),
                "Endpoint B".to_string(),
                vec![sample_meta("musiclist-b", "B")],
            ),
        ];
        spawn_musiclist_tab_bar(app.world_mut(), 3);
        let (_content, sentinel_child) = spawn_musiclist_content_with_sentinel(app.world_mut());

        app.world_mut()
            .trigger(crate::ui::ui_event::browse_snapshot(&["endpoint-b"]));
        app.update();

        let tabs = &app.world().resource::<super::RemoteMusiclistTabData>().tabs;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].0, "endpoint-b");
        assert_eq!(app.world().resource::<super::MusiclistImportState>().active_tab, 2);
        assert_eq!(child_tab_bar_active_index(app.world_mut()), 2);
        assert!(
            app.world().get_entity(sentinel_child).is_ok(),
            "removing an inactive endpoint must preserve the active endpoint content"
        );
        assert_eq!(
            app.world().resource::<AsyncTaskCount>().0,
            0,
            "removing an inactive endpoint must not reload local or remote content"
        );
    }

    // T2: active endpoint expiry must fall back through the existing local-load event flow.
    #[test]
    fn remote_musiclist_tab_lifecycle_expiring_active_endpoint_falls_back_to_local() {
        let mut app = remote_musiclist_tab_lifecycle_app();
        app.world_mut().resource_mut::<super::MusiclistImportState>().active_tab = 2;
        app.world_mut().resource_mut::<super::RemoteMusiclistTabData>().tabs = vec![
            (
                "endpoint-a".to_string(),
                "Endpoint A".to_string(),
                vec![sample_meta("musiclist-a", "A")],
            ),
            (
                "endpoint-b".to_string(),
                "Endpoint B".to_string(),
                vec![sample_meta("musiclist-b", "B")],
            ),
        ];
        spawn_musiclist_tab_bar(app.world_mut(), 2);
        let (content, sentinel_child) = spawn_musiclist_content_with_sentinel(app.world_mut());

        app.world_mut().get_mut::<ScrollPosition>(content).unwrap().y = 91.0;

        app.world_mut()
            .trigger(crate::ui::ui_event::browse_snapshot(&["endpoint-b"]));
        app.update();

        let tabs = &app.world().resource::<super::RemoteMusiclistTabData>().tabs;
        assert_eq!(tabs.len(), 1);
        assert_eq!(tabs[0].0, "endpoint-b");
        assert_eq!(app.world().resource::<super::MusiclistImportState>().active_tab, 0);
        assert_eq!(child_tab_bar_active_index(app.world_mut()), 0);
        assert!(app.world().get_entity(sentinel_child).is_err());
        assert_eq!(app.world().get::<ScrollPosition>(content).unwrap().0, Vec2::ZERO);
        assert_eq!(
            app.world().resource::<AsyncTaskCount>().0,
            1,
            "removing the active endpoint should trigger only the existing local reload"
        );
    }

    #[test]
    fn remote_musiclist_tab_lifecycle_expiring_active_endpoint_without_list_content_does_not_load_local() {
        let mut app = remote_musiclist_tab_lifecycle_app();
        {
            let mut state = app.world_mut().resource_mut::<super::MusiclistImportState>();
            state.active_tab = 2;
            state.local_load_generation = 41;
        }
        app.world_mut().resource_mut::<super::RemoteMusiclistTabData>().tabs = vec![(
            "endpoint-a".to_string(),
            "Endpoint A".to_string(),
            vec![sample_meta("musiclist-a", "A")],
        )];
        spawn_musiclist_tab_bar(app.world_mut(), 2);

        app.world_mut().trigger(crate::ui::ui_event::browse_snapshot(&[]));
        app.update();

        let tabs = &app.world().resource::<super::RemoteMusiclistTabData>().tabs;
        assert!(tabs.is_empty());
        assert_eq!(app.world().resource::<super::MusiclistImportState>().active_tab, 0);
        assert_eq!(child_tab_bar_active_index(app.world_mut()), 0);
        assert_eq!(
            app.world()
                .resource::<super::MusiclistImportState>()
                .local_load_generation,
            41,
            "a detail route has no list content owner, so expiry must not start a hidden local load"
        );
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 0);
    }

    #[test]
    fn favorited_content_changed_does_not_reload_when_favorites_tab_is_not_active() {
        let mut app = musiclists_observer_test_app();
        app.insert_resource(AsyncTaskCount::default());
        app.add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| {
            count.0 += 1;
        });
        app.world_mut().resource_mut::<super::MusiclistImportState>().active_tab = 0;
        spawn_musiclist_tab_bar(app.world_mut(), 0);
        let (_content, sentinel_child) = spawn_musiclist_content_with_sentinel(app.world_mut());

        app.world_mut()
            .trigger(favorited_musiclist_msg(FavoriteContentUpdateKind::SnapshotUpdated));
        app.update();

        assert!(
            app.world().get_entity(sentinel_child).is_ok(),
            "non-favorites tab content children should not be cleared"
        );
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 0);
    }

    #[test]
    fn local_musiclist_changed_reloads_only_when_local_tab_is_active() {
        let mut app = musiclists_observer_test_app();
        app.insert_resource(AsyncTaskCount::default());
        app.add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| {
            count.0 += 1;
        });
        app.world_mut().resource_mut::<super::MusiclistImportState>().active_tab = 1;
        spawn_musiclist_content(app.world_mut());

        app.world_mut()
            .trigger(local_musiclist_changed_msg(MusiclistChangeKind::Imported));
        app.update();
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 0);

        app.world_mut().resource_mut::<super::MusiclistImportState>().active_tab = 0;
        app.world_mut()
            .trigger(local_musiclist_changed_msg(MusiclistChangeKind::Imported));
        app.update();
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 1);
    }

    #[test]
    fn create_musiclist_submit_payload_normalizes_each_text_field() {
        let payload = super::create_musiclist_submit_payload(
            Some("  Focus Mix  "),
            Some("  Public notes  "),
            Some("  Private notes  "),
        )
        .expect("valid payload");

        assert_eq!(payload.name, "Focus Mix");
        assert_eq!(payload.description, "  Public notes  ");
        assert_eq!(payload.note, "  Private notes  ");
    }

    #[test]
    fn create_musiclist_submit_payload_rejects_blank_name() {
        assert!(matches!(
            super::create_musiclist_submit_payload(Some("  "), Some("description"), Some("note")),
            Err(lianyin_share::user_text::UserTextValidationError::Empty)
        ));
    }

    #[test]
    fn dismiss_create_dialog_only_removes_create_overlays() {
        let mut app = App::new();
        app.init_resource::<CreateMusiclistDialogState>();
        app.add_observer(dismiss_create_dialog);

        let create_overlay = app.world_mut().spawn(CreateMusiclistDialogOverlay).id();
        let other_overlay = app.world_mut().spawn(Name::new("OtherOverlay")).id();
        app.world_mut().resource_mut::<CreateMusiclistDialogState>().open = true;

        app.world_mut().commands().trigger(DismissCreateMusiclistDialog);
        app.update();

        assert!(app.world().get_entity(create_overlay).is_err());
        assert!(app.world().get_entity(other_overlay).is_ok());
        assert!(!app.world().resource::<CreateMusiclistDialogState>().open);
    }

    #[test]
    fn finish_create_musiclist_success_dismisses_overlay_and_triggers_feedback() {
        let mut app = musiclists_observer_test_app();
        app.init_resource::<CreateMusiclistDialogState>();
        spawn_musiclist_content(app.world_mut());
        app.insert_resource(ToastMessages::default());
        app.insert_resource(AsyncTaskCount::default());
        app.add_observer(dismiss_create_dialog);
        app.add_observer(|event: On<ShowToast>, mut toasts: ResMut<ToastMessages>| {
            toasts.0.push(event.message.clone());
        });
        app.add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| {
            count.0 += 1;
        });

        let create_overlay = app.world_mut().spawn(CreateMusiclistDialogOverlay).id();
        let other_overlay = app.world_mut().spawn(Name::new("OtherOverlay")).id();
        let mut state = app.world_mut().resource_mut::<CreateMusiclistDialogState>();
        state.open = true;
        state.submitting = true;
        drop(state);

        app.world_mut()
            .trigger(local_musiclist_changed_msg(MusiclistChangeKind::Created));
        finish_create_musiclist_success(app.world_mut(), "Focus Mix".to_string());
        app.update();

        assert!(app.world().get_entity(create_overlay).is_err());
        assert!(app.world().get_entity(other_overlay).is_ok());
        assert!(!app.world().resource::<CreateMusiclistDialogState>().open);
        assert!(!app.world().resource::<CreateMusiclistDialogState>().submitting);
        assert_eq!(app.world().resource::<ToastMessages>().0.len(), 1);
        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 1);
    }

    #[test]
    fn finish_create_musiclist_failure_restores_button_and_warns() {
        let mut app = App::new();
        app.init_resource::<CreateMusiclistDialogState>();
        app.insert_resource(WarningCount::default());
        app.add_observer(|_event: On<WarningEvent>, mut count: ResMut<WarningCount>| {
            count.0 += 1;
        });

        let submit_button = app.world_mut().spawn(InteractionDisabled).id();
        app.world_mut().resource_mut::<CreateMusiclistDialogState>().submitting = true;

        finish_create_musiclist_failure(app.world_mut(), submit_button);
        app.update();

        assert!(!app.world().resource::<CreateMusiclistDialogState>().submitting);
        assert!(!app.world().entity(submit_button).contains::<InteractionDisabled>());
        assert_eq!(app.world().resource::<WarningCount>().0, 1);
    }

    #[test]
    fn remote_musiclist_card_action_gate_rejects_duplicate_until_completion() {
        let mut app = App::new();
        app.init_resource::<RemoteMusiclistCardActionState>();
        let button = app.world_mut().spawn(InteractionDisabled).id();
        let key = RemoteMusiclistCardActionKey {
            endpoint_id: "endpoint-a".to_string(),
            musiclist_id: "musiclist-a".to_string(),
            action: RemoteMusiclistCardAction::Favorite,
        };

        assert!(try_begin_remote_musiclist_card_action(
            &mut app.world_mut().resource_mut::<RemoteMusiclistCardActionState>(),
            key.clone(),
        ));
        assert!(!try_begin_remote_musiclist_card_action(
            &mut app.world_mut().resource_mut::<RemoteMusiclistCardActionState>(),
            key.clone(),
        ));

        finish_remote_musiclist_card_action(app.world_mut(), button, &key);

        assert!(!app.world().entity(button).contains::<InteractionDisabled>());
        assert!(try_begin_remote_musiclist_card_action(
            &mut app.world_mut().resource_mut::<RemoteMusiclistCardActionState>(),
            key,
        ));
    }

    fn assert_remote_clone_card_completion(
        complete: bool,
        expected_level: ToastLevel,
        expected_message_key: &str,
        expected_duration_ms: u64,
    ) {
        let mut app = App::new();
        app.init_resource::<RemoteMusiclistCardActionState>()
            .init_resource::<CloneNotices>()
            .add_observer(|event: On<ShowToast>, mut notices: ResMut<CloneNotices>| {
                notices
                    .0
                    .push((event.level.clone(), event.message.clone(), event.duration_ms));
            });
        let i18n = build_i18n("en");
        let button = app.world_mut().spawn(InteractionDisabled).id();
        let key = RemoteMusiclistCardActionKey {
            endpoint_id: "endpoint-a".to_string(),
            musiclist_id: "musiclist-a".to_string(),
            action: RemoteMusiclistCardAction::Clone,
        };
        assert!(try_begin_remote_musiclist_card_action(
            &mut app.world_mut().resource_mut::<RemoteMusiclistCardActionState>(),
            key.clone(),
        ));

        super::apply_remote_musiclist_card_clone_completion(app.world_mut(), button, &key, &i18n, complete);
        app.update();

        assert_eq!(
            app.world().resource::<CloneNotices>().0,
            vec![(expected_level, i18n.t(expected_message_key), expected_duration_ms)]
        );
        assert!(!app.world().entity(button).contains::<InteractionDisabled>());
        assert!(try_begin_remote_musiclist_card_action(
            &mut app.world_mut().resource_mut::<RemoteMusiclistCardActionState>(),
            key,
        ));
    }

    #[test]
    fn remote_clone_notice_card_success_completion_finishes_once() {
        assert_remote_clone_card_completion(true, ToastLevel::Success, "musiclist-clone-success", 4000);
    }

    #[test]
    fn remote_clone_notice_card_error_completion_finishes_once() {
        assert_remote_clone_card_completion(false, ToastLevel::Warning, "musiclist-clone-failed", 5000);
    }

    #[test]
    fn remote_musiclist_card_action_gate_keeps_favorite_and_clone_independent() {
        let mut state = RemoteMusiclistCardActionState::default();
        let favorite_key = RemoteMusiclistCardActionKey {
            endpoint_id: "endpoint-a".to_string(),
            musiclist_id: "musiclist-a".to_string(),
            action: RemoteMusiclistCardAction::Favorite,
        };
        let clone_key = RemoteMusiclistCardActionKey {
            endpoint_id: "endpoint-a".to_string(),
            musiclist_id: "musiclist-a".to_string(),
            action: RemoteMusiclistCardAction::Clone,
        };

        assert!(try_begin_remote_musiclist_card_action(&mut state, favorite_key.clone()));
        assert!(!try_begin_remote_musiclist_card_action(&mut state, favorite_key));
        assert!(try_begin_remote_musiclist_card_action(&mut state, clone_key.clone()));
        assert!(!try_begin_remote_musiclist_card_action(&mut state, clone_key));
    }
}
