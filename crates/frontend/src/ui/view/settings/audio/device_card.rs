use std::collections::{HashMap, HashSet};

use crate::{
    emit_handler::DeviceRestoreRefreshState,
    plugin::{
        AsyncTask,
        svg_icon::{ResSvgIcons, SvgIconsArc},
    },
    ui::{
        popup::PopupLayer,
        ui_event::{DeviceRestoreChanged, DevicesChanged, WarningEvent},
    },
};
use bevy::{
    ecs::{
        relationship::{RelatedSpawner, Relationship},
        spawn::SpawnWith,
        world::CommandQueue,
    },
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{Activate, ValueChange, checkbox_self_update, observe},
};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use lianyin_share::{
    EndpointId,
    structs::{
        emit::{DeviceRestoreChangeScope, DeviceRestoreChangedMsg},
        invoke::{
            CancelRemoteClaimRequestInvoke, CancelRemoteClaimRequestReturn, ClaimDeviceInvoke,
            DeviceOwnerMutationOutcome, ForceReleaseDeviceInvoke, ForceRevokeDeviceSharingInvoke, InvokeSenderTrait,
            ReleaseDeviceInvoke, ReleaseRemoteClaimInvoke, RequestRemoteClaimInvoke, RequestRemoteClaimReturn,
            SetDeviceAutoRestoreInvoke, SetDeviceEnabledInvoke,
        },
        player_state::{AudioDeviceInfoSerializable, DeviceId, DeviceOccupancy, DeviceRevocationState, DeviceStatus},
    },
};
use ui_widget::{TapActivate, ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, tokens};

use super::{audio_device_display_name, audio_occupancy_label, audio_source_label, audio_status_label};

// 当前启用/禁用合同不会立即停播或解绑，远端设备也没有完整 mutation 链；上线前隐藏该入口。
const SHOW_DEVICE_STATUS_TOGGLE: bool = false;

#[derive(Clone)]
enum ClaimActionKind {
    LocalClaim,
    LocalRelease,
    LocalForceReleaseOccupancy {
        device_name: String,
        remote_owner: String,
        expected_share_revision: u64,
        occupant_endpoint_id: EndpointId,
        occupant_claim_request_id: Option<uuid::Uuid>,
        allow_auto_restore: bool,
    },
    LocalRevokeSharingRelations {
        device_name: String,
        expected_share_revision: u64,
    },
    RemoteClaim(String),
    RemoteRelease(String),
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerPrimaryAction {
    Claim,
    Release,
    ForceReleaseOccupancy,
    RetryForceRevoke,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerMutationKind {
    AutoRestore,
    ForceReleaseOccupancy,
    RevokeSharingRelations,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnerDeviceControls {
    auto_mutation_enabled: bool,
    share_mutation_enabled: bool,
    primary_action: Option<OwnerPrimaryAction>,
}

fn apply_owner_mutation_outcome(
    world: &mut World,
    scope: DeviceRestoreChangeScope,
    generation: u64,
    outcome: DeviceOwnerMutationOutcome,
    mutation_kind: OwnerMutationKind,
) {
    if mutation_kind == OwnerMutationKind::AutoRestore
        && let DeviceOwnerMutationOutcome::Committed { device } = &outcome
    {
        let Some(mut refresh_state) = world.get_resource_mut::<DeviceRestoreRefreshState>() else {
            return;
        };
        if !refresh_state.finish_mutation(&scope, generation) {
            return;
        }
        drop(refresh_state);
        let refreshed = refresh_matching_device_settings_dialog(world, &scope, Some(device));
        if refreshed.card {
            return;
        }
        let Some(mut refresh_state) = world.get_resource_mut::<DeviceRestoreRefreshState>() else {
            return;
        };
        let Some(refresh_generation) = refresh_state.reserve(&scope) else {
            drop(refresh_state);
            world.commands().trigger(DevicesChanged);
            return;
        };
        drop(refresh_state);
        world.commands().trigger(DeviceRestoreChanged {
            message: DeviceRestoreChangedMsg {
                scope,
                share_revision: device.share_revision,
            },
            refresh_generation,
        });
        return;
    }

    let revision_hint = match &outcome {
        DeviceOwnerMutationOutcome::Committed { device } => device.share_revision,
        DeviceOwnerMutationOutcome::Conflict { current_share_revision } => *current_share_revision,
        DeviceOwnerMutationOutcome::SuspendedRetryable { .. } => 0,
    };
    let Some(mut refresh_state) = world.get_resource_mut::<DeviceRestoreRefreshState>() else {
        return;
    };
    if mutation_kind == OwnerMutationKind::RevokeSharingRelations {
        let current = if matches!(outcome, DeviceOwnerMutationOutcome::SuspendedRetryable { .. }) {
            refresh_state.mark_force_revoke_retryable(&scope, generation)
        } else {
            refresh_state.clear_force_revoke_retryable(&scope, generation)
        };
        if !current {
            return;
        }
    }
    if !refresh_state.finish_mutation(&scope, generation) {
        return;
    }
    let Some(refresh_generation) = refresh_state.reserve(&scope) else {
        drop(refresh_state);
        world.commands().trigger(DevicesChanged);
        return;
    };
    drop(refresh_state);
    world.commands().trigger(DeviceRestoreChanged {
        message: DeviceRestoreChangedMsg {
            scope,
            share_revision: revision_hint,
        },
        refresh_generation,
    });
}

fn apply_owner_mutation_invoke_error(
    world: &mut World,
    scope: DeviceRestoreChangeScope,
    generation: u64,
    mutation_kind: OwnerMutationKind,
) {
    let Some(mut refresh_state) = world.get_resource_mut::<DeviceRestoreRefreshState>() else {
        return;
    };
    if mutation_kind == OwnerMutationKind::RevokeSharingRelations
        && !refresh_state.mark_force_revoke_retryable(&scope, generation)
    {
        return;
    }
    if !refresh_state.finish_mutation(&scope, generation) {
        return;
    }
    let refresh_generation = refresh_state.reserve(&scope);
    drop(refresh_state);

    world.commands().trigger(WarningEvent {
        i18n_key: "settings-audio-device-mutation-failed".to_string(),
        args: Default::default(),
    });
    let Some(refresh_generation) = refresh_generation else {
        world.commands().trigger(DevicesChanged);
        return;
    };
    world.commands().trigger(DeviceRestoreChanged {
        message: DeviceRestoreChangedMsg {
            scope,
            share_revision: 0,
        },
        refresh_generation,
    });
}

#[cfg(test)]
fn owner_device_controls(device: &AudioDeviceInfoSerializable, force_revoke_retryable: bool) -> OwnerDeviceControls {
    if device.endpoint_id.is_some() {
        return OwnerDeviceControls {
            auto_mutation_enabled: false,
            share_mutation_enabled: false,
            primary_action: None,
        };
    }
    if device.revocation_state == DeviceRevocationState::Revoking {
        return OwnerDeviceControls {
            auto_mutation_enabled: false,
            share_mutation_enabled: false,
            primary_action: force_revoke_retryable.then_some(OwnerPrimaryAction::RetryForceRevoke),
        };
    }

    let primary_action = match device.occupancy {
        DeviceOccupancy::Free => OwnerPrimaryAction::Claim,
        DeviceOccupancy::OccupiedSelf => OwnerPrimaryAction::Release,
        DeviceOccupancy::OccupiedOther { .. } => OwnerPrimaryAction::ForceReleaseOccupancy,
    };
    OwnerDeviceControls {
        auto_mutation_enabled: true,
        share_mutation_enabled: true,
        primary_action: Some(primary_action),
    }
}

fn owner_dangerous_revoke_visible(device: &AudioDeviceInfoSerializable) -> bool {
    device.endpoint_id.is_none() && device.revocation_state != DeviceRevocationState::Revoking
}

// ─── 设备卡片 ───────────────────────────────────────────────────────────────
//
// 原型布局：
//   ┌───────────────────────────────────┐
//   │  [●]  设备名  [✎]        [⚙] ←  │  右上角：设备设置按钮（绝对定位）
//   │       原始名称                    │  （有昵称时显示）
//   │  [本地]  播放中  已独占           │  元信息标签行
//   └───────────────────────────────────┘
//
// 点击 ⚙ 弹出设备设置对话框，包含：启用/禁用开关、占用控制按钮

/// 打开设备设置弹窗的事件
#[derive(Event)]
pub(crate) struct OpenDeviceSettingsDialog {
    viewer: EndpointId,
    device: AudioDeviceInfoSerializable,
    force_revoke_retryable: bool,
    above: Option<i32>,
}

#[derive(Event, Clone)]
pub(crate) struct OpenForceReleaseDialog {
    device_id: DeviceId,
    device_instance_id: Option<String>,
    device_name: String,
    expected_share_revision: u64,
    action: OwnerStrongAction,
}

#[derive(Clone)]
enum OwnerStrongAction {
    ForceReleaseOccupancy {
        remote_owner: String,
        occupant_endpoint_id: EndpointId,
        occupant_claim_request_id: Option<uuid::Uuid>,
        allow_auto_restore: bool,
    },
    RevokeSharingRelations,
}

#[derive(Event, Clone)]
pub(crate) struct OpenRemoteClaimPendingDialog {
    endpoint_id: String,
    request_id: uuid::Uuid,
    expires_at_ms: i64,
}

#[derive(Component, Clone)]
pub(crate) struct DeviceSettingsDialogState {
    device_id: DeviceId,
    device_instance_id: Option<String>,
    refresh_token: uuid::Uuid,
    in_flight: Option<uuid::Uuid>,
    dirty: bool,
}

#[derive(Resource, Default)]
pub(crate) struct DeviceSettingsDialogOpenGate {
    pending: bool,
}

#[derive(Component)]
pub(crate) struct DeviceCardState {
    device_id: DeviceId,
    device_instance_id: Option<String>,
}

// Current card/action data. The settings button reads it when activated.
#[derive(Component)]
pub(super) struct DeviceProjectionView {
    pub(super) viewer: EndpointId,
    pub(super) device: AudioDeviceInfoSerializable,
    force_revoke_retryable: bool,
}

#[derive(Component)]
pub(super) struct OutputAddToZoneButton(pub(super) Entity);

impl DeviceProjectionView {
    fn matches(&self, viewer: EndpointId, device: &AudioDeviceInfoSerializable, force_revoke_retryable: bool) -> bool {
        self.viewer == viewer && self.device == *device && self.force_revoke_retryable == force_revoke_retryable
    }
}

#[derive(Component)]
pub(crate) struct AudioDeviceList;

#[derive(Component)]
struct OwnerStrongActionDialog;

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
enum OwnerStrongActionCloseControl {
    Backdrop,
    CloseButton,
    Cancel,
    Confirm,
}

#[derive(Component)]
pub(crate) struct RetiredDeviceProjection {
    cleanup_armed: bool,
    root: bool,
}

#[derive(Component)]
struct DeviceAutoRestoreToggle {
    device_id: DeviceId,
    expected_share_revision: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeviceProjectionRefresh {
    pub(crate) card: bool,
    pub(crate) dialog: bool,
}

#[derive(Component, Clone, Copy)]
enum DeviceCardPart {
    StatusDot,
    DisplayName,
    OriginalName,
    StatusLabel,
    OccupancyLabel,
}

#[derive(Component)]
enum DeviceProviderLabel {
    Name,
    Count,
}

#[derive(Component, Clone, Copy)]
struct DeviceProviderGroup {
    endpoint: Option<EndpointId>,
    heading: Entity,
    rows: Entity,
}

fn group_devices(devices: Vec<AudioDeviceInfoSerializable>) -> Vec<Vec<AudioDeviceInfoSerializable>> {
    let mut groups: HashMap<_, Vec<_>> = HashMap::new();
    for device in devices {
        groups.entry(device.endpoint_id).or_default().push(device);
    }
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by(|a, b| {
        let a = &a[0];
        let b = &b[0];
        (
            a.endpoint_id.is_some(),
            a.client_name.as_deref().unwrap_or(""),
            a.endpoint_id,
        )
            .cmp(&(
                b.endpoint_id.is_some(),
                b.client_name.as_deref().unwrap_or(""),
                b.endpoint_id,
            ))
    });
    groups
}

fn revocation_label(retryable: bool) -> &'static str {
    if retryable {
        "settings-audio-revoking-incomplete"
    } else {
        "settings-audio-revoking"
    }
}

fn output_sharing_label(
    i18n: &crate::i18n::I18n,
    device: &AudioDeviceInfoSerializable,
    viewer: EndpointId,
    retryable: bool,
) -> String {
    if device.revocation_state == DeviceRevocationState::Revoking {
        i18n.t(revocation_label(retryable))
    } else {
        audio_occupancy_label(i18n, device, viewer)
    }
}

fn provider_heading(
    device: &AudioDeviceInfoSerializable,
    icons: &SvgIconsArc,
    i18n: &crate::i18n::I18n,
) -> impl Bundle {
    let name = audio_source_label(i18n, device.client_name.as_deref());
    (
        ClassList::new("ordinary-output-heading"),
        Node::default(),
        children![
            (
                icons.monitor(),
                Node {
                    width: Val::Px(16.0),
                    height: Val::Px(16.0),
                    align_self: AlignSelf::Center,
                    flex_shrink: 0.0,
                    ..default()
                },
                ThemeTextColor(tokens::ZONE_SECONDARY)
            ),
            (
                DeviceProviderLabel::Name,
                ui_widget::design_system::wrapping_label(name, "ordinary-output-heading-name")
            ),
            (
                DeviceProviderLabel::Count,
                Text::default(),
                Node {
                    flex_shrink: 0.,
                    ..default()
                },
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    ..default()
                },
                ThemeTextColor(tokens::ZONE_MUTED)
            ),
        ],
    )
}

fn spawn_provider_group(
    world: &mut World,
    device: &AudioDeviceInfoSerializable,
    icons: &SvgIconsArc,
    i18n: &crate::i18n::I18n,
) -> (Entity, DeviceProviderGroup) {
    let heading = world.spawn(provider_heading(device, icons, i18n)).id();
    let rows = world
        .spawn((
            ClassList::new("ordinary-output-group"),
            Node {
                flex_direction: FlexDirection::Column,
                width: Val::Percent(100.0),
                min_width: Val::ZERO,
                flex_shrink: 0.0,
                ..default()
            },
            ThemeBackgroundColor(tokens::BG_CARD),
        ))
        .id();
    let group = DeviceProviderGroup {
        endpoint: device.endpoint_id,
        heading,
        rows,
    };
    let entity = world
        .spawn((
            group,
            ClassList::new("ordinary-output-provider"),
            Node {
                flex_direction: FlexDirection::Column,
                width: Val::Percent(100.0),
                flex_shrink: 0.0,
                ..default()
            },
        ))
        .add_children(&[heading, rows])
        .id();
    (entity, group)
}

fn device_card_bundle(
    viewer: EndpointId,
    device: AudioDeviceInfoSerializable,
    force_revoke_retryable: bool,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let display_name = audio_device_display_name(&device);
    (
        Name::new(format!("Device Card: {display_name}")),
        ClassList::new("ordinary-output-row"),
        DeviceCardState {
            device_id: device.id.clone(),
            device_instance_id: device.device_instance_id.clone(),
        },
        DeviceProjectionView {
            viewer,
            device: device.clone(),
            force_revoke_retryable,
        },
        Node {
            width: percent(100),
            min_width: px(0),
            flex_shrink: 0.,
            ..default()
        },
        ThemeBorderColor(tokens::BORDER),
        Children::spawn(SpawnWith(move |row: &mut RelatedSpawner<ChildOf>| {
            let owner = row.target_entity();
            let preview = crate::local_preview(row.world_mut());
            row.spawn((
                ClassList::new("ordinary-output-icon"),
                icons.speaker(),
                Node {
                    width: px(18),
                    height: px(18),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_MUTED),
            ));
            row.spawn((
                ClassList::new("ordinary-output-copy"),
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: px(3),
                    min_width: px(0),
                    ..default()
                },
                children![
                    (
                        DeviceCardPart::DisplayName,
                        Text::new(super::audio_device_name(&device).to_owned()),
                        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                        ui_widget::ui_text_font(15.).with_font_weight(bevy::text::FontWeight(550)),
                        bevy::text::LineHeight::Px(20.),
                        output_name_color(&device)
                    ),
                    (
                        DeviceCardPart::OriginalName,
                        Text::new(device.name.clone()),
                        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                        Node {
                            display: if has_output_alias(&device) {
                                Display::Flex
                            } else {
                                Display::None
                            },
                            ..default()
                        },
                        ui_widget::ui_text_font(12.),
                        ThemeTextColor(tokens::ZONE_MUTED)
                    ),
                    super::zone_add_device::relation_label(device.id.clone()),
                ],
            ));
            row.spawn((
                ClassList::new("ordinary-output-state"),
                Node {
                    min_width: px(0),
                    align_items: AlignItems::Center,
                    ..default()
                },
                children![
                    (
                        Node {
                            align_items: AlignItems::Center,
                            column_gap: px(6),
                            min_width: px(0),
                            ..default()
                        },
                        children![
                            (
                                DeviceCardPart::StatusDot,
                                Node {
                                    width: px(6),
                                    height: px(6),
                                    flex_shrink: 0.,
                                    border_radius: BorderRadius::MAX,
                                    ..default()
                                },
                                output_status_color(device.status)
                            ),
                            (
                                DeviceCardPart::StatusLabel,
                                ClassList::new("ordinary-output-label"),
                                Text::new(audio_status_label(&i18n, device.status)),
                                TextLayout::no_wrap(),
                                ThemeTextColor(tokens::TEXT_MUTED)
                            )
                        ]
                    ),
                    (
                        Node {
                            flex_direction: FlexDirection::Column,
                            min_width: px(0),
                            ..default()
                        },
                        children![(
                            DeviceCardPart::OccupancyLabel,
                            ClassList::new("ordinary-output-label"),
                            Node {
                                display: if preview { Display::None } else { Display::Flex },
                                min_width: px(0),
                                ..default()
                            },
                            Text::new(output_sharing_label(&i18n, &device, viewer, force_revoke_retryable)),
                            TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                            ThemeTextColor(tokens::TEXT_MUTED),
                        )]
                    )
                ],
            ));
            row.spawn((OutputAddToZoneButton(owner), output_add_to_zone_button(owner, &i18n)));
            row.spawn(device_settings_btn(
                owner,
                icons,
                i18n.t("settings-audio-device-settings-tab"),
            ));
        })),
    )
}

fn has_output_alias(device: &AudioDeviceInfoSerializable) -> bool {
    super::audio_device_name(device) != device.name
}

fn output_name_color(device: &AudioDeviceInfoSerializable) -> ThemeTextColor {
    ThemeTextColor(if device.enabled {
        tokens::ZONE_TEXT
    } else {
        tokens::ZONE_MUTED
    })
}

fn output_status_color(status: DeviceStatus) -> ThemeBackgroundColor {
    ThemeBackgroundColor(match status {
        DeviceStatus::Playing | DeviceStatus::Ready => tokens::ZONE_SUCCESS,
        DeviceStatus::Connected | DeviceStatus::Opening | DeviceStatus::Recovering => tokens::ZONE_ACCENT,
        DeviceStatus::Error => tokens::ZONE_DANGER,
        DeviceStatus::Disconnected => tokens::ZONE_MUTED,
    })
}

/// 设备设置按钮。
fn device_settings_btn(owner: Entity, icons: SvgIconsArc, label: String) -> impl Bundle {
    use ui_widget::design_system::{ButtonKind, button_icon, icon_button_root};
    (
        Name::new("Device Settings Btn"),
        Node::default(),
        icon_button_root(label, ButtonKind::Ghost),
        children![button_icon(icons.settings_2())],
        observe(
            move |_: On<TapActivate>,
                  cards: Query<&DeviceProjectionView, (With<DeviceCardState>, Without<RetiredDeviceProjection>)>,
                  mut commands: Commands| {
                let Ok(view) = cards.get(owner) else {
                    return;
                };
                commands.trigger(OpenDeviceSettingsDialog {
                    viewer: view.viewer,
                    device: view.device.clone(),
                    force_revoke_retryable: view.force_revoke_retryable,
                    above: None,
                });
            },
        ),
    )
}

/// 打开设备设置弹窗
pub(crate) fn on_open_device_settings_dialog(
    ev: On<OpenDeviceSettingsDialog>,
    mut commands: Commands,
    popup_layers: Query<Entity, With<PopupLayer>>,
    dialog_states: Query<(), (With<DeviceSettingsDialogState>, Without<RetiredDeviceProjection>)>,
    mut open_gate: ResMut<DeviceSettingsDialogOpenGate>,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };
    if open_gate.pending || !dialog_states.is_empty() {
        return;
    }
    open_gate.pending = true;

