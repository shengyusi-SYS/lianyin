use super::startup_frame;
use crate::plugin::svg_icon::ResSvgIcons;
use bevy::prelude::*;
use bevy::ui::Val;
use lianyin_share::structs::{
    bootstrap::{SetupPermissionKind, StartupRecoveryCommand, StartupRecoveryResult},
    lifecycle::{BlockingStartupError, BlockingStartupErrorKind, NetworkStartupFailureReason, StartupRecoveryAction},
};
use tracing::{error, info};
use ui_widget::{TextInputValue, ThemeBackgroundColor, ThemeTextColor, ThemedText, design_system as ds, tokens};

use crate::i18n::I18n;
use crate::lifecycle::{BlockingStartupErrorResource, GuiLifecycleState};
use crate::ui::view::port_input::{ListenPortValidationError, parse_listen_port_input};
use crate::{StartupRecoveryClientResource, plugin::AsyncTask};

pub struct BlockingErrorViewPlugin;

#[derive(Component)]
struct BlockingErrorHostRoot;

#[derive(Component)]
struct IgnorePermissionConfirmation;

#[cfg(target_os = "ios")]
#[derive(Resource, Default)]
struct AwaitingPermissionSettingsReturn {
    left_app: bool,
}

#[derive(Component)]
struct BlockingPortEditForm;

#[derive(Component)]
struct BlockingPortEditInput;

#[derive(Component)]
struct BlockingPortEditValidationText;

#[derive(Component)]
struct BlockingPortEditSubmitButton;

#[derive(Resource, Debug, Clone, PartialEq, Eq)]
struct BlockingPortEditState {
    input: String,
    validation_error: Option<ListenPortValidationError>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ExitRecoveryBehavior {
    Command(StartupRecoveryCommand),
    ProcessExit(i32),
}

impl Plugin for BlockingErrorViewPlugin {
    fn build(&self, app: &mut App) {
        #[cfg(target_os = "ios")]
        app.add_systems(
            Update,
            retry_permission_after_settings.run_if(in_state(GuiLifecycleState::BlockingErrorHost)),
        );
        app.add_systems(
            OnEnter(GuiLifecycleState::BlockingErrorHost),
            (cleanup_setup_before_blocking_error, spawn_blocking_error_host).chain(),
        )
        .add_systems(
            OnExit(GuiLifecycleState::BlockingErrorHost),
            cleanup_blocking_error_host,
        )
        .add_systems(
            Update,
            refresh_blocking_error_host
                .run_if(in_state(GuiLifecycleState::BlockingErrorHost))
                .run_if(blocking_startup_error_resource_changed),
        );
    }
}

fn blocking_startup_error_resource_changed(error: Option<Res<BlockingStartupErrorResource>>) -> bool {
    error.is_some_and(|error| error.is_changed())
}

fn cleanup_setup_before_blocking_error(
    mut commands: Commands,
    setup_container: Query<Entity, With<crate::ui::view::setup::SetupContainer>>,
) {
    for entity in &setup_container {
        commands.entity(entity).despawn();
    }
}

fn spawn_blocking_error_host(
    mut commands: Commands,
    error: Res<BlockingStartupErrorResource>,
    icons: Option<Res<ResSvgIcons>>,
    i18n: Res<I18n>,
    recovery_client: Option<Res<StartupRecoveryClientResource>>,
) {
    let error = &error.error;
    let body = i18n.t(body_key(error));
    let details_label = i18n.t("startup-error-detail-toggle");
    let technical_message = error.technical_message.clone();
    let actions = available_actions(error, recovery_client.as_deref());
    let show_port_edit = port_edit_available(error, recovery_client.as_deref());
    if show_port_edit {
        commands.insert_resource(initial_port_edit_state(error));
    } else {
        commands.remove_resource::<BlockingPortEditState>();
    }

    let logo = icons.as_ref().map(|icons| icons.icons.lianyin_icon());
    commands
        .spawn((
            BlockingErrorHostRoot,
            Name::new("blocking_error_host_root"),
            crate::ui::layout::OrdinarySkinScope,
            Node {
                position_type: PositionType::Absolute,
                width: percent(100),
                height: percent(100),
                ..default()
            },
            ZIndex(50),
            Pickable::IGNORE,
            ThemeBackgroundColor(tokens::WINDOW_BG),
        ))
        .with_children(|root| {
            // Scroll the error page, keeping its confirmation outside that viewport.
            root.spawn((
                ui_widget::EnhancedScroll,
                Node {
                    width: percent(100),
                    height: percent(100),
                    flex_direction: FlexDirection::Column,
                    align_items: AlignItems::Center,
                    overflow: Overflow::scroll_y(),
                    ..default()
                },
            ))
            .with_children(|viewport| {
                viewport.spawn(startup_frame::column()).with_children(|panel| {
                    panel.spawn(startup_frame::brand(i18n.t("startup-app-name"), logo));
                    panel.spawn(startup_frame::heading(i18n.t("startup-error-title")));
                    panel.spawn((
                        Text::new(body),
                        ThemedText,
                        ui_widget::ui_text_font(15.),
                        Node {
                            margin: UiRect::top(px(10)),
                            flex_shrink: 0.,
                            ..default()
                        },
                        bevy::text::LineHeight::RelativeToFont(1.65),
                        ThemeTextColor(tokens::TEXT_SECONDARY),
                    ));
                    panel
                        .spawn(Node {
                            flex_direction: FlexDirection::Column,
                            flex_shrink: 0.,
                            row_gap: px(24),
                            margin: UiRect::top(px(24)),
                            ..default()
                        })
                        .with_children(|body| {
                            spawn_missing_permission_list(body, &i18n, error);
                            if show_port_edit {
                                spawn_port_edit_form(body, &i18n, error, recovery_client.as_deref().cloned());
                            }
                            if !technical_message.is_empty() {
                                body.spawn(startup_group(details_label)).with_child((
                                    Text::new(technical_message),
                                    ThemedText,
                                    ui_widget::ui_text_font(12.),
                                    bevy::text::LineHeight::RelativeToFont(1.625),
                                    TextLayout::linebreak(LineBreak::WordOrCharacter),
                                    ThemeTextColor(tokens::TEXT_SECONDARY),
                                ));
                            }
                        });
                    panel
                        .spawn((
                            Node {
                                flex_wrap: FlexWrap::Wrap,
                                row_gap: px(8),
                                column_gap: px(8),
                                flex_shrink: 0.,
                                align_items: AlignItems::Center,
                                margin: UiRect::top(px(28)),
                                ..default()
                            },
                            crate::plugin::safe_area::ToastAnchor::SetupFooter,
                        ))
                        .with_children(|actions_row| {
                            for action in actions {
                                let kind = match action {
                                    StartupRecoveryAction::Retry
                                    | StartupRecoveryAction::RequestPermission
                                    | StartupRecoveryAction::OpenSystemSettings => ds::ButtonKind::Primary,
                                    StartupRecoveryAction::Exit => ds::ButtonKind::Ghost,
                                    _ => ds::ButtonKind::Secondary,
                                };
                                let button = ds::touch_button(i18n.t(action_key(&action)), kind, None);
                                let error = error.clone();
                                let recovery_client = recovery_client.as_deref().cloned();
                                actions_row.spawn(button).observe(
                                    move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                                        handle_recovery_action(
                                            &mut commands,
                                            action.clone(),
                                            error.clone(),
                                            recovery_client.clone(),
                                        );
                                    },
                                );
                            }
                        });
                });
            });
        });
}

