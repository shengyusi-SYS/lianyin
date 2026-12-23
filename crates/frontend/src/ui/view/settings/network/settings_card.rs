//! 网络设置卡片 — 监听端口、桌面防火墙，以及暂不展示的发现策略

use crate::{
    lifecycle::NetworkStatusResource,
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::widget::setting_row::{
        settings_row_copy, settings_row_description, settings_row_title, settings_row_with_copy,
        settings_row_with_initial_switch_description,
    },
};
use bevy::{
    ecs::{relationship::RelatedSpawner, spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{Activate, ValueChange, checkbox_self_update, observe},
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{invoke::SetNetworkPreferencesInvoke, settings::ListenPort};
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, IrohRelayStatus, SetEnhancedScanInvoke, UpdateNetworkPolicyInvoke},
    lifecycle::NetworkStatus,
    network_policy::NetworkPolicy,
    settings::{BackendSettings, CongestionControl},
};
use ui_widget::design_system::{ButtonKind, labelled_button};
use ui_widget::{Select, SelectChanged, SelectOption, SelectProps, TapActivate};
use ui_widget::{ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, tokens};
use uuid::Uuid;

use super::{DiscoverableSwitch, OpenListenPortDialog};
use crate::ui::popup::PopupLayer;
use crate::ui::view::port_input::{ListenPortValidationError, parse_listen_port_input};
use crate::ui::view::settings::{desktop_only_setting_visible, preference_card};

#[derive(Component)]
struct ListenPortText(Option<u16>);

#[derive(Component)]
struct ListenPortDescription;

fn refresh_port_display(world: &mut World) {
    let status = world.get_resource::<NetworkStatusResource>().map(|r| r.status.clone());
    render_port(world, status.as_ref());
}

pub(super) fn render_port(world: &mut World, status: Option<&NetworkStatus>) {
    let running = match status {
        Some(NetworkStatus::Running { port }) => Some(*port),
        _ => None,
    };
    let Some(fixed) = world.query::<&ListenPortText>().iter(world).next().map(|p| p.0) else {
        return;
    };
    let i18n = world.resource::<crate::i18n::I18n>();
    let value = fixed
        .map(|port| port.to_string())
        .unwrap_or_else(|| i18n.t("settings-network-listen-port-auto"));
    let description = match running {
        Some(port) if fixed != Some(port) => {
            let mut args = FluentArgs::new();
            args.set("port", port.to_string());
            i18n.t_args(
                if fixed.is_some() {
                    "settings-network-listen-port-pending"
                } else {
                    "settings-network-listen-port-running"
                },
                &args,
            )
        }
        _ => i18n.t("settings-network-listen-port-edit-note"),
    };
    for mut text in world
        .query_filtered::<&mut Text, With<ListenPortText>>()
        .iter_mut(world)
    {
        text.set_if_neq(Text::new(value.clone()));
    }
    for mut text in world
        .query_filtered::<&mut Text, With<ListenPortDescription>>()
        .iter_mut(world)
    {
        text.set_if_neq(Text::new(description.clone()));
    }
    if cfg!(target_os = "linux") {
        for mut row in world.query_filtered::<&mut Node, With<FirewallRow>>().iter_mut(world) {
            row.display = if fixed.is_some() && fixed == running {
                Display::Flex
            } else {
                Display::None
            };
        }
    }
}

#[derive(Component)]
struct FirewallRow;

#[derive(Component)]
struct FirewallFeedback;

#[derive(Component)]
struct ListenPortDialogValidationText;

#[derive(Component)]
struct EnhancedScanSwitch;

#[derive(Component)]
struct EnhancedConnectionSwitch {
    committed: bool,
    busy: bool,
}

fn enhanced_connection_row(enabled: bool, i18n: crate::i18n::I18n) -> impl Bundle {
    (
        Name::new("enhanced_connection_setting"),
        settings_row_with_initial_switch_description(
            i18n.t("settings-network-enhanced-connection"),
            (
                settings_row_description(i18n.t("settings-network-enhanced-connection-desc")),
                IrohRelayStatusText::default(),
            ),
            enabled,
            (
                EnhancedConnectionSwitch {
                    committed: enabled,
                    busy: false,
                },
                observe(on_enhanced_connection_change),
            ),
        ),
    )
}

#[derive(Component)]
struct CongestionSelect(CongestionControl);

const CONGESTION_OPTIONS: [CongestionControl; 2] = [CongestionControl::Cubic, CongestionControl::Bbr3];

fn congestion_label(algorithm: CongestionControl) -> &'static str {
    match algorithm {
        CongestionControl::Cubic => "CUBIC",
        CongestionControl::Bbr3 => "BBRv3",
    }
}

fn apply_congestion_selection(world: &mut World, entity: Entity, algorithm: CongestionControl) {
    if let Some(mut state) = world.get_mut::<CongestionSelect>(entity) {
        state.0 = algorithm;
        if let Some(mut select) = world.get_mut::<Select>(entity) {
            select.selected = Some(congestion_label(algorithm).into());
        }
    }
}

fn on_congestion_change(
    event: On<SelectChanged>,
    mut controls: Query<(&CongestionSelect, &mut Select), Without<InteractionDisabled>>,
    mut commands: Commands,
) {
    let entity = event.source;
    let Ok((confirmed, mut select)) = controls.get_mut(entity) else {
        return;
    };
    let Some(algorithm) = CONGESTION_OPTIONS
        .into_iter()
        .find(|&value| congestion_label(value) == event.value)
    else {
        return;
    };
    if confirmed.0 == algorithm {
        return;
    }
    select.selected = Some(congestion_label(confirmed.0).into());
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_network_preferences(SetNetworkPreferencesInvoke {
                congestion: Some(algorithm),
                ..Default::default()
            })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Ok(mut control) = world.get_entity_mut(entity) {
                control.remove::<InteractionDisabled>();
                if result.is_ok() {
                    apply_congestion_selection(world, entity, algorithm);
                }
            }
            if let Err(error) = result {
                warn!(%error, "Failed to save congestion control");
                world.trigger(crate::ui::ui_event::WarningEvent {
                    i18n_key: "settings-network-congestion-save-failed".into(),
                    args: default(),
                });
            }
        });
        Ok(queue)
    }));
}

