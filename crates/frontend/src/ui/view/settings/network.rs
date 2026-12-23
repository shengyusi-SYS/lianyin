//! 设置页 — 网络 Tab
//!
//! 1. 本机客户端信息卡片 — 展示本机名称、PublicKey、在线状态，可编辑名称
//! 2. 网络设置 — 监听端口与桌面防火墙入口；未生效的发现策略保留实现但不展示
//! 3. 远程客户端列表 — 动态卡片，含状态徽章与设备类型

mod add_direct_dialog;
mod connection_feedback;
mod find_device_dialog;
mod pairing_actions;
mod pairing_feedback;
mod pairing_qr_dialog;
mod pairing_scan;
#[cfg(target_os = "android")]
pub(crate) use pairing_scan::copy_to_clipboard;
mod pending_request;
mod permission_dialog;
mod remote_card;
mod rename_dialog;
mod settings_card;

pub(crate) use pairing_feedback::PairingProgress;
pub(crate) use settings_card::IrohRelayStatusChanged;
pub(super) use settings_card::install_iroh_relay_status;

pub(super) fn install_pairing_feedback(app: &mut App) {
    pairing_feedback::install(app);
}

use crate::{
    lifecycle::{NetworkStatusChangedEvent, NetworkStatusResource},
    plugin::svg_icon::{ResSvgIcons, SvgIconsArc},
    ui::ui_event::{
        CommercialAuthorizationChanged, DiscoveryCandidatesChanged, LocalIdentityChanged,
        NetworkRelationshipsRefreshed, PeerIdentityChanged,
    },
};
use bevy::{
    ecs::{relationship::RelatedSpawner, spawn::SpawnWith},
    prelude::*,
    text::LineBreak,
    ui::InteractionDisabled,
    ui_widgets::{Activate, MenuAction, MenuEvent, observe},
    window::RequestRedraw,
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    commercial_authorization::{CommercialAccessView, DiscoveryCandidateInfo},
    emit::DiscoveryCandidatesChangedMsg,
    identity::{DeviceType, DirectAddress, LocalIdentityInfo, PeerRelationViewKind},
    invoke::{DiscoveredClientInfo, PendingRequestInfo},
    lifecycle::NetworkStatus,
    network_policy::NetworkPolicy,
    permission::{DeviceRole, Permissions, UserRelation},
    settings::BackendSettings,
};
use std::collections::{HashMap, HashSet};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{TapActivate, ThemeBackgroundColor, ThemeTextColor, tokens};

pub(crate) use self::pairing_actions::{connection_device_qr, device_pairing_actions};
use self::pending_request::pending_request_area;
use self::remote_card::{
    RemoteClientActionMenu, RemoteClientCardSource, RemoteClientCardView, remote_client_card_from_view,
};
use self::settings_card::{NetworkPreferencesView, network_settings_card, refresh_network_preferences};
pub(crate) use pending_request::{RefreshPendingArea, on_refresh_pending_area, sync_pending_section};

use super::{NetworkTabContentState, ReloadNetworkTab, SettingsTab};

fn update_cached_commercial_access(cached: &mut CommercialAccessView, access: CommercialAccessView) -> bool {
    if *cached == access {
        return false;
    }
    *cached = access;
    true
}

fn apply_discovery_candidate_change(
    candidates: &mut Vec<DiscoveryCandidateInfo>,
    change: DiscoveryCandidatesChangedMsg,
) {
    if !change.removed_endpoint_ids.is_empty() {
        candidates.retain(|candidate| {
            !change
                .removed_endpoint_ids
                .iter()
                .any(|endpoint_id| endpoint_id == &candidate.endpoint_id)
        });
    }
    if let Some(upserted) = change.upserted {
        candidates.retain(|candidate| candidate.endpoint_id != upserted.endpoint_id);
        candidates.push(upserted);
    }
}

// Preserve the first slot, with the last record authoritative for each endpoint.
fn normalize_clients(clients: Vec<DiscoveredClientInfo>) -> Vec<DiscoveredClientInfo> {
    let mut positions = HashMap::with_capacity(clients.len());
    let mut normalized = Vec::with_capacity(clients.len());
    for client in clients {
        let index = *positions.entry(client.endpoint_id.clone()).or_insert(normalized.len());
        if index == normalized.len() {
            normalized.push(client);
        } else {
            normalized[index] = client;
        }
    }
    normalized
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct PendingActionLocks {
    endpoints: HashMap<String, Option<pairing_feedback::PairingCard>>,
}

impl PendingActionLocks {
    pub(crate) fn from_requests(requests: &[PendingRequestInfo]) -> Self {
        let mut locks = Self::default();
        for request in requests {
            let slot = locks.endpoints.entry(request.endpoint_id.clone()).or_default();
            if let Some(pairing) = pairing_feedback::PairingCard::from_pending(request) {
                *slot = Some(pairing);
            }
        }
        locks
    }

    fn locks_endpoint(&self, endpoint_id: &str) -> bool {
        self.endpoints.contains_key(endpoint_id)
    }

    fn pairing(&self, endpoint_id: &str) -> Option<&pairing_feedback::PairingCard> {
        self.endpoints.get(endpoint_id)?.as_ref()
    }
}

const DEFAULT_DEVICE_TAB: usize = 0;
const STRANGER_DEVICE_TAB: usize = 3;

pub(super) fn tab_relation_kind(index: usize) -> Option<PeerRelationViewKind> {
    match index {
        0 => Some(PeerRelationViewKind::BoundDevice),
        1 => Some(PeerRelationViewKind::OutboundAuthorized),
        2 => Some(PeerRelationViewKind::InboundAccessible),
        3 => Some(PeerRelationViewKind::Unknown),
        4 => Some(PeerRelationViewKind::Blocked),
        _ => None,
    }
}

fn client_has_relation_kind(client: &DiscoveredClientInfo, kind: PeerRelationViewKind) -> bool {
    client.relationship_view.facts.kinds.contains(&kind)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RemoteClientProjectionMode {
    Ready,
    Loading,
    ErrorOnly,
    ErrorWithCandidates,
}

fn unique_candidates<'a>(
    candidates: &'a [DiscoveryCandidateInfo],
    clients: &'a [DiscoveredClientInfo],
) -> impl Iterator<Item = &'a DiscoveryCandidateInfo> {
    let mut seen: HashSet<_> = clients.iter().map(|client| client.endpoint_id.as_str()).collect();
    candidates
        .iter()
        .filter(move |candidate| seen.insert(candidate.endpoint_id.as_str()))
}

fn candidate_only(
    candidates: &[DiscoveryCandidateInfo],
    clients: &[DiscoveredClientInfo],
) -> Vec<DiscoveryCandidateInfo> {
    let mut visible: Vec<_> = unique_candidates(candidates, clients).cloned().collect();
    visible.sort_by(|left, right| {
        left.display_name
            .cmp(&right.display_name)
            .then_with(|| left.endpoint_id.cmp(&right.endpoint_id))
    });
    visible
}

fn remote_client_tab_counts(clients: &[DiscoveredClientInfo], candidates: &[DiscoveryCandidateInfo]) -> [usize; 5] {
    let mut counts = [0; 5];
    for client in clients {
        for (index, count) in counts.iter_mut().enumerate() {
            if client_matches_tab(client, index) {
                *count += 1;
            }
        }
    }
    if !candidates.is_empty() {
        counts[STRANGER_DEVICE_TAB] += unique_candidates(candidates, clients).count();
    }
    counts
}

fn remote_client_projection_mode(
    content_state: NetworkTabContentState,
    active_index: usize,
    has_candidate_only: bool,
) -> RemoteClientProjectionMode {
    match content_state {
        NetworkTabContentState::Loading => RemoteClientProjectionMode::Loading,
        NetworkTabContentState::Error if active_index == STRANGER_DEVICE_TAB && has_candidate_only => {
            RemoteClientProjectionMode::ErrorWithCandidates
        }
        NetworkTabContentState::Error => RemoteClientProjectionMode::ErrorOnly,
        _ => RemoteClientProjectionMode::Ready,
    }
}

fn apply_complete_client_snapshot(
    content_state: &mut NetworkTabContentState,
    clients: &mut Vec<DiscoveredClientInfo>,
    snapshot: Vec<DiscoveredClientInfo>,
) {
    *clients = normalize_clients(snapshot);
    *content_state = NetworkTabContentState::Ready;
}

fn clients_for_tab(clients: &[DiscoveredClientInfo], index: usize) -> Vec<DiscoveredClientInfo> {
    let mut visible: Vec<_> = clients
        .iter()
        .filter(|client| client_matches_tab(client, index))
        .cloned()
        .collect();
    // Use the card's primary label, with a unique tie-breaker. Reachability and
    // discovery timestamps must not move cards during routine status updates.
    fn name(client: &DiscoveredClientInfo) -> &str {
        if client.nickname.is_empty() {
            &client.display_name
        } else {
            &client.nickname
        }
    }
    visible.sort_by(|left, right| {
        name(left)
            .cmp(name(right))
            .then_with(|| left.endpoint_id.cmp(&right.endpoint_id))
    });
    visible
}

fn remote_list_cards(
    clients: &[DiscoveredClientInfo],
    candidates: &[DiscoveryCandidateInfo],
    commercial_access: CommercialAccessView,
    active_index: usize,
    pending_action_locks: &PendingActionLocks,
    network_running: bool,
    content_state: NetworkTabContentState,
    i18n: &crate::i18n::I18n,
) -> (Vec<RemoteClientCardView>, RemoteClientProjectionMode) {
    if content_state == NetworkTabContentState::Loading {
        return (Vec::new(), RemoteClientProjectionMode::Loading);
    }
    let Some(relation_kind) = tab_relation_kind(active_index) else {
        return (Vec::new(), RemoteClientProjectionMode::Ready);
    };
    let filtered_clients = clients_for_tab(clients, active_index);

    let filtered_candidates = if active_index == STRANGER_DEVICE_TAB {
        candidate_only(candidates, clients)
    } else {
        Vec::new()
    };
    let projection_mode = remote_client_projection_mode(content_state, active_index, !filtered_candidates.is_empty());
    let cards = filtered_clients
        .into_iter()
        .map(|client| RemoteClientCardSource::Peer { client, relation_kind })
        .chain(
            filtered_candidates
                .into_iter()
                .map(|candidate| RemoteClientCardSource::Candidate {
                    candidate,
                    commercial_access,
                }),
        )
        .map(|source| {
            let endpoint_id = match &source {
                RemoteClientCardSource::Peer { client, .. } => &client.endpoint_id,
                RemoteClientCardSource::Candidate { candidate, .. } => &candidate.endpoint_id,
            };
            let lock = pending_action_locks.endpoints.get(endpoint_id);
            let locked = lock.is_some();
            let pairing = lock.is_some_and(Option::is_some);
            RemoteClientCardView::new(source, locked, network_running, i18n).with_pairing(pairing)
        })
        .collect::<Vec<_>>();
    (cards, projection_mode)
}

