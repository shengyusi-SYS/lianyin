//! Application-owned projection shared by network and onboarding.
use super::ui_event::{AssistedActivationChanged, CommercialAuthorizationChanged};
use super::view::post_activation_guide::PostActivationGuideHost;
use crate::router_setup::{PageArgs, PageLink, PageNavigationState, R_SETTINGS_NETWORK, page_location};
use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
};
use bevy::{
    ecs::{spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    commercial_authorization::{
        AssistedActivationAccountChoice as Choice, AssistedActivationDecision as Decision,
        AssistedActivationFailure as Failure, AssistedActivationOperationView as Operation,
        AssistedActivationPhase as Phase, AssistedActivationView, CommercialAccessView, CommercialAuthorizationView,
        CommercialSessionView,
    },
    invoke::{
        CancelAssistedActivationInvoke, DecideAssistedActivationInvoke, InvokeSenderTrait,
        PrepareAssistedActivationAccountInvoke, StartAssistedActivationInvoke,
    },
};
use ui_widget::{
    controls::toast::{ShowToast, ToastContainer, ToastLevel, dismiss_on_activate, toast_with_action},
    design_system::{self as ds, ButtonKind, button_icon, labelled_button},
    focus,
};
use uuid::Uuid;

#[derive(Resource, Default)]
struct AssistedUi {
    view: AssistedActivationView,
    authorization: Option<CommercialAuthorizationView>,
    authorization_epoch: u64,
    start_pending: bool,
    cancel_pending: Option<Uuid>,
    helper_pending: Option<Uuid>,
    selection: Option<(Uuid, Choice)>,
    announced: Option<Uuid>,
    arrival_toast: Option<(Uuid, Entity)>,
    prepared: Option<Uuid>,
    outgoing_notified: Option<Uuid>,
    incoming_notified: Option<Uuid>,
}

pub(super) struct AssistedActivationPlugin;
impl Plugin for AssistedActivationPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<AssistedUi>()
            .add_systems(Startup, initialize)
            .add_systems(
                Update,
                (sync_entries, sync_request_rows, render_cards, sync_request_actions)
                    .chain()
                    .run_if(needs_sync),
            )
            .add_observer(on_changed)
            .add_observer(on_authorization)
            .add_observer(on_action);
    }
}

// Requests can outlive the page that started them. A newly mounted host
// needs the current projection even when no new receipt has arrived.
fn needs_sync(
    state: Res<AssistedUi>,
    i18n: Res<I18n>,
    navigation: Option<Res<PageNavigationState>>,
    mounted: Query<
        (),
        Or<(
            Added<RequestButton>,
            Added<RequestNoticeArea>,
            Added<AssistedActivationDeviceRow>,
            Added<IncomingCard>,
            Added<ToastContainer>,
            Added<PostActivationGuideHost>,
        )>,
    >,
    mut closed: RemovedComponents<PostActivationGuideHost>,
) -> bool {
    closed.read().count() != 0
        || state.is_changed()
        || i18n.is_changed()
        || navigation.is_some_and(|nav| nav.is_changed())
        || !mounted.is_empty()
}

fn on_changed(event: On<AssistedActivationChanged>, mut state: ResMut<AssistedUi>) {
    if event.0.revision > state.view.revision {
        state.view = event.0.clone();
    }
}
pub(crate) fn incoming_needs_decision(world: &World) -> bool {
    world
        .get_resource::<AssistedUi>()
        .and_then(|state| state.view.incoming.as_ref())
        .is_some_and(|op| matches!(op.phase, Phase::AccountRequired | Phase::ConfirmAccount))
}

/// An outgoing request owns activation until it finishes. An incoming request takes priority.
pub(crate) fn local_activation_entry(world: &World) -> Option<ButtonKind> {
    let Some(state) = world.get_resource::<AssistedUi>() else {
        return Some(ButtonKind::Primary);
    };
    if state.view.outgoing.as_ref().is_some_and(|op| !terminal(op.phase)) {
        return None;
    }
    Some(if state.view.incoming.as_ref().is_some_and(|op| !terminal(op.phase)) {
        ButtonKind::Ghost
    } else {
        ButtonKind::Primary
    })
}

fn on_authorization(event: On<CommercialAuthorizationChanged>, mut state: ResMut<AssistedUi>) {
    state.authorization_epoch = state.authorization_epoch.wrapping_add(1);
    state.authorization = Some(event.0.clone());
}
fn initialize(mut commands: Commands, state: Res<AssistedUi>) {
    let epoch = state.authorization_epoch;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let (view, authorization) = tokio::join!(ivk.get_assisted_activation(), ivk.get_commercial_authorization());
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Ok(view) = view {
                world.trigger(AssistedActivationChanged(view));
            }
            let mut state = world.resource_mut::<AssistedUi>();
            if state.authorization_epoch == epoch
                && let Ok(authorization) = authorization
            {
                state.authorization = Some(authorization.clone());
                crate::ui::view::settings::seed_commercial_status_from_startup(world, authorization);
            }
        });
        Ok(queue)
    }));
}
fn entry_available(access: Option<CommercialAccessView>, eligible: bool) -> bool {
    eligible
        && matches!(
            access,
            Some(CommercialAccessView::LocalOnly | CommercialAccessView::AvailableToEnable)
        )
}
fn terminal(phase: Phase) -> bool {
    matches!(phase, Phase::Installed | Phase::CredentialSent | Phase::Failed)
}