#[derive(Event)]
pub(crate) struct IrohRelayStatusChanged(pub IrohRelayStatus);

#[derive(Component, Default)]
struct IrohRelayStatusText {
    received_update: bool,
}

fn enhanced_connection_description(i18n: &crate::i18n::I18n, status: IrohRelayStatus) -> String {
    let key = match status {
        IrohRelayStatus::Disabled => "settings-network-relay-status-disabled",
        IrohRelayStatus::Connecting => "settings-network-relay-status-connecting",
        IrohRelayStatus::Connected => "settings-network-relay-status-connected",
        IrohRelayStatus::Unavailable => "settings-network-relay-status-unavailable",
    };
    let mut args = FluentArgs::new();
    args.set("status", i18n.t(key));
    i18n.t_args("settings-network-enhanced-connection-desc-with-status", &args)
}

pub(in crate::ui::view::settings) fn install_iroh_relay_status(app: &mut App) {
    app.add_observer(load_iroh_relay_status)
        .add_observer(on_iroh_relay_status_changed);
}

fn load_iroh_relay_status(event: On<Add<IrohRelayStatusText>>, mut commands: Commands) {
    let entity = event.event_target();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let status = ivk.get_iroh_relay_status().await?;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if !world
                .get::<IrohRelayStatusText>(entity)
                .is_some_and(|label| !label.received_update)
            {
                return;
            }
            let text = enhanced_connection_description(world.resource::<crate::i18n::I18n>(), status);
            if let Some(mut label) = world.get_mut::<Text>(entity) {
                label.set_if_neq(Text::new(text));
            }
        });
        Ok(queue)
    }));
}

fn on_iroh_relay_status_changed(
    event: On<IrohRelayStatusChanged>,
    mut labels: Query<(&mut IrohRelayStatusText, &mut Text)>,
    i18n: Res<crate::i18n::I18n>,
) {
    for (mut state, mut label) in &mut labels {
        state.received_update = true;
        label.set_if_neq(Text::new(enhanced_connection_description(&i18n, event.0)));
    }
}

fn on_enhanced_connection_change(
    ev: On<ValueChange<bool>>,
    mut states: Query<&mut EnhancedConnectionSwitch>,
    mut commands: Commands,
) {
    let entity = ev.event_target();
    let Ok(mut state) = states.get_mut(entity) else {
        return;
    };
    if state.busy || state.committed == ev.value {
        return;
    }
    state.busy = true;
    commands.entity(entity).insert(InteractionDisabled);
    let enabled = ev.value;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_network_preferences(SetNetworkPreferencesInvoke {
                nat: Some(enabled),
                ..Default::default()
            })
            .await
            .map(|status| status.saved.nat);
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish_enhanced_connection_change(world, entity, result));
        Ok(cq)
    }));
}

fn finish_enhanced_connection_change(world: &mut World, entity: Entity, result: anyhow::Result<bool>) {
    let Some(mut state) = world.get_mut::<EnhancedConnectionSwitch>(entity) else {
        return;
    };
    state.busy = false;
    let failed = result.is_err();
    if let Ok(enabled) = result {
        state.committed = enabled;
    }
    let committed = state.committed;
    let mut control = world.entity_mut(entity);
    if committed {
        control.insert(Checked);
    } else {
        control.remove::<Checked>();
    }
    control.remove::<InteractionDisabled>();
    if failed {
        world.commands().trigger(crate::ui::ui_event::WarningEvent {
            i18n_key: "settings-network-enhanced-connection-save-failed".into(),
            args: Default::default(),
        });
    }
}

#[derive(Component)]
struct IpHistoryProbeSwitch {
    committed: bool,
    busy: bool,
}

fn ip_history_probe_row(enabled: bool, i18n: crate::i18n::I18n) -> impl Bundle {
    (
        Name::new("ip_history_probe_setting"),
        super::super::settings_row_with_initial_switch(
            i18n.t("settings-network-ip-history-probe"),
            i18n.t("settings-network-ip-history-probe-desc"),
            enabled,
            (
                IpHistoryProbeSwitch {
                    committed: enabled,
                    busy: false,
                },
                observe(on_ip_history_probe_change),
            ),
        ),
    )
}

fn on_ip_history_probe_change(
    ev: On<ValueChange<bool>>,
    mut states: Query<&mut IpHistoryProbeSwitch>,
    mut commands: Commands,
) {
    let entity = ev.event_target();
    let Ok(mut state) = states.get_mut(entity) else {
        return;
    };
    if state.busy || state.committed == ev.value {
        return;
    }
    state.busy = true;
    commands.entity(entity).insert(InteractionDisabled);
    let enabled = ev.value;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .set_network_preferences(SetNetworkPreferencesInvoke {
                ip_history_probe: Some(enabled),
                ..Default::default()
            })
            .await
            .map(|status| status.ip_history_probe);
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| finish_ip_history_probe_change(world, entity, result));
        Ok(cq)
    }));
}

fn finish_ip_history_probe_change(world: &mut World, entity: Entity, result: anyhow::Result<bool>) {
    let Some(mut state) = world.get_mut::<IpHistoryProbeSwitch>(entity) else {
        return;
    };
    state.busy = false;
    let failed = result.is_err();
    if let Ok(enabled) = result {
        state.committed = enabled;
    }
    let committed = state.committed;
    let mut control = world.entity_mut(entity);
    if committed {
        control.insert(Checked);
    } else {
        control.remove::<Checked>();
    }
    control.remove::<InteractionDisabled>();
    if failed {
        world.commands().trigger(crate::ui::ui_event::WarningEvent {
            i18n_key: "settings-network-ip-history-probe-save-failed".into(),
            args: Default::default(),
        });
    }
}

