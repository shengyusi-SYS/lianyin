use bevy::{
    ecs::{relationship::RelatedSpawner, world::CommandQueue},
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{ValueChange, checkbox_self_update, observe},
};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::invoke::{
    InvokeSenderTrait, PendingHwOccupyClaimInfo, RespondHwOccupyClaimInvoke, SetClaimAutoApproveInvoke,
};
use ui_widget::{TapActivate, design_system as ds};

use super::super::{
    settings_row_copy, settings_row_description, settings_row_title, settings_row_with_copy, settings_row_with_switch,
};
use crate::{
    plugin::AsyncTask,
    ui::{
        popup::PopupLayer,
        ui_event::{PendingHwOccupyClaimsChanged, WarningEvent},
    },
};

#[derive(Component)]
pub(crate) struct AutoApproveHwOccupySwitch;

#[derive(Component, Default)]
struct HwAutoApproveState {
    confirmed: bool,
    edited: bool,
    saving: bool,
}

fn hw_failure(world: &mut World) {
    world.trigger(WarningEvent {
        i18n_key: "settings-audio-device-mutation-failed".into(),
        args: Default::default(),
    });
}

#[derive(Component)]
pub(crate) struct PendingHwOccupyClaimSummary;

#[derive(Component)]
pub(crate) struct PendingHwOccupyClaimsDialogMarker(uuid::Uuid);

#[derive(Component)]
struct HwClaimResponsePending(uuid::Uuid);

#[derive(Event, Clone)]
pub(crate) struct OpenPendingHwOccupyClaimsDialog {
    source: Entity,
    claims: Vec<PendingHwOccupyClaimInfo>,
}

#[derive(Component)]
pub(crate) struct HwOccupySettingsMounted;

pub(super) fn auto_approve_hw_occupy_row(i18n: crate::i18n::I18n) -> impl Bundle {
    settings_row_with_switch(
        i18n.t("settings-playback-auto-approve-occupy"),
        i18n.t("settings-playback-auto-approve-occupy-desc"),
        (
            AutoApproveHwOccupySwitch,
            HwAutoApproveState::default(),
            observe(checkbox_self_update),
            observe(
                |ev: On<ValueChange<bool>>, mut states: Query<&mut HwAutoApproveState>, mut commands: Commands| {
                    let source = ev.source;
                    let Ok(mut state) = states.get_mut(source) else {
                        return;
                    };
                    if state.saving {
                        return;
                    }
                    let enabled = ev.value;
                    state.edited = true;
                    state.saving = true;
                    commands.entity(source).insert(InteractionDisabled);
                    commands.trigger(AsyncTask::spawn(async move |ivk| {
                        let result = ivk.set_claim_auto_approve(SetClaimAutoApproveInvoke { enabled }).await;
                        let mut cq = CommandQueue::default();
                        cq.push(move |world: &mut World| {
                            let Some(mut state) = world.get_mut::<HwAutoApproveState>(source) else {
                                return;
                            };
                            state.saving = false;
                            if result.is_ok() {
                                state.confirmed = enabled;
                            }
                            let confirmed = state.confirmed;
                            world.entity_mut(source).remove::<InteractionDisabled>();
                            if confirmed {
                                world.entity_mut(source).insert(Checked);
                            } else {
                                world.entity_mut(source).remove::<Checked>();
                            }
                            if result.is_err() {
                                hw_failure(world);
                            }
                        });
                        Ok(cq)
                    }));
                },
            ),
        ),
        false,
    )
}

pub(super) fn pending_claim_row(i18n: crate::i18n::I18n) -> impl Bundle {
    settings_row_with_copy(
        settings_row_copy(
            settings_row_title(i18n.t("settings-playback-pending-occupy")),
            (settings_row_description(i18n.t("loading")), PendingHwOccupyClaimSummary),
        ),
        (
            ds::labelled_button(
                i18n.t("settings-playback-pending-occupy-open"),
                ds::ButtonKind::Secondary,
                None,
            ),
            open_output_claims_button(),
        ),
        true,
    )
}