#[derive(Component)]
struct RequestButton {
    endpoint_id: String,
    eligible: bool,
}
#[derive(Component)]
enum RequestNoticeText {
    Device,
    Status,
}

#[derive(Component)]
enum RequestNoticeArea {
    Connection,
    Result(String),
}

impl RequestNoticeArea {
    fn operation<'a>(&self, state: &'a AssistedUi) -> Option<&'a Operation> {
        state.view.outgoing.as_ref().filter(|operation| match self {
            Self::Result(endpoint_id) => operation.endpoint_id == *endpoint_id,
            _ => true,
        })
    }

    fn display_operation<'a>(&self, state: &'a AssistedUi) -> Option<&'a Operation> {
        self.operation(state).filter(|op| {
            !terminal(op.phase)
                || (retryable(op) && entry_available(state.authorization.as_ref().map(|v| v.access), true))
        })
    }
}

fn retryable(operation: &Operation) -> bool {
    operation.phase == Phase::Failed && matches!(operation.failure, Some(Failure::Timeout | Failure::Refused))
}

#[derive(Component)]
pub(crate) struct AssistedActivationDeviceRow(pub String);

fn sync_request_rows(
    state: Res<AssistedUi>,
    rows: Query<(Entity, &AssistedActivationDeviceRow, &Node)>,
    mut commands: Commands,
) {
    let matching = state.view.outgoing.as_ref().filter(|op| !terminal(op.phase));
    for (entity, device, node) in &rows {
        let visible = matching.is_none_or(|op| op.endpoint_id != device.0);
        sync_visibility(&mut commands, entity, node, visible);
    }
}

fn sync_visibility(commands: &mut Commands, entity: Entity, node: &Node, visible: bool) {
    if (node.display != Display::None) != visible {
        commands.queue(move |world: &mut World| {
            let parent = world.get::<ChildOf>(entity).map_or(entity, ChildOf::parent);
            focus::set_flex(world, entity, visible, parent);
        });
    }
}

fn sync_busy(commands: &mut Commands, entity: Entity, busy: bool, disabled: bool) {
    if busy != disabled {
        commands.queue(move |world: &mut World| ds::set_disabled(world, entity, busy));
    }
}

fn sync_pending_card(world: &mut World, entity: Entity, visible: bool) {
    let parent = world.get::<ChildOf>(entity).map_or(entity, ChildOf::parent);
    focus::set_flex(world, entity, visible, parent);
    crate::ui::view::settings::sync_pending_section(world, parent);
}

pub(crate) fn request_button(endpoint_id: String, eligible: bool, i18n: &I18n) -> impl Bundle + use<> {
    (
        labelled_button(i18n.t("settings-assisted-request"), ButtonKind::Secondary, None),
        RequestButton {
            endpoint_id: endpoint_id.clone(),
            eligible,
        },
        observe(move |_: On<Activate>, mut commands: Commands| {
            commands.trigger(Action::Start(endpoint_id.clone()));
        }),
    )
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum NoticeAction {
    Cancel(Uuid),
    Retry(String),
}

#[derive(Component, Default)]
struct RequestNoticeButton(Option<NoticeAction>);

pub(crate) fn notice(i18n: &I18n, icons: &crate::plugin::svg_icon::SvgIconsArc) -> impl Bundle {
    request_notice(RequestNoticeArea::Connection, i18n, icons)
}

pub(crate) fn result_notice(
    endpoint_id: String,
    i18n: &I18n,
    icons: &crate::plugin::svg_icon::SvgIconsArc,
) -> impl Bundle {
    request_notice(RequestNoticeArea::Result(endpoint_id), i18n, icons)
}

fn request_notice(area: RequestNoticeArea, i18n: &I18n, icons: &crate::plugin::svg_icon::SvgIconsArc) -> impl Bundle {
    (
        area,
        focus::flex_node(Node::default(), false),
        ClassList::new("assisted-request-card"),
        children![
            (
                Node::default(),
                ClassList::new("assisted-request-summary"),
                children![
                    (
                        Node::default(),
                        ClassList::new("assisted-device-icon"),
                        children![button_icon(icons.shield_check())]
                    ),
                    (
                        Node::default(),
                        ClassList::new("assisted-device-copy"),
                        children![
                            (
                                RequestNoticeText::Device,
                                Text::default(),
                                ClassList::new("assisted-device-name")
                            ),
                            (
                                RequestNoticeText::Status,
                                Text::default(),
                                ClassList::new("assisted-device-status")
                            )
                        ]
                    )
                ]
            ),
            (
                labelled_button(i18n.t("settings-assisted-cancel"), ButtonKind::Ghost, None),
                RequestNoticeButton::default(),
                observe(on_notice_action),
            )
        ],
    )
}

fn sync_request_actions(
    state: Res<AssistedUi>,
    helper_actions: Query<(Entity, Has<InteractionDisabled>), With<HelperAction>>,
    i18n: Res<I18n>,
    mut buttons: Query<(
        Entity,
        &ChildOf,
        &Children,
        &mut RequestNoticeButton,
        &Node,
        Has<InteractionDisabled>,
    )>,
    areas: Query<&RequestNoticeArea>,
    mut labels: Query<&mut Text>,
    mut commands: Commands,
) {
    for (entity, disabled) in &helper_actions {
        sync_busy(&mut commands, entity, state.helper_pending.is_some(), disabled);
    }
    for (entity, parent, children, mut button, node, disabled) in &mut buttons {
        let current = areas
            .get(parent.parent())
            .ok()
            .and_then(|area| area.display_operation(&state))
            .and_then(|op| {
                if !terminal(op.phase) {
                    Some(NoticeAction::Cancel(op.operation_id))
                } else if retryable(op) {
                    Some(NoticeAction::Retry(op.endpoint_id.clone()))
                } else {
                    None
                }
            });
        if button.0 != current {
            if let Some(action) = &current {
                let label = i18n.t(match action {
                    NoticeAction::Retry(_) => "settings-assisted-retry",
                    NoticeAction::Cancel(_) => "settings-assisted-cancel",
                });
                for child in children.iter() {
                    if let Ok(mut text) = labels.get_mut(child) {
                        text.set_if_neq(Text::new(label));
                        break;
                    }
                }
            }
            button.0 = current;
        }
        sync_visibility(&mut commands, entity, node, button.0.is_some());
        let busy = state.cancel_pending.is_some()
            || state.start_pending
            || matches!(button.0, Some(NoticeAction::Retry(_))) && state.view.local_activation_in_progress;
        sync_busy(&mut commands, entity, busy, disabled);
    }
}

fn on_notice_action(
    event: On<Activate>,
    buttons: Query<&RequestNoticeButton>,
    mut state: ResMut<AssistedUi>,
    mut commands: Commands,
) {
    let Some(action) = buttons
        .get(event.event_target())
        .ok()
        .and_then(|button| button.0.as_ref())
    else {
        return;
    };
    let id = match action {
        NoticeAction::Cancel(id) => *id,
        NoticeAction::Retry(endpoint) => {
            if state
                .view
                .outgoing
                .as_ref()
                .is_some_and(|op| op.endpoint_id == *endpoint && retryable(op))
            {
                commands.trigger(Action::Start(endpoint.clone()));
            }
            return;
        }
    };
    if state.cancel_pending.is_some()
        || !state
            .view
            .outgoing
            .as_ref()
            .is_some_and(|op| op.operation_id == id && !terminal(op.phase))
    {
        return;
    }
    state.cancel_pending = Some(id);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .cancel_assisted_activation(CancelAssistedActivationInvoke { operation_id: id })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let relevant = {
                let mut state = world.resource_mut::<AssistedUi>();
                if state.cancel_pending == Some(id) {
                    state.cancel_pending = None;
                }
                state.view.outgoing.as_ref().is_some_and(|op| op.operation_id == id)
            };
            match result {
                Ok(Ok(view)) => world.trigger(AssistedActivationChanged(view)),
                failure if relevant => {
                    let failure = match failure {
                        Ok(Err(failure)) => failure,
                        _ => Failure::TransportFailed,
                    };
                    let message = world.resource::<I18n>().t(failure_key(failure));
                    world.commands().trigger(ShowToast::warning(message));
                }
                _ => {}
            }
        });
        Ok(queue)
    }));
}