    spawn_device_settings_dialog(
        ev.viewer,
        &mut commands,
        popup_layer,
        ev.device.clone(),
        ev.force_revoke_retryable,
        icons.icons.clone(),
        i18n.clone(),
        0,
        ev.above,
    );
}

pub(crate) fn clear_device_settings_dialog_open_gate(mut open_gate: ResMut<DeviceSettingsDialogOpenGate>) {
    open_gate.pending = false;
}

fn spawn_device_settings_dialog(
    viewer: EndpointId,
    commands: &mut Commands,
    popup_layer: Entity,
    device: AudioDeviceInfoSerializable,
    force_revoke_retryable: bool,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
    active_tab: usize,
    above: Option<i32>,
) {
    use crate::ui::widget::section_tabs::{SectionTabPanel, SectionTabs};
    let active_tab = active_tab.min(1);
    let title = super::audio_device_name(&device).to_owned();
    let close = icons.x();
    let subtitle = format!(
        "{} · {}",
        i18n.t("zone-clients-output"),
        audio_source_label(&i18n, device.client_name.as_deref())
    );
    let done = i18n.t("done");
    let close_label = i18n.t("close");
    let back = above.map(|_| (icons.chevron_left(), i18n.t("musiclist-detail-back")));
    let body = SpawnWith(move |body: &mut ChildSpawner| {
        let owner = body.target_entity();
        let projection = body
            .spawn((
                Name::new("device_settings_dialog_state"),
                DeviceProjectionView {
                    viewer,
                    device: device.clone(),
                    force_revoke_retryable,
                },
                DeviceSettingsDialogState {
                    device_id: device.id.clone(),
                    device_instance_id: device.device_instance_id.clone(),
                    refresh_token: uuid::Uuid::now_v7(),
                    in_flight: None,
                    dirty: false,
                },
            ))
            .id();
        // The settings tab controls sharing and recovery of remote relationships.
        let local_preview = crate::local_preview(body.world_mut());
        if !local_preview {
            body.spawn((
                SectionTabs(owner),
                ClassList::new("ly-tabs"),
                ui_widget::underline_tab_bar(
                    vec![
                        (i18n.t("settings-audio-device-usage-tab"), None),
                        (i18n.t("settings-audio-device-settings-tab"), None),
                    ],
                    active_tab,
                ),
            ));
        }
        body.spawn((
            SectionTabPanel { owner, index: 0 },
            ClassList::new("output-details-content"),
            Node {
                display: if local_preview || active_tab == 0 {
                    Display::Flex
                } else {
                    Display::None
                },
                flex_direction: FlexDirection::Column,
                width: percent(100),
                min_width: px(0),
                row_gap: px(0),
                ..default()
            },
            device_usage_contents(
                viewer,
                device.clone(),
                local_preview,
                force_revoke_retryable,
                i18n.clone(),
                projection,
            ),
        ));
        if local_preview {
            return;
        }
        body.spawn((
            SectionTabPanel { owner, index: 1 },
            ClassList::new("output-settings-group"),
            Node {
                display: if active_tab == 1 { Display::Flex } else { Display::None },
                flex_direction: FlexDirection::Column,
                width: percent(100),
                min_width: px(0),
                row_gap: px(0),
                ..default()
            },
            device_settings_contents(viewer, device, force_revoke_retryable, i18n),
        ));
    });
    let (root, panel, slots) = ui_widget::spawn_dialog_slots(commands, popup_layer, 540.);
    commands
        .entity(panel)
        .insert(ClassList::new("dialog ly-standard-dialog output-details"));
    if let Some(z) = above {
        commands.entity(root).insert(GlobalZIndex(z));
    }
    commands.entity(slots.header).with_children(move |header| {
        if let Some((icon, label)) = back {
            header.spawn(ui_widget::design_system::dialog_close_button(Some(label), icon));
        }
        header.spawn(ui_widget::dialog_heading_copy(title, Some(subtitle)));
        header.spawn(ui_widget::design_system::dialog_close_button(Some(close_label), close));
    });
    commands.entity(slots.body).insert(Children::spawn(body));
    commands.entity(slots.footer).with_child((
        ui_widget::design_system::touch_button(done.into(), ui_widget::design_system::ButtonKind::Secondary, None),
        observe(|event: On<TapActivate>, mut commands: Commands| {
            commands.trigger(ui_widget::RequestDialogClose {
                entity: event.event_target(),
            });
        }),
    ));
}

fn device_usage_contents(
    viewer: EndpointId,
    device: AudioDeviceInfoSerializable,
    local_preview: bool,
    force_revoke_retryable: bool,
    i18n: crate::i18n::I18n,
    projection: Entity,
) -> impl Bundle {
    let device_id = device.id.clone();
    let is_remote = device.endpoint_id.is_some();
    let claim_allowed = device.claim_allowed;
    let endpoint_id = device.endpoint_id.map(|id| id.to_string());
    let device_instance_id = device.device_instance_id.clone();
    let occupancy = device.occupancy.clone();
    let display_name = device_confirmation_name(&device);
    let remote_owner = device.remote_owner.clone();
    let allow_auto_restore = device.allow_auto_restore;
    let share_revision = device.share_revision;
    let revoking = device.revocation_state == DeviceRevocationState::Revoking;
    let occupancy_title = i18n.t("settings-audio-device-occupancy");
    let occupancy_value = audio_occupancy_label(&i18n, &device, viewer);
    let i18n = i18n.clone();
    let output_add_owner = (!super::zone_add_device::blocked(viewer, &device)).then_some(projection);
    let default_zone = (!is_remote && device.is_default).then(|| lianyin_share::structs::zone_control::ZoneTarget {
        host_endpoint_id: viewer,
        zone_id: lianyin_share::structs::player_state::DEFAULT_ZONE_ID.into(),
    });

    Children::spawn(SpawnWith(move |body: &mut RelatedSpawner<ChildOf>| {
        body.spawn(ui_widget::design_system::wrapping_label(
            audio_status_label(&i18n, device.status),
            "output-status-note",
        ));
        if revoking && !local_preview {
            body.spawn(device_claim_label_row(
                i18n.t(revocation_label(force_revoke_retryable)),
                i18n.t("settings-audio-revoking-desc"),
            ));
        } else if !local_preview {
            match (is_remote, occupancy.clone(), endpoint_id.clone()) {
                (false, DeviceOccupancy::Free, _) => {
                    body.spawn(device_claim_row(
                        occupancy_title.clone(),
                        occupancy_value.clone(),
                        claim_action_button(
                            i18n.t("settings-audio-claim-local"),
                            device_id.clone(),
                            device_instance_id.clone(),
                            ClaimActionKind::LocalClaim,
                        ),
                    ));
                }
                (false, DeviceOccupancy::OccupiedSelf, _) => {
                    body.spawn(device_claim_row(
                        occupancy_title.clone(),
                        occupancy_value.clone(),
                        claim_action_button(
                            i18n.t("settings-audio-release-local"),
                            device_id.clone(),
                            device_instance_id.clone(),
                            ClaimActionKind::LocalRelease,
                        ),
                    ));
                }
                (
                    false,
                    DeviceOccupancy::OccupiedOther {
                        owner_endpoint,
                        claim_request_id,
                        ..
                    },
                    _,
                ) => {
                    body.spawn(device_claim_row(
                        occupancy_title.clone(),
                        occupancy_value.clone(),
                        claim_action_button(
                            i18n.t("settings-audio-force-release"),
                            device_id.clone(),
                            device_instance_id.clone(),
                            ClaimActionKind::LocalForceReleaseOccupancy {
                                device_name: display_name.clone(),
                                remote_owner: remote_owner.clone().unwrap_or_else(|| owner_endpoint.to_string()),
                                expected_share_revision: share_revision,
                                occupant_endpoint_id: owner_endpoint,
                                occupant_claim_request_id: claim_request_id,
                                allow_auto_restore,
                            },
                        ),
                    ));
                }
                (true, DeviceOccupancy::Free, Some(endpoint_id)) if claim_allowed => {
                    body.spawn(device_claim_row(
                        occupancy_title.clone(),
                        occupancy_value.clone(),
                        claim_action_button(
                            i18n.t("settings-audio-claim-remote"),
                            device_id.clone(),
                            device_instance_id.clone(),
                            ClaimActionKind::RemoteClaim(endpoint_id),
                        ),
                    ));
                }
                (true, DeviceOccupancy::OccupiedOther { owner_endpoint, .. }, Some(endpoint_id))
                    if claim_allowed && owner_endpoint == viewer =>
                {
                    body.spawn(device_claim_row(
                        occupancy_title.clone(),
                        occupancy_value.clone(),
                        claim_action_button(
                            i18n.t("settings-audio-release-remote"),
                            device_id.clone(),
                            device_instance_id.clone(),
                            ClaimActionKind::RemoteRelease(endpoint_id),
                        ),
                    ));
                }
                (true, DeviceOccupancy::OccupiedSelf, _) | (true, _, None) | (true, _, _) => {
                    body.spawn(device_claim_label_row(occupancy_title.clone(), occupancy_value.clone()));
                }
            }
        }
        body.spawn(ui_widget::design_system::wrapping_label(
            i18n.t("settings-audio-device-zones"),
            "output-details-title",
        ));
        body.spawn(crate::ui::widget::zone_members::device_usage_row(
            device_id,
            i18n.t("zone-clients-loading"),
            output_add_owner,
            default_zone,
            viewer,
        ));
    }))
}

