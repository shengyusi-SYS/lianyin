use bevy::{ecs::world::CommandQueue, prelude::*, ui::InteractionDisabled, ui_widgets::observe};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, SetFrontendSettingsInvoke},
    settings::RenderBackend,
};
use ui_widget::{Select, SelectChanged, SelectOption, SelectProps};

use crate::{i18n::I18n, plugin::AsyncTask, render_backend, ui::ui_event::WarningEvent};

#[derive(Component, Default)]
struct RenderBackendSelect {
    confirmed: RenderBackend,
    busy: bool,
}

pub(super) fn row(i18n: &I18n, chevron: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    let options = render_backend::choices()
        .map(|backend| {
            let value = render_backend::value(backend);
            let label = if backend == RenderBackend::Auto {
                i18n.t("settings-general-render-backend-auto")
            } else {
                value.to_string()
            };
            SelectOption::new(value, label)
        })
        .collect();
    super::settings_row_with_real_select(
        i18n.t("settings-general-render-backend"),
        i18n.t("settings-general-render-backend-desc"),
        SelectProps {
            options,
            chevron: Some(chevron.0),
            selected: None,
            placeholder: i18n.t("settings-general-render-backend-auto"),
            ..default()
        },
        (RenderBackendSelect::default(), InteractionDisabled, observe(on_changed)),
        false,
    )
}

pub(super) fn sync(world: &mut World, owner: Entity, preference: RenderBackend) {
    let owned = super::general::general_controls::<RenderBackendSelect>(world, Some(owner));
    let preference = render_backend::supported_preference(preference);
    let mut query = world.query::<(Entity, &mut RenderBackendSelect, &mut Select)>();
    let entities: Vec<_> = query
        .iter_mut(world)
        .filter_map(|(entity, mut state, mut select)| {
            if !owned.contains(&entity) || state.busy {
                return None;
            }
            state.confirmed = preference;
            select.selected = Some(render_backend::value(preference).into());
            Some(entity)
        })
        .collect();
    for entity in entities {
        world.entity_mut(entity).remove::<InteractionDisabled>();
    }
}

fn on_changed(
    ev: On<SelectChanged>,
    mut controls: Query<(&mut RenderBackendSelect, &mut Select)>,
    mut commands: Commands,
) {
    let entity = ev.event_target();
    let Ok((mut state, mut select)) = controls.get_mut(entity) else {
        return;
    };
    // Only show the persisted choice until the write succeeds.
    select.selected = Some(render_backend::value(state.confirmed).into());
    let Some(preference) = render_backend::choices().find(|&backend| render_backend::value(backend) == ev.value) else {
        return;
    };
    if state.busy || preference == state.confirmed {
        return;
    }
    state.busy = true;
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_frontend_settings(SetFrontendSettingsInvoke::RenderBackend(preference))
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish_write(world, entity, preference, result));
        Ok(cq)
    }));
}

fn finish_write(world: &mut World, entity: Entity, preference: RenderBackend, result: anyhow::Result<()>) {
    if let Ok(mut target) = world.get_entity_mut(entity) {
        let confirmed = if let Some(mut state) = target.get_mut::<RenderBackendSelect>() {
            state.busy = false;
            if result.is_ok() {
                state.confirmed = preference;
            }
            state.confirmed
        } else {
            return;
        };
        if let Some(mut select) = target.get_mut::<Select>() {
            select.selected = Some(render_backend::value(confirmed).into());
        }
        target.remove::<InteractionDisabled>();
    }
    if let Err(error) = result {
        warn!(%error, "could not save render backend preference");
        world.trigger(WarningEvent {
            i18n_key: "settings-general-display-save-failed".into(),
            args: default(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // T1: only the setting's ECS state; no renderer, user configuration or backend runtime.
    #[test]
    fn completion_confirms_only_successful_writes_and_allows_retry_after_failure() {
        for success in [false, true] {
            let mut world = World::new();
            let entity = world
                .spawn((
                    RenderBackendSelect {
                        confirmed: RenderBackend::Auto,
                        busy: true,
                    },
                    Select {
                        selected: Some("Auto".into()),
                    },
                    InteractionDisabled,
                ))
                .id();
            let result = if success {
                Ok(())
            } else {
                Err(anyhow::anyhow!("synthetic write failure"))
            };
            finish_write(&mut world, entity, RenderBackend::Vulkan, result);
            let expected = if success { "Vulkan" } else { "Auto" };
            assert_eq!(world.get::<Select>(entity).unwrap().selected.as_deref(), Some(expected));
            assert!(!world.get::<RenderBackendSelect>(entity).unwrap().busy);
            assert!(world.get::<InteractionDisabled>(entity).is_none());
        }
    }
}
