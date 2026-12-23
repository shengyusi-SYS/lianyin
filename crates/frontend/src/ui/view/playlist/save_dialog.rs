use std::collections::HashMap;

use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::invoke::{InvokeSenderTrait, SavePlaylistAsMusiclistInvoke};
use lianyin_share::structs::zone_control::{ZoneAccessError, ZoneQueueRef};
use ui_widget::controls::toast::ShowToast;

use crate::{
    plugin::{AsyncTask, back_navigation::PrivateBackReadiness, svg_icon::ResSvgIcons},
    ui::{popup::PopupLayer, ui_event::WarningEvent},
};

use super::{PlaylistCurrentSort, PlaylistDragState};

const SAVE_PLAYLIST_AS_MUSICLIST_EMPTY: &str = "save_playlist_as_musiclist_empty";

#[derive(Event)]
pub(super) struct OpenSavePlaylistAsMusiclistDialog {
    pub queue: ZoneQueueRef,
    pub playlist_name: String,
    pub container_id: Entity,
}

#[derive(Component)]
pub(super) struct SavePlaylistAsMusiclistNameInput;

#[derive(Component)]
pub(super) struct SavePlaylistAsMusiclistDialogOverlay;

#[derive(Component)]
pub(super) struct SavePlaylistAsMusiclistDialogContainer;

#[derive(Resource, Default)]
pub(super) struct SavePlaylistAsMusiclistDialogState {
    pub open: bool,
    pub submitting: bool,

    pub queue: Option<ZoneQueueRef>,
    pub generation: u64,
    pub default_name: String,
    pub container_id: Option<Entity>,
}

#[derive(Event)]
pub(super) struct DismissSavePlaylistAsMusiclistDialog;

fn warning_event(key: &str) -> WarningEvent {
    WarningEvent {
        i18n_key: key.to_string(),
        args: HashMap::new(),
    }
}