fn startup_group(label: String) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: px(8),
            padding: UiRect::all(px(16)),
            border_radius: BorderRadius::all(px(12)),
            ..default()
        },
        ThemeBackgroundColor(tokens::BG_CARD),
        children![(
            Text::new(label),
            ThemedText,
            ui_widget::ui_text_font(14.).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
            ThemeTextColor(tokens::TEXT_PRIMARY)
        )],
    )
}

fn refresh_blocking_error_host(
    mut commands: Commands,
    roots: Query<Entity, With<BlockingErrorHostRoot>>,
    error: Res<BlockingStartupErrorResource>,
    icons: Option<Res<ResSvgIcons>>,
    i18n: Res<I18n>,
    recovery_client: Option<Res<StartupRecoveryClientResource>>,
) {
    for entity in &roots {
        commands.entity(entity).despawn();
    }
    spawn_blocking_error_host(commands, error, icons, i18n, recovery_client);
}

fn available_actions(
    error: &BlockingStartupError,
    recovery_client: Option<&StartupRecoveryClientResource>,
) -> Vec<StartupRecoveryAction> {
    error
        .recovery_actions
        .iter()
        .filter(|action| {
            **action != StartupRecoveryAction::EditPort
                && (**action == StartupRecoveryAction::Exit
                    || recovery_client.is_some_and(|client| {
                        startup_recovery_handler_available(client)
                            && recovery_command_for_action(action, error).is_some()
                    }))
        })
        .cloned()
        .collect()
}

fn port_edit_available(error: &BlockingStartupError, recovery_client: Option<&StartupRecoveryClientResource>) -> bool {
    port_edit_supported(error) && recovery_client.is_some_and(startup_recovery_handler_available)
}

fn port_edit_supported(error: &BlockingStartupError) -> bool {
    error.recovery_actions.contains(&StartupRecoveryAction::EditPort)
        && matches!(error.kind, BlockingStartupErrorKind::NetworkStartupFailed { .. })
}

fn initial_port_edit_state(error: &BlockingStartupError) -> BlockingPortEditState {
    let input = network_error_port(error).map(|p| p.to_string()).unwrap_or_default();
    BlockingPortEditState {
        input,
        validation_error: None,
    }
}

fn parse_port_edit_command(input: &str) -> Result<StartupRecoveryCommand, ListenPortValidationError> {
    let port = parse_listen_port_input(input)?;
    Ok(StartupRecoveryCommand::EditPort { port })
}