pub(super) fn sync_remote_client_list(
    commands: &mut Commands,
    list_entity: Entity,
    clients: &[DiscoveredClientInfo],
    candidates: &[DiscoveryCandidateInfo],
    commercial_access: CommercialAccessView,
    active_index: usize,
    pending_action_locks: &PendingActionLocks,
    network_running: bool,
    content_state: NetworkTabContentState,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    let (cards, projection_mode) = remote_list_cards(
        clients,
        candidates,
        commercial_access,
        active_index,
        pending_action_locks,
        network_running,
        content_state,
        &i18n,
    );
    let show_empty = projection_mode == RemoteClientProjectionMode::Ready && cards.is_empty();
    let loading = projection_mode == RemoteClientProjectionMode::Loading;
    let show_error = matches!(
        projection_mode,
        RemoteClientProjectionMode::ErrorOnly | RemoteClientProjectionMode::ErrorWithCandidates
    );
    commands.queue(move |world: &mut World| {
        let Some(list) = world.get::<RemoteClientList>(list_entity) else {
            return;
        };
        let activation_only = list.onboarding && commercial_access != CommercialAccessView::Active;
        let empty = empty_client_state(active_index, activation_only, network_running);
        let mut target = None;
        let mut shown = None;
        if let Some(panes) = world.get::<Children>(list_entity) {
            for pane in panes.iter() {
                if let Some(tab) = world.get::<RemoteClientTabPane>(pane) {
                    if tab.index == active_index {
                        target = Some(pane);
                    }
                    if world
                        .get::<Node>(pane)
                        .is_some_and(|node| node.display != Display::None)
                    {
                        shown = Some(pane);
                    }
                }
            }
        }
        let pane = target.unwrap_or_else(|| {
            world
                .spawn((remote_client_tab_pane(active_index), ChildOf(list_entity)))
                .id()
        });
        let mut changed = shown != Some(pane);
        if let Some(shown) = shown.filter(|shown| *shown != pane) {
            if let Some(menu) = world
                .get_resource::<ds::OpenOverlays>()
                .and_then(ds::OpenOverlays::top)
                .filter(|owner| world.get::<RemoteClientActionMenu>(*owner).is_some())
                .filter(|owner| {
                    std::iter::successors(Some(*owner), |entity| {
                        world.get::<ChildOf>(*entity).map(ChildOf::parent)
                    })
                    .any(|entity| entity == shown)
                })
            {
                world.trigger(MenuEvent {
                    source: menu,
                    action: MenuAction::CloseAll,
                });
            }
            let focus_target = remote_client_tab_button(world, list_entity, active_index).unwrap_or(list_entity);
            ui_widget::focus::set_display(world, shown, Display::None, focus_target);
            if let Some(mut tab) = world.get_mut::<RemoteClientTabPane>(shown) {
                tab.visit += 1;
            }
        }
        // Resolve against the actual tree at CQ application time: two events in
        // one batch must not both compare against an obsolete rendered snapshot.
        let previous = world.get::<Children>(pane).map(|c| c.to_vec()).unwrap_or_default();
        let mut existing = previous
            .iter()
            .filter_map(|entity| {
                world
                    .get::<RemoteClientCardView>(*entity)
                    .map(|view| (view.key(), *entity))
            })
            .collect::<HashMap<_, _>>();
        let mut ordered = Vec::with_capacity(cards.len() + 1);
        for (show, kind) in [
            (loading, RemoteListPlaceholder::Loading),
            (show_error, RemoteListPlaceholder::Error),
            (show_empty, empty),
        ] {
            if show {
                let entity = previous
                    .iter()
                    .copied()
                    .find(|entity| world.get::<RemoteListPlaceholder>(*entity) == Some(&kind))
                    .unwrap_or_else(|| match kind {
                        RemoteListPlaceholder::Loading => world.spawn(client_loading_placeholder(&i18n)).id(),
                        RemoteListPlaceholder::Error => world.spawn(client_load_error_placeholder(i18n.clone())).id(),
                        state => world.spawn(empty_client_placeholder(state, &i18n)).id(),
                    });
                ordered.push(entity);
            }
        }
        for view in cards {
            let view = view.with_activation_only(activation_only);
            let entity = if let Some(entity) = existing.remove(&view.key()) {
                if world.get::<RemoteClientCardView>(entity) != Some(&view) {
                    let focus_target =
                        remote_client_tab_button(world, list_entity, active_index).unwrap_or(list_entity);
                    changed |= remote_card::patch_remote_client_card(world, entity, view, &icons, &i18n, focus_target);
                }
                entity
            } else {
                world
                    .spawn(remote_client_card_from_view(view, icons.clone(), i18n.clone()))
                    .id()
            };
            ordered.push(entity);
        }
        let retained = ordered.iter().copied().collect::<HashSet<_>>();
        for entity in &previous {
            if !retained.contains(entity) {
                let focus_target = remote_client_tab_button(world, list_entity, active_index).unwrap_or(list_entity);
                if ui_widget::focus::contains_focus(world, *entity) {
                    ui_widget::focus::leave_subtree(world, *entity, focus_target);
                }
                world.despawn(*entity);
            }
        }
        if previous != ordered {
            world.entity_mut(pane).replace_children(&ordered);
            changed = true;
        }
        if shown != Some(pane) {
            ui_widget::focus::set_display(world, pane, Display::Flex, pane);
        }
        if changed && let Some(mut redraw) = world.get_resource_mut::<Messages<RequestRedraw>>() {
            redraw.write(RequestRedraw);
        }
    });
}

#[derive(Component)]
struct RemoteClientTabPane {
    index: usize,
    visit: u64,
}

fn remote_client_tab_pane(index: usize) -> impl Bundle {
    (
        RemoteClientTabPane { index, visit: 0 },
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(6.0),
            min_width: Val::ZERO,
            width: Val::Percent(100.0),
            ..default()
        },
    )
}

fn remote_client_tab_button(world: &World, list: Entity, index: usize) -> Option<Entity> {
    let panel = world.get::<ChildOf>(list)?.parent();
    let bar = world
        .get::<Children>(panel)?
        .iter()
        .find(|entity| world.get::<TrustLevelTabBar>(*entity).is_some())?;
    world.get::<Children>(bar)?.iter().find(|entity| {
        world
            .get::<ui_widget::TabButton>(*entity)
            .is_some_and(|button| button.index == index)
    })
}

fn remote_client_menu_trigger(world: &mut World, card: Entity) -> Option<Entity> {
    crate::ui::catalog_refresh::descendants(world, card)
        .into_iter()
        .find_map(|entity| {
            world.get::<RemoteClientActionMenu>(entity)?;
            world.get::<ds::Popup>(entity).map(|popup| popup.trigger)
        })
}

#[derive(Component, PartialEq, Eq, Clone, Copy)]
enum RemoteListPlaceholder {
    Loading,
    Error,
    Empty(usize),
    NoActivationHelper,
}

fn network_running_from_status(status: Option<&NetworkStatusResource>) -> bool {
    status.is_some_and(|status| matches!(&status.status, NetworkStatus::Running { .. }))
}

pub(super) fn network_running_from_world(world: &World) -> bool {
    network_running_from_status(world.get_resource::<NetworkStatusResource>())
}

// Re-exports for settings.rs
pub(crate) use self::add_direct_dialog::on_open_add_direct_dialog;
pub(super) use self::find_device_dialog::install_find_device_dialog;
#[cfg(test)]
pub(super) use self::find_device_dialog::submit_scan_fixture;
pub(crate) use self::pairing_qr_dialog::on_open_pairing_qr_dialog;
pub(crate) use self::permission_dialog::{on_open_permission_dialog, on_open_readonly_permission_dialog};
pub(crate) use self::remote_card::on_open_relinquish_inbound_access_dialog;
pub(crate) use self::rename_dialog::{on_open_remote_rename_dialog, on_open_rename_dialog};
pub(crate) use self::settings_card::on_open_listen_port_dialog;

// ─── Components ─────────────────────────────────────────────────────────────

/// 远程客户端列表容器
#[derive(Component, Default)]
pub(super) struct RemoteClientList {
    onboarding: bool,
}

#[derive(Component)]
pub(crate) struct RemoteClientsRegion;

#[derive(Resource, Debug, Default)]
pub(crate) struct ActiveRemoteClientsHost {
    owner: Option<Entity>,
    generation: u64,
}

#[derive(Component, Debug, Clone, Copy)]
pub(crate) struct RemoteClientsHostOwner {
    pub(crate) generation: u64,
}

