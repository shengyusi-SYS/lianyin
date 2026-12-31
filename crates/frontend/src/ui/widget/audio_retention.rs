//! Network defaults and root overrides share the same committed-value control.
use super::setting_row::{settings_row_copy, settings_row_description, settings_row_title, settings_row_with_copy};
use crate::{i18n::I18n, plugin::AsyncTask, ui::ui_event::WarningEvent};
use bevy::{ecs::world::CommandQueue, prelude::*, ui::InteractionDisabled, ui_widgets::observe};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetAudioRetentionInvoke, SetLibraryScanPolicyInvoke},
    library::LibraryRetention,
    settings::AudioRetention,
};
use ui_widget::{Select, SelectChanged, SelectOption, SelectOptions, SelectProps};

#[derive(Component)]
struct Preference {
    root: Option<String>,
    committed: LibraryRetention,
}
#[derive(Component)]
struct Hint(Option<String>);

pub(crate) fn label(i18n: &I18n, value: AudioRetention) -> String {
    i18n.t(match value {
        AudioRetention::Direct => "audio-retention-direct",
        AudioRetention::Cache => "audio-retention-cache",
        AudioRetention::Save => "audio-cache-save",
    })
}

pub(crate) fn hint(i18n: &I18n, policy: LibraryRetention) -> String {
    if policy.effective() != AudioRetention::Save {
        String::new()
    } else if policy.main_shared {
        i18n.t("audio-retention-save-shared")
    } else {
        i18n.t("audio-retention-save")
    }
}

fn options(i18n: &I18n, policy: LibraryRetention, root: bool) -> Vec<SelectOption> {
    let mut options = Vec::with_capacity(4);
    if root {
        let mut args = FluentArgs::new();
        args.set("value", label(i18n, policy.inherited));
        options.push(SelectOption::new(
            "inherit",
            i18n.t_args("audio-retention-inherit", &args),
        ));
    }
    for value in [AudioRetention::Direct, AudioRetention::Cache, AudioRetention::Save] {
        options.push(SelectOption::new(value.as_str(), label(i18n, value)));
    }
    options
}

fn key(policy: LibraryRetention) -> String {
    policy.selected.map(AudioRetention::as_str).unwrap_or("inherit").into()
}

pub(crate) fn row(
    i18n: &I18n,
    root: Option<String>,
    policy: LibraryRetention,
    chevron: Option<bevy_resvg::prelude::UiSvg>,
) -> impl Bundle + use<> {
    let title = if root.is_some() {
        "library-playback-retention"
    } else {
        "settings-audio-retention"
    };
    settings_row_with_copy(
        settings_row_copy(
            settings_row_title(i18n.t(title)),
            (settings_row_description(hint(i18n, policy)), Hint(root.clone())),
        ),
        ui_widget::select(
            SelectProps {
                options: options(i18n, policy, root.is_some()),
                selected: Some(key(policy)),
                // The inherited library option includes the current default and
                // must be able to wrap in a compact properties dialog.
                dropdown_max_height: root.is_some().then_some(240.),
                chevron: chevron.map(|icon| icon.0),
                ..default()
            },
            (
                ui_widget::ControlledSelect,
                Preference {
                    root,
                    committed: policy,
                },
                observe(on_change),
            ),
        ),
        false,
    )
}

fn on_change(
    ev: On<SelectChanged>,
    controls: Query<&Preference, Without<InteractionDisabled>>,
    mut commands: Commands,
) {
    let entity = ev.source;
    let Ok(state) = controls.get(entity) else {
        return;
    };
    let committed = state.committed;
    let value = match ev.value.as_str() {
        "inherit" if state.root.is_some() => None,
        value => {
            let Ok(mode) = value.parse::<AudioRetention>() else {
                return;
            };
            Some(mode)
        }
    };
    if value == committed.selected {
        return;
    }
    let root = state.root.clone();
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let response = match (&root, value) {
            (Some(id), selection) => ivk
                .set_library_scan_policy(SetLibraryScanPolicyInvoke {
                    library_id: id.clone(),
                    retention: Some(selection),
                    ..default()
                })
                .await
                .map(|s| s.retention),
            (None, Some(retention)) => ivk
                .set_audio_retention(SetAudioRetentionInvoke { retention })
                .await
                .map(|saved| LibraryRetention {
                    selected: Some(saved.effective()),
                    ..saved
                }),
            (None, None) => unreachable!("only roots can inherit"),
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if world.get::<Preference>(entity).is_none() {
                return;
            }
            world.entity_mut(entity).remove::<InteractionDisabled>();
            match response {
                Ok(policy) => sync(world, root.as_deref(), policy),
                Err(error) => {
                    tracing::warn!(%error,"cannot change playback retention");
                    world.commands().trigger(WarningEvent {
                        i18n_key: "settings-audio-retention-save-failed".into(),
                        args: default(),
                    });
                }
            }
        });
        Ok(queue)
    }));
}

pub(crate) fn sync(world: &mut World, root: Option<&str>, policy: LibraryRetention) {
    let i18n = world.resource::<I18n>().clone();
    let mut changed = false;
    for (mut state, mut select, mut choices) in world
        .query::<(&mut Preference, &mut Select, &mut SelectOptions)>()
        .iter_mut(world)
    {
        if state.root.as_deref() != root || state.committed == policy {
            continue;
        }
        if state.committed.inherited != policy.inherited {
            choices.0 = options(&i18n, policy, root.is_some());
        }
        if state.committed.selected != policy.selected {
            select.selected = Some(key(policy));
        }
        state.committed = policy;
        changed = true;
    }
    if !changed {
        return;
    }
    for (id, mut text, mut node) in world.query::<(&Hint, &mut Text, &mut Node)>().iter_mut(world) {
        if id.0.as_deref() == root {
            text.set_if_neq(Text::new(hint(&i18n, policy)));
            let display = if text.0.is_empty() {
                Display::None
            } else {
                Display::Flex
            };
            if node.display != display {
                node.display = display;
            }
        }
    }
}
