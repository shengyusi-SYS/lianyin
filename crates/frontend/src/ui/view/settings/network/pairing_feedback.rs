//! Pairing controls read the pending snapshot; success comes from the exact local save receipt.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use bevy::{
    ecs::{relationship::RelatedSpawner, spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::observe,
    window::RequestRedraw,
};
use lianyin_share::structs::{
    emit::PairingProgressMsg,
    invoke::{
        CancelPairingInvoke, GetPairingStatusInvoke, InitiatePairingInvoke, InitiatePairingReturn, InvokeSenderTrait,
        PairingComparisonView, PairingFailure, PairingRecovery, PairingSessionRef, PairingStatus, PendingRequestInfo,
        PendingRequestKind,
    },
};
use ui_widget::{TapActivate, ThemeTextColor, controls::toast::ShowToast, design_system as ds, tokens};
use uuid::Uuid;

use crate::{i18n::I18n, plugin::AsyncTask};

use super::{CachedPendingActionLocks, PendingActionLocks};

#[derive(Event)]
pub(crate) struct PairingProgress(pub PairingProgressMsg);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PairingCard {
    pub(super) session: PairingSessionRef,
    pub(super) view: PairingComparisonView,
}

impl PairingCard {
    pub(super) fn from_pending(request: &PendingRequestInfo) -> Option<Self> {
        let (pairing_session_id, view) = match &request.kind {
            PendingRequestKind::PairingInitiator {
                pairing_session_id,
                comparison,
            }
            | PendingRequestKind::PairingResponder {
                pairing_session_id,
                comparison,
            } => (*pairing_session_id, comparison),
            _ => return None,
        };
        Some(Self {
            session: PairingSessionRef {
                request_id: request.request_id,
                pairing_session_id,
            },
            view: view.clone(),
        })
    }
}

#[derive(Resource, Default)]
struct StartOperations(HashMap<String, (Uuid, PairingStatus)>);

#[derive(Resource, Default)]
struct BoundReceipts(HashMap<String, BoundReceipt>);

struct BoundReceipt {
    session: PairingSessionRef,
    until: Instant,
    verified: bool,
}

impl BoundReceipts {
    const DISPLAY_FOR: Duration = Duration::from_secs(8);

    fn observe(&mut self, endpoint: String, session: PairingSessionRef) {
        const CAPACITY: usize = 16;
        if self.0.len() >= CAPACITY
            && !self.0.contains_key(&endpoint)
            && let Some(oldest) = self
                .0
                .iter()
                .min_by_key(|(_, receipt)| receipt.until)
                .map(|(key, _)| key.clone())
        {
            self.0.remove(&oldest);
        }
        self.0.insert(
            endpoint,
            BoundReceipt {
                session,
                until: Instant::now() + Self::DISPLAY_FOR,
                verified: false,
            },
        );
    }

    fn verify(&mut self, endpoint: &str, session: PairingSessionRef) {
        if let Some(receipt) = self.0.get_mut(endpoint)
            && receipt.session == session
            && receipt.until > Instant::now()
        {
            receipt.verified = true;
            receipt.until = Instant::now() + Self::DISPLAY_FOR;
        }
    }

    fn current(&self, endpoint: &str, expected: Option<PairingSessionRef>) -> Option<&BoundReceipt> {
        self.0.get(endpoint).filter(|receipt| {
            expected.is_none_or(|session| receipt.session == session) && receipt.until > Instant::now()
        })
    }
}

pub(super) fn install(app: &mut App) {
    app.init_resource::<StartOperations>()
        .init_resource::<BoundReceipts>()
        .add_observer(on_pairing_progress)
        .add_systems(Update, (maintain_bound_receipts, sync_held_pairing_cards).chain())
        .add_systems(Update, sync_binding_buttons);
}

