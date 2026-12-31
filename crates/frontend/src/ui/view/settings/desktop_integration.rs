//! Desktop package integration. The switch controls shell entry points, not the IPC listener.
#[cfg(target_os = "linux")]
mod app_image;

use std::path::PathBuf;

use crate::{i18n::I18n, plugin::AsyncTask};
use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, observe},
};

#[derive(Component)]
struct CliSwitch;
#[derive(Component)]
struct CliDescription;

fn installed_target() -> Option<PathBuf> {
    if !cfg!(any(target_os = "windows", target_os = "macos", target_os = "linux")) {
        return None;
    }
    if std::env::args_os().any(|arg| arg == "--test-profile") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    if cfg!(windows) {
        let script = exe.with_file_name("cli-path.ps1");
        return (script.is_file() && exe.with_file_name("lianyinctl.exe").is_file()).then_some(script);
    }
    let ctl = exe.with_file_name("lianyinctl");
    if !ctl.is_file() {
        return None;
    }
    if cfg!(target_os = "linux") {
        // The mount directory disappears on exit. Keep the path to the AppImage itself.
        let image = PathBuf::from(std::env::var_os("APPIMAGE")?);
        return (image.is_absolute() && image.is_file()).then_some(image);
    }
    if cfg!(target_os = "macos")
        && ctl.ends_with("Contents/MacOS/lianyinctl")
        // The distribution DMG contains a drag-to-Applications link beside the bundle.
        // An installed app on an external disk also lives under /Volumes.
        && !ctl.ancestors().nth(4).is_some_and(|dir| {
            dir.starts_with("/Volumes") && dir.join("Applications").is_symlink()
        })
        && !ctl.components().any(|part| part.as_os_str() == "AppTranslocation")
    {
        return Some(ctl);
    }
    None
}

async fn registration(target: PathBuf, action: &'static str) -> anyhow::Result<String> {
    #[cfg(windows)]
    let mut command = {
        let mut cmd = tokio::process::Command::new("powershell.exe");
        cmd.creation_flags(0x08000000)
            .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(target)
            .arg(action);
        cmd
    };
    #[cfg(not(windows))]
    let mut command = {
        let script = include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packaging/register-cli.sh")).replace(
            "@@USER_PATH@@",
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../website/install/user-path.sh"
            )),
        );
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.args(["-c", &script, "register-cli", action]).arg(target);
        cmd
    };
    let output = command.output().await?;
    anyhow::ensure!(
        output.status.success(),
        "CLI PATH {action} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

pub(super) fn install(app: &mut App) {
    #[cfg(not(windows))]
    if let Some(target) = installed_target() {
        app.add_systems(Startup, move |mut commands: Commands| {
            let target = target.clone();
            commands.trigger(AsyncTask::spawn(async move |_| {
                #[cfg(target_os = "linux")]
                if let Err(error) = app_image::register_player(&target).await {
                    warn!(%error, "AppImage file association registration failed");
                }
                if let Err(error) = registration(target, "auto").await {
                    warn!(%error, "CLI registration failed");
                }
                Ok(CommandQueue::default())
            }));
        });
    }
    app.add_observer(|ev: On<Add<CliSwitch>>, mut commands: Commands| {
        request(&mut commands, ev.entity, "status");
    });
}

pub(super) fn cli_row(i18n: &I18n) -> Option<impl Bundle + use<>> {
    installed_target()?;
    let label = i18n.t("settings-general-cli");
    Some(super::settings_row_with_copy(
        super::settings_row_copy(
            super::settings_row_title(label.clone()),
            (
                CliDescription,
                super::settings_row_description(i18n.t("settings-general-cli-desc")),
            ),
        ),
        ui_widget::design_system::switch_control(
            label,
            (
                CliSwitch,
                InteractionDisabled,
                observe(|ev: On<ValueChange<bool>>, mut commands: Commands| {
                    request(
                        &mut commands,
                        ev.event_target(),
                        if ev.value { "enable" } else { "disable" },
                    );
                }),
            ),
        ),
        false,
    ))
}

fn request(commands: &mut Commands, entity: Entity, action: &'static str) {
    let Some(target) = installed_target() else { return };
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |_| {
        let result = registration(target, action).await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let Ok(mut control) = world.get_entity_mut(entity) else {
                return;
            };
            control.remove::<InteractionDisabled>();
            let (enabled, key) = match result.as_deref() {
                Ok("both") => (true, "settings-general-cli-desc"),
                Ok("full") => (true, "settings-general-cli-full"),
                Ok("off") => (false, "settings-general-cli-desc"),
                Ok("conflict") => (false, "settings-general-cli-conflict"),
                _ => {
                    warn!(?result, "Unexpected CLI registration result");
                    (control.contains::<Checked>(), "settings-general-cli-failed")
                }
            };
            if enabled {
                control.insert(Checked);
            } else {
                control.remove::<Checked>();
            }
            let text = world.resource::<I18n>().t(key);
            for mut label in world
                .query_filtered::<&mut Text, With<CliDescription>>()
                .iter_mut(world)
            {
                label.set_if_neq(Text::new(text.clone()));
            }
        });
        Ok(queue)
    }));
}