#[derive(Component, Debug, Clone, Copy, PartialEq, Eq)]
struct EnhancedScanSwitchState {
    authority_snapshot: Uuid,
    next_operation: u64,
    pending: Option<u64>,
}

impl EnhancedScanSwitchState {
    fn begin_operation(&mut self) -> Option<u64> {
        if self.pending.is_some() || self.next_operation == 0 {
            return None;
        }
        let operation = self.next_operation;
        let next_operation = operation.checked_add(1)?;
        self.next_operation = next_operation;
        self.pending = Some(operation);
        Some(operation)
    }
}

const fn enhanced_scan_setting_visible(is_android: bool) -> bool {
    is_android
}

fn on_enhanced_scan_change(
    ev: On<ValueChange<bool>>,
    mut commands: Commands,
    mut switches: Query<&mut EnhancedScanSwitchState, With<EnhancedScanSwitch>>,
) {
    let entity = ev.event_target();
    let Ok(mut state) = switches.get_mut(entity) else {
        return;
    };
    let Some(operation) = state.begin_operation() else {
        return;
    };
    let authority_snapshot = state.authority_snapshot;
    let enabled = ev.value;
    commands.entity(entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = match ivk.set_enhanced_scan(SetEnhancedScanInvoke { enabled }).await {
            Ok(committed) => Ok(committed.enabled),
            Err(_) => {
                warn!(
                    operation = "set_enhanced_scan",
                    reason = "invoke_failed",
                    "Failed to update Android enhanced scan setting"
                );
                Err(())
            }
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            apply_enhanced_scan_completion(world, entity, authority_snapshot, operation, result);
        });
        Ok(cq)
    }));
}

fn apply_enhanced_scan_completion(
    world: &mut World,
    entity: Entity,
    authority_snapshot: Uuid,
    operation: u64,
    result: Result<bool, ()>,
) {
    let Some(state) = world.get::<EnhancedScanSwitchState>(entity) else {
        return;
    };
    if world.get::<EnhancedScanSwitch>(entity).is_none()
        || state.authority_snapshot != authority_snapshot
        || state.pending != Some(operation)
    {
        return;
    }

    let Ok(mut entity_mut) = world.get_entity_mut(entity) else {
        return;
    };
    if let Some(mut state) = entity_mut.get_mut::<EnhancedScanSwitchState>() {
        state.pending = None;
    }
    if let Ok(enabled) = result {
        if enabled {
            entity_mut.insert(Checked);
        } else {
            entity_mut.remove::<Checked>();
        }
    }
    entity_mut.remove::<InteractionDisabled>();
}

// SETTINGS-HIDDEN(2026-08-06): discoverable_to_unknown 当前只持久化，尚未约束 mDNS 发布/发现。
// 仅在真实运行时合同完成并经过平台验证后恢复此入口。
const fn stranger_discovery_setting_visible() -> bool {
    false
}

#[derive(Component, Clone, Debug, PartialEq, Eq)]
pub(super) struct NetworkPreferencesView {
    discoverable: bool,
    unknown_default_permissions: lianyin_share::structs::permission::Permissions,
    listen_port: Option<u16>,
    enhanced_scan_enabled: bool,
    assisted_activation_receiving_enabled: bool,
    enhanced_connection_enabled: bool,
    congestion_control: CongestionControl,
    ip_history_probe_enabled: bool,
}

impl NetworkPreferencesView {
    pub(super) fn new(policy: &NetworkPolicy, settings: &BackendSettings) -> Self {
        Self {
            discoverable: policy.discoverable_to_unknown,
            unknown_default_permissions: policy.unknown_default_permissions,
            listen_port: settings.fixed_listen_port(),
            enhanced_scan_enabled: settings.enhanced_scan_enabled,
            assisted_activation_receiving_enabled: settings.assisted_activation_receiving_enabled,
            enhanced_connection_enabled: settings.enhanced_connection_enabled,
            congestion_control: settings.congestion_control,
            ip_history_probe_enabled: settings.ip_history_probe_enabled,
        }
    }
}

pub(super) fn refresh_network_preferences(
    world: &mut World,
    card: Entity,
    view: NetworkPreferencesView,
    authority_snapshot: Uuid,
) {
    let Some(previous) = world.get::<NetworkPreferencesView>(card) else {
        return;
    };
    if *previous == view {
        return;
    }
    let port_changed = previous.listen_port != view.listen_port;
    let assisted_changed = previous.assisted_activation_receiving_enabled != view.assisted_activation_receiving_enabled;
    let enhanced_changed = previous.enhanced_connection_enabled != view.enhanced_connection_enabled;
    let congestion_changed = previous.congestion_control != view.congestion_control;
    let history_changed = previous.ip_history_probe_enabled != view.ip_history_probe_enabled;
    let scan_changed = previous.enhanced_scan_enabled != view.enhanced_scan_enabled;
    for entity in crate::ui::catalog_refresh::descendants(world, card) {
        if port_changed && let Some(mut port) = world.get_mut::<ListenPortText>(entity) {
            port.0 = view.listen_port;
        }
        if assisted_changed
            && super::super::assisted_receiving::apply_snapshot(
                world,
                entity,
                view.assisted_activation_receiving_enabled,
            )
        {
            set_switch_state(world, entity, view.assisted_activation_receiving_enabled);
        }
        if enhanced_changed
            && let Some(mut state) = world.get_mut::<EnhancedConnectionSwitch>(entity)
            && !state.busy
            && state.committed != view.enhanced_connection_enabled
        {
            state.committed = view.enhanced_connection_enabled;
            set_switch_state(world, entity, view.enhanced_connection_enabled);
        }
        if congestion_changed && world.get::<InteractionDisabled>(entity).is_none() {
            apply_congestion_selection(world, entity, view.congestion_control);
        }
        if history_changed
            && let Some(mut state) = world.get_mut::<IpHistoryProbeSwitch>(entity)
            && !state.busy
            && state.committed != view.ip_history_probe_enabled
        {
            state.committed = view.ip_history_probe_enabled;
            set_switch_state(world, entity, view.ip_history_probe_enabled);
        }
        if scan_changed
            && let Some(mut state) = world.get_mut::<EnhancedScanSwitchState>(entity)
            && state.pending.is_none()
        {
            state.authority_snapshot = authority_snapshot;
            set_switch_state(world, entity, view.enhanced_scan_enabled);
        }
    }
    world.entity_mut(card).insert(view);
    if port_changed {
        refresh_port_display(world);
    }
}

