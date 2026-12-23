//! 远程客户端卡片 — 设备卡片、信任操作按钮、共享开关、权限摘要

use crate::{
    plugin::{AsyncTask, svg_icon::SvgIconsArc},
    ui::popup::PopupLayer,
};
use bevy::{
    ecs::{relationship::RelatedSpawner, spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    text::LineBreak,
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use bevy_flair::prelude::ClassList;
use lianyin_share::{
    EndpointId,
    structs::{
        commercial_authorization::{CommercialAccessView, DiscoveryCandidateInfo},
        identity::{DeviceType, OfferingLevel, OutboundTrust, PeerRelationViewKind},
        invoke::{
            BlockPeerInvoke, DiscoveredClientInfo, InvokeSenderTrait, RelinquishInboundAccessInvoke,
            RetryOfflineClientProbeInvoke, RetryOfflineClientProbeStatus, RevokeAccessInvoke, UnblockPeerInvoke,
        },
        permission::{DeviceRole, Permissions, UserRelation},
    },
};
use std::collections::HashSet;
use std::sync::{Mutex, OnceLock};

use fluent_bundle::FluentArgs;
use ui_widget::design_system::{ButtonKind, labelled_button};
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, controls::toast::ShowToast, tokens};

use super::super::commercial_authorization::open_account_tab_with_commercial_gate_feedback;
use super::{
    OpenPermissionDialog, OpenReadonlyPermissionDialog, OpenRelinquishInboundAccessDialog, OpenRemoteRenameDialog,
    PermissionDialogDeviceBasics, PermissionDialogSubmitMode, RemoteClientCard, RemoteClientTabPane,
    network_device_type_label, network_last_seen_label, pairing_feedback::bind_button,
};

#[derive(Component)]
pub(super) struct RemoteClientActionMenu;

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RemoteClientCardActionKind {
    OpenAccountGate,
    RetryOfflineConnect,
    ViewReadonlyPermissions,
    ConfigurePermissions,
    RequestAccess,
    RequestAccessDisabled,
    Bind,
    BindDisabled,
    Binding,
    Revoke,
    Unbind,
    Remove,
    Block,
    Unblock,
}

#[cfg(test)]
type RemoteCardActionKind = RemoteClientCardActionKind;

#[derive(Clone, Copy)]
enum ClientDialog {
    Rename,
    Configure,
    Readonly { inbound: bool },
}

fn client_dialog_action(endpoint_id: String, dialog: ClientDialog) -> impl Bundle {
    observe(
        move |ev: On<ui_widget::TapActivate>,
              mut commands: Commands,
              disabled: Query<Has<InteractionDisabled>>,
              parents: Query<&ChildOf>,
              panes: Query<&RemoteClientTabPane>| {
            if disabled.get(ev.entity) != Ok(false) {
                return;
            }
            commands.entity(ev.entity).insert(InteractionDisabled);
            commands.trigger(load_client_dialog(
                endpoint_id.clone(),
                dialog,
                ev.entity,
                tab_visit(ev.entity, &parents, &panes),
            ));
        },
    )
}

fn tab_visit(button: Entity, parents: &Query<&ChildOf>, panes: &Query<&RemoteClientTabPane>) -> Option<(Entity, u64)> {
    parents
        .iter_ancestors(button)
        .find_map(|entity| panes.get(entity).ok().map(|pane| (entity, pane.visit)))
}

fn load_client_dialog(
    endpoint_id: String,
    dialog: ClientDialog,
    button: Entity,
    visit: Option<(Entity, u64)>,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = ivk.get_discovered_clients().await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            // Navigation or rebuilding the source card cancels this open request.
            let Ok(mut source) = world.get_entity_mut(button) else {
                return;
            };
            source.remove::<InteractionDisabled>();
            if visit.is_some_and(|(pane, visit)| {
                world
                    .get::<RemoteClientTabPane>(pane)
                    .is_none_or(|tab| tab.visit != visit)
            }) {
                return;
            }
            let parent = world
                .get_resource::<ui_widget::design_system::OpenOverlays>()
                .and_then(ui_widget::design_system::OpenOverlays::top)
                .filter(|root| {
                    super::find_device_dialog::find_result_card_dialog(world, *root)
                        && std::iter::successors(world.get::<ChildOf>(button).map(ChildOf::parent), |entity| {
                            world.get::<ChildOf>(*entity).map(ChildOf::parent)
                        })
                        .any(|ancestor| ancestor == *root)
                });
            if world
                .query_filtered::<(Entity, Option<&Visibility>), With<ui_widget::DialogOverlay>>()
                .iter(world)
                .any(|(root, visibility)| Some(root) != parent && visibility != Some(&Visibility::Hidden))
            {
                return;
            }
            let client = match result {
                Ok(clients) => clients.into_iter().find(|client| client.endpoint_id == endpoint_id),
                Err(_) => None,
            };
            let Some(client) = client else {
                warn!("Failed to load current remote client for dialog");
                let message = world.resource::<crate::i18n::I18n>().t("remote-dialog-load-failed");
                world.trigger(ShowToast::warning(message));
                return;
            };
            let permissions = remote_card_permission_facts(&client);
            let visible_name = peer_label(&client).to_owned();
            let basics = PermissionDialogDeviceBasics {
                collaboration: crate::ui::widget::zone_members::can_choose_zone_peer(&client),
                endpoint_id: client.endpoint_id.clone(),
                display_name: visible_name.clone(),
                device_type: client.device_type,
                is_reachable: client.is_reachable,
                direct_addresses: client.direct_addresses,
            };
            if parent.is_some() {
                let opener = std::iter::successors(Some(button), |entity| {
                    world.get::<ChildOf>(*entity).map(ChildOf::parent)
                })
                .find_map(|entity| {
                    world
                        .get::<ui_widget::design_system::Popup>(entity)
                        .map(|popup| popup.trigger)
                })
                .unwrap_or(button);
                world
                    .resource_mut::<bevy::input_focus::InputFocus>()
                    .set(opener, bevy::input_focus::FocusCause::Navigated);
            }
            match dialog {
                ClientDialog::Rename => world.trigger(OpenRemoteRenameDialog {
                    endpoint_id: client.endpoint_id,
                    original_name: client.display_name,
                    current_nickname: client.nickname,
                }),
                ClientDialog::Configure => world.trigger(OpenPermissionDialog {
                    endpoint_id: client.endpoint_id,
                    request_id: None,
                    initial_permissions: Some(permissions.outbound_permissions),
                    granted_role: client.granted_role,
                    granted_relation: client.granted_relation,
                    submit_mode: PermissionDialogSubmitMode::UpdatePermissions,
                    basics: Some(basics),
                }),
                ClientDialog::Readonly { inbound } => world.trigger(OpenReadonlyPermissionDialog {
                    inbound,
                    remote_permissions: if inbound {
                        permissions.remote_permissions
                    } else {
                        permissions.outbound_permissions
                    },
                    display_name: visible_name,
                    basics: Some(basics),
                }),
            }
        });
        Ok(cq)
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoteClientCardIcon {
    PeerDevice(DeviceType),
    CandidateDevice(DeviceType),
    GenericCandidate,
    BlockedSuppression,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteClientCardIconAsset {
    Monitor,
    Smartphone,
    HardDrive,
    Settings,
    Globe,
    ShieldX,
}

fn remote_client_card_icon_asset(icon: &RemoteClientCardIcon) -> RemoteClientCardIconAsset {
    match icon {
        RemoteClientCardIcon::PeerDevice(DeviceType::Desktop)
        | RemoteClientCardIcon::CandidateDevice(DeviceType::Desktop) => RemoteClientCardIconAsset::Monitor,
        RemoteClientCardIcon::PeerDevice(DeviceType::Mobile)
        | RemoteClientCardIcon::CandidateDevice(DeviceType::Mobile) => RemoteClientCardIconAsset::Smartphone,
        RemoteClientCardIcon::PeerDevice(DeviceType::HeadlessService) => RemoteClientCardIconAsset::HardDrive,
        RemoteClientCardIcon::CandidateDevice(DeviceType::HeadlessService) => RemoteClientCardIconAsset::Settings,
        RemoteClientCardIcon::GenericCandidate => RemoteClientCardIconAsset::Globe,
        RemoteClientCardIcon::BlockedSuppression => RemoteClientCardIconAsset::ShieldX,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RemoteClientCardSecondary {
    Device(DeviceType),
    DeviceAndEndpoint {
        device_type: DeviceType,
        endpoint_short: String,
    },
    Endpoint(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteClientCardPresentation {
    primary_name: String,
    original_name: Option<String>,
    secondary: Option<RemoteClientCardSecondary>,
    icon: RemoteClientCardIcon,
    allow_rename: bool,
    reachability: Option<bool>,
    status: Option<bool>,
    detail_device_type: Option<DeviceType>,
    last_seen_ts: Option<u64>,
    offering: Option<OfferingLevel>,
    permission_facts: RemoteCardPermissionFacts,
    granted_role: Option<DeviceRole>,
    granted_relation: Option<UserRelation>,
    can_retry_offline: bool,
    blocked_suppression: bool,
}

pub(in crate::ui::view::settings) enum RemoteClientCardSource {
    Candidate {
        candidate: DiscoveryCandidateInfo,
        commercial_access: CommercialAccessView,
    },
    Peer {
        client: DiscoveredClientInfo,
        relation_kind: PeerRelationViewKind,
    },
}

/// All inputs captured by this card's visuals and actions. Kept on the actual
/// card so unrelated discovery/authority revisions do not replace its buttons.
#[derive(Component, Debug, Clone, PartialEq, Eq)]
pub(super) struct RemoteClientCardView {
    presentation: RemoteClientCardPresentation,
    endpoint_id: String,
    display_name_for_actions: String,
    relation_kind: Option<PeerRelationViewKind>,
    action_mode: CardRelationActionMode,
    actions: Vec<RemoteClientCardActionKind>,
    activation_eligible: bool,
    activation_only: bool,
    zone_directory: Option<(EndpointId, bool, bool)>,
    last_seen_label: Option<String>,
}

impl RemoteClientCardView {
    pub(super) fn key(&self) -> (String, Option<PeerRelationViewKind>) {
        (self.endpoint_id.clone(), self.relation_kind)
    }

    pub(super) fn new(
        source: RemoteClientCardSource,
        request_actions_locked: bool,
        network_running: bool,
        i18n: &crate::i18n::I18n,
    ) -> Self {
        let activation_eligible = match &source {
            RemoteClientCardSource::Candidate { .. } => true,
            RemoteClientCardSource::Peer { client, .. } => client.outbound_trust != OutboundTrust::Blocked,
        };
        let zone_directory = match &source {
            RemoteClientCardSource::Peer { client, .. }
                if crate::ui::widget::zone_members::can_choose_zone_peer(client) =>
            {
                client
                    .endpoint_id
                    .parse()
                    .ok()
                    .map(|endpoint| (endpoint, network_running, client.is_reachable))
            }
            _ => None,
        };
        let (presentation, endpoint_id, display_name_for_actions, relation_kind, action_mode, actions) = match source {
            RemoteClientCardSource::Candidate {
                candidate,
                commercial_access,
            } => (
                candidate_card_presentation(&candidate),
                candidate.endpoint_id,
                candidate.display_name,
                None,
                CardRelationActionMode::Unknown,
                candidate_card_action_kinds(commercial_access, request_actions_locked),
            ),
            RemoteClientCardSource::Peer { client, relation_kind } => {
                let presentation = peer_card_presentation(&client, relation_kind, network_running);
                let actions = remote_card_action_kinds_for_relation_kind(
                    &presentation,
                    relation_kind,
                    request_actions_locked,
                    &client.relationship_view.facts.kinds,
                );
                (
                    presentation,
                    client.endpoint_id,
                    client.display_name,
                    Some(relation_kind),
                    card_relation_mode(relation_kind),
                    actions,
                )
            }
        };
        let last_seen_label = presentation.last_seen_ts.map(|ts| {
            let mut args = FluentArgs::new();
            args.set("time", format_last_seen(i18n, ts));
            i18n.t_args("settings-network-last-seen", &args)
        });
        Self {
            presentation,
            endpoint_id,
            display_name_for_actions,
            relation_kind,
            action_mode,
            actions,
            activation_eligible,
            activation_only: false,
            zone_directory,
            last_seen_label,
        }
    }

    pub(super) fn with_activation_only(mut self, activation_only: bool) -> Self {
        self.activation_only = activation_only;
        self
    }

    pub(super) fn with_pairing(mut self, pairing: bool) -> Self {
        if pairing
            && let Some(action) = self.actions.iter_mut().find(|action| {
                matches!(
                    action,
                    RemoteClientCardActionKind::Bind | RemoteClientCardActionKind::BindDisabled
                )
            })
        {
            *action = RemoteClientCardActionKind::Binding;
        }
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RemoteCardPermissionFacts {
    outbound_permissions: Permissions,
    remote_permissions: Permissions,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CardRelationActionMode {
    BoundDevice,
    OutboundAuthorized,
    InboundAccessible,
    Unknown,
    Blocked,
}

#[cfg(test)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RemoteCardInvokeKind {
    RevokeAccess,
    RelinquishInboundAccess,
}

#[derive(Component)]
struct RetryOfflineClientProbeButton {
    endpoint_id: String,
}

#[derive(Component)]
struct RetryOfflineClientProbePending;

type RetryOfflineClientProbeInFlight = Mutex<HashSet<Entity>>;

static RETRY_OFFLINE_CLIENT_PROBE_IN_FLIGHT: OnceLock<RetryOfflineClientProbeInFlight> = OnceLock::new();

fn retry_offline_client_probe_in_flight() -> &'static RetryOfflineClientProbeInFlight {
    RETRY_OFFLINE_CLIENT_PROBE_IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

fn retry_offline_client_probe_try_mark_in_flight(button_entity: Entity) -> bool {
    let mut in_flight = retry_offline_client_probe_in_flight()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    in_flight.insert(button_entity)
}

fn retry_offline_client_probe_clear_in_flight(button_entity: Entity) {
    let mut in_flight = retry_offline_client_probe_in_flight()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    in_flight.remove(&button_entity);
}

fn card_relation_mode(relation_kind: PeerRelationViewKind) -> CardRelationActionMode {
    match relation_kind {
        PeerRelationViewKind::BoundDevice => CardRelationActionMode::BoundDevice,
        PeerRelationViewKind::OutboundAuthorized => CardRelationActionMode::OutboundAuthorized,
        PeerRelationViewKind::InboundAccessible => CardRelationActionMode::InboundAccessible,
        PeerRelationViewKind::Unknown => CardRelationActionMode::Unknown,
        PeerRelationViewKind::Blocked => CardRelationActionMode::Blocked,
    }
}

#[cfg(test)]
fn primary_relation_view_kind(client: &DiscoveredClientInfo) -> PeerRelationViewKind {
    for kind in [
        PeerRelationViewKind::Blocked,
        PeerRelationViewKind::BoundDevice,
        PeerRelationViewKind::OutboundAuthorized,
        PeerRelationViewKind::InboundAccessible,
        PeerRelationViewKind::Unknown,
    ] {
        if client.relationship_view.facts.kinds.contains(&kind) {
            return kind;
        }
    }
    PeerRelationViewKind::Unknown
}

#[cfg(test)]
fn remove_action_invoke_kind_for_relation_view(kinds: &[PeerRelationViewKind]) -> RemoteCardInvokeKind {
    if kinds.contains(&PeerRelationViewKind::InboundAccessible) {
        RemoteCardInvokeKind::RelinquishInboundAccess
    } else {
        RemoteCardInvokeKind::RevokeAccess
    }
}

fn remote_card_presentation(relation_kind: PeerRelationViewKind) -> (bool, bool) {
    let show_trusted_details = matches!(
        relation_kind,
        PeerRelationViewKind::BoundDevice
            | PeerRelationViewKind::OutboundAuthorized
            | PeerRelationViewKind::InboundAccessible
    );
    (show_trusted_details, show_trusted_details)
}

pub(super) fn short_endpoint_id(endpoint_id: &str) -> String {
    endpoint_id.char_indices().nth(16).map_or_else(
        || endpoint_id.to_owned(),
        |(index, _)| format!("{}…", &endpoint_id[..index]),
    )
}

fn is_blocked_suppression(client: &DiscoveredClientInfo, relation_kind: PeerRelationViewKind) -> bool {
    relation_kind == PeerRelationViewKind::Blocked
        && client.relationship_view.facts.kinds == [PeerRelationViewKind::Blocked]
        && client.display_name == client.endpoint_id
        && client.nickname.is_empty()
        && client.direct_addresses.is_empty()
        && client.granted_permissions.is_empty()
        && client.remote_permissions.is_empty()
        && client.granted_role.is_none()
        && client.granted_relation.is_none()
        && client.relationship_view.facts.effective_outbound_permissions.is_empty()
        && client
            .relationship_view
            .facts
            .effective_remote_permissions
            .is_none_or(|permissions| permissions.is_empty())
}

fn peer_card_presentation(
    client: &DiscoveredClientInfo,
    relation_kind: PeerRelationViewKind,
    network_running: bool,
) -> RemoteClientCardPresentation {
    if is_blocked_suppression(client, relation_kind) {
        return RemoteClientCardPresentation {
            primary_name: short_endpoint_id(&client.endpoint_id),
            original_name: None,
            secondary: None,
            icon: RemoteClientCardIcon::BlockedSuppression,
            allow_rename: false,
            reachability: None,
            status: None,
            detail_device_type: None,
            last_seen_ts: None,
            offering: None,
            permission_facts: RemoteCardPermissionFacts {
                outbound_permissions: Permissions::empty(),
                remote_permissions: Permissions::empty(),
            },
            granted_role: None,
            granted_relation: None,
            can_retry_offline: false,
            blocked_suppression: true,
        };
    }

    let has_nickname = !client.nickname.is_empty();
    let (show_endpoint_id, show_status_badge) = remote_card_presentation(relation_kind);
    let permission_facts = remote_card_permission_facts(client);
    RemoteClientCardPresentation {
        primary_name: peer_label(client).to_owned(),
        original_name: has_nickname.then(|| client.display_name.clone()),
        secondary: Some(if show_endpoint_id {
            RemoteClientCardSecondary::Endpoint(short_endpoint_id(&client.endpoint_id))
        } else {
            RemoteClientCardSecondary::Device(client.device_type.clone())
        }),
        icon: RemoteClientCardIcon::PeerDevice(client.device_type.clone()),
        allow_rename: true,
        reachability: Some(client.is_reachable),
        status: show_status_badge.then_some(client.is_reachable),
        detail_device_type: show_endpoint_id.then(|| client.device_type.clone()),
        last_seen_ts: (show_endpoint_id && !client.is_reachable && client.last_seen_ts > 0)
            .then_some(client.last_seen_ts),
        offering: (relation_kind == PeerRelationViewKind::Unknown)
            .then_some(client.offering)
            .flatten(),
        permission_facts,
        granted_role: client.granted_role,
        granted_relation: client.granted_relation,
        can_retry_offline: can_retry_offline_client(client, network_running),
        blocked_suppression: false,
    }
}

fn peer_label(client: &DiscoveredClientInfo) -> &str {
    if client.nickname.is_empty() {
        &client.display_name
    } else {
        &client.nickname
    }
}

fn candidate_card_presentation(candidate: &DiscoveryCandidateInfo) -> RemoteClientCardPresentation {
    let (icon, secondary) =
        candidate
            .device_type
            .clone()
            .map_or((RemoteClientCardIcon::GenericCandidate, None), |device_type| {
                (
                    RemoteClientCardIcon::CandidateDevice(device_type.clone()),
                    Some(RemoteClientCardSecondary::DeviceAndEndpoint {
                        device_type,
                        endpoint_short: short_endpoint_id(&candidate.endpoint_id),
                    }),
                )
            });
    RemoteClientCardPresentation {
        primary_name: candidate.display_name.clone(),
        original_name: None,
        secondary,
        icon,
        allow_rename: false,
        reachability: None,
        status: None,
        detail_device_type: None,
        last_seen_ts: None,
        offering: None,
        permission_facts: RemoteCardPermissionFacts {
            outbound_permissions: Permissions::empty(),
            remote_permissions: Permissions::empty(),
        },
        granted_role: None,
        granted_relation: None,
        can_retry_offline: false,
        blocked_suppression: false,
    }
}

fn can_retry_offline_client(client: &DiscoveredClientInfo, network_running: bool) -> bool {
    let kinds = &client.relationship_view.facts.kinds;
    let meaningful =
        kinds.contains(&PeerRelationViewKind::BoundDevice) || kinds.contains(&PeerRelationViewKind::InboundAccessible);
    !client.is_reachable && network_running && meaningful && !kinds.contains(&PeerRelationViewKind::Blocked)
}

fn remote_card_permission_facts(client: &DiscoveredClientInfo) -> RemoteCardPermissionFacts {
    RemoteCardPermissionFacts {
        outbound_permissions: client.relationship_view.facts.effective_outbound_permissions,
        remote_permissions: client
            .relationship_view
            .facts
            .effective_remote_permissions
            .unwrap_or_else(Permissions::empty),
    }
}

fn retry_offline_client_probe_warning_key(status: RetryOfflineClientProbeStatus) -> Option<&'static str> {
    match status {
        RetryOfflineClientProbeStatus::Connected
        | RetryOfflineClientProbeStatus::AlreadyReachable
        | RetryOfflineClientProbeStatus::Busy => None,
        RetryOfflineClientProbeStatus::NoUsableAddress => Some("settings-network-retry-no-address"),
        RetryOfflineClientProbeStatus::Blocked => Some("settings-network-retry-blocked"),
        RetryOfflineClientProbeStatus::NetworkUnavailable => Some("settings-network-retry-network-unavailable"),
    }
}

#[cfg(test)]
fn remote_card_action_kinds(
    client: &DiscoveredClientInfo,
    request_actions_locked: bool,
    network_running: bool,
) -> Vec<RemoteClientCardActionKind> {
    let relation_kind = primary_relation_view_kind(client);
    let presentation = peer_card_presentation(client, relation_kind, network_running);
    remote_card_action_kinds_for_relation_kind(
        &presentation,
        relation_kind,
        request_actions_locked,
        &client.relationship_view.facts.kinds,
    )
}

fn remote_card_action_kinds_for_relation_kind(
    presentation: &RemoteClientCardPresentation,
    relation_kind: PeerRelationViewKind,
    request_actions_locked: bool,
    relationship_kinds: &[PeerRelationViewKind],
) -> Vec<RemoteClientCardActionKind> {
    let action_mode = card_relation_mode(relation_kind);
    let has_inbound_access = relationship_kinds.contains(&PeerRelationViewKind::InboundAccessible);
    let mut actions = Vec::new();
    if presentation.can_retry_offline {
        actions.push(RemoteClientCardActionKind::RetryOfflineConnect);
    }

    match action_mode {
        CardRelationActionMode::BoundDevice => actions.extend([
            RemoteClientCardActionKind::ViewReadonlyPermissions,
            RemoteClientCardActionKind::Unbind,
            RemoteClientCardActionKind::Block,
        ]),
        CardRelationActionMode::OutboundAuthorized => {
            if !has_inbound_access {
                actions.push(if request_actions_locked {
                    RemoteClientCardActionKind::RequestAccessDisabled
                } else {
                    RemoteClientCardActionKind::RequestAccess
                });
            }
            actions.extend([
                RemoteClientCardActionKind::ConfigurePermissions,
                RemoteClientCardActionKind::Revoke,
                RemoteClientCardActionKind::Block,
            ]);
        }
        CardRelationActionMode::InboundAccessible => {
            if !presentation.permission_facts.remote_permissions.is_empty() {
                actions.push(RemoteClientCardActionKind::ViewReadonlyPermissions);
            }
            actions.extend([RemoteClientCardActionKind::Remove, RemoteClientCardActionKind::Block]);
        }
        CardRelationActionMode::Unknown => actions.extend([
            if request_actions_locked {
                RemoteClientCardActionKind::RequestAccessDisabled
            } else {
                RemoteClientCardActionKind::RequestAccess
            },
            if request_actions_locked {
                RemoteClientCardActionKind::BindDisabled
            } else {
                RemoteClientCardActionKind::Bind
            },
            RemoteClientCardActionKind::Block,
        ]),
        CardRelationActionMode::Blocked => actions.push(RemoteClientCardActionKind::Unblock),
    }
    actions
}

fn candidate_card_action_kinds(
    commercial_access: CommercialAccessView,
    request_actions_locked: bool,
) -> Vec<RemoteClientCardActionKind> {
    match commercial_access {
        CommercialAccessView::Active => vec![
            if request_actions_locked {
                RemoteClientCardActionKind::RequestAccessDisabled
            } else {
                RemoteClientCardActionKind::RequestAccess
            },
            if request_actions_locked {
                RemoteClientCardActionKind::BindDisabled
            } else {
                RemoteClientCardActionKind::Bind
            },
            RemoteClientCardActionKind::Block,
        ],
        CommercialAccessView::LocalOnly | CommercialAccessView::AvailableToEnable => vec![
            RemoteClientCardActionKind::OpenAccountGate,
            RemoteClientCardActionKind::Block,
        ],
    }
}

/// 远程客户端卡片
#[derive(Component)]
struct RemoteCardIcon;

#[derive(Component)]
struct RemoteCardCopy;

#[derive(Component)]
enum RemoteCardText {
    Name,
    Caption,
    Offering,
}

#[derive(Component)]
struct RemoteCardActions;

fn card_icon(icon: &RemoteClientCardIcon, icons: &SvgIconsArc) -> bevy_resvg::prelude::UiSvg {
    match remote_client_card_icon_asset(icon) {
        RemoteClientCardIconAsset::Monitor => icons.monitor(),
        RemoteClientCardIconAsset::Smartphone => icons.smartphone(),
        RemoteClientCardIconAsset::HardDrive => icons.hard_drive(),
        RemoteClientCardIconAsset::Settings => icons.settings_2(),
        RemoteClientCardIconAsset::Globe => icons.globe(),
        RemoteClientCardIconAsset::ShieldX => icons.shield_x(),
    }
}

fn card_caption(view: &RemoteClientCardView, i18n: &crate::i18n::I18n) -> String {
    // Detailed identity and grants remain in the existing device dialog.
    let mut secondary = view
        .presentation
        .detail_device_type
        .as_ref()
        .map(|kind| network_device_type_label(i18n, kind.clone()))
        .or_else(|| match &view.presentation.secondary {
            Some(RemoteClientCardSecondary::Device(kind))
            | Some(RemoteClientCardSecondary::DeviceAndEndpoint { device_type: kind, .. }) => {
                Some(network_device_type_label(i18n, kind.clone()))
            }
            Some(RemoteClientCardSecondary::Endpoint(endpoint)) => Some(endpoint.clone()),
            None => None,
        })
        .unwrap_or_default();
    if let Some(reachable) = view.presentation.reachability {
        if !secondary.is_empty() {
            secondary.push_str(" · ");
        }
        secondary.push_str(&i18n.t(if reachable {
            "settings-network-online"
        } else {
            "settings-network-offline"
        }));
        if let Some(last_seen) = &view.last_seen_label {
            secondary.push_str(" · ");
            secondary.push_str(last_seen);
        }
    }
    secondary
}

fn card_offering(view: &RemoteClientCardView, i18n: &crate::i18n::I18n) -> String {
    view.presentation
        .offering
        .map(|level| {
            i18n.t(match level {
                OfferingLevel::Public => "settings-network-offering-public",
                OfferingLevel::AuthRequired => "settings-network-offering-authorize",
            })
        })
        .unwrap_or_default()
}

fn card_optional_caption(part: RemoteCardText, text: String) -> impl Bundle {
    (
        part,
        Node {
            display: if text.is_empty() { Display::None } else { Display::Flex },
            ..default()
        },
        Text::new(text),
        TextLayout::linebreak(LineBreak::WordOrCharacter),
        ClassList::new("ly-remote-device-caption"),
        ui_widget::ui_text_font(13.0),
        ThemeTextColor(tokens::TEXT_MUTED),
    )
}

pub(super) fn remote_client_card_from_view(
    view: RemoteClientCardView,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let device_icon = card_icon(&view.presentation.icon, &icons);
    let caption = card_caption(&view, &i18n);
    let offering = card_offering(&view, &i18n);
    let name = view.presentation.primary_name.clone();
    let endpoint = view.endpoint_id.clone();
    let actions = card_actions(&view, icons, i18n);
    (
        RemoteClientCard,
        crate::ui::assisted_activation::AssistedActivationDeviceRow(endpoint.clone()),
        view,
        Name::new("remote_client_card"),
        ClassList::new("ly-remote-device-row"),
        device_row_node(),
        children![
            (RemoteCardIcon, device_row_icon(device_icon)),
            (
                RemoteCardCopy,
                Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: Val::Px(144.0),
                    min_width: Val::ZERO,
                    row_gap: Val::Px(3.0),
                    ..default()
                },
                children![
                    (
                        RemoteCardText::Name,
                        Text::new(name),
                        TextLayout::linebreak(LineBreak::WordOrCharacter),
                        ClassList::new("ly-remote-device-name"),
                        ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ),
                    card_optional_caption(RemoteCardText::Caption, caption),
                    card_optional_caption(RemoteCardText::Offering, offering),
                ],
            ),
            actions,
        ],
    )
}

fn card_actions(view: &RemoteClientCardView, icons: SvgIconsArc, i18n: crate::i18n::I18n) -> impl Bundle + use<> {
    (
        RemoteCardActions,
        trust_action_buttons(
            view.actions.clone(),
            view.activation_eligible,
            view.activation_only,
            view.zone_directory,
            view.presentation.allow_rename,
            view.relation_kind,
            view.endpoint_id.clone(),
            view.display_name_for_actions.clone(),
            icons,
            i18n,
        ),
    )
}

pub(super) fn patch_remote_client_card(
    world: &mut World,
    card: Entity,
    view: RemoteClientCardView,
    icons: &SvgIconsArc,
    i18n: &crate::i18n::I18n,
    focus_fallback: Entity,
) -> bool {
    let Some(previous) = world.get::<RemoteClientCardView>(card) else {
        return false;
    };
    if previous == &view {
        return false;
    }
    let icon =
        (previous.presentation.icon != view.presentation.icon).then(|| card_icon(&view.presentation.icon, icons));
    let actions_changed = previous.activation_eligible != view.activation_eligible
        || previous.activation_only != view.activation_only
        || (!view.activation_only
            && (previous.actions != view.actions
                || previous.relation_kind != view.relation_kind
                || previous.zone_directory != view.zone_directory
                || previous.presentation.allow_rename != view.presentation.allow_rename
                || previous.display_name_for_actions != view.display_name_for_actions));
    let caption = card_caption(&view, i18n);
    let offering = card_offering(&view, i18n);
    let parts = world.get::<Children>(card);
    let actions = parts.and_then(|children| {
        children
            .iter()
            .find(|&child| world.get::<RemoteCardActions>(child).is_some())
    });
    let svg = parts
        .and_then(|children| {
            children
                .iter()
                .find(|&child| world.get::<RemoteCardIcon>(child).is_some())
        })
        .and_then(|holder| world.get::<Children>(holder)?.first().copied());
    let copy = parts
        .and_then(|children| {
            children
                .iter()
                .find(|&child| world.get::<RemoteCardCopy>(child).is_some())
        })
        .and_then(|copy| world.get::<Children>(copy))
        .map(|children| children.to_vec())
        .unwrap_or_default();
    for child in copy {
        let value: &str = match world.get::<RemoteCardText>(child) {
            Some(RemoteCardText::Name) => &view.presentation.primary_name,
            Some(RemoteCardText::Caption) => &caption,
            Some(RemoteCardText::Offering) => &offering,
            None => continue,
        };
        if let Some(mut text) = world.get_mut::<Text>(child)
            && text.0 != value
        {
            value.clone_into(&mut text.0);
        }
        if let Some(mut node) = world.get_mut::<Node>(child) {
            let display = if value.is_empty() { Display::None } else { Display::Flex };
            if node.display != display {
                node.display = display;
            }
        }
    }
    if let (Some(icon), Some(svg)) = (icon, svg) {
        world.entity_mut(svg).insert(icon);
    }
    if actions_changed && let Some(actions) = actions {
        let focused = ui_widget::focus::contains_focus(world, actions);
        let focused_action = world
            .get_resource::<bevy::input_focus::InputFocus>()
            .and_then(|focus| focus.get())
            .and_then(|entity| world.get::<RemoteClientCardActionKind>(entity))
            .copied();
        let menu = world
            .get_resource::<ui_widget::design_system::OpenOverlays>()
            .and_then(ui_widget::design_system::OpenOverlays::top)
            .filter(|&entity| {
                world.get::<RemoteClientActionMenu>(entity).is_some()
                    && world
                        .get::<ChildOf>(entity)
                        .is_some_and(|parent| parent.parent() == actions)
            });
        if let Some(menu) = menu {
            world.trigger(super::MenuEvent {
                source: menu,
                action: super::MenuAction::CloseAll,
            });
        }
        if focused {
            ui_widget::focus::leave_subtree(world, actions, focus_fallback);
        }
        world
            .entity_mut(actions)
            .despawn_children()
            .insert(card_actions(&view, icons.clone(), i18n.clone()));
        if focused {
            let same_action = focused_action.and_then(|action| {
                world
                    .get::<Children>(actions)?
                    .iter()
                    .find(|&entity| world.get::<RemoteClientCardActionKind>(entity) == Some(&action))
            });
            if let Some(next) = same_action.or_else(|| super::remote_client_menu_trigger(world, card))
                && let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>()
            {
                focus.set(next, bevy::input_focus::FocusCause::Navigated);
            }
        }
    }
    world.entity_mut(card).insert(view);
    true
}

pub(super) fn device_row_node() -> Node {
    Node {
        width: Val::Percent(100.0),
        min_width: Val::ZERO,
        min_height: Val::Px(60.0),
        flex_wrap: FlexWrap::Wrap,
        align_items: AlignItems::Center,
        padding: UiRect::axes(Val::Px(12.0), Val::Px(8.0)),
        row_gap: Val::Px(6.0),
        column_gap: Val::Px(10.0),
        ..default()
    }
}

pub(super) fn device_row_icon(icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        Node {
            width: Val::Px(24.0),
            height: Val::Px(24.0),
            flex_shrink: 0.0,
            align_self: AlignSelf::FlexStart,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            ..default()
        },
        Pickable::IGNORE,
        children![(
            icon,
            Node {
                width: Val::Px(18.0),
                height: Val::Px(18.0),
                ..default()
            },
            ThemeTextColor(tokens::TEXT_MUTED),
            Pickable::IGNORE,
        )],
    )
}

/// 按信任级别生成不同的操作按钮（§18.2）
fn trust_action_buttons(
    actions: Vec<RemoteClientCardActionKind>,
    activation_eligible: bool,
    activation_only: bool,
    zone_directory: Option<(EndpointId, bool, bool)>,
    allow_rename: bool,
    relation_kind: Option<PeerRelationViewKind>,
    endpoint_id: String,
    display_name: String,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let is_accessible = matches!(
        relation_kind,
        Some(PeerRelationViewKind::InboundAccessible | PeerRelationViewKind::BoundDevice)
    );
    let eid = endpoint_id.clone();
    (
        ClassList::new("ly-remote-device-actions"),
        Node {
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::FlexEnd,
            margin: UiRect::left(Val::Auto),
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            max_width: Val::Percent(100.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
            s.spawn(crate::ui::assisted_activation::request_button(
                endpoint_id.clone(),
                activation_eligible,
                &i18n,
            ));
            if activation_only {
                return;
            }
            for action in &actions {
                let action = *action;
                match action {
                    RemoteClientCardActionKind::RetryOfflineConnect => {
                        s.spawn((
                            labelled_button(i18n.t("settings-network-retry-connect"), ButtonKind::Ghost, None),
                            Name::new("retry_offline_client_probe_button"),
                            RetryOfflineClientProbeButton {
                                endpoint_id: endpoint_id.clone(),
                            },
                            observe(on_retry_offline_client_probe_button),
                        ));
                    }
                    RemoteClientCardActionKind::OpenAccountGate => {
                        s.spawn((
                            labelled_button(i18n.t("settings-network-candidate-connect"), ButtonKind::Primary, None),
                            observe(|_: On<ui_widget::TapActivate>, mut commands: Commands| {
                                open_account_tab_with_commercial_gate_feedback(&mut commands);
                            }),
                        ));
                    }
                    RemoteClientCardActionKind::ViewReadonlyPermissions => {
                        s.spawn((
                            labelled_button(i18n.t("button-view"), ButtonKind::Secondary, None),
                            action,
                            client_dialog_action(eid.clone(), ClientDialog::Readonly { inbound: is_accessible }),
                        ));
                    }
                    RemoteClientCardActionKind::ConfigurePermissions => {
                        s.spawn((
                            labelled_button(i18n.t("button-configure"), ButtonKind::Secondary, None),
                            action,
                            client_dialog_action(eid.clone(), ClientDialog::Configure),
                        ));
                    }
                    RemoteClientCardActionKind::Bind => {
                        s.spawn(bind_button(eid.clone(), &i18n, icons.link()));
                    }
                    RemoteClientCardActionKind::BindDisabled | RemoteClientCardActionKind::Binding => {
                        s.spawn((
                            labelled_button(
                                i18n.t(if action == RemoteClientCardActionKind::Binding {
                                    "pairing-binding"
                                } else {
                                    "button-bind"
                                }),
                                ButtonKind::Secondary,
                                Some(icons.link()),
                            ),
                            InteractionDisabled,
                        ));
                    }
                    RemoteClientCardActionKind::Unblock => {
                        let eid = eid.clone();
                        s.spawn((
                            labelled_button(i18n.t("button-unblock"), ButtonKind::Secondary, None),
                            observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                                let endpoint_id = eid.clone();
                                commands.trigger(AsyncTask::spawn(async move |ivk| {
                                    ivk.unblock_peer(UnblockPeerInvoke { endpoint_id }).await?;
                                    Ok(CommandQueue::default())
                                }));
                            }),
                        ));
                    }
                    RemoteClientCardActionKind::RequestAccess
                    | RemoteClientCardActionKind::RequestAccessDisabled
                    | RemoteClientCardActionKind::Revoke
                    | RemoteClientCardActionKind::Unbind
                    | RemoteClientCardActionKind::Remove
                    | RemoteClientCardActionKind::Block => {}
                }
            }
            let mut menu_items = Vec::new();
            let mut destructive_items = Vec::new();
            if let Some((endpoint, enabled, online)) = zone_directory {
                menu_items.push(remote_client_menu_item(
                    RemoteClientMenuAction::Invite {
                        endpoint,
                        enabled: enabled && online,
                    },
                    endpoint_id.clone(),
                    display_name.clone(),
                    i18n.clone(),
                ));
                menu_items.push(remote_client_menu_item(
                    RemoteClientMenuAction::BrowseRegions { endpoint, enabled },
                    endpoint_id.clone(),
                    display_name.clone(),
                    i18n.clone(),
                ));
            }
            for action in actions {
                let target = match action {
                    RemoteClientCardActionKind::RequestAccess | RemoteClientCardActionKind::RequestAccessDisabled => {
                        &mut menu_items
                    }
                    RemoteClientCardActionKind::Revoke
                    | RemoteClientCardActionKind::Unbind
                    | RemoteClientCardActionKind::Remove
                    | RemoteClientCardActionKind::Block => &mut destructive_items,
                    _ => continue,
                };
                target.push(remote_client_menu_item(
                    RemoteClientMenuAction::Relation(action),
                    endpoint_id.clone(),
                    display_name.clone(),
                    i18n.clone(),
                ));
            }
            if allow_rename {
                menu_items.push(remote_client_menu_item(
                    RemoteClientMenuAction::Rename,
                    endpoint_id.clone(),
                    display_name.clone(),
                    i18n.clone(),
                ));
            }
            if !menu_items.is_empty() || !destructive_items.is_empty() {
                let mut args = FluentArgs::new();
                args.set("name", display_name);
                let separator = (!menu_items.is_empty() && !destructive_items.is_empty()).then(|| {
                    bsn! {
                        Node::default() ClassList::new("ordinary-menu-separator") Pickable::IGNORE
                    }
                });
                let content = bsn_list! { {menu_items} -- {separator} -- {destructive_items} };
                s.spawn((
                    Name::new("remote-client-actions-menu"),
                    RemoteClientActionMenu,
                    ui_widget::design_system::compact_action_menu(
                        i18n.t_args("settings-network-device-menu", &args),
                        icons.more(),
                        content,
                    ),
                ));
            }
        })),
    )
}

#[derive(Clone, Copy)]
enum RemoteClientMenuAction {
    BrowseRegions { endpoint: EndpointId, enabled: bool },
    Invite { endpoint: EndpointId, enabled: bool },
    Rename,
    Relation(RemoteClientCardActionKind),
}

fn remote_client_menu_item(
    action: RemoteClientMenuAction,
    endpoint_id: String,
    display_name: String,
    i18n: crate::i18n::I18n,
) -> impl Scene {
    use ui_widget::design_system as ds;
    let label = match action {
        RemoteClientMenuAction::Invite { .. } => i18n.t("zone-invite-device-menu"),
        RemoteClientMenuAction::BrowseRegions { .. } => i18n.t("settings-network-view-joinable-regions"),
        RemoteClientMenuAction::Rename => i18n.t("settings-network-rename-device-menu"),
        RemoteClientMenuAction::Relation(action) => i18n.t(match action {
            RemoteClientCardActionKind::RequestAccess | RemoteClientCardActionKind::RequestAccessDisabled => {
                "settings-network-request-access"
            }
            RemoteClientCardActionKind::Revoke => "button-withdraw",
            RemoteClientCardActionKind::Unbind => "button-unbind",
            RemoteClientCardActionKind::Remove => "settings-network-accessible-remove-label",
            _ => "button-block",
        }),
    };
    let destructive = matches!(
        action,
        RemoteClientMenuAction::Relation(
            RemoteClientCardActionKind::Revoke
                | RemoteClientCardActionKind::Unbind
                | RemoteClientCardActionKind::Remove
                | RemoteClientCardActionKind::Block
        )
    );
    let disabled = matches!(
        action,
        RemoteClientMenuAction::Relation(RemoteClientCardActionKind::RequestAccessDisabled)
            | RemoteClientMenuAction::BrowseRegions { enabled: false, .. }
            | RemoteClientMenuAction::Invite { enabled: false, .. }
    )
    .then(|| bsn! { InteractionDisabled });
    bsn! {
        @ds::menu_item(bsn_list! { Text(label) ClassList::new("button-label") Pickable::IGNORE })
        ClassList::new(if destructive { "menu-item button-danger" } else { "menu-item" })
        @{disabled}
        on(move |event: On<Activate>, disabled: Query<Has<InteractionDisabled>>, parents: Query<&ChildOf>, menus: Query<&ds::Popup>, panes: Query<&RemoteClientTabPane>, mut commands: Commands| {
            if disabled.get(event.entity) != Ok(false) { return; }
            match action {
                RemoteClientMenuAction::BrowseRegions { endpoint, .. } | RemoteClientMenuAction::Invite{endpoint,..} => {
                    let opener = parents.iter_ancestors(event.entity)
                        .find_map(|entity| menus.get(entity).ok().map(|menu| menu.trigger));
                    if let Some(opener) = opener {
                        use crate::ui::widget::zone_members::{invitation,request_zone_directory};
                        if matches!(action,RemoteClientMenuAction::Invite{..}){
                            invitation::open(&mut commands,opener,invitation::InviteFrom::Device(endpoint,display_name.clone()));
                        }else{request_zone_directory(&mut commands,endpoint,opener);}
                    }
                }
                RemoteClientMenuAction::Rename => {
                    commands.entity(event.entity).insert(InteractionDisabled);
                    commands.trigger(load_client_dialog(endpoint_id.clone(), ClientDialog::Rename, event.entity, tab_visit(event.entity, &parents, &panes)));
                }
                RemoteClientMenuAction::Relation(RemoteClientCardActionKind::RequestAccess) => {
                    commands.trigger(OpenPermissionDialog {
                        endpoint_id: endpoint_id.clone(), request_id: None, initial_permissions: None,
                        granted_role: Some(DeviceRole::Full), granted_relation: Some(UserRelation::Friend),
                        submit_mode: PermissionDialogSubmitMode::SendAccessRequest, basics: None,
                    });
                }
                RemoteClientMenuAction::Relation(RemoteClientCardActionKind::Revoke | RemoteClientCardActionKind::Unbind) => {
                    let endpoint_id = endpoint_id.clone();
                    commands.trigger(AsyncTask::spawn(async move |ivk| {
                        ivk.revoke_access(RevokeAccessInvoke { endpoint_id }).await?;
                        Ok(CommandQueue::default())
                    }));
                }
                RemoteClientMenuAction::Relation(RemoteClientCardActionKind::Remove) => {
                    commands.trigger(OpenRelinquishInboundAccessDialog { opener: event.entity, endpoint_id: endpoint_id.clone(), display_name: display_name.clone() });
                }
                RemoteClientMenuAction::Relation(RemoteClientCardActionKind::Block) => {
                    let endpoint_id = endpoint_id.clone();
                    commands.trigger(AsyncTask::spawn(async move |ivk| {
                        ivk.block_peer(BlockPeerInvoke { endpoint_id }).await?;
                        Ok(CommandQueue::default())
                    }));
                }
                _ => {}
            }
        })
    }
}

pub(crate) fn on_open_relinquish_inbound_access_dialog(
    ev: On<OpenRelinquishInboundAccessDialog>,
    mut commands: Commands,
    parents: Query<&ChildOf>,
    menus: Query<&ui_widget::design_system::Popup>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let endpoint_id = ev.endpoint_id.clone();
    let title = i18n.t("settings-network-accessible-remove-confirm-title");
    let mut body_args = FluentArgs::new();
    body_args.set("name", ev.display_name.clone());
    let body_text = i18n.t_args("settings-network-accessible-remove-confirm-body", &body_args);
    let failure_message = i18n.t_args("settings-network-accessible-remove-failed", &body_args);
    let cancel_label = i18n.t("cancel");
    let confirm_label = i18n.t("settings-network-accessible-remove-confirm-action");

    let opener = parents
        .iter_ancestors(ev.opener)
        .find_map(|p| menus.get(p).ok().map(|menu| menu.trigger))
        .unwrap_or(ev.opener);
    commands.queue(move |world: &mut World| {
        use ui_widget::design_system as ds;
        let Some(modal) = crate::ui::popup::ordinary_modal(
            world,
            popup_layer,
            opener,
            "remove-device-access",
            title,
            Some(body_text),
        ) else {
            return;
        };
        let root = modal.root;
        world.spawn((
            ChildOf(modal.slots.footer),
            labelled_button(cancel_label, ButtonKind::Secondary, None),
            observe(move |_: On<Activate>, mut commands: Commands| commands.trigger(ds::RequestClose { source: root })),
        ));
        world.spawn((
            ChildOf(modal.slots.footer),
            labelled_button(confirm_label, ButtonKind::Destructive, None),
            observe(move |event: On<Activate>, mut commands: Commands| {
                let endpoint_id = endpoint_id.clone();
                let failure_message = failure_message.clone();
                commands.entity(event.entity).insert(InteractionDisabled);
                commands.trigger(AsyncTask::spawn(async move |ivk| {
                    let result = ivk
                        .relinquish_inbound_access(RelinquishInboundAccessInvoke { endpoint_id })
                        .await;
                    if let Err(error) = &result {
                        warn!(%error, "Unable to remove inbound device access");
                    }
                    let mut queue = CommandQueue::default();
                    queue.push(move |world: &mut World| {
                        if world.get_entity(root).is_ok() {
                            world.trigger(ds::RequestClose { source: root });
                        }
                        if result.is_err() {
                            world.trigger(ShowToast::warning(failure_message));
                        }
                    });
                    Ok(queue)
                }));
            }),
        ));
    });
}

fn on_retry_offline_client_probe_button(
    ev: On<ui_widget::TapActivate>,
    mut commands: Commands,
    buttons: Query<&RetryOfflineClientProbeButton>,
) {
    let button_entity = ev.event_target();
    if !retry_offline_client_probe_try_mark_in_flight(button_entity) {
        return;
    }
    let Ok(button) = buttons.get(button_entity) else {
        retry_offline_client_probe_clear_in_flight(button_entity);
        return;
    };
    let endpoint_id = button.endpoint_id.clone();

    commands
        .entity(button_entity)
        .insert((InteractionDisabled, RetryOfflineClientProbePending));
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let retry_result = ivk
            .retry_offline_client_probe(RetryOfflineClientProbeInvoke { endpoint_id })
            .await;
        let warning_key = match retry_result {
            Ok(result) => retry_offline_client_probe_warning_key(result.status),
            Err(error) => {
                tracing::warn!(error = %error, "Failed to retry offline client probe");
                Some("settings-network-retry-failed")
            }
        };

        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Ok(mut entity) = world.get_entity_mut(button_entity) {
                entity.remove::<RetryOfflineClientProbePending>();
                entity.remove::<InteractionDisabled>();
            }
            retry_offline_client_probe_clear_in_flight(button_entity);
            if let Some(key) = warning_key {
                let message = world.resource::<crate::i18n::I18n>().t(key);
                world.commands().trigger(ShowToast::warning(message).duration_ms(5000));
            }
        });
        Ok(cq)
    }));
}