fn status_copy(status: PairingStatus, i18n: &I18n) -> String {
    use PairingFailure as Failure;
    use PairingStatus as Status;
    i18n.t(match status {
        Status::Connecting => "pairing-progress-connecting",
        Status::SendingRequest | Status::AwaitingComparison => "pairing-comparison-waiting-for-code",
        Status::CompareCodes => "pairing-comparison-instruction",
        Status::WaitingForPeer => "pairing-comparison-waiting-for-peer",
        Status::Finishing => "pairing-comparison-finishing",
        Status::Bound => "pairing-progress-bound",
        Status::Failed { reason, .. } => match reason {
            Failure::ActivationRequired => "pairing-progress-activation-required",
            Failure::Cancelled => "pairing-progress-cancelled",
            Failure::Expired => "pairing-progress-expired",
            Failure::InvalidConfirmation => "pairing-progress-invalid-confirmation",
            Failure::ConfirmationUnknown => "pairing-progress-confirmation-unknown",
            Failure::RateLimited => "settings-network-pairing-request-rate-limited",
            Failure::SaveFailed => "pairing-progress-save-local",
            Failure::Superseded => "pairing-ended-superseded",
            Failure::Unavailable => "pairing-ended-unreachable",
            _ => "pairing-ended-rejected",
        },
    })
}

fn on_pairing_progress(
    event: On<PairingProgress>,
    mut operations: ResMut<StartOperations>,
    mut receipts: ResMut<BoundReceipts>,
    mut commands: Commands,
) {
    let msg = &event.0;
    if let Some(id) = msg.operation_id
        && msg.session.is_none()
    {
        if let Some((current, status)) = operations.0.get_mut(&msg.endpoint_id)
            && *current == id
        {
            *status = msg.status;
        }
        return;
    }
    let Some(session) = msg.session else { return };
    let bound = msg.status == PairingStatus::Bound;
    if bound {
        receipts.observe(msg.endpoint_id.clone(), session);
    } else if receipts
        .0
        .get(&msg.endpoint_id)
        .is_some_and(|receipt| receipt.session == session)
    {
        receipts.0.remove(&msg.endpoint_id);
    }
    if !bound
        && !matches!(
            msg.status,
            PairingStatus::Failed {
                recovery: PairingRecovery::Restart,
                ..
            }
        )
    {
        return;
    }
    if matches!(
        msg.status,
        PairingStatus::Failed {
            reason: PairingFailure::Superseded | PairingFailure::Cancelled,
            ..
        }
    ) {
        return;
    }
    let msg = msg.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let status = ivk
            .get_pairing_status(GetPairingStatusInvoke {
                endpoint_id: msg.endpoint_id.clone(),
                session,
            })
            .await?;
        let pending = ivk.get_pending_requests().await?;
        let pending = PendingActionLocks::from_requests(&pending.requests);
        let mut queue = CommandQueue::default();
        if status == Some(msg.status) && !has_replacement(&pending, &msg.endpoint_id, session) {
            queue.push(move |world: &mut World| {
                if world
                    .query::<&CachedPendingActionLocks>()
                    .iter(world)
                    .any(|locks| has_replacement(&locks.0, &msg.endpoint_id, session))
                {
                    return;
                }
                if bound {
                    world.resource_mut::<BoundReceipts>().verify(&msg.endpoint_id, session);
                } else {
                    let message = status_copy(msg.status, world.resource::<I18n>());
                    world.commands().trigger(ShowToast::warning(message).duration_ms(5000));
                }
            });
        }
        Ok(queue)
    }));
}

fn has_replacement(locks: &PendingActionLocks, endpoint: &str, session: PairingSessionRef) -> bool {
    locks
        .pairing(endpoint)
        .is_some_and(|current| current.session != session)
}

/// Keeps the pending row in place for its exact completion.
#[derive(Component)]
pub(super) struct HeldPairingCard {
    endpoint: String,
    session: PairingSessionRef,
    label: Entity,
}

pub(super) fn hold_pairing_card(
    world: &mut World,
    row: Entity,
    endpoint: &str,
    expected: Option<PairingSessionRef>,
    title: String,
    icon: bevy_resvg::prelude::UiSvg,
    focus_fallback: Entity,
    i18n: &I18n,
) -> bool {
    let Some(receipt) = world
        .get_resource::<BoundReceipts>()
        .and_then(|receipts| receipts.current(endpoint, expected))
    else {
        return false;
    };
    let (session, status) = (receipt.session, receipt.status());
    ui_widget::focus::leave_subtree(world, row, focus_fallback);
    world.entity_mut(row).despawn_children();
    world.spawn((ChildOf(row), super::remote_card::device_row_icon(icon)));
    let copy = world
        .spawn((
            ChildOf(row),
            Node {
                flex_direction: FlexDirection::Column,
                min_width: Val::ZERO,
                row_gap: px(3),
                ..default()
            },
            children![(
                Text::new(title),
                TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                bevy_flair::prelude::ClassList::new("ly-remote-device-name"),
                ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
                ThemeTextColor(tokens::TEXT_PRIMARY),
            )],
        ))
        .id();
    let label = world
        .spawn((
            ChildOf(copy),
            Text::new(status_copy(status, i18n)),
            bevy_flair::prelude::ClassList::new("ly-remote-device-caption"),
            ThemeTextColor(tokens::TEXT_MUTED),
        ))
        .id();
    world.entity_mut(row).insert(HeldPairingCard {
        endpoint: endpoint.to_owned(),
        session,
        label,
    });
    true
}

