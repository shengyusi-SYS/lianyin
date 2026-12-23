use std::collections::HashMap;

use bevy::{ecs::world::CommandQueue, prelude::*, ui_widgets::Activate};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::invoke::{
    CancelMusiclistImportDraftInvoke, ConfirmMusiclistImportDraftInvoke, CreateMusiclistImportDraftReturn,
    InvokeSenderTrait, PlaylistImportFormat, PlaylistImportPreview, PlaylistImportSkipReason,
};
use ui_widget::{ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, controls::toast::ShowToast, tokens};

use crate::{
    plugin::{AsyncTask, DeferredTask, back_navigation::PrivateBackReadiness, svg_icon::ResSvgIcons},
    ui::{
        popup::PopupLayer,
        ui_event::WarningEvent,
        view::content_actions::{
            MusiclistImportOwnerDestroyed, ReportMusiclistImportActionFailed, ReportMusiclistImportActionSucceeded,
        },
    },
};

use super::{MusiclistImportState, OpenMusiclistImportDialog};

#[derive(Component)]
pub(super) struct MusiclistImportDialogOverlay;

#[derive(Component)]
struct MusiclistImportNameInput;

#[derive(Event)]
pub(super) struct RequestCloseMusiclistImportDialog;

#[derive(Event)]
pub(super) struct DismissMusiclistImportDialog;

fn format_label(i18n: &crate::i18n::I18n, format: &PlaylistImportFormat) -> String {
    let key = match format {
        PlaylistImportFormat::M3u => "musiclist-import-format-m3u",
        PlaylistImportFormat::M3u8 => "musiclist-import-format-m3u8",
        PlaylistImportFormat::Pls => "musiclist-import-format-pls",
        PlaylistImportFormat::Xspf => "musiclist-import-format-xspf",
    };
    i18n.t(key)
}

pub(super) fn skip_reason_label(i18n: &crate::i18n::I18n, reason: &PlaylistImportSkipReason) -> String {
    let key = match reason {
        PlaylistImportSkipReason::NotInLibrary => "musiclist-import-skip-not-in-library",
        PlaylistImportSkipReason::LibraryPathMissing => "musiclist-import-skip-library-path-missing",
        PlaylistImportSkipReason::AmbiguousMatch => "musiclist-import-skip-ambiguous-match",
        PlaylistImportSkipReason::RemoteUrlUnsupported => "musiclist-import-skip-remote-url-unsupported",
        PlaylistImportSkipReason::InvalidEntry => "musiclist-import-skip-invalid-entry",
    };
    i18n.t(key)
}

#[derive(Debug, PartialEq, Eq)]
struct ImportDialogProjection<'a> {
    preview: &'a PlaylistImportPreview,
    draft_musiclist_id: Option<&'a str>,
    visible_skip_breakdown: Vec<(&'a PlaylistImportSkipReason, u32)>,
    show_name_editor: bool,
    show_confirm: bool,
    close_label_key: &'static str,
    guidance_key: Option<&'static str>,
    title_warning_count: Option<u32>,
    confirm_summary_key: Option<&'static str>,
}

fn import_dialog_projection(result: &CreateMusiclistImportDraftReturn) -> ImportDialogProjection<'_> {
    match result {
        CreateMusiclistImportDraftReturn::Ready {
            draft_musiclist_id,
            preview,
        } => ImportDialogProjection {
            preview,
            draft_musiclist_id: Some(draft_musiclist_id),
            visible_skip_breakdown: preview
                .skip_breakdown
                .iter()
                .filter(|item| item.count > 0)
                .map(|item| (&item.reason, item.count))
                .collect(),
            show_name_editor: true,
            show_confirm: true,
            close_label_key: "cancel",
            guidance_key: None,
            title_warning_count: (preview.title_matched_entries > 0).then_some(preview.title_matched_entries),
            confirm_summary_key: Some("musiclist-import-confirm-summary"),
        },
        CreateMusiclistImportDraftReturn::NoMatches { preview, library_empty } => ImportDialogProjection {
            preview,
            draft_musiclist_id: None,
            visible_skip_breakdown: preview
                .skip_breakdown
                .iter()
                .filter(|item| item.count > 0)
                .map(|item| (&item.reason, item.count))
                .collect(),
            show_name_editor: false,
            show_confirm: false,
            close_label_key: "close",
            guidance_key: Some(if *library_empty {
                "musiclist-import-no-matches-library-empty"
            } else {
                "musiclist-import-no-matches-library-nonempty"
            }),
            title_warning_count: None,
            confirm_summary_key: None,
        },
    }
}

fn summary_row(label: String, value: String) -> impl Bundle {
    (
        Node {
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            row_gap: Val::Px(16.0),
            column_gap: Val::Px(16.0),
            ..default()
        },
        children![
            (
                Text::new(label),
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
            (
                Text::new(value),
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        weight: bevy::text::FontWeight::MEDIUM,
                        ..default()
                    },
                    TextLayout {
                        justify: Justify::Right,
                        ..default()
                    },
                ),
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ),
        ],
    )
}