/// 状态徽章（使用主题令牌）
pub(super) fn status_badge(
    text: String,
    text_token: ui_widget::ThemeToken,
    bg_token: ui_widget::ThemeToken,
) -> impl Bundle {
    (
        Node {
            align_items: AlignItems::Center,
            padding: UiRect::axes(Val::Px(8.0), Val::Px(2.0)),
            border_radius: BorderRadius::all(Val::Px(9999.0)),
            ..default()
        },
        ThemeBackgroundColor(bg_token),
        children![(
            Text::new(text),
            TextFont {
                font_size: bevy::text::FontSize::Px(10.0),
                weight: bevy::text::FontWeight::SEMIBOLD,
                ..default()
            },
            ThemeTextColor(text_token),
        )],
    )
}

/// 格式化 last_seen 时间戳为人类可读字符串
fn format_last_seen(i18n: &crate::i18n::I18n, ts: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let diff = now.saturating_sub(ts);
    network_last_seen_label(i18n, diff as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Resource, Default)]
    struct DialogRequests(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct OpenedClientDialogs {
        address_counts: Vec<usize>,
        nicknames: Vec<String>,
        permissions: Vec<Permissions>,
        warnings: usize,
    }

    // T2/default: real action observer -> Invoke reply -> dialog-open event.
    // This protects the click-time read, which a test of DTO mapping alone cannot cover.
    #[tokio::test]
    async fn client_dialog_open_reads_current_data_and_handles_missing_client() {
        use crate::invoke_sender::InvokeSender;
        use lianyin_share::structs::invoke::Ivk;
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.init_resource::<DialogRequests>()
            .init_resource::<OpenedClientDialogs>();
        app.add_observer(|mut ev: On<AsyncTask>, mut tasks: ResMut<DialogRequests>| {
            tasks.0.push(AsyncTask(ev.0.take()));
        });
        app.add_observer(
            |ev: On<OpenPermissionDialog>, mut opened: ResMut<OpenedClientDialogs>| {
                opened
                    .address_counts
                    .push(ev.basics.as_ref().unwrap().direct_addresses.len());
                opened.permissions.push(ev.initial_permissions.unwrap());
            },
        );
        app.add_observer(
            |ev: On<OpenReadonlyPermissionDialog>, mut opened: ResMut<OpenedClientDialogs>| {
                opened
                    .address_counts
                    .push(ev.basics.as_ref().unwrap().direct_addresses.len());
                opened.permissions.push(ev.remote_permissions);
            },
        );
        app.add_observer(
            |ev: On<OpenRemoteRenameDialog>, mut opened: ResMut<OpenedClientDialogs>| {
                opened.nicknames.push(ev.current_nickname.clone());
            },
        );
        app.add_observer(|_: On<ShowToast>, mut opened: ResMut<OpenedClientDialogs>| opened.warnings += 1);
        for (kind, missing) in [
            (ClientDialog::Configure, false),
            (ClientDialog::Readonly { inbound: true }, false),
            (ClientDialog::Rename, false),
            (ClientDialog::Configure, true),
        ] {
            let button = app.world_mut().spawn(client_dialog_action("peer-a".into(), kind)).id();
            app.world_mut().trigger(ui_widget::TapActivate { entity: button });
            app.world_mut().flush();
            app.world_mut().trigger(ui_widget::TapActivate { entity: button });
            app.world_mut().flush();
            assert_eq!(app.world().resource::<DialogRequests>().0.len(), 1);
            let mut task = app.world_mut().resource_mut::<DialogRequests>().0.pop().unwrap();
            let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
            let invocation = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            match ivk_rx.recv().await.unwrap() {
                Ivk::GetDiscoveredClients(reply) => {
                    let mut fresh = client(OutboundTrust::Bound, InboundTrust::Bound);
                    fresh.nickname = "Updated nickname".into();
                    fresh.direct_addresses.clear();
                    fresh.relationship_view.facts.effective_outbound_permissions = Permissions::LIB_READ_META;
                    fresh.relationship_view.facts.effective_remote_permissions = Some(Permissions::HW_ENUMERATE);
                    reply.send(Ok(if missing { vec![] } else { vec![fresh] })).unwrap();
                }
                _ => panic!("dialog must query current clients before opening"),
            }
            invocation.await.unwrap().unwrap().apply(app.world_mut());
            assert!(app.world().get::<InteractionDisabled>(button).is_none());
        }
        let opened = app.world().resource::<OpenedClientDialogs>();
        assert_eq!(opened.address_counts, vec![0, 0]);
        assert_eq!(opened.nicknames, vec!["Updated nickname"]);
        assert_eq!(
            opened.permissions,
            vec![Permissions::LIB_READ_META, Permissions::HW_ENUMERATE]
        );
        assert_eq!(opened.warnings, 1);
    }

    use crate::ui::view::settings::network::client_matches_tab;
    use lianyin_share::structs::identity::{
        DirectAddress, InboundTrust, PeerRelationFacts, PeerRelationViewKind, PeerRelationshipView,
    };

    #[test]
    fn remote_client_status_badge_centers_text_vertically() {
        let mut world = World::new();
        let entity = world
            .spawn(status_badge(
                "Online".to_owned(),
                tokens::COLOR_SUCCESS,
                tokens::COLOR_SUCCESS_DIM,
            ))
            .id();

        assert_eq!(
            world.get::<Node>(entity).expect("status badge node").align_items,
            AlignItems::Center
        );
    }

    fn relation_kinds_for_raw(outbound_trust: OutboundTrust, inbound_trust: InboundTrust) -> Vec<PeerRelationViewKind> {
        match (outbound_trust, inbound_trust) {
            (OutboundTrust::Blocked, _) => vec![PeerRelationViewKind::Blocked],
            (OutboundTrust::Bound, InboundTrust::Bound) => vec![PeerRelationViewKind::BoundDevice],
            (OutboundTrust::Authorized, InboundTrust::Authorized) => vec![
                PeerRelationViewKind::OutboundAuthorized,
                PeerRelationViewKind::InboundAccessible,
            ],
            (OutboundTrust::Authorized, _) => vec![PeerRelationViewKind::OutboundAuthorized],
            (OutboundTrust::Unknown, InboundTrust::Authorized) => vec![PeerRelationViewKind::InboundAccessible],
            _ => vec![PeerRelationViewKind::Unknown],
        }
    }

    fn client(outbound_trust: OutboundTrust, inbound_trust: InboundTrust) -> DiscoveredClientInfo {
        DiscoveredClientInfo {
            endpoint_id: "peer-a".to_string(),
            display_name: "Peer A".to_string(),
            nickname: String::new(),
            device_type: DeviceType::Desktop,
            is_reachable: true,
            browse_availability: Default::default(),
            outbound_trust,
            inbound_trust,
            remote_permissions: Permissions::HW_ENUMERATE,
            granted_permissions: Permissions::HW_ENUMERATE,
            granted_role: Some(DeviceRole::Player),
            granted_relation: Some(UserRelation::Friend),
            offering: None,
            last_seen_ts: 0,
            direct_addresses: Vec::new(),
            relationship_view: PeerRelationshipView {
                endpoint_id: "peer-a".to_string(),
                facts: PeerRelationFacts {
                    kinds: relation_kinds_for_raw(outbound_trust, inbound_trust),
                    ..PeerRelationFacts::default()
                },
            },
        }
    }

    fn client_with_relation_views(
        outbound_trust: OutboundTrust,
        inbound_trust: InboundTrust,
        kinds: Vec<PeerRelationViewKind>,
    ) -> DiscoveredClientInfo {
        let mut client = client(outbound_trust, inbound_trust);
        client.relationship_view = PeerRelationshipView {
            endpoint_id: client.endpoint_id.clone(),
            facts: PeerRelationFacts {
                kinds,
                ..PeerRelationFacts::default()
            },
        };
        client
    }

    fn valid_direct_address() -> DirectAddress {
        DirectAddress {
            host: "192.168.1.5".to_string(),
            port: 12121,
            manual: false,
            last_observed_at: None,
        }
    }

    fn discovery_candidate(endpoint_id: &str, device_type: Option<DeviceType>) -> DiscoveryCandidateInfo {
        DiscoveryCandidateInfo {
            endpoint_id: endpoint_id.to_string(),
            display_name: format!("candidate-{endpoint_id}"),
            device_type,
            is_reachable: true,
            last_seen_ts: 42,
        }
    }

    #[test]
    fn remote_client_candidate_unknown_device_has_no_metadata_summary() {
        let candidate = discovery_candidate("0123456789abcdef-more", None);
        let presentation = candidate_card_presentation(&candidate);

        assert_eq!(presentation.icon, RemoteClientCardIcon::GenericCandidate);
        assert_eq!(presentation.secondary, None);
        assert_eq!(presentation.reachability, None);
        assert!(!presentation.allow_rename);
        assert_eq!(presentation.status, None);
        assert_eq!(presentation.detail_device_type, None);
        assert_eq!(presentation.last_seen_ts, None);
        assert_eq!(presentation.offering, None);
        assert_eq!(
            presentation.permission_facts,
            RemoteCardPermissionFacts {
                outbound_permissions: Permissions::empty(),
                remote_permissions: Permissions::empty(),
            }
        );
        assert_eq!(presentation.granted_role, None);
        assert_eq!(presentation.granted_relation, None);
        assert!(!presentation.can_retry_offline);
    }

    #[test]
    fn remote_client_candidate_known_desktop_keeps_type_and_short_endpoint_summary() {
        let candidate = discovery_candidate("0123456789abcdef-more", Some(DeviceType::Desktop));
        let presentation = candidate_card_presentation(&candidate);

        assert_eq!(
            presentation.icon,
            RemoteClientCardIcon::CandidateDevice(DeviceType::Desktop)
        );
        assert_eq!(
            presentation.secondary,
            Some(RemoteClientCardSecondary::DeviceAndEndpoint {
                device_type: DeviceType::Desktop,
                endpoint_short: "0123456789abcdef…".to_string(),
            })
        );
    }

    #[test]
    fn remote_client_candidate_active_action_set_preserves_request_bind_and_adds_block() {
        assert_eq!(
            candidate_card_action_kinds(CommercialAccessView::Active, false),
            vec![
                RemoteClientCardActionKind::RequestAccess,
                RemoteClientCardActionKind::Bind,
                RemoteClientCardActionKind::Block,
            ]
        );
        assert_eq!(
            candidate_card_action_kinds(CommercialAccessView::Active, true),
            vec![
                RemoteClientCardActionKind::RequestAccessDisabled,
                RemoteClientCardActionKind::BindDisabled,
                RemoteClientCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn remote_client_candidate_non_active_action_set_preserves_account_gate_and_adds_block() {
        for access in [CommercialAccessView::LocalOnly, CommercialAccessView::AvailableToEnable] {
            assert_eq!(
                candidate_card_action_kinds(access, false),
                vec![
                    RemoteClientCardActionKind::OpenAccountGate,
                    RemoteClientCardActionKind::Block,
                ]
            );
        }
    }

    #[test]
    fn blocked_suppression_presentation_hides_placeholder_identity_details() {
        let mut client = client_with_relation_views(
            OutboundTrust::Blocked,
            InboundTrust::Unknown,
            vec![PeerRelationViewKind::Blocked],
        );
        client.endpoint_id = "0123456789abcdef-more".to_string();
        client.display_name = client.endpoint_id.clone();
        client.relationship_view.endpoint_id = client.endpoint_id.clone();
        client.remote_permissions = Permissions::empty();
        client.granted_permissions = Permissions::empty();
        client.granted_role = None;
        client.granted_relation = None;

        let presentation = peer_card_presentation(&client, PeerRelationViewKind::Blocked, false);

        assert_eq!(presentation.primary_name, "0123456789abcdef…");
        assert_eq!(presentation.icon, RemoteClientCardIcon::BlockedSuppression);
        assert!(presentation.blocked_suppression);
        assert!(!presentation.allow_rename);
        assert_eq!(presentation.reachability, None);
        assert_eq!(presentation.status, None);
        assert_eq!(presentation.detail_device_type, None);
        assert_eq!(presentation.last_seen_ts, None);
        assert_eq!(presentation.offering, None);
    }

    #[test]
    fn blocked_suppression_requires_exact_blocked_relationship_fact() {
        let mut client = client_with_relation_views(
            OutboundTrust::Blocked,
            InboundTrust::Unknown,
            vec![PeerRelationViewKind::Blocked, PeerRelationViewKind::Unknown],
        );
        client.display_name = client.endpoint_id.clone();
        client.remote_permissions = Permissions::empty();
        client.granted_permissions = Permissions::empty();
        client.granted_role = None;
        client.granted_relation = None;

        assert!(!peer_card_presentation(&client, PeerRelationViewKind::Blocked, false).blocked_suppression);
    }

    #[test]
    fn ordinary_blocked_peer_keeps_existing_identity_presentation() {
        let client = client_with_relation_views(
            OutboundTrust::Blocked,
            InboundTrust::Unknown,
            vec![PeerRelationViewKind::Blocked],
        );
        let presentation = peer_card_presentation(&client, PeerRelationViewKind::Blocked, false);

        assert!(!presentation.blocked_suppression);
        assert_eq!(presentation.primary_name, "Peer A");
        assert!(presentation.allow_rename);
        assert_eq!(presentation.reachability, Some(true));
    }

    #[test]
    fn remote_card_peer_presentation_preserves_nickname_status_details_permissions_and_retry() {
        let mut client = client_with_relation_views(
            OutboundTrust::Bound,
            InboundTrust::Bound,
            vec![PeerRelationViewKind::BoundDevice],
        );
        client.nickname = "Living Room".to_string();
        client.is_reachable = false;
        client.last_seen_ts = 42;
        client.direct_addresses = vec![valid_direct_address()];
        client.relationship_view.facts.effective_outbound_permissions = Permissions::HW_ENUMERATE;
        client.relationship_view.facts.effective_remote_permissions = Some(Permissions::ZONE_TRANSPORT);

        let presentation = peer_card_presentation(&client, PeerRelationViewKind::BoundDevice, true);

        assert_eq!(presentation.primary_name, "Living Room");
        assert_eq!(presentation.original_name.as_deref(), Some("Peer A"));
        assert_eq!(
            presentation.secondary,
            Some(RemoteClientCardSecondary::Endpoint("peer-a".to_string()))
        );
        assert_eq!(presentation.reachability, Some(false));
        assert_eq!(presentation.status, Some(false));
        assert_eq!(presentation.detail_device_type, Some(DeviceType::Desktop));
        assert_eq!(presentation.last_seen_ts, Some(42));
        assert_eq!(
            presentation.permission_facts,
            RemoteCardPermissionFacts {
                outbound_permissions: Permissions::HW_ENUMERATE,
                remote_permissions: Permissions::ZONE_TRANSPORT,
            }
        );
        assert_eq!(presentation.granted_role, Some(DeviceRole::Player));
        assert_eq!(presentation.granted_relation, Some(UserRelation::Friend));
        assert!(presentation.can_retry_offline);
    }

    #[test]
    fn remote_card_unknown_peer_presentation_preserves_offering_without_trusted_details() {
        let mut client = client_with_relation_views(
            OutboundTrust::Unknown,
            InboundTrust::Unknown,
            vec![PeerRelationViewKind::Unknown],
        );
        client.offering = Some(OfferingLevel::AuthRequired);

        let presentation = peer_card_presentation(&client, PeerRelationViewKind::Unknown, true);

        assert_eq!(presentation.offering, Some(OfferingLevel::AuthRequired));
        assert_eq!(presentation.status, None);
        assert_eq!(presentation.detail_device_type, None);
        assert_eq!(presentation.last_seen_ts, None);
        assert!(!presentation.can_retry_offline);
    }

    #[test]
    fn remote_client_candidate_headless_keeps_settings_icon_semantics() {
        let candidate = discovery_candidate("candidate-headless", Some(DeviceType::HeadlessService));
        let presentation = candidate_card_presentation(&candidate);

        assert_eq!(
            presentation.icon,
            RemoteClientCardIcon::CandidateDevice(DeviceType::HeadlessService)
        );
        assert_eq!(
            remote_client_card_icon_asset(&presentation.icon),
            RemoteClientCardIconAsset::Settings
        );
    }

    #[test]
    fn remote_card_action_unknown_client_can_request_access_and_bind_when_pairing_unlocked() {
        let client = client(OutboundTrust::Unknown, InboundTrust::Unknown);

        assert_eq!(
            remote_card_action_kinds(&client, false, false),
            vec![
                RemoteCardActionKind::RequestAccess,
                RemoteCardActionKind::Bind,
                RemoteCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn remote_card_action_unknown_client_request_and_bind_are_disabled_when_pairing_locked() {
        let client = client(OutboundTrust::Unknown, InboundTrust::Unknown);

        assert_eq!(
            remote_card_action_kinds(&client, true, false),
            vec![
                RemoteCardActionKind::RequestAccessDisabled,
                RemoteCardActionKind::BindDisabled,
                RemoteCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn authorized_authorized_appears_in_authorized_and_accessible_relation_views() {
        let client = client_with_relation_views(
            OutboundTrust::Unknown,
            InboundTrust::Unknown,
            vec![
                PeerRelationViewKind::OutboundAuthorized,
                PeerRelationViewKind::InboundAccessible,
            ],
        );

        assert!(client_matches_tab(&client, 1));
        assert!(client_matches_tab(&client, 2));
        assert!(!client_matches_tab(&client, 3));
        assert!(!client_matches_tab(&client, 0));
        assert!(!client_matches_tab(&client, 4));
    }

    #[test]
    fn inbound_bound_unknown_is_not_accessible_before_normalization() {
        let client = client_with_relation_views(
            OutboundTrust::Unknown,
            InboundTrust::Bound,
            vec![PeerRelationViewKind::Unknown],
        );

        assert!(!client_matches_tab(&client, 2));
        assert_eq!(
            remote_card_action_kinds(&client, false, false),
            vec![
                RemoteCardActionKind::RequestAccess,
                RemoteCardActionKind::Bind,
                RemoteCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn accessible_remove_action_is_relinquish_not_revoke_outbound() {
        let client = client_with_relation_views(
            OutboundTrust::Authorized,
            InboundTrust::Unknown,
            vec![PeerRelationViewKind::InboundAccessible],
        );

        assert_eq!(
            remove_action_invoke_kind_for_relation_view(&client.relationship_view.facts.kinds),
            RemoteCardInvokeKind::RelinquishInboundAccess
        );
    }

    #[test]
    fn blocked_client_only_shows_unblock_action() {
        let client = client_with_relation_views(
            OutboundTrust::Unknown,
            InboundTrust::Authorized,
            vec![PeerRelationViewKind::Blocked],
        );

        assert_eq!(
            remote_card_action_kinds(&client, false, false),
            vec![RemoteCardActionKind::Unblock]
        );
    }

    #[test]
    fn remote_card_presentation_matches_trust_tabs() {
        assert_eq!(
            remote_card_presentation(PeerRelationViewKind::BoundDevice),
            (true, true)
        );
        assert_eq!(
            remote_card_presentation(PeerRelationViewKind::OutboundAuthorized),
            (true, true)
        );
        assert_eq!(
            remote_card_presentation(PeerRelationViewKind::InboundAccessible),
            (true, true)
        );
        assert_eq!(remote_card_presentation(PeerRelationViewKind::Unknown), (false, false));
        assert_eq!(remote_card_presentation(PeerRelationViewKind::Blocked), (false, false));
    }

    #[test]
    fn remote_card_action_bound_client_views_permissions_unbinds_and_can_block() {
        let client = client(OutboundTrust::Bound, InboundTrust::Bound);

        assert_eq!(
            remote_card_action_kinds(&client, false, false),
            vec![
                RemoteCardActionKind::ViewReadonlyPermissions,
                RemoteCardActionKind::Unbind,
                RemoteCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn remote_card_action_accessible_client_only_views_remote_permissions_without_grant_back() {
        let mut client = client(OutboundTrust::Unknown, InboundTrust::Authorized);
        client.relationship_view.facts.effective_remote_permissions = Some(Permissions::HW_ENUMERATE);
        let actions = remote_card_action_kinds(&client, false, false);

        assert_eq!(
            actions,
            vec![
                RemoteCardActionKind::ViewReadonlyPermissions,
                RemoteCardActionKind::Remove,
                RemoteCardActionKind::Block,
            ]
        );
        assert!(!actions.contains(&RemoteCardActionKind::ConfigurePermissions));
        assert!(!actions.contains(&RemoteCardActionKind::RequestAccess));
        assert!(!actions.contains(&RemoteCardActionKind::Bind));
        assert!(!actions.contains(&RemoteCardActionKind::BindDisabled));
    }

    #[test]
    fn remote_card_action_accessible_client_reads_view_permissions_from_relationship_facts() {
        let mut client = client(OutboundTrust::Unknown, InboundTrust::Authorized);
        client.remote_permissions = Permissions::empty();
        client.relationship_view.facts.effective_remote_permissions = Some(Permissions::HW_ENUMERATE);

        let actions = remote_card_action_kinds(&client, false, false);

        assert!(actions.contains(&RemoteCardActionKind::ViewReadonlyPermissions));
        assert!(actions.contains(&RemoteCardActionKind::Remove));
        assert!(actions.contains(&RemoteCardActionKind::Block));
    }

    #[test]
    fn remote_card_permission_facts_use_relationship_view_effective_permissions() {
        let mut client = client(OutboundTrust::Authorized, InboundTrust::Authorized);
        client.granted_permissions = Permissions::HW_OCCUPY;
        client.remote_permissions = Permissions::LIB_READ_META;
        client.relationship_view.facts.effective_outbound_permissions = Permissions::HW_ENUMERATE;
        client.relationship_view.facts.effective_remote_permissions = None;

        assert_eq!(
            remote_card_permission_facts(&client),
            RemoteCardPermissionFacts {
                outbound_permissions: Permissions::HW_ENUMERATE,
                remote_permissions: Permissions::empty(),
            }
        );
    }

    #[test]
    fn remote_card_action_authorized_client_can_request_configure_revoke_and_block() {
        let client = client(OutboundTrust::Authorized, InboundTrust::Unknown);

        assert_eq!(
            remote_card_action_kinds(&client, false, false),
            vec![
                RemoteCardActionKind::RequestAccess,
                RemoteCardActionKind::ConfigurePermissions,
                RemoteCardActionKind::Revoke,
                RemoteCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn remote_card_action_authorized_client_disables_request_when_endpoint_is_locked() {
        let client = client(OutboundTrust::Authorized, InboundTrust::Unknown);

        assert_eq!(
            remote_card_action_kinds(&client, true, false),
            vec![
                RemoteCardActionKind::RequestAccessDisabled,
                RemoteCardActionKind::ConfigurePermissions,
                RemoteCardActionKind::Revoke,
                RemoteCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn authorized_authorized_with_empty_permissions_hides_request_even_when_locked() {
        let mut client = client_with_relation_views(
            OutboundTrust::Authorized,
            InboundTrust::Authorized,
            vec![
                PeerRelationViewKind::OutboundAuthorized,
                PeerRelationViewKind::InboundAccessible,
            ],
        );
        client.relationship_view.facts.effective_remote_permissions = Some(Permissions::empty());
        client.remote_permissions = Permissions::empty();
        let presentation = peer_card_presentation(&client, PeerRelationViewKind::OutboundAuthorized, false);

        assert_eq!(
            remote_card_action_kinds_for_relation_kind(
                &presentation,
                PeerRelationViewKind::OutboundAuthorized,
                true,
                &client.relationship_view.facts.kinds,
            ),
            vec![
                RemoteCardActionKind::ConfigurePermissions,
                RemoteCardActionKind::Revoke,
                RemoteCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn authorized_authorized_actions_follow_current_tab_view() {
        let mut client = client_with_relation_views(
            OutboundTrust::Authorized,
            InboundTrust::Authorized,
            vec![
                PeerRelationViewKind::OutboundAuthorized,
                PeerRelationViewKind::InboundAccessible,
            ],
        );
        client.relationship_view.facts.effective_outbound_permissions = Permissions::HW_ENUMERATE;
        client.relationship_view.facts.effective_remote_permissions = Some(Permissions::LIB_READ_META);
        client.remote_permissions = Permissions::empty();
        let authorized_presentation = peer_card_presentation(&client, PeerRelationViewKind::OutboundAuthorized, false);
        let accessible_presentation = peer_card_presentation(&client, PeerRelationViewKind::InboundAccessible, false);

        assert_eq!(
            remote_card_action_kinds_for_relation_kind(
                &authorized_presentation,
                PeerRelationViewKind::OutboundAuthorized,
                false,
                &client.relationship_view.facts.kinds,
            ),
            vec![
                RemoteCardActionKind::ConfigurePermissions,
                RemoteCardActionKind::Revoke,
                RemoteCardActionKind::Block,
            ]
        );
        assert_eq!(
            remote_card_action_kinds_for_relation_kind(
                &accessible_presentation,
                PeerRelationViewKind::InboundAccessible,
                false,
                &client.relationship_view.facts.kinds,
            ),
            vec![
                RemoteCardActionKind::ViewReadonlyPermissions,
                RemoteCardActionKind::Remove,
                RemoteCardActionKind::Block,
            ]
        );
    }

    #[test]
    fn remote_card_action_offline_bound_client_with_valid_address_can_retry_when_network_running() {
        let mut client = client(OutboundTrust::Bound, InboundTrust::Bound);
        client.is_reachable = false;
        client.direct_addresses = vec![valid_direct_address()];

        assert!(remote_card_action_kinds(&client, false, true).contains(&RemoteCardActionKind::RetryOfflineConnect));
    }

    #[test]
    fn remote_card_action_offline_accessible_client_with_valid_address_can_retry_when_network_running() {
        let mut client = client(OutboundTrust::Unknown, InboundTrust::Authorized);
        client.is_reachable = false;
        client.direct_addresses = vec![valid_direct_address()];

        assert!(remote_card_action_kinds(&client, false, true).contains(&RemoteCardActionKind::RetryOfflineConnect));
    }

    #[test]
    fn enhanced_connection_retry_offline_does_not_require_valid_stored_addresses() {
        let mut client = client(OutboundTrust::Bound, InboundTrust::Bound);
        client.is_reachable = false;
        client.direct_addresses = vec![
            DirectAddress {
                host: "   ".to_string(),
                port: 12121,
                manual: false,
                last_observed_at: None,
            },
            DirectAddress {
                host: "192.168.1.5".to_string(),
                port: 0,
                manual: false,
                last_observed_at: None,
            },
        ];

        assert!(remote_card_action_kinds(&client, false, true).contains(&RemoteCardActionKind::RetryOfflineConnect));
    }

    #[test]
    fn enhanced_connection_retry_offline_requires_unblocked_relationship_and_running_network() {
        let mut online = client(OutboundTrust::Bound, InboundTrust::Bound);
        online.direct_addresses = vec![valid_direct_address()];

        let mut blocked = client(OutboundTrust::Blocked, InboundTrust::Unknown);
        blocked.is_reachable = false;
        blocked.direct_addresses = vec![valid_direct_address()];

        let mut addressless = client(OutboundTrust::Bound, InboundTrust::Bound);
        addressless.is_reachable = false;

        assert!(
            remote_card_action_kinds(&addressless, false, true).contains(&RemoteCardActionKind::RetryOfflineConnect)
        );

        let mut network_down = client(OutboundTrust::Bound, InboundTrust::Bound);
        network_down.is_reachable = false;
        network_down.direct_addresses = vec![valid_direct_address()];

        let mut unknown = client(OutboundTrust::Unknown, InboundTrust::Unknown);
        unknown.is_reachable = false;
        unknown.direct_addresses = vec![valid_direct_address()];

        let mut outbound_authorized_only = client(OutboundTrust::Authorized, InboundTrust::Unknown);
        outbound_authorized_only.is_reachable = false;
        outbound_authorized_only.direct_addresses = vec![valid_direct_address()];

        for actions in [
            remote_card_action_kinds(&online, false, true),
            remote_card_action_kinds(&blocked, false, true),
            remote_card_action_kinds(&network_down, false, false),
            remote_card_action_kinds(&unknown, false, true),
            remote_card_action_kinds(&outbound_authorized_only, false, true),
        ] {
            assert!(!actions.contains(&RemoteCardActionKind::RetryOfflineConnect));
        }
    }

    #[test]
    fn retry_offline_client_probe_warning_key_only_warns_for_actionable_failures() {
        for status in [
            RetryOfflineClientProbeStatus::Connected,
            RetryOfflineClientProbeStatus::AlreadyReachable,
            RetryOfflineClientProbeStatus::Busy,
        ] {
            assert_eq!(retry_offline_client_probe_warning_key(status), None);
        }

        assert_eq!(
            retry_offline_client_probe_warning_key(RetryOfflineClientProbeStatus::NoUsableAddress),
            Some("settings-network-retry-no-address")
        );
        assert_eq!(
            retry_offline_client_probe_warning_key(RetryOfflineClientProbeStatus::Blocked),
            Some("settings-network-retry-blocked")
        );
        assert_eq!(
            retry_offline_client_probe_warning_key(RetryOfflineClientProbeStatus::NetworkUnavailable),
            Some("settings-network-retry-network-unavailable")
        );
    }

    #[test]
    fn retry_offline_client_probe_in_flight_gate_rejects_duplicate_entity_until_cleared() {
        let entity = Entity::from_raw_u32(62_000).expect("entity");
        retry_offline_client_probe_clear_in_flight(entity);

        assert!(retry_offline_client_probe_try_mark_in_flight(entity));
        assert!(!retry_offline_client_probe_try_mark_in_flight(entity));

        retry_offline_client_probe_clear_in_flight(entity);
        assert!(retry_offline_client_probe_try_mark_in_flight(entity));
        retry_offline_client_probe_clear_in_flight(entity);
    }
}