impl BoundReceipt {
    fn status(&self) -> PairingStatus {
        if self.verified {
            PairingStatus::Bound
        } else {
            PairingStatus::Finishing
        }
    }
}

fn sync_held_pairing_cards(
    receipts: Res<BoundReceipts>,
    i18n: Res<I18n>,
    rows: Query<(Entity, &HeldPairingCard, &ChildOf)>,
    mut labels: Query<&mut Text>,
    mut commands: Commands,
) {
    if !receipts.is_changed() {
        return;
    }
    for (row, held, parent) in &rows {
        if let Some(receipt) = receipts.current(&held.endpoint, Some(held.session)) {
            if let Ok(mut label) = labels.get_mut(held.label) {
                label.set_if_neq(Text::new(status_copy(receipt.status(), &i18n)));
            }
        } else {
            let parent = parent.parent();
            commands.queue(move |world: &mut World| {
                world.despawn(row);
                super::pending_request::sync_pending_section(world, parent);
                if let Some(mut redraw) = world.get_resource_mut::<Messages<RequestRedraw>>() {
                    redraw.write(RequestRedraw);
                }
            });
        }
    }
}

fn maintain_bound_receipts(
    mut receipts: ResMut<BoundReceipts>,
    locks: Query<Ref<CachedPendingActionLocks>>,
    demand: Option<ResMut<ui_widget::UiUpdateDemand>>,
) {
    let now = Instant::now();
    if receipts.0.values().any(|receipt| receipt.until <= now) || locks.iter().any(|locks| locks.is_changed()) {
        receipts.0.retain(|endpoint, receipt| {
            receipt.until > now
                && !locks
                    .iter()
                    .any(|locks| has_replacement(&locks.0, endpoint, receipt.session))
        });
    }
    if let Some(mut demand) = demand
        && let Some(until) = receipts.0.values().map(|receipt| receipt.until).min()
    {
        demand.wake_at(until);
    }
}

fn sync_binding_buttons(
    operations: Res<StartOperations>,
    i18n: Res<I18n>,
    buttons: Query<(Entity, Ref<StartPairing>, &Children, Has<InteractionDisabled>)>,
    mut labels: Query<&mut Text>,
    mut commands: Commands,
) {
    for (entity, target, children, disabled) in &buttons {
        if !operations.is_changed() && !target.is_added() {
            continue;
        }
        let binding = operations.0.contains_key(&target.0);
        if let Some(mut label) = children
            .iter()
            .find(|&child| labels.contains(child))
            .and_then(|child| labels.get_mut(child).ok())
        {
            label.set_if_neq(Text::new(i18n.t(if binding {
                "pairing-binding"
            } else {
                "button-bind"
            })));
        }
        if binding && !disabled {
            commands.entity(entity).insert(InteractionDisabled);
        } else if !binding && disabled {
            commands.entity(entity).remove::<InteractionDisabled>();
        }
    }
}

#[derive(Component)]
struct StartPairing(String);

pub(super) fn bind_button(endpoint: String, i18n: &I18n, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        ds::labelled_button(i18n.t("button-bind"), ds::ButtonKind::Secondary, Some(icon)),
        StartPairing(endpoint),
        observe(start_pairing),
    )
}