fn section_card(title: String, items: Vec<String>) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            border: UiRect::vertical(Val::Px(1.0)),
            padding: UiRect::axes(Val::Px(4.0), Val::Px(16.0)),
            ..default()
        },
        ThemeBackgroundColor(tokens::BG_CARD),
        ThemeBorderColor(tokens::BORDER),
        children![
            (
                Text::new(title),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ),
            (
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(4.0),
                    column_gap: Val::Px(4.0),
                    ..default()
                },
                Children::spawn(SpawnWith(move |spawner: &mut ChildSpawner| {
                    for item in items {
                        spawner.spawn((
                            Text::new(item),
                            (
                                TextFont {
                                    font_size: bevy::text::FontSize::Px(14.0),
                                    ..default()
                                },
                                bevy::text::LineHeight::Px(20.0),
                            ),
                            ThemeTextColor(tokens::TEXT_PRIMARY),
                        ));
                    }
                })),
            ),
        ],
    )
}

fn warning_event(key: &str) -> WarningEvent {
    WarningEvent {
        i18n_key: key.to_string(),
        args: HashMap::new(),
    }
}

fn import_result_is_current(
    current: Option<crate::ui::view::content_actions::ContentActionOrigin>,
    result: Option<crate::ui::view::content_actions::ContentActionOrigin>,
) -> bool {
    current == result
}

fn finish_retryable_confirm_failure(
    world: &mut World,
    origin: Option<crate::ui::view::content_actions::ContentActionOrigin>,
) {
    let mut state = world.resource_mut::<MusiclistImportState>();
    if !import_result_is_current(state.action_origin, origin) {
        return;
    }
    state.import_confirm_in_flight = false;

    world
        .commands()
        .trigger(warning_event("musiclist-import-confirm-failed"));
}

fn try_begin_import_close(state: &mut MusiclistImportState) -> bool {
    if state.import_request_close_in_flight || state.import_confirm_in_flight {
        return false;
    }
    state.import_request_close_in_flight = true;

    true
}

fn try_begin_import_confirm(state: &mut MusiclistImportState) -> bool {
    if state.import_confirm_in_flight || state.import_request_close_in_flight {
        return false;
    }
    state.import_confirm_in_flight = true;

    true
}

fn should_cancel_draft_on_owner_destroy(state: &MusiclistImportState) -> bool {
    !state.import_confirm_in_flight && !state.import_request_close_in_flight
}

pub(super) fn request_close_import_dialog(
    _ev: On<RequestCloseMusiclistImportDialog>,
    mut commands: Commands,
    mut import_state: ResMut<MusiclistImportState>,
) {
    if import_state.batch.is_some() {
        super::import_batch::close(&mut commands, &mut import_state);
        return;
    }
    if !try_begin_import_close(&mut import_state) {
        return;
    }
    let Some(result) = import_state.pending_draft.clone() else {
        if let Some(origin) = import_state.action_origin.take() {
            commands.trigger(ReportMusiclistImportActionFailed(origin));
        }
        commands.trigger(DismissMusiclistImportDialog);
        return;
    };

    let CreateMusiclistImportDraftReturn::Ready {
        draft_musiclist_id: musiclist_id,
        ..
    } = result
    else {
        let origin = import_state.action_origin.take();
        import_state.pending_draft = None;
        import_state.import_dialog_open = false;
        import_state.import_request_close_in_flight = false;

        commands.trigger(DismissMusiclistImportDialog);
        if let Some(origin) = origin {
            commands.trigger(ReportMusiclistImportActionFailed(origin));
        }
        return;
    };
    let origin = import_state.action_origin;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        match ivk
            .cancel_musiclist_import_draft(CancelMusiclistImportDraftInvoke { musiclist_id })
            .await
        {
            Ok(_) => {
                cq.push(move |world: &mut World| {
                    let mut state = world.resource_mut::<MusiclistImportState>();
                    if !import_result_is_current(state.action_origin, origin) {
                        return;
                    }
                    state.pending_draft = None;
                    state.action_origin = None;
                    state.import_dialog_open = false;
                    state.import_request_close_in_flight = false;

                    world.commands().trigger(DismissMusiclistImportDialog);
                    if let Some(origin) = origin {
                        world.commands().trigger(ReportMusiclistImportActionFailed(origin));
                    }
                });
            }
            Err(error) => {
                tracing::warn!(error = %error, "Failed to cancel musiclist import draft");
                cq.push(move |world: &mut World| {
                    let mut state = world.resource_mut::<MusiclistImportState>();
                    if !import_result_is_current(state.action_origin, origin) {
                        return;
                    }
                    state.import_request_close_in_flight = false;

                    world
                        .commands()
                        .trigger(warning_event("musiclist-import-cancel-failed"));
                });
            }
        }
        Ok(cq)
    }));
}

