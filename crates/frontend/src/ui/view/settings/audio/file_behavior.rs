use bevy::{
    ecs::{
        lifecycle::HookContext,
        world::{CommandQueue, DeferredWorld},
    },
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::observe,
};
use lianyin_share::structs::{
    audio_input::FilePlaybackBehavior,
    invoke::{InvokeSenderTrait, SetFilePlaybackBehaviorInvoke},
};
use ui_widget::{Select, SelectChanged, SelectOption, SelectProps};

use crate::{i18n::I18n, plugin::AsyncTask, ui::ui_event::WarningEvent};

#[derive(Component, Default)]
#[component(on_add = initialize)]
struct FileBehaviorSelect {
    confirmed: Option<FilePlaybackBehavior>,
    busy: bool,
}

fn value(behavior: FilePlaybackBehavior) -> &'static str {
    match behavior {
        FilePlaybackBehavior::Overlay => "overlay",
        FilePlaybackBehavior::Replace => "replace",
    }
}

pub(in crate::ui::view::settings) fn row(i18n: &I18n, is_last: bool) -> impl Bundle + use<> {
    super::super::settings_row_with_real_select(
        i18n.t("settings-audio-file-behavior"),
        i18n.t("settings-audio-file-behavior-desc"),
        SelectProps {
            options: vec![
                SelectOption::new("overlay", i18n.t("settings-audio-file-overlay")),
                SelectOption::new("replace", i18n.t("settings-audio-file-replace")),
            ],
            placeholder: i18n.t("loading"),
            ..default()
        },
        (FileBehaviorSelect::default(), InteractionDisabled, observe(on_changed)),
        is_last,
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
        queue.push(move |world: &mut World| finish(world, entity, result));
        Ok(queue)
    }));
}

fn on_changed(
    event: On<SelectChanged>,
    mut controls: Query<(&mut FileBehaviorSelect, &mut Select)>,
    mut commands: Commands,
) {
    let entity = event.event_target();
    let Ok((mut state, mut select)) = controls.get_mut(entity) else {
        return;
    };
    select.selected = state.confirmed.map(|behavior| value(behavior).into());
    let behavior = match event.value.as_str() {
        "overlay" => FilePlaybackBehavior::Overlay,
        "replace" => FilePlaybackBehavior::Replace,
        _ => return,
    };
    if state.busy || state.confirmed.is_none() || state.confirmed == Some(behavior) {
        return;
    }
    state.busy = true;
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_file_playback_behavior(SetFilePlaybackBehaviorInvoke { behavior })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| finish(world, entity, result));
        Ok(queue)
    }));
}

fn finish(world: &mut World, entity: Entity, result: anyhow::Result<FilePlaybackBehavior>) {
    let Ok(mut target) = world.get_entity_mut(entity) else {
        return;
    };
    let Some(mut state) = target.get_mut::<FileBehaviorSelect>() else {
        return;
    };
    state.busy = false;
    if let Ok(behavior) = &result {
        state.confirmed = Some(*behavior);
    }
    let confirmed = state.confirmed;
    if let Some(mut select) = target.get_mut::<Select>() {
        select.selected = confirmed.map(|behavior| value(behavior).into());
    }
    if confirmed.is_some() {
        target.remove::<InteractionDisabled>();
    }
    if let Err(error) = result {
        tracing::warn!(%error, "audio file behavior setting failed");
        world.trigger(WarningEvent {
            i18n_key: "settings-audio-file-behavior-failed".into(),
            args: default(),
        });
    }
}