fn start_pairing(
    ev: On<TapActivate>,
    buttons: Query<&StartPairing, Without<InteractionDisabled>>,
    form: super::super::dialog_form::DialogForm,
    mut operations: ResMut<StartOperations>,
    mut commands: Commands,
) {
    let Ok(button) = buttons.get(ev.entity) else { return };
    let endpoint = button.0.clone();
    if operations.0.contains_key(&endpoint) {
        return;
    }
    let dialog = form.overlay(ev.entity);
    if let Some(dialog) = dialog {
        commands
            .entity(dialog)
            .insert(super::find_device_dialog::PairingFromLookup);
    }
    let operation = Uuid::new_v4();
    operations
        .0
        .insert(endpoint.clone(), (operation, PairingStatus::Connecting));
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .initiate_pairing(InitiatePairingInvoke {
                target_endpoint_id: endpoint.clone(),
                operation_id: Some(operation),
                direct_address: None,
            })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let mut operations = world.resource_mut::<StartOperations>();
            let Some((_, status)) = operations.0.get(&endpoint).copied().filter(|(id, _)| *id == operation) else {
                return;
            };
            operations.0.remove(&endpoint);
            let failure = match result {
                Ok(InitiatePairingReturn::AlreadyBound) => {
                    if let Some(dialog) = dialog {
                        world.trigger(ui_widget::RequestDialogClose { entity: dialog });
                    }
                    return;
                }
                Ok(InitiatePairingReturn::Started { .. } | InitiatePairingReturn::ConvergedAsResponder { .. }) => {
                    return;
                }
                Ok(InitiatePairingReturn::RateLimited) => "settings-network-pairing-request-rate-limited",
                Err(_) => {
                    if world
                        .query::<&CachedPendingActionLocks>()
                        .iter(world)
                        .any(|locks| locks.0.pairing(&endpoint).is_some())
                    {
                        return;
                    }
                    let i18n = world.resource::<I18n>();
                    let message = if matches!(status, PairingStatus::Failed { .. }) {
                        status_copy(status, i18n)
                    } else {
                        i18n.t("pairing-ended-unreachable")
                    };
                    world.trigger(ShowToast::warning(message).duration_ms(5000));
                    return;
                }
            };
            let message = world.resource::<I18n>().t(failure);
            world.trigger(ShowToast::warning(message).duration_ms(5000));
        });
        Ok(queue)
    }));
}

#[derive(Clone, Copy)]
enum ComparisonAction {
    Confirm,
    Continue,
    Cancel,
}

#[derive(Component)]
pub(super) struct PairingComparisonStatus;

pub(super) fn comparison_panel(pairing: PairingCard, i18n: &I18n) -> impl Bundle + use<> {
    let i18n = i18n.clone();
    (
        Node {
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Stretch,
            min_width: Val::ZERO,
            align_self: AlignSelf::Stretch,
            margin: UiRect::top(px(4)),
            row_gap: px(8),
            ..default()
        },
        Children::spawn(SpawnWith(move |row: &mut RelatedSpawner<ChildOf>| {
            if matches!(
                pairing.view.status,
                PairingStatus::CompareCodes | PairingStatus::WaitingForPeer
            ) && let Some((first, last)) = pairing.view.code.as_deref().and_then(|code| code.split_at_checked(3))
            {
                row.spawn((
                    Text::new(format!("{first} {last}")),
                    TextLayout::no_wrap(),
                    Node {
                        align_self: AlignSelf::FlexStart,
                        ..default()
                    },
                    bevy_flair::prelude::ClassList::new("ly-pairing-comparison-code"),
                ));
            }
            row.spawn((
                Name::new("pairing_comparison_status"),
                PairingComparisonStatus,
                Text::new(status_copy(pairing.view.status, &i18n)),
                TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                Node {
                    min_width: Val::ZERO,
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY),
                bevy_flair::prelude::ClassList::new("ly-remote-device-caption"),
            ));
        })),
    )
}