fn device_settings_contents(
    _viewer: EndpointId,
    device: AudioDeviceInfoSerializable,
    force_revoke_retryable: bool,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let device_id = device.id.clone();
    let is_enabled = device.enabled;
    let is_remote = device.endpoint_id.is_some();
    let device_instance_id = device.device_instance_id.clone();
    let display_name = device_confirmation_name(&device);
    let allow_auto_restore = device.allow_auto_restore;
    let share_revision = device.share_revision;
    let revoking = device.revocation_state == DeviceRevocationState::Revoking;
    let device_status_label = i18n.t("settings-audio-device-status");
    let i18n = i18n.clone();

    Children::spawn(SpawnWith(move |body: &mut RelatedSpawner<ChildOf>| {
        // ── 启用/禁用开关（保留实现，当前全平台隐藏） ──
        if SHOW_DEVICE_STATUS_TOGGLE {
            body.spawn((
                Node {
                    align_items: AlignItems::Center,
                    justify_content: JustifyContent::SpaceBetween,
                    ..default()
                },
                children![
                    (
                        Text::new(device_status_label.clone()),
                        TextFont {
                            font_size: bevy::text::FontSize::Px(12.0),
                            ..default()
                        },
                        ThemeTextColor(tokens::ZONE_SECONDARY),
                    ),
                    device_toggle_widget(device_status_label.clone(), device_id.clone(), is_enabled),
                ],
            ));
        }

        if !is_remote {
            let label = i18n.t("settings-audio-auto-restore");
            body.spawn(crate::ui::widget::setting_row::settings_row(
                label.clone(),
                i18n.t("settings-audio-auto-restore-desc"),
                device_auto_restore_toggle_widget(
                    label,
                    device_id.clone(),
                    share_revision,
                    allow_auto_restore,
                    !revoking,
                ),
                false,
            ));
        }

        body.spawn(crate::ui::widget::zone_members::device_policy_row(
            device_id.clone(),
            is_remote,
            i18n.t("zone-clients-loading"),
        ));

        if !is_remote {
            let state_key = if revoking {
                revocation_label(force_revoke_retryable)
            } else if device.share_intent == lianyin_share::structs::player_state::LocalShareIntent::Shared {
                "settings-audio-sharing-shared"
            } else {
                "settings-audio-sharing-private"
            };
            body.spawn(device_claim_label_row(
                i18n.t("settings-audio-sharing-state"),
                i18n.t(state_key),
            ));
        }

        if revoking && force_revoke_retryable {
            body.spawn(device_claim_row(
                i18n.t(revocation_label(force_revoke_retryable)),
                i18n.t("settings-audio-revoking-desc"),
                claim_action_button(
                    i18n.t("settings-audio-retry-revoke"),
                    device_id.clone(),
                    device_instance_id.clone(),
                    ClaimActionKind::LocalRevokeSharingRelations {
                        device_name: display_name.clone(),
                        expected_share_revision: share_revision,
                    },
                ),
            ));
        }
        if owner_dangerous_revoke_visible(&device) {
            body.spawn(device_claim_row(
                i18n.t("settings-audio-revoke-sharing"),
                i18n.t("settings-audio-revoke-sharing-desc"),
                claim_action_button(
                    i18n.t("settings-audio-revoke-sharing"),
                    device_id.clone(),
                    device_instance_id.clone(),
                    ClaimActionKind::LocalRevokeSharingRelations {
                        device_name: display_name.clone(),
                        expected_share_revision: share_revision,
                    },
                ),
            ));
        }
    }))
}

fn device_confirmation_name(device: &AudioDeviceInfoSerializable) -> String {
    audio_device_display_name(device)
}

fn find_dialog_overlay_for_entity(world: &mut World, dialog_entity: Entity) -> Option<Entity> {
    let mut parent_query = world.query::<&ChildOf>();
    let mut overlay_query = world.query_filtered::<(), With<ui_widget::DialogOverlay>>();
    let mut current_entity = dialog_entity;
    while let Ok(parent) = parent_query.get(world, current_entity) {
        let parent_entity = parent.get();
        if overlay_query.get(world, parent_entity).is_ok() {
            return Some(parent_entity);
        }
        current_entity = parent_entity;
    }
    None
}

fn matches_zone_output(device: &AudioDeviceInfoSerializable, viewer: EndpointId, requested: &str) -> bool {
    if device.id == requested {
        return true;
    }
    if !device.is_default {
        return false;
    }
    // Default Zones reference the provider's virtual default output, while
    // the existing settings dialog operates on the current physical output.
    let default_id = lianyin_share::structs::player_state::DEFAULT_DEVICE_ID;
    match device.endpoint_id {
        Some(provider) if provider != viewer => requested == format!("remote:{provider}:{default_id}"),
        _ => requested == default_id,
    }
}

fn present_linked_output(world: &mut World, source: Entity, mut event: OpenDeviceSettingsDialog) {
    let existing = {
        let mut dialogs =
            world.query_filtered::<(Entity, &DeviceSettingsDialogState), Without<RetiredDeviceProjection>>();
        dialogs
            .iter(world)
            .next()
            .map(|(entity, state)| (entity, state.device_id.clone()))
    };
    if let Some((entity, device_id)) = existing {
        if device_id == event.device.id {
            // Returning to the output already underneath also preserves its state.
            world.trigger(ui_widget::RequestDialogClose { entity: source });
            return;
        }
        world.trigger(ui_widget::RequestDialogClose { entity });
    }
    let z_index = {
        let mut overlays = world.query_filtered::<&GlobalZIndex, With<ui_widget::DialogOverlay>>();
        overlays.iter(world).map(|z| z.0).max().unwrap_or(99).saturating_add(1)
    };
    event.above = Some(z_index);
    world
        .commands()
        .trigger(crate::plugin::DeferredTask::next(move |commands| {
            commands.trigger(event);
        }));
}

/// Open an output from an already loaded page projection, or resolve it once
/// on explicit navigation. The existing dialog event owns admission and UI.
pub(crate) fn open_output_details(world: &mut World, viewer: EndpointId, device_id: String, source: Entity) {
    if world.get_entity(source).is_err() {
        return;
    }
    if world
        .get_resource::<DeviceSettingsDialogOpenGate>()
        .is_some_and(|gate| gate.pending)
    {
        return;
    }
    let mut views = world.query_filtered::<&DeviceProjectionView, Without<RetiredDeviceProjection>>();
    let current = views
        .iter(world)
        .find(|view| view.viewer == viewer && matches_zone_output(&view.device, viewer, &device_id))
        .map(|view| OpenDeviceSettingsDialog {
            viewer,
            device: view.device.clone(),
            force_revoke_retryable: view.force_revoke_retryable,
            above: None,
        });
    if let Some(event) = current {
        present_linked_output(world, source, event);
        return;
    }
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let device = ivk.get_output_devices().await.ok().and_then(|devices| {
            devices
                .into_iter()
                .find(|device| matches_zone_output(device, viewer, &device_id))
        });
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get_entity(source).is_err() {
                return;
            }
            if let Some(device) = device {
                let force_revoke_retryable = world
                    .get_resource::<DeviceRestoreRefreshState>()
                    .is_some_and(|state| state.force_revoke_retryable(&device.id));
                present_linked_output(
                    world,
                    source,
                    OpenDeviceSettingsDialog {
                        viewer,
                        device,
                        force_revoke_retryable,
                        above: None,
                    },
                );
            } else {
                world.commands().trigger(WarningEvent {
                    i18n_key: "settings-network-pending-device-unavailable".into(),
                    args: HashMap::new(),
                });
            }
        });
        Ok(cq)
    }));
}

#[cfg(test)]
mod tests {
    use bevy::ecs::system::RunSystemOnce;
    fn test_viewer() -> lianyin_share::EndpointId {
        "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
            .parse()
            .unwrap()
    }

    use bevy::prelude::*;
    use bevy::ui::{Checked, InteractionDisabled};
    use bevy::ui_widgets::Activate;
    use bevy_resvg::vector::asset::SvgAsset;
    use lianyin_share::EndpointId;
    use lianyin_share::structs::emit::DeviceRestoreChangeScope;
    use lianyin_share::structs::player_state::{
        AudioDeviceInfoSerializable, DeviceOccupancy, DeviceRevocationState, DeviceStatus, LocalShareIntent, VolumeMode,
    };

    use super::{
        AudioDeviceList, DeviceAutoRestoreToggle, DeviceCardState, DeviceSettingsDialogOpenGate,
        DeviceSettingsDialogState, OpenDeviceSettingsDialog, OpenForceReleaseDialog, OwnerMutationKind,
        OwnerPrimaryAction, OwnerStrongAction, OwnerStrongActionCloseControl, RetiredDeviceProjection,
        apply_owner_mutation_invoke_error, apply_owner_mutation_outcome, cleanup_retired_device_projections,
        clear_device_settings_dialog_open_gate, device_confirmation_name, on_open_device_settings_dialog,
        on_open_force_release_dialog, owner_dangerous_revoke_visible, owner_device_controls,
        refresh_matching_device_settings_dialog, refresh_matching_device_settings_dialog_only,
        replace_audio_device_list_projection, retire_device_projection, spawn_device_settings_dialog,
    };
    use crate::emit_handler::DeviceRestoreRefreshState;
    use crate::i18n::build_i18n;
    use crate::plugin::svg_icon::{Icons, ResSvgIcons};
    use crate::ui::popup::PopupLayer;
    use crate::ui::ui_event::{DeviceRestoreChanged, DevicesChanged, WarningEvent};
    use ui_widget::TapActivate;

    #[derive(Resource, Default)]
    struct MutationFailureEvents {
        warnings: usize,
        restores: usize,
        device_refreshes: usize,
    }

    fn mutation_failure_app() -> App {
        let mut app = App::new();
        app.init_resource::<DeviceRestoreRefreshState>()
            .init_resource::<MutationFailureEvents>()
            .add_observer(|_: On<WarningEvent>, mut events: ResMut<MutationFailureEvents>| {
                events.warnings += 1;
            })
            .add_observer(
                |_: On<DeviceRestoreChanged>, mut events: ResMut<MutationFailureEvents>| {
                    events.restores += 1;
                },
            )
            .add_observer(|_: On<DevicesChanged>, mut events: ResMut<MutationFailureEvents>| {
                events.device_refreshes += 1;
            });
        app
    }

    fn sample_remote_device() -> AudioDeviceInfoSerializable {
        AudioDeviceInfoSerializable {
            candidate_online: None,
            output_route_policy: None,
            id: "remote:peer:default".to_string(),
            name: "default".to_string(),
            nickname: Some("客厅音箱".to_string()),
            device_type: "Speaker".to_string(),
            sample_rate: None,
            channels: None,
            is_default: false,
            enabled: true,
            status: DeviceStatus::Connected,
            occupancy: DeviceOccupancy::Free,
            direct_capable: false,
            delay_ms: 0.0,
            volume_mode: VolumeMode::Level,
            current_zone_id: String::new(),
            supported_qualities: Vec::new(),
            selected_quality: None,
            direct: false,
            device_instance_id: None,
            endpoint_id: Some(
                "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                    .parse::<EndpointId>()
                    .unwrap(),
            ),
            client_name: Some("mba".to_string()),
            owner_epoch: None,
            remote_owner: None,
            claim_allowed: true,
            share_intent: Default::default(),
            allow_auto_restore: false,
            auto_restore_disable_pending: false,
            share_revision: 0,
            revocation_state: Default::default(),
            restore_state: None,
        }
    }

    fn sample_local_device(
        instance_id: &str,
        allow_auto_restore: bool,
        share_revision: u64,
    ) -> AudioDeviceInfoSerializable {
        let mut device = sample_remote_device();
        device.id = "speaker-a".to_string();
        device.name = "Speaker A".to_string();
        device.nickname = None;
        device.endpoint_id = None;
        device.client_name = None;
        device.device_instance_id = Some(instance_id.to_string());
        device.allow_auto_restore = allow_auto_restore;
        device.share_revision = share_revision;
        device
    }