fn spawn_port_edit_form(
    panel: &mut ChildSpawnerCommands,
    i18n: &I18n,
    error: &BlockingStartupError,
    recovery_client: Option<StartupRecoveryClientResource>,
) {
    let initial = initial_port_edit_state(error);
    let title = i18n.t("startup-error-port-edit-title");
    let port_label = i18n.t("startup-error-port-edit-port-label");
    let placeholder = i18n.t("startup-error-port-edit-port-placeholder");
    let note = i18n.t("settings-network-listen-port-edit-note");
    let submit_label = i18n.t("startup-error-port-edit-submit");

    panel
        .spawn((
            BlockingPortEditForm,
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: Val::Px(12.0),
                column_gap: Val::Px(12.0),
                padding: UiRect::all(Val::Px(16.0)),
                border_radius: BorderRadius::all(Val::Px(12.0)),
                border: UiRect::all(Val::Px(1.0)),
                ..default()
            },
            ui_widget::ThemeBorderColor(ui_widget::tokens::BORDER),
        ))
        .with_children(|form| {
            form.spawn((
                Text::new(title),
                TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    weight: bevy::text::FontWeight::BOLD,
                    ..default()
                },
                ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_PRIMARY),
            ));
            form.spawn((
                Text::new(port_label),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    ..default()
                },
                ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_TERTIARY),
            ));
            form.spawn((
                BlockingPortEditInput,
                ui_widget::text_input_with_props(ui_widget::TextInputProps {
                    placeholder,
                    initial_value: initial.input.clone(),
                    ..crate::ui::widget::user_text_input::port()
                }),
            ));
            form.spawn((
                Text::new(note),
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_SECONDARY),
            ));
            form.spawn((
                BlockingPortEditValidationText,
                Text::new(""),
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_SECONDARY),
            ));
            form.spawn((Node {
                flex_wrap: FlexWrap::Wrap,
                row_gap: Val::Px(12.0),
                column_gap: Val::Px(12.0),
                align_items: AlignItems::Center,
                ..default()
            },))
                .with_children(|row| {
                    let client = recovery_client.clone();
                    row.spawn((
                        BlockingPortEditSubmitButton,
                        ui_widget::design_system::labelled_button(
                            (submit_label).into(),
                            ui_widget::design_system::ButtonKind::Primary,
                            None,
                        ),
                    ))
                    .observe(
                        move |_trigger: On<ui_widget::TapActivate>,
                              mut commands: Commands,
                              mut state: ResMut<BlockingPortEditState>,
                              input_q: Query<&TextInputValue, With<BlockingPortEditInput>>,
                              mut validation_q: Query<&mut Text, With<BlockingPortEditValidationText>>,
                              i18n: Res<I18n>| {
                            handle_port_edit_submit(
                                &mut commands,
                                &mut state,
                                &input_q,
                                &mut validation_q,
                                &i18n,
                                client.clone(),
                            );
                        },
                    );
                });
        });
}

fn spawn_missing_permission_list(panel: &mut ChildSpawnerCommands, i18n: &I18n, error: &BlockingStartupError) {
    let missing = sorted_missing_runtime_permissions(error);
    if missing.is_empty() {
        return;
    }

    panel
        .spawn(startup_group(i18n.t("startup-error-permission-missing-title")))
        .with_children(|list| {
            for kind in missing {
                list.spawn((
                    Text::new(i18n.t(permission_label_key(kind))),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_SECONDARY),
                ));
            }
        });
}

fn handle_port_edit_submit(
    commands: &mut Commands,
    state: &mut BlockingPortEditState,
    input_q: &Query<&TextInputValue, With<BlockingPortEditInput>>,
    validation_q: &mut Query<&mut Text, With<BlockingPortEditValidationText>>,
    i18n: &I18n,
    recovery_client: Option<StartupRecoveryClientResource>,
) {
    let Some(input) = input_q.iter().next() else {
        error!("Port edit submit ignored because input entity is missing");
        return;
    };
    state.input = input.0.clone();
    match parse_port_edit_command(&state.input) {
        Ok(command) => {
            state.validation_error = None;
            update_port_edit_validation_text(validation_q, String::new());
            send_recovery_command(commands, command, recovery_client);
        }
        Err(validation_error) => {
            state.validation_error = Some(validation_error);
            update_port_edit_validation_text(validation_q, i18n.t(port_edit_validation_key(validation_error)));
        }
    }
}

fn update_port_edit_validation_text(
    validation_q: &mut Query<&mut Text, With<BlockingPortEditValidationText>>,
    message: String,
) {
    for mut text in validation_q.iter_mut() {
        text.0 = message.clone();
    }
}