pub(super) fn comparison_actions(endpoint: String, pairing: PairingCard, i18n: I18n) -> impl Bundle {
    let action = match pairing.view.status {
        PairingStatus::Failed {
            recovery: PairingRecovery::Retry,
            ..
        } => Some((
            ComparisonAction::Continue,
            "pairing-comparison-continue",
            ds::ButtonKind::Primary,
        )),
        PairingStatus::WaitingForPeer => Some((
            ComparisonAction::Continue,
            "pairing-comparison-continue",
            ds::ButtonKind::Secondary,
        )),
        PairingStatus::CompareCodes if pairing.view.code.is_some() && !pairing.view.locally_confirmed => Some((
            ComparisonAction::Confirm,
            "pairing-comparison-confirm",
            ds::ButtonKind::Primary,
        )),
        _ => None,
    };
    (
        bevy_flair::prelude::ClassList::new("ly-pairing-comparison-actions"),
        super::pending_request::pending_actions_node(),
        Children::spawn(SpawnWith(move |actions: &mut RelatedSpawner<ChildOf>| {
            actions.spawn(comparison_button(
                &endpoint,
                pairing.session,
                ComparisonAction::Cancel,
                i18n.t("pairing-comparison-cancel"),
                ds::ButtonKind::Ghost,
            ));
            if let Some((action, key, kind)) = action {
                actions.spawn(comparison_button(&endpoint, pairing.session, action, i18n.t(key), kind));
            }
        })),
    )
}

