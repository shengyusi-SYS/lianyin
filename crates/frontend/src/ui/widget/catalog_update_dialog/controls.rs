//! Subscription controls use the persisted source, independently of card caches.

use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, observe},
};
use lianyin_share::structs::{
    catalog_metadata::CatalogUpdateTarget,
    invoke::{GetMusiclistInvoke, InvokeSenderTrait, SetCatalogSubscriptionAutoUpdateInvoke},
    library::Library,
    sharing::SharedContentMode,
};

use crate::{
    i18n::I18n,
    plugin::AsyncTask,
    ui::widget::setting_row::{settings_row, settings_row_with_initial_switch},
};

#[derive(Component)]
pub(super) struct SubscriptionAutoUpdate {
    target: CatalogUpdateTarget,
    busy: bool,
    confirmed: Option<bool>,
}

/// Root is a labeled subscription switch. On mount it reads the current source;
/// only a confirmed write changes Checked, and late results retain their owner.
pub(crate) fn subscription_auto_update_control(target: CatalogUpdateTarget, i18n: &I18n) -> impl Bundle {
    let label = i18n.t("catalog-update-auto");
    settings_row(
        label.clone(),
        "",
        ui_widget::design_system::switch_control(
            label,
            (
                SubscriptionAutoUpdate {
                    target,
                    busy: true,
                    confirmed: None,
                },
                InteractionDisabled,
                observe(on_toggle),
            ),
        ),
        false,
    )
}

/// The window has already read the authoritative library record for this section.
pub(super) fn library_auto_update_control(library: &Library, i18n: &I18n) -> Option<impl Bundle + use<>> {
    let (enabled, label, hint) = if let Some(source) = &library.private.external {
        (
            source.auto_update,
            i18n.t("library-external-auto-update"),
            i18n.t("library-external-auto-update-hint"),
        )
    } else {
        let source = library
            .private
            .source
            .as_ref()
            .filter(|source| source.mode == SharedContentMode::Favorited)?;
        (source.auto_update, i18n.t("catalog-update-auto"), String::new())
    };
    Some(settings_row_with_initial_switch(
        label,
        hint,
        enabled,
        (
            SubscriptionAutoUpdate {
                target: CatalogUpdateTarget::Library(library.meta.id.clone()),
                busy: false,
                confirmed: Some(enabled),
            },
            observe(on_toggle),
        ),
    ))
}

pub(super) fn initialize_controls(
    controls: Query<(Entity, &SubscriptionAutoUpdate), Added<SubscriptionAutoUpdate>>,
    mut commands: Commands,
) {
    for (entity, control) in &controls {
        let CatalogUpdateTarget::Musiclist(id) = &control.target else {
            continue;
        };
        let id = id.clone();
        let target = control.target.clone();
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let source = ivk.get_musiclist(GetMusiclistInvoke { id }).await.map(|detail| {
                detail
                    .music_list
                    .source_data
                    .filter(|source| source.mode == SharedContentMode::Favorited)
                    .map(|source| source.auto_update)
            });
            let result =
                source.and_then(|source| source.ok_or_else(|| anyhow::anyhow!("target no longer has a subscription")));
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| finish_control(world, entity, &target, result));
            Ok(cq)
        }));
    }
}

fn on_toggle(event: On<ValueChange<bool>>, mut controls: Query<&mut SubscriptionAutoUpdate>, mut commands: Commands) {
    let Ok(mut control) = controls.get_mut(event.source) else {
        return;
    };
    if control.busy {
        return;
    }
    control.busy = true;
    let entity = event.source;
    let target = control.target.clone();
    let enabled = event.value;
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_catalog_subscription_auto_update(SetCatalogSubscriptionAutoUpdateInvoke {
                target: target.clone(),
                enabled,
            })
            .await
            .map(|()| enabled);
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish_control(world, entity, &target, result));
        Ok(cq)
    }));
}

fn finish_control(world: &mut World, entity: Entity, target: &CatalogUpdateTarget, result: anyhow::Result<bool>) {
    let Some(mut control) = world.get_mut::<SubscriptionAutoUpdate>(entity) else {
        return;
    };
    if &control.target != target {
        return;
    }
    control.busy = false;
    let initialized = control.confirmed.is_some();
    if let Ok(enabled) = &result {
        control.confirmed = Some(*enabled);
    }
    match result {
        Ok(enabled) => {
            let mut control = world.entity_mut(entity);
            control.remove::<InteractionDisabled>();
            if enabled {
                control.insert(Checked);
            } else {
                control.remove::<Checked>();
            }
        }
        Err(error) => {
            // Keep the previously confirmed value. A failed mount stays disabled.
            tracing::warn!(error = %error, "subscription setting could not be loaded or saved");
            if initialized {
                world.entity_mut(entity).remove::<InteractionDisabled>();
            }
            super::warn_ui(world);
        }
    }
}