    fn projection_test_app() -> App {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin));
        app.init_resource::<Assets<Image>>();
        app.init_asset::<SvgAsset>();
        app.init_resource::<DeviceRestoreRefreshState>();
        app.init_resource::<DeviceSettingsDialogOpenGate>();
        app.insert_resource(build_i18n("en"));
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.add_systems(Update, cleanup_retired_device_projections);
        app.world_mut().spawn(PopupLayer);
        app
    }

    fn spawn_card_and_dialog_projection(app: &mut App, device: &AudioDeviceInfoSerializable) -> Entity {
        let list = app.world_mut().spawn((AudioDeviceList, Node::default())).id();
        assert!(replace_audio_device_list_projection(
            test_viewer(),
            app.world_mut(),
            vec![device.clone()]
        ));
        let icons = app.world().resource::<ResSvgIcons>().icons.clone();
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        let popup_layer = {
            let mut query = app.world_mut().query_filtered::<Entity, With<PopupLayer>>();
            query.single(app.world()).expect("popup layer")
        };
        let mut commands = app.world_mut().commands();
        spawn_device_settings_dialog(
            test_viewer(),
            &mut commands,
            popup_layer,
            device.clone(),
            false,
            icons,
            i18n,
            0,
            None,
        );
        drop(commands);
        app.world_mut().flush();
        list
    }

    fn projected_cards(world: &World, list: Entity) -> Vec<Entity> {
        world
            .get::<Children>(list)
            .into_iter()
            .flat_map(|children| children.iter())
            .flat_map(|entity| {
                let group = world.get::<super::DeviceProviderGroup>(entity).expect("provider group");
                world
                    .get::<Children>(group.rows)
                    .into_iter()
                    .flat_map(|children| children.iter())
            })
            .collect()
    }

    fn belongs_to_retired_projection(world: &World, mut entity: Entity) -> bool {
        loop {
            if world.get::<RetiredDeviceProjection>(entity).is_some() {
                return true;
            }
            let Some(parent) = world.get::<ChildOf>(entity).map(ChildOf::parent) else {
                return false;
            };
            entity = parent;
        }
    }

    #[test]
    fn audio_device_refresh_retains_cards_and_icons_across_property_changes() {
        // T2: the real projection mounts provider headings and SVG icons. An
        // AssetPlugin-backed App checks their entity lifetimes across refreshes.
        let mut app = projection_test_app();
        let first = sample_local_device("instance-a", false, 1);
        let mut second = sample_local_device("instance-b", false, 2);
        second.id = "speaker-b".to_string();
        let list = spawn_card_and_dialog_projection(&mut app, &first);
        assert!(replace_audio_device_list_projection(
            test_viewer(),
            app.world_mut(),
            vec![first.clone(), second.clone()]
        ));
        app.world_mut().flush();
        app.update();
        app.update();
        let original_list = app.world().get::<Children>(list).unwrap().iter().collect::<Vec<_>>();
        let original = projected_cards(app.world(), list);
        assert_eq!(original.len(), 2);
        let icons = app
            .world_mut()
            .query_filtered::<Entity, With<bevy_resvg::prelude::UiSvg>>()
            .iter(app.world())
            .collect::<Vec<_>>();
        let children = app
            .world()
            .get::<Children>(original[0])
            .unwrap()
            .iter()
            .collect::<Vec<_>>();

        assert!(replace_audio_device_list_projection(
            test_viewer(),
            app.world_mut(),
            vec![first.clone(), second.clone()]
        ));
        app.world_mut().flush();
        assert_eq!(
            app.world().get::<Children>(list).unwrap().iter().collect::<Vec<_>>(),
            original_list
        );
        assert_eq!(
            app.world()
                .get::<Children>(original[0])
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            children
        );
        assert!(app.world().get::<RetiredDeviceProjection>(original[0]).is_none());

        second.status = DeviceStatus::Playing;
        second.share_revision = 3;
        assert!(replace_audio_device_list_projection(
            test_viewer(),
            app.world_mut(),
            vec![second, first]
        ));
        app.world_mut().flush();
        let current = projected_cards(app.world(), list);
        assert_eq!(current.len(), 2);
        assert_eq!(current[1], original[0]);
        assert_eq!(current[0], original[1]);
        assert!(icons.iter().all(|icon| app.world().get_entity(*icon).is_ok()));
        assert_eq!(
            app.world()
                .get::<Children>(original[0])
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            children
        );
        let mut texts = app.world_mut().query::<&Text>();
        assert!(texts.iter(app.world()).any(|text| text.as_str() == "Playing"));
    }

    #[test]
    fn retained_device_settings_button_reads_current_card_and_ignores_retired_source() {
        #[derive(Resource, Default)]
        struct Opened(Vec<u64>);
        let mut app = projection_test_app();
        app.init_resource::<Opened>();
        app.add_observer(|ev: On<OpenDeviceSettingsDialog>, mut opened: ResMut<Opened>| {
            opened.0.push(ev.device.share_revision);
        });
        let device = sample_local_device("instance-a", false, 1);
        let list = spawn_card_and_dialog_projection(&mut app, &device);
        let card = projected_cards(app.world(), list)[0];
        let button = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find(|(_, name)| name.as_str() == "Device Settings Btn")
            .map(|(entity, _)| entity)
            .unwrap();
        app.world_mut()
            .get_mut::<super::DeviceProjectionView>(card)
            .unwrap()
            .device
            .share_revision = 9;
        app.world_mut().trigger(TapActivate { entity: button });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Opened>().0, vec![9]);
        assert!(retire_device_projection(app.world_mut(), card, true));
        app.world_mut().trigger(TapActivate { entity: button });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Opened>().0, vec![9]);
    }

    #[test]
    fn local_preview_keeps_zone_usage_without_sharing_controls_after_refresh() {
        let mut app = projection_test_app();
        app.insert_resource(crate::FrontendStartupOptions {
            local_preview: true,
            ..default()
        });
        let initial = sample_local_device("instance-a", true, 1);
        spawn_card_and_dialog_projection(&mut app, &initial);
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: initial.id,
        };
        let replacement = sample_local_device("instance-b", true, 2);
        let world = app.world_mut();
        assert!(refresh_matching_device_settings_dialog(world, &scope, Some(&replacement)).dialog);
        world.flush();
        assert!(world.query::<&DeviceAutoRestoreToggle>().iter(world).next().is_none());
        let i18n = world.resource::<crate::i18n::I18n>();
        let zones = i18n.t("settings-audio-device-zones");
        let occupancy = i18n.t("settings-audio-device-occupancy");
        let mut labels = world.query::<&Text>();
        assert!(labels.iter(world).any(|label| label.as_str() == zones));
        assert!(!labels.iter(world).any(|label| label.as_str() == occupancy));
    }

    #[test]
    fn identical_device_refresh_keeps_settings_dialog_and_card() {
        let mut app = projection_test_app();
        let device = sample_local_device("instance-a", false, 1);
        let list = spawn_card_and_dialog_projection(&mut app, &device);
        let card = projected_cards(app.world(), list)[0];
        let mut dialogs = app
            .world_mut()
            .query_filtered::<Entity, With<DeviceSettingsDialogState>>();
        let dialog = dialogs.single(app.world()).unwrap();
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: device.id.clone(),
        };
        let refreshed = refresh_matching_device_settings_dialog(app.world_mut(), &scope, Some(&device));
        app.world_mut().flush();
        assert!(refreshed.card && refreshed.dialog);
        assert!(app.world().get::<RetiredDeviceProjection>(card).is_none());
        assert!(app.world().get::<RetiredDeviceProjection>(dialog).is_none());
        assert_eq!(app.world().get::<Children>(list).unwrap().len(), 1);
        let mut dialogs = app
            .world_mut()
            .query_filtered::<Entity, With<DeviceSettingsDialogState>>();
        assert_eq!(dialogs.single(app.world()).unwrap(), dialog);
    }

    #[test]
    fn retired_projection_is_hidden_then_only_its_root_is_cleaned_next_update() {
        let mut app = App::new();
        app.add_systems(Update, cleanup_retired_device_projections);
        let retired_root = app.world_mut().spawn(Node::default()).id();
        let retired_child = app.world_mut().spawn(Node::default()).id();
        app.world_mut().entity_mut(retired_root).add_child(retired_child);
        let replacement = app.world_mut().spawn(Node::default()).id();

        assert!(retire_device_projection(app.world_mut(), retired_child, false));
        assert!(retire_device_projection(app.world_mut(), retired_root, true));
        assert!(app.world().get_entity(retired_root).is_ok());
        assert!(app.world().get_entity(retired_child).is_ok());
        assert_eq!(
            app.world()
                .get::<Node>(retired_root)
                .expect("retired root node")
                .display,
            Display::None
        );

        app.update();
        assert!(app.world().get_entity(retired_root).is_ok());
        assert!(app.world().get_entity(retired_child).is_ok());
        app.update();
        assert!(app.world().get_entity(retired_root).is_err());
        assert!(app.world().get_entity(retired_child).is_err());
        assert!(app.world().get_entity(replacement).is_ok());
    }

    #[test]
    fn device_settings_dialog_duplicate_open_keeps_single_refresh_target() {
        let mut app = projection_test_app();
        app.add_observer(on_open_device_settings_dialog)
            .add_systems(Update, clear_device_settings_dialog_open_gate);
        let initial = sample_local_device("instance-a", false, 1);

        for _ in 0..2 {
            app.world_mut().trigger(OpenDeviceSettingsDialog {
                viewer: test_viewer(),
                device: initial.clone(),
                force_revoke_retryable: false,
                above: None,
            });
        }
        app.world_mut().flush();

        let active_dialog_count = {
            let mut dialogs = app
                .world_mut()
                .query_filtered::<Entity, (With<DeviceSettingsDialogState>, Without<RetiredDeviceProjection>)>();
            dialogs.iter(app.world()).count()
        };
        assert_eq!(active_dialog_count, 1);

        let replacement = sample_local_device("instance-a", true, 7);
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: replacement.id.clone(),
        };
        assert!(refresh_matching_device_settings_dialog_only(app.world_mut(), &scope, Some(&replacement),).dialog);
        app.world_mut().flush();

        let mut dialogs = app
            .world_mut()
            .query_filtered::<Entity, (With<DeviceSettingsDialogState>, Without<RetiredDeviceProjection>)>();
        assert_eq!(dialogs.iter(app.world()).count(), 1);
        let mut toggles = app
            .world_mut()
            .query_filtered::<(Entity, &DeviceAutoRestoreToggle), Without<RetiredDeviceProjection>>();
        let revisions = toggles
            .iter(app.world())
            .filter(|(entity, _)| !belongs_to_retired_projection(app.world(), *entity))
            .map(|(_, toggle)| toggle.expected_share_revision)
            .collect::<Vec<_>>();
        assert_eq!(revisions, vec![7]);
    }

    #[test]
    fn device_settings_dialog_open_gate_recovers_when_pending_dialog_disappears() {
        let mut app = projection_test_app();
        app.add_observer(on_open_device_settings_dialog)
            .add_systems(Update, clear_device_settings_dialog_open_gate);
        let device = sample_local_device("instance-a", false, 1);

        app.world_mut().trigger(OpenDeviceSettingsDialog {
            viewer: test_viewer(),
            device: device.clone(),
            force_revoke_retryable: false,
            above: None,
        });
        app.world_mut().flush();

        let pending_dialog = {
            let mut dialogs = app
                .world_mut()
                .query_filtered::<Entity, (With<DeviceSettingsDialogState>, Without<RetiredDeviceProjection>)>();
            dialogs.single(app.world()).expect("pending dialog")
        };
        app.world_mut().entity_mut(pending_dialog).despawn();

        app.update();
        app.world_mut().trigger(OpenDeviceSettingsDialog {
            viewer: test_viewer(),
            device,
            force_revoke_retryable: false,
            above: None,
        });
        app.world_mut().flush();

        let mut dialogs = app
            .world_mut()
            .query_filtered::<Entity, (With<DeviceSettingsDialogState>, Without<RetiredDeviceProjection>)>();
        assert_eq!(dialogs.iter(app.world()).count(), 1);
    }

    #[test]
    fn audio_device_projection_replaces_only_device_list() {
        let mut app = projection_test_app();
        let initial = sample_local_device("instance-a", false, 1);
        let replacement = sample_local_device("instance-b", true, 2);
        let list = app.world_mut().spawn((AudioDeviceList, Node::default())).id();
        assert!(replace_audio_device_list_projection(
            test_viewer(),
            app.world_mut(),
            vec![initial]
        ));
        let old_card = projected_cards(app.world(), list)[0];
        let sentinel = app.world_mut().spawn(Node::default()).id();

        assert!(replace_audio_device_list_projection(
            test_viewer(),
            app.world_mut(),
            vec![replacement],
        ));
        app.world_mut().flush();

        assert_eq!(projected_cards(app.world(), list).len(), 1);
        assert!(app.world().get_entity(list).is_ok());
        assert!(app.world().get_entity(sentinel).is_ok());
        assert!(
            app.world()
                .get::<RetiredDeviceProjection>(old_card)
                .is_some_and(|projection| projection.root)
        );
    }

    #[test]
    fn local_device_fallback_preserves_audio_content_and_zone_roots() {
        let mut app = projection_test_app();
        let audio_content = app.world_mut().spawn(Node::default()).id();
        let device_list = app.world_mut().spawn((AudioDeviceList, Node::default())).id();
        let zone_root = app.world_mut().spawn(Node::default()).id();
        app.world_mut().entity_mut(audio_content).add_child(device_list);
        app.world_mut().entity_mut(audio_content).add_child(zone_root);
        let device = sample_local_device("instance-a", false, 1);
        assert!(replace_audio_device_list_projection(
            test_viewer(),
            app.world_mut(),
            vec![device]
        ));
        let old_card = projected_cards(app.world(), device_list)[0];

        assert!(replace_audio_device_list_projection(
            test_viewer(),
            app.world_mut(),
            Vec::new()
        ));
        assert!(app.world().get_entity(audio_content).is_ok());
        assert!(app.world().get_entity(device_list).is_ok());
        assert!(app.world().get_entity(zone_root).is_ok());
        assert!(
            app.world()
                .get::<RetiredDeviceProjection>(old_card)
                .is_some_and(|state| state.root)
        );
        assert!(app.world().get::<RetiredDeviceProjection>(zone_root).is_none());

        app.update();
        assert!(app.world().get_entity(old_card).is_ok());
        app.update();
        assert!(app.world().get_entity(old_card).is_err());
        assert!(app.world().get_entity(audio_content).is_ok());
        assert!(app.world().get_entity(device_list).is_ok());
        assert!(app.world().get_entity(zone_root).is_ok());
    }

    #[test]
    fn auto_restore_commit_refreshes_card_and_dialog_projections() {
        let mut app = projection_test_app();
        let initial = sample_local_device("instance-a", false, 1);
        spawn_card_and_dialog_projection(&mut app, &initial);
        let old_card = {
            let mut cards = app
                .world_mut()
                .query_filtered::<Entity, (With<DeviceCardState>, Without<RetiredDeviceProjection>)>();
            cards.single(app.world()).expect("initial card")
        };
        let old_dialog = {
            let mut dialogs = app
                .world_mut()
                .query_filtered::<Entity, (With<DeviceSettingsDialogState>, Without<RetiredDeviceProjection>)>();
            dialogs.single(app.world()).expect("initial dialog")
        };
        let owner = app.world().get::<ChildOf>(old_dialog).expect("dialog body").parent();
        let mut bars = app
            .world_mut()
            .query::<(&crate::ui::widget::section_tabs::SectionTabs, &mut ui_widget::TabBar)>();
        for (tabs, mut bar) in bars.iter_mut(app.world_mut()) {
            if tabs.0 == owner {
                bar.active_index = 1;
            }
        }
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: initial.id.clone(),
        };
        let generation = app
            .world_mut()
            .resource_mut::<DeviceRestoreRefreshState>()
            .begin_mutation(&scope)
            .expect("mutation");
        let committed = sample_local_device("instance-a", true, 7);

        apply_owner_mutation_outcome(
            app.world_mut(),
            scope,
            generation,
            lianyin_share::structs::invoke::DeviceOwnerMutationOutcome::Committed { device: committed },
            OwnerMutationKind::AutoRestore,
        );
        app.world_mut().flush();

        let mut toggles = app
            .world_mut()
            .query_filtered::<(Entity, &DeviceAutoRestoreToggle, Has<Checked>), Without<RetiredDeviceProjection>>();
        let states = toggles
            .iter(app.world())
            .filter(|(entity, _, _)| !belongs_to_retired_projection(app.world(), *entity))
            .map(|(_, toggle, checked)| (toggle.expected_share_revision, checked))
            .collect::<Vec<_>>();
        assert_eq!(states, vec![(7, true)]);
        let mut cards = app
            .world_mut()
            .query_filtered::<Entity, (With<DeviceCardState>, Without<RetiredDeviceProjection>)>();
        assert_eq!(cards.single(app.world()).expect("retained card"), old_card);
        let mut dialogs = app
            .world_mut()
            .query_filtered::<Entity, (With<DeviceSettingsDialogState>, Without<RetiredDeviceProjection>)>();
        let replacement = dialogs.single(app.world()).expect("replacement dialog");
        assert_ne!(replacement, old_dialog);
        assert_eq!(super::device_dialog_active_tab(app.world_mut(), replacement), 1);
        let owner = app
            .world()
            .get::<ChildOf>(replacement)
            .expect("replacement body")
            .parent();
        let mut panels = app
            .world_mut()
            .query::<(&crate::ui::widget::section_tabs::SectionTabPanel, &Node)>();
        for (panel, node) in panels.iter(app.world()).filter(|(panel, _)| panel.owner == owner) {
            assert_eq!(
                node.display,
                if panel.index == 1 { Display::Flex } else { Display::None }
            );
        }
    }

    #[test]
    fn instance_rotation_refreshes_dialog_and_falls_back_for_card() {
        let mut app = projection_test_app();
        let initial = sample_local_device("instance-a", false, 1);
        spawn_card_and_dialog_projection(&mut app, &initial);
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: initial.id.clone(),
        };
        let replacement = sample_local_device("instance-b", false, 2);

        let refreshed = refresh_matching_device_settings_dialog(app.world_mut(), &scope, Some(&replacement));
        assert!(!refreshed.card);
        assert!(refreshed.dialog);
        if !refreshed.card {
            replace_audio_device_list_projection(test_viewer(), app.world_mut(), vec![replacement.clone()]);
        }
        app.world_mut().flush();

        let mut cards = app
            .world_mut()
            .query_filtered::<&DeviceCardState, Without<RetiredDeviceProjection>>();
        let card = cards.single(app.world()).expect("replacement card");
        assert_eq!(card.device_instance_id, replacement.device_instance_id);
        let mut dialogs = app
            .world_mut()
            .query_filtered::<&DeviceSettingsDialogState, Without<RetiredDeviceProjection>>();
        let dialog = dialogs.single(app.world()).expect("replacement dialog");
        assert_eq!(dialog.device_instance_id, replacement.device_instance_id);
    }

    // T2: actual dialog construction and terminal-event observers must agree on
    // request identity; a pure filter test cannot catch global dialog closure.
    #[test]
    fn zone_audio_ux_hardware_terminal_closes_only_original_request_dialog() {
        let mut app = projection_test_app();
        app.add_plugins(ui_widget::controls::dialog::DialogPlugin);
        app.add_observer(super::on_open_remote_claim_pending_dialog);
        app.add_observer(super::on_remote_claim_resolution);
        let old_request = uuid::Uuid::from_u128(1);
        let new_request = uuid::Uuid::from_u128(2);
        app.world_mut().trigger(super::OpenRemoteClaimPendingDialog {
            endpoint_id: "provider".into(),
            request_id: old_request,
            expires_at_ms: i64::MAX,
        });
        app.world_mut().flush();
        let original = app
            .world_mut()
            .query_filtered::<Entity, With<super::RemoteClaimPending>>()
            .single(app.world())
            .unwrap();
        let original_overlay = super::find_dialog_overlay_for_entity(app.world_mut(), original).unwrap();
        app.world_mut().trigger(super::OpenRemoteClaimPendingDialog {
            endpoint_id: "provider".into(),
            request_id: new_request,
            expires_at_ms: i64::MAX,
        });
        app.world_mut().flush();
        let replacement = app
            .world_mut()
            .query_filtered::<Entity, With<super::RemoteClaimPending>>()
            .iter(app.world())
            .find(|entity| *entity != original)
            .unwrap();
        let replacement_overlay = super::find_dialog_overlay_for_entity(app.world_mut(), replacement).unwrap();
        let result = WarningEvent {
            i18n_key: "remote-claim-approved".into(),
            args: [
                ("endpoint_id".into(), "provider".into()),
                ("request_id".into(), old_request.to_string()),
            ]
            .into(),
        };
        app.world_mut().trigger(result.clone());
        app.world_mut().flush();
        assert!(app.world().get_entity(original_overlay).is_err());
        assert!(app.world().get_entity(replacement_overlay).is_ok());
        app.world_mut().trigger(result);
        app.world_mut().flush();
        assert!(app.world().get_entity(replacement_overlay).is_ok());
        // Owner offline: the same pending lifetime still ends at its deadline.
        app.world_mut()
            .get_mut::<super::RemoteClaimPending>(replacement)
            .unwrap()
            .deadline = std::time::Instant::now();
        app.init_resource::<ui_widget::UiUpdateDemand>();
        app.world_mut()
            .run_system_once(super::expire_remote_claim_pending)
            .unwrap();
        app.world_mut().flush();
        assert!(app.world().get_entity(replacement_overlay).is_err());
    }

    // T2: execute the production button -> Invoke -> completion CQ. The Emit
    // and Pending CQ may arrive in either order, and another request at the
    // same provider must retain its own dialog and deadline.
    #[tokio::test]
    async fn zone_audio_ux_hardware_terminal_before_pending_does_not_reopen_or_expire() {
        use crate::invoke_sender::InvokeSender;
        use crate::plugin::AsyncTask;
        use lianyin_share::structs::invoke::{Ivk, RequestRemoteClaimReturn};
        #[derive(Resource, Default)]
        struct Feedback {
            tasks: Vec<AsyncTask>,
            expired: usize,
        }
        for terminal_first in [true, false] {
            let mut app = projection_test_app();
            app.add_plugins(ui_widget::DialogPlugin)
                .init_resource::<ui_widget::UiUpdateDemand>()
                .init_resource::<Feedback>()
                .add_observer(super::on_open_remote_claim_pending_dialog)
                .add_observer(super::on_remote_claim_resolution)
                .add_observer(|mut event: On<AsyncTask>, mut feedback: ResMut<Feedback>| {
                    feedback.tasks.push(AsyncTask(event.0.take()));
                })
                .add_observer(|event: On<WarningEvent>, mut feedback: ResMut<Feedback>| {
                    if event.i18n_key == "settings-audio-claim-pending-expired" {
                        feedback.expired += 1;
                    }
                });
            let request_id = uuid::Uuid::from_u128(1);
            let other_request = uuid::Uuid::from_u128(2);
            app.world_mut().trigger(super::OpenRemoteClaimPendingDialog {
                endpoint_id: "provider".into(),
                request_id: other_request,
                expires_at_ms: i64::MAX,
            });
            app.world_mut().flush();
            let other_pending = app
                .world_mut()
                .query_filtered::<Entity, With<super::RemoteClaimPending>>()
                .single(app.world())
                .unwrap();
            let original = app
                .world_mut()
                .spawn((ui_widget::DialogOverlay, Node::default(), GlobalZIndex(200)))
                .id();
            let button = app
                .world_mut()
                .spawn((
                    super::claim_action_button(
                        "Claim".into(),
                        "remote:provider:device-a".into(),
                        Some("instance-a".into()),
                        super::ClaimActionKind::RemoteClaim("provider".into()),
                    ),
                    ChildOf(original),
                ))
                .id();
            app.world_mut().trigger(TapActivate { entity: button });
            app.world_mut().flush();
            let mut task = app.world_mut().resource_mut::<Feedback>().tasks.pop().unwrap();
            let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
            let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            let request = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let Ivk::RequestRemoteClaim(reply, params) = request else {
                panic!("expected hardware claim Invoke");
            };
            assert_eq!(params.endpoint_id, "provider");
            reply
                .send(Ok(RequestRemoteClaimReturn::Pending {
                    request_id,
                    expires_at_ms: 1,
                }))
                .unwrap();
            let mut completion = run.await.unwrap().unwrap();
            let terminal = WarningEvent {
                i18n_key: "remote-claim-approved".into(),
                args: [
                    ("endpoint_id".into(), "provider".into()),
                    ("request_id".into(), request_id.to_string()),
                ]
                .into(),
            };
            // An unrelated request at the same provider is observed in flight;
            // it cannot settle this submission when Pending later names ID 1.
            app.world_mut().trigger(WarningEvent {
                i18n_key: "remote-claim-rejected".into(),
                args: [
                    ("endpoint_id".into(), "provider".into()),
                    ("request_id".into(), uuid::Uuid::from_u128(3).to_string()),
                ]
                .into(),
            });
            if terminal_first {
                app.world_mut().trigger(terminal.clone());
            }
            app.world_mut().flush();
            completion.apply(app.world_mut());
            app.world_mut().flush();
            if !terminal_first {
                assert_eq!(
                    app.world_mut()
                        .query::<&super::RemoteClaimPending>()
                        .iter(app.world())
                        .filter(|pending| pending.request_id == request_id)
                        .count(),
                    1
                );
                app.world_mut().trigger(terminal);
                app.world_mut().flush();
            }
            assert!(app.world().get_entity(other_pending).is_ok());
            assert!(
                app.world_mut()
                    .query::<&super::RemoteClaimPending>()
                    .iter(app.world())
                    .all(|pending| pending.request_id == other_request)
            );
            assert!(app.world().get::<super::RemoteClaimInFlight>(button).is_none());
            assert!(app.world().get::<InteractionDisabled>(button).is_none());
            app.world_mut()
                .run_system_once(super::expire_remote_claim_pending)
                .unwrap();
            app.world_mut().flush();
            assert_eq!(app.world().resource::<Feedback>().expired, 0);
            assert!(app.world().get_entity(other_pending).is_ok());
        }
    }

    #[test]
    fn owner_strong_action_close_entries_retire_only_confirmation_overlay() {
        for control in [
            OwnerStrongActionCloseControl::Backdrop,
            OwnerStrongActionCloseControl::CloseButton,
            OwnerStrongActionCloseControl::Cancel,
            OwnerStrongActionCloseControl::Confirm,
        ] {
            let mut app = projection_test_app();
            app.add_observer(on_open_force_release_dialog);
            let popup_layer = {
                let mut query = app.world_mut().query_filtered::<Entity, With<PopupLayer>>();
                query.single(app.world()).expect("popup layer")
            };
            let settings_overlay = app
                .world_mut()
                .spawn((ui_widget::DialogOverlay, Node::default(), GlobalZIndex(101)))
                .id();
            app.world_mut().entity_mut(popup_layer).add_child(settings_overlay);
            app.world_mut().trigger(OpenForceReleaseDialog {
                device_id: "speaker-a".to_string(),
                device_instance_id: Some("instance-a".to_string()),
                device_name: "Speaker A".to_string(),
                expected_share_revision: 1,
                action: OwnerStrongAction::RevokeSharingRelations,
            });
            app.world_mut().flush();
            let (strong_overlay, control_entity) = {
                let mut strong = app
                    .world_mut()
                    .query_filtered::<Entity, With<super::OwnerStrongActionDialog>>();
                let strong_overlay = strong.single(app.world()).expect("strong action overlay");
                let mut controls = app.world_mut().query::<(Entity, &OwnerStrongActionCloseControl)>();
                let control_entity = controls
                    .iter(app.world())
                    .find_map(|(entity, current)| (*current == control).then_some(entity))
                    .expect("close control");
                (strong_overlay, control_entity)
            };

            assert_eq!(app.world().get::<GlobalZIndex>(strong_overlay).unwrap().0, 102);

            if control == OwnerStrongActionCloseControl::Backdrop {
                app.world_mut()
                    .trigger(ui_widget::RequestDialogClose { entity: control_entity });
            } else {
                app.world_mut().trigger(Activate { entity: control_entity });
            }
            app.world_mut().flush();

            assert!(app.world().get_entity(strong_overlay).is_ok());
            assert_eq!(
                app.world()
                    .get::<Node>(strong_overlay)
                    .expect("strong overlay node")
                    .display,
                Display::None
            );
            assert!(
                app.world()
                    .get::<RetiredDeviceProjection>(strong_overlay)
                    .is_some_and(|state| state.root)
            );
            assert!(app.world().get_entity(settings_overlay).is_ok());
            assert!(app.world().get::<RetiredDeviceProjection>(settings_overlay).is_none());

            app.update();
            assert!(app.world().get_entity(strong_overlay).is_ok());
            app.update();
            assert!(app.world().get_entity(strong_overlay).is_err());
            assert!(app.world().get_entity(settings_overlay).is_ok());
        }
    }

    // T2: a picker outlives its retired detail projection. The real add
    // observer must follow the replacement, but never an old device instance.
    #[test]
    fn output_picker_add_uses_refreshed_detail_and_rejects_changed_instance() {
        use crate::plugin::AsyncTask;
        use crate::ui::view::settings::audio::zone_add_device::{AddDeviceRequests, OutputAddGuard, add_device_badge};
        #[derive(Resource, Default)]
        struct Events {
            tasks: usize,
            warnings: Vec<String>,
        }
        for same_instance in [true, false] {
            let mut app = projection_test_app();
            app.init_resource::<Events>().init_resource::<AddDeviceRequests>();
            app.add_observer(|_: On<AsyncTask>, mut events: ResMut<Events>| events.tasks += 1);
            app.add_observer(|event: On<WarningEvent>, mut events: ResMut<Events>| {
                events.warnings.push(event.i18n_key.clone());
            });
            let old = sample_local_device("instance-a", false, 1);
            let old_owner = app
                .world_mut()
                .spawn((
                    super::DeviceProjectionView {
                        viewer: test_viewer(),
                        device: old.clone(),
                        force_revoke_retryable: false,
                    },
                    RetiredDeviceProjection {
                        cleanup_armed: false,
                        root: false,
                    },
                ))
                .id();
            // A stale card may remain active during a detail refresh; the new
            // detail takes precedence if the instance has changed.
            app.world_mut().spawn(super::DeviceProjectionView {
                viewer: test_viewer(),
                device: old.clone(),
                force_revoke_retryable: false,
            });
            let mut current = old.clone();
            if !same_instance {
                current.device_instance_id = Some("instance-b".into());
            }
            app.world_mut().spawn((
                super::DeviceProjectionView {
                    viewer: test_viewer(),
                    device: current.clone(),
                    force_revoke_retryable: false,
                },
                DeviceSettingsDialogState {
                    device_id: current.id.clone(),
                    device_instance_id: current.device_instance_id.clone(),
                    refresh_token: uuid::Uuid::new_v4(),
                    in_flight: None,
                    dirty: false,
                },
            ));
            let icons = app.world().resource::<ResSvgIcons>().icons.clone();
            let i18n = app.world().resource::<crate::i18n::I18n>().clone();
            let button = app
                .world_mut()
                .spawn((
                    add_device_badge(test_viewer(), old, "zone".into(), icons, i18n),
                    OutputAddGuard {
                        owner: old_owner,
                        instance: Some("instance-a".into()),
                    },
                ))
                .id();
            app.world_mut().trigger(TapActivate { entity: button });
            app.world_mut().flush();
            let events = app.world().resource::<Events>();
            assert_eq!(events.tasks, usize::from(same_instance));
            if same_instance {
                assert!(events.warnings.is_empty());
            } else {
                assert_eq!(events.warnings, ["settings-network-pending-device-unavailable"]);
            }
        }
    }

    // T2: the real picker observer and returned Invoke must stop displaying
    // loading when the device projection is retired before the read finishes.
    #[tokio::test]
    async fn output_zone_picker_finishes_when_device_projection_is_retired() {
        use crate::invoke_sender::InvokeSender;
        use crate::plugin::AsyncTask;
        use crate::ui::view::settings::audio::zone_add_device::AddDeviceRequests;
        use lianyin_share::structs::invoke::Ivk;
        #[derive(Resource, Default)]
        struct Tasks(Vec<AsyncTask>);
        let mut app = projection_test_app();
        app.init_resource::<Tasks>().init_resource::<AddDeviceRequests>();
        app.add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
            tasks.0.push(AsyncTask(event.0.take()));
        });
        let device = sample_local_device("instance-a", false, 1);
        let owner = app
            .world_mut()
            .spawn(super::DeviceProjectionView {
                viewer: test_viewer(),
                device,
                force_revoke_retryable: false,
            })
            .id();
        let i18n = app.world().resource::<crate::i18n::I18n>().clone();
        let button = app
            .world_mut()
            .spawn(super::output_add_to_zone_button(owner, &i18n))
            .id();
        app.world_mut().trigger(TapActivate { entity: button });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(2);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetAllZones(reply) = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("expected zone list request")
        };
        app.world_mut().entity_mut(owner).insert(RetiredDeviceProjection {
            cleanup_armed: false,
            root: false,
        });
        reply.send(Ok(Vec::new())).unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        let labels = app
            .world_mut()
            .query::<&Text>()
            .iter(app.world())
            .map(|text| text.0.clone())
            .collect::<Vec<_>>();
        assert!(labels.iter().any(|text| text == "Unavailable"));
        assert!(!labels.iter().any(|text| text == "Loading…"));
    }

    #[test]
    fn linked_output_already_open_returns_to_that_output() {
        let mut app = projection_test_app();
        app.add_plugins(ui_widget::DialogPlugin);
        let device = sample_local_device("instance-a", true, 1);
        spawn_card_and_dialog_projection(&mut app, &device);
        let output = app
            .world_mut()
            .query_filtered::<Entity, With<DeviceSettingsDialogState>>()
            .single(app.world())
            .unwrap();
        let zone_overlay = app.world_mut().spawn(ui_widget::dialog_overlay_bundle()).id();
        let source = app.world_mut().spawn((Node::default(), ChildOf(zone_overlay))).id();
        super::open_output_details(app.world_mut(), test_viewer(), device.id, source);
        app.update();
        assert!(app.world().get_entity(zone_overlay).is_err());
        assert!(app.world().get_entity(output).is_ok());
    }

    #[test]
    fn device_confirmation_name_keeps_remote_prefix() {
        assert_eq!(device_confirmation_name(&sample_remote_device()), "mba:客厅音箱");
    }

    #[test]
    fn owner_device_primary_action_is_mutually_exclusive() {
        let mut device = sample_remote_device();
        device.endpoint_id = None;

        device.occupancy = DeviceOccupancy::Free;
        assert_eq!(
            owner_device_controls(&device, false).primary_action,
            Some(OwnerPrimaryAction::Claim)
        );

        device.occupancy = DeviceOccupancy::OccupiedSelf;
        assert_eq!(
            owner_device_controls(&device, false).primary_action,
            Some(OwnerPrimaryAction::Release)
        );

        device.occupancy = DeviceOccupancy::OccupiedOther {
            owner_endpoint: "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
                .parse::<EndpointId>()
                .expect("stable test endpoint"),
            owner_display_name: "remote owner".to_string(),
            claim_request_id: None,
            claimed_at_ms: None,
        };
        assert_eq!(
            owner_device_controls(&device, false).primary_action,
            Some(OwnerPrimaryAction::ForceReleaseOccupancy)
        );
    }

    #[test]
    fn revoking_disables_share_and_exposes_single_retry() {
        let mut device = sample_remote_device();
        device.endpoint_id = None;
        device.revocation_state = DeviceRevocationState::Revoking;

        let cleaning = owner_device_controls(&device, false);
        assert!(!cleaning.auto_mutation_enabled);
        assert!(!cleaning.share_mutation_enabled);
        assert_eq!(cleaning.primary_action, None);

        let retryable = owner_device_controls(&device, true);
        assert!(!retryable.auto_mutation_enabled);
        assert!(!retryable.share_mutation_enabled);
        assert_eq!(retryable.primary_action, Some(OwnerPrimaryAction::RetryForceRevoke));
    }

    #[test]
    fn owner_has_dangerous_revoke_without_relation_enumeration() {
        let mut device = sample_remote_device();
        device.endpoint_id = None;
        device.occupancy = DeviceOccupancy::Free;
        device.share_intent = LocalShareIntent::Shared;

        assert!(owner_dangerous_revoke_visible(&device));
        device.share_intent = LocalShareIntent::Private;
        assert!(owner_dangerous_revoke_visible(&device));
    }

    #[test]
    fn auto_restore_commit_without_card_uses_refresh_fallback() {
        let mut app = mutation_failure_app();
        let toggle = app
            .world_mut()
            .spawn(DeviceAutoRestoreToggle {
                device_id: "speaker-a".to_string(),
                expected_share_revision: 1,
            })
            .id();
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: "speaker-a".to_string(),
        };
        let generation = app
            .world_mut()
            .resource_mut::<DeviceRestoreRefreshState>()
            .begin_mutation(&scope)
            .expect("mutation");
        let mut committed = sample_remote_device();
        committed.id = "speaker-a".to_string();
        committed.endpoint_id = None;
        committed.allow_auto_restore = true;
        committed.share_revision = 7;

        apply_owner_mutation_outcome(
            app.world_mut(),
            scope,
            generation,
            lianyin_share::structs::invoke::DeviceOwnerMutationOutcome::Committed { device: committed },
            OwnerMutationKind::AutoRestore,
        );
        app.world_mut().flush();

        assert!(!app.world().entity(toggle).contains::<Checked>());
        assert_eq!(
            app.world()
                .entity(toggle)
                .get::<DeviceAutoRestoreToggle>()
                .expect("toggle state")
                .expected_share_revision,
            1
        );
        let events = app.world().resource::<MutationFailureEvents>();
        assert_eq!(events.restores, 1);
        assert_eq!(events.device_refreshes, 0);
    }

    #[test]
    fn force_revoke_invoke_error_clears_mutation_marks_retry_and_refreshes_authority() {
        let mut app = mutation_failure_app();
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: "speaker-a".to_string(),
        };
        let generation = app
            .world_mut()
            .resource_mut::<DeviceRestoreRefreshState>()
            .begin_mutation(&scope)
            .expect("mutation");

        apply_owner_mutation_invoke_error(
            app.world_mut(),
            scope.clone(),
            generation,
            OwnerMutationKind::RevokeSharingRelations,
        );
        app.world_mut().flush();

        let state = app.world().resource::<DeviceRestoreRefreshState>();
        assert!(state.force_revoke_retryable("speaker-a"));
        assert_eq!(app.world().resource::<MutationFailureEvents>().warnings, 1);
        assert_eq!(app.world().resource::<MutationFailureEvents>().restores, 1);
        assert!(
            !app.world_mut()
                .resource_mut::<DeviceRestoreRefreshState>()
                .finish_mutation(&scope, generation)
        );
    }

    #[test]
    fn force_release_invoke_error_refreshes_without_revoke_retry_state() {
        let mut app = mutation_failure_app();
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: "speaker-a".to_string(),
        };
        let generation = app
            .world_mut()
            .resource_mut::<DeviceRestoreRefreshState>()
            .begin_mutation(&scope)
            .expect("mutation");

        apply_owner_mutation_invoke_error(
            app.world_mut(),
            scope,
            generation,
            OwnerMutationKind::ForceReleaseOccupancy,
        );
        app.world_mut().flush();

        let state = app.world().resource::<DeviceRestoreRefreshState>();
        assert!(!state.force_revoke_retryable("speaker-a"));
        assert_eq!(app.world().resource::<MutationFailureEvents>().warnings, 1);
        assert_eq!(app.world().resource::<MutationFailureEvents>().restores, 1);
    }

    #[test]
    fn force_release_commit_uses_precise_refresh_without_revoke_retry_state() {
        let mut app = mutation_failure_app();
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: "speaker-a".to_string(),
        };
        let generation = app
            .world_mut()
            .resource_mut::<DeviceRestoreRefreshState>()
            .begin_mutation(&scope)
            .expect("mutation");
        let mut committed = sample_remote_device();
        committed.id = "speaker-a".to_string();
        committed.endpoint_id = None;
        committed.share_revision = 8;

        apply_owner_mutation_outcome(
            app.world_mut(),
            scope,
            generation,
            lianyin_share::structs::invoke::DeviceOwnerMutationOutcome::Committed { device: committed },
            OwnerMutationKind::ForceReleaseOccupancy,
        );
        app.world_mut().flush();

        let state = app.world().resource::<DeviceRestoreRefreshState>();
        assert!(!state.force_revoke_retryable("speaker-a"));
        assert_eq!(app.world().resource::<MutationFailureEvents>().restores, 1);
        assert_eq!(app.world().resource::<MutationFailureEvents>().device_refreshes, 0);
    }

    #[test]
    fn auto_restore_invoke_error_clears_mutation_without_force_retry() {
        let mut app = mutation_failure_app();
        let scope = DeviceRestoreChangeScope::LocalDevice {
            stable_device_id: "speaker-a".to_string(),
        };
        let generation = app
            .world_mut()
            .resource_mut::<DeviceRestoreRefreshState>()
            .begin_mutation(&scope)
            .expect("mutation");

        apply_owner_mutation_invoke_error(
            app.world_mut(),
            scope.clone(),
            generation,
            OwnerMutationKind::AutoRestore,
        );
        app.world_mut().flush();

        let state = app.world().resource::<DeviceRestoreRefreshState>();
        assert!(!state.force_revoke_retryable("speaker-a"));
        assert_eq!(app.world().resource::<MutationFailureEvents>().warnings, 1);
        assert_eq!(app.world().resource::<MutationFailureEvents>().restores, 1);
        assert!(
            !app.world_mut()
                .resource_mut::<DeviceRestoreRefreshState>()
                .finish_mutation(&scope, generation)
        );
    }
}