impl ActiveRemoteClientsHost {
    pub(crate) fn try_activate(&mut self, owner: Entity) -> Option<u64> {
        if self.owner.is_some() {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        self.owner = Some(owner);
        Some(self.generation)
    }

    pub(crate) fn deactivate(&mut self, owner: Entity, generation: u64) -> bool {
        if !self.matches(owner, generation) {
            return false;
        }
        self.owner = None;
        true
    }

    pub(crate) fn active(&self) -> Option<(Entity, u64)> {
        self.owner.map(|owner| (owner, self.generation))
    }

    pub(crate) fn deactivate_owner(&mut self, owner: Entity) -> bool {
        if self.owner != Some(owner) {
            return false;
        }
        self.owner = None;
        true
    }

    pub(crate) fn matches(&self, owner: Entity, generation: u64) -> bool {
        self.active() == Some((owner, generation))
    }
}

pub(crate) fn deactivate_remote_clients_host(world: &mut World, owner: Entity) {
    let generation = world
        .get::<RemoteClientsHostOwner>(owner)
        .map(|marker| marker.generation);
    let released = if let Some(mut active) = world.get_resource_mut::<ActiveRemoteClientsHost>() {
        if let Some(generation) = generation {
            active.deactivate(owner, generation)
        } else {
            active.deactivate_owner(owner)
        }
    } else {
        false
    };
    if let Ok(mut owner_entity) = world.get_entity_mut(owner) {
        owner_entity.remove::<RemoteClientsHostOwner>();
    }
    if released && matches!(world.get_resource::<SettingsTab>(), Some(SettingsTab::Network)) {
        world.commands().trigger(ReloadNetworkTab { preserve_ready: false });
    }
}

pub(crate) fn cleanup_stale_remote_clients_host(
    mut active: ResMut<ActiveRemoteClientsHost>,
    owners: Query<&RemoteClientsHostOwner>,
    tab: Option<Res<SettingsTab>>,
    mut commands: Commands,
) {
    let Some((owner, _)) = active.active() else {
        return;
    };
    if !owners
        .get(owner)
        .is_ok_and(|marker| active.matches(owner, marker.generation))
    {
        active.deactivate_owner(owner);
        if matches!(tab.as_deref(), Some(SettingsTab::Network)) {
            commands.trigger(ReloadNetworkTab { preserve_ready: false });
        }
    }
}
/// 远程客户端卡片（存储 endpoint_id）
#[derive(Component)]
pub(super) struct RemoteClientCard;
/// 本机显示名称文本
#[derive(Component)]
pub(crate) struct LocalClientDisplayName;

/// 信任级别 Tab 栏标记
#[derive(Component)]
pub(crate) struct TrustLevelTabBar;

/// 缓存发现的客户端数据
#[derive(Component)]
pub(crate) struct CachedClientsData(Vec<DiscoveredClientInfo>);

#[derive(Component)]
pub(super) struct CachedDiscoveryCandidates(Vec<DiscoveryCandidateInfo>);

#[derive(Component)]
pub(super) struct CachedCommercialAccess(CommercialAccessView);

/// 后端 pending 快照派生出的设备操作锁。
#[derive(Component)]
pub(crate) struct CachedPendingActionLocks(pub(crate) PendingActionLocks);

// ─── Events ─────────────────────────────────────────────────────────────────

/// 打开修改名称弹窗
#[derive(Event)]
pub(super) struct OpenRenameDialog;

/// 打开远程客户端备注名弹窗
#[derive(Event)]
pub(super) struct OpenRemoteRenameDialog {
    pub endpoint_id: String,
    pub original_name: String,
    pub current_nickname: String,
}

/// 打开监听端口修改弹窗
#[derive(Event)]
pub(super) struct OpenListenPortDialog {
    pub current_port: Option<u16>,
}

#[derive(Clone)]
pub(super) struct PermissionDialogDeviceBasics {
    pub collaboration: bool,
    pub endpoint_id: String,
    pub display_name: String,
    pub device_type: DeviceType,
    pub is_reachable: bool,
    pub direct_addresses: Vec<DirectAddress>,
}

/// 打开权限配置弹窗
#[derive(Event)]
pub(super) struct OpenPermissionDialog {
    pub endpoint_id: String,
    pub request_id: Option<uuid::Uuid>,
    pub initial_permissions: Option<Permissions>,
    pub granted_role: Option<DeviceRole>,
    pub granted_relation: Option<UserRelation>,
    pub submit_mode: PermissionDialogSubmitMode,
    pub basics: Option<PermissionDialogDeviceBasics>,
}

/// 打开“移除/停止访问并请求撤权”确认弹窗
#[derive(Event)]
pub(super) struct OpenRelinquishInboundAccessDialog {
    pub opener: Entity,
    pub endpoint_id: String,
    pub display_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PermissionDialogSubmitMode {
    SendAccessRequest,
    UpdatePermissions,
    ApproveAccessRequest,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PermissionDialogTab {
    Collaboration,
    Basics,
    Permissions,
}

#[derive(Component)]
pub(super) struct PermissionDialogActiveTab(pub PermissionDialogTab);

#[derive(Component)]
pub(super) struct PermissionDialogBodyContent;

/// 打开只读权限查看弹窗（展示对方授予我们的权限）
#[derive(Event)]
pub(super) struct OpenReadonlyPermissionDialog {
    pub inbound: bool,
    pub remote_permissions: Permissions,
    pub display_name: String,
    pub basics: Option<PermissionDialogDeviceBasics>,
}

/// 打开手动添加设备弹窗
#[derive(Event)]
pub(super) struct OpenAddDirectDialog;

#[derive(Event, Default)]
pub(super) struct OpenAddDeviceDialog {
    pub(super) opener: Option<Entity>,
    pub(super) onboarding: bool,
    #[cfg(any(target_os = "android", target_os = "ios"))]
    pub(super) scan_immediately: bool,
}

#[derive(Component)]
pub(crate) struct PairingLocalDeviceId(Option<String>);

#[derive(Event)]
pub(super) struct OpenPairingQrDialog {
    local_id: String,
}

/// 待处理请求区域容器
#[derive(Component)]
pub(super) struct PendingRequestArea;

// ── 权限弹窗状态组件 ──

/// 权限弹窗的选中设备角色
#[derive(Component)]
struct SelectedRole(DeviceRole);
/// 权限弹窗的选中用户关系
#[derive(Component)]
struct SelectedRelation(UserRelation);
/// 权限预览容器标记
#[derive(Component)]
struct PermissionPreviewContainer;
/// 权限弹窗的 endpoint_id 标记
#[derive(Component)]
struct PermissionDialogTarget(String);

/// Custom 模式下的自定义权限状态
#[derive(Component)]
struct CustomPermissions(Permissions);

/// 权限 Toggle Switch 标记
#[derive(Component)]
struct PermToggleSwitch;

/// Custom toggle 摘要文本标记
#[derive(Component)]
struct CustomToggleSummary;

/// 可发现开关标记
#[derive(Component)]
struct DiscoverableSwitch;

/// 信任级别 Tab 索引过滤：判断客户端是否属于给定 Tab
pub(super) fn client_matches_tab(c: &DiscoveredClientInfo, index: usize) -> bool {
    tab_relation_kind(index).is_some_and(|kind| client_has_relation_kind(c, kind))
}

// ─── Network Tab ────────────────────────────────────────────────────────────

/// The current host owns both the selected group and the last confirmed request list.
pub(crate) struct DeviceListState {
    pub(crate) active_tab: usize,
    pub(crate) pending: Option<Vec<PendingRequestInfo>>,
}

#[derive(Component)]
pub(super) struct ConfirmedPendingRequests(Vec<PendingRequestInfo>);

impl DeviceListState {
    pub(crate) fn for_guide_reload(
        world: &mut World,
        owner: Entity,
        result: Option<anyhow::Result<Vec<PendingRequestInfo>>>,
        access: CommercialAccessView,
    ) -> Self {
        let initial_tab = if access == CommercialAccessView::Active {
            DEFAULT_DEVICE_TAB
        } else {
            STRANGER_DEVICE_TAB
        };
        let belongs_to_owner = |world: &World, entity| {
            std::iter::successors(Some(entity), |id| world.get::<ChildOf>(*id).map(ChildOf::parent))
                .any(|id| id == owner)
        };
        let active_tab = world
            .query_filtered::<(Entity, &ui_widget::TabBar), With<TrustLevelTabBar>>()
            .iter(world)
            .find(|(entity, _)| belongs_to_owner(world, *entity))
            .map_or(initial_tab, |(_, tabs)| tabs.active_index);
        let pending = result
            .and_then(|result| {
                result
                    .inspect_err(|error| warn!(%error, "Device pending requests unavailable"))
                    .ok()
            })
            .or_else(|| {
                world
                    .query::<(Entity, &ConfirmedPendingRequests)>()
                    .iter(world)
                    .find(|(entity, _)| belongs_to_owner(world, *entity))
                    .map(|(_, last)| last.0.clone())
            });
        Self { active_tab, pending }
    }
}

#[cfg(test)]
pub(crate) fn network_tab_content(
    local_identity: Option<LocalIdentityInfo>,
    clients: Vec<DiscoveredClientInfo>,
    candidates: Vec<DiscoveryCandidateInfo>,
    commercial_access: CommercialAccessView,
    list_state: DeviceListState,
    policy: NetworkPolicy,
    backend_settings: BackendSettings,
    authority_snapshot: uuid::Uuid,
    network_running: bool,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    network_surface(
        local_identity,
        NetworkTabContentState::Ready,
        normalize_clients(clients),
        candidates,
        commercial_access,
        list_state,
        Some(NetworkPreferencesView::new(&policy, &backend_settings)),
        authority_snapshot,
        network_running,
        icons,
        i18n,
    )
}

pub(super) fn mount_network_surface(world: &mut World, owner: Entity, icons: SvgIconsArc) {
    if world.get::<Children>(owner).is_some_and(|children| {
        children
            .iter()
            .any(|child| world.get::<PairingLocalDeviceId>(child).is_some())
    }) {
        return;
    }
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let running = network_running_from_world(world);
    if let Ok(mut owner) = world.get_entity_mut(owner) {
        owner.despawn_children().with_children(|children| {
            let surface = children
                .spawn(network_surface(
                    None,
                    NetworkTabContentState::Loading,
                    Vec::new(),
                    Vec::new(),
                    CommercialAccessView::LocalOnly,
                    DeviceListState {
                        active_tab: DEFAULT_DEVICE_TAB,
                        pending: None,
                    },
                    None,
                    uuid::Uuid::nil(),
                    running,
                    icons,
                    i18n,
                ))
                .id();
            children.spawn(ui_widget::scrollbar(surface));
        });
    }
}

#[derive(Component)]
struct NetworkPreferencesSlot;

fn network_surface(
    local_identity: Option<LocalIdentityInfo>,
    content_state: NetworkTabContentState,
    clients: Vec<DiscoveredClientInfo>,
    candidates: Vec<DiscoveryCandidateInfo>,
    commercial_access: CommercialAccessView,
    list_state: DeviceListState,
    preferences: Option<NetworkPreferencesView>,
    authority_snapshot: uuid::Uuid,
    network_running: bool,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let tab_counts =
        (content_state == NetworkTabContentState::Ready).then(|| remote_client_tab_counts(&clients, &candidates));
    let i18n_section = i18n;
    let local_id = local_identity.as_ref().map(|info| info.public_key.clone());
    (
        Name::new("settings_network"),
        bevy_flair::prelude::ClassList::new("ly-network-page"),
        crate::ui::layout::ShellScrollEnd(32.0),
        PairingLocalDeviceId(local_id.clone()),
        Node {
            flex_direction: FlexDirection::Column,
            width: Val::Percent(100.0),
            height: Val::Percent(100.0),
            min_width: Val::Px(0.0),
            overflow: Overflow {
                y: OverflowAxis::Scroll,
                x: OverflowAxis::Hidden,
                ..default()
            },
            ..default()
        },
        ui_widget::EnhancedScroll,
        ScrollPosition(Vec2::ZERO),
        children![(
            Name::new("network_columns"),
            bevy_flair::prelude::ClassList::new("ly-network-columns"),
            Node {
                width: Val::Percent(100.0),
                align_self: AlignSelf::Center,
                align_items: AlignItems::Start,
                flex_shrink: 0.0,
                row_gap: Val::Px(20.0),
                ..default()
            },
            crate::ui::viewport::WidthLayout(|node, size| {
                let wide = size >= crate::ui::viewport::ViewportSize::Wide;
                node.display = if wide { Display::Grid } else { Display::Flex };
                node.flex_direction = FlexDirection::Column;
                if wide && node.grid_template_columns.is_empty() {
                    node.grid_template_columns = vec![
                        GridTrack::flex(1.35),
                        GridTrack::minmax(MinTrackSizingFunction::Px(320.0), MaxTrackSizingFunction::Fraction(1.0)),
                    ];
                }
            }),
            Children::spawn(SpawnWith(move |columns: &mut RelatedSpawner<ChildOf>| {
                columns.spawn((
                    network_page_column(),
                    bevy_flair::prelude::ClassList::new("ly-network-remote-column"),
                    children![
                        remote_clients_heading(icons.clone(), i18n_section.clone()),
                        remote_clients_region(
                            false,
                            content_state,
                            clients,
                            candidates,
                            commercial_access,
                            list_state,
                            network_running,
                            tab_counts,
                            icons.clone(),
                            i18n_section.clone(),
                        ),
                    ],
                ));
                columns.spawn((
                    Name::new("network_local_column"),
                    network_page_column(),
                    bevy_flair::prelude::ClassList::new("ly-network-local-column"),
                    Children::spawn(SpawnWith(move |local: &mut RelatedSpawner<ChildOf>| {
                        let (local_name, local_id_short) = match local_identity {
                            Some(info) => {
                                let mut short_id = info.public_key;
                                if short_id.len() > 16 {
                                    short_id.truncate(16);
                                    short_id.push('…');
                                }
                                (info.display_name, short_id)
                            }
                            None => (
                                i18n_section.t("settings-network-local-device"),
                                i18n_section.t("settings-network-unknown"),
                            ),
                        };
                        local.spawn(network_local_section(
                            i18n_section.t("settings-network-section-local"),
                            local_client_card(
                                local_name,
                                local_id_short,
                                local_id,
                                network_running,
                                icons.clone(),
                                i18n_section.clone(),
                            ),
                        ));
                        let mut slot = local.spawn((
                            NetworkPreferencesSlot,
                            Node {
                                display: if preferences.is_some() {
                                    Display::Flex
                                } else {
                                    Display::None
                                },
                                ..network_page_column()
                            },
                        ));
                        if let Some(view) = preferences {
                            slot.with_child(network_local_section(
                                i18n_section.t("settings-network-section-settings"),
                                network_settings_card(view, authority_snapshot, icons, i18n_section),
                            ));
                        }
                    })),
                ));
            })),
        )],
    )
}

/// Apply the remote snapshot without replacing the local settings or the device tabs.
pub(super) fn patch_network_clients(
    world: &mut World,
    owner: Entity,
    clients: &[DiscoveredClientInfo],
    candidates: &[DiscoveryCandidateInfo],
    access: CommercialAccessView,
    result: Option<anyhow::Result<Vec<PendingRequestInfo>>>,
    content_state: NetworkTabContentState,
    running: bool,
    icons: &SvgIconsArc,
    i18n: &crate::i18n::I18n,
) -> bool {
    let descendants = crate::ui::catalog_refresh::descendants(world, owner);
    let find =
        |predicate: fn(&World, Entity) -> bool| descendants.iter().copied().find(|&entity| predicate(world, entity));
    let Some(region) = find(|world, entity| world.get::<RemoteClientsRegion>(entity).is_some()) else {
        return false;
    };
    let Some(cache) = find(|world, entity| world.get::<CachedClientsData>(entity).is_some()) else {
        return false;
    };
    let Some(list) = find(|world, entity| world.get::<RemoteClientList>(entity).is_some()) else {
        return false;
    };
    let Some(bar) = find(|world, entity| world.get::<TrustLevelTabBar>(entity).is_some()) else {
        return false;
    };
    let pending = find(|world, entity| world.get::<PendingRequestArea>(entity).is_some());
    let clients = normalize_clients(clients.to_vec());
    let counts = remote_client_tab_counts(&clients, candidates);
    if let Some(mut state) = world.get_mut::<NetworkTabContentState>(region) {
        state.set_if_neq(content_state);
    }
    // A stale or failed read must not replay old rows over a newer notification.
    let locks = match result {
        Some(Ok(requests)) => {
            let locks = PendingActionLocks::from_requests(&requests);
            if let Some(mut cached) = world.get_mut::<CachedPendingActionLocks>(cache)
                && cached.0 != locks
            {
                cached.0 = locks.clone();
            }
            if let Some(area) = pending {
                pending_request::apply_pending_rows(world, area, requests, icons.clone(), i18n.clone());
            }
            locks
        }
        other => {
            if let Some(Err(error)) = other {
                warn!(%error, "Device pending requests unavailable");
                if let Some(area) = pending {
                    pending_request::set_pending_read_failed(world, area, i18n);
                }
            }
            world
                .get::<CachedPendingActionLocks>(cache)
                .map(|locks| locks.0.clone())
                .unwrap_or_default()
        }
    };
    let active_tab = world
        .get::<ui_widget::TabBar>(bar)
        .map_or(DEFAULT_DEVICE_TAB, |tabs| tabs.active_index);
    sync_remote_client_list(
        &mut world.commands(),
        list,
        &clients,
        candidates,
        access,
        active_tab,
        &locks,
        running,
        content_state,
        icons.clone(),
        i18n.clone(),
    );
    world.entity_mut(cache).insert((
        CachedClientsData(clients),
        CachedDiscoveryCandidates(candidates.to_vec()),
        CachedCommercialAccess(access),
    ));
    sync_local_activation(world, region);
    for child in descendants {
        let Some(button) = world.get::<ui_widget::TabButton>(child) else {
            continue;
        };
        if button.index >= counts.len() || world.get::<ChildOf>(child).is_none_or(|parent| parent.parent() != bar) {
            continue;
        }
        let label = if content_state == NetworkTabContentState::Ready {
            network_tab_label(i18n, button.index, counts[button.index])
        } else {
            i18n.t(TAB_LABEL_KEYS[button.index])
        };
        let text = world
            .get::<Children>(child)
            .and_then(|children| children.iter().find(|entity| world.get::<Text>(*entity).is_some()));
        if let Some(mut text) = text.and_then(|entity| world.get_mut::<Text>(entity)) {
            text.set_if_neq(Text::new(label));
        }
    }
    true
}

pub(super) fn patch_network_local(
    world: &mut World,
    owner: Entity,
    local: Option<&LocalIdentityInfo>,
    policy: &NetworkPolicy,
    settings: Option<&BackendSettings>,
    token: uuid::Uuid,
    icons: &SvgIconsArc,
    i18n: &crate::i18n::I18n,
) {
    let descendants = crate::ui::catalog_refresh::descendants(world, owner);
    let find =
        |predicate: fn(&World, Entity) -> bool| descendants.iter().copied().find(|&entity| predicate(world, entity));
    let Some(page) = find(|world, entity| world.get::<PairingLocalDeviceId>(entity).is_some()) else {
        return;
    };
    let running = network_running_from_world(world);
    let local_card = find(|world, entity| world.get::<NetworkLocalDeviceCard>(entity).is_some());
    let local_name = find(|world, entity| world.get::<LocalClientDisplayName>(entity).is_some());
    let card = find(|world, entity| world.get::<NetworkPreferencesView>(entity).is_some());
    let slot = find(|world, entity| world.get::<NetworkPreferencesSlot>(entity).is_some());
    if let Some(local) = local {
        if world.get::<PairingLocalDeviceId>(page).and_then(|id| id.0.as_deref()) != Some(&local.public_key) {
            if let Some(card) = local_card {
                let short = if local.public_key.len() > 16 {
                    format!("{}…", &local.public_key[..16])
                } else {
                    local.public_key.clone()
                };
                world.entity_mut(card).despawn_children().insert(local_client_card(
                    local.display_name.clone(),
                    short,
                    Some(local.public_key.clone()),
                    running,
                    icons.clone(),
                    i18n.clone(),
                ));
            }
            world
                .entity_mut(page)
                .insert(PairingLocalDeviceId(Some(local.public_key.clone())));
        } else if let Some(mut text) = local_name.and_then(|entity| world.get_mut::<Text>(entity)) {
            text.set_if_neq(Text::new(local.display_name.clone()));
        }
    }
    let preferences = settings.map(|settings| NetworkPreferencesView::new(policy, settings));
    match (card, preferences) {
        (Some(card), Some(view)) => refresh_network_preferences(world, card, view, token),
        (Some(_), None) => {}
        (None, view) => {
            let Some(slot) = slot else {
                return;
            };
            if let Some(view) = view {
                world
                    .entity_mut(slot)
                    .despawn_children()
                    .with_child(network_local_section(
                        i18n.t("settings-network-section-settings"),
                        network_settings_card(view, token, icons.clone(), i18n.clone()),
                    ));
            } else if world.get::<Children>(slot).is_none_or(Children::is_empty) {
                world.entity_mut(slot).with_child(network_local_section(
                    i18n.t("settings-network-section-settings"),
                    crate::ui::widget::setting_row::settings_row(
                        i18n.t("settings-network-preferences-load-failed"),
                        "",
                        (
                            ds::labelled_button(
                                i18n.t("settings-network-clients-load-retry"),
                                ButtonKind::Secondary,
                                None,
                            ),
                            observe(|_: On<TapActivate>, mut commands: Commands| {
                                commands.trigger(ReloadNetworkTab { preserve_ready: true });
                            }),
                        ),
                        false,
                    ),
                ));
            }
            ui_widget::focus::set_display(world, slot, Display::Flex, page);
        }
    }
}

#[derive(Component)]
struct NetworkLocalDeviceCard;

fn network_page_column() -> Node {
    Node {
        flex_direction: FlexDirection::Column,
        width: Val::Percent(100.0),
        min_width: Val::ZERO,
        row_gap: Val::Px(20.0),
        ..default()
    }
}

#[allow(clippy::too_many_arguments)]
fn remote_clients_region(
    onboarding: bool,
    content_state: NetworkTabContentState,
    clients: Vec<DiscoveredClientInfo>,
    candidates: Vec<DiscoveryCandidateInfo>,
    commercial_access: CommercialAccessView,
    list_state: DeviceListState,
    network_running: bool,
    tab_counts: Option<[usize; 5]>,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    (
        RemoteClientsRegion,
        bevy_flair::prelude::ClassList::new(if onboarding {
            "ly-network-clients ly-network-clients-guide"
        } else {
            "ly-network-clients"
        }),
        content_state,
        Name::new("remote_clients_region"),
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(12.0),
            min_width: Val::ZERO,
            width: Val::Percent(100.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
            let active_tab = list_state.active_tab;
            let activation_only = onboarding && commercial_access != CommercialAccessView::Active;
            let pending_action_locks =
                PendingActionLocks::from_requests(list_state.pending.as_deref().unwrap_or_default());
            let awaiting_pending = list_state.pending.is_none();
            if !onboarding {
                s.spawn(local_activation_entry(
                    &i18n,
                    false,
                    content_state == NetworkTabContentState::Ready && commercial_access != CommercialAccessView::Active,
                ));
            }
            let mut pending = s.spawn(pending_request_area(
                list_state.pending,
                awaiting_pending && content_state != NetworkTabContentState::Loading,
                onboarding,
                icons.clone(),
                i18n.clone(),
            ));
            if awaiting_pending {
                pending.remove::<ConfirmedPendingRequests>();
            }

            if !onboarding {
                s.spawn(local_activation_entry(&i18n, true, false));
            }
            let tab_labels = std::array::from_fn::<_, 5, _>(|index| {
                tab_counts.map_or_else(
                    || i18n.t(TAB_LABEL_KEYS[index]),
                    |counts| network_tab_label(&i18n, index, counts[index]),
                )
            });
            let label_refs = tab_labels.iter().map(String::as_str).collect::<Vec<_>>();
            let (cards, mode) = remote_list_cards(
                &clients,
                &candidates,
                commercial_access,
                active_tab,
                &pending_action_locks,
                network_running,
                content_state,
                &i18n,
            );
            s.spawn((
                CachedClientsData(clients),
                CachedDiscoveryCandidates(candidates),
                CachedCommercialAccess(commercial_access),
                CachedPendingActionLocks(pending_action_locks),
            ));

            if onboarding {
                s.spawn((
                    Text::new(i18n.t("post-guide-device-list")),
                    ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                    ThemeTextColor(tokens::TEXT_MUTED),
                ));
            }
            s.spawn((
                Name::new("connection_device_list_panel"),
                bevy_flair::prelude::ClassList::new("ly-network-device-list"),
                Node::default(),
                children![
                    (
                        TrustLevelTabBar,
                        bevy_flair::prelude::ClassList::new("ly-network-device-tabs"),
                        ui_widget::compact_tab_bar(&label_refs, active_tab),
                    ),
                    (
                        RemoteClientList { onboarding },
                        Node {
                            flex_direction: FlexDirection::Column,
                            row_gap: Val::Px(6.0),
                            min_width: Val::ZERO,
                            width: Val::Percent(100.0),
                            ..default()
                        },
                        children![(
                            remote_client_tab_pane(active_tab),
                            Children::spawn(SpawnWith(move |content: &mut RelatedSpawner<ChildOf>| {
                                if mode == RemoteClientProjectionMode::Loading {
                                    content.spawn(client_loading_placeholder(&i18n));
                                } else if mode != RemoteClientProjectionMode::Ready {
                                    content.spawn(client_load_error_placeholder(i18n.clone()));
                                } else if cards.is_empty() {
                                    content.spawn(empty_client_placeholder(
                                        empty_client_state(active_tab, activation_only, network_running),
                                        &i18n,
                                    ));
                                }
                                for card in cards {
                                    let card = card.with_activation_only(activation_only);
                                    content.spawn(remote_client_card_from_view(card, icons.clone(), i18n.clone()));
                                }
                            })),
                        )],
                    ),
                ],
            ));
        })),
    )
}

pub(crate) fn onboarding_remote_clients_region(
    clients: Vec<DiscoveredClientInfo>,
    candidates: Vec<DiscoveryCandidateInfo>,
    commercial_access: CommercialAccessView,
    list_state: DeviceListState,
    network_running: bool,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let clients = normalize_clients(clients);
    let tab_counts = remote_client_tab_counts(&clients, &candidates);
    remote_clients_region(
        true,
        NetworkTabContentState::Ready,
        clients,
        candidates,
        commercial_access,
        list_state,
        network_running,
        Some(tab_counts),
        icons,
        i18n,
    )
}

pub(crate) fn onboarding_remote_clients_error_region(
    candidates: Vec<DiscoveryCandidateInfo>,
    commercial_access: CommercialAccessView,
    list_state: DeviceListState,
    network_running: bool,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    remote_clients_region(
        true,
        NetworkTabContentState::Error,
        Vec::new(),
        candidates,
        commercial_access,
        list_state,
        network_running,
        None,
        icons,
        i18n,
    )
}

pub(crate) fn apply_onboarding_pending_request_snapshot(
    world: &mut World,
    pending: Option<Vec<PendingRequestInfo>>,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    let pending_area = world
        .query_filtered::<Entity, With<PendingRequestArea>>()
        .single(world)
        .ok();
    if let Some(area) = pending_area {
        if let Some(pending) = pending {
            pending_request::apply_pending_request_snapshot(world, area, pending, icons, i18n);
        } else {
            pending_request::set_pending_read_failed(world, area, &i18n);
        }
    }
}

pub(crate) fn onboarding_pending_retry_loading(world: &mut World) {
    if let Ok(area) = world.query_filtered::<Entity, With<PendingRequestArea>>().single(world) {
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        pending_request::set_pending_retry_loading(world, area, &i18n, true);
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// 本机客户端卡片
// ═══════════════════════════════════════════════════════════════════════════

fn network_local_section(label: String, content: impl Bundle) -> impl Bundle {
    (
        Node {
            flex_direction: FlexDirection::Column,
            flex_shrink: 0.0,
            row_gap: Val::Px(10.0),
            ..default()
        },
        children![
            (
                Node {
                    align_items: AlignItems::Center,
                    ..default()
                },
                bevy_flair::prelude::ClassList::new("ly-network-local-heading"),
                children![super::preference_heading(label)],
            ),
            content,
        ],
    )
}

#[derive(Component)]
pub(crate) struct LocalNetworkBadge;

fn local_network_status_key(running: bool) -> &'static str {
    if running {
        "settings-network-online"
    } else {
        "settings-network-offline"
    }
}

fn local_client_card(
    display_name: String,
    id_short: String,
    local_id: Option<String>,
    network_running: bool,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let qr_label = i18n.t("settings-network-device-qr-title");
    let qr_available = local_id.is_some();
    (
        NetworkLocalDeviceCard,
        bevy_flair::prelude::ClassList::new("ly-network-local-card"),
        Node {
            width: Val::Percent(100.0),
            min_width: Val::ZERO,
            align_items: AlignItems::Center,
            column_gap: Val::Px(12.0),
            padding: UiRect::axes(Val::Px(16.0), Val::Px(12.0)),
            border_radius: BorderRadius::all(Val::Px(12.0)),
            ..default()
        },
        ThemeBackgroundColor(tokens::BG_CARD),
        children![
            (
                bevy_flair::prelude::ClassList::new("ly-network-local-icon"),
                Node {
                    width: Val::Px(36.0),
                    height: Val::Px(36.0),
                    flex_shrink: 0.0,
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::Center,
                    border_radius: BorderRadius::all(Val::Px(8.0)),
                    ..default()
                },
                ThemeBackgroundColor(tokens::SURFACE_SOFT),
                children![(
                    icons.monitor(),
                    Node {
                        width: Val::Px(18.0),
                        height: Val::Px(18.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED)
                )],
            ),
            (
                Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: Val::ZERO,
                    min_width: Val::ZERO,
                    ..default()
                },
                children![
                    (
                        LocalClientDisplayName,
                        Text::new(display_name),
                        TextLayout::linebreak(LineBreak::WordOrCharacter),
                        Node {
                            min_width: Val::ZERO,
                            overflow: Overflow::clip(),
                            ..default()
                        },
                        ui_widget::ui_text_font(15.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                        bevy::text::LineHeight::RelativeToFont(1.45),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ),
                    (
                        Node {
                            align_items: AlignItems::Center,
                            flex_wrap: FlexWrap::Wrap,
                            column_gap: Val::Px(8.0),
                            row_gap: Val::Px(4.0),
                            ..default()
                        },
                        children![
                            (
                                Text::new(id_short),
                                ui_widget::ui_text_font(12.0),
                                ThemeTextColor(tokens::TEXT_MUTED)
                            ),
                            (
                                LocalNetworkBadge,
                                remote_card::status_badge(
                                    i18n.t(local_network_status_key(network_running)),
                                    tokens::TEXT_SECONDARY,
                                    tokens::SURFACE_SOFT
                                )
                            ),
                        ],
                    ),
                ],
            ),
            (
                bevy_flair::prelude::ClassList::new("ly-network-local-actions"),
                Node {
                    flex_shrink: 0.0,
                    align_items: AlignItems::Center,
                    column_gap: Val::Px(2.0),
                    ..default()
                },
                Children::spawn(SpawnWith(move |actions: &mut ChildSpawner| {
                    actions.spawn((
                        ds::icon_button_root(i18n.t("rename-dialog-local-title"), ButtonKind::Ghost),
                        Node::default(),
                        children![ds::button_icon(icons.pencil())],
                        observe(|_: On<TapActivate>, mut commands: Commands| {
                            commands.trigger(OpenRenameDialog);
                        }),
                    ));
                    let mut qr = actions.spawn((
                        ds::icon_button_root(qr_label.clone(), ButtonKind::Ghost),
                        Node::default(),
                        children![ds::button_icon(icons.qr_code())],
                        ui_widget::Tooltip::new(qr_label),
                        observe(move |_: On<Activate>, mut commands: Commands| {
                            if let Some(local_id) = &local_id {
                                commands.trigger(OpenPairingQrDialog {
                                    local_id: local_id.clone(),
                                });
                            }
                        }),
                    ));
                    if !qr_available {
                        qr.insert(InteractionDisabled);
                    }
                })),
            ),
        ],
    )
}

// ═══════════════════════════════════════════════════════════════════════════
// 远程客户端标题 + 空占位
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Component)]
struct LocalActivationEntry {
    secondary: bool,
}

fn local_activation_entry(i18n: &crate::i18n::I18n, secondary: bool, visible: bool) -> impl Bundle {
    (
        LocalActivationEntry { secondary },
        Node {
            display: if visible { Display::Flex } else { Display::None },
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            flex_wrap: FlexWrap::Wrap,
            row_gap: px(6),
            column_gap: px(8),
            min_width: Val::ZERO,
            ..default()
        },
        children![
            (
                Text::new(i18n.t("settings-network-activation-note")),
                ui_widget::ui_text_font(13.0),
                ThemeTextColor(tokens::TEXT_MUTED),
            ),
            (
                ds::labelled_button(
                    i18n.t("settings-network-activate-now"),
                    if secondary {
                        ButtonKind::Ghost
                    } else {
                        ButtonKind::Primary
                    },
                    None,
                ),
                observe(|_: On<Activate>, mut commands: Commands| {
                    commands.trigger(super::OpenSettingsCategory(super::SettingsTab::Account));
                }),
            ),
        ],
    )
}

fn sync_local_activation(world: &mut World, region: Entity) {
    let Some(children) = world.get::<Children>(region) else {
        return;
    };
    let Some(access) = children
        .iter()
        .find_map(|child| world.get::<CachedCommercialAccess>(child))
    else {
        return;
    };
    let visible = (access.0 != CommercialAccessView::Active
        && world.get::<NetworkTabContentState>(region) != Some(&NetworkTabContentState::Loading))
    .then(|| crate::ui::assisted_activation::local_activation_entry(world))
    .flatten()
    .map(|kind| matches!(kind, ButtonKind::Ghost));
    let entries = children
        .iter()
        .filter_map(|child| {
            let entry = world.get::<LocalActivationEntry>(child)?;
            Some((child, visible == Some(entry.secondary)))
        })
        .collect::<Vec<_>>();
    for (child, show) in entries {
        ui_widget::focus::set_display(world, child, if show { Display::Flex } else { Display::None }, region);
    }
}

fn remote_clients_heading(icons: SvgIconsArc, i18n: crate::i18n::I18n) -> impl Bundle {
    (
        Name::new("remote-clients-heading"),
        bevy_flair::prelude::ClassList::new("ly-network-remote-heading"),
        Node {
            flex_wrap: FlexWrap::Wrap,
            row_gap: Val::Px(6.0),
            column_gap: Val::Px(8.0),
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            ..default()
        },
        children![
            super::preference_heading(i18n.t("settings-network-remote-clients")),
            device_pairing_actions(icons, i18n, None),
        ],
    )
}

fn empty_group_key(index: usize) -> &'static str {
    [
        "settings-network-empty-bound",
        "settings-network-empty-trusted",
        "settings-network-empty-accessible",
        "settings-network-empty-stranger",
        "settings-network-empty-blocked",
    ]
    .get(index)
    .copied()
    .unwrap_or("settings-network-no-remote")
}

