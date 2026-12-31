//! Local log actions; the file logger owns filesystem operations.
use std::path::PathBuf;

use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{Activate, ValueChange, observe},
};
#[cfg(not(any(target_os = "android", target_os = "ios")))]
use lianyin_share::structs::filesystem::BrowserSelectionMode;
use ui_widget::{
    controls::toast::ShowToast,
    design_system::{ButtonKind, labelled_button},
};

#[cfg(not(any(target_os = "android", target_os = "ios")))]
use crate::ui::widget::folder_browser::OpenPathBrowser;

use super::{DataCleanupAction, OpenDataCleanupDialog};
use crate::{
    file_logging::{LogFiles, ProcessLogControl},
    i18n::I18n,
    plugin::AsyncTask,
    ui::widget::folder_browser::{BrowserSelected, PathBrowserPurpose},
};

#[derive(Resource, Default)]
pub(crate) struct LogActionState {
    busy: bool,
    preferences_busy: bool,
}

#[derive(Component)]
pub(crate) struct LogActionButton;

#[derive(Component)]
pub(crate) struct LogLevelSelect;

#[derive(Component)]
pub(crate) struct LogRestartSwitch;

pub(super) fn level_row(i18n: &I18n, chevron: bevy_resvg::prelude::UiSvg) -> impl Bundle + use<> {
    let options = ["off", "error", "warn", "info", "debug", "trace"]
        .into_iter()
        .map(|value| ui_widget::SelectOption::new(value, i18n.t(&format!("settings-data-log-level-{value}"))))
        .collect();
    super::super::settings_row_with_real_select(
        i18n.t("settings-data-log-level"),
        "",
        ui_widget::SelectProps {
            options,
            chevron: Some(chevron.0),
            placeholder: i18n.t("settings-data-log-level-custom"),
            ..default()
        },
        (
            LogLevelSelect,
            ui_widget::ControlledSelect,
            InteractionDisabled,
            observe(on_level_changed),
        ),
        false,
    )
}

pub(super) fn restart_row(i18n: &I18n) -> impl Bundle + use<> {
    super::super::settings_row_with_switch(
        i18n.t("settings-data-log-reset"),
        "",
        (LogRestartSwitch, InteractionDisabled, observe(on_reset_changed)),
        false,
    )
}

pub(crate) fn mount_level(
    logging: Option<Res<ProcessLogControl>>,
    state: Option<Res<LogActionState>>,
    mut controls: Query<
        (Entity, Option<&mut ui_widget::Select>, Has<Checked>),
        Or<(Added<LogLevelSelect>, Added<LogRestartSwitch>)>,
    >,
    mut commands: Commands,
) {
    if controls.is_empty() {
        return;
    }
    let Some(logging) = logging else { return };
    let actual = logging.state();
    for (entity, select, checked) in &mut controls {
        if let Some(mut select) = select {
            let value = actual.level.map(|level| level.to_string());
            if select.selected != value {
                select.selected = value;
            }
        } else if checked != actual.reset_on_restart {
            if actual.reset_on_restart {
                commands.entity(entity).insert(Checked);
            } else {
                commands.entity(entity).remove::<Checked>();
            }
        }
        if !state.as_ref().is_some_and(|state| state.preferences_busy) {
            commands.entity(entity).remove::<InteractionDisabled>();
        }
    }
}

enum LogChange {
    Level(lianyin_logging::LogLevel),
    Reset(bool),
}

fn on_level_changed(
    event: On<ui_widget::SelectChanged>,
    logging: Option<Res<ProcessLogControl>>,
    mut state: ResMut<LogActionState>,
    mut commands: Commands,
) {
    let (Some(logging), Ok(level)) = (logging, event.value.parse()) else {
        return;
    };
    if logging.state().level == Some(level) {
        return;
    }
    begin_change(&mut commands, &mut state, logging.0.clone(), LogChange::Level(level));
}

fn on_reset_changed(
    event: On<ValueChange<bool>>,
    logging: Option<Res<ProcessLogControl>>,
    mut state: ResMut<LogActionState>,
    mut commands: Commands,
) {
    let Some(logging) = logging else { return };
    if logging.state().reset_on_restart == event.value {
        return;
    }
    begin_change(
        &mut commands,
        &mut state,
        logging.0.clone(),
        LogChange::Reset(event.value),
    );
}