fn sync_entries(
    state: Res<AssistedUi>,
    i18n: Res<I18n>,
    mut commands: Commands,
    buttons: Query<(Entity, &RequestButton, &Node, Has<InteractionDisabled>)>,
    copy_parent: Query<&ChildOf>,
    mut notices: Query<(&ChildOf, &RequestNoticeText, &mut Text, &mut Node), Without<RequestButton>>,
    areas: Query<(Entity, &RequestNoticeArea, &Node), (Without<RequestButton>, Without<RequestNoticeText>)>,
) {
    let access = state.authorization.as_ref().map(|view| view.access);
    let busy = state.start_pending || state.cancel_pending.is_some() || state.view.local_activation_in_progress;
    for (entity, area, node) in &areas {
        let show = area.display_operation(&state).is_some();
        // A failed request can retain its notice for retry while releasing local activation.
        if (node.display != Display::None) != show
            || (show && state.is_changed() && matches!(area, RequestNoticeArea::Connection))
        {
            commands.queue(move |world: &mut World| sync_pending_card(world, entity, show));
        }
    }

    for (entity, button, node, disabled) in &buttons {
        let already_requested = state
            .view
            .outgoing
            .as_ref()
            .is_some_and(|op| op.endpoint_id == button.endpoint_id && (!terminal(op.phase) || retryable(op)));
        sync_visibility(
            &mut commands,
            entity,
            node,
            entry_available(access, button.eligible) && !already_requested,
        );
        sync_busy(&mut commands, entity, busy, disabled);
    }

    for (parent, part, mut text, mut node) in &mut notices {
        let Some(operation) = copy_parent
            .get(parent.parent())
            .ok()
            .and_then(|copy| copy_parent.get(copy.parent()).ok())
            .and_then(|summary| areas.get(summary.parent()).ok())
            .and_then(|(_, area, _)| area.display_operation(&state))
        else {
            continue;
        };
        let value = match part {
            RequestNoticeText::Device => operation.display_name.clone(),
            RequestNoticeText::Status => i18n.t(status_key(operation)),
        };
        let display = if value.is_empty() { Display::None } else { Display::Flex };
        if node.display != display {
            node.display = display;
        }
        text.set_if_neq(Text::new(value));
    }
}