fn client_loading_placeholder(i18n: &crate::i18n::I18n) -> impl Bundle {
    (
        RemoteListPlaceholder::Loading,
        Text::new(i18n.t("loading")),
        ui_widget::ui_text_font(13.0),
        ThemeTextColor(tokens::TEXT_MUTED),
    )
}

fn empty_client_state(index: usize, activation_only: bool, network_running: bool) -> RemoteListPlaceholder {
    if activation_only && network_running && index == STRANGER_DEVICE_TAB {
        RemoteListPlaceholder::NoActivationHelper
    } else {
        RemoteListPlaceholder::Empty(index)
    }
}

fn empty_client_placeholder(state: RemoteListPlaceholder, i18n: &crate::i18n::I18n) -> impl Bundle {
    let key = match state {
        RemoteListPlaceholder::NoActivationHelper => "post-guide-assist-empty",
        RemoteListPlaceholder::Empty(index) => empty_group_key(index),
        _ => "settings-network-no-remote",
    };
    (
        state,
        Node {
            min_height: Val::Px(52.0),
            align_items: AlignItems::Center,
            padding: UiRect::axes(Val::Px(12.0), Val::Px(8.0)),
            ..default()
        },
        children![(
            Text::new(i18n.t(key)),
            ui_widget::ui_text_font(13.0),
            ThemeTextColor(tokens::TEXT_MUTED),
        )],
    )
}