// Applied only after the existing refresh identity/generation checks.
fn patch_device_card(
    viewer: lianyin_share::EndpointId,
    world: &mut World,
    card: Entity,
    device: &AudioDeviceInfoSerializable,
    force_revoke_retryable: bool,
    i18n: &crate::i18n::I18n,
) -> bool {
    if world.get::<RetiredDeviceProjection>(card).is_some()
        || !world
            .get::<DeviceCardState>(card)
            .is_some_and(|state| state.device_id == device.id && state.device_instance_id == device.device_instance_id)
    {
        return false;
    }
    if world
        .get::<DeviceProjectionView>(card)
        .is_some_and(|view| view.matches(viewer, device, force_revoke_retryable))
    {
        return true;
    }
    let display_name = audio_device_display_name(device);
    patch_card_component(world, card, Name::new(format!("Device Card: {display_name}")));
    for entity in super::card_parts(world, card) {
        let Some(part) = world.get::<DeviceCardPart>(entity).copied() else {
            continue;
        };
        match part {
            DeviceCardPart::StatusDot => super::patch_background(world, entity, output_status_color(device.status)),
            DeviceCardPart::DisplayName => {
                patch_card_component(world, entity, Text::new(super::audio_device_name(device)));
                super::patch_text_color(world, entity, output_name_color(device));
            }
            DeviceCardPart::OriginalName => {
                patch_card_component(world, entity, Text::new(device.name.clone()));
                set_card_part_display(world, entity, has_output_alias(device));
            }
            DeviceCardPart::StatusLabel => {
                patch_card_component(world, entity, Text::new(audio_status_label(i18n, device.status)));
            }
            DeviceCardPart::OccupancyLabel => {
                patch_card_component(
                    world,
                    entity,
                    Text::new(output_sharing_label(i18n, device, viewer, force_revoke_retryable)),
                );
            }
        }
    }
    world.entity_mut(card).insert(DeviceProjectionView {
        viewer,
        device: device.clone(),
        force_revoke_retryable,
    });
    true
}