fn pending_claim_summary(i18n: &crate::i18n::I18n, count: usize) -> String {
    if count == 0 {
        return i18n.t("settings-playback-pending-occupy-empty");
    }
    let mut args = fluent_bundle::FluentArgs::new();
    args.set("count", count as i64);
    i18n.t_args("settings-playback-pending-occupy-count", &args)
}

pub(in crate::ui::view) fn open_output_claims_button() -> impl Bundle {
    observe(
        move |ev: On<TapActivate>,
              overlays: Query<Entity, Or<(With<ui_widget::DialogOverlay>, With<ds::ModalParts>)>>,
              disabled: Query<(), With<InteractionDisabled>>,
              mut commands: Commands| {
            let source = ev.event_target();
            if disabled.contains(source) {
                return;
            }
            let existing_overlays = overlays.iter().collect::<Vec<_>>();
            commands.entity(source).insert(InteractionDisabled);
            commands.trigger(AsyncTask::spawn(async move |ivk| {
                let claims = ivk.list_pending_hw_occupy_claims().await;
                let mut cq = CommandQueue::default();
                cq.push(move |world: &mut World| {
                    if world.get_entity(source).is_err() {
                        return;
                    }
                    world.entity_mut(source).remove::<InteractionDisabled>();
                    if world
                        .query_filtered::<Entity, Or<(With<ui_widget::DialogOverlay>, With<ds::ModalParts>)>>()
                        .iter(world)
                        .any(|entity| !existing_overlays.contains(&entity))
                    {
                        return;
                    }
                    match claims {
                        Ok(claims) => {
                            world.trigger(OpenPendingHwOccupyClaimsDialog { source, claims });
                        }
                        Err(_) => hw_failure(world),
                    }
                });
                Ok(cq)
            }));
        },
    )
}

pub(crate) fn on_hw_occupy_settings_mounted(ev: On<Insert<HwOccupySettingsMounted>>, mut commands: Commands) {
    let owner = ev.entity;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let settings = ivk.get_backend_settings().await;
        let pending = ivk.list_pending_hw_occupy_claims().await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get_entity(owner).is_err() {
                return;
            }
            let i18n = world.resource::<crate::i18n::I18n>();
            let summary = match &pending {
                Ok(claims) => pending_claim_summary(i18n, claims.len()),
                Err(_) => i18n.t("settings-network-pending-read-failed"),
            };
            let parts = super::card_parts(world, owner);
            for entity in parts {
                if let Ok(settings) = &settings
                    && let Some(mut state) = world.get_mut::<HwAutoApproveState>(entity)
                    && !state.edited
                {
                    state.confirmed = settings.auto_approve_hw_occupy;
                    if state.confirmed {
                        world.entity_mut(entity).insert(Checked);
                    } else {
                        world.entity_mut(entity).remove::<Checked>();
                    }
                }
                if world.get::<PendingHwOccupyClaimSummary>(entity).is_some() {
                    world.entity_mut(entity).insert(Text::new(summary.clone()));
                }
            }
            if settings.is_err() || pending.is_err() {
                hw_failure(world);
            }
        });
        Ok(cq)
    }));
}

