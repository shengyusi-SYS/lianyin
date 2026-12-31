//! 保存型偏好控件。`Checked` 与 `Select.selected` 持有已确认值，只额外保留在途操作。

use crate::{invoke_sender::InvokeSender, plugin::AsyncTask, ui::ui_event::WarningEvent};
use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, observe},
};
use ui_widget::{
    ControlledSelect, Select, SelectChanged,
    design_system::{set_checked, set_disabled},
};
use uuid::Uuid;

#[derive(Component, Default)]
struct PendingSave(Option<Uuid>);

impl PendingSave {
    fn start<T: Send + 'static, Fut: Future<Output = anyhow::Result<T>> + Send + 'static>(
        &mut self,
        commands: &mut Commands,
        entity: Entity,
        failure: &'static str,
        save: impl FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
        apply: fn(&mut World, Entity, T),
    ) {
        if self.0.is_some() {
            return;
        }
        let operation = Uuid::now_v7();
        self.0 = Some(operation);
        commands.entity(entity).insert(InteractionDisabled);
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let result = save(ivk).await;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                let Some(mut pending) = world.get_mut::<Self>(entity) else {
                    return;
                };
                if pending.0 != Some(operation) {
                    return;
                }
                pending.0 = None;
                set_disabled(world, entity, false);
                match result {
                    Ok(value) => apply(world, entity, value),
                    Err(error) => {
                        warn!(setting = failure, %error, "Failed to save preference");
                        world.trigger(WarningEvent {
                            i18n_key: failure.into(),
                            args: default(),
                        });
                    }
                }
            });
            Ok(queue)
        }));
    }
}

/// 挂在受控开关上。业务返回实际保存的值。
pub(crate) fn save_switch_on_change<Fut>(
    failure: &'static str,
    save: impl Fn(InvokeSender, bool) -> Fut + Send + Sync + Copy + 'static,
) -> impl Bundle
where
    Fut: Future<Output = anyhow::Result<bool>> + Send + 'static,
{
    save_switch_with_result(move |_| failure, save, set_checked)
}

/// 系统控制返回的可用性、说明等信息和开关值一起生效。
pub(crate) fn save_switch_with_result<T: Send + 'static, Fut>(
    failure: impl Fn(bool) -> &'static str + Send + Sync + 'static,
    save: impl Fn(InvokeSender, bool) -> Fut + Send + Sync + Copy + 'static,
    apply: fn(&mut World, Entity, T),
) -> impl Bundle
where
    Fut: Future<Output = anyhow::Result<T>> + Send + 'static,
{
    (
        PendingSave::default(),
        observe(
            move |event: On<ValueChange<bool>>,
                  mut controls: Query<(&mut PendingSave, Has<Checked>), Without<InteractionDisabled>>,
                  mut commands: Commands| {
                let entity = event.event_target();
                let enabled = event.value;
                if let Ok((mut pending, checked)) = controls.get_mut(entity)
                    && checked != enabled
                {
                    pending.start(
                        &mut commands,
                        entity,
                        failure(enabled),
                        move |ivk| save(ivk, enabled),
                        apply,
                    );
                }
            },
        ),
    )
}

/// 固定选项使用业务自己的值映射，选择器在确认前保留当前选项。
pub(crate) fn save_select_on_change<T: Send + Sync + 'static, Fut>(
    failure: &'static str,
    parse: fn(&str) -> Option<T>,
    save: impl Fn(InvokeSender, T) -> Fut + Send + Sync + Copy + 'static,
) -> impl Bundle
where
    Fut: Future<Output = anyhow::Result<&'static str>> + Send + 'static,
{
    save_select_with_result(failure, parse, save, apply_select_snapshot)
}

/// 保存后的附加操作（例如提示重启）只在收到所属控件的成功回执后执行。
pub(crate) fn save_select_with_result<T: Send + Sync + 'static, Fut>(
    failure: &'static str,
    parse: fn(&str) -> Option<T>,
    save: impl Fn(InvokeSender, T) -> Fut + Send + Sync + Copy + 'static,
    apply: fn(&mut World, Entity, &'static str),
) -> impl Bundle
where
    Fut: Future<Output = anyhow::Result<&'static str>> + Send + 'static,
{
    (
        ControlledSelect,
        PendingSave::default(),
        observe(
            move |event: On<SelectChanged>,
                  mut controls: Query<(&mut PendingSave, &Select), Without<InteractionDisabled>>,
                  mut commands: Commands| {
                let entity = event.event_target();
                if let Ok((mut pending, select)) = controls.get_mut(entity)
                    && select.selected.as_ref() != Some(&event.value)
                    && let Some(option) = parse(&event.value)
                {
                    pending.start(&mut commands, entity, failure, move |ivk| save(ivk, option), apply);
                }
            },
        ),
    )
}

/// 其他字段刷新时保留正在提交的操作。该字段已有新值时，以新快照取代迟到的回执。
fn supersede_save(world: &mut World, entity: Entity) {
    if let Some(mut pending) = world.get_mut::<PendingSave>(entity)
        && pending.0.is_some()
    {
        pending.0 = None;
        set_disabled(world, entity, false);
    }
}

pub(crate) fn apply_switch_snapshot(world: &mut World, entity: Entity, enabled: bool) {
    if world.get::<Checked>(entity).is_some() != enabled {
        supersede_save(world, entity);
        set_checked(world, entity, enabled);
    }
}

pub(crate) fn apply_select_snapshot(world: &mut World, entity: Entity, key: &str) {
    if let Some(mut select) = world.get_mut::<Select>(entity)
        && select.selected.as_deref() != Some(key)
    {
        select.selected = Some(key.into());
        supersede_save(world, entity);
    }
}
