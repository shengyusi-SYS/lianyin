use crate::plugin::svg_icon::SvgIconsArc;
use crate::ui::widget::setting_row::{apply_select_snapshot, save_select_on_change};
use bevy::{
    ecs::{
        lifecycle::HookContext,
        relationship::RelatedSpawner,
        spawn::SpawnWith,
        world::{CommandQueue, DeferredWorld},
    },
    prelude::*,
    ui::InteractionDisabled,
};
use lianyin_share::structs::{
    audio_input::FilePlaybackBehavior,
    invoke::{InvokeSenderTrait, SetFilePlaybackBehaviorInvoke},
};
use ui_widget::{SelectOption, SelectProps};

use crate::{i18n::I18n, plugin::AsyncTask, ui::ui_event::WarningEvent};

#[derive(Component)]
#[component(on_add = initialize)]
struct FileBehaviorSelect;

fn value(behavior: FilePlaybackBehavior) -> &'static str {
    match behavior {
        FilePlaybackBehavior::Overlay => "overlay",
        FilePlaybackBehavior::Replace => "replace",
    }
}

/// System file associations are available everywhere. The command-line
/// preference controls only explicit CLI playback requests on desktop.
pub(super) fn section(i18n: &I18n, desktop: bool, icons: &SvgIconsArc) -> impl Bundle + use<> {
    let player = default_player(i18n, !desktop);
    let cli = desktop.then(|| cli_row(i18n, icons));
    super::preference_section(
        i18n.t("settings-general-section-playback"),
        Children::spawn(SpawnWith(move |rows: &mut RelatedSpawner<ChildOf>| {
            rows.spawn(player);
            if let Some(row) = cli {
                rows.spawn(row);
            }
        })),
    )
}

fn default_player(i18n: &I18n, is_last: bool) -> impl Bundle + use<> {
    let hint = match std::env::consts::OS {
        "windows" => "settings-default-player-windows",
        "macos" => "settings-default-player-macos",
        "android" => "settings-default-player-android",
        "ios" => "settings-default-player-ios",
        _ => "settings-default-player-linux",
    };
    #[cfg(windows)]
    let action = (
        ui_widget::design_system::labelled_button(
            i18n.t("settings-default-player-open"),
            ui_widget::design_system::ButtonKind::Secondary,
            None,
        ),
        bevy::ui_widgets::observe(|_: On<ui_widget::TapActivate>, mut commands: Commands| {
            use windows::{
                Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
                core::w,
            };
            // ShellExecute returns a status encoded as a handle. The settings UI owns all changes.
            let status = unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    w!("ms-settings:defaultapps?registeredAppUser=Lianyin"),
                    None,
                    None,
                    SW_SHOWNORMAL,
                )
            };
            if status.0 as isize <= 32 {
                commands.trigger(WarningEvent {
                    i18n_key: "settings-default-player-open-failed".into(),
                    args: Default::default(),
                });
            }
        }),
    );
    #[cfg(not(windows))]
    let action = ();
    super::super::settings_row(i18n.t("settings-default-player"), i18n.t(hint), action, is_last)
}

fn cli_row(i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    super::super::settings_row_with_real_select(
        i18n.t("settings-audio-file-behavior"),
        "",
        SelectProps {
            options: vec![
                SelectOption::new("overlay", i18n.t("settings-audio-file-overlay")),
                SelectOption::new("replace", i18n.t("settings-audio-file-replace")),
            ],
            placeholder: i18n.t("loading"),
            chevron: Some(icons.chevron_down().0),
            ..default()
        },
        (
            FileBehaviorSelect,
            InteractionDisabled,
            save_select_on_change(
                "settings-audio-file-behavior-failed",
                |key| match key {
                    "overlay" => Some(FilePlaybackBehavior::Overlay),
                    "replace" => Some(FilePlaybackBehavior::Replace),
                    _ => None,
                },
                |ivk, behavior| async move {
                    ivk.set_file_playback_behavior(SetFilePlaybackBehaviorInvoke { behavior })
                        .await
                        .map(value)
                },
            ),
        ),
        true,
    )
}

fn initialize(mut world: DeferredWorld, context: HookContext) {
    let entity = context.entity;
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .get_backend_settings()
            .await
            .map(|settings| settings.file_playback_behavior);
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if world.get::<FileBehaviorSelect>(entity).is_none() {
                return;
            }
            match result {
                Ok(behavior) => {
                    apply_select_snapshot(world, entity, value(behavior));
                    ui_widget::design_system::set_disabled(world, entity, false);
                }
                Err(error) => {
                    warn!(%error, "Failed to load file playback behavior");
                    world.trigger(WarningEvent {
                        i18n_key: "settings-audio-file-behavior-failed".into(),
                        args: default(),
                    });
                }
            }
        });
        Ok(queue)
    }));
}