pub(super) fn close_import_dialog_for_destroyed_owner(
    ev: On<MusiclistImportOwnerDestroyed>,
    mut commands: Commands,
    mut import_state: ResMut<MusiclistImportState>,
) {
    if import_state.action_origin != Some(ev.0) {
        return;
    }

    super::import_batch::owner_destroyed(&mut commands, &mut import_state);
    let should_cancel_draft = should_cancel_draft_on_owner_destroy(&import_state);
    let draft = import_state.pending_draft.take();
    import_state.action_origin = None;
    import_state.import_dialog_open = false;
    import_state.import_request_close_in_flight = false;
    import_state.import_confirm_in_flight = false;

    commands.trigger(DismissMusiclistImportDialog);

    if let Some(CreateMusiclistImportDraftReturn::Ready {
        draft_musiclist_id: musiclist_id,
        ..
    }) = draft.filter(|_| should_cancel_draft)
    {
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            ivk.cancel_musiclist_import_draft(CancelMusiclistImportDraftInvoke { musiclist_id })
                .await?;
            Ok(CommandQueue::default())
        }));
    }
}

pub(super) fn dismiss_import_dialog(
    _ev: On<DismissMusiclistImportDialog>,
    mut commands: Commands,
    import_state: Option<ResMut<MusiclistImportState>>,
    overlays: Query<Entity, With<MusiclistImportDialogOverlay>>,
) {
    if let Some(mut import_state) = import_state {
        import_state.import_dialog_open = false;
        import_state.import_request_close_in_flight = false;
        import_state.import_confirm_in_flight = false;
    }
    for entity in &overlays {
        commands.entity(entity).insert(Visibility::Hidden);
        commands.trigger(DeferredTask::next(move |commands| {
            commands.entity(entity).despawn();
        }));
    }
}

pub(super) fn resolve_import_musiclist_private_back_with_query(
    world: &World,
    overlays: &mut QueryState<Entity, With<MusiclistImportDialogOverlay>>,
) -> PrivateBackReadiness {
    let Some(state) = world.get_resource::<MusiclistImportState>() else {
        return PrivateBackReadiness::Absent;
    };
    let open = state.import_dialog_open || state.pending_draft.is_some();
    let busy = state.import_request_close_in_flight || state.import_confirm_in_flight;
    if busy {
        return PrivateBackReadiness::Block;
    }

    let overlay_exists = overlays.iter(world).next().is_some();
    match (open, overlay_exists) {
        (true, true) | (false, true) => PrivateBackReadiness::Dismiss,
        (true, false) => PrivateBackReadiness::Block,
        (false, false) => PrivateBackReadiness::Absent,
    }
}

pub(super) fn trigger_import_musiclist_private_back(world: &mut World) {
    world.commands().trigger(RequestCloseMusiclistImportDialog);
}

fn confirm_musiclist_import_task(
    musiclist_id: lianyin_share::structs::music_list::MusicListId,
    override_name: Option<String>,
    origin: Option<crate::ui::view::content_actions::ContentActionOrigin>,
    matched_entries: u32,
    skipped_entries: u32,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        match ivk
            .confirm_musiclist_import_draft(ConfirmMusiclistImportDraftInvoke {
                musiclist_id,
                override_name,
            })
            .await
        {
            Ok(_) => {
                cq.push(move |world: &mut World| {
                    let mut state = world.resource_mut::<MusiclistImportState>();
                    if !import_result_is_current(state.action_origin, origin) {
                        return;
                    }
                    state.pending_draft = None;
                    state.action_origin = None;
                    state.import_confirm_in_flight = false;
                    state.import_dialog_open = false;

                    world.commands().trigger(DismissMusiclistImportDialog);
                    if let Some(origin) = origin {
                        world.commands().trigger(ReportMusiclistImportActionSucceeded(origin));
                    }
                    let i18n = world.resource::<crate::i18n::I18n>();
                    let mut args = FluentArgs::new();
                    args.set("imported", i64::from(matched_entries));
                    args.set("skipped", i64::from(skipped_entries));
                    let message = i18n.t_args("musiclist-import-result", &args);
                    world.commands().trigger(ShowToast::success(message).duration_ms(5000));
                });
            }
            Err(_) => {
                tracing::warn!("Failed to confirm musiclist import draft");
                cq.push(move |world: &mut World| finish_retryable_confirm_failure(world, origin));
            }
        }
        Ok(cq)
    })
}