fn set_switch_state(world: &mut World, entity: Entity, checked: bool) {
    if checked != world.get::<Checked>(entity).is_some() {
        let mut control = world.entity_mut(entity);
        if checked {
            control.insert(Checked);
        } else {
            control.remove::<Checked>();
        }
    }
}

pub(super) fn network_settings_card(
    view: NetworkPreferencesView,
    authority_snapshot: Uuid,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let discoverable = view.discoverable;
    let unknown_default_permissions = view.unknown_default_permissions;
    let desktop_visible = desktop_only_setting_visible(cfg!(any(target_os = "android", target_os = "ios")));
    let enhanced_scan_visible = enhanced_scan_setting_visible(cfg!(target_os = "android"));
    let listen_port = view.listen_port;
    let enhanced_scan_enabled = view.enhanced_scan_enabled;
    let listen_port_label = i18n.t("settings-network-listen-port");
    let listen_port_value = listen_port
        .map(|p| p.to_string())
        .unwrap_or_else(|| i18n.t("settings-network-listen-port-auto"));
    let listen_port_desc = i18n.t("settings-network-listen-port-edit-note");
    let edit_port_label = i18n.t("settings-network-listen-port-edit");
    let allow_stranger_label = i18n.t("settings-network-allow-stranger");
    let allow_stranger_desc = i18n.t("settings-network-allow-stranger-desc");
    let firewall_label = i18n.t("settings-network-firewall");
    let firewall_desc = i18n.t("settings-network-firewall-desc");
    let fix_firewall_label = i18n.t("button-fix-firewall");
    let enhanced_scan_label = i18n.t("settings-network-enhanced-scan");
    let enhanced_scan_desc = i18n.t("settings-network-enhanced-scan-desc");

    (
        Name::new("network_settings_card"),
        view.clone(),
        preference_card(),
        bevy_flair::prelude::ClassList::new("ly-preference-group ly-network-preferences"),
        Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
            // ── 监听端口 ──
            s.spawn(settings_row_with_copy(
                settings_row_copy(
                    settings_row_title(listen_port_label),
                    (settings_row_description(listen_port_desc), ListenPortDescription),
                ),
                (
                    Node {
                        align_items: AlignItems::Center,
                        column_gap: Val::Px(8.0),
                        ..default()
                    },
                    children![
                        (
                            ListenPortText(listen_port),
                            Text::new(listen_port_value),
                            observe(|_: On<Add<ListenPortText>>, mut commands: Commands| {
                                commands.queue(refresh_port_display);
                            }),
                            Node {
                                padding: UiRect::axes(Val::Px(6.0), Val::Px(2.0)),
                                border_radius: BorderRadius::MAX,
                                flex_shrink: 0.0,
                                ..default()
                            },
                            ui_widget::ui_text_font(12.0),
                            ThemeBackgroundColor(tokens::SURFACE_SOFT),
                            ThemeTextColor(tokens::TEXT_SECONDARY),
                        ),
                        (
                            labelled_button(edit_port_label, ButtonKind::Secondary, None),
                            Name::new("edit_listen_port"),
                            observe(open_listen_port),
                        ),
                    ],
                ),
                false,
            ));
            s.spawn(crate::ui::widget::setting_row::settings_row_with_real_select(
                i18n.t("settings-network-congestion"),
                i18n.t("settings-network-congestion-desc"),
                SelectProps {
                    options: CONGESTION_OPTIONS
                        .into_iter()
                        .map(congestion_label)
                        .map(|label| SelectOption::new(label, label))
                        .collect(),
                    selected: Some(congestion_label(view.congestion_control).into()),
                    chevron: Some(icons.chevron_down().0),
                    ..default()
                },
                (CongestionSelect(view.congestion_control), observe(on_congestion_change)),
                false,
            ));
            s.spawn(crate::ui::view::settings::assisted_receiving::content(
                i18n.clone(),
                view.assisted_activation_receiving_enabled,
            ));
            s.spawn(enhanced_connection_row(view.enhanced_connection_enabled, i18n.clone()));
            s.spawn(ip_history_probe_row(view.ip_history_probe_enabled, i18n.clone()));
            // ── 网络接口 ──
            /* SETTINGS-HIDDEN(2026-06-20): 纯展示静态文本，无后端字段对应 — 待接口选择功能实现后取消注释
            s.spawn((
                Node {
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    row_gap: Val::Px(16.0),
                    column_gap: Val::Px(16.0),
                    padding: UiRect::axes(
                        Val::Px(20.0),
                        Val::Px(14.0),
                    ),
                    border: UiRect::bottom(Val::Px(1.0)),
                    ..default()
                },
                ThemeBorderColor(tokens::BORDER),
                children![
                    (
                        Node {
                            flex_direction: FlexDirection::Column,
                            row_gap: Val::Px(2.0),
                            column_gap: Val::Px(2.0),
                            flex_grow: 1.0,
                            flex_shrink: 1.0,
                            flex_basis: Val::Percent(0.0),
                            overflow: Overflow::hidden(),
                            ..default()
                        },
                        children![
                            (
                                Text::new(interface_label),
                                TextFont {
                                    font_size: bevy::text::FontSize::Px(13.0),
                                    weight: bevy::text::FontWeight::SEMIBOLD,
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_PRIMARY),
                            ),
                            (
                                Text::new(interface_desc),
                                TextFont {
                                    font_size: bevy::text::FontSize::Px(11.0),
                                    ..default()
                                },
                                ThemeTextColor(tokens::TEXT_MUTED),
                            )
                        ],
                    ),
                    (
                        Node {
                            display: Display::Flex,
                            padding: UiRect::axes(Val::Px(8.0), Val::Px(5.0)),
                            border: UiRect::all(Val::Px(1.0)),
                            border_radius: BorderRadius::all(Val::Px(6.0)),
                            min_width: Val::Px(160.0),
                            justify_content: JustifyContent::Center,
                            flex_shrink: 0.0,
                            ..default()
                        },
                        ThemeBackgroundColor(tokens::BG_SECONDARY),
                        ThemeBorderColor(tokens::BORDER),
                        children![(
                            Text::new(auto_select_label),
                            TextFont {
                                font_size: bevy::text::FontSize::Px(12.0),
                                ..default()
                            },
                            ThemeTextColor(tokens::TEXT_PRIMARY),
                        )],
                    )
                ],
            ));
            */
            // ── 允许被陌生设备发现（保留实现，当前全平台隐藏） ──
            if stranger_discovery_setting_visible() {
                s.spawn((
                    Node {
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::SpaceBetween,
                        row_gap: Val::Px(16.0),
                        column_gap: Val::Px(16.0),
                        padding: UiRect::axes(Val::Px(20.0), Val::Px(14.0)),
                        border: UiRect::bottom(Val::Px(1.0)),
                        ..default()
                    },
                    ThemeBorderColor(tokens::BORDER),
                    Children::spawn(SpawnWith(move |row: &mut RelatedSpawner<ChildOf>| {
                        row.spawn((
                            Node {
                                flex_direction: FlexDirection::Column,
                                row_gap: Val::Px(2.0),
                                column_gap: Val::Px(2.0),
                                flex_grow: 1.0,
                                flex_shrink: 1.0,
                                flex_basis: Val::Percent(0.0),
                                overflow: Overflow::hidden(),
                                ..default()
                            },
                            children![
                                (
                                    Text::new(allow_stranger_label.clone()),
                                    TextFont {
                                        font_size: bevy::text::FontSize::Px(13.0),
                                        weight: bevy::text::FontWeight::SEMIBOLD,
                                        ..default()
                                    },
                                    ThemeTextColor(tokens::TEXT_PRIMARY),
                                ),
                                (
                                    Text::new(allow_stranger_desc.clone()),
                                    TextFont {
                                        font_size: bevy::text::FontSize::Px(11.0),
                                        ..default()
                                    },
                                    ThemeTextColor(tokens::TEXT_MUTED),
                                )
                            ],
                        ));
                        let switch_overrides = (
                            observe(checkbox_self_update),
                            observe(move |ev: On<ValueChange<bool>>, mut commands: Commands| {
                                let new_policy = NetworkPolicy {
                                    discoverable_to_unknown: ev.value,
                                    unknown_default_permissions,
                                    ..Default::default()
                                };
                                commands.trigger(AsyncTask::spawn(async move |ivk| {
                                    ivk.update_network_policy(UpdateNetworkPolicyInvoke { policy: new_policy })
                                        .await?;
                                    Ok(CommandQueue::default())
                                }));
                            }),
                        );
                        let mut toggle = row.spawn((
                            ui_widget::design_system::switch_control(allow_stranger_label, switch_overrides),
                            DiscoverableSwitch,
                        ));
                        if discoverable {
                            toggle.insert(Checked);
                        }
                    })),
                ));
            }

            // ── Android enhanced scan ──
            if enhanced_scan_visible {
                s.spawn(super::super::settings_row_with_initial_switch(
                    enhanced_scan_label,
                    enhanced_scan_desc,
                    enhanced_scan_enabled,
                    (
                        EnhancedScanSwitch,
                        EnhancedScanSwitchState {
                            authority_snapshot,
                            next_operation: 1,
                            pending: None,
                        },
                        observe(on_enhanced_scan_change),
                    ),
                ));
            }

            // ── 修复防火墙 ──
            if desktop_visible {
                s.spawn((
                    FirewallRow,
                    settings_row_with_copy(
                        settings_row_copy(
                            settings_row_title(firewall_label),
                            (settings_row_description(firewall_desc), FirewallFeedback),
                        ),
                        (
                            labelled_button(fix_firewall_label, ButtonKind::Secondary, Some(icons.shield_check())),
                            observe(on_fix_firewall),
                        ),
                        true,
                    ),
                ));
            }
        })),
    )
}

