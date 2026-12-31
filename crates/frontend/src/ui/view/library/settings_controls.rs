//! Library settings use the management window snapshot and apply only committed values.

use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, observe},
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetLibraryScanPolicyInvoke, UpdateLibrarySharedInvoke},
    library::{Library, LibraryScanPolicy},
    sharing::SharedContentMode,
};
use ui_widget::{Select, SelectChanged, SelectOption, SelectProps};

use crate::{
    i18n::I18n,
    plugin::AsyncTask,
    ui::{
        ui_event::WarningEvent,
        widget::setting_row::{settings_row_with_initial_switch, settings_row_with_real_select},
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Setting {
    Shared,
    Basic,
    Watch,
}

#[derive(Component)]
struct LibrarySettingSwitch {
    library_id: String,
    setting: Setting,
    busy: bool,
}

pub(crate) fn mount<B: Bundle>(
    parent: &mut ChildSpawner,
    library: &Library,
    i18n: &I18n,
    auto_update: Option<B>,
    chevron: Option<bevy_resvg::prelude::UiSvg>,
) {
    let id = library.meta.id.clone();
    let shared = library.private.shared;
    let policy = library.private.scan_policy;
    let subscribed = library
        .private
        .source
        .as_ref()
        .is_some_and(|source| source.mode == SharedContentMode::Favorited);
    if !library.private.is_default && (library.private.source.is_none() || subscribed) {
        parent
            .spawn((
                Node::default(),
                ClassList::new("ordinary-library-options ordinary-library-policy"),
            ))
            .with_children(|rows| {
                if library.private.source.is_none() && library.private.external.is_none() {
                    let selected = location_key(policy.network_mount);
                    rows.spawn(settings_row_with_real_select(
                        i18n.t("library-resource-location"),
                        "",
                        SelectProps {
                            selected: Some(selected.into()),
                            options: vec![
                                SelectOption::new("local", i18n.t("library-resource-location-local")),
                                SelectOption::new("network", i18n.t("library-location-network")),
                            ],
                            chevron: chevron.as_ref().map(|icon| icon.0.clone()),
                            ..default()
                        },
                        (
                            ui_widget::ControlledSelect,
                            LibraryPolicySelect { library_id: id.clone() },
                            observe(on_policy_selected),
                        ),
                        false,
                    ));
                }
                rows.spawn(crate::ui::widget::audio_retention::row(
                    i18n,
                    Some(id.clone()),
                    policy.retention,
                    chevron,
                ));
            });
    }
    parent
        .spawn((
            Name::new("catalog_library_options"),
            Node::default(),
            ClassList::new("ordinary-library-options"),
        ))
        .with_children(|rows| {
            if let Some(auto_update) = auto_update {
                rows.spawn(auto_update);
            }
            if !subscribed && policy.watch_supported {
                rows.spawn(row(
                    i18n.t("library-auto-watch"),
                    i18n.t("library-auto-watch-hint"),
                    id.clone(),
                    Setting::Watch,
                    policy.auto_watch,
                ));
            }
            if !subscribed {
                rows.spawn(row(
                    i18n.t("library-basic-mode"),
                    i18n.t("library-basic-mode-hint"),
                    id.clone(),
                    Setting::Basic,
                    policy.basic_mode,
                ));
            }
            if !crate::local_preview(rows.world_mut()) {
                let share = i18n.t(if subscribed {
                    "library-dialog-share-local"
                } else {
                    "library-share-title"
                });
                rows.spawn(row(share, String::new(), id, Setting::Shared, shared));
            }
        });
}

fn row(label: String, description: String, library_id: String, setting: Setting, enabled: bool) -> impl Bundle {
    settings_row_with_initial_switch(
        label,
        description,
        enabled,
        (
            LibrarySettingSwitch {
                library_id,
                setting,
                busy: false,
            },
            observe(on_toggle),
        ),
    )
}

fn on_toggle(event: On<ValueChange<bool>>, mut controls: Query<&mut LibrarySettingSwitch>, mut commands: Commands) {
    let Ok(mut control) = controls.get_mut(event.source) else {
        return;
    };
    if control.busy {
        return;
    }
    control.busy = true;
    let entity = event.source;
    let library_id = control.library_id.clone();
    let setting = control.setting;
    let enabled = event.value;
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = match setting {
            Setting::Shared => ivk
                .update_library_shared(UpdateLibrarySharedInvoke {
                    library_id: library_id.clone(),
                    shared: enabled,
                })
                .await
                .map(|()| enabled),
            Setting::Basic | Setting::Watch => ivk
                .set_library_scan_policy(SetLibraryScanPolicyInvoke {
                    library_id: library_id.clone(),
                    basic_mode: matches!(setting, Setting::Basic).then_some(enabled),
                    auto_watch: matches!(setting, Setting::Watch).then_some(enabled),
                    ..Default::default()
                })
                .await
                .map(|policy| {
                    if matches!(setting, Setting::Basic) {
                        policy.basic_mode
                    } else {
                        policy.auto_watch
                    }
                }),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish(world, entity, &library_id, result));
        Ok(cq)
    }));
}