#[derive(Event, Clone)]
enum Action {
    Start(String),
    Prepare(Uuid, Choice),
    Confirm(Uuid, String),
    Reject(Uuid),
}
impl Action {
    fn helper_id(&self) -> Option<Uuid> {
        match self {
            Self::Start(_) => None,
            Self::Prepare(id, _) | Self::Confirm(id, _) | Self::Reject(id) => Some(*id),
        }
    }
}
fn on_action(event: On<Action>, mut state: ResMut<AssistedUi>, mut commands: Commands) {
    let action = event.event().clone();
    let helper_id = action.helper_id();
    if let Some(id) = helper_id {
        if state.helper_pending.is_some()
            || !state
                .view
                .incoming
                .as_ref()
                .is_some_and(|op| op.operation_id == id && !terminal(op.phase))
        {
            return;
        }
        state.helper_pending = Some(id);
        if matches!(action, Action::Prepare(_, _)) {
            state.prepared = Some(id);
        }
    } else {
        if state.start_pending
            || state.cancel_pending.is_some()
            || state.view.local_activation_in_progress
            || !entry_available(state.authorization.as_ref().map(|v| v.access), true)
        {
            return;
        }
        state.start_pending = true;
    }
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = match &action {
            Action::Start(endpoint_id) => ivk
                .start_assisted_activation(StartAssistedActivationInvoke {
                    endpoint_id: endpoint_id.clone(),
                })
                .await
                .map(|r| r.map(|_| ())),
            Action::Prepare(operation_id, choice) => {
                ivk.prepare_assisted_activation_account(PrepareAssistedActivationAccountInvoke {
                    operation_id: *operation_id,
                    choice: *choice,
                })
                .await
            }
            Action::Confirm(operation_id, account_ref) => {
                ivk.decide_assisted_activation(DecideAssistedActivationInvoke {
                    operation_id: *operation_id,
                    decision: Decision::Confirm {
                        account_ref: account_ref.clone(),
                    },
                })
                .await
            }
            Action::Reject(operation_id) => {
                ivk.decide_assisted_activation(DecideAssistedActivationInvoke {
                    operation_id: *operation_id,
                    decision: Decision::Reject,
                })
                .await
            }
        };
        // An action completion refreshes the local projection once; no polling.
        let view = ivk.get_assisted_activation().await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let failure = match result {
                Ok(Ok(())) => None,
                Ok(Err(failure)) => Some(failure),
                Err(_) => Some(Failure::TransportFailed),
            };
            complete_action(world, action, failure, view.ok());
        });
        Ok(queue)
    }));
}

fn complete_action(world: &mut World, action: Action, failure: Option<Failure>, view: Option<AssistedActivationView>) {
    let helper_id = action.helper_id();
    let relevant = {
        let mut state = world.resource_mut::<AssistedUi>();
        if let Some(id) = helper_id {
            if state.helper_pending == Some(id) {
                state.helper_pending = None;
            }
            let relevant = state.view.incoming.as_ref().is_some_and(|op| op.operation_id == id);
            if relevant
                && failure.is_none()
                && let Action::Prepare(id, choice) = action
            {
                state.selection = Some((id, choice));
            }
            relevant
        } else {
            state.start_pending = false;
            true
        }
    };
    if let Some(view) = view {
        world.trigger(AssistedActivationChanged(view));
    }
    if relevant && let Some(failure) = failure {
        let message = world.resource::<I18n>().t(failure_key(failure));
        world.commands().trigger(ShowToast::warning(message));
    }
}

/// Page-owned request card; the operation itself remains application-owned.
#[derive(Component, Default)]
struct IncomingCard {
    rendered: Option<(Operation, Option<Choice>, bool)>,
}

#[derive(Component)]
struct HelperAction;

pub(crate) fn incoming_card() -> impl Bundle {
    (
        IncomingCard::default(),
        focus::flex_node(
            Node {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                min_width: Val::ZERO,
                ..default()
            },
            false,
        ),
        ClassList::new("ly-network-incoming-activation"),
    )
}