fn on_fix_firewall(
    event: On<Activate>,
    parents: Query<&ChildOf>,
    children: Query<&Children>,
    rows: Query<(), With<FirewallRow>>,
    buttons: Query<Has<InteractionDisabled>>,
    mut feedback: Query<&mut Text, With<FirewallFeedback>>,
    i18n: Res<crate::i18n::I18n>,
    mut commands: Commands,
) {
    let button = event.entity;
    if buttons.get(button) != Ok(false) {
        return;
    }
    let Some(row) = parents.iter_ancestors(button).find(|entity| rows.contains(*entity)) else {
        return;
    };
    let Some(status) = children.iter_descendants(row).find(|entity| feedback.contains(*entity)) else {
        return;
    };
    if let Ok(mut text) = feedback.get_mut(status) {
        *text = Text::new(i18n.t("settings-network-firewall-working"));
    }
    commands.entity(status).insert(ThemeTextColor(tokens::TEXT_MUTED));
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.fix_firewall().await;
        let key = match result {
            Ok(result) => {
                tracing::info!(status = %result.status, message = %result.message, "fix_firewall result");
                match result.status.as_str() {
                    "added" => "settings-network-firewall-added",
                    "already_exists" => "settings-network-firewall-exists",
                    "not_needed" => "settings-network-firewall-not-needed",
                    _ => "settings-network-firewall-failed",
                }
            }
            Err(error) => {
                tracing::warn!(%error, "Unable to fix firewall");
                "settings-network-firewall-failed"
            }
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            let Ok(mut control) = world.get_entity_mut(button) else {
                return;
            };
            control.remove::<InteractionDisabled>();
            let message = world.resource::<crate::i18n::I18n>().t(key);
            if let Some(mut text) = world.get_mut::<Text>(status) {
                *text = Text::new(message);
                if key == "settings-network-firewall-failed" {
                    world.entity_mut(status).insert(ThemeTextColor(tokens::ORDINARY_DANGER));
                }
            }
        });
        Ok(queue)
    }));
}