fn client_load_error_placeholder(i18n: crate::i18n::I18n) -> impl Bundle {
    (
        RemoteListPlaceholder::Error,
        Node {
            flex_wrap: FlexWrap::Wrap,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            padding: UiRect::axes(Val::Px(12.0), Val::Px(10.0)),
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(12.0),
            ..default()
        },
        children![
            (
                Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    min_width: Val::ZERO,
                    ..default()
                },
                children![
                    (
                        Text::new(i18n.t("settings-network-clients-load-failed-title")),
                        ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ),
                    (
                        Text::new(i18n.t("settings-network-clients-load-failed-desc")),
                        ui_widget::ui_text_font(13.0),
                        ThemeTextColor(tokens::TEXT_MUTED),
                    ),
                ],
            ),
            (
                ds::labelled_button(
                    i18n.t("settings-network-clients-load-retry"),
                    ButtonKind::Secondary,
                    None
                ),
                observe(|_: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(ReloadNetworkTab { preserve_ready: true });
                }),
            ),
        ],
    )
}

// ═══════════════════════════════════════════════════════════════════════════
// 事件处理
// ═══════════════════════════════════════════════════════════════════════════

#[derive(bevy::ecs::system::SystemParam)]
pub(crate) struct RemoteClientQueries<'w, 's> {
    list: Query<'w, 's, Entity, With<RemoteClientList>>,
    clients: Query<'w, 's, &'static mut CachedClientsData>,
    candidates: Query<'w, 's, &'static mut CachedDiscoveryCandidates>,
    access: Query<'w, 's, &'static mut CachedCommercialAccess>,
    locks: Query<'w, 's, &'static CachedPendingActionLocks>,
    tabs: Query<'w, 's, (Entity, &'static ui_widget::TabBar), With<TrustLevelTabBar>>,
    state: Query<'w, 's, &'static mut NetworkTabContentState, With<RemoteClientsRegion>>,
    status: Option<Res<'w, NetworkStatusResource>>,
}

impl RemoteClientQueries<'_, '_> {
    fn running(&self) -> bool {
        network_running_from_status(self.status.as_deref())
    }

    fn refresh(&self, commands: &mut Commands, icons: &SvgIconsArc, i18n: &crate::i18n::I18n, running: bool) {
        let (Ok(clients), Ok(candidates)) = (self.clients.single(), self.candidates.single()) else {
            return;
        };
        self.project(commands, icons, i18n, running, &clients.0, &candidates.0);
    }

    fn project(
        &self,
        commands: &mut Commands,
        icons: &SvgIconsArc,
        i18n: &crate::i18n::I18n,
        running: bool,
        clients: &[DiscoveredClientInfo],
        candidates: &[DiscoveryCandidateInfo],
    ) {
        let (Ok(list), Ok(access)) = (self.list.single(), self.access.single()) else {
            return;
        };
        let active = self
            .tabs
            .single()
            .map_or(DEFAULT_DEVICE_TAB, |(_, tab)| tab.active_index);
        let empty = PendingActionLocks::default();
        let locks = self.locks.single().map_or(&empty, |locks| &locks.0);
        sync_remote_client_list(
            commands,
            list,
            clients,
            candidates,
            access.0,
            active,
            locks,
            running,
            self.state.single().copied().unwrap_or(NetworkTabContentState::Error),
            icons.clone(),
            i18n.clone(),
        );
    }

