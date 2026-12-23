//! Network setting initialized from the page backend-settings snapshot.
use crate::{i18n::I18n, plugin::AsyncTask, ui::ui_event::WarningEvent};
use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, observe},
};
use lianyin_share::structs::invoke::{InvokeSenderTrait, SetAssistedActivationReceivingInvoke};

#[derive(Component, Default)]
pub(super) struct ReceivingSwitch {
    committed: Option<bool>,
    busy: bool,
}

pub(super) fn content(i18n: I18n, enabled: bool) -> impl Bundle {
    super::settings_row_with_initial_switch(
        i18n.t("settings-assisted-receiving"),
        i18n.t("settings-assisted-receiving-desc"),
        enabled,
        (
            ReceivingSwitch {
                committed: Some(enabled),
                busy: false,
            },
            observe(on_change),
        ),
    )
}

pub(super) fn apply_snapshot(world: &mut World, entity: Entity, enabled: bool) -> bool {
    let Some(mut state) = world.get_mut::<ReceivingSwitch>(entity) else {
        return false;
    };
    if state.busy || state.committed == Some(enabled) {
        return false;
    }
    state.committed = Some(enabled);
    true
}

fn on_change(ev: On<ValueChange<bool>>, mut states: Query<&mut ReceivingSwitch>, mut commands: Commands) {
    let entity = ev.event_target();
    let Ok(mut state) = states.get_mut(entity) else {
        return;
    };
    if state.busy || state.committed.is_none() {
        return;
    }
    state.busy = true;
    commands.entity(entity).insert(InteractionDisabled);
    let enabled = ev.value;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_assisted_activation_receiving(SetAssistedActivationReceivingInvoke { enabled })
            .await
            .map(|reply| reply.enabled);
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish(world, entity, result));
        Ok(cq)
    }));
}

fn finish(world: &mut World, entity: Entity, result: anyhow::Result<bool>) {
    let Some(mut state) = world.get_mut::<ReceivingSwitch>(entity) else {
        return;
    };
    state.busy = false;
    let failed = result.is_err();
    if let Ok(enabled) = result {
        state.committed = Some(enabled);
    }
    let committed = state.committed;
    let mut control = world.entity_mut(entity);
    if committed == Some(true) {
        control.insert(Checked);
    } else {
        control.remove::<Checked>();
    }
    if committed.is_some() {
        control.remove::<InteractionDisabled>();
    }
    if failed {
        world.commands().trigger(WarningEvent {
            i18n_key: "settings-assisted-receiving-save-failed".into(),
            args: Default::default(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // T2: the actual row must reflect the backend snapshot immediately,
    // including a persisted opt-out; construction does not fetch a default.
    #[test]
    fn assisted_activation_receiving_row_uses_saved_network_setting() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, crate::ui::viewport::ViewportPlugin));
        for enabled in [false, true] {
            let root = app
                .world_mut()
                .spawn(content(crate::i18n::build_i18n("en"), enabled))
                .id();
            let mut query = app
                .world_mut()
                .query::<(&ReceivingSwitch, Has<Checked>, Has<InteractionDisabled>)>();
            let (state, checked, disabled) = query.single(app.world()).unwrap();
            assert_eq!(checked, enabled);
            assert_eq!(state.committed, Some(enabled));
            assert!(!disabled);
            assert!(!state.busy);
            app.world_mut().despawn(root);
        }
    }

    #[test]
    fn assisted_activation_receiving_completion_restores_committed_value_and_ignores_removed_control() {
        let mut world = World::new();
        let old = world
            .spawn((
                ReceivingSwitch {
                    committed: Some(true),
                    busy: true,
                },
                InteractionDisabled,
            ))
            .id();
        finish(&mut world, old, Err(anyhow::anyhow!("synthetic write failure")));
        assert!(world.get::<Checked>(old).is_some());
        assert!(world.get::<InteractionDisabled>(old).is_none());
        finish(&mut world, old, Ok(false));
        assert!(world.get::<Checked>(old).is_none());
        world.despawn(old);
        let new = world.spawn((ReceivingSwitch::default(), InteractionDisabled)).id();
        finish(&mut world, old, Ok(true));
        assert_eq!(world.get::<ReceivingSwitch>(new).unwrap().committed, None);
        assert!(world.get::<InteractionDisabled>(new).is_some());
    }
}