fn render_cards(
    world: &mut World,
    cards_query: &mut QueryState<Entity, With<IncomingCard>>,
    toast_container: &mut QueryState<Entity, With<ToastContainer>>,
    guide_host: &mut QueryState<Entity, With<PostActivationGuideHost>>,
) {
    let i18n = world.resource::<I18n>().clone();
    let guide_open = guide_host.iter(world).next().is_some();
    let current_route = world
        .get_resource::<PageNavigationState>()
        .and_then(PageNavigationState::current);
    let devices_open = current_route.is_some_and(|page| page.route_id == R_SETTINGS_NETWORK) && !guide_open;
    let can_announce = current_route.is_some() && !guide_open;
    let operation = world
        .resource::<AssistedUi>()
        .view
        .incoming
        .as_ref()
        .filter(|op| !terminal(op.phase))
        .cloned();
    sync_arrival(
        world,
        &i18n,
        toast_container,
        operation.as_ref(),
        devices_open,
        can_announce,
    );
    notify_terminal(world, &i18n, guide_open);
    let cards: Vec<Entity> = cards_query.iter(world).collect();
    let Some(operation) = operation else {
        for body in cards {
            if world
                .get::<IncomingCard>(body)
                .is_some_and(|card| card.rendered.is_some())
            {
                sync_pending_card(world, body, false);
                world
                    .entity_mut(body)
                    .despawn_children()
                    .insert(IncomingCard::default());
            }
        }
        return;
    };
    let (choice, signed_in, pending) = {
        let state = world.resource::<AssistedUi>();
        (
            state
                .selection
                .filter(|(id, _)| *id == operation.operation_id)
                .map(|(_, choice)| choice),
            state
                .authorization
                .as_ref()
                .is_some_and(|v| v.session == CommercialSessionView::SignedIn),
            state.helper_pending.is_some(),
        )
    };
    for body in cards {
        if let Some((shown, previous_choice, previous_session)) =
            world.get::<IncomingCard>(body).and_then(|card| card.rendered.as_ref())
        {
            if shown == &operation && *previous_choice == choice && *previous_session == signed_in {
                continue;
            }
            focus::leave_subtree(world, body, body);
            world.entity_mut(body).despawn_children();
        } else {
            sync_pending_card(world, body, true);
        }
        let icon = world.resource::<ResSvgIcons>().icons.shield_check();
        let endpoint: String = operation.endpoint_id.chars().take(8).collect();
        let state_key = match operation.phase {
            Phase::ConfirmAccount if !signed_in || choice == Some(Choice::TemporaryLogin) => {
                Some("settings-assisted-quota-temporary")
            }
            Phase::ConfirmAccount => Some("settings-assisted-quota-current"),
            Phase::AccountRequired => None,
            _ => Some("settings-assisted-helper-processing"),
        };
        let message = state_key.map(|key| i18n.t(key));
        let title = i18n.t("settings-assisted-title");
        let device = operation.display_name.clone();
        world.entity_mut(body).with_children(|parent| {
            parent.spawn((
                Node::default(),
                ClassList::new("assisted-helper-summary"),
                children![
                    (
                        Node::default(),
                        ClassList::new("assisted-device-icon"),
                        children![button_icon(icon)]
                    ),
                    (
                        Node::default(),
                        ClassList::new("assisted-device-copy"),
                        Children::spawn(SpawnWith(move |copy: &mut ChildSpawner| {
                            copy.spawn((
                                Node::default(),
                                ClassList::new("assisted-helper-label"),
                                children![
                                    (Text::new(title), ClassList::new("assisted-device-status")),
                                    (Text::new(endpoint), ClassList::new("assisted-device-status"))
                                ],
                            ));
                            copy.spawn((Text::new(device), ClassList::new("assisted-device-name")));
                            if let Some(message) = message {
                                copy.spawn((Text::new(message), ClassList::new("assisted-device-status")));
                            }
                        })),
                    ),
                ],
            ));
        });
        let i18n = i18n.clone();
        let id = operation.operation_id;
        let mut actions = Vec::new();
        match operation.phase {
            Phase::AccountRequired => {
                if signed_in {
                    actions.push(("settings-assisted-current", Action::Prepare(id, Choice::CurrentSession)));
                }
                actions.push((
                    if signed_in {
                        "settings-assisted-other"
                    } else {
                        "settings-assisted-login"
                    },
                    Action::Prepare(id, Choice::TemporaryLogin),
                ));
                actions.push(("settings-assisted-refuse", Action::Reject(id)));
            }
            Phase::ConfirmAccount => {
                if let Some(account_ref) = &operation.account_ref {
                    actions.push(("settings-assisted-confirm", Action::Confirm(id, account_ref.clone())));
                }
                actions.push(("settings-assisted-other", Action::Prepare(id, Choice::TemporaryLogin)));
                actions.push(("settings-assisted-refuse", Action::Reject(id)));
            }
            _ => {}
        }
        world.entity_mut(body).with_children(|card| {
            card.spawn((
                Node::default(),
                ClassList::new("assisted-helper-actions"),
                Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
                    for (key, action) in actions {
                        let kind = match action {
                            Action::Confirm(_, _) | Action::Prepare(_, Choice::CurrentSession) => ButtonKind::Primary,
                            Action::Prepare(_, Choice::TemporaryLogin) if !signed_in => ButtonKind::Primary,
                            _ => ButtonKind::Ghost,
                        };
                        parent.spawn((
                            HelperAction,
                            labelled_button(i18n.t(key), kind, None),
                            observe(move |_: On<Activate>, mut commands: Commands| {
                                commands.trigger(action.clone());
                            }),
                        ));
                    }
                })),
            ));
        });
        if let Some(mut card) = world.get_mut::<IncomingCard>(body) {
            card.rendered = Some((operation.clone(), choice, signed_in));
        }
    }
    if operation.phase == Phase::AccountRequired
        && signed_in
        && !pending
        && world.resource::<AssistedUi>().prepared != Some(operation.operation_id)
    {
        world.resource_mut::<AssistedUi>().prepared = Some(operation.operation_id);
        world
            .commands()
            .trigger(Action::Prepare(operation.operation_id, Choice::CurrentSession));
    }
}
fn sync_arrival(
    world: &mut World,
    i18n: &I18n,
    containers: &mut QueryState<Entity, With<ToastContainer>>,
    operation: Option<&Operation>,
    devices_open: bool,
    can_announce: bool,
) {
    let id = operation.map(|op| op.operation_id);
    let existing = world.resource::<AssistedUi>().arrival_toast;
    if let Some((toast_id, entity)) = existing
        && (id != Some(toast_id) || devices_open || !can_announce)
    {
        world.resource_mut::<AssistedUi>().arrival_toast = None;
        if let Ok(toast) = world.get_entity_mut(entity) {
            toast.despawn();
        }
    }
    let Some(op) =
        operation.filter(|op| can_announce && matches!(op.phase, Phase::AccountRequired | Phase::ConfirmAccount))
    else {
        return;
    };
    if world.resource::<AssistedUi>().announced == Some(op.operation_id) {
        return;
    }
    if devices_open {
        world.resource_mut::<AssistedUi>().announced = Some(op.operation_id);
        return;
    }
    let Ok(container) = containers.single(world) else {
        return;
    };
    let mut args = FluentArgs::new();
    args.set("name", op.display_name.clone());
    let message = i18n.t_args("settings-assisted-incoming", &args);
    let label = i18n.t("button-view");
    let toast = world
        .spawn((
            toast_with_action(&message, &ToastLevel::Info, 6000, move |row, owner| {
                row.spawn((
                    labelled_button(label, ButtonKind::Ghost, None),
                    PageLink::push(page_location(R_SETTINGS_NETWORK, PageArgs::new())),
                    dismiss_on_activate(owner),
                ));
            }),
            ChildOf(container),
        ))
        .id();
    let mut state = world.resource_mut::<AssistedUi>();
    state.announced = Some(op.operation_id);
    state.arrival_toast = Some((op.operation_id, toast));
}