pub(super) fn open_import_dialog(
    _ev: On<OpenMusiclistImportDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    mut import_state: ResMut<MusiclistImportState>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let i18n = i18n.clone();
    let Some(result) = import_state.pending_draft.clone() else {
        return;
    };
    let projection = import_dialog_projection(&result);
    let visible_skip_breakdown = projection.visible_skip_breakdown.clone();
    let preview = projection.preview.clone();
    import_state.import_dialog_open = true;

    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        commands.trigger(RequestCloseMusiclistImportDialog);
        return;
    };

    let title = i18n.t("musiclist-import-draft");
    let field_name = i18n.t("musiclist-field-name");
    let placeholder = i18n.t("musiclist-name-placeholder");
    let close_label = i18n.t(projection.close_label_key);
    let confirm_label = i18n.t("musiclist-import-confirm");

    let mut format_args = FluentArgs::new();
    format_args.set("format", format_label(&i18n, &preview.detected_format));
    let format_value = i18n.t_args("musiclist-import-format-value", &format_args);

    let mut total_args = FluentArgs::new();
    total_args.set("count", i64::from(preview.total_entries));
    let total_value = i18n.t_args("musiclist-import-count-value", &total_args);

    let mut matched_args = FluentArgs::new();
    matched_args.set("count", i64::from(preview.matched_entries));
    let matched_value = i18n.t_args("musiclist-import-count-value", &matched_args);

    let mut skipped_args = FluentArgs::new();
    skipped_args.set("count", i64::from(preview.skipped_entries));
    let skipped_value = i18n.t_args("musiclist-import-count-value", &skipped_args);

    // Not-in-library is a subset of the backend's skipped total, not an additional failure count.
    let mut unmatched_args = FluentArgs::new();
    let unmatched = preview
        .skip_breakdown
        .iter()
        .find(|item| item.reason == PlaylistImportSkipReason::NotInLibrary)
        .map_or(0, |item| item.count);
    unmatched_args.set("count", i64::from(unmatched));
    let unmatched_value = i18n.t_args("musiclist-import-count-value", &unmatched_args);

    let breakdown_items = if visible_skip_breakdown.is_empty() {
        vec![i18n.t("musiclist-import-none")]
    } else {
        visible_skip_breakdown
            .iter()
            .map(|(reason, count)| {
                let mut count_args = FluentArgs::new();
                count_args.set("reason", skip_reason_label(&i18n, reason));
                count_args.set("count", i64::from(*count));
                i18n.t_args("musiclist-import-skip-breakdown-item", &count_args)
            })
            .collect()
    };

    let sample_items = if preview.skipped_samples.is_empty() {
        vec![i18n.t("musiclist-import-none")]
    } else {
        preview
            .skipped_samples
            .iter()
            .map(|sample| {
                let mut sample_args = FluentArgs::new();
                sample_args.set("display", sample.display.clone());
                sample_args.set("reason", skip_reason_label(&i18n, &sample.reason));
                i18n.t_args("musiclist-import-skipped-sample-item", &sample_args)
            })
            .collect()
    };

    let guidance = projection.guidance_key.map(|key| i18n.t(key));
    let title_warning = projection.title_warning_count.map(|count| {
        let mut args = FluentArgs::new();
        args.set("count", i64::from(count));
        i18n.t_args("musiclist-import-title-match-warning", &args)
    });
    let confirm_summary = projection.confirm_summary_key.map(|key| i18n.t(key));
    let show_name_editor = projection.show_name_editor;
    let show_confirm = projection.show_confirm;

    let slots = import_shell(&mut commands, popup_layer);
    commands
        .entity(slots.header)
        .insert(ui_widget::design_system::dialog_heading(
            title,
            i18n.t("close"),
            icons.icons.x(),
        ));
    commands.entity(slots.body).insert(children![(
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |content: &mut ChildSpawner| {
            if show_name_editor {
                content.spawn(ui_widget::dialog_field(
                    field_name.as_str(),
                    (
                        MusiclistImportNameInput,
                        ui_widget::text_input_with_props(ui_widget::TextInputProps {
                            placeholder,
                            initial_value: preview.suggested_name.clone(),
                            ..crate::ui::widget::user_text_input::optional_name()
                        }),
                    ),
                ));
            }
            if let Some(guidance) = guidance {
                content.spawn((
                    Text::new(guidance),
                    (
                        TextFont {
                            font_size: bevy::text::FontSize::Px(14.0),
                            ..default()
                        },
                        bevy::text::LineHeight::Px(20.0),
                    ),
                    ThemeTextColor(tokens::TEXT_SECONDARY),
                ));
            }
            if let Some(title_warning) = title_warning {
                content.spawn((
                    Text::new(title_warning),
                    (
                        TextFont {
                            font_size: bevy::text::FontSize::Px(14.0),
                            ..default()
                        },
                        bevy::text::LineHeight::Px(20.0),
                    ),
                    ThemeTextColor(tokens::TEXT_SECONDARY),
                ));
            }
            content.spawn((
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(8.0),
                    column_gap: Val::Px(8.0),
                    border: UiRect::vertical(Val::Px(1.0)),
                    padding: UiRect::axes(Val::Px(4.0), Val::Px(16.0)),
                    ..default()
                },
                ThemeBackgroundColor(tokens::BG_CARD),
                ThemeBorderColor(tokens::BORDER),
                children![
                    summary_row(i18n.t("musiclist-import-format"), format_value),
                    summary_row(i18n.t("musiclist-import-total-entries"), total_value),
                    summary_row(i18n.t("musiclist-import-matched-entries"), matched_value),
                    summary_row(i18n.t("musiclist-import-skipped-entries"), skipped_value),
                    summary_row(i18n.t("musiclist-import-unmatched-subset"), unmatched_value),
                ],
            ));
            content.spawn(section_card(i18n.t("musiclist-import-skip-breakdown"), breakdown_items));
            content.spawn(section_card(i18n.t("musiclist-import-skipped-samples"), sample_items));
            if let Some(confirm_summary) = confirm_summary {
                content.spawn((
                    Text::new(confirm_summary),
                    (
                        TextFont {
                            font_size: bevy::text::FontSize::Px(14.0),
                            ..default()
                        },
                        bevy::text::LineHeight::Px(20.0),
                    ),
                    ThemeTextColor(tokens::TEXT_SECONDARY),
                ));
            }
        })),
    ),]);
    commands
        .entity(slots.footer)
        .insert(Children::spawn(SpawnWith(move |actions: &mut ChildSpawner| {
            actions.spawn((
                ui_widget::design_system::labelled_button(
                    (close_label).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                bevy::ui_widgets::observe(|_ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(RequestCloseMusiclistImportDialog);
                }),
            ));
            if show_confirm {
                actions.spawn((
                    ui_widget::design_system::labelled_button(
                        (confirm_label).into(),
                        ui_widget::design_system::ButtonKind::Primary,
                        None,
                    ),
                    bevy::ui_widgets::observe(
                        move |_ev: On<Activate>,
                              mut commands: Commands,
                              text_inputs: Query<&ui_widget::TextInputValue, With<MusiclistImportNameInput>>,
                              mut import_state: ResMut<MusiclistImportState>,
                              i18n: Res<crate::i18n::I18n>| {
                            if import_state.import_confirm_in_flight || import_state.import_request_close_in_flight {
                                return;
                            }
                            let Some(CreateMusiclistImportDraftReturn::Ready {
                                draft_musiclist_id: musiclist_id,
                                preview,
                            }) = import_state.pending_draft.clone()
                            else {
                                commands.trigger(DismissMusiclistImportDialog);
                                return;
                            };
                            let override_name = if show_name_editor {
                                let Ok(input) = text_inputs.single() else { return };
                                match lianyin_share::user_text::normalize_optional_name(&input.0) {
                                    Ok(value) if !value.is_empty() => Some(value),
                                    Ok(_) => None,
                                    Err(_) => {
                                        crate::ui::widget::user_text_input::show_invalid_warning(&mut commands, &i18n);
                                        return;
                                    }
                                }
                            } else {
                                None
                            };
                            if !try_begin_import_confirm(&mut import_state) {
                                return;
                            }
                            let matched_entries = preview.matched_entries;
                            let skipped_entries = preview.skipped_entries;
                            let origin = import_state.action_origin;

                            commands.trigger(confirm_musiclist_import_task(
                                musiclist_id,
                                override_name,
                                origin,
                                matched_entries,
                                skipped_entries,
                            ));
                        },
                    ),
                ));
            }
        })));
}