fn comparison_button(
    endpoint: &str,
    session: PairingSessionRef,
    action: ComparisonAction,
    label: String,
    kind: ds::ButtonKind,
) -> impl Bundle {
    let endpoint = endpoint.to_owned();
    (
        ds::labelled_button(label, kind, None),
        observe(
            move |ev: On<TapActivate>, disabled: Query<(), With<InteractionDisabled>>, mut commands: Commands| {
                if disabled.contains(ev.entity) {
                    return;
                }
                let button = ev.entity;
                let endpoint = endpoint.clone();
                commands.entity(button).insert(InteractionDisabled);
                commands.trigger(AsyncTask::spawn(async move |ivk| {
                    let result = match action {
                        ComparisonAction::Confirm => {
                            ivk.confirm_pairing(GetPairingStatusInvoke {
                                endpoint_id: endpoint,
                                session,
                            })
                            .await
                        }
                        ComparisonAction::Continue => ivk
                            .continue_pairing(GetPairingStatusInvoke {
                                endpoint_id: endpoint,
                                session,
                            })
                            .await
                            .map(|_| ()),
                        ComparisonAction::Cancel => {
                            ivk.cancel_pairing(CancelPairingInvoke {
                                endpoint_id: endpoint,
                                request_id: session.request_id,
                                pairing_session_id: session.pairing_session_id,
                            })
                            .await
                        }
                    };
                    let mut queue = CommandQueue::default();
                    queue.push(move |world: &mut World| {
                        if let Ok(mut element) = world.get_entity_mut(button) {
                            element.remove::<InteractionDisabled>();
                            if result.is_err() {
                                let message = world.resource::<I18n>().t("pairing-progress-read-failed");
                                world.commands().trigger(ShowToast::warning(message).duration_ms(5000));
                            }
                        }
                    });
                    Ok(queue)
                }));
            },
        ),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::{identity::PeerRelationViewKind, invoke::PendingCounterpartyDisplay};

    #[test]
    fn pairing_confirmation_and_completion_are_shown_only_in_pending_requests() {
        use super::super::{
            STRANGER_DEVICE_TAB,
            pending_request::{apply_pending_request_snapshot, pending_request_area},
            tests::{client_list_app, discovered_client, discovery_candidate, update_test_client_list},
        };

        let (mut app, icons, i18n, list) = client_list_app();
        install(&mut app);
        app.insert_resource(i18n.clone());
        let world = app.world_mut();
        let endpoint = "test-peer";
        let session = PairingSessionRef {
            request_id: Uuid::from_u128(1),
            pairing_session_id: Uuid::from_u128(2),
        };
        let request = PendingRequestInfo {
            request_id: session.request_id,
            endpoint_id: endpoint.into(),
            message: None,
            elapsed_secs: 0,
            counterparty_display: PendingCounterpartyDisplay::Resolving,
            kind: PendingRequestKind::PairingResponder {
                pairing_session_id: session.pairing_session_id,
                comparison: PairingComparisonView {
                    code: Some("024164".into()),
                    status: PairingStatus::CompareCodes,
                    locally_confirmed: false,
                },
            },
        };
        let area = world
            .spawn(pending_request_area(
                Some(vec![request.clone()]),
                false,
                true,
                icons.clone(),
                i18n.clone(),
            ))
            .id();
        let mut commands = world.commands();
        super::super::sync_remote_client_list(
            &mut commands,
            list,
            &[],
            &[discovery_candidate(endpoint)],
            lianyin_share::structs::commercial_authorization::CommercialAccessView::Active,
            STRANGER_DEVICE_TAB,
            &PendingActionLocks::from_requests(&[request]),
            true,
            super::super::super::NetworkTabContentState::Ready,
            icons.clone(),
            i18n.clone(),
        );
        world.flush();
        let pane = world.get::<Children>(list).unwrap()[0];
        let stranger_row = world.get::<Children>(pane).unwrap()[0];
        let pending_row = world.get::<Children>(area).unwrap()[1];
        let text_entity = |world: &mut World, row, expected| {
            crate::ui::catalog_refresh::descendants(world, row)
                .into_iter()
                .find(|&entity| world.get::<Text>(entity).is_some_and(|text| text.as_str() == expected))
        };
        assert!(text_entity(world, pending_row, "024 164").is_some());
        assert!(
            text_entity(world, stranger_row, "024 164").is_none(),
            "the tab must not repeat the comparison"
        );
        let binding = text_entity(world, stranger_row, "Pairing").expect("the tab only updates the Bind button");
        let button = world.get::<ChildOf>(binding).unwrap().parent();
        assert!(world.get::<InteractionDisabled>(button).is_some());
        world.resource_mut::<BoundReceipts>().observe(endpoint.into(), session);

        apply_pending_request_snapshot(world, area, Vec::new(), icons.clone(), i18n.clone());
        let bound = discovered_client(endpoint, vec![PeerRelationViewKind::BoundDevice]);
        update_test_client_list(world, list, &[bound], &[], STRANGER_DEVICE_TAB, &icons, &i18n);
        assert!(text_entity(world, pending_row, "Finishing pairing…").is_some());
        assert!(text_entity(world, pending_row, "024 164").is_none());
        assert!(world.get_entity(stranger_row).is_err());

        world.resource_mut::<BoundReceipts>().verify(endpoint, session);
        app.update();
        assert!(text_entity(app.world_mut(), pending_row, "Paired").is_some());

        app.world_mut()
            .resource_mut::<BoundReceipts>()
            .0
            .get_mut(endpoint)
            .unwrap()
            .until = Instant::now();
        app.update();
        assert_eq!(app.world().get::<Node>(area).unwrap().display, Display::None);
        assert!(app.world().get_entity(pending_row).is_err());
    }

    #[test]
    fn pairing_bound_feedback_ignores_late_verification_after_replacement_or_cancel() {
        let old = PairingSessionRef {
            request_id: Uuid::from_u128(1),
            pairing_session_id: Uuid::from_u128(2),
        };
        let current = PairingSessionRef {
            pairing_session_id: Uuid::from_u128(3),
            ..old
        };
        let mut receipts = BoundReceipts::default();
        receipts.observe("peer".into(), old);
        receipts.observe("peer".into(), current);
        receipts.verify("peer", old);
        assert!(!receipts.0["peer"].verified);
        receipts.verify("peer", current);
        assert!(receipts.0["peer"].verified);
        receipts.0.remove("peer");
        receipts.verify("peer", current);
        assert!(!receipts.0.contains_key("peer"));
    }

    #[test]
    fn pairing_terminal_warning_ignores_replaced_sessions_but_not_other_peers() {
        let old = PairingSessionRef {
            request_id: Uuid::from_u128(1),
            pairing_session_id: Uuid::from_u128(2),
        };
        for current in [
            old,
            PairingSessionRef {
                request_id: Uuid::from_u128(3),
                ..old
            },
            PairingSessionRef {
                pairing_session_id: Uuid::from_u128(4),
                ..old
            },
        ] {
            let locks = PendingActionLocks::from_requests(&[PendingRequestInfo {
                request_id: current.request_id,
                endpoint_id: "peer".into(),
                message: None,
                elapsed_secs: 0,
                counterparty_display: PendingCounterpartyDisplay::Resolving,
                kind: PendingRequestKind::PairingResponder {
                    pairing_session_id: current.pairing_session_id,
                    comparison: PairingComparisonView {
                        code: None,
                        status: PairingStatus::AwaitingComparison,
                        locally_confirmed: false,
                    },
                },
            }]);
            assert_eq!(has_replacement(&locks, "peer", old), current != old);
            assert!(!has_replacement(&locks, "other", old));
        }
    }
}