    fn refresh_membership(
        &self,
        commands: &mut Commands,
        icons: &SvgIconsArc,
        i18n: &crate::i18n::I18n,
        buttons: &Query<(&ui_widget::TabButton, &Children, &ChildOf)>,
        text: &mut Query<&mut Text>,
    ) {
        let (Ok(clients), Ok(candidates)) = (self.clients.single(), self.candidates.single()) else {
            return;
        };
        self.project(commands, icons, i18n, self.running(), &clients.0, &candidates.0);
        if self
            .state
            .single()
            .is_ok_and(|state| *state == NetworkTabContentState::Ready)
        {
            update_tab_counts(&clients.0, &candidates.0, &self.tabs, buttons, text, i18n);
        }
    }
}

pub(crate) fn on_discovery_candidates_changed_settings(
    event: On<DiscoveryCandidatesChanged>,
    mut commands: Commands,
    mut devices: RemoteClientQueries,
    tab_buttons: Query<(&ui_widget::TabButton, &Children, &ChildOf)>,
    mut text_query: Query<&mut Text>,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    let Ok(mut candidates) = devices.candidates.single_mut() else {
        return;
    };
    apply_discovery_candidate_change(&mut candidates.0, event.0.clone());
    devices.refresh_membership(&mut commands, &icons.icons, &i18n, &tab_buttons, &mut text_query);
}

pub(crate) fn on_commercial_authorization_changed_settings_network(
    event: On<CommercialAuthorizationChanged>,
    regions: Query<Entity, With<RemoteClientsRegion>>,
    mut commands: Commands,
    mut devices: RemoteClientQueries,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    let Ok(mut access) = devices.access.single_mut() else {
        return;
    };
    if update_cached_commercial_access(&mut access.0, event.0.access) {
        for region in &regions {
            commands.queue(move |world: &mut World| sync_local_activation(world, region));
        }
        devices.refresh(&mut commands, &icons.icons, &i18n, devices.running());
    }
}

pub(crate) fn on_network_relationships_refreshed_settings(
    ev: On<NetworkRelationshipsRefreshed>,
    mut commands: Commands,
    mut devices: RemoteClientQueries,
    tab_buttons: Query<(&ui_widget::TabButton, &Children, &ChildOf)>,
    mut text_query: Query<&mut Text>,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    mut refreshes: Query<&mut super::NetworkTabRefreshState, With<super::SettingsTabContent>>,
) {
    if !ev.read.is_current() {
        return;
    }
    for mut refresh in &mut refreshes {
        refresh.token = uuid::Uuid::now_v7();
        refresh.confirmed_clients = Some((ev.clients.clone(), ev.read.clone()));
    }
    let (Ok(mut data), Ok(mut state), Ok(_)) = (
        devices.clients.single_mut(),
        devices.state.single_mut(),
        devices.tabs.single(),
    ) else {
        commands.trigger(ReloadNetworkTab { preserve_ready: true });
        return;
    };
    if *state == NetworkTabContentState::Loading {
        commands.trigger(ReloadNetworkTab { preserve_ready: true });
        return;
    }
    apply_complete_client_snapshot(&mut state, &mut data.0, ev.clients.to_vec());
    if devices.list.single().is_err() {
        commands.trigger(ReloadNetworkTab { preserve_ready: true });
        return;
    }
    if devices.candidates.single().is_err() || devices.access.single().is_err() {
        return;
    }
    devices.refresh_membership(&mut commands, &icons.icons, &i18n, &tab_buttons, &mut text_query);

    for mut refresh in &mut refreshes {
        refresh.confirmed_clients = None;
    }

    if ev.refresh_pending {
        commands.trigger(pending_request::RefreshPendingArea);
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Tab 计数更新辅助
// ═══════════════════════════════════════════════════════════════════════════

const TAB_LABEL_KEYS: [&str; 5] = [
    "settings-network-tab-bound",
    "settings-network-tab-trusted",
    "settings-network-tab-accessible",
    "settings-network-tab-stranger",
    "settings-network-tab-blocked",
];

/// 更新信任级别 Tab 栏的各标签计数
fn update_tab_counts(
    clients: &[DiscoveredClientInfo],
    candidates: &[DiscoveryCandidateInfo],
    tab_bar_query: &Query<(Entity, &ui_widget::TabBar), With<TrustLevelTabBar>>,
    tab_buttons: &Query<(&ui_widget::TabButton, &Children, &ChildOf)>,
    text_query: &mut Query<&mut Text>,
    i18n: &crate::i18n::I18n,
) {
    let Ok((bar_entity, _)) = tab_bar_query.single() else {
        return;
    };

    // 计算各 Tab 计数
    let counts = remote_client_tab_counts(clients, candidates);

    // 遍历 TabBar 的子 TabButton，更新其 Text 子节点
    for (btn, btn_children, child_of) in tab_buttons.iter() {
        if child_of.parent() != bar_entity || btn.index >= 5 {
            continue;
        }
        for child in btn_children.iter() {
            if let Ok(mut text) = text_query.get_mut(child) {
                let new_label = network_tab_label(i18n, btn.index, counts[btn.index]);
                if **text != new_label {
                    **text = new_label;
                }
            }
        }
    }
}

pub(super) fn network_role_label(i18n: &crate::i18n::I18n, role: DeviceRole) -> String {
    match role {
        DeviceRole::Full => i18n.t("settings-network-role-full"),
        DeviceRole::Library => i18n.t("settings-network-role-library"),
        DeviceRole::Player => i18n.t("settings-network-role-player"),
    }
}

pub(super) fn network_relation_label(i18n: &crate::i18n::I18n, relation: UserRelation) -> String {
    match relation {
        UserRelation::Family => i18n.t("settings-network-relation-family"),
        UserRelation::Friend => i18n.t("settings-network-relation-friend"),
        UserRelation::Guest => i18n.t("settings-network-relation-guest"),
        UserRelation::Custom => i18n.t("settings-network-relation-custom"),
    }
}

pub(super) fn network_device_type_label(
    i18n: &crate::i18n::I18n,
    device_type: lianyin_share::structs::identity::DeviceType,
) -> String {
    match device_type {
        lianyin_share::structs::identity::DeviceType::Desktop => i18n.t("settings-network-device-desktop"),
        lianyin_share::structs::identity::DeviceType::Mobile => i18n.t("settings-network-device-mobile"),
        lianyin_share::structs::identity::DeviceType::HeadlessService => i18n.t("settings-network-device-service"),
    }
}

pub(super) fn network_tab_label(i18n: &crate::i18n::I18n, index: usize, count: usize) -> String {
    if count == 0 {
        return i18n.t(TAB_LABEL_KEYS[index]);
    }
    let mut args = FluentArgs::new();
    args.set("label", i18n.t(TAB_LABEL_KEYS[index]));
    args.set("count", count);
    i18n.t_args("settings-network-tab-count", &args)
}

pub(super) fn network_elapsed_label(i18n: &crate::i18n::I18n, elapsed_secs: u64) -> String {
    let mut args = FluentArgs::new();
    if elapsed_secs < 60 {
        args.set("count", elapsed_secs);
        i18n.t_args("settings-network-elapsed-seconds", &args)
    } else if elapsed_secs < 3600 {
        args.set("count", elapsed_secs / 60);
        i18n.t_args("settings-network-elapsed-minutes", &args)
    } else {
        args.set("count", elapsed_secs / 3600);
        i18n.t_args("settings-network-elapsed-hours", &args)
    }
}

pub(super) fn network_last_seen_label(i18n: &crate::i18n::I18n, diff: i64) -> String {
    if diff < 60 {
        i18n.t("settings-network-last-seen-just-now")
    } else if diff < 3600 {
        let mut args = FluentArgs::new();
        args.set("count", diff / 60);
        i18n.t_args("settings-network-last-seen-minutes", &args)
    } else if diff < 86400 {
        let mut args = FluentArgs::new();
        args.set("count", diff / 3600);
        i18n.t_args("settings-network-last-seen-hours", &args)
    } else {
        let mut args = FluentArgs::new();
        args.set("count", diff / 86400);
        i18n.t_args("settings-network-last-seen-days", &args)
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// 对端名称变更
// ═══════════════════════════════════════════════════════════════════════════

/// 对端设备名变更时更新缓存和卡片
pub(crate) fn on_peer_identity_changed_settings(
    ev: On<PeerIdentityChanged>,
    mut commands: Commands,
    mut devices: RemoteClientQueries,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    if !devices
        .state
        .single()
        .is_ok_and(|state| *state == NetworkTabContentState::Ready)
    {
        return;
    }
    let Ok(mut data) = devices.clients.single_mut() else {
        return;
    };
    let Some(index) = data.0.iter().position(|client| client.endpoint_id == ev.endpoint_id) else {
        return;
    };
    let client = &data.0[index];
    if client.display_name == ev.display_name && client.device_type == ev.device_type {
        return;
    }
    let client = &mut data.0[index];
    client.display_name.clone_from(&ev.display_name);
    client.device_type.clone_from(&ev.device_type);
    devices.refresh(&mut commands, &icons.icons, &i18n, devices.running());
}

pub(crate) fn on_local_identity_changed_settings(
    ev: On<LocalIdentityChanged>,
    mut commands: Commands,
    local_name_text: Query<Entity, With<LocalClientDisplayName>>,
    tab_res: Option<Res<SettingsTab>>,
) {
    let Some(tab) = tab_res else { return };
    if *tab != SettingsTab::Network {
        return;
    }

    for entity in local_name_text.iter() {
        commands.entity(entity).insert(Text::new(ev.info.display_name.clone()));
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// 信任级别 Tab 切换
// ═══════════════════════════════════════════════════════════════════════════

/// Show the selected group using the latest client projection.
pub(super) fn on_trust_tab_changed(
    ev: On<ui_widget::TabChanged>,
    mut commands: Commands,
    devices: RemoteClientQueries,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    if devices
        .tabs
        .single()
        .is_ok_and(|(entity, bar)| entity == ev.tab_bar_entity && bar.active_index == ev.index)
    {
        devices.refresh(&mut commands, &icons.icons, &i18n, devices.running());
    }
}

pub(crate) fn on_network_status_changed_settings(
    ev: On<NetworkStatusChangedEvent>,
    mut commands: Commands,
    local_badge: Query<&Children, With<LocalNetworkBadge>>,
    mut labels: Query<&mut Text>,
    devices: RemoteClientQueries,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    let network_running = matches!(&ev.status, NetworkStatus::Running { .. });
    let status = ev.status.clone();
    commands.queue(move |world: &mut World| settings_card::render_port(world, Some(&status)));
    for children in &local_badge {
        for child in children {
            if let Ok(mut label) = labels.get_mut(*child) {
                label.set_if_neq(Text::new(i18n.t(local_network_status_key(network_running))));
            }
        }
    }
    devices.refresh(&mut commands, &icons.icons, &i18n, network_running);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::invoke::PendingRequestKind;
    use lianyin_share::structs::{
        commercial_authorization::{CommercialAccessView, DiscoveryCandidateInfo},
        emit::DiscoveryCandidatesChangedMsg,
        identity::{
            DeviceType, InboundTrust, OfferingLevel, OutboundTrust, PeerRelationFacts, PeerRelationViewKind,
            PeerRelationshipView,
        },
        permission::Permissions,
    };

    pub(super) fn discovered_client(endpoint_id: &str, kinds: Vec<PeerRelationViewKind>) -> DiscoveredClientInfo {
        DiscoveredClientInfo {
            endpoint_id: endpoint_id.to_string(),
            display_name: endpoint_id.to_string(),
            nickname: String::new(),
            device_type: DeviceType::Desktop,
            is_reachable: true,
            browse_availability: Default::default(),
            outbound_trust: OutboundTrust::Unknown,
            inbound_trust: InboundTrust::Unknown,
            remote_permissions: Permissions::empty(),
            granted_permissions: Permissions::empty(),
            granted_role: None,
            granted_relation: None,
            offering: Some(OfferingLevel::AuthRequired),
            last_seen_ts: 0,
            direct_addresses: Vec::new(),
            relationship_view: PeerRelationshipView {
                endpoint_id: endpoint_id.to_string(),
                facts: PeerRelationFacts {
                    kinds,
                    effective_outbound_permissions: Permissions::empty(),
                    effective_remote_permissions: None,
                    trust_epoch: 0,
                    grant_epoch: 0,
                    remote_permission_epoch: None,
                    relationship_epoch: 0,
                },
            },
        }
    }

    fn pending_request(endpoint_id: &str, kind: PendingRequestKind) -> PendingRequestInfo {
        PendingRequestInfo {
            request_id: uuid::Uuid::nil(),
            endpoint_id: endpoint_id.to_string(),
            counterparty_display: lianyin_share::structs::invoke::PendingCounterpartyDisplay::Resolving,
            message: None,
            elapsed_secs: 0,
            kind,
        }
    }

    // T2: production settings content and network controls through actual UI layout.
    #[test]
    fn network_content_fits_a_narrow_settings_viewport() {
        use crate::plugin::svg_icon::Icons;
        let mut app = crate::router_setup::test_support::normal_ui_layout_app_with_widgets();
        app.world_mut()
            .resource_mut::<Assets<Font>>()
            .insert(
                bevy::asset::AssetId::default(),
                Font::from_bytes(
                    include_bytes!(concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/assets/fonts/NotoSansCJKsc-Regular.otf"
                    ))
                    .to_vec(),
                ),
            )
            .unwrap();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        let i18n = crate::i18n::build_i18n("zh-CN");
        let camera = app
            .world_mut()
            .query_filtered::<Entity, With<Camera>>()
            .single(app.world())
            .unwrap();
        let viewport = app
            .world_mut()
            .spawn((
                Node {
                    width: Val::Px(280.0),
                    height: Val::Px(700.0),
                    overflow: Overflow::clip(),
                    ..default()
                },
                UiTargetCamera(camera),
            ))
            .id();
        let content = app
            .world_mut()
            .spawn((super::super::settings_content_node(), ChildOf(viewport)))
            .id();
        let network = app
            .world_mut()
            .spawn((
                network_tab_content(
                    None,
                    vec![discovered_client("local-peer", vec![PeerRelationViewKind::BoundDevice])],
                    vec![],
                    CommercialAccessView::Active,
                    DeviceListState {
                        active_tab: 0,
                        pending: Some(vec![]),
                    },
                    NetworkPolicy::default(),
                    BackendSettings::default(),
                    uuid::Uuid::nil(),
                    true,
                    icons,
                    i18n,
                ),
                ChildOf(content),
            ))
            .id();
        app.finish();
        app.cleanup();
        app.update();
        app.update();
        for entity in [content, network] {
            let size = app.world().get::<ComputedNode>(entity).unwrap().size();
            assert!(size.x > 0.0 && size.x <= 280.0, "settings content overflowed: {size}");
        }
        let network_node = app.world().get::<ComputedNode>(network).unwrap();
        let network_transform = app.world().get::<UiGlobalTransform>(network).unwrap();
        let right = network_transform.translation.x + network_node.size().x * 0.5;
        for child in app.world().get::<Children>(network).unwrap().iter() {
            let node = app.world().get::<ComputedNode>(child).unwrap();
            let transform = app.world().get::<UiGlobalTransform>(child).unwrap();
            assert!(
                transform.translation.x + node.size().x * 0.5 <= right + 0.1,
                "network section overflowed its viewport: {:?}",
                app.world().get::<Name>(child)
            );
        }
        let mut controls = app.world_mut().query_filtered::<
            (Entity, &ComputedNode, &UiGlobalTransform),
            (With<bevy::ui_widgets::Button>, Without<ui_widget::TabButton>),
        >();
        assert!(controls.iter(app.world()).next().is_some());
        for (entity, node, transform) in controls.iter(app.world()) {
            assert!(
                transform.translation.x + node.size().x * 0.5 <= right + 0.1,
                "network action overflowed: {entity:?} {node:?}"
            );
        }
    }

    #[test]
    fn pin_pairing_ui_lock_access_pending_locks_only_matching_endpoint() {
        let requests = vec![pending_request(
            "peer-a",
            PendingRequestKind::AccessRequestOutgoing {
                requested_role: DeviceRole::Library,
                requested_relation: UserRelation::Friend,
            },
        )];

        let locks = PendingActionLocks::from_requests(&requests);
        assert!(locks.locks_endpoint("peer-a"));
        assert!(!locks.locks_endpoint("peer-b"));
    }

    #[test]
    fn comparison_pairing_ui_locks_only_matching_endpoint() {
        let requests = vec![pending_request(
            "peer-a",
            PendingRequestKind::PairingInitiator {
                comparison: pairing_view(),
                pairing_session_id: uuid::Uuid::nil(),
            },
        )];

        let locks = PendingActionLocks::from_requests(&requests);
        assert!(locks.locks_endpoint("peer-a"));
        assert!(!locks.locks_endpoint("peer-b"));
    }

    #[test]
    fn comparison_pairing_ui_and_access_share_one_endpoint_lock() {
        let mut requests = vec![
            pending_request(
                "peer-a",
                PendingRequestKind::AccessRequestIncoming {
                    requested_role: DeviceRole::Library,
                    requested_relation: UserRelation::Friend,
                },
            ),
            pending_request(
                "peer-b",
                PendingRequestKind::AccessRequestOutgoing {
                    requested_role: DeviceRole::Library,
                    requested_relation: UserRelation::Friend,
                },
            ),
        ];
        let access_locks = PendingActionLocks::from_requests(&requests);
        assert!(access_locks.locks_endpoint("peer-a"));
        assert!(access_locks.locks_endpoint("peer-b"));
        assert!(!access_locks.locks_endpoint("peer-c"));

        requests.push(pending_request(
            "peer-a",
            PendingRequestKind::PairingResponder {
                comparison: pairing_view(),
                pairing_session_id: uuid::Uuid::nil(),
            },
        ));
        let combined_locks = PendingActionLocks::from_requests(&requests);
        assert!(combined_locks.locks_endpoint("peer-a"));
        assert!(combined_locks.locks_endpoint("peer-b"));
        assert!(!combined_locks.locks_endpoint("peer-c"));
        assert!(combined_locks.pairing("peer-a").is_some());
        assert!(combined_locks.pairing("peer-b").is_none());

        let latest = uuid::Uuid::from_u128(2);
        requests.push(pending_request(
            "peer-a",
            PendingRequestKind::PairingInitiator {
                comparison: pairing_view(),
                pairing_session_id: latest,
            },
        ));
        requests.push(requests[0].clone());
        let mixed = PendingActionLocks::from_requests(&requests);
        assert_eq!(mixed.pairing("peer-a").unwrap().session.pairing_session_id, latest);
    }

    fn pairing_view() -> lianyin_share::structs::invoke::PairingComparisonView {
        use lianyin_share::structs::invoke::{PairingComparisonView, PairingStatus};
        PairingComparisonView {
            code: Some("024164".into()),
            status: PairingStatus::CompareCodes,
            locally_confirmed: false,
        }
    }

    #[test]
    fn network_snapshot_replacement_removes_missing_endpoint() {
        let mut cached = vec![
            discovered_client("peer-a", vec![PeerRelationViewKind::InboundAccessible]),
            discovered_client("peer-b", vec![PeerRelationViewKind::Unknown]),
        ];

        let mut state = NetworkTabContentState::Ready;
        apply_complete_client_snapshot(
            &mut state,
            &mut cached,
            vec![discovered_client("peer-b", vec![PeerRelationViewKind::Blocked])],
        );

        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].endpoint_id, "peer-b");
        assert_eq!(
            cached[0].relationship_view.facts.kinds,
            vec![PeerRelationViewKind::Blocked]
        );
    }

    pub(super) fn discovery_candidate(endpoint_id: &str) -> DiscoveryCandidateInfo {
        DiscoveryCandidateInfo {
            endpoint_id: endpoint_id.to_string(),
            display_name: format!("candidate-{endpoint_id}"),
            device_type: Some(DeviceType::Desktop),
            is_reachable: true,
            last_seen_ts: 42,
        }
    }

    pub(super) fn client_list_app() -> (App, SvgIconsArc, crate::i18n::I18n, Entity) {
        use bevy::asset::{AssetApp, AssetPlugin};
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin))
            .add_message::<RequestRedraw>();
        app.init_asset::<bevy_resvg::vector::asset::SvgAsset>();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        let i18n = crate::i18n::build_i18n("en");
        let list = app
            .world_mut()
            .spawn((RemoteClientList::default(), Node::default()))
            .id();
        (app, icons, i18n, list)
    }

    #[test]
    fn network_preferences_update_while_clients_load_and_keep_the_same_control() {
        let (mut app, icons, i18n, _) = client_list_app();
        let world = app.world_mut();
        world.insert_resource(i18n.clone());
        let owner = world.spawn(Node::default()).id();
        mount_network_surface(world, owner, icons.clone());
        world.flush();
        let region = world
            .query_filtered::<Entity, With<RemoteClientsRegion>>()
            .single(world)
            .unwrap();
        let policy = NetworkPolicy::default();
        let mut settings = BackendSettings {
            listen_port: 23456,
            listen_port_auto: false,
            ..default()
        };

        let apply = |world: &mut World, settings: &BackendSettings| {
            patch_network_local(
                world,
                owner,
                None,
                &policy,
                Some(settings),
                uuid::Uuid::new_v4(),
                &icons,
                &i18n,
            );
            world.flush();
        };
        apply(world, &settings);
        assert_eq!(
            world.get::<NetworkTabContentState>(region),
            Some(&NetworkTabContentState::Loading)
        );
        let port = world
            .query::<(Entity, &Name)>()
            .iter(world)
            .find_map(|(entity, name)| (name.as_str() == "edit_listen_port").then_some(entity))
            .unwrap();

        let congestion = world
            .query::<(Entity, &ui_widget::Select)>()
            .iter(world)
            .find_map(|(entity, select)| (select.selected.as_deref() == Some("CUBIC")).then_some(entity))
            .unwrap();
        settings.congestion_control = lianyin_share::structs::settings::CongestionControl::Bbr3;
        settings.listen_port = 23457;
        apply(world, &settings);
        assert!(patch_network_clients(
            world,
            owner,
            &[],
            &[],
            CommercialAccessView::LocalOnly,
            Some(Ok(Vec::new())),
            NetworkTabContentState::Ready,
            true,
            &icons,
            &i18n,
        ));
        world.flush();
        assert_eq!(
            world.get::<NetworkTabContentState>(region),
            Some(&NetworkTabContentState::Ready)
        );
        assert!(world.get_entity(port).is_ok());
        assert_eq!(
            world.get::<ui_widget::Select>(congestion).unwrap().selected.as_deref(),
            Some("BBRv3")
        );
        assert!(
            crate::ui::catalog_refresh::descendants(world, owner)
                .into_iter()
                .any(|entity| { world.get::<Text>(entity).is_some_and(|text| text.as_str() == "23457") })
        );

        world.insert_resource(crate::lifecycle::NetworkStatusResource {
            status: NetworkStatus::Running { port: 43210 },
        });
        settings.set_listen_port(None);
        apply(world, &settings);
        let texts: Vec<_> = crate::ui::catalog_refresh::descendants(world, owner)
            .into_iter()
            .filter_map(|entity| world.get::<Text>(entity).map(|t| t.as_str()))
            .collect();
        assert!(texts.contains(&i18n.t("settings-network-listen-port-auto").as_str()));
        assert!(texts.iter().any(|text| text.contains("43210")));
    }

    pub(super) fn update_test_client_list(
        world: &mut World,
        list: Entity,
        clients: &[DiscoveredClientInfo],
        candidates: &[DiscoveryCandidateInfo],
        tab: usize,
        icons: &SvgIconsArc,
        i18n: &crate::i18n::I18n,
    ) {
        sync_remote_client_list(
            &mut world.commands(),
            list,
            clients,
            candidates,
            CommercialAccessView::Active,
            tab,
            &PendingActionLocks::default(),
            true,
            NetworkTabContentState::Ready,
            icons.clone(),
            i18n.clone(),
        );
        world.flush();
    }

    fn visible_client_pane(world: &World, list: Entity) -> Entity {
        world
            .get::<Children>(list)
            .unwrap()
            .iter()
            .find(|pane| world.get::<Node>(*pane).unwrap().display == Display::Flex)
            .expect("visible remote client pane")
    }

    fn card_descendants(world: &mut World, card: Entity) -> Vec<Entity> {
        let mut query = world.query::<&Children>();
        query.query(world).iter_descendants::<Children>(card).collect()
    }

    // T2/default: real card construction and CQ application must preserve action
    // entities when an unrelated discovery snapshot arrives. A DTO comparison
    // cannot detect destruction of an in-flight dialog's source button.
    #[test]
    fn remote_list_equal_visible_updates_preserve_card_and_action_entities() {
        let (mut app, icons, i18n, list) = client_list_app();
        let mut clients = vec![discovered_client("peer-a", vec![PeerRelationViewKind::BoundDevice])];
        update_test_client_list(app.world_mut(), list, &clients, &[], DEFAULT_DEVICE_TAB, &icons, &i18n);
        let pane = visible_client_pane(app.world(), list);
        let card = app.world().get::<Children>(pane).unwrap()[0];
        let descendants = card_descendants(app.world_mut(), card);
        clients[0].last_seen_ts = 99; // Not displayed for a reachable peer.
        clients[0].relationship_view.facts.relationship_epoch = 1;
        update_test_client_list(
            app.world_mut(),
            list,
            &clients,
            &[discovery_candidate("stranger")],
            DEFAULT_DEVICE_TAB,
            &icons,
            &i18n,
        );
        assert_eq!(app.world().get::<Children>(pane).unwrap()[0], card);
        assert_eq!(card_descendants(app.world_mut(), card), descendants);
    }

    #[test]
    fn remote_list_changed_card_keeps_unchanged_siblings_and_applies_order_and_removal() {
        let (mut app, icons, i18n, list) = client_list_app();
        let mut clients = vec![
            discovered_client("peer-a", vec![PeerRelationViewKind::BoundDevice]),
            discovered_client("peer-b", vec![PeerRelationViewKind::BoundDevice]),
        ];
        update_test_client_list(app.world_mut(), list, &clients, &[], DEFAULT_DEVICE_TAB, &icons, &i18n);
        let pane = visible_client_pane(app.world(), list);
        let cards = app.world().get::<Children>(pane).unwrap().to_vec();
        let a_children = card_descendants(app.world_mut(), cards[0]);
        let b_children = card_descendants(app.world_mut(), cards[1]);
        clients[0].nickname = "zulu".into();
        update_test_client_list(app.world_mut(), list, &clients, &[], DEFAULT_DEVICE_TAB, &icons, &i18n);
        assert_eq!(app.world().get::<Children>(pane).unwrap()[0], cards[1]);
        assert_eq!(
            card_descendants(app.world_mut(), cards[0]),
            a_children,
            "renaming keeps the same action and feedback nodes"
        );
        assert_eq!(card_descendants(app.world_mut(), cards[1]), b_children);
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "zulu")
        );
        clients.remove(0);
        update_test_client_list(app.world_mut(), list, &clients, &[], DEFAULT_DEVICE_TAB, &icons, &i18n);
        assert_eq!(app.world().get::<Children>(pane).unwrap().to_vec(), vec![cards[1]]);
    }