fn begin_change(
    commands: &mut Commands,
    state: &mut LogActionState,
    logging: lianyin_logging::LogControl,
    change: LogChange,
) {
    if state.preferences_busy {
        return;
    }
    state.preferences_busy = true;
    commands.queue(sync_preferences);
    commands.trigger(AsyncTask::spawn(async move |_| {
        let result = tokio::task::spawn_blocking(move || match change {
            LogChange::Level(level) => logging.set_level(level),
            LogChange::Reset(reset) => logging.set_reset_on_restart(reset),
        })
        .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            world.resource_mut::<LogActionState>().preferences_busy = false;
            if !matches!(result, Ok(Ok(_))) {
                tracing::warn!(?result, "Could not update logging preferences");
                let message = world.resource::<I18n>().t("settings-data-log-level-failed");
                world.trigger(ShowToast::warning(message));
            }
            sync_preferences(world);
        });
        Ok(queue)
    }));
}

// Called only on a request/receipt, including newly mounted controls; no polling
// or page reconstruction, and unchanged component values keep their change tick.
fn sync_preferences(world: &mut World) {
    let Some(logging) = world.get_resource::<ProcessLogControl>() else {
        return;
    };
    let actual = logging.state();
    let busy = world.resource::<LogActionState>().preferences_busy;
    let mut query = world.query_filtered::<(
        Entity,
        Option<&mut ui_widget::Select>,
        Has<Checked>,
        Has<InteractionDisabled>,
    ), Or<(With<LogLevelSelect>, With<LogRestartSwitch>)>>();
    let mut changes = Vec::new();
    for (entity, select, checked, disabled) in query.iter_mut(world) {
        let is_switch = select.is_none();
        if let Some(mut select) = select {
            let value = actual.level.map(|level| level.to_string());
            if select.selected != value {
                select.selected = value;
            }
        }
        if disabled != busy || (is_switch && checked != actual.reset_on_restart) {
            changes.push((
                entity,
                disabled != busy,
                is_switch && checked != actual.reset_on_restart,
            ));
        }
    }
    for (entity, set_busy, set_checked) in changes {
        let mut target = world.entity_mut(entity);
        if set_busy {
            if busy {
                target.insert(InteractionDisabled);
            } else {
                target.remove::<InteractionDisabled>();
            }
        }
        if set_checked {
            if actual.reset_on_restart {
                target.insert(Checked);
            } else {
                target.remove::<Checked>();
            }
        }
    }
}

pub(super) fn actions(i18n: I18n, folder_icon: Option<bevy_resvg::prelude::UiSvg>) -> impl Bundle {
    (
        Name::new("settings_data_logs_actions"),
        bevy_flair::prelude::ClassList::new("ly-setting-row ordinary-log-actions"),
        Node {
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            min_height: Val::Px(60.0),
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(16.0),
            padding: UiRect::vertical(Val::Px(10.0)),
            flex_shrink: 0.0,
            ..default()
        },
        children![
            crate::ui::widget::setting_row::settings_row_title(i18n.t("settings-data-logs")),
            (
                Node {
                    flex_wrap: FlexWrap::Wrap,
                    align_items: AlignItems::Center,
                    row_gap: Val::Px(8.0),
                    column_gap: Val::Px(8.0),
                    max_width: Val::Percent(100.0),
                    ..default()
                },
                Children::spawn(SpawnWith(move |buttons: &mut ChildSpawner| {
                    buttons.spawn((
                        labelled_button(i18n.t("settings-data-logs-export"), ButtonKind::Secondary, None),
                        LogActionButton,
                        observe(on_export),
                    ));
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    buttons.spawn((
                        labelled_button(i18n.t("settings-data-logs-open"), ButtonKind::Ghost, folder_icon),
                        LogActionButton,
                        observe(on_open_directory),
                    ));
                    #[cfg(any(target_os = "android", target_os = "ios"))]
                    let _ = folder_icon;
                    buttons.spawn((
                        labelled_button(i18n.t("settings-data-clear"), ButtonKind::Ghost, None),
                        LogActionButton,
                        observe(|ev: On<Activate>, mut commands: Commands| {
                            commands.trigger(OpenDataCleanupDialog {
                                source: ev.entity,
                                action: DataCleanupAction::Logs,
                            });
                        }),
                    ));
                })),
            ),
        ],
    )
}