pub(crate) fn on_pending_hw_occupy_claims_changed_audio(
    ev: On<PendingHwOccupyClaimsChanged>,
    mut commands: Commands,
    mut texts: Query<&mut Text, With<PendingHwOccupyClaimSummary>>,
    mut dialog_markers: Query<(Entity, &mut PendingHwOccupyClaimsDialogMarker)>,
    i18n: Res<crate::i18n::I18n>,
) {
    if !texts.is_empty() {
        let summary = pending_claim_summary(&i18n, ev.count);
        for mut text in &mut texts {
            if text.0 != summary {
                text.0.clone_from(&summary);
            }
        }
    }
    for (dialog, mut marker) in &mut dialog_markers {
        let token = uuid::Uuid::now_v7();
        marker.0 = token;
        let i18n = i18n.clone();
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let claims = ivk.list_pending_hw_occupy_claims().await;
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                if !world
                    .get::<PendingHwOccupyClaimsDialogMarker>(dialog)
                    .is_some_and(|marker| marker.0 == token)
                {
                    return;
                }
                match claims {
                    Ok(claims) => {
                        // Keep the original row until its own response settles, even if
                        // the backend list notification races the Invoke return.
                        let children = world
                            .get::<Children>(dialog)
                            .map(|children| children.iter().collect::<Vec<_>>())
                            .unwrap_or_default();
                        let mut retained = Vec::new();
                        for child in children {
                            if let Some(pending) = world.get::<HwClaimResponsePending>(child) {
                                retained.push(pending.0);
                            } else {
                                world.entity_mut(child).despawn();
                            }
                        }
                        let claims = claims
                            .into_iter()
                            .filter(|claim| !retained.contains(&claim.request_id))
                            .collect::<Vec<_>>();
                        if !claims.is_empty() || retained.is_empty() {
                            world
                                .entity_mut(dialog)
                                .with_children(|body| spawn_claims(body, claims, i18n));
                        }
                    }
                    Err(_) => hw_failure(world),
                }
            });
            Ok(cq)
        }));
    }
}

pub(crate) fn on_open_pending_hw_occupy_claims_dialog(
    ev: On<OpenPendingHwOccupyClaimsDialog>,
    mut commands: Commands,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(layer) = popup_layers.single() else { return };
    let opener = ev.source;
    let claims = ev.claims.clone();
    commands.queue(move |world: &mut World| {
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        let Some(modal) = crate::ui::popup::ordinary_modal(
            world,
            layer,
            opener,
            "pending-output-claims",
            i18n.t("settings-playback-pending-occupy"),
            None,
        ) else {
            return;
        };
        modal.close_button(world);
        if let Some(mut node) = world.get_mut::<Node>(modal.slots.footer) {
            node.display = Display::None;
        }
        world
            .spawn((
                ChildOf(modal.slots.body),
                PendingHwOccupyClaimsDialogMarker(uuid::Uuid::now_v7()),
                ClassList::new("ordinary-output-claims"),
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: px(8),
                    ..default()
                },
            ))
            .with_children(|body| spawn_claims(body, claims, i18n));
    });
}