fn patch_card_component<T: Component + PartialEq>(world: &mut World, entity: Entity, value: T) {
    if world.get::<T>(entity) != Some(&value)
        && let Ok(mut target) = world.get_entity_mut(entity)
    {
        target.insert(value);
    }
}

fn set_card_part_display(world: &mut World, entity: Entity, visible: bool) {
    let display = if visible { Display::Flex } else { Display::None };
    if let Some(mut node) = world.get_mut::<Node>(entity)
        && node.display != display
    {
        node.display = display;
    }
}

pub(crate) fn refresh_matching_device_settings_dialog(
    world: &mut World,
    scope: &DeviceRestoreChangeScope,
    device: Option<&AudioDeviceInfoSerializable>,
) -> DeviceProjectionRefresh {
    refresh_matching_device_projection(world, scope, device, true)
}

pub(crate) fn refresh_matching_device_settings_dialog_only(
    world: &mut World,
    scope: &DeviceRestoreChangeScope,
    device: Option<&AudioDeviceInfoSerializable>,
) -> DeviceProjectionRefresh {
    refresh_matching_device_projection(world, scope, device, false)
}

fn refresh_matching_device_projection(
    world: &mut World,
    scope: &DeviceRestoreChangeScope,
    device: Option<&AudioDeviceInfoSerializable>,
    refresh_card: bool,
) -> DeviceProjectionRefresh {
    let DeviceRestoreChangeScope::LocalDevice { stable_device_id } = scope else {
        return DeviceProjectionRefresh::default();
    };
    let Some(device) = device.filter(|device| &device.id == stable_device_id).cloned() else {
        return DeviceProjectionRefresh::default();
    };
    let card_entity = refresh_card
        .then(|| {
            let mut cards = world.query_filtered::<(Entity, &DeviceCardState), Without<RetiredDeviceProjection>>();
            cards.iter(world).find_map(|(entity, state)| {
                (state.device_id == device.id && state.device_instance_id == device.device_instance_id)
                    .then_some(entity)
            })
        })
        .flatten();
    let dialog_target = {
        let mut query =
            world.query_filtered::<(Entity, &DeviceSettingsDialogState), Without<RetiredDeviceProjection>>();
        let dialog_state_entity = query
            .iter(world)
            .find(|(_, state)| &state.device_id == stable_device_id)
            .map(|(entity, _)| entity);
        dialog_state_entity.and_then(|dialog_state_entity| {
            let dialog_overlay = find_dialog_overlay_for_entity(world, dialog_state_entity)?;
            let mut popup_query = world.query_filtered::<Entity, With<PopupLayer>>();
            let popup_layer = popup_query.single(world).ok()?;
            Some((dialog_state_entity, dialog_overlay, popup_layer))
        })
    };
    if card_entity.is_none() && dialog_target.is_none() {
        return DeviceProjectionRefresh::default();
    }

    let force_revoke_retryable = world
        .get_resource::<DeviceRestoreRefreshState>()
        .is_some_and(|state| state.force_revoke_retryable(&device.id));
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let card = card_entity.is_some_and(|entity| {
        let Some(viewer) = world.get::<DeviceProjectionView>(entity).map(|view| view.viewer) else {
            return false;
        };
        patch_device_card(viewer, world, entity, &device, force_revoke_retryable, &i18n)
    });
    if card {
        super::zone_add_device::refresh_relation_labels(world);
    }
    let dialog = dialog_target.is_some_and(|(dialog_state_entity, dialog_overlay, popup_layer)| {
        let Some(viewer) = world
            .get::<DeviceProjectionView>(dialog_state_entity)
            .map(|view| view.viewer)
        else {
            return false;
        };
        if world
            .get::<DeviceProjectionView>(dialog_state_entity)
            .is_some_and(|view| view.matches(viewer, &device, force_revoke_retryable))
        {
            return true;
        }
        let active_tab = device_dialog_active_tab(world, dialog_state_entity);
        let above = world
            .get::<GlobalZIndex>(dialog_overlay)
            .map(|z| z.0)
            .filter(|z| *z > 100);
        if !retire_device_projection(world, dialog_state_entity, false)
            || !retire_device_projection(world, dialog_overlay, true)
        {
            return false;
        }
        let mut commands = world.commands();
        spawn_device_settings_dialog(
            viewer,
            &mut commands,
            popup_layer,
            device,
            force_revoke_retryable,
            icons,
            i18n,
            active_tab,
            above,
        );
        true
    });
    DeviceProjectionRefresh { card, dialog }
}

pub(crate) fn replace_audio_device_list_projection(
    viewer: lianyin_share::EndpointId,
    world: &mut World,
    devices: Vec<AudioDeviceInfoSerializable>,
) -> bool {
    let list_entity = {
        let mut lists = world.query_filtered::<Entity, With<AudioDeviceList>>();
        let Ok(list) = lists.single(world) else {
            return false;
        };
        list
    };
    let names: HashMap<_, _> = devices
        .iter()
        .map(|device| (device.id.clone(), audio_device_display_name(device)))
        .collect();
    let mut directories = world.query::<&mut crate::ui::widget::zone_members::ZoneOutputNames>();
    for mut directory in directories.iter_mut(world) {
        if directory.viewer == viewer && directory.names != names {
            directory.names = names.clone();
        }
    }
    let previous = world
        .get::<Children>(list_entity)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut groups = HashMap::new();
    let mut existing = HashMap::new();
    for &entity in &previous {
        let Some(group) = world.get::<DeviceProviderGroup>(entity).copied() else {
            // The output list only has a loading placeholder before its first result.
            world.despawn(entity);
            continue;
        };
        groups.insert(group.endpoint, (entity, group));
        if let Some(children) = world.get::<Children>(group.rows) {
            for card in children.iter() {
                if let Some(state) = world.get::<DeviceCardState>(card) {
                    existing.insert((state.device_id.clone(), state.device_instance_id.clone()), card);
                }
            }
        }
    }
    let force_revoke_retryable_devices = world
        .get_resource::<DeviceRestoreRefreshState>()
        .map(DeviceRestoreRefreshState::force_revoke_retryable_devices)
        .unwrap_or_default();
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let retire_card = |world: &mut World, entity| {
        // Detach before a provider can disappear so the existing deferred
        // observer cleanup still owns this retired row and its controls.
        if retire_device_projection(world, entity, true) {
            world.entity_mut(entity).remove::<ChildOf>();
        }
    };
    let providers = group_devices(devices);
    let mut ordered = Vec::with_capacity(providers.len());
    for devices in providers {
        let first = &devices[0];
        let (entity, group) = groups
            .remove(&first.endpoint_id)
            .unwrap_or_else(|| spawn_provider_group(world, first, &icons, &i18n));
        if let Some(children) = world.get::<Children>(group.heading) {
            for child in children.iter().collect::<Vec<_>>() {
                let label = match world.get::<DeviceProviderLabel>(child) {
                    Some(DeviceProviderLabel::Name) => {
                        let label = audio_source_label(&i18n, first.client_name.as_deref());
                        ui_widget::design_system::set_wrapping_label(world, child, &label);
                        continue;
                    }
                    Some(DeviceProviderLabel::Count) => {
                        let mut args = FluentArgs::new();
                        args.set("count", devices.len() as i64);
                        i18n.t_args("settings-audio-zone-device-count", &args)
                    }
                    None => continue,
                };
                patch_card_component(world, child, Text::new(label));
            }
        }
        let mut cards = Vec::with_capacity(devices.len());
        for device in devices {
            let retryable = force_revoke_retryable_devices.contains(&device.id);
            let existing = existing.remove(&(device.id.clone(), device.device_instance_id.clone()));
            let card = match existing {
                Some(card) if patch_device_card(viewer, world, card, &device, retryable, &i18n) => card,
                previous => {
                    if let Some(previous) = previous {
                        retire_card(world, previous);
                    }
                    world
                        .spawn(device_card_bundle(
                            viewer,
                            device,
                            retryable,
                            icons.clone(),
                            i18n.clone(),
                        ))
                        .id()
                }
            };
            cards.push(card);
        }
        if !world
            .get::<Children>(group.rows)
            .is_some_and(|children| children.iter().eq(cards.iter().copied()))
        {
            world.entity_mut(group.rows).replace_children(&cards);
        }
        ordered.push(entity);
    }
    for entity in existing.into_values() {
        retire_card(world, entity);
    }
    for (entity, _) in groups.into_values() {
        world.despawn(entity);
    }
    if previous != ordered {
        world.entity_mut(list_entity).replace_children(&ordered);
    }
    // Reconcile once, after all cards have their current owner and children.
    super::zone_add_device::refresh_relation_labels(world);
    true
}

pub(crate) fn on_devices_changed_device_settings_dialog(_ev: On<DevicesChanged>, mut commands: Commands) {
    commands.queue(refresh_device_settings_dialog);
}