fn handle_recovery_action(
    commands: &mut Commands,
    action: StartupRecoveryAction,
    error: BlockingStartupError,
    recovery_client: Option<StartupRecoveryClientResource>,
) {
    if action == StartupRecoveryAction::IgnoreLocalNetworkPermission {
        if let Some(client) = recovery_client {
            commands.queue(move |world: &mut World| show_ignore_permission_confirmation(world, client));
        }
        return;
    }
    if action == StartupRecoveryAction::Exit {
        match exit_recovery_behavior(recovery_client.as_ref()) {
            ExitRecoveryBehavior::Command(command) => {
                send_recovery_command(commands, command, recovery_client);
            }
            ExitRecoveryBehavior::ProcessExit(code) => {
                std::process::exit(code);
            }
        }
        return;
    }

    let Some(client) = recovery_client else {
        info!(?action, "Ignoring startup recovery action without recovery client");
        return;
    };
    let Some(command) = recovery_command_for_action(&action, &error) else {
        info!(?action, "Ignoring unavailable startup recovery action");
        return;
    };

    #[cfg(target_os = "ios")]
    if action == StartupRecoveryAction::OpenSystemSettings {
        commands.init_resource::<AwaitingPermissionSettingsReturn>();
    }
    send_recovery_command(commands, command, Some(client));
}

#[cfg(target_os = "ios")]
fn retry_permission_after_settings(
    mut commands: Commands,
    mut focus: MessageReader<bevy::window::WindowFocused>,
    awaiting: Option<ResMut<AwaitingPermissionSettingsReturn>>,
    client: Option<Res<StartupRecoveryClientResource>>,
) {
    let Some(mut awaiting) = awaiting else {
        focus.clear();
        return;
    };
    for event in focus.read() {
        if !event.focused {
            awaiting.left_app = true;
        } else if awaiting.left_app {
            commands.remove_resource::<AwaitingPermissionSettingsReturn>();
            send_recovery_command(
                &mut commands,
                StartupRecoveryCommand::RetryActivation,
                client.as_deref().cloned(),
            );
            break;
        }
    }
}

fn show_ignore_permission_confirmation(world: &mut World, client: StartupRecoveryClientResource) {
    use bevy::ecs::spawn::SpawnWith;

    let Ok(root) = world
        .query_filtered::<Entity, With<BlockingErrorHostRoot>>()
        .single(world)
    else {
        return;
    };
    if world
        .query_filtered::<Entity, With<IgnorePermissionConfirmation>>()
        .iter(world)
        .next()
        .is_some()
    {
        return;
    }
    let i18n = world.resource::<I18n>();
    let title = i18n.t("startup-error-action-ignore-this-run");
    let message = i18n.t("startup-error-ignore-this-run-confirmation");
    let cancel = i18n.t("cancel");
    let confirm = i18n.t("setup-continue");
    let icon = world.resource::<crate::plugin::svg_icon::ResSvgIcons>().icons.x();
    ui_widget::spawn_dialog_with_footer(
        &mut world.commands(),
        root,
        &title,
        420.0,
        icon,
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn((
                IgnorePermissionConfirmation,
                Text::new(message),
                ThemedText,
                ui_widget::ui_text_font(14.),
                bevy::text::LineHeight::RelativeToFont(1.5),
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ));
        }),
        Some(SpawnWith(move |footer: &mut ChildSpawner| {
            footer.spawn((
                ds::touch_button(cancel, ds::ButtonKind::Ghost, None),
                bevy::ui_widgets::observe(|event: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: event.entity });
                }),
            ));
            footer.spawn((
                ds::touch_button(confirm, ds::ButtonKind::Primary, None),
                bevy::ui_widgets::observe(move |event: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: event.entity });
                    send_recovery_command(
                        &mut commands,
                        StartupRecoveryCommand::IgnoreLocalNetworkPermission,
                        Some(client.clone()),
                    );
                }),
            ));
        })),
    );
}

fn exit_recovery_behavior(recovery_client: Option<&StartupRecoveryClientResource>) -> ExitRecoveryBehavior {
    if recovery_client.is_some_and(startup_recovery_handler_available) {
        ExitRecoveryBehavior::Command(StartupRecoveryCommand::Exit)
    } else {
        ExitRecoveryBehavior::ProcessExit(1)
    }
}

fn startup_recovery_handler_available(recovery_client: &StartupRecoveryClientResource) -> bool {
    !recovery_client.0.is_closed()
}

fn send_recovery_command(
    commands: &mut Commands,
    command: StartupRecoveryCommand,
    recovery_client: Option<StartupRecoveryClientResource>,
) {
    let Some(client) = recovery_client else {
        info!(?command, "Ignoring startup recovery command without recovery client");
        return;
    };

    commands.trigger(AsyncTask::spawn(async move |_ivk| {
        match client.0.send(command).await {
            Ok(StartupRecoveryResult::Exiting) => {
                std::process::exit(1);
            }
            Ok(_) => {}
            Err(err) => {
                error!(error = %err, "Startup recovery command failed");
            }
        }
        Ok(bevy::ecs::world::CommandQueue::default())
    }));
}

fn recovery_command_for_action(
    action: &StartupRecoveryAction,
    error: &BlockingStartupError,
) -> Option<StartupRecoveryCommand> {
    match action {
        StartupRecoveryAction::Retry if retry_activation_supported(error) => {
            Some(StartupRecoveryCommand::RetryActivation)
        }
        StartupRecoveryAction::Retry => None,
        StartupRecoveryAction::EditPort => None,
        StartupRecoveryAction::IgnoreLocalNetworkPermission => {
            Some(StartupRecoveryCommand::IgnoreLocalNetworkPermission)
        }
        StartupRecoveryAction::RequestPermission => {
            first_missing_runtime_permission(error).map(|kind| StartupRecoveryCommand::RequestPermission { kind })
        }
        StartupRecoveryAction::OpenSystemSettings => {
            first_missing_runtime_permission(error).map(|kind| StartupRecoveryCommand::OpenSystemSettings { kind })
        }
        StartupRecoveryAction::Exit => Some(StartupRecoveryCommand::Exit),
    }
}