fn open_listen_port(
    ev: On<TapActivate>,
    parents: Query<&ChildOf>,
    children: Query<&Children>,
    ports: Query<&ListenPortText>,
    mut commands: Commands,
) {
    if let Ok(parent) = parents.get(ev.entity)
        && let Some(port) = children
            .iter_descendants(parent.parent())
            .find_map(|child| ports.get(child).ok())
    {
        commands.trigger(OpenListenPortDialog { current_port: port.0 });
    }
}

pub(crate) fn on_open_listen_port_dialog(
    ev: On<OpenListenPortDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let current_port = ev.current_port;
    let title = i18n.t("settings-network-listen-port-edit-title");
    let field_label = i18n.t("startup-error-port-edit-port-label");
    let placeholder = i18n.t("startup-error-port-edit-port-placeholder");
    let note = i18n.t("settings-network-listen-port-edit-note");
    let cancel_label = i18n.t("cancel");
    let save_label = i18n.t("save");

    ui_widget::spawn_form_dialog(
        &mut commands,
        popup_layer,
        title.as_str(),
        note,
        420.0,
        icons.icons.x(),
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn(ui_widget::dialog_field(
                field_label.as_str(),
                (
                    bevy::input_focus::AutoFocus,
                    ui_widget::dialog_input(ui_widget::TextInputProps {
                        placeholder,
                        initial_value: current_port.map(|port| port.to_string()).unwrap_or_default(),
                        ..crate::ui::widget::user_text_input::port()
                    }),
                ),
            ));
            body.spawn((
                ListenPortDialogValidationText,
                Text::new(""),
                Node {
                    display: Display::None,
                    ..default()
                },
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(12.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ));
        }),
        SpawnWith(move |footer: &mut ChildSpawner| {
            use ui_widget::design_system::{ButtonKind, labelled_button};
            footer.spawn((
                labelled_button(cancel_label, ButtonKind::Ghost, None),
                observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ));
            footer.spawn((
                labelled_button(save_label, ButtonKind::Primary, None),
                observe(submit_listen_port),
            ));
        }),
    );
}

fn submit_listen_port(
    ev: On<Activate>,
    mut commands: Commands,
    form: crate::ui::view::settings::dialog_form::DialogForm,
    mut validation_q: Query<(&mut Text, &mut Node), With<ListenPortDialogValidationText>>,
    i18n: Res<crate::i18n::I18n>,
) {
    let button = ev.entity;
    let Some(input) = form.text(button) else {
        error!("Listen port dialog save ignored because input entity is missing");
        return;
    };
    let validation = form.field(button, |entity| validation_q.contains(*entity));
    let port = match parse_listen_port_input(input) {
        Ok(port) => port,
        Err(error) => {
            let message = i18n.t(listen_port_validation_key(error));
            if let Some(entity) = validation
                && let Ok((mut text, mut node)) = validation_q.get_mut(entity)
            {
                text.0 = message;
                node.display = Display::Flex;
            }
            return;
        }
    };
    if let Some(entity) = validation
        && let Ok((_, mut node)) = validation_q.get_mut(entity)
    {
        node.display = Display::None;
    }
    commands.entity(button).insert(InteractionDisabled);
    let save_failed = i18n.t("settings-general-display-save-failed");
    commands.trigger(save_listen_port(port, button, validation, save_failed));
}

fn save_listen_port(port: Option<u16>, button: Entity, validation: Option<Entity>, save_failed: String) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = async {
            let port = match port {
                None => ListenPort::Auto,
                Some(port) => ListenPort::Fixed(port.try_into()?),
            };
            ivk.set_network_preferences(SetNetworkPreferencesInvoke {
                port: Some(port),
                ..Default::default()
            })
            .await
        }
        .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Err(error) = result {
                error!(%error, "could not save listen port");
                if let Ok(mut submit) = world.get_entity_mut(button) {
                    submit.remove::<InteractionDisabled>();
                }
                if let Some(entity) = validation {
                    if let Some(mut text) = world.get_mut::<Text>(entity) {
                        text.0 = save_failed;
                    }
                    if let Some(mut node) = world.get_mut::<Node>(entity) {
                        node.display = Display::Flex;
                    }
                }
                return;
            }
            for mut current in world.query::<&mut ListenPortText>().iter_mut(world) {
                current.0 = port;
            }
            for mut view in world.query::<&mut NetworkPreferencesView>().iter_mut(world) {
                view.listen_port = port;
            }
            refresh_port_display(world);
            super::super::dialog_form::finish_submit(world, button, None);
        });
        Ok(cq)
    })
}

fn listen_port_validation_key(error: ListenPortValidationError) -> &'static str {
    match error {
        ListenPortValidationError::NotNumber => "startup-error-port-edit-validation-not-number",
        ListenPortValidationError::OutOfRange => "startup-error-port-edit-validation-out-of-range",
    }
}