fn spawn_claims(content: &mut RelatedSpawner<ChildOf>, claims: Vec<PendingHwOccupyClaimInfo>, i18n: crate::i18n::I18n) {
    if claims.is_empty() {
        content.spawn((
            Text::new(i18n.t("settings-playback-pending-occupy-empty")),
            ClassList::new("ordinary-action-caption"),
        ));
        return;
    }

    let dialog_content = content.target_entity();
    for claim in claims {
        let request_id = claim.request_id;
        let mut who = fluent_bundle::FluentArgs::new();
        who.set("name", claim.requester_name);
        let world = content.world_mut();
        let item = world
            .spawn((
                ChildOf(dialog_content),
                Node {
                    flex_direction: FlexDirection::Column,
                    ..default()
                },
            ))
            .id();
        let row = world
            .spawn((
                ChildOf(item),
                Node::default(),
                ClassList::new("ordinary-action-row"),
                children![(
                    Node::default(),
                    ClassList::new("ordinary-action-copy"),
                    children![
                        (Text::new(claim.device_name), ClassList::new("ordinary-action-title")),
                        (
                            Text::new(i18n.t_args("settings-playback-occupy-claim-by", &who)),
                            ClassList::new("ordinary-action-caption")
                        )
                    ],
                )],
            ))
            .id();
        let error = world
            .spawn((
                ChildOf(item),
                Text::new(i18n.t("settings-playback-occupy-claim-retry")),
                ClassList::new("ordinary-action-error"),
                Node {
                    display: Display::None,
                    ..default()
                },
            ))
            .id();
        let actions = world
            .spawn((ChildOf(row), Node::default(), ClassList::new("ordinary-action-buttons")))
            .id();
        let mut buttons = Vec::with_capacity(2);
        for (approve, key, kind) in [
            (false, "button-reject", ds::ButtonKind::Ghost),
            (true, "button-accept", ds::ButtonKind::Primary),
        ] {
            let button = world
                .spawn((ChildOf(actions), ds::labelled_button(i18n.t(key), kind, None)))
                .id();
            buttons.push((button, approve));
        }
        for (button, approve) in buttons.iter().copied() {
            let buttons = [buttons[0].0, buttons[1].0];
            let i18n = i18n.clone();
            world.entity_mut(button).observe(
                move |_: On<TapActivate>, pending: Query<(), With<HwClaimResponsePending>>, mut commands: Commands| {
                    if pending.contains(item) {
                        return;
                    }
                    commands.entity(item).insert(HwClaimResponsePending(request_id));
                    for button in buttons {
                        commands.entity(button).insert(InteractionDisabled);
                    }
                    let i18n = i18n.clone();
                    commands.trigger(AsyncTask::spawn(async move |ivk| {
                        let result = ivk
                            .respond_hw_occupy_claim(RespondHwOccupyClaimInvoke { request_id, approve })
                            .await;
                        let mut cq = CommandQueue::default();
                        cq.push(move |world: &mut World| {
                            if !world.entities().contains(item) {
                                return;
                            }
                            if result.is_ok() {
                                ui_widget::focus::leave_subtree(world, item, dialog_content);
                                world.entity_mut(item).despawn();
                                if world
                                    .get::<Children>(dialog_content)
                                    .is_none_or(|children| children.is_empty())
                                {
                                    world
                                        .entity_mut(dialog_content)
                                        .with_children(|body| spawn_claims(body, Vec::new(), i18n));
                                }
                            } else {
                                world.entity_mut(item).remove::<HwClaimResponsePending>();
                                if let Some(mut node) = world.get_mut::<Node>(error) {
                                    node.display = Display::Flex;
                                }
                                for button in buttons {
                                    world.entity_mut(button).remove::<InteractionDisabled>();
                                }
                            }
                        });
                        Ok(cq)
                    }));
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoke_sender::InvokeSender;
    use lianyin_share::structs::invoke::Ivk;

    #[derive(Resource, Default)]
    struct Feedback {
        tasks: Vec<AsyncTask>,
        warnings: usize,
    }

    // T2: drive the real switch observer through its Invoke and completion CQ;
    // a state-only test would miss the former read-and-invert request.
    #[tokio::test]
    async fn zone_audio_ux_hardware_switch_sends_selection_and_restores_after_failure() {
        let mut app = App::new();
        app.init_resource::<Feedback>()
            .add_observer(|mut ev: On<AsyncTask>, mut feedback: ResMut<Feedback>| {
                feedback.tasks.push(AsyncTask(ev.0.take()));
            })
            .add_observer(|_: On<WarningEvent>, mut feedback: ResMut<Feedback>| {
                feedback.warnings += 1;
            });
        app.world_mut()
            .spawn(auto_approve_hw_occupy_row(crate::i18n::build_i18n("en")));
        app.world_mut().flush();
        let switch = app
            .world_mut()
            .query_filtered::<Entity, With<AutoApproveHwOccupySwitch>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(ValueChange {
            source: switch,
            value: true,
            is_final: true,
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Feedback>().tasks.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let request = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("switch did not submit an Invoke")
            .unwrap();
        let Ivk::SetClaimAutoApprove(reply, params) = request else {
            panic!("the switch must submit its selection directly");
        };
        assert!(params.enabled);
        reply
            .send(Err(anyhow::anyhow!("synthetic settings write failure")))
            .unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        assert!(app.world().get::<Checked>(switch).is_none());
        assert!(app.world().get::<InteractionDisabled>(switch).is_none());
        assert_eq!(app.world().resource::<Feedback>().warnings, 1);
    }
}
