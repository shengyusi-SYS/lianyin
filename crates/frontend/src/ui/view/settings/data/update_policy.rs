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
    invoke::{InvokeSenderTrait, SetCatalogUpdatePolicyInvoke},
    settings::CatalogUpdatePolicy,
};
use ui_widget::{Select, SelectChanged, SelectOption, SelectProps};

use crate::{i18n::I18n, plugin::AsyncTask, ui::ui_event::WarningEvent};

#[derive(Component, Default)]
#[component(on_add = initialize)]
struct UpdatePolicySelect {
    confirmed: Option<CatalogUpdatePolicy>,
    busy: bool,
}

const POLICIES: [(CatalogUpdatePolicy, &str, &str); 3] = [
    (
        CatalogUpdatePolicy::AcceptSource,
        "accept_source",
        "settings-catalog-update-accept-source",
    ),
    (
        CatalogUpdatePolicy::KeepLocal,
        "keep_local",
        "settings-catalog-update-keep-local",
    ),
    (CatalogUpdatePolicy::Ask, "ask", "settings-catalog-update-ask"),
];

fn value(policy: CatalogUpdatePolicy) -> &'static str {
    match policy {
        CatalogUpdatePolicy::AcceptSource => "accept_source",
        CatalogUpdatePolicy::KeepLocal => "keep_local",
        CatalogUpdatePolicy::Ask => "ask",
    }
}

pub(super) fn row(i18n: &I18n, chevron: bevy_resvg::prelude::UiSvg) -> impl Bundle + use<> {
    super::super::settings_row_with_real_select(
        i18n.t("settings-catalog-update-policy"),
        i18n.t("settings-catalog-update-policy-desc"),
        SelectProps {
            options: POLICIES
                .iter()
                .map(|(_, value, label)| SelectOption::new(*value, i18n.t(label)))
                .collect(),
            placeholder: i18n.t("loading"),
            chevron: Some(chevron.0),
            ..default()
        },
        (UpdatePolicySelect::default(), InteractionDisabled, observe(on_changed)),
        false,
    )
}

fn initialize(mut world: DeferredWorld, context: HookContext) {
    let entity = context.entity;
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .get_backend_settings()
            .await
            .map(|settings| settings.catalog_update_policy);
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish(world, entity, result, "settings-catalog-update-load-failed"));
        Ok(cq)
    }));
}

fn on_changed(
    ev: On<SelectChanged>,
    mut controls: Query<(&mut UpdatePolicySelect, &mut Select)>,
    mut commands: Commands,
) {
    let entity = ev.event_target();
    let Ok((mut state, mut select)) = controls.get_mut(entity) else {
        return;
    };
    // Widget changes are proposals; only the backend's committed value is shown.
    select.selected = state.confirmed.map(|policy| value(policy).into());
    let Some((policy, _, _)) = POLICIES.iter().find(|(_, value, _)| *value == ev.value) else {
        return;
    };
    if state.busy || state.confirmed.is_none() || state.confirmed == Some(*policy) {
        return;
    }
    let policy = *policy;
    state.busy = true;
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_catalog_update_policy(SetCatalogUpdatePolicyInvoke { policy })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish(world, entity, result, "settings-catalog-update-save-failed"));
        Ok(cq)
    }));
}

fn finish(world: &mut World, entity: Entity, result: anyhow::Result<CatalogUpdatePolicy>, error_key: &'static str) {
    let Ok(mut target) = world.get_entity_mut(entity) else {
        return;
    };
    let Some(mut state) = target.get_mut::<UpdatePolicySelect>() else {
        return;
    };
    state.busy = false;
    if let Ok(policy) = &result {
        state.confirmed = Some(*policy);
    }
    let confirmed = state.confirmed;
    if let Some(mut select) = target.get_mut::<Select>() {
        select.selected = confirmed.map(|policy| value(policy).into());
    }
    if confirmed.is_some() {
        target.remove::<InteractionDisabled>();
    }
    if let Err(error) = result {
        tracing::warn!(%error, "catalog update policy setting failed");
        world.trigger(WarningEvent {
            i18n_key: error_key.into(),
            args: default(),
        });
    }
}