fn refresh_device_settings_dialog(world: &mut World) {
    let entity = world
        .query_filtered::<Entity, (With<DeviceSettingsDialogState>, Without<RetiredDeviceProjection>)>()
        .single(world)
        .ok();
    let Some(dialog_state_entity) = entity else {
        return;
    };
    let read = crate::display_invalidation::DisplayRead::devices(world);
    let mut state = world.get_mut::<DeviceSettingsDialogState>(dialog_state_entity).unwrap();
    let refresh_token = uuid::Uuid::now_v7();
    state.refresh_token = refresh_token;
    if state.in_flight.is_some() {
        state.dirty = true;
        return;
    }
    state.in_flight = Some(refresh_token);
    let dialog_state = state.clone();
    drop(state);
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let loaded: anyhow::Result<_> = async {
            let viewer: EndpointId = ivk.get_local_identity().await?.public_key.parse()?;
            let devices = ivk.get_output_devices().await?;
            Ok((viewer, devices))
        }
        .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get::<RetiredDeviceProjection>(dialog_state_entity).is_some() {
                return;
            }
            let Some(mut current) = world.get_mut::<DeviceSettingsDialogState>(dialog_state_entity) else {
                return;
            };
            if current.in_flight != Some(refresh_token) {
                return;
            }
            current.in_flight = None;
            let follow_up = std::mem::take(&mut current.dirty);
            let qualified = current.refresh_token == refresh_token && read.is_current();
            drop(current);
            if follow_up {
                refresh_device_settings_dialog(world);
                return;
            }
            if !qualified {
                return;
            }
            let (viewer, devices) = match loaded {
                Ok(value) => value,
                Err(error) => {
                    warn!(%error, "device dialog refresh failed; retaining content");
                    return;
                }
            };

            let Some(dialog_overlay) = find_dialog_overlay_for_entity(world, dialog_state_entity) else {
                return;
            };

            let latest_device = devices.into_iter().find(|device| {
                device.id == dialog_state.device_id && device.device_instance_id == dialog_state.device_instance_id
            });

            let mut popup_query = world.query_filtered::<Entity, With<PopupLayer>>();
            let Ok(popup_layer) = popup_query.single(world) else {
                return;
            };

            let icons = world.resource::<ResSvgIcons>().icons.clone();
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            let force_revoke_retryable = latest_device.as_ref().is_some_and(|device| {
                world
                    .get_resource::<DeviceRestoreRefreshState>()
                    .is_some_and(|state| state.force_revoke_retryable(&device.id))
            });
            if latest_device.as_ref().is_some_and(|device| {
                world
                    .get::<DeviceProjectionView>(dialog_state_entity)
                    .is_some_and(|view| view.matches(viewer, device, force_revoke_retryable))
            }) {
                return;
            }
            let active_tab = device_dialog_active_tab(world, dialog_state_entity);
            let above = world
                .get::<GlobalZIndex>(dialog_overlay)
                .map(|z| z.0)
                .filter(|z| *z > 100);
            retire_device_projection(world, dialog_state_entity, false);
            retire_device_projection(world, dialog_overlay, true);
            let mut commands = world.commands();
            if let Some(device) = latest_device {
                spawn_device_settings_dialog(
                    viewer,
                    &mut commands,
                    popup_layer,
                    device,
                    force_revoke_retryable,
                    icons,
                    i18n,
                    active_tab,
                    above,
                );
            }
        });
        Ok(cq)
    }));
}

fn device_dialog_active_tab(world: &mut World, state: Entity) -> usize {
    let Some(owner) = world.get::<ChildOf>(state).map(ChildOf::parent) else {
        return 0;
    };
    world
        .query::<(&crate::ui::widget::section_tabs::SectionTabs, &ui_widget::TabBar)>()
        .iter(world)
        .find(|(tabs, _)| tabs.0 == owner)
        .map(|(_, bar)| bar.active_index)
        .unwrap_or(0)
}

fn retire_device_projection(world: &mut World, entity: Entity, root: bool) -> bool {
    let Ok(mut projection) = world.get_entity_mut(entity) else {
        return false;
    };
    projection.insert((
        RetiredDeviceProjection {
            cleanup_armed: false,
            root,
        },
        InteractionDisabled,
    ));
    if let Some(mut node) = projection.get_mut::<Node>() {
        node.display = Display::None;
    }
    true
}

fn queue_retire_owner_strong_action(commands: &mut Commands, overlay: Entity) {
    commands.queue(move |world: &mut World| {
        retire_device_projection(world, overlay, true);
    });
}

pub(crate) fn cleanup_retired_device_projections(
    mut commands: Commands,
    mut retired: Query<(Entity, &mut RetiredDeviceProjection)>,
) {
    for (entity, mut state) in &mut retired {
        if !state.root {
            continue;
        }
        if !state.cleanup_armed {
            state.cleanup_armed = true;
            continue;
        }
        commands.queue(move |world: &mut World| {
            let Ok(current) = world.get_entity(entity) else {
                return;
            };
            if !current
                .get::<RetiredDeviceProjection>()
                .is_some_and(|state| state.root && state.cleanup_armed)
            {
                return;
            }
            world.entity_mut(entity).despawn();
        });
    }
}

fn claim_container() -> impl Bundle {
    (Node::default(), ClassList::new("ordinary-action-row"))
}

fn device_claim_row(label: String, value: String, action_button: impl Bundle) -> impl Bundle {
    (
        claim_container(),
        children![ui_widget::design_system::choice_copy(label, value), action_button],
    )
}

fn device_claim_label_row(label: String, value: String) -> impl Bundle {
    (
        claim_container(),
        children![ui_widget::design_system::choice_copy(label, value)],
    )
}

// Keep asynchronous hardware results attached to the initiating, still active window.
fn claim_source_is_current(world: &mut World, source: Entity) -> bool {
    if world.get_entity(source).is_err() {
        return false;
    }
    let mut current = source;
    loop {
        if world.get::<RetiredDeviceProjection>(current).is_some()
            || world
                .get::<Node>(current)
                .is_some_and(|node| node.display == Display::None)
            || world.get::<Visibility>(current) == Some(&Visibility::Hidden)
        {
            return false;
        }
        let Some(parent) = world.get::<ChildOf>(current) else {
            break;
        };
        current = parent.parent();
    }
    let Some(overlay) = find_dialog_overlay_for_entity(world, source) else {
        return false;
    };
    if world.get::<Visibility>(overlay) == Some(&Visibility::Hidden) {
        return false;
    }
    let z = world.get::<GlobalZIndex>(overlay).map_or(0, |z| z.0);
    !world
        .query_filtered::<(Entity, &GlobalZIndex, Option<&Visibility>), With<ui_widget::DialogOverlay>>()
        .iter(world)
        .any(|(entity, other, visible)| entity != overlay && other.0 >= z && visible != Some(&Visibility::Hidden))
}

#[derive(Component)]
pub(crate) struct RemoteClaimInFlight {
    endpoint_id: String,
    terminal_requests: HashSet<uuid::Uuid>,
}

#[derive(Component)]
pub(crate) struct RemoteClaimPending {
    endpoint_id: String,
    request_id: uuid::Uuid,
    deadline: std::time::Instant,
}

pub(crate) fn on_remote_claim_resolution(
    event: On<WarningEvent>,
    mut in_flight: Query<&mut RemoteClaimInFlight>,
    pending: Query<(Entity, &RemoteClaimPending)>,
    mut commands: Commands,
) {
    if !matches!(
        event.i18n_key.as_str(),
        "remote-claim-approved"
            | "remote-claim-rejected"
            | "remote-claim-cancelled"
            | "remote-claim-expired"
            | "remote-claim-conflict"
            | "remote-claim-device-gone"
            | "remote-claim-permission-revoked"
            | "remote-claim-remote-offline"
    ) {
        return;
    }
    let Some(endpoint_id) = event.args.get("endpoint_id") else {
        return;
    };
    let Some(request_id) = event
        .args
        .get("request_id")
        .and_then(|id| id.parse::<uuid::Uuid>().ok())
    else {
        return;
    };
    // A terminal Emit may reach the UI before the Invoke's Pending CQ. Retain
    // only the IDs observed while this button's actual submission is in flight.
    for mut submission in &mut in_flight {
        if &submission.endpoint_id == endpoint_id {
            submission.terminal_requests.insert(request_id);
        }
    }
    for (entity, pending) in &pending {
        if &pending.endpoint_id == endpoint_id && pending.request_id == request_id {
            commands.trigger(ui_widget::RequestDialogClose { entity });
        }
    }
}

pub(crate) fn expire_remote_claim_pending(
    pending: Query<(Entity, &RemoteClaimPending)>,
    mut demand: ResMut<ui_widget::UiUpdateDemand>,
    mut commands: Commands,
) {
    let now = std::time::Instant::now();
    for (entity, pending) in &pending {
        if now >= pending.deadline {
            commands.trigger(ui_widget::RequestDialogClose { entity });
            commands.trigger(WarningEvent {
                i18n_key: "settings-audio-claim-pending-expired".into(),
                args: Default::default(),
            });
        } else {
            demand.wake_at(pending.deadline);
        }
    }
}

fn claim_action_button(
    label: String,
    device_id: DeviceId,
    device_instance_id: Option<String>,
    action: ClaimActionKind,
) -> impl Bundle {
    (
        ui_widget::design_system::labelled_button(label, ui_widget::design_system::ButtonKind::Secondary, None),
        observe(
            move |ev: On<TapActivate>, disabled: Query<(), With<InteractionDisabled>>, mut commands: Commands| {
                let source = ev.event_target();
                if disabled.contains(source) {
                    return;
                }
                commands.entity(source).insert(InteractionDisabled);
                let device_id = device_id.clone();
                let device_instance_id = device_instance_id.clone();
                let action = action.clone();
                if let ClaimActionKind::RemoteClaim(endpoint_id) = &action {
                    commands.entity(source).insert(RemoteClaimInFlight {
                        endpoint_id: endpoint_id.clone(),
                        terminal_requests: HashSet::new(),
                    });
                }
                commands.trigger(AsyncTask::spawn(async move |ivk| {
                    let mut cq = CommandQueue::default();
                    let result: anyhow::Result<()> = match action {
                        ClaimActionKind::LocalClaim => {
                            ivk.claim_device(ClaimDeviceInvoke {
                                device_id,
                                device_instance_id,
                            })
                            .await
                        }
                        ClaimActionKind::LocalRelease => {
                            ivk.release_device(ReleaseDeviceInvoke {
                                device_id,
                                device_instance_id,
                            })
                            .await
                        }
                        ClaimActionKind::LocalForceReleaseOccupancy {
                            device_name,
                            remote_owner,
                            expected_share_revision,
                            occupant_endpoint_id,
                            occupant_claim_request_id,
                            allow_auto_restore,
                        } => {
                            cq.push(move |world: &mut World| {
                                if !claim_source_is_current(world, source) {
                                    return;
                                }
                                world.trigger(OpenForceReleaseDialog {
                                    device_id,
                                    device_instance_id,
                                    device_name,
                                    expected_share_revision,
                                    action: OwnerStrongAction::ForceReleaseOccupancy {
                                        remote_owner,
                                        occupant_endpoint_id,
                                        occupant_claim_request_id,
                                        allow_auto_restore,
                                    },
                                });
                            });
                            Ok(())
                        }
                        ClaimActionKind::LocalRevokeSharingRelations {
                            device_name,
                            expected_share_revision,
                        } => {
                            cq.push(move |world: &mut World| {
                                if !claim_source_is_current(world, source) {
                                    return;
                                }
                                world.trigger(OpenForceReleaseDialog {
                                    device_id,
                                    device_instance_id,
                                    device_name,
                                    expected_share_revision,
                                    action: OwnerStrongAction::RevokeSharingRelations,
                                });
                            });
                            Ok(())
                        }
                        ClaimActionKind::RemoteClaim(endpoint_id) => {
                            let pending_endpoint_id = endpoint_id.clone();
                            let result = ivk
                                .request_remote_claim(RequestRemoteClaimInvoke {
                                    endpoint_id,
                                    device_id,
                                    device_instance_id,
                                })
                                .await;
                            if let Ok(RequestRemoteClaimReturn::Pending {
                                request_id,
                                expires_at_ms,
                            }) = &result
                            {
                                let request_id = *request_id;
                                let expires_at_ms = *expires_at_ms;
                                cq.push(move |world: &mut World| {
                                    let already_resolved =
                                        world.get::<RemoteClaimInFlight>(source).is_some_and(|submission| {
                                            submission.endpoint_id == pending_endpoint_id
                                                && submission.terminal_requests.contains(&request_id)
                                        });
                                    if let Ok(mut button) = world.get_entity_mut(source) {
                                        button.remove::<RemoteClaimInFlight>();
                                    }
                                    if already_resolved || !claim_source_is_current(world, source) {
                                        return;
                                    }
                                    world.trigger(ui_widget::RequestDialogClose { entity: source });
                                    world.trigger(OpenRemoteClaimPendingDialog {
                                        endpoint_id: pending_endpoint_id.clone(),
                                        request_id,
                                        expires_at_ms,
                                    });
                                });
                            }
                            result.map(|_| ())
                        }
                        ClaimActionKind::RemoteRelease(endpoint_id) => {
                            ivk.release_remote_claim(ReleaseRemoteClaimInvoke {
                                endpoint_id,
                                device_id,
                                device_instance_id,
                            })
                            .await
                        }
                    };
                    cq.push(move |world: &mut World| {
                        if world.get_entity(source).is_ok() {
                            world
                                .entity_mut(source)
                                .remove::<(InteractionDisabled, RemoteClaimInFlight)>();
                        }
                        if result.is_err() && claim_source_is_current(world, source) {
                            world.trigger(WarningEvent {
                                i18n_key: "settings-audio-device-mutation-failed".into(),
                                args: Default::default(),
                            });
                        }
                    });
                    Ok(cq)
                }));
            },
        ),
    )
}

pub(crate) fn on_open_remote_claim_pending_dialog(
    ev: On<OpenRemoteClaimPendingDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
    overlays: Query<&GlobalZIndex, With<ui_widget::DialogOverlay>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found; skip remote claim pending dialog");
        return;
    };

    let title = i18n.t("settings-audio-claim-pending-title");
    let body_text = i18n.t("settings-audio-claim-pending-body");
    let close_label = i18n.t("close");
    let cancel_request_label = i18n.t("cancel");
    let endpoint_id = ev.endpoint_id.clone();
    let request_id = ev.request_id;
    let pending_endpoint_id = endpoint_id.clone();
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(i64::MAX as u128) as i64;
    let remaining = std::time::Duration::from_millis(ev.expires_at_ms.saturating_sub(now_ms).max(0) as u64);
    let deadline = std::time::Instant::now()
        .checked_add(remaining)
        .unwrap_or_else(std::time::Instant::now);

    let z_index = ui_widget::next_dialog_z(&overlays);
    ui_widget::spawn_dialog_with_footer_at_z(
        &mut commands,
        popup_layer,
        &title,
        360.0,
        icons.icons.x(),
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn((
                RemoteClaimPending {
                    endpoint_id: pending_endpoint_id,
                    request_id,
                    deadline,
                },
                Text::new(body_text.clone()),
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    bevy::text::LineHeight::Px(20.0),
                ),
                ThemeTextColor(tokens::ZONE_TEXT),
            ));
        }),
        Some(SpawnWith(move |footer: &mut ChildSpawner| {
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (close_label).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose {
                        entity: ev.event_target(),
                    });
                }),
            ));
            let endpoint_id = endpoint_id.clone();
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (cancel_request_label).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                observe(
                    move |ev: On<Activate>, disabled: Query<(), With<InteractionDisabled>>, mut commands: Commands| {
                        let source = ev.event_target();
                        if disabled.contains(source) {
                            return;
                        }
                        commands.entity(source).insert(InteractionDisabled);
                        let endpoint_id = endpoint_id.clone();
                        commands.trigger(AsyncTask::spawn(async move |ivk| {
                            let result = ivk
                                .cancel_remote_claim_request(CancelRemoteClaimRequestInvoke {
                                    endpoint_id,
                                    request_id,
                                })
                                .await;
                            let mut cq = CommandQueue::default();
                            cq.push(move |world: &mut World| {
                                if world.get_entity(source).is_err() {
                                    return;
                                }
                                world.entity_mut(source).remove::<InteractionDisabled>();
                                match result {
                                    Ok(
                                        CancelRemoteClaimRequestReturn::Cancelled
                                        | CancelRemoteClaimRequestReturn::NotFound,
                                    ) => {
                                        world.trigger(ui_widget::RequestDialogClose { entity: source });
                                    }
                                    Ok(CancelRemoteClaimRequestReturn::AlreadyResolving) => {}
                                    Err(_) if claim_source_is_current(world, source) => {
                                        world.trigger(WarningEvent {
                                            i18n_key: "settings-audio-device-mutation-failed".into(),
                                            args: Default::default(),
                                        });
                                    }
                                    Err(_) => {}
                                }
                            });
                            Ok(cq)
                        }));
                    },
                ),
            ));
        })),
        z_index,
    );
}