pub(crate) fn sync_buttons(
    state: Res<LogActionState>,
    buttons: Query<(Entity, Has<InteractionDisabled>), With<LogActionButton>>,
    mut commands: Commands,
) {
    for (entity, disabled) in &buttons {
        if disabled != state.busy {
            if state.busy {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
}

fn on_export(_: On<Activate>, mut commands: Commands, state: Res<LogActionState>) {
    if state.busy {
        return;
    }
    #[cfg(any(target_os = "android", target_os = "ios"))]
    commands.trigger(ExportLogs { destination: None });
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    commands.trigger(OpenPathBrowser {
        purpose: PathBrowserPurpose::ExportLogs,
        mode: BrowserSelectionMode::Directory,
        filter: None,
    });
}

#[derive(Event)]
pub(crate) struct ExportLogs {
    destination: Option<PathBuf>,
}

pub(crate) fn on_directory_selected(ev: On<BrowserSelected>, mut commands: Commands) {
    if let BrowserSelected::Directory {
        purpose: PathBrowserPurpose::ExportLogs,
        path,
    } = &*ev
    {
        commands.trigger(ExportLogs {
            destination: Some(PathBuf::from(path)),
        });
    }
}

pub(crate) fn on_export_logs(
    _ev: On<ExportLogs>,
    mut commands: Commands,
    mut state: ResMut<LogActionState>,
    logs: Option<Res<LogFiles>>,
    i18n: Res<I18n>,
    #[cfg(target_os = "ios")] windows: Query<&bevy::window::RawHandleWrapper, With<bevy::window::PrimaryWindow>>,
) {
    if state.busy {
        return;
    }
    let Some(logs) = logs else {
        commands.trigger(ShowToast::warning(i18n.t("settings-data-logs-export-failed")));
        return;
    };
    state.busy = true;
    let logs = logs.clone();
    #[cfg(not(target_os = "ios"))]
    let destination = _ev.destination.clone();
    let i18n = i18n.clone();
    #[cfg(target_os = "ios")]
    {
        let Ok(window) = windows.single() else {
            state.busy = false;
            commands.trigger(ShowToast::warning(i18n.t("settings-data-logs-export-failed")));
            return;
        };
        commands.trigger(ios_export_task(logs, i18n, window.clone()));
    }
    #[cfg(not(target_os = "ios"))]
    commands.trigger(AsyncTask::spawn(async move |_| {
        let result = tokio::task::spawn_blocking(move || {
            let directory = export_directory(destination)?;
            logs.export(&directory)
        })
        .await;
        let toast = match result {
            Ok(Ok(path)) => {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("path", path.to_string_lossy().into_owned());
                ShowToast::success(i18n.t_args("settings-data-logs-exported", &args))
            }
            _ => {
                tracing::warn!("Log export failed");
                ShowToast::warning(i18n.t("settings-data-logs-export-failed"))
            }
        };
        Ok(completion(toast))
    }));
}

#[cfg(target_os = "ios")]
fn ios_export_task(logs: LogFiles, i18n: I18n, window: bevy::window::RawHandleWrapper) -> AsyncTask {
    AsyncTask::spawn(async move |_| {
        let result = async {
            let (directory, path) = tokio::task::spawn_blocking(move || -> anyhow::Result<_> {
                let directory = tempfile::tempdir()?;
                let path = logs.export(directory.path())?;
                Ok((directory, path))
            })
            .await??;
            crate::plugin::ios_files::share_file(window, directory, path).await
        }
        .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            world.resource_mut::<LogActionState>().busy = false;
            let toast = match result {
                Ok(true) => Some(ShowToast::success(i18n.t("ios-export-complete"))),
                Ok(false) => None,
                Err(_) => Some(ShowToast::warning(i18n.t("settings-data-logs-export-failed"))),
            };
            if let Some(toast) = toast {
                world.trigger(toast);
            }
        });
        Ok(queue)
    })
}

fn export_directory(requested: Option<PathBuf>) -> anyhow::Result<PathBuf> {
    #[cfg(target_os = "android")]
    {
        anyhow::ensure!(
            requested.is_none(),
            "Android log export uses the shared documents directory"
        );
        // Same destination as musiclist export.
        let directory = PathBuf::from("/storage/emulated/0/Documents/lianyin");
        std::fs::create_dir_all(&directory)?;
        Ok(directory)
    }
    #[cfg(not(target_os = "android"))]
    {
        requested.ok_or_else(|| anyhow::anyhow!("An export directory must be selected"))
    }
}

pub(super) fn delete_logs(
    commands: &mut Commands,
    state: &mut LogActionState,
    logs: Option<&LogFiles>,
    success: String,
    failure: String,
) {
    if state.busy {
        return;
    }
    let Some(logs) = logs.cloned() else {
        commands.trigger(ShowToast::warning(failure));
        return;
    };
    state.busy = true;
    commands.trigger(AsyncTask::spawn(async move |_| {
        let result = tokio::task::spawn_blocking(move || logs.clear()).await;
        let toast = if matches!(result, Ok(Ok(()))) {
            ShowToast::success(success)
        } else {
            tracing::warn!("Log deletion failed");
            ShowToast::warning(failure)
        };
        Ok(completion(toast))
    }));
}

fn completion(toast: ShowToast) -> CommandQueue {
    let mut queue = CommandQueue::default();
    queue.push(move |world: &mut World| {
        world.resource_mut::<LogActionState>().busy = false;
        world.commands().trigger(toast.duration_ms(5000));
    });
    queue
}

#[cfg(not(any(target_os = "android", target_os = "ios")))]
fn on_open_directory(
    _: On<Activate>,
    mut commands: Commands,
    mut state: ResMut<LogActionState>,
    logs: Option<Res<LogFiles>>,
    i18n: Res<I18n>,
) {
    if state.busy {
        return;
    }
    let Some(logs) = logs else {
        commands.trigger(ShowToast::warning(i18n.t("settings-data-logs-open-failed")));
        return;
    };
    state.busy = true;
    let logs = logs.clone();
    let failure = i18n.t("settings-data-logs-open-failed");
    commands.trigger(AsyncTask::spawn(async move |_| {
        let result = tokio::task::spawn_blocking(move || logs.open_directory()).await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            world.resource_mut::<LogActionState>().busy = false;
            if !matches!(result, Ok(Ok(()))) {
                tracing::warn!("Opening log directory failed");
                world.commands().trigger(ShowToast::warning(failure));
            }
        });
        Ok(queue)
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::ecs::system::RunSystemOnce;

    #[derive(Resource, Default)]
    struct PendingTasks(Vec<AsyncTask>);

    async fn settle(world: &mut World) {
        let tasks = std::mem::take(&mut world.resource_mut::<PendingTasks>().0);
        for mut task in tasks {
            let (ivk_tx, _rx) = tokio::sync::mpsc::channel(1);
            let mut queue = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
                .await
                .unwrap();
            queue.apply(world);
        }
        world.flush();
    }

    // T2: the mounted controls submit preferences and display the committed receipt.
    // Filter policy, file output, and host lifetime are covered by lianyin-logging.
    #[tokio::test]
    async fn logging_controls_apply_confirmed_preferences_and_restore_them_on_remount() {
        let directory = tempfile::tempdir().unwrap();
        let preferences_path = directory.path().join("logging.json");
        let mut runtime =
            lianyin_logging::LogRuntime::start_with_preferences(directory.path().join("logs"), preferences_path)
                .unwrap();
        runtime.control().set_level(lianyin_logging::LogLevel::Info).unwrap();
        let mut world = World::new();
        let i18n = crate::i18n::build_i18n("zh-CN");
        world.insert_resource(i18n.clone());
        world.init_resource::<LogActionState>();
        world.init_resource::<PendingTasks>();
        world.add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<PendingTasks>| {
            tasks.0.push(AsyncTask(event.0.take()));
        });
        world.insert_resource(ProcessLogControl(runtime.control()));
        world.spawn(level_row(&i18n, default()));
        world.flush();
        world.run_system_once(mount_level).unwrap();
        let entity = world
            .query_filtered::<Entity, With<LogLevelSelect>>()
            .single(&world)
            .unwrap();
        assert_eq!(
            world.get::<ui_widget::Select>(entity).unwrap().selected.as_deref(),
            Some("info")
        );
        world.spawn(restart_row(&i18n));
        world.flush();
        world.run_system_once(mount_level).unwrap();
        let restart = world
            .query_filtered::<Entity, With<LogRestartSwitch>>()
            .single(&world)
            .unwrap();
        assert!(world.get::<Checked>(restart).is_some());
        world.trigger(ValueChange {
            source: restart,
            value: false,
            is_final: true,
        });
        world.flush();
        settle(&mut world).await;
        assert!(world.get::<Checked>(restart).is_none());
        world.trigger(ui_widget::SelectChanged {
            source: entity,
            value: "debug".into(),
        });
        world.flush();
        settle(&mut world).await;
        assert_eq!(
            world.get::<ui_widget::Select>(entity).unwrap().selected.as_deref(),
            Some("debug")
        );
        world.clear_trackers();
        sync_preferences(&mut world);
        let select = world.query::<Ref<ui_widget::Select>>().single(&world).unwrap();
        assert!(!select.is_changed(), "unchanged receipt must not invalidate the select");
        // Remount from the actual owner without resetting the filter or page.
        world.despawn(entity);
        world.spawn(level_row(&i18n, default()));
        world.flush();
        world.run_system_once(mount_level).unwrap();
        let entity = world
            .query_filtered::<Entity, With<LogLevelSelect>>()
            .single(&world)
            .unwrap();
        assert_eq!(
            world.get::<ui_widget::Select>(entity).unwrap().selected.as_deref(),
            Some("debug")
        );
        runtime.shutdown();
    }

    #[test]
    fn log_buttons_follow_busy_state_including_newly_mounted_buttons() {
        let mut world = World::new();
        world.insert_resource(LogActionState {
            busy: true,
            ..default()
        });
        let button = world.spawn(LogActionButton).id();
        world.run_system_once(sync_buttons).unwrap();
        assert!(world.entity(button).contains::<InteractionDisabled>());
        let remounted = world.spawn(LogActionButton).id();
        world.run_system_once(sync_buttons).unwrap();
        assert!(world.entity(remounted).contains::<InteractionDisabled>());
        world.resource_mut::<LogActionState>().busy = false;
        world.run_system_once(sync_buttons).unwrap();
        assert!(!world.entity(button).contains::<InteractionDisabled>());
        assert!(!world.entity(remounted).contains::<InteractionDisabled>());
    }

    #[test]
    fn log_section_exposes_only_platform_actions() {
        let mut world = World::new();
        world.spawn(actions(crate::i18n::build_i18n("zh-CN"), None));
        world.flush();
        let mut labels = world
            .query_filtered::<&Children, With<LogActionButton>>()
            .iter(&world)
            .flat_map(|children| children.iter())
            .filter_map(|entity| world.get::<Text>(entity))
            .map(|text| text.0.as_str())
            .collect::<Vec<_>>();
        labels.sort();
        #[cfg(not(any(target_os = "android", target_os = "ios")))]
        assert_eq!(labels, vec!["导出", "打开目录", "清理"]);
        #[cfg(any(target_os = "android", target_os = "ios"))]
        assert_eq!(labels, vec!["导出", "清理"]);
    }

    #[test]
    fn log_actions_fit_a_narrow_card_on_mobile_and_desktop() {
        // T2: production card, text measurement and UI layout; no window,
        // renderer device or filesystem log operations are started.
        use crate::ui::viewport::ViewportSize;

        let mut app = crate::router_setup::test_support::normal_ui_layout_app();
        app.finish();
        app.cleanup();
        for breakpoint in [ViewportSize::Compact, ViewportSize::Medium] {
            let width = 280.0;
            app.insert_resource(breakpoint);
            let i18n = crate::i18n::build_i18n("en");
            let host = app
                .world_mut()
                .spawn(Node {
                    width: Val::Px(width),
                    height: Val::Px(600.0),
                    flex_direction: FlexDirection::Column,
                    ..default()
                })
                .with_children(|parent| {
                    parent.spawn(super::super::preference_section(
                        i18n.t("settings-data-heading-logs"),
                        children![actions(i18n, None)],
                    ));
                })
                .id();
            // Responsive styles and normal text/layout propagation settle through
            // successive normal frames, without injecting precomputed geometry.
            app.update();
            app.update();
            let row = app
                .world_mut()
                .query::<(&Name, &ComputedNode, &UiGlobalTransform)>()
                .iter(app.world())
                .find(|(name, _, _)| name.as_str() == "settings_data_logs_actions")
                .map(|(_, node, transform)| Rect::from_center_size(transform.affine().translation, node.size()))
                .unwrap();
            let mut bounds = Vec::new();
            let buttons = app
                .world_mut()
                .query_filtered::<(&ComputedNode, &UiGlobalTransform, &Children), With<LogActionButton>>()
                .iter(app.world())
                .collect::<Vec<_>>();
            assert!(!buttons.is_empty());
            for (node, transform, children) in buttons {
                let rect = Rect::from_center_size(transform.affine().translation, node.size());
                assert!(node.size().x > 0.0 && node.size().y > 0.0);
                assert!(
                    rect.min.x >= row.min.x - 1.0 && rect.max.x <= row.max.x + 1.0,
                    "log action must remain inside the settings row at width {width}: {rect:?}, row {row:?}"
                );
                for child in children.iter() {
                    if app.world().get::<Text>(child).is_some() {
                        let text = app.world().get::<ComputedNode>(child).unwrap().size();
                        assert!(text.x > 0.0 && text.y > 0.0, "actual label must be measured");
                        assert!(
                            text.x <= node.size().x && text.y <= node.size().y,
                            "button must contain its label at width {width}"
                        );
                    }
                }
                for previous in &bounds {
                    assert!(rect.intersect(*previous).is_empty(), "log actions must not overlap");
                }
                bounds.push(rect);
            }
            app.world_mut().entity_mut(host).despawn();
            app.world_mut().flush();
        }
    }
}