fn finish(world: &mut World, entity: Entity, library_id: &str, result: anyhow::Result<bool>) {
    let Some(mut control) = world.get_mut::<LibrarySettingSwitch>(entity) else {
        return;
    };
    if control.library_id != library_id {
        return;
    }
    control.busy = false;
    world.entity_mut(entity).remove::<InteractionDisabled>();
    match result {
        Ok(enabled) => {
            if enabled {
                world.entity_mut(entity).insert(Checked);
            } else {
                world.entity_mut(entity).remove::<Checked>();
            }
        }
        Err(error) => show_error(world, &error),
    }
}

#[derive(Component)]
struct LibraryPolicySelect {
    library_id: String,
}

fn location_key(network: bool) -> &'static str {
    if network { "network" } else { "local" }
}

fn on_policy_selected(
    event: On<SelectChanged>,
    controls: Query<(&LibraryPolicySelect, &Select), Without<InteractionDisabled>>,
    mut commands: Commands,
) {
    let source = event.source;
    let Ok((control, select)) = controls.get(source) else {
        return;
    };
    if select.selected.as_ref() == Some(&event.value) {
        return;
    }
    let patch = SetLibraryScanPolicyInvoke {
        library_id: control.library_id.clone(),
        network_mount: Some(event.value == "network"),
        ..default()
    };
    commands.entity(source).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.set_library_scan_policy(patch).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(control) = world.get::<LibraryPolicySelect>(source) else {
                return;
            };
            let id = control.library_id.clone();
            world.entity_mut(source).remove::<InteractionDisabled>();
            match result {
                Ok(policy) => sync_policy(world, &id, policy),
                Err(error) => show_error(world, &error),
            }
        });
        Ok(cq)
    }));
}

// Changing the folder location also changes an inherited quick-scan default.
fn sync_policy(world: &mut World, library_id: &str, policy: LibraryScanPolicy) {
    crate::ui::widget::audio_retention::sync(world, Some(library_id), policy.retention);
    for (control, mut select) in world.query::<(&LibraryPolicySelect, &mut Select)>().iter_mut(world) {
        let key = location_key(policy.network_mount);
        if control.library_id == library_id && select.selected.as_deref() != Some(key) {
            select.selected = Some(key.into());
        }
    }
    let mut switches = world.query::<(Entity, &LibrarySettingSwitch)>();
    let basic = switches.iter(world).find_map(|(entity, control)| {
        (control.library_id == library_id && control.setting == Setting::Basic && !control.busy).then_some(entity)
    });
    if let Some(entity) = basic {
        if policy.basic_mode {
            world.entity_mut(entity).insert(Checked);
        } else {
            world.entity_mut(entity).remove::<Checked>();
        }
    }
}

fn show_error(world: &mut World, error: &anyhow::Error) {
    tracing::warn!(%error, "library settings could not be loaded or saved");
    world.commands().trigger(WarningEvent {
        i18n_key: "library-scan-settings-error".into(),
        args: Default::default(),
    });
}

#[cfg(test)]
mod tests;