pub(super) fn import_shell(commands: &mut Commands, layer: Entity) -> ui_widget::design_system::DialogShell {
    let (root, _, slots) = ui_widget::spawn_task_dialog_slots(commands, layer, 680.0, 720.0);
    commands
        .entity(root)
        .insert((
            Name::new("MusiclistImportDialogOverlay"),
            MusiclistImportDialogOverlay,
            ui_widget::ManagedDialogClose,
        ))
        .observe(|_: On<ui_widget::RequestDialogClose>, mut commands: Commands| {
            commands.trigger(RequestCloseMusiclistImportDialog);
        });
    slots
}

#[cfg(test)]
mod tests {
    use bevy::prelude::*;
    use lianyin_share::structs::{
        invoke::{
            ConfirmMusiclistImportDraftReturn, CreateMusiclistImportDraftReturn, Ivk, PlaylistImportFormat,
            PlaylistImportPreview, PlaylistImportSkipCount, PlaylistImportSkipReason,
        },
        music_list::MusicList,
    };

    use super::{
        DismissMusiclistImportDialog, MusiclistImportDialogOverlay, MusiclistImportState,
        RequestCloseMusiclistImportDialog, confirm_musiclist_import_task, dismiss_import_dialog,
        import_dialog_projection, import_result_is_current, request_close_import_dialog,
        should_cancel_draft_on_owner_destroy, try_begin_import_close, try_begin_import_confirm,
    };

    fn preview() -> PlaylistImportPreview {
        PlaylistImportPreview {
            detected_format: PlaylistImportFormat::M3u8,
            suggested_name: "Round trip".to_string(),
            total_entries: 5,
            matched_entries: 1,
            title_matched_entries: 1,
            duplicate_entries: 0,
            remote_url_entries: 0,
            invalid_entries: 0,
            skipped_entries: 4,
            skip_breakdown: vec![
                PlaylistImportSkipCount {
                    reason: PlaylistImportSkipReason::AmbiguousMatch,
                    count: 1,
                },
                PlaylistImportSkipCount {
                    reason: PlaylistImportSkipReason::NotInLibrary,
                    count: 2,
                },
                PlaylistImportSkipCount {
                    reason: PlaylistImportSkipReason::LibraryPathMissing,
                    count: 1,
                },
                PlaylistImportSkipCount {
                    reason: PlaylistImportSkipReason::InvalidEntry,
                    count: 0,
                },
            ],
            skipped_samples: Vec::new(),
            warnings: Vec::new(),
        }
    }