    #[test]
    fn remote_list_switch_reuses_visited_card_and_redraws_once() {
        let (mut app, icons, i18n, list) = client_list_app();
        let world = app.world_mut();
        let clients = [discovered_client("mine", vec![PeerRelationViewKind::BoundDevice])];
        let candidates = [discovery_candidate("stranger")];
        let update = |world: &mut World, tab| {
            update_test_client_list(world, list, &clients, &candidates, tab, &icons, &i18n);
        };
        update(world, DEFAULT_DEVICE_TAB);
        let mine = visible_client_pane(world, list);
        let card = world.get::<Children>(mine).unwrap()[0];
        let actions = card_descendants(world, card);
        update(world, STRANGER_DEVICE_TAB);
        let strangers = visible_client_pane(world, list);
        assert_ne!(strangers, mine);
        assert_eq!(world.get::<Node>(mine).unwrap().display, Display::None);
        let mut redraw = world.resource::<Messages<RequestRedraw>>().get_cursor_current();
        update(world, DEFAULT_DEVICE_TAB);
        assert_eq!(visible_client_pane(world, list), mine);
        assert_eq!(world.get::<Node>(strangers).unwrap().display, Display::None);
        assert_eq!(world.get::<Children>(mine).unwrap()[0], card);
        assert_eq!(card_descendants(world, card), actions);
        update(world, DEFAULT_DEVICE_TAB);
        assert_eq!(redraw.read(world.resource::<Messages<RequestRedraw>>()).count(), 1);
    }