pub(crate) fn on_open_force_release_dialog(
    ev: On<OpenForceReleaseDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
    overlays: Query<&GlobalZIndex, With<ui_widget::DialogOverlay>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let title = match &ev.action {
        OwnerStrongAction::ForceReleaseOccupancy { .. } => i18n.t("settings-audio-force-release-confirm-title"),
        OwnerStrongAction::RevokeSharingRelations => i18n.t("settings-audio-revoke-sharing"),
    };
    let cancel_label = i18n.t("cancel");
    let confirm_label = i18n.t("confirm");
    let mut args = FluentArgs::new();
    args.set("name", ev.device_name.clone());
    let body_text = match &ev.action {
        OwnerStrongAction::ForceReleaseOccupancy {
            remote_owner,
            allow_auto_restore,
            ..
        } => {
            args.set("owner", remote_owner.clone());
            let key = if *allow_auto_restore {
                "settings-audio-force-release-confirm-body-auto-on"
            } else {
                "settings-audio-force-release-confirm-body-auto-off"
            };
            i18n.t_args(key, &args)
        }
        OwnerStrongAction::RevokeSharingRelations => i18n.t_args("settings-audio-revoke-sharing-confirm-body", &args),
    };
    let device_id = ev.device_id.clone();
    let device_instance_id = ev.device_instance_id.clone();
    let expected_share_revision = ev.expected_share_revision;
    let action = ev.action.clone();

    let (overlay_entity, panel, slots) = ui_widget::spawn_dialog_slots(&mut commands, popup_layer, 420.0);
    commands
        .entity(overlay_entity)
        .insert((
            Name::new("Owner Strong Action Dialog"),
            OwnerStrongActionDialog,
            OwnerStrongActionCloseControl::Backdrop,
            ui_widget::ManagedDialogClose,
            GlobalZIndex(ui_widget::next_dialog_z(&overlays)),
        ))
        .observe(move |_: On<ui_widget::RequestDialogClose>, mut commands: Commands| {
            queue_retire_owner_strong_action(&mut commands, overlay_entity);
        });
    commands.entity(panel).insert((
        Name::new("Owner Strong Action Container"),
        ClassList::new("dialog ly-standard-dialog ordinary-action-dialog"),
    ));
    let close_label = i18n.t("close");
    let close_icon = icons.icons.x();
    commands.entity(slots.header).with_children(move |header| {
        header.spawn(ui_widget::dialog_heading_copy(title, None));
        header.spawn((
            Node::default(),
            ui_widget::design_system::icon_button_root(close_label, ui_widget::design_system::ButtonKind::Ghost),
            children![ui_widget::design_system::button_icon(close_icon)],
            OwnerStrongActionCloseControl::CloseButton,
            observe(move |_: On<Activate>, mut commands: Commands| {
                queue_retire_owner_strong_action(&mut commands, overlay_entity);
            }),
        ));
    });
    commands
        .entity(slots.body)
        .with_child((Text::new(body_text), ClassList::new("ly-dialog-description")));
    commands.entity(slots.footer).with_children(move |footer| {
        let cancel_overlay = overlay_entity;
        footer.spawn((
            OwnerStrongActionCloseControl::Cancel,
            (
                ui_widget::design_system::labelled_button(
                    (cancel_label).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                observe(move |_: On<Activate>, mut commands: Commands| {
                    queue_retire_owner_strong_action(&mut commands, cancel_overlay);
                }),
            ),
        ));
        let device_id = device_id.clone();
        let action = action.clone();
        footer.spawn((
            OwnerStrongActionCloseControl::Confirm,
            (
                ui_widget::design_system::labelled_button(
                    (confirm_label).into(),
                    ui_widget::design_system::ButtonKind::Primary,
                    None,
                ),
                observe(
                    move |_ev: On<Activate>,
                          mut commands: Commands,
                          mut refresh_state: ResMut<DeviceRestoreRefreshState>| {
                        let device_id = device_id.clone();
                        let device_instance_id = device_instance_id.clone();
                        let action = action.clone();
                        let scope = DeviceRestoreChangeScope::LocalDevice {
                            stable_device_id: device_id.clone(),
                        };
                        let Some(generation) = refresh_state.begin_mutation(&scope) else {
                            commands.trigger(DevicesChanged);
                            queue_retire_owner_strong_action(&mut commands, overlay_entity);
                            return;
                        };
                        queue_retire_owner_strong_action(&mut commands, overlay_entity);
                        if matches!(&action, OwnerStrongAction::RevokeSharingRelations) {
                            refresh_state.clear_force_revoke_retryable(&scope, generation);
                        }
                        commands.trigger(AsyncTask::spawn(async move |ivk| {
                            let (result, mutation_kind) = match action {
                                OwnerStrongAction::ForceReleaseOccupancy {
                                    occupant_endpoint_id,
                                    occupant_claim_request_id,
                                    ..
                                } => (
                                    ivk.force_release_device(ForceReleaseDeviceInvoke {
                                        device_id,
                                        device_instance_id,
                                        expected_share_revision,
                                        occupant_endpoint_id,
                                        occupant_claim_request_id,
                                    })
                                    .await,
                                    OwnerMutationKind::ForceReleaseOccupancy,
                                ),
                                OwnerStrongAction::RevokeSharingRelations => (
                                    ivk.force_revoke_device_sharing(ForceRevokeDeviceSharingInvoke {
                                        device_id,
                                        device_instance_id,
                                        expected_share_revision,
                                    })
                                    .await,
                                    OwnerMutationKind::RevokeSharingRelations,
                                ),
                            };
                            let mut cq = CommandQueue::default();
                            cq.push(move |world: &mut World| match result {
                                Ok(outcome) => {
                                    apply_owner_mutation_outcome(world, scope, generation, outcome, mutation_kind);
                                }
                                Err(error) => {
                                    warn!(%error, ?mutation_kind, "owner device mutation invoke failed");
                                    apply_owner_mutation_invoke_error(world, scope, generation, mutation_kind);
                                }
                            });
                            Ok(cq)
                        }));
                    },
                ),
            ),
        ));
    });
}

/// 设备启用/禁用开关控件
fn device_toggle_widget(label: String, device_id: DeviceId, is_enabled: bool) -> impl Bundle {
    (
        Node { ..default() },
        Children::spawn(SpawnWith(move |cs: &mut RelatedSpawner<ChildOf>| {
            let mut toggle = cs.spawn(ui_widget::design_system::switch_control(
                label,
                (
                    observe(checkbox_self_update),
                    observe({
                        let device_id = device_id.clone();
                        move |ev: On<ValueChange<bool>>, mut commands: Commands| {
                            let device_id = device_id.clone();
                            let new_enabled = ev.value;
                            commands.trigger(AsyncTask::spawn(async move |ivk| {
                                let mut cq = CommandQueue::default();
                                let outcome = ivk
                                    .set_device_enabled(SetDeviceEnabledInvoke {
                                        device_id,
                                        enabled: new_enabled,
                                    })
                                    .await?;
                                if !outcome.issues.is_empty() {
                                    cq.push(|world: &mut World| {
                                        world.commands().trigger(WarningEvent {
                                            i18n_key: "settings-audio-config-saved-partial".into(),
                                            args: Default::default(),
                                        });
                                    });
                                }
                                Ok(cq)
                            }));
                        }
                    }),
                ),
            ));
            if is_enabled {
                toggle.insert(Checked);
            }
        })),
    )
}

fn device_auto_restore_toggle_widget(
    label: String,
    device_id: DeviceId,
    expected_share_revision: u64,
    is_enabled: bool,
    mutation_enabled: bool,
) -> impl Bundle {
    (
        Node { ..default() },
        Children::spawn(SpawnWith(move |cs: &mut RelatedSpawner<ChildOf>| {
            let mut toggle = cs.spawn((
                DeviceAutoRestoreToggle {
                    device_id,
                    expected_share_revision,
                },
                ui_widget::design_system::switch_control(
                    label,
                    observe(
                        move |ev: On<ValueChange<bool>>,
                              mut commands: Commands,
                              mut refresh_state: ResMut<DeviceRestoreRefreshState>,
                              toggles: Query<&DeviceAutoRestoreToggle>| {
                            let Ok(toggle) = toggles.get(ev.source) else {
                                return;
                            };
                            let device_id = toggle.device_id.clone();
                            let expected_share_revision = toggle.expected_share_revision;
                            let allow_auto_restore = ev.value;
                            let scope = DeviceRestoreChangeScope::LocalDevice {
                                stable_device_id: device_id.clone(),
                            };
                            let Some(generation) = refresh_state.begin_mutation(&scope) else {
                                commands.trigger(DevicesChanged);
                                return;
                            };
                            commands.trigger(AsyncTask::spawn(async move |ivk| {
                                let result = ivk
                                    .set_device_auto_restore(SetDeviceAutoRestoreInvoke {
                                        device_id,
                                        expected_share_revision,
                                        allow_auto_restore,
                                    })
                                    .await;
                                let mut cq = CommandQueue::default();
                                cq.push(move |world: &mut World| match result {
                                    Ok(outcome) => {
                                        apply_owner_mutation_outcome(
                                            world,
                                            scope,
                                            generation,
                                            outcome,
                                            OwnerMutationKind::AutoRestore,
                                        );
                                    }
                                    Err(error) => {
                                        warn!(%error, "set device auto restore invoke failed");
                                        apply_owner_mutation_invoke_error(
                                            world,
                                            scope,
                                            generation,
                                            OwnerMutationKind::AutoRestore,
                                        );
                                    }
                                });
                                Ok(cq)
                            }));
                        },
                    ),
                ),
            ));
            if is_enabled {
                toggle.insert(Checked);
            }
            if !mutation_enabled {
                toggle.insert(InteractionDisabled);
            }
        })),
    )
}

pub(crate) fn output_add_to_zone_button(owner: Entity, i18n: &crate::i18n::I18n) -> impl Bundle {
    use ui_widget::design_system::{self as ds, ButtonKind};
    let (button, hovered, tab, mut classes) = ds::button_root(ButtonKind::Secondary);
    classes.add("ordinary-output-add");
    (
        button,
        hovered,
        tab,
        classes,
        Name::new("output-add-to-zone"),
        Node::default(),
        children![ds::button_label(i18n.t("settings-audio-output-add-to-zone"))],
        observe(
            move |event: On<TapActivate>,
                  cards: Query<&DeviceProjectionView, Without<RetiredDeviceProjection>>,
                  popup: Query<Entity, With<PopupLayer>>,
                  mut commands: Commands| {
                let (Ok(view), Ok(layer)) = (cards.get(owner), popup.single()) else {
                    return;
                };
                if super::zone_add_device::blocked(view.viewer, &view.device) {
                    return;
                }
                let opener = event.entity;
                let device = view.device.clone();
                let viewer = view.viewer;
                commands.queue(move |world: &mut World| {
                    open_output_assignment(world, layer, opener, owner, viewer, device)
                });
            },
        ),
    )
}

fn open_output_assignment(
    world: &mut World,
    layer: Entity,
    opener: Entity,
    owner: Entity,
    viewer: EndpointId,
    device: AudioDeviceInfoSerializable,
) {
    use crate::ui::popup::ordinary_modal;
    use ui_widget::design_system as ds;
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let Some(modal) = ordinary_modal(
        world,
        layer,
        opener,
        "output-zone-picker",
        i18n.t("settings-audio-output-add-to-zone"),
        Some(super::audio_device_name(&device).to_owned()),
    ) else {
        return;
    };
    modal.close_button(world);
    let (root, body) = (modal.root, modal.slots.body);
    if let Some(mut footer) = world.get_mut::<Node>(modal.slots.footer) {
        footer.display = Display::None;
    }
    if let Some(dialog) = world.get::<ds::ModalParts>(root).map(|parts| parts.dialog)
        && let Some(mut classes) = world.get_mut::<bevy_flair::prelude::ClassList>(dialog)
    {
        classes.add("ordinary-output-picker");
    }
    world.spawn((
        ChildOf(body),
        Text::new(i18n.t("zone-clients-loading")),
        bevy_flair::prelude::ClassList::new("ordinary-action-caption"),
    ));
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.get_all_zones().await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get_entity(body).is_err() {
                return;
            }
            world.entity_mut(body).despawn_children();
            let current = world.get::<RetiredDeviceProjection>(owner).is_none()
                && world.get::<DeviceProjectionView>(owner).is_some_and(|view| {
                    view.viewer == viewer
                        && view.device.id == device.id
                        && view.device.device_instance_id == device.device_instance_id
                        && !super::zone_add_device::blocked(viewer, &view.device)
                });
            let (Ok(zones), true) = (result, current) else {
                world.spawn((
                    ChildOf(body),
                    Text::new(i18n.t("zone-clients-unavailable")),
                    bevy_flair::prelude::ClassList::new("ordinary-action-caption"),
                ));
                return;
            };
            super::zone_add_device::reconcile_requests(world, &zones);
            let relations = super::zone_add_device::OutputZoneRelations::new(&zones);
            if !relations.can_assign(&device.id) {
                world.spawn((
                    ChildOf(body),
                    Text::new(format!(
                        "{} {}",
                        i18n.t("settings-audio-output-zone-relations"),
                        relations.names(&device.id).join(" · ")
                    )),
                    bevy_flair::prelude::ClassList::new("ordinary-action-caption"),
                ));
                return;
            }
            let choices = relations.choices();
            let no_zones = choices.len() == 0;
            if no_zones {
                world.spawn((
                    ChildOf(body),
                    Text::new(i18n.t("settings-audio-output-no-zones")),
                    bevy_flair::prelude::ClassList::new("ordinary-action-caption"),
                ));
            }
            let create_kind = if no_zones {
                ds::ButtonKind::Primary
            } else {
                ds::ButtonKind::Secondary
            };
            let icons = world.resource::<ResSvgIcons>().icons.clone();
            let rows = if no_zones {
                body
            } else {
                world
                    .spawn((
                        ChildOf(body),
                        Node::default(),
                        bevy_flair::prelude::ClassList::new("ordinary-output-picker-rows"),
                    ))
                    .id()
            };
            for (zone, title) in choices {
                if let Some(row) = super::zone_add_device::spawn_native_add_device_badge(
                    world,
                    viewer,
                    device.clone(),
                    zone,
                    icons.clone(),
                    i18n.clone(),
                    Some(&title),
                ) {
                    world.entity_mut(row).insert((
                        ChildOf(rows),
                        super::zone_add_device::OutputAddGuard {
                            owner,
                            instance: device.device_instance_id.clone(),
                        },
                    ));
                }
            }
            if super::zone_actions::should_show_available_zone_device_entry(&zones, "", &device.id) {
                let preferred = device.id;
                world.spawn((
                    ChildOf(body),
                    ds::labelled_button(i18n.t("connection-create-region"), create_kind, Some(icons.plus())),
                    observe(move |event: On<TapActivate>, mut commands: Commands| {
                        let opener = event.entity;
                        let preferred = preferred.clone();
                        commands.queue(move |world: &mut World| {
                            super::create_region::open(world, root, opener, false, Some(preferred));
                        });
                    }),
                ));
            }
        });
        Ok(cq)
    }));
}