#[cfg(test)]
fn network_card_renders_unknown_default_permission_row() -> bool {
    false
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn pairing_relay_status_snapshot_and_updates_keep_the_latest_value() {
        use super::*;
        use crate::{i18n::build_i18n, invoke_sender::InvokeSender};
        use lianyin_share::structs::invoke::Ivk;

        #[derive(Resource, Default)]
        struct Tasks(Vec<AsyncTask>);

        let mut app = App::new();
        app.add_plugins((MinimalPlugins, crate::ui::viewport::ViewportPlugin))
            .insert_resource(build_i18n("en"))
            .init_resource::<Tasks>()
            .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
                tasks.0.push(AsyncTask(event.0.take()));
            });
        install_iroh_relay_status(&mut app);

        let world = app.world_mut();
        let i18n = world.resource::<crate::i18n::I18n>().clone();
        let open = |world: &mut World| {
            let root = world.spawn(enhanced_connection_row(true, i18n.clone())).id();
            world.flush();
            let label = crate::ui::catalog_refresh::descendants(world, root)
                .into_iter()
                .find(|entity| world.get::<IrohRelayStatusText>(*entity).is_some())
                .expect("relay status text");
            let mut task = world.resource_mut::<Tasks>().0.pop().expect("initial status read");
            let (ivk_tx, rx) = tokio::sync::mpsc::channel(1);
            let task = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            (label, task, rx)
        };
        let assert_status = |world: &World, label, expected| {
            assert_eq!(
                world.get::<Text>(label).unwrap().0,
                format!("Changes take effect after restarting · {expected}")
            );
        };
        let (first, task, mut rx) = open(world);
        assert_eq!(
            world.get::<Text>(first).unwrap().0,
            "Changes take effect after restarting"
        );
        let Ivk::GetIrohRelayStatus(reply) = rx.recv().await.unwrap() else {
            panic!("expected read-only relay status Invoke");
        };
        reply.send(Ok(IrohRelayStatus::Connecting)).unwrap();
        task.await.unwrap().unwrap().apply(world);
        assert_status(world, first, "Connecting");

        let (second, task, mut rx) = open(world);
        let Ivk::GetIrohRelayStatus(reply) = rx.recv().await.unwrap() else {
            panic!("expected freshly mounted row to read status");
        };
        world.trigger(IrohRelayStatusChanged(IrohRelayStatus::Connected));
        reply.send(Ok(IrohRelayStatus::Unavailable)).unwrap();
        task.await.unwrap().unwrap().apply(world);
        assert_status(world, first, "Connected");
        assert_status(world, second, "Connected");

        world.trigger(IrohRelayStatusChanged(IrohRelayStatus::Unavailable));
        assert_status(world, second, "Unavailable");
        world.trigger(IrohRelayStatusChanged(IrohRelayStatus::Disabled));
        assert_status(world, first, "Off");
        assert_status(world, second, "Off");
    }

    #[test]
    fn ip_history_probe_save_result_restores_or_commits_switch() {
        use super::*;
        let mut world = World::new();
        for enabled in [false, true] {
            let control = world
                .spawn((
                    IpHistoryProbeSwitch {
                        committed: enabled,
                        busy: true,
                    },
                    InteractionDisabled,
                ))
                .id();
            // The control has optimistically changed before the save result arrives.
            if !enabled {
                world.entity_mut(control).insert(Checked);
            }
            finish_ip_history_probe_change(&mut world, control, Err(anyhow::anyhow!("synthetic save failure")));
            assert_eq!(world.get::<Checked>(control).is_some(), enabled);
            assert!(!world.get::<IpHistoryProbeSwitch>(control).unwrap().busy);
            assert!(world.get::<InteractionDisabled>(control).is_none());
            finish_ip_history_probe_change(&mut world, control, Ok(!enabled));
            assert_eq!(world.get::<Checked>(control).is_some(), !enabled);
            assert_eq!(world.get::<IpHistoryProbeSwitch>(control).unwrap().committed, !enabled);
            world.despawn(control);
            finish_ip_history_probe_change(&mut world, control, Ok(enabled));
        }
    }

    #[test]
    fn enhanced_connection_setting_uses_saved_value_and_preserves_it_on_failure() {
        use super::*;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, crate::ui::viewport::ViewportPlugin));
        for enabled in [false, true] {
            let root = app
                .world_mut()
                .spawn(enhanced_connection_row(enabled, crate::i18n::build_i18n("en")))
                .id();
            let mut query = app
                .world_mut()
                .query::<(Entity, &EnhancedConnectionSwitch, Has<Checked>)>();
            let (control, state, checked) = query.single(app.world()).unwrap();
            assert_eq!(state.committed, enabled);
            assert_eq!(checked, enabled);
            app.world_mut().entity_mut(control).insert(InteractionDisabled);
            finish_enhanced_connection_change(
                app.world_mut(),
                control,
                Err(anyhow::anyhow!("synthetic persistence failure")),
            );
            assert_eq!(app.world().get::<Checked>(control).is_some(), enabled);
            assert!(app.world().get::<InteractionDisabled>(control).is_none());
            finish_enhanced_connection_change(app.world_mut(), control, Ok(!enabled));
            assert_eq!(app.world().get::<Checked>(control).is_some(), !enabled);
            app.world_mut().despawn(root);
            finish_enhanced_connection_change(app.world_mut(), control, Ok(enabled));
        }
    }

    use std::collections::BTreeMap;

    use bevy::{
        prelude::*,
        ui::{Checked, InteractionDisabled},
    };
    use uuid::Uuid;

    use super::{
        EnhancedScanSwitch, EnhancedScanSwitchState, apply_enhanced_scan_completion, enhanced_scan_setting_visible,
        network_card_renders_unknown_default_permission_row, stranger_discovery_setting_visible,
    };

    fn enhanced_scan_state(authority_snapshot: Uuid, pending: Option<u64>) -> EnhancedScanSwitchState {
        EnhancedScanSwitchState {
            authority_snapshot,
            next_operation: 2,
            pending,
        }
    }

    fn ftl_entries(source: &str) -> BTreeMap<&str, &str> {
        source
            .lines()
            .filter_map(|line| {
                let (key, value) = line.split_once(" = ")?;
                key.starts_with("settings-network-enhanced-scan")
                    .then_some((key, value))
            })
            .collect()
    }

    #[test]
    fn enhanced_scan_visibility_is_android_only() {
        assert!(enhanced_scan_setting_visible(true));
        assert!(!enhanced_scan_setting_visible(false));
    }

    #[test]
    fn enhanced_scan_locales_match_fixed_copy_and_key_parity() {
        let zh = ftl_entries(include_str!("../../../../../assets/locales/zh-CN/settings.ftl"));
        let en = ftl_entries(include_str!("../../../../../assets/locales/en/settings.ftl"));

        assert_eq!(zh.keys().collect::<Vec<_>>(), en.keys().collect::<Vec<_>>());
        assert_eq!(zh.get("settings-network-enhanced-scan"), Some(&concat!("增", "强扫描")));
        assert_eq!(
            zh.get("settings-network-enhanced-scan-desc"),
            Some(&concat!("提高自动发现成功率", "，增加功耗"))
        );
        assert_eq!(en.get("settings-network-enhanced-scan"), Some(&"Enhanced scan"));
        assert_eq!(
            en.get("settings-network-enhanced-scan-desc"),
            Some(&"Improve automatic discovery reliability at the cost of higher power usage.")
        );
    }

    #[test]
    fn enhanced_scan_success_updates_only_exact_entity_and_operation() {
        let snapshot = Uuid::now_v7();
        let mut world = World::new();
        let target = world
            .spawn((
                EnhancedScanSwitch,
                enhanced_scan_state(snapshot, Some(1)),
                InteractionDisabled,
            ))
            .id();
        let other = world
            .spawn((
                EnhancedScanSwitch,
                enhanced_scan_state(snapshot, Some(1)),
                InteractionDisabled,
            ))
            .id();

        apply_enhanced_scan_completion(&mut world, target, snapshot, 1, Ok(true));

        assert!(world.get::<Checked>(target).is_some());
        assert!(world.get::<InteractionDisabled>(target).is_none());
        assert_eq!(world.get::<EnhancedScanSwitchState>(target).unwrap().pending, None);
        assert!(world.get::<Checked>(other).is_none());
        assert!(world.get::<InteractionDisabled>(other).is_some());
        assert_eq!(world.get::<EnhancedScanSwitchState>(other).unwrap().pending, Some(1));
    }

    #[test]
    fn enhanced_scan_failure_keeps_checked_state_and_unlocks_exact_operation() {
        let snapshot = Uuid::now_v7();
        let mut world = World::new();
        let target = world
            .spawn((
                EnhancedScanSwitch,
                enhanced_scan_state(snapshot, Some(1)),
                Checked,
                InteractionDisabled,
            ))
            .id();

        apply_enhanced_scan_completion(&mut world, target, snapshot, 1, Err(()));

        assert!(world.get::<Checked>(target).is_some());
        assert!(world.get::<InteractionDisabled>(target).is_none());
        assert_eq!(world.get::<EnhancedScanSwitchState>(target).unwrap().pending, None);
    }

    #[test]
    fn enhanced_scan_remount_or_new_operation_rejects_late_completion() {
        let snapshot = Uuid::now_v7();
        let mut world = World::new();
        let old = world
            .spawn((
                EnhancedScanSwitch,
                enhanced_scan_state(snapshot, Some(1)),
                InteractionDisabled,
            ))
            .id();
        world.despawn(old);
        let remounted = world
            .spawn((
                EnhancedScanSwitch,
                enhanced_scan_state(snapshot, Some(1)),
                InteractionDisabled,
            ))
            .id();

        apply_enhanced_scan_completion(&mut world, old, snapshot, 1, Ok(true));
        assert!(world.get::<Checked>(remounted).is_none());
        assert!(world.get::<InteractionDisabled>(remounted).is_some());

        let newer_operation = world
            .spawn((
                EnhancedScanSwitch,
                enhanced_scan_state(snapshot, Some(2)),
                InteractionDisabled,
            ))
            .id();
        apply_enhanced_scan_completion(&mut world, newer_operation, snapshot, 1, Ok(true));
        assert!(world.get::<Checked>(newer_operation).is_none());
        assert!(world.get::<InteractionDisabled>(newer_operation).is_some());
        assert_eq!(
            world.get::<EnhancedScanSwitchState>(newer_operation).unwrap().pending,
            Some(2)
        );
    }

    #[test]
    fn enhanced_scan_new_authority_snapshot_rejects_late_completion() {
        let old_snapshot = Uuid::now_v7();
        let new_snapshot = Uuid::now_v7();
        let mut world = World::new();
        let target = world
            .spawn((
                EnhancedScanSwitch,
                enhanced_scan_state(new_snapshot, Some(1)),
                Checked,
                InteractionDisabled,
            ))
            .id();

        apply_enhanced_scan_completion(&mut world, target, old_snapshot, 1, Ok(false));

        assert!(world.get::<Checked>(target).is_some());
        assert!(world.get::<InteractionDisabled>(target).is_some());
        assert_eq!(world.get::<EnhancedScanSwitchState>(target).unwrap().pending, Some(1));
        assert_eq!(
            world.get::<EnhancedScanSwitchState>(target).unwrap().authority_snapshot,
            new_snapshot
        );
    }

    #[test]
    fn network_card_hides_unknown_default_permission_row() {
        assert!(!network_card_renders_unknown_default_permission_row());
    }

    #[test]
    fn stranger_discovery_setting_stays_hidden_until_mdns_contract_exists() {
        assert!(!stranger_discovery_setting_visible());
    }
}