    #[test]
    fn remote_card_order_uses_visible_name_and_id_not_arrival_or_status() {
        let mut a = discovered_client("peer-a", vec![PeerRelationViewKind::BoundDevice]);
        a.display_name = "Zulu".into();
        a.nickname = "Alpha".into();
        let mut b = discovered_client("peer-b", vec![PeerRelationViewKind::BoundDevice]);
        b.display_name = "Alpha".into();
        let mut c = discovered_client("peer-c", vec![PeerRelationViewKind::BoundDevice]);
        c.display_name = "Beta".into();
        let mut cache = Vec::new();
        let mut state = NetworkTabContentState::Loading;
        let first = vec![c.clone(), b.clone(), a.clone()];
        let mut updated = c.clone();
        updated.is_reachable = false;
        updated.last_seen_ts = 999;
        for snapshot in [first, vec![b, a, c, updated]] {
            apply_complete_client_snapshot(&mut state, &mut cache, snapshot);
            let visible = clients_for_tab(&cache, 0);
            assert_eq!(
                visible.iter().map(|c| c.endpoint_id.as_str()).collect::<Vec<_>>(),
                ["peer-a", "peer-b", "peer-c"]
            );
        }
        assert_eq!(
            cache.iter().find(|c| c.endpoint_id == "peer-c").unwrap().last_seen_ts,
            999
        );
    }

    #[test]
    fn candidate_card_order_is_stable_for_snapshot_and_incremental_updates() {
        let mut a = discovery_candidate("candidate-a");
        a.display_name = "Same".into();
        let mut b = discovery_candidate("candidate-b");
        b.display_name = "Same".into();
        for mut candidates in [vec![b.clone(), a.clone()], vec![a, b.clone()]] {
            let visible = candidate_only(&candidates, &[]);
            assert_eq!(
                visible.iter().map(|c| c.endpoint_id.as_str()).collect::<Vec<_>>(),
                ["candidate-a", "candidate-b"]
            );
            let mut update = b.clone();
            update.is_reachable = false;
            update.last_seen_ts = 999;
            apply_discovery_candidate_change(
                &mut candidates,
                DiscoveryCandidatesChangedMsg {
                    upserted: Some(update),
                    removed_endpoint_ids: Vec::new(),
                },
            );
            let visible = candidate_only(&candidates, &[]);
            assert_eq!(
                visible.iter().map(|c| c.endpoint_id.as_str()).collect::<Vec<_>>(),
                ["candidate-a", "candidate-b"]
            );
        }
    }

    #[test]
    fn remote_client_candidate_count_includes_candidate_once_and_client_projection_wins() {
        let clients = vec![discovered_client("peer-a", vec![PeerRelationViewKind::Unknown])];
        let candidates = vec![
            discovery_candidate("peer-a"),
            discovery_candidate("peer-b"),
            discovery_candidate("peer-b"),
        ];

        assert_eq!(
            candidate_only(&candidates, &clients),
            vec![discovery_candidate("peer-b")]
        );
        assert_eq!(remote_client_tab_counts(&clients, &candidates)[STRANGER_DEVICE_TAB], 2);
    }

    #[test]
    fn remote_client_candidate_only_increments_unknown_tab() {
        let clients = vec![
            discovered_client("bound", vec![PeerRelationViewKind::BoundDevice]),
            discovered_client("unknown", vec![PeerRelationViewKind::Unknown]),
        ];
        let candidates = vec![discovery_candidate("candidate")];

        assert_eq!(remote_client_tab_counts(&clients, &candidates), [1, 0, 0, 2, 0]);
    }

    #[test]
    fn remote_client_candidate_expiry_does_not_remove_promoted_client() {
        let clients = vec![discovered_client("peer-a", vec![PeerRelationViewKind::Unknown])];
        let mut candidates = vec![discovery_candidate("peer-a")];

        apply_discovery_candidate_change(
            &mut candidates,
            DiscoveryCandidatesChangedMsg {
                upserted: None,
                removed_endpoint_ids: vec!["peer-a".into()],
            },
        );

        assert!(candidates.is_empty());
        assert_eq!(remote_client_tab_counts(&clients, &candidates)[STRANGER_DEVICE_TAB], 1);
    }

    #[test]
    fn remote_client_candidate_error_state_shows_candidates_only_on_unknown_tab() {
        assert_eq!(
            remote_client_projection_mode(NetworkTabContentState::Error, 3, true),
            RemoteClientProjectionMode::ErrorWithCandidates
        );
        for index in [0, 1, 2, 4] {
            assert_eq!(
                remote_client_projection_mode(NetworkTabContentState::Error, index, true),
                RemoteClientProjectionMode::ErrorOnly
            );
        }
    }

    #[test]
    fn remote_client_candidate_returns_when_peer_leaves_snapshot() {
        let endpoint_id = "candidate-unblocked";
        let candidates = vec![discovery_candidate(endpoint_id)];
        let mut clients = vec![discovered_client(endpoint_id, vec![PeerRelationViewKind::Blocked])];
        let mut offline_unknown = discovered_client(endpoint_id, vec![PeerRelationViewKind::Unknown]);
        offline_unknown.is_reachable = false;

        let mut state = NetworkTabContentState::Ready;
        apply_complete_client_snapshot(&mut state, &mut clients, vec![offline_unknown]);

        assert_eq!(
            clients.len(),
            1,
            "connection projection retains the peer until confirmed expiry"
        );
        assert!(candidate_only(&candidates, &clients).is_empty());
        apply_complete_client_snapshot(&mut state, &mut clients, Vec::new());
        assert!(clients.is_empty());
        assert_eq!(candidate_only(&candidates, &clients), candidates);
    }

    #[test]
    fn remote_client_candidate_complete_snapshot_recovers_error() {
        let mut state = NetworkTabContentState::Error;
        let mut clients = Vec::new();
        apply_complete_client_snapshot(
            &mut state,
            &mut clients,
            vec![
                discovered_client("peer-a", vec![PeerRelationViewKind::BoundDevice]),
                discovered_client("peer-a", vec![PeerRelationViewKind::Unknown]),
            ],
        );

        assert_eq!(state, NetworkTabContentState::Ready);
        assert_eq!(clients.len(), 1);
        assert_eq!(clients[0].endpoint_id, "peer-a");
        assert_eq!(
            clients[0].relationship_view.facts.kinds,
            vec![PeerRelationViewKind::Unknown]
        );
        assert!(candidate_only(&[discovery_candidate("peer-a")], &clients).is_empty());
    }

    #[test]
    fn remote_client_candidate_delta_is_bounded_and_normalizes_duplicate_endpoints() {
        let mut candidates = vec![discovery_candidate("peer-a"), discovery_candidate("peer-a")];

        apply_discovery_candidate_change(
            &mut candidates,
            DiscoveryCandidatesChangedMsg {
                upserted: Some(discovery_candidate("peer-b")),
                removed_endpoint_ids: vec!["peer-a".into()],
            },
        );

        assert_eq!(candidates, vec![discovery_candidate("peer-b")]);

        apply_discovery_candidate_change(
            &mut candidates,
            DiscoveryCandidatesChangedMsg {
                upserted: Some(discovery_candidate("peer-b")),
                removed_endpoint_ids: Vec::new(),
            },
        );
        assert_eq!(candidates, vec![discovery_candidate("peer-b")]);
    }

    #[test]
    fn remote_client_candidate_commercial_access_cache_change_updates_gate_and_unchanged_is_noop() {
        let mut access = CommercialAccessView::LocalOnly;

        assert!(update_cached_commercial_access(
            &mut access,
            CommercialAccessView::Active
        ));
        assert!(!update_cached_commercial_access(
            &mut access,
            CommercialAccessView::Active
        ));
    }

    #[test]
    fn active_remote_clients_host_rejects_parallel_and_repeated_activation() {
        let mut world = World::new();
        let settings = world.spawn_empty().id();
        let guide = world.spawn_empty().id();
        let mut active = ActiveRemoteClientsHost::default();

        let generation = active.try_activate(settings).expect("settings host activates");
        assert_eq!(active.active(), Some((settings, generation)));
        assert_eq!(active.try_activate(settings), None);
        assert_eq!(active.try_activate(guide), None);
        assert_eq!(active.active(), Some((settings, generation)));
    }

    #[test]
    fn active_remote_clients_host_requires_exact_owner_generation_before_switch() {
        let mut world = World::new();
        let settings = world.spawn_empty().id();
        let guide = world.spawn_empty().id();
        let mut active = ActiveRemoteClientsHost::default();
        let settings_generation = active.try_activate(settings).expect("settings host activates");

        assert!(!active.deactivate(guide, settings_generation));
        assert!(!active.deactivate(settings, settings_generation.wrapping_add(1)));
        assert!(active.deactivate(settings, settings_generation));

        let guide_generation = active
            .try_activate(guide)
            .expect("guide activates after settings leaves");
        assert!(guide_generation > settings_generation);
        assert!(!active.matches(settings, settings_generation));
        assert!(active.matches(guide, guide_generation));
    }

    #[test]
    fn active_remote_clients_host_reclaims_stale_owner_synchronously() {
        let mut world = World::new();
        world.init_resource::<ActiveRemoteClientsHost>();
        let stale = world.spawn_empty().id();
        let stale_generation = world
            .resource_mut::<ActiveRemoteClientsHost>()
            .try_activate(stale)
            .expect("stale host activates");
        world.entity_mut(stale).insert(RemoteClientsHostOwner {
            generation: stale_generation,
        });
        world.despawn(stale);

        let current = world.spawn_empty().id();
        let current_generation = super::super::activate_onboarding_remote_clients_host(&mut world, current)
            .expect("stale owner is reclaimed without waiting for Update cleanup");

        assert!(current_generation > stale_generation);
        assert!(
            world
                .resource::<ActiveRemoteClientsHost>()
                .matches(current, current_generation)
        );
    }
}