fn retry_activation_supported(error: &BlockingStartupError) -> bool {
    !matches!(
        error.kind,
        BlockingStartupErrorKind::SetupSubmitFailed { .. } | BlockingStartupErrorKind::ActivationTimedOut
    )
}

fn network_error_port(error: &BlockingStartupError) -> Option<u16> {
    match &error.kind {
        BlockingStartupErrorKind::NetworkStartupFailed { port, .. } => *port,
        _ => None,
    }
}

fn first_missing_runtime_permission(error: &BlockingStartupError) -> Option<SetupPermissionKind> {
    sorted_missing_runtime_permissions(error).into_iter().next()
}

fn sorted_missing_runtime_permissions(error: &BlockingStartupError) -> Vec<SetupPermissionKind> {
    let BlockingStartupErrorKind::RequiredRuntimePermissionsMissing { missing } = &error.kind else {
        return Vec::new();
    };
    [
        SetupPermissionKind::LocalNetwork,
        SetupPermissionKind::MediaNotifications,
        SetupPermissionKind::Storage,
    ]
    .into_iter()
    .filter(|kind| missing.contains(kind))
    .collect()
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::bootstrap::StartupRecoveryClient;
    use lianyin_share::structs::lifecycle::{
        BlockingErrorOrigin, BlockingErrorStage, NetworkStartupFailureReason, NetworkStartupOperation,
    };
    use tokio::sync::mpsc;

    use super::*;

    fn network_port_error() -> BlockingStartupError {
        BlockingStartupError {
            origin: BlockingErrorOrigin::CompletedSetupActivation { generation: 1 },
            stage: BlockingErrorStage::NetworkStartup,
            kind: BlockingStartupErrorKind::NetworkStartupFailed {
                operation: NetworkStartupOperation::ResolvePort,
                port: Some(12121),
                reason: NetworkStartupFailureReason::PortInUse {
                    port: 12121,
                    auto_exhausted: false,
                },
            },
            technical_message: "port occupied".to_string(),
            recovery_actions: vec![
                StartupRecoveryAction::EditPort,
                StartupRecoveryAction::Retry,
                StartupRecoveryAction::Exit,
            ],
        }
    }

    fn network_port_error_without_port() -> BlockingStartupError {
        BlockingStartupError {
            origin: BlockingErrorOrigin::CompletedSetupActivation { generation: 1 },
            stage: BlockingErrorStage::NetworkStartup,
            kind: BlockingStartupErrorKind::NetworkStartupFailed {
                operation: NetworkStartupOperation::ResolvePort,
                port: None,
                reason: NetworkStartupFailureReason::PortInvalidConfig,
            },
            technical_message: "port config invalid".to_string(),
            recovery_actions: vec![
                StartupRecoveryAction::EditPort,
                StartupRecoveryAction::Retry,
                StartupRecoveryAction::Exit,
            ],
        }
    }

    fn exit_only_error() -> BlockingStartupError {
        BlockingStartupError {
            origin: BlockingErrorOrigin::ProcessStartup,
            stage: BlockingErrorStage::StorageOpen,
            kind: BlockingStartupErrorKind::StorageOpenFailed,
            technical_message: "storage open failed".to_string(),
            recovery_actions: vec![StartupRecoveryAction::Exit],
        }
    }

    fn runtime_permission_error(actions: Vec<StartupRecoveryAction>) -> BlockingStartupError {
        BlockingStartupError {
            origin: BlockingErrorOrigin::CompletedSetupActivation { generation: 2 },
            stage: BlockingErrorStage::RuntimePermissionCheck,
            kind: BlockingStartupErrorKind::RequiredRuntimePermissionsMissing {
                missing: vec![SetupPermissionKind::Storage, SetupPermissionKind::LocalNetwork],
            },
            technical_message: "required runtime permissions missing".to_string(),
            recovery_actions: actions,
        }
    }

    fn rendered_texts(app: &mut App) -> Vec<String> {
        let world = app.world_mut();
        let mut query = world.query::<&Text>();
        query.iter(world).map(|text| text.0.clone()).collect()
    }

    fn blocking_error_host_count(app: &mut App) -> usize {
        let world = app.world_mut();
        let mut query = world.query_filtered::<Entity, With<BlockingErrorHostRoot>>();
        query.iter(world).count()
    }

    fn port_edit_form_count(app: &mut App) -> usize {
        let world = app.world_mut();
        let mut query = world.query_filtered::<Entity, With<BlockingPortEditForm>>();
        query.iter(world).count()
    }

    fn port_edit_input_values(app: &mut App) -> Vec<String> {
        let world = app.world_mut();
        let mut query = world.query_filtered::<&ui_widget::TextInputValue, With<BlockingPortEditInput>>();
        query.iter(world).map(|value| value.0.clone()).collect()
    }

    fn port_edit_state(app: &mut App) -> BlockingPortEditState {
        app.world().resource::<BlockingPortEditState>().clone()
    }

    #[test]
    fn available_actions_without_recovery_client_only_keeps_exit() {
        assert_eq!(
            available_actions(&network_port_error(), None),
            vec![StartupRecoveryAction::Exit]
        );
    }

    #[test]
    fn available_actions_with_recovery_client_keeps_supported_commands() {
        let (tx, _rx) = mpsc::channel(1);
        let client = StartupRecoveryClientResource(StartupRecoveryClient::new(tx));

        assert_eq!(
            available_actions(&network_port_error(), Some(&client)),
            vec![StartupRecoveryAction::Retry, StartupRecoveryAction::Exit,]
        );
    }

    #[test]
    fn port_edit_is_supported_for_network_errors_even_without_error_port() {
        assert!(port_edit_supported(&network_port_error()));
        assert!(port_edit_supported(&network_port_error_without_port()));
        assert!(!port_edit_supported(&exit_only_error()));
    }

    #[test]
    fn port_edit_initial_state_uses_fixed_port_or_blank() {
        assert_eq!(
            initial_port_edit_state(&network_port_error()),
            BlockingPortEditState {
                input: "12121".to_string(),
                validation_error: None,
            }
        );
        assert_eq!(
            initial_port_edit_state(&network_port_error_without_port()),
            BlockingPortEditState {
                input: String::new(),
                validation_error: None,
            }
        );
    }

    #[test]
    fn parse_port_edit_command_accepts_fixed_and_auto_ports() {
        assert_eq!(
            parse_port_edit_command("12122"),
            Ok(StartupRecoveryCommand::EditPort { port: Some(12122) })
        );
        assert_eq!(
            parse_port_edit_command(""),
            Ok(StartupRecoveryCommand::EditPort { port: None })
        );
    }

    #[test]
    fn parse_port_edit_command_rejects_invalid_ports() {
        assert_eq!(
            parse_port_edit_command("abc"),
            Err(ListenPortValidationError::NotNumber)
        );
        assert_eq!(parse_port_edit_command("0"), Err(ListenPortValidationError::OutOfRange));
        assert_eq!(
            parse_port_edit_command("65536"),
            Err(ListenPortValidationError::OutOfRange)
        );
    }

    #[test]
    fn request_permission_action_maps_to_sorted_first_missing_permission_kind() {
        let error = runtime_permission_error(vec![
            StartupRecoveryAction::RequestPermission,
            StartupRecoveryAction::Retry,
            StartupRecoveryAction::Exit,
        ]);

        assert_eq!(
            recovery_command_for_action(&StartupRecoveryAction::RequestPermission, &error),
            Some(StartupRecoveryCommand::RequestPermission {
                kind: SetupPermissionKind::LocalNetwork,
            })
        );
    }

    #[test]
    fn open_settings_action_maps_to_sorted_first_missing_permission_kind() {
        let error = runtime_permission_error(vec![
            StartupRecoveryAction::OpenSystemSettings,
            StartupRecoveryAction::Retry,
            StartupRecoveryAction::Exit,
        ]);

        assert_eq!(
            recovery_command_for_action(&StartupRecoveryAction::OpenSystemSettings, &error),
            Some(StartupRecoveryCommand::OpenSystemSettings {
                kind: SetupPermissionKind::LocalNetwork,
            })
        );
    }

    #[test]
    fn permission_recovery_actions_are_hidden_without_live_client() {
        let error = runtime_permission_error(vec![
            StartupRecoveryAction::RequestPermission,
            StartupRecoveryAction::Retry,
            StartupRecoveryAction::OpenSystemSettings,
            StartupRecoveryAction::Exit,
        ]);

        assert_eq!(available_actions(&error, None), vec![StartupRecoveryAction::Exit]);

        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let client = StartupRecoveryClientResource(StartupRecoveryClient::new(tx));
        assert_eq!(
            available_actions(&error, Some(&client)),
            vec![StartupRecoveryAction::Exit]
        );
    }

    #[test]
    fn blocking_error_host_renders_missing_runtime_permission_list_in_order() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.add_plugins((crate::lifecycle::GuiLifecyclePlugin, BlockingErrorViewPlugin));
        app.insert_resource(crate::i18n::build_i18n("en"));

        let (tx, _rx) = mpsc::channel(1);
        app.insert_resource(StartupRecoveryClientResource(StartupRecoveryClient::new(tx)));
        app.world_mut().trigger(crate::lifecycle::BlockingStartupErrorChanged {
            error: runtime_permission_error(vec![
                StartupRecoveryAction::RequestPermission,
                StartupRecoveryAction::Retry,
                StartupRecoveryAction::Exit,
            ]),
        });
        app.update();
        app.update();

        let texts = rendered_texts(&mut app);
        let local_network_index = texts
            .iter()
            .position(|text| text == "Local network")
            .expect("LocalNetwork label should render");
        let storage_index = texts
            .iter()
            .position(|text| text == "Storage")
            .expect("Storage label should render");
        assert!(local_network_index < storage_index);
    }

    #[test]
    fn blocking_error_plugin_update_without_error_resource_is_quiet() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.add_plugins((crate::lifecycle::GuiLifecyclePlugin, BlockingErrorViewPlugin));
        app.insert_resource(crate::i18n::build_i18n("en"));

        app.update();

        assert!(!app.world().contains_resource::<BlockingStartupErrorResource>());
        assert_eq!(blocking_error_host_count(&mut app), 0);
    }

    #[test]
    fn exit_action_uses_recovery_command_when_client_is_present() {
        let (tx, _rx) = mpsc::channel(1);
        let client = StartupRecoveryClientResource(StartupRecoveryClient::new(tx));

        assert_eq!(
            exit_recovery_behavior(Some(&client)),
            ExitRecoveryBehavior::Command(StartupRecoveryCommand::Exit)
        );
        assert_eq!(exit_recovery_behavior(None), ExitRecoveryBehavior::ProcessExit(1));
    }

    #[test]
    fn closed_recovery_client_falls_back_to_process_exit_and_hides_commands() {
        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        let client = StartupRecoveryClientResource(StartupRecoveryClient::new(tx));

        assert_eq!(
            exit_recovery_behavior(Some(&client)),
            ExitRecoveryBehavior::ProcessExit(1)
        );
        assert_eq!(
            available_actions(&network_port_error(), Some(&client)),
            vec![StartupRecoveryAction::Exit]
        );
    }

    #[test]
    fn blocking_error_host_renders_port_edit_form_only_with_live_client() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.add_plugins((crate::lifecycle::GuiLifecyclePlugin, BlockingErrorViewPlugin));
        app.insert_resource(crate::i18n::build_i18n("en"));

        let (tx, _rx) = mpsc::channel(1);
        app.insert_resource(StartupRecoveryClientResource(StartupRecoveryClient::new(tx)));
        app.world_mut().trigger(crate::lifecycle::BlockingStartupErrorChanged {
            error: network_port_error_without_port(),
        });
        app.update();
        app.update();

        assert_eq!(port_edit_form_count(&mut app), 1);
        assert_eq!(port_edit_input_values(&mut app), vec![String::new()]);
        assert!(
            rendered_texts(&mut app)
                .iter()
                .any(|text| text == "Leave blank for automatic selection. A fixed port may be blocked over time.")
        );

        let (tx, rx) = mpsc::channel(1);
        drop(rx);
        app.insert_resource(StartupRecoveryClientResource(StartupRecoveryClient::new(tx)));
        app.world_mut().trigger(crate::lifecycle::BlockingStartupErrorChanged {
            error: network_port_error(),
        });
        app.update();

        assert_eq!(port_edit_form_count(&mut app), 0);
    }

    #[test]
    fn invalid_port_submit_updates_local_validation_without_async_command() {
        #[derive(Resource, Default)]
        struct AsyncTaskCount(u32);

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.add_plugins((crate::lifecycle::GuiLifecyclePlugin, BlockingErrorViewPlugin));
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.init_resource::<AsyncTaskCount>();
        app.add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| {
            count.0 += 1;
        });

        let (tx, mut rx) = mpsc::channel(1);
        app.insert_resource(StartupRecoveryClientResource(StartupRecoveryClient::new(tx)));
        app.world_mut().trigger(crate::lifecycle::BlockingStartupErrorChanged {
            error: network_port_error(),
        });
        app.update();
        app.update();

        let input = {
            let mut query = app.world_mut().query_filtered::<Entity, With<BlockingPortEditInput>>();
            query.iter(app.world()).next().expect("port input should exist")
        };
        app.world_mut()
            .entity_mut(input)
            .insert(ui_widget::TextInputValue("70000".to_string()));
        let submit = {
            let mut query = app
                .world_mut()
                .query_filtered::<Entity, With<BlockingPortEditSubmitButton>>();
            query.iter(app.world()).next().expect("submit button should exist")
        };
        app.world_mut().trigger(ui_widget::TapActivate { entity: submit });
        app.update();

        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 0);
        assert_eq!(
            port_edit_state(&mut app).validation_error,
            Some(ListenPortValidationError::OutOfRange)
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn valid_fixed_port_submit_triggers_recovery_async_command() {
        #[derive(Resource, Default)]
        struct AsyncTaskCount(u32);

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.add_plugins((crate::lifecycle::GuiLifecyclePlugin, BlockingErrorViewPlugin));
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.init_resource::<AsyncTaskCount>();
        app.add_observer(|_event: On<AsyncTask>, mut count: ResMut<AsyncTaskCount>| {
            count.0 += 1;
        });

        let (tx, _rx) = mpsc::channel(1);
        app.insert_resource(StartupRecoveryClientResource(StartupRecoveryClient::new(tx)));
        app.world_mut().trigger(crate::lifecycle::BlockingStartupErrorChanged {
            error: network_port_error(),
        });
        app.update();
        app.update();

        let input = {
            let mut query = app.world_mut().query_filtered::<Entity, With<BlockingPortEditInput>>();
            query.iter(app.world()).next().expect("port input should exist")
        };
        app.world_mut()
            .entity_mut(input)
            .insert(ui_widget::TextInputValue("12122".to_string()));
        let submit = {
            let mut query = app
                .world_mut()
                .query_filtered::<Entity, With<BlockingPortEditSubmitButton>>();
            query.iter(app.world()).next().expect("submit button should exist")
        };
        app.world_mut().trigger(ui_widget::TapActivate { entity: submit });
        app.update();

        assert_eq!(app.world().resource::<AsyncTaskCount>().0, 1);
        assert_eq!(port_edit_state(&mut app).validation_error, None);
    }

    #[test]
    fn blocking_error_host_refreshes_actions_when_error_changes_in_place() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, bevy::state::app::StatesPlugin));
        app.add_plugins((crate::lifecycle::GuiLifecyclePlugin, BlockingErrorViewPlugin));
        app.insert_resource(crate::i18n::build_i18n("en"));

        let (tx, _rx) = mpsc::channel(1);
        app.insert_resource(StartupRecoveryClientResource(StartupRecoveryClient::new(tx)));

        let i18n = app.world().resource::<I18n>().clone();
        let retry_label = i18n.t(action_key(&StartupRecoveryAction::Retry));
        let port_edit_title = i18n.t("startup-error-port-edit-title");
        let exit_label = i18n.t(action_key(&StartupRecoveryAction::Exit));

        app.world_mut().trigger(crate::lifecycle::BlockingStartupErrorChanged {
            error: network_port_error(),
        });
        app.update();
        app.update();

        assert_eq!(
            app.world().resource::<State<GuiLifecycleState>>().get(),
            &GuiLifecycleState::BlockingErrorHost
        );
        assert_eq!(blocking_error_host_count(&mut app), 1);

        let texts = rendered_texts(&mut app);
        assert!(texts.contains(&retry_label));
        assert!(texts.contains(&port_edit_title));
        assert!(texts.contains(&exit_label));
        assert_eq!(port_edit_form_count(&mut app), 1);

        app.world_mut().trigger(crate::lifecycle::BlockingStartupErrorChanged {
            error: exit_only_error(),
        });
        app.update();

        assert_eq!(blocking_error_host_count(&mut app), 1);
        let texts = rendered_texts(&mut app);
        assert!(!texts.contains(&retry_label));
        assert!(!texts.contains(&port_edit_title));
        assert!(texts.contains(&exit_label));
        assert_eq!(port_edit_form_count(&mut app), 0);
    }
}