    #[test]
    fn musiclist_import_preview_projection_ready_and_no_matches_keep_distinct_actions_and_guidance() {
        let ready = CreateMusiclistImportDraftReturn::Ready {
            draft_musiclist_id: "draft-a".to_string(),
            preview: preview(),
        };
        let ready = import_dialog_projection(&ready);
        assert_eq!(ready.draft_musiclist_id, Some("draft-a"));
        assert!(ready.show_name_editor);
        assert!(ready.show_confirm);
        assert_eq!(ready.close_label_key, "cancel");
        assert_eq!(ready.title_warning_count, Some(1));
        assert_eq!(ready.confirm_summary_key, Some("musiclist-import-confirm-summary"));
        assert_eq!(ready.visible_skip_breakdown.len(), 3);
        assert!(
            ready
                .visible_skip_breakdown
                .iter()
                .any(|(reason, _)| **reason == PlaylistImportSkipReason::AmbiguousMatch)
        );

        for (library_empty, expected_key) in [
            (true, "musiclist-import-no-matches-library-empty"),
            (false, "musiclist-import-no-matches-library-nonempty"),
        ] {
            let mut no_match_preview = preview();
            no_match_preview.matched_entries = 0;
            no_match_preview.title_matched_entries = 0;
            no_match_preview.skipped_entries = 5;
            no_match_preview.skip_breakdown[1].count = 3;
            let no_matches = CreateMusiclistImportDraftReturn::NoMatches {
                preview: no_match_preview,
                library_empty,
            };
            let no_matches = import_dialog_projection(&no_matches);
            assert_eq!(no_matches.draft_musiclist_id, None);
            assert!(!no_matches.show_name_editor);
            assert!(!no_matches.show_confirm);
            assert_eq!(no_matches.close_label_key, "close");
            assert_eq!(no_matches.guidance_key, Some(expected_key));
            assert_eq!(no_matches.title_warning_count, None);
            assert_eq!(no_matches.confirm_summary_key, None);
        }
    }
    use crate::{
        i18n::build_i18n,
        invoke_sender::InvokeSender,
        plugin::async_task::AsyncTaskPlugin,
        ui::{
            ui_event::WarningEvent,
            view::content_actions::{
                ContentActionOrigin, ContentActionsPlugin, MusiclistImportActionSucceeded, MusiclistImportPathSelected,
                RequestMusiclistImport, musiclist_import_origin_is_current,
            },
            widget::folder_browser::{BrowserSelected, PathBrowserPurpose},
        },
    };

    #[derive(Resource, Default)]
    struct ImportTestSignals {
        origin: Option<ContentActionOrigin>,
        accepted_successes: usize,
        warnings: usize,
    }

    fn import_action_test_app() -> App {
        let mut app = App::new();
        app.add_plugins(ContentActionsPlugin)
            .init_resource::<MusiclistImportState>()
            .init_resource::<ImportTestSignals>()
            .insert_resource(build_i18n("en"))
            .add_observer(
                |ev: On<MusiclistImportPathSelected>, mut signals: ResMut<ImportTestSignals>| {
                    signals.origin = Some(ev.origin);
                },
            )
            .add_observer(
                |_: On<MusiclistImportActionSucceeded>, mut signals: ResMut<ImportTestSignals>| {
                    signals.accepted_successes += 1;
                },
            )
            .add_observer(|_: On<WarningEvent>, mut signals: ResMut<ImportTestSignals>| {
                signals.warnings += 1;
            });
        app.update();
        app
    }

    #[derive(Resource, Default)]
    struct ImportConfirmTasks(Vec<crate::plugin::AsyncTask>);