fn notify_terminal(world: &mut World, i18n: &I18n, guide_open: bool) {
    let mut notifications = Vec::new();
    {
        let mut state = world.resource_mut::<AssistedUi>();
        if let Some(incoming) = state.view.incoming.clone()
            && terminal(incoming.phase)
            && state.incoming_notified != Some(incoming.operation_id)
        {
            state.incoming_notified = Some(incoming.operation_id);
            notifications.push(incoming);
        }
        if let Some(outgoing) = state.view.outgoing.clone()
            && terminal(outgoing.phase)
            && state.outgoing_notified != Some(outgoing.operation_id)
        {
            state.outgoing_notified = Some(outgoing.operation_id);
            if !(retryable(&outgoing) || guide_open && outgoing.phase == Phase::Installed) {
                notifications.push(outgoing);
            }
        }
    }
    for operation in notifications {
        world.commands().trigger(if operation.phase == Phase::Failed {
            ShowToast::warning(i18n.t(status_key(&operation)))
        } else {
            ShowToast::success(i18n.t(status_key(&operation)))
        });
    }
}
fn status_key(operation: &Operation) -> &'static str {
    match operation.phase {
        Phase::Waiting | Phase::AccountRequired | Phase::ConfirmAccount => "settings-assisted-waiting",
        Phase::Processing => "settings-assisted-processing",
        Phase::CredentialSent => "settings-assisted-sent",
        Phase::Installed => "settings-assisted-installed",
        Phase::Failed => failure_key(operation.failure.unwrap_or(Failure::InvalidRequest)),
    }
}
fn failure_key(failure: Failure) -> &'static str {
    match failure {
        Failure::Cancelled => "settings-assisted-cancelled",
        Failure::ReceivingDisabled => "settings-assisted-receiving-disabled",
        Failure::RateLimited => "settings-assisted-rate-limited",
        Failure::Refused => "settings-assisted-refused",
        Failure::Busy => "settings-assisted-busy",
        Failure::Blocked => "settings-assisted-blocked",
        Failure::Unsupported => "settings-assisted-unsupported",
        Failure::RemoteRejected => "settings-assisted-remote-rejected",
        Failure::LoginFailed => "settings-assisted-login-failed",
        Failure::SessionExpired => "settings-assisted-session-expired",
        Failure::NoRights => "settings-assisted-no-rights",
        Failure::QuotaExceeded => "settings-assisted-quota-exceeded",
        Failure::Conflict => "settings-assisted-conflict",
        Failure::Timeout => "settings-assisted-timeout",
        Failure::TransportFailed => "settings-assisted-transport-failed",
        Failure::InvalidDelivery => "settings-assisted-invalid-delivery",
        Failure::SaveFailed => "settings-assisted-save-failed",
        Failure::InvalidRequest => "settings-assisted-invalid-request",
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    // T2: the real application observer consumes Emit's UI event, independent
    // of any settings/onboarding entity. A stale Get must not roll it back.
    #[test]
    fn assisted_activation_emit_survives_page_removal_and_rejects_stale_get() {
        let mut app = App::new();
        app.init_resource::<AssistedUi>().add_observer(on_changed);
        use bevy::ecs::system::RunSystemOnce;
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.world_mut().resource_mut::<AssistedUi>().authorization = Some(authorization());
        let button = app
            .world_mut()
            .spawn(request_button("helper".into(), true, &crate::i18n::build_i18n("en")))
            .id();
        app.world_mut().resource_mut::<AssistedUi>().start_pending = true;
        // Queue the actual completion callback, then remove the old control and
        // mount another page's shared control before the result is delivered.
        let mut completion = CommandQueue::default();
        completion.push(|world: &mut World| {
            complete_action(
                world,
                Action::Start("helper".into()),
                None,
                Some(AssistedActivationView {
                    revision: 7,
                    ..default()
                }),
            )
        });
        app.world_mut().despawn(button);
        let remounted = app
            .world_mut()
            .spawn((
                RequestButton {
                    endpoint_id: "synthetic-helper".into(),
                    eligible: true,
                },
                Node::default(),
            ))
            .id();
        app.world_mut()
            .trigger(AssistedActivationChanged(AssistedActivationView {
                revision: 8,
                local_activation_in_progress: true,
                ..default()
            }));
        completion.apply(app.world_mut());
        app.world_mut().run_system_once(sync_entries).unwrap();
        assert!(app.world().get_entity(button).is_err());
        assert!(app.world().get::<InteractionDisabled>(remounted).is_some());
        assert!(!app.world().resource::<AssistedUi>().start_pending);
        assert_eq!(app.world().resource::<AssistedUi>().view.revision, 8);
        assert!(app.world().resource::<AssistedUi>().view.local_activation_in_progress);
    }

    #[test]
    fn assisted_activation_entry_requires_unactivated_unblocked_device() {
        assert!(entry_available(Some(CommercialAccessView::LocalOnly), true));
        assert!(entry_available(Some(CommercialAccessView::AvailableToEnable), true));
        assert!(!entry_available(Some(CommercialAccessView::Active), true));
        assert!(!entry_available(Some(CommercialAccessView::LocalOnly), false));
        assert!(!entry_available(None, true));
    }

    fn authorization() -> CommercialAuthorizationView {
        use lianyin_share::structs::commercial_authorization::{CommercialPrimaryAction, CommercialTierView};
        CommercialAuthorizationView {
            session: CommercialSessionView::SignedIn,
            access: CommercialAccessView::LocalOnly,
            tier: CommercialTierView::None,
            trial_expires_at: None,
            current_device_enabled: false,
            device_quota: None,
            online_required_for_account_actions: true,
            has_local_account_scope: true,
            primary_action: CommercialPrimaryAction::EnableCurrent,
        }
    }

    #[test]
    fn assisted_activation_shared_busy_disables_newly_mounted_buttons() {
        use bevy::ecs::system::RunSystemOnce;
        let mut world = World::new();
        world.insert_resource(crate::i18n::build_i18n("en"));
        world.insert_resource(AssistedUi {
            authorization: Some(authorization()),
            view: AssistedActivationView {
                local_activation_in_progress: true,
                ..default()
            },
            ..default()
        });
        let button = world
            .spawn((
                RequestButton {
                    endpoint_id: "synthetic-helper".into(),
                    eligible: true,
                },
                Node::default(),
            ))
            .id();
        world.run_system_once(sync_entries).unwrap();
        assert!(world.get::<InteractionDisabled>(button).is_some());
        assert_eq!(world.get::<Node>(button).unwrap().display, Display::Flex);
        world.resource_mut::<AssistedUi>().view.local_activation_in_progress = false;
        world.run_system_once(sync_entries).unwrap();
        assert!(world.get::<InteractionDisabled>(button).is_none());
        world
            .resource_mut::<AssistedUi>()
            .authorization
            .as_mut()
            .unwrap()
            .access = CommercialAccessView::Active;
        world.run_system_once(sync_entries).unwrap();
        assert_eq!(world.get::<Node>(button).unwrap().display, Display::None);
    }

    #[derive(Resource, Default)]
    struct CapturedActions(Vec<Action>);

    // T2: actual projection observer and card builder, with only the async
    // Invoke boundary captured. No graphics device, backend, or user state.
    #[test]
    fn assisted_activation_incoming_card_deduplicates_and_never_auto_confirms() {
        use crate::router_setup::{R_HOME, TestNavigationPlugin, push_page_fixture, test_support::settle_navigation};
        use crate::ui::viewport::ViewportPlugin;
        use bevy_resvg::prelude::{SvgAsset, SvgPlugin};
        use lianyin_share::structs::commercial_authorization::AssistedActivationRole;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), SvgPlugin, ViewportPlugin))
            .add_plugins(TestNavigationPlugin)
            .init_resource::<Assets<Image>>()
            .init_asset::<SvgAsset>()
            .insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<AssistedUi>()
            .init_resource::<CapturedActions>()
            .add_observer(on_changed)
            .add_observer(|event: On<Action>, mut actions: ResMut<CapturedActions>| {
                actions.0.push(event.event().clone());
            })
            .add_systems(Update, (render_cards, sync_request_actions).chain().run_if(needs_sync));
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons });
        let toasts = app.world_mut().spawn(ToastContainer).id();
        app.update();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let card = app.world_mut().spawn(incoming_card()).id();
        app.world_mut().resource_mut::<AssistedUi>().authorization = Some(authorization());
        let id = Uuid::from_u128(1);
        let mut operation = Operation {
            operation_id: id,
            endpoint_id: "synthetic-device-key".into(),
            display_name: "Requesting device".into(),
            role: AssistedActivationRole::Helper,
            phase: Phase::AccountRequired,
            deadline: 300,
            account_ref: None,
            failure: None,
        };
        let view = AssistedActivationView {
            revision: 1,
            incoming: Some(operation.clone()),
            ..default()
        };
        app.world_mut().trigger(AssistedActivationChanged(view.clone()));
        app.update();
        app.update();
        app.world_mut().trigger(AssistedActivationChanged(view));
        app.update();
        assert_eq!(app.world().get::<Children>(toasts).unwrap().len(), 1);
        push_page_fixture(app.world_mut(), R_SETTINGS_NETWORK, PageArgs::new());
        settle_navigation(&mut app);
        app.update();
        assert!(app.world().get::<Children>(toasts).is_none_or(Children::is_empty));
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
                .iter(app.world())
                .count(),
            0,
            "incoming requests must not interrupt the current page with a modal"
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<IncomingCard>>()
                .iter(app.world())
                .count(),
            1
        );
        assert!(
            matches!(app.world().resource::<CapturedActions>().0.as_slice(), [Action::Prepare(value, Choice::CurrentSession)] if *value == id)
        );
        assert_eq!(app.world().get::<Node>(card).unwrap().display, Display::Flex);
        let button = app
            .world_mut()
            .query_filtered::<Entity, With<HelperAction>>()
            .iter(app.world())
            .next()
            .unwrap();
        app.world_mut().resource_mut::<AssistedUi>().helper_pending = Some(id);
        app.update();
        assert!(
            app.world().get::<InteractionDisabled>(button).is_some(),
            "waiting must keep the same control"
        );
        app.world_mut().resource_mut::<AssistedUi>().helper_pending = None;
        operation.phase = Phase::ConfirmAccount;
        operation.account_ref = Some("internal-account-never-display".into());
        app.world_mut().resource_mut::<AssistedUi>().selection = Some((id, Choice::TemporaryLogin));
        app.world_mut()
            .trigger(AssistedActivationChanged(AssistedActivationView {
                revision: 2,
                incoming: Some(operation.clone()),
                ..default()
            }));
        app.update();
        app.update();
        assert_eq!(
            app.world().resource::<CapturedActions>().0.len(),
            1,
            "browser return must not approve issuance"
        );
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .all(|text| !text.0.contains("internal-account-never-display"))
        );
        // Leaving the page does not lose the pending request or approve it.
        app.world_mut().despawn(card);
        app.update();
        let area = app.world_mut().spawn(Node::default()).id();
        let remounted = app.world_mut().spawn((incoming_card(), ChildOf(area))).id();
        app.update();
        assert_eq!(app.world().get::<Node>(remounted).unwrap().display, Display::Flex);
        assert_eq!(app.world().resource::<CapturedActions>().0.len(), 1);
        operation.phase = Phase::CredentialSent;
        app.world_mut()
            .trigger(AssistedActivationChanged(AssistedActivationView {
                revision: 3,
                incoming: Some(operation.clone()),
                ..default()
            }));
        app.update();
        assert_eq!(app.world().get::<Node>(remounted).unwrap().display, Display::None);
        assert!(
            app.world()
                .get::<Children>(remounted)
                .is_none_or(|children| children.is_empty())
        );
        operation.operation_id = Uuid::from_u128(2);
        operation.phase = Phase::AccountRequired;
        operation.account_ref = None;
        app.world_mut()
            .trigger(AssistedActivationChanged(AssistedActivationView {
                revision: 4,
                incoming: Some(operation),
                ..default()
            }));
        app.update();
        assert_eq!(app.world().get::<Node>(remounted).unwrap().display, Display::Flex);
        assert!(
            !app.world()
                .get::<bevy::input_focus::tab_navigation::TabNavigationDisabled>(remounted)
                .unwrap()
                .0
        );
    }
    #[test]
    fn assisted_activation_cancel_control_tracks_current_operation_and_busy_state() {
        use lianyin_share::structs::commercial_authorization::AssistedActivationRole;
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy_resvg::prelude::SvgPlugin,
            crate::ui::viewport::ViewportPlugin,
        ))
        .init_resource::<Assets<Image>>()
        .init_asset::<bevy_resvg::prelude::SvgAsset>()
        .init_resource::<AssistedUi>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .add_systems(
            Update,
            (sync_entries, sync_request_actions, sync_request_rows)
                .chain()
                .run_if(needs_sync),
        );
        let i18n = app.world().resource::<I18n>().clone();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        let parent = app.world_mut().spawn(Node::default()).id();
        app.world_mut().spawn((ChildOf(parent), notice(&i18n, &icons)));
        let row = app
            .world_mut()
            .spawn((
                ChildOf(parent),
                Node::default(),
                AssistedActivationDeviceRow("synthetic-helper".into()),
            ))
            .id();
        app.world_mut().resource_mut::<AssistedUi>().authorization = Some(authorization());
        app.update();
        let button = app
            .world_mut()
            .query_filtered::<Entity, With<RequestNoticeButton>>()
            .single(app.world())
            .unwrap();
        assert_eq!(app.world().get::<Node>(button).unwrap().display, Display::None);
        let id = Uuid::from_u128(41);
        app.world_mut().resource_mut::<AssistedUi>().view.outgoing = Some(Operation {
            operation_id: id,
            endpoint_id: "synthetic-helper".into(),
            display_name: "Helper".into(),
            role: AssistedActivationRole::Recipient,
            phase: Phase::Waiting,
            deadline: 450,
            account_ref: None,
            failure: None,
        });
        app.update();
        assert_eq!(app.world().get::<Node>(button).unwrap().display, Display::Flex);
        assert_eq!(
            app.world().get::<RequestNoticeButton>(button).unwrap().0,
            Some(NoticeAction::Cancel(id))
        );
        assert_eq!(app.world().get::<Node>(row).unwrap().display, Display::None);
        app.world_mut().trigger(Activate { entity: button });
        assert_eq!(app.world().resource::<AssistedUi>().cancel_pending, Some(id));
        app.update();
        assert!(app.world().get::<InteractionDisabled>(button).is_some());
        {
            let mut state = app.world_mut().resource_mut::<AssistedUi>();
            state.cancel_pending = None;
            let operation = state.view.outgoing.as_mut().unwrap();
            operation.phase = Phase::Failed;
            operation.failure = Some(Failure::Timeout);
        }
        app.update();
        assert_eq!(
            app.world().get::<RequestNoticeButton>(button).unwrap().0,
            Some(NoticeAction::Retry("synthetic-helper".into()))
        );
        assert!(app.world().get::<InteractionDisabled>(button).is_none());
        assert_eq!(app.world().get::<Node>(row).unwrap().display, Display::Flex);
        app.world_mut()
            .resource_mut::<AssistedUi>()
            .view
            .outgoing
            .as_mut()
            .unwrap()
            .phase = Phase::Installed;
        app.update();
        assert_eq!(app.world().get::<Node>(button).unwrap().display, Display::None);
    }
}