fn cleanup_blocking_error_host(mut commands: Commands, roots: Query<Entity, With<BlockingErrorHostRoot>>) {
    for entity in &roots {
        commands.entity(entity).despawn();
    }
    commands.remove_resource::<BlockingPortEditState>();
}

fn body_key(error: &BlockingStartupError) -> &'static str {
    match &error.kind {
        BlockingStartupErrorKind::ExistingInstanceActivationFailed => "startup-error-existing-instance",
        BlockingStartupErrorKind::StorageOpenFailed => "startup-error-storage-open-failed",
        BlockingStartupErrorKind::NetworkStartupFailed {
            reason: NetworkStartupFailureReason::PortInUse { .. },
            ..
        } => "startup-error-network-port-in-use",
        BlockingStartupErrorKind::RequiredRuntimePermissionsMissing { .. } => "startup-error-permission-required",
        BlockingStartupErrorKind::ActivationRuntimeFailed { .. } => "startup-error-activation-runtime-failed",
        _ => "startup-error-generic",
    }
}

fn action_key(action: &StartupRecoveryAction) -> &'static str {
    match action {
        StartupRecoveryAction::Retry => "startup-error-action-retry",
        StartupRecoveryAction::Exit => "startup-error-action-exit",
        StartupRecoveryAction::EditPort => "startup-error-action-edit-port",
        StartupRecoveryAction::RequestPermission => "startup-error-action-request-permission",
        StartupRecoveryAction::OpenSystemSettings => "startup-error-action-open-settings",
        StartupRecoveryAction::IgnoreLocalNetworkPermission => "startup-error-action-ignore-this-run",
    }
}

fn port_edit_validation_key(error: ListenPortValidationError) -> &'static str {
    match error {
        ListenPortValidationError::NotNumber => "startup-error-port-edit-validation-not-number",
        ListenPortValidationError::OutOfRange => "startup-error-port-edit-validation-out-of-range",
    }
}

fn permission_label_key(kind: SetupPermissionKind) -> &'static str {
    match kind {
        SetupPermissionKind::LocalNetwork => "startup-error-permission-local-network",
        SetupPermissionKind::MediaNotifications => "startup-error-permission-media-notifications",
        SetupPermissionKind::Storage => "startup-error-permission-storage",
        SetupPermissionKind::BluetoothConnect | SetupPermissionKind::DeviceNameSuggestion => {
            "startup-error-permission-optional"
        }
    }
}