    #[tokio::test]
    async fn import_confirm_reads_its_name_while_a_hidden_source_input_exists() {
        // T2: production dialog, edited field, button observer and typed Invoke boundary.
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .add_plugins(crate::ui::popup::PopupPlugin)
            .insert_resource(crate::ui::viewport::ViewportSize::Medium)
            .insert_resource(build_i18n("en"))
            .init_resource::<MusiclistImportState>()
            .init_resource::<ImportConfirmTasks>()
            .add_observer(super::open_import_dialog)
            .add_observer(
                |mut event: On<crate::plugin::AsyncTask>, mut tasks: ResMut<ImportConfirmTasks>| {
                    tasks.0.push(crate::plugin::AsyncTask(event.0.take()));
                },
            );
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons });
        app.world_mut().spawn((
            ui_widget::TextInputValue("Hidden search keyword".into()),
            Visibility::Hidden,
        ));
        app.world_mut().spawn(crate::ui::popup::PopupLayer);
        app.world_mut().resource_mut::<MusiclistImportState>().pending_draft =
            Some(CreateMusiclistImportDraftReturn::Ready {
                draft_musiclist_id: "draft-a".into(),
                preview: preview(),
            });
        app.world_mut().trigger(super::super::OpenMusiclistImportDialog);
        app.world_mut().flush();
        let overlay = app
            .world_mut()
            .query_filtered::<Entity, With<MusiclistImportDialogOverlay>>()
            .single(app.world())
            .expect("production import dialog opens");
        let field = {
            let mut children = app.world_mut().query::<&Children>();
            children
                .query(app.world())
                .iter_descendants(overlay)
                .find(|entity| app.world().get::<ui_widget::TextInputValue>(*entity).is_some())
                .expect("import dialog owns its name field")
        };
        app.world_mut().get_mut::<ui_widget::TextInputValue>(field).unwrap().0 = "Chosen import name".into();
        app.insert_resource(crate::ui::viewport::ViewportSize::Compact);
        app.update();
        assert!(app.world().get_entity(overlay).is_ok());
        assert_eq!(
            app.world().get::<ui_widget::TextInputValue>(field).unwrap().0,
            "Chosen import name"
        );
        assert!(app.world().resource::<ImportConfirmTasks>().0.is_empty());
        let confirm_label = app
            .world()
            .resource::<crate::i18n::I18n>()
            .t("musiclist-import-confirm");
        let confirm = {
            let mut buttons = app
                .world_mut()
                .query_filtered::<Entity, (With<bevy::ui_widgets::Button>, Without<MusiclistImportDialogOverlay>)>();
            let mut children = app.world_mut().query::<&Children>();
            buttons
                .iter(app.world())
                .find(|button| {
                    children.query(app.world()).iter_descendants(*button).any(|child| {
                        app.world()
                            .get::<Text>(child)
                            .is_some_and(|text| text.0 == confirm_label)
                    })
                })
                .expect("production confirm button exists")
        };
        app.world_mut().trigger(bevy::ui_widgets::Activate { entity: confirm });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<ImportConfirmTasks>().0);
        assert_eq!(tasks.len(), 1);
        let run = tasks.pop().unwrap().0.take().unwrap();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::ConfirmMusiclistImportDraft(reply, params) = ivk_rx.recv().await.expect("confirm invokes backend")
        else {
            panic!("expected import confirmation");
        };
        assert_eq!(params.musiclist_id, "draft-a");
        assert_eq!(params.override_name.as_deref(), Some("Chosen import name"));
        reply
            .send(Ok(ConfirmMusiclistImportDraftReturn {
                musiclist: MusicList::default(),
            }))
            .unwrap();
        invocation.await.unwrap().unwrap();
    }

    #[test]
    fn musiclist_import_request_late_cancel_or_confirm_result_cannot_replace_new_origin() {
        let old = ContentActionOrigin {
            owner: Entity::from_bits(1),
            generation: 1,
        };
        let new = ContentActionOrigin {
            owner: Entity::from_bits(2),
            generation: 2,
        };

        assert!(!import_result_is_current(Some(new), Some(old)));
        assert!(import_result_is_current(Some(new), Some(new)));
    }

    #[tokio::test]
    async fn committed_import_survives_source_loss_and_reports_success() {
        let mut app = import_action_test_app();
        app.add_observer(super::close_import_dialog_for_destroyed_owner);
        let owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic.m3u8".into(),
        });
        app.update();
        let origin = app.world().resource::<ImportTestSignals>().origin.unwrap();
        {
            let mut state = app.world_mut().resource_mut::<MusiclistImportState>();
            state.action_origin = Some(origin);
            assert!(try_begin_import_confirm(&mut state));
        }
        app.world_mut().despawn(owner);
        app.update();
        assert!(musiclist_import_origin_is_current(app.world(), origin));
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let reply = tokio::spawn(async move {
            let Ivk::ConfirmMusiclistImportDraft(reply, _) = rx.recv().await.unwrap() else {
                panic!("confirm");
            };
            reply
                .send(Ok(ConfirmMusiclistImportDraftReturn {
                    musiclist: MusicList::default(),
                }))
                .unwrap();
        });
        let mut task = confirm_musiclist_import_task("draft-a".into(), None, Some(origin), 1, 0);
        let mut cq = task.0.take().unwrap()(InvokeSender { ivk_tx }).await.unwrap();
        reply.await.unwrap();
        cq.apply(app.world_mut());
        app.update();
        assert_eq!(app.world().resource::<ImportTestSignals>().accepted_successes, 1);
        assert!(app.world().resource::<MusiclistImportState>().action_origin.is_none());
    }

    #[tokio::test]
    async fn musiclist_import_request_confirm_failure_is_retryable_and_never_reports_success() {
        let mut app = import_action_test_app();
        let owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic.m3u8".to_string(),
        });
        app.update();
        let origin = app
            .world()
            .resource::<ImportTestSignals>()
            .origin
            .expect("selected origin");
        {
            let mut state = app.world_mut().resource_mut::<MusiclistImportState>();
            state.action_origin = Some(origin);
            assert!(try_begin_import_confirm(&mut state));
        }

        let mut task = confirm_musiclist_import_task("draft-a".to_string(), None, Some(origin), 0, 0);
        let run = task.0.take().expect("confirm task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("confirm invoke") {
                Ivk::ConfirmMusiclistImportDraft(reply, params) => {
                    assert_eq!(params.musiclist_id, "draft-a");
                    drop(reply);
                }
                _ => panic!("expected ConfirmMusiclistImportDraft"),
            }
        });
        let mut cq = run(InvokeSender { ivk_tx })
            .await
            .expect("confirm failure command queue");
        responder.await.expect("confirm failure responder");
        cq.apply(app.world_mut());
        app.update();

        let state = app.world().resource::<MusiclistImportState>();
        assert!(!state.import_confirm_in_flight);
        assert!(musiclist_import_origin_is_current(app.world(), origin));
        let signals = app.world().resource::<ImportTestSignals>();
        assert_eq!(signals.accepted_successes, 0);
        assert_eq!(signals.warnings, 1);

        {
            let mut state = app.world_mut().resource_mut::<MusiclistImportState>();
            assert!(try_begin_import_confirm(&mut state));
        }
        let mut task = confirm_musiclist_import_task("draft-a".to_string(), None, Some(origin), 0, 0);
        let run = task.0.take().expect("retry confirm task body");
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match ivk_rx.recv().await.expect("retry confirm invoke") {
                Ivk::ConfirmMusiclistImportDraft(reply, _) => reply
                    .send(Ok(ConfirmMusiclistImportDraftReturn {
                        musiclist: MusicList::default(),
                    }))
                    .expect("reply retry confirm"),
                _ => panic!("expected ConfirmMusiclistImportDraft"),
            }
        });
        let mut cq = run(InvokeSender { ivk_tx }).await.expect("retry command queue");
        responder.await.expect("retry responder");
        cq.apply(app.world_mut());
        app.update();
        assert_eq!(app.world().resource::<ImportTestSignals>().accepted_successes, 1);
    }

    #[test]
    fn musiclist_import_request_rejects_duplicate_confirm_and_close_while_busy() {
        let mut state = MusiclistImportState::default();
        assert!(try_begin_import_confirm(&mut state));
        assert!(!try_begin_import_confirm(&mut state));
        assert!(!try_begin_import_close(&mut state));
        assert!(!should_cancel_draft_on_owner_destroy(&state));

        state.import_confirm_in_flight = false;
        assert!(try_begin_import_close(&mut state));
        assert!(!try_begin_import_close(&mut state));
        assert!(!try_begin_import_confirm(&mut state));
        assert!(!should_cancel_draft_on_owner_destroy(&state));
    }

    // T2: this must traverse Bevy observers and the content-action owner lifecycle to prove NoMatches is not success.
    #[test]
    fn musiclist_import_result_owner_current_no_matches_close_releases_origin_without_success() {
        let mut app = import_action_test_app();
        app.add_plugins(AsyncTaskPlugin)
            .add_observer(request_close_import_dialog)
            .add_observer(dismiss_import_dialog);
        let owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner });
        app.world_mut().trigger(BrowserSelected::File {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic.m3u8".to_string(),
        });
        app.update();
        let origin = app
            .world()
            .resource::<ImportTestSignals>()
            .origin
            .expect("selected origin");
        let mut no_match_preview = preview();
        no_match_preview.matched_entries = 0;
        no_match_preview.title_matched_entries = 0;
        no_match_preview.skipped_entries = 5;
        no_match_preview.skip_breakdown[1].count = 3;
        {
            let mut state = app.world_mut().resource_mut::<MusiclistImportState>();
            state.pending_draft = Some(CreateMusiclistImportDraftReturn::NoMatches {
                preview: no_match_preview,
                library_empty: false,
            });
            state.action_origin = Some(origin);
            state.import_dialog_open = true;
        }
        let overlay = app.world_mut().spawn(MusiclistImportDialogOverlay).id();

        app.world_mut().trigger(RequestCloseMusiclistImportDialog);
        app.update();

        let state = app.world().resource::<MusiclistImportState>();
        assert!(state.pending_draft.is_none());
        assert!(state.action_origin.is_none());
        assert!(!state.import_dialog_open);
        assert!(!musiclist_import_origin_is_current(app.world(), origin));
        assert_eq!(app.world().resource::<ImportTestSignals>().accepted_successes, 0);
        assert_eq!(
            app.world().get::<Visibility>(overlay).copied(),
            Some(Visibility::Hidden),
            "the overlay must stop participating in picking before deferred destruction"
        );
        assert!(app.world().get_entity(overlay).is_ok());
        app.update();
        assert!(app.world().get_entity(overlay).is_err());
    }

    #[test]
    fn dismiss_import_dialog_only_removes_import_overlays() {
        let mut app = App::new();
        app.insert_resource(build_i18n("en"))
            .add_plugins(AsyncTaskPlugin)
            .add_observer(dismiss_import_dialog);

        let import_overlay = app
            .world_mut()
            .spawn((MusiclistImportDialogOverlay, Visibility::Inherited))
            .id();
        let other_overlay = app.world_mut().spawn(Name::new("OtherOverlay")).id();

        app.world_mut().commands().trigger(DismissMusiclistImportDialog);
        app.update();

        assert_eq!(
            app.world().get::<Visibility>(import_overlay).copied(),
            Some(Visibility::Hidden)
        );
        assert!(app.world().get_entity(import_overlay).is_ok());
        assert!(app.world().get_entity(other_overlay).is_ok());
        app.update();
        assert!(app.world().get_entity(import_overlay).is_err());
        assert!(app.world().get_entity(other_overlay).is_ok());
    }
}