pub(super) fn on_open_save_playlist_as_musiclist_dialog(
    ev: On<OpenSavePlaylistAsMusiclistDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
    existing_overlays: Query<Entity, With<SavePlaylistAsMusiclistDialogOverlay>>,
    mut dialog_state: ResMut<SavePlaylistAsMusiclistDialogState>,
    drag_state: Option<Res<PlaylistDragState>>,
    sorts: Query<&PlaylistCurrentSort>,
    contexts: Query<&super::PlaylistPageSourceContext>,
) {
    if drag_state.as_ref().is_some_and(|state| state.is_busy()) {
        return;
    }
    if !playlist_dialog_owner_is_ready(
        sorts.get(ev.container_id).ok(),
        contexts.get(ev.container_id).ok(),
        &ev.queue,
    ) {
        return;
    }
    if dialog_state.open || dialog_state.submitting || !existing_overlays.is_empty() {
        return;
    }

    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let queue = ev.queue.clone();
    let playlist_name = ev.playlist_name.clone();
    let title = i18n.t("musiclist-save-dialog-title");
    let field_name = i18n.t("musiclist-field-name");
    let placeholder = i18n.t("musiclist-name-placeholder");
    let cancel_label = i18n.t("cancel");
    let confirm_label = i18n.t("musiclist-save-from-playlist");

    dialog_state.open = true;
    dialog_state.submitting = false;

    dialog_state.generation = dialog_state.generation.wrapping_add(1);
    let generation = dialog_state.generation;
    dialog_state.queue = Some(queue.clone());
    dialog_state.default_name = playlist_name.clone();
    dialog_state.container_id = Some(ev.container_id);
    let container_id = ev.container_id;

    let (root, panel, slots) = ui_widget::spawn_dialog_slots(&mut commands, popup_layer, 420.0);
    commands.entity(root).insert((
        Name::new("SavePlaylistAsMusiclistDialogOverlay"),
        SavePlaylistAsMusiclistDialogOverlay,
        ui_widget::ManagedDialogClose,
    ));
    commands.entity(panel).insert((
        Name::new("SavePlaylistAsMusiclistDialogContainer"),
        SavePlaylistAsMusiclistDialogContainer,
    ));
    commands
        .entity(slots.header)
        .insert(ui_widget::design_system::dialog_heading(
            title,
            i18n.t("close"),
            icons.icons.x(),
        ));
    commands.entity(slots.body).insert(children![ui_widget::dialog_field(
        field_name.as_str(),
        (
            SavePlaylistAsMusiclistNameInput,
            ui_widget::dialog_input(ui_widget::TextInputProps {
                placeholder,
                initial_value: playlist_name,
                ..crate::ui::widget::user_text_input::required_name()
            }),
        ),
    )]);
    commands.entity(slots.footer).insert(children![
        (
            ui_widget::design_system::labelled_button(
                (cancel_label).into(),
                ui_widget::design_system::ButtonKind::Secondary,
                None
            ),
            observe(|ev: On<Activate>, mut commands: Commands| {
                commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
            },)
        ),
        (
            ui_widget::design_system::labelled_button(
                (confirm_label).into(),
                ui_widget::design_system::ButtonKind::Primary,
                None
            ),
            observe(
                move |ev: On<Activate>,
                      mut commands: Commands,
                      mut dialog_state: ResMut<SavePlaylistAsMusiclistDialogState>,
                      inputs: Query<&ui_widget::TextInputValue, With<SavePlaylistAsMusiclistNameInput>>,
                      drag_state: Option<Res<PlaylistDragState>>,
                      sorts: Query<&PlaylistCurrentSort>,
                      contexts: Query<&super::PlaylistPageSourceContext>,
                      windows: Query<&super::QueueWindowState>,
                      surfaces: super::surface::QueueSurfaces,
                      i18n: Res<crate::i18n::I18n>| {
                    if !dialog_state.open || dialog_state.generation != generation || dialog_state.submitting {
                        return;
                    }
                    if drag_state.as_ref().is_some_and(|state| state.is_busy()) {
                        return;
                    }
                    if !playlist_dialog_owner_is_ready(
                        sorts.get(container_id).ok(),
                        contexts.get(container_id).ok(),
                        &queue,
                    ) || surfaces.active_owner(container_id).is_none()
                    {
                        commands.trigger(warning_event("musiclist-save-failed"));
                        return;
                    }

                    let input = inputs.iter().next().map(|input| input.0.as_str()).unwrap_or_default();
                    let Ok(name) = lianyin_share::user_text::normalize_required_name(input) else {
                        crate::ui::widget::user_text_input::show_invalid_warning(&mut commands, &i18n);
                        return;
                    };

                    let Ok(window) = windows.get(container_id) else {
                        commands.trigger(warning_event("musiclist-save-failed"));
                        return;
                    };
                    let expected_version = Some(window.version.clone());
                    dialog_state.submitting = true;

                    let submit_button = ev.event_target();
                    commands.entity(submit_button).insert(InteractionDisabled);

                    let queue = queue.clone();
                    commands.trigger(AsyncTask::spawn(async move |ivk| {
                        let mut cq = CommandQueue::default();
                        match ivk
                            .save_playlist_as_musiclist(SavePlaylistAsMusiclistInvoke {
                                queue: queue.clone(),
                                expected_version,
                                name,
                            })
                            .await
                        {
                            Ok(result) => {
                                cq.push(move |world: &mut World| {
                                    if !save_dialog_completion_matches(world, generation, container_id, &queue) {
                                        return;
                                    }
                                    {
                                        let mut state = world.resource_mut::<SavePlaylistAsMusiclistDialogState>();
                                        state.submitting = false;
                                    }

                                    let i18n = world.resource::<crate::i18n::I18n>();
                                    let mut args = FluentArgs::new();
                                    args.set("name", result.musiclist.name.clone());
                                    let message = i18n.t_args("musiclist-save-success", &args);

                                    world.commands().trigger(DismissSavePlaylistAsMusiclistDialog);
                                    world.commands().trigger(ShowToast::success(message).duration_ms(5000));
                                });
                            }
                            Err(error) => {
                                tracing::warn!(error = %error, "Failed to save playlist as musiclist");
                                let error_text = error.to_string();
                                let stale =
                                    error.downcast_ref::<ZoneAccessError>() == Some(&ZoneAccessError::StaleRevision);
                                let gone = error.downcast_ref::<ZoneAccessError>() == Some(&ZoneAccessError::ZoneGone);
                                cq.push(move |world: &mut World| {
                                    if !save_dialog_completion_matches(world, generation, container_id, &queue) {
                                        return;
                                    }
                                    {
                                        let mut state = world.resource_mut::<SavePlaylistAsMusiclistDialogState>();
                                        state.submitting = false;
                                    }
                                    if let Ok(mut entity) = world.get_entity_mut(submit_button) {
                                        entity.remove::<InteractionDisabled>();
                                    }
                                    let warning_key = if stale {
                                        // The existing page loader owns rereading this exact target.
                                        // Block retries until its canonical reload publishes a new window.
                                        if let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(container_id)
                                            && let Some(generation) = current.write_gate.begin_mutation()
                                        {
                                            current.write_gate.block_mutation(generation);
                                        }
                                        if let Some(mut state) =
                                            world.get_mut::<super::loading::PlaylistLoadState>(container_id)
                                        {
                                            *state = super::loading::PlaylistLoadState::Stale;
                                        }
                                        "musiclist-save-queue-changed"
                                    } else if error_text == SAVE_PLAYLIST_AS_MUSICLIST_EMPTY {
                                        "musiclist-save-empty"
                                    } else if gone {
                                        "musiclist-save-missing"
                                    } else {
                                        "musiclist-save-failed"
                                    };
                                    world.commands().trigger(warning_event(warning_key));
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

pub(super) fn save_dialog_request_close(
    mut ev: On<ui_widget::RequestDialogClose>,
    overlays: Query<(), With<SavePlaylistAsMusiclistDialogOverlay>>,
    state: Res<SavePlaylistAsMusiclistDialogState>,
    mut commands: Commands,
) {
    if !overlays.contains(ev.entity) {
        return;
    }
    ev.propagate(false);
    if !state.submitting {
        commands.trigger(DismissSavePlaylistAsMusiclistDialog);
    }
}

pub(super) fn dismiss_save_playlist_as_musiclist_dialog(
    _ev: On<DismissSavePlaylistAsMusiclistDialog>,
    mut commands: Commands,
    mut dialog_state: ResMut<SavePlaylistAsMusiclistDialogState>,
    overlays: Query<Entity, With<SavePlaylistAsMusiclistDialogOverlay>>,
) {
    dialog_state.open = false;
    dialog_state.submitting = false;

    dialog_state.queue = None;
    dialog_state.default_name.clear();
    dialog_state.container_id = None;

    for entity in &overlays {
        commands.entity(entity).despawn();
    }
}

pub(crate) fn playlist_dialog_owner_is_ready(
    current: Option<&PlaylistCurrentSort>,
    context: Option<&super::PlaylistPageSourceContext>,
    queue: &ZoneQueueRef,
) -> bool {
    current.is_some_and(|current| current.playlist_id == queue.queue_id && current.write_gate.is_ready())
        && context.is_some_and(|context| context.source_target == queue.target && context.queue_id == queue.queue_id)
}

fn save_dialog_completion_matches(world: &mut World, generation: u64, container: Entity, queue: &ZoneQueueRef) -> bool {
    let Some(state) = world.get_resource::<SavePlaylistAsMusiclistDialogState>() else {
        return false;
    };
    if !state.open
        || state.generation != generation
        || state.container_id != Some(container)
        || state.queue.as_ref() != Some(queue)
    {
        return false;
    }
    let same_page = world
        .get::<super::PlaylistPageSourceContext>(container)
        .is_some_and(|context| context.source_target == queue.target && context.queue_id == queue.queue_id)
        && super::surface::is_active(world, container);
    if !same_page {
        world.commands().trigger(DismissSavePlaylistAsMusiclistDialog);
    }
    same_page
}

pub(super) fn resolve_save_playlist_private_back_with_query(
    world: &World,
    overlays: &mut QueryState<Entity, With<SavePlaylistAsMusiclistDialogOverlay>>,
) -> PrivateBackReadiness {
    let Some(state) = world.get_resource::<SavePlaylistAsMusiclistDialogState>() else {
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

pub(super) fn trigger_save_playlist_private_back(world: &mut World) {
    world.commands().trigger(DismissSavePlaylistAsMusiclistDialog);
}

#[cfg(test)]
mod tests {
    use bevy::prelude::*;

    use super::{
        DismissSavePlaylistAsMusiclistDialog, SavePlaylistAsMusiclistDialogOverlay, SavePlaylistAsMusiclistDialogState,
        dismiss_save_playlist_as_musiclist_dialog,
    };

    #[test]
    fn dismiss_save_dialog_clears_state_and_only_removes_own_overlays() {
        let mut app = App::new();
        app.init_resource::<SavePlaylistAsMusiclistDialogState>();
        app.add_observer(dismiss_save_playlist_as_musiclist_dialog);

        let save_overlay = app.world_mut().spawn(SavePlaylistAsMusiclistDialogOverlay).id();
        let other_overlay = app.world_mut().spawn(Name::new("OtherOverlay")).id();

        let mut state = app.world_mut().resource_mut::<SavePlaylistAsMusiclistDialogState>();
        state.open = true;
        state.submitting = true;
        state.queue = Some(lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "playlist-1".into(),
        });
        state.default_name = "Focus Mix".to_string();
        drop(state);

        app.world_mut().commands().trigger(DismissSavePlaylistAsMusiclistDialog);
        app.update();

        assert!(app.world().get_entity(save_overlay).is_err());
        assert!(app.world().get_entity(other_overlay).is_ok());

        let state = app.world().resource::<SavePlaylistAsMusiclistDialogState>();
        assert!(!state.open);
        assert!(!state.submitting);
        assert!(state.queue.is_none());
        assert!(state.default_name.is_empty());
    }
}
