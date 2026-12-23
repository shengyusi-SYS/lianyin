//! One request owner keeps output-add feedback across pages and dialog lifetimes.
use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::SvgIconsArc},
    ui::ui_event::{DevicesChanged, WarningEvent},
};
#[cfg(test)]
use bevy::ui_widgets::{Button, observe};
use bevy::{
    ecs::world::CommandQueue,
    picking::hover::Hovered,
    prelude::*,
    ui::{InteractionDisabled, Pressed},
};
use lianyin_share::structs::{
    invoke::{AddDeviceToZoneInvoke, GetZoneJoinStatusInvoke, InvokeSenderTrait},
    player_state::{AudioDeviceInfoSerializable, DeviceId, DeviceRevocationState, DeviceStatus, ZoneId, ZoneInfo},
    zone_control::{ZoneJoinRequest, ZoneOutputJoinOutcome},
};
use std::collections::HashMap;
use ui_widget::{TapActivate, ThemeBackgroundColor, ThemeBorderColor, ThemeTextColor, tokens};
use uuid::Uuid;

#[derive(Clone, Debug)]
pub(crate) enum AddRequest {
    Pending(Uuid),
    Failed,
    CheckFailed,
    Confirmed,
    ProviderConsentRequired,
    AwaitingConsent(ZoneJoinRequest),
    JoinedOutputUnavailable(ZoneJoinRequest),
}

#[derive(Resource, Default)]
pub(in crate::ui::view::settings) struct AddDeviceRequests(HashMap<(String, String), AddRequest>);

#[derive(Component, Clone)]
struct AddDeviceAction {
    viewer: lianyin_share::EndpointId,
    request: (ZoneId, String),
    blocked: bool,
}
#[derive(Component, Clone)]
struct AddDeviceLabel(String);
#[derive(Component)]
struct AddDeviceSpinner;
#[derive(Component)]
struct AddDeviceName;
#[derive(Component)]
struct AddDeviceSubtitle;

#[derive(Component, Clone, PartialEq, Eq)]
pub(super) struct AddDeviceBadgeView {
    pub(super) id: DeviceId,
    pub(super) instance: Option<String>,
    name: String,
    subtitle: String,
    label: String,
    blocked: bool,
}

pub(in crate::ui::view::settings) fn blocked(
    viewer: lianyin_share::EndpointId,
    device: &AudioDeviceInfoSerializable,
) -> bool {
    !device.visible_as_zone_candidate()
        || !device.enabled
        || device.status == DeviceStatus::Error
        || device.revocation_state == DeviceRevocationState::Revoking
        || (device.status == DeviceStatus::Disconnected && !device.is_unavailable_remote_default_output())
        || device
            .occupancy
            .is_occupied_by_other(device.endpoint_id.unwrap_or(viewer), viewer)
}

fn begin_request(requests: &mut HashMap<(String, String), AddRequest>, zone: &str, device: &str, id: Uuid) -> bool {
    if requests.iter().any(|((_, candidate), request)| {
        candidate == device && matches!(request, AddRequest::Pending(_) | AddRequest::Confirmed)
    }) {
        return false;
    }
    requests.insert((zone.into(), device.into()), AddRequest::Pending(id));
    true
}

#[cfg(test)]
pub(super) fn add_device_badge(
    viewer: lianyin_share::EndpointId,
    device: AudioDeviceInfoSerializable,
    zone: ZoneId,
    icons: SvgIconsArc,
    i18n: I18n,
) -> impl Bundle {
    add_device_badge_with_title(viewer, device, zone, icons, i18n, None)
}

#[cfg(test)]
pub(super) fn add_device_badge_with_title(
    viewer: lianyin_share::EndpointId,
    device: AudioDeviceInfoSerializable,
    zone: ZoneId,
    icons: SvgIconsArc,
    i18n: I18n,
    title: Option<String>,
) -> impl Bundle {
    let zone_choice = title.is_some();
    let view = add_device_badge_view(viewer, &device, &i18n, title.as_deref());
    let glyph = if zone_choice { icons.radio() } else { icons.speaker() };
    (
        Button,
        Hovered::default(),
        bevy::input_focus::tab_navigation::TabIndex(0),
        AddDeviceAction {
            viewer,
            request: (zone, view.id.clone()),
            blocked: view.blocked,
        },
        view.clone(),
        Node {
            align_items: AlignItems::Center,
            row_gap: Val::Px(12.0),
            column_gap: Val::Px(12.0),
            padding: UiRect::vertical(Val::Px(16.0)),
            min_height: Val::Px(44.0),
            border: UiRect::bottom(Val::Px(1.0)),
            max_width: Val::Percent(100.0),
            min_width: Val::Px(0.0),
            ..default()
        },
        ThemeBackgroundColor(tokens::TRANSPARENT),
        ThemeBorderColor(tokens::ZONE_BORDER),
        children![
            (
                bevy::picking::Pickable::IGNORE,
                crate::ui::widget::audio_entity::entity_glyph(
                    if zone_choice {
                        crate::ui::widget::audio_entity::AudioEntityKind::Zone
                    } else {
                        crate::ui::widget::audio_entity::AudioEntityKind::Output
                    },
                    Some(glyph),
                ),
            ),
            (
                bevy::picking::Pickable::IGNORE,
                Node {
                    flex_direction: FlexDirection::Column,
                    row_gap: Val::Px(4.0),
                    column_gap: Val::Px(4.0),
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: Val::Percent(0.0),
                    min_width: Val::Px(0.0),
                    overflow: Overflow::hidden(),
                    ..default()
                },
                children![
                    (
                        bevy::picking::Pickable::IGNORE,
                        AddDeviceName,
                        Text::new(view.name),
                        (
                            Node {
                                min_width: Val::Px(0.0),
                                ..default()
                            },
                            TextFont {
                                font_size: bevy::text::FontSize::Px(14.0),
                                ..default()
                            },
                        ),
                        ThemeTextColor(tokens::ZONE_TEXT)
                    ),
                    (
                        bevy::picking::Pickable::IGNORE,
                        AddDeviceSubtitle,
                        Text::new(view.subtitle),
                        (
                            Node {
                                min_width: Val::Px(0.0),
                                ..default()
                            },
                            TextFont {
                                font_size: bevy::text::FontSize::Px(12.0),
                                ..default()
                            },
                        ),
                        ThemeTextColor(tokens::ZONE_SECONDARY)
                    ),
                ],
            ),
            (
                bevy::picking::Pickable::IGNORE,
                AddDeviceLabel(view.label.clone()),
                Text::new(view.label),
                (
                    Node {
                        padding: UiRect::axes(Val::Px(10.0), Val::Px(8.0),),
                        border_radius: BorderRadius::all(Val::Px(8.0)),
                        border: UiRect::all(Val::Px(1.0)),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    TextFont {
                        font_size: bevy::text::FontSize::Px(13.0),
                        ..default()
                    },
                ),
                TextLayout::no_wrap(),
                ThemeTextColor(tokens::ZONE_SECONDARY),
                ThemeBackgroundColor(tokens::ZONE_SURFACE),
                ThemeBorderColor(tokens::ZONE_BORDER)
            ),
            (
                bevy::picking::Pickable::IGNORE,
                AddDeviceSpinner,
                icons.refresh_cw(),
                Node {
                    display: Display::None,
                    width: Val::Px(12.0),
                    height: Val::Px(12.0),
                    flex_shrink: 0.0,
                    ..default()
                },
                ThemeTextColor(tokens::ZONE_ACCENT),
                UiTransform::default(),
                ui_widget::SpinnerSpeed::default()
            )
        ],
        observe(on_add_device),
    )
}

#[derive(Component, Default, Clone)]
struct NativeAddDevice;
pub(in crate::ui::view::settings) fn spawn_native_add_device_badge(
    world: &mut World,
    viewer: lianyin_share::EndpointId,
    device: AudioDeviceInfoSerializable,
    zone: ZoneId,
    icons: SvgIconsArc,
    i18n: I18n,
    title: Option<&str>,
) -> Option<Entity> {
    use bevy_flair::prelude::*;
    use ui_widget::design_system::{self as ds, ButtonKind};
    let view = add_device_badge_view(viewer, &device, &i18n, title);
    let name = view.name.clone();
    let subtitle = view.subtitle.clone();
    let label = view.label.clone();
    let label_marker = AddDeviceLabel(label.clone());
    let entity=match world.spawn_scene(ds::button_with_content(bsn_list! {
        @ds::svg_icon(if title.is_some() { icons.radio() } else { icons.speaker() })
        -- Node::default() ClassList::new("zone-detail-copy") Pickable::IGNORE Children [
            Text(name) template(|_|Ok(AddDeviceName)) ClassList::new("zone-detail-name") Pickable::IGNORE
            -- Text(subtitle) template(|_|Ok(AddDeviceSubtitle)) ClassList::new("zone-detail-muted") Pickable::IGNORE
        ]
        -- Text(label) ~{label_marker} ClassList::new("zone-candidate-feedback") Pickable::IGNORE
        -- @ds::svg_icon(icons.refresh_cw()) template(|_|Ok(AddDeviceSpinner))
        Node {display:Display::None} UiTransform::default() ~{ui_widget::SpinnerSpeed::default()}
    },ButtonKind::Ghost)) {
        Ok(mut entity)=>{entity.insert((NativeAddDevice,ClassList::new("button ghost zone-output-candidate"),AddDeviceAction {viewer,request:(zone,view.id.clone()),blocked:view.blocked},view)).observe(on_add_device);entity.id()}
        Err(error)=>{error!(?error,"could not mount output candidate");return None}
    };
    Some(entity)
}
fn add_device_badge_view(
    viewer: lianyin_share::EndpointId,
    device: &AudioDeviceInfoSerializable,
    i18n: &I18n,
    title: Option<&str>,
) -> AddDeviceBadgeView {
    let unavailable = blocked(viewer, device);
    let status = if !device.enabled {
        i18n.t("settings-audio-status-disabled")
    } else if device
        .occupancy
        .is_occupied_by_other(device.endpoint_id.unwrap_or(viewer), viewer)
    {
        i18n.t("settings-audio-zone-add-occupied")
    } else if device.is_unavailable_remote_default_output() {
        i18n.t("zone-clients-unavailable")
    } else if matches!(
        device.status,
        DeviceStatus::Disconnected | DeviceStatus::Opening | DeviceStatus::Recovering | DeviceStatus::Error
    ) {
        super::audio_status_label(i18n, device.status)
    } else {
        String::new()
    };
    let zone_choice = title.is_some();
    let name = title.unwrap_or_else(|| super::audio_device_name(device)).to_owned();
    let source = if zone_choice {
        i18n.t("settings-audio-zone-local-host")
    } else if let Some(client) = device.client_name.as_deref().filter(|name| !name.trim().is_empty()) {
        format!("{} {client}", i18n.t("metadata-updates-source"))
    } else {
        i18n.t("settings-audio-source-local")
    };
    let subtitle = if status.is_empty() {
        source
    } else {
        format!("{source} · {status}")
    };
    let label = i18n.t(if unavailable {
        "zone-clients-unavailable"
    } else {
        "settings-audio-zone-add"
    });
    AddDeviceBadgeView {
        id: device.id.clone(),
        instance: device.device_instance_id.clone(),
        name,
        subtitle,
        label,
        blocked: unavailable,
    }
}

/// Update only the parts affected by a new output projection; instance changes
/// replace the row so a retained interaction never targets a different device.
pub(super) fn patch_add_device_badge(
    world: &mut World,
    entity: Entity,
    viewer: lianyin_share::EndpointId,
    device: &AudioDeviceInfoSerializable,
    i18n: &I18n,
) -> bool {
    let next = add_device_badge_view(viewer, device, i18n, None);
    let Some(current) = world.get::<AddDeviceBadgeView>(entity) else {
        return false;
    };
    if current.id != next.id || current.instance != next.instance {
        return false;
    }
    if current == &next {
        return true;
    }
    if world
        .get::<AddDeviceAction>(entity)
        .is_none_or(|action| action.blocked != next.blocked)
        && let Some(mut action) = world.get_mut::<AddDeviceAction>(entity)
    {
        action.blocked = next.blocked;
    }
    for child in super::card_parts(world, entity) {
        let text = if world.get::<AddDeviceName>(child).is_some() {
            Some(&next.name)
        } else if world.get::<AddDeviceSubtitle>(child).is_some() {
            Some(&next.subtitle)
        } else {
            None
        };
        if let Some(text) = text
            && let Some(mut current) = world.get_mut::<Text>(child)
            && current.0 != *text
        {
            current.0.clone_from(text);
        }
        if world
            .get::<AddDeviceLabel>(child)
            .is_some_and(|label| label.0 != next.label)
            && let Some(mut label) = world.get_mut::<AddDeviceLabel>(child)
        {
            label.0.clone_from(&next.label);
        }
    }
    world.entity_mut(entity).insert(next);
    true
}

#[derive(Component)]
pub(super) struct OutputAddGuard {
    pub(super) owner: Entity,
    pub(super) instance: Option<String>,
}

fn on_add_device(
    ev: On<TapActivate>,
    buttons: Query<(&AddDeviceAction, Option<&OutputAddGuard>)>,
    devices: Query<
        (
            &super::device_card::DeviceProjectionView,
            Has<super::device_card::DeviceSettingsDialogState>,
        ),
        Without<super::device_card::RetiredDeviceProjection>,
    >,
    mut requests: ResMut<AddDeviceRequests>,
    mut commands: Commands,
) {
    let Ok((button, guard)) = buttons.get(ev.event_target()) else {
        return;
    };
    if button.blocked {
        return;
    }
    if let Some(guard) = guard {
        let same_device = |view: &super::device_card::DeviceProjectionView| {
            view.viewer == button.viewer && view.device.id == button.request.1
        };
        let view = devices
            .get(guard.owner)
            .ok()
            .map(|(view, _)| view)
            .filter(|view| same_device(view))
            .or_else(|| {
                // A refreshed detail is newer than a retained list card.
                devices
                    .iter()
                    .find(|(view, detail)| *detail && same_device(view))
                    .or_else(|| devices.iter().find(|(view, _)| same_device(view)))
                    .map(|(view, _)| view)
            });
        if !view
            .is_some_and(|view| view.device.device_instance_id == guard.instance && !blocked(view.viewer, &view.device))
        {
            commands.trigger(WarningEvent {
                i18n_key: "settings-network-pending-device-unavailable".into(),
                args: HashMap::new(),
            });
            return;
        }
    }
    if let Some(AddRequest::AwaitingConsent(request) | AddRequest::JoinedOutputUnavailable(request)) =
        requests.0.get(&button.request)
    {
        commands.trigger(crate::ui::widget::zone_members::OpenZoneJoinProgress {
            request: request.clone(),
            source: ev.entity,
        });
        return;
    }
    let allow_provider_view = matches!(
        requests.0.get(&button.request),
        Some(AddRequest::ProviderConsentRequired)
    );
    let check_before_retry = matches!(requests.0.get(&button.request), Some(AddRequest::CheckFailed));
    dispatch_add(
        &mut commands,
        &mut requests,
        button.request.clone(),
        allow_provider_view,
        check_before_retry,
    );
}

pub(in crate::ui::view::settings) fn begin_created_zone_outputs(
    world: &mut World,
    zone: &ZoneId,
    outputs: &[DeviceId],
) {
    world.resource_scope(|world, mut requests: Mut<AddDeviceRequests>| {
        let mut commands = world.commands();
        for device in outputs {
            dispatch_add(
                &mut commands,
                &mut requests,
                (zone.clone(), device.clone()),
                false,
                false,
            );
        }
    });
}

impl AddDeviceRequests {
    pub(in crate::ui::view::settings) fn confirmed(&self, zone: &ZoneId, device: &DeviceId) -> bool {
        matches!(self.0.get(&(zone.clone(), device.clone())), Some(AddRequest::Confirmed))
    }
}

#[derive(Component)]
pub(in crate::ui::view::settings) struct CreatedZoneOutputAttached;

fn dispatch_add(
    commands: &mut Commands,
    requests: &mut AddDeviceRequests,
    (zone, device): (ZoneId, DeviceId),
    allow_provider_view: bool,
    check_before_retry: bool,
) {
    let id = Uuid::now_v7();
    if !begin_request(&mut requests.0, &zone, &device, id) {
        return;
    }
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = async {
            // A lost receipt can leave a committed local output. The first click
            // and an explicit permission decision can go directly to the owner.
            if check_before_retry
                && !device.starts_with("remote:")
                && ivk
                    .get_all_zones()
                    .await?
                    .iter()
                    .any(|item| item.id == zone && item.devices.contains(&device))
            {
                return Ok(ZoneOutputJoinOutcome::Attached);
            }
            ivk.add_device_to_zone(AddDeviceToZoneInvoke {
                zone_id: zone.clone(),
                device_id: device.clone(),
                allow_provider_view,
            })
            .await
        }
        .await;
        let warning = result.as_ref().err().and_then(|error| {
            crate::ui::widget::zone_members::zone_access_warning_key(error)
                .map(|key| (key.into(), HashMap::new()))
                .or_else(|| super::zone_actions::zone_add_device_warning_from_error_message(&error.to_string()))
        });
        if let Err(error) = &result {
            tracing::warn!(zone, device, %error, "settings device add failed");
        }
        let outcome = match result {
            Ok(ZoneOutputJoinOutcome::Attached) => AddRequest::Confirmed,
            Ok(ZoneOutputJoinOutcome::ProviderJoinConsentRequired) => AddRequest::ProviderConsentRequired,
            Ok(ZoneOutputJoinOutcome::Pending(request)) => AddRequest::AwaitingConsent(request),
            Ok(ZoneOutputJoinOutcome::JoinedOutputUnavailable(request)) => AddRequest::JoinedOutputUnavailable(request),
            Err(_) if warning.is_some() => AddRequest::Failed,
            Err(_) => resolve_failed_add(ivk.get_all_zones().await, &zone, &device),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let confirmed = matches!(&outcome, AddRequest::Confirmed);
            if complete_request(world, (zone, device), id, outcome)
                && !confirmed
                && let Some((i18n_key, args)) = warning
            {
                world.trigger(WarningEvent { i18n_key, args });
            }
        });
        Ok(cq)
    }));
}

fn resolve_failed_add(zones: anyhow::Result<Vec<ZoneInfo>>, zone: &str, device: &str) -> AddRequest {
    match zones {
        // An output alone cannot prove a remote member admission succeeded.
        Ok(zones)
            if !device.starts_with("remote:")
                && zones
                    .iter()
                    .any(|item| item.id == zone && item.devices.iter().any(|id| id == device)) =>
        {
            AddRequest::Confirmed
        }
        Ok(_) => AddRequest::Failed,
        Err(_) => AddRequest::CheckFailed,
    }
}

fn complete_request(world: &mut World, key: (String, String), id: Uuid, outcome: AddRequest) -> bool {
    let Some(mut state) = world.get_resource_mut::<AddDeviceRequests>() else {
        return false;
    };
    if !matches!(state.0.get(&key), Some(AddRequest::Pending(current)) if *current == id) {
        return false;
    }
    let refresh = !matches!(outcome, AddRequest::ProviderConsentRequired);
    state.0.insert(key, outcome);
    if refresh {
        world.commands().trigger(DevicesChanged);
    }
    true
}

#[derive(bevy::ecs::system::SystemParam)]
pub(crate) struct AddDeviceBadgeUi<'w, 's> {
    requests: Res<'w, AddDeviceRequests>,
    buttons: Query<
        'w,
        's,
        (
            Entity,
            &'static AddDeviceAction,
            &'static Children,
            Has<InteractionDisabled>,
            Has<CreatedZoneOutputAttached>,
            Option<&'static Hovered>,
            Has<Pressed>,
            Option<&'static ThemeBackgroundColor>,
            Option<&'static ThemeBorderColor>,
            Has<NativeAddDevice>,
            Option<&'static bevy_flair::prelude::ClassList>,
        ),
    >,
    labels: Query<
        'w,
        's,
        (
            &'static AddDeviceLabel,
            &'static mut Text,
            Option<&'static ThemeTextColor>,
            Option<&'static ThemeBackgroundColor>,
        ),
    >,
    glyphs: Query<'w, 's, (&'static mut Node, Has<AddDeviceSpinner>, Has<ui_widget::Spinner>)>,
    i18n: Option<Res<'w, I18n>>,
    feedback_labels: Local<'s, Option<[String; 9]>>,
    commands: Commands<'w, 's>,
}

pub(crate) fn sync_add_device_badges(ui: AddDeviceBadgeUi) {
    let AddDeviceBadgeUi {
        requests,
        buttons,
        mut labels,
        mut glyphs,
        i18n,
        mut feedback_labels,
        mut commands,
    } = ui;
    let Some(i18n) = i18n else { return };
    if buttons.is_empty() {
        return;
    }
    // These are locale-owned labels, not cached business state.
    if feedback_labels.is_none() || i18n.is_changed() {
        *feedback_labels = Some([
            i18n.t("settings-audio-zone-adding"),
            i18n.t("settings-audio-zone-add-retry"),
            i18n.t("settings-audio-zone-add-check"),
            i18n.t("settings-audio-zone-added"),
            i18n.t("zone-clients-awaiting"),
            i18n.t("zone-clients-output-unavailable"),
            i18n.t("settings-audio-zone-add-allow-view"),
            i18n.t("zone-clients-preparing"),
            i18n.t("zone-clients-joined-preparing"),
        ]);
    }
    let Some(feedback) = feedback_labels.as_ref() else {
        return;
    };
    for (
        entity,
        action,
        children,
        was_disabled,
        attached,
        hovered,
        pressed,
        old_background,
        old_border,
        native,
        classes,
    ) in &buttons
    {
        let request = requests.0.get(&action.request);
        let pending = requests
            .0
            .iter()
            .any(|((_, device), value)| device == &action.request.1 && matches!(value, AddRequest::Pending(_)));
        let disabled = attached || action.blocked || pending || matches!(request, Some(AddRequest::Confirmed));
        if was_disabled != disabled {
            if disabled {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
        let failed = !attached
            && !pending
            && !action.blocked
            && matches!(request, Some(AddRequest::Failed | AddRequest::CheckFailed));
        let background = if pending {
            tokens::ZONE_ACCENT_SOFT
        } else if failed {
            tokens::COLOR_DANGER_DIM
        } else {
            tokens::TRANSPARENT
        };
        let border = if pending {
            tokens::ZONE_ACCENT
        } else if failed {
            tokens::ZONE_DANGER
        } else {
            tokens::ZONE_BORDER
        };
        if native {
            if classes.is_none_or(|classes| {
                classes.contains("is-pending") != pending || classes.contains("is-failed") != failed
            }) {
                commands.queue(move |world: &mut World| {
                    if let Some(mut classes) = world.get_mut::<bevy_flair::prelude::ClassList>(entity) {
                        if pending {
                            classes.add("is-pending");
                        } else {
                            classes.remove("is-pending");
                        }
                        if failed {
                            classes.add("is-failed");
                        } else {
                            classes.remove("is-failed");
                        }
                    }
                });
            }
        } else {
            if old_background.is_none_or(|old| old.0 != background) {
                commands.entity(entity).insert(ThemeBackgroundColor(background));
            }
            if old_border.is_none_or(|old| old.0 != border) {
                commands.entity(entity).insert(ThemeBorderColor(border));
            }
        }
        for child in children.iter() {
            if let Ok((base, mut text, old_color, old_background)) = labels.get_mut(child) {
                let label = if attached {
                    &feedback[3]
                } else if pending {
                    &feedback[0]
                } else if action.blocked {
                    &base.0
                } else {
                    match request {
                        Some(AddRequest::Failed) => &feedback[1],
                        Some(AddRequest::CheckFailed) => &feedback[2],
                        Some(AddRequest::Confirmed) => &feedback[3],
                        Some(AddRequest::ProviderConsentRequired) => &feedback[6],
                        Some(AddRequest::AwaitingConsent(join)) => match join.status {
                            lianyin_share::structs::zone_control::ZoneJoinStatus::Preparing => &feedback[7],
                            lianyin_share::structs::zone_control::ZoneJoinStatus::Committed => &feedback[8],
                            _ => &feedback[4],
                        },
                        Some(AddRequest::JoinedOutputUnavailable(_)) => &feedback[5],
                        _ => &base.0,
                    }
                };
                let color = if pending {
                    tokens::ZONE_ACCENT
                } else if failed {
                    tokens::ZONE_DANGER
                } else {
                    tokens::ZONE_SECONDARY
                };
                if text.0 != *label {
                    text.0.clone_from(label);
                }
                if !native && old_color.is_none_or(|old| old.0 != color) {
                    commands.entity(child).insert(ThemeTextColor(color));
                }
                let button_background = if !disabled && (hovered.is_some_and(|hovered| hovered.0) || pressed) {
                    tokens::ZONE_SOFT
                } else {
                    tokens::ZONE_SURFACE
                };
                if !native && old_background.is_some_and(|old| old.0 != button_background) {
                    commands.entity(child).insert(ThemeBackgroundColor(button_background));
                }
            }
            if let Ok((mut node, spinner, spinning)) = glyphs.get_mut(child) {
                if spinner {
                    let display = if pending { Display::Flex } else { Display::None };
                    if node.display != display {
                        node.display = display;
                    }
                    if spinner && spinning != pending {
                        if pending {
                            commands.entity(child).try_insert(ui_widget::Spinner);
                        } else {
                            commands.entity(child).try_remove::<ui_widget::Spinner>();
                        }
                    }
                }
            }
        }
    }
}

/// Called only after the existing projection generation gate has accepted a fresh list.
pub(super) fn reconcile_requests(world: &mut World, zones: &[ZoneInfo]) {
    let Some(mut requests) = world.get_resource_mut::<AddDeviceRequests>() else {
        return;
    };
    let keep = |(zone_id, device_id): &(String, String), request: &AddRequest| {
        if matches!(request, AddRequest::Pending(_)) {
            return true;
        }
        if let AddRequest::AwaitingConsent(request) | AddRequest::JoinedOutputUnavailable(request) = request {
            return request.is_pending();
        }
        zones
            .iter()
            .find(|zone| zone.id == *zone_id)
            .is_some_and(|zone| !zone.devices.contains(device_id))
            && !matches!(request, AddRequest::Confirmed)
    };
    if requests.0.iter().any(|(key, request)| !keep(key, request)) {
        requests.0.retain(|key, request| keep(key, request));
    }
}

/// The existing membership notification is a refresh hint, not proof that an
/// output or membership succeeded. Query only the exact pending request IDs.
pub(in crate::ui::view::settings) fn refresh_pending_joins(
    ev: On<crate::ui::ui_event::ZoneMembersChanged>,
    state: Res<AddDeviceRequests>,
    mut commands: Commands,
) {
    let requests = state
        .0
        .values()
        .filter_map(|state| match state {
            AddRequest::AwaitingConsent(request) if request.target == ev.target && request.is_pending() => {
                Some(request.clone())
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    if requests.is_empty() {
        return;
    }
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        for request in requests {
            match ivk
                .get_zone_join_status(GetZoneJoinStatusInvoke {
                    target: request.target,
                    request_id: request.request_id,
                })
                .await
            {
                Ok(request) => cq.push(move |world: &mut World| {
                    world.trigger(crate::ui::ui_event::ZoneJoinProgressChanged { request });
                }),
                Err(error) => tracing::debug!(%error, "join status refresh keeps last known request"),
            }
        }
        Ok(cq)
    }));
}

pub(in crate::ui::view::settings) fn on_join_progress(
    ev: On<crate::ui::ui_event::ZoneJoinProgressChanged>,
    mut state: ResMut<AddDeviceRequests>,
    mut commands: Commands,
) {
    let request = &ev.request;
    let mut changed = false;
    state.0.retain(|_, state| {
        let (AddRequest::AwaitingConsent(previous) | AddRequest::JoinedOutputUnavailable(previous)) = state else {
            return true;
        };
        if previous.request_id != request.request_id || previous.target != request.target {
            return true;
        }
        changed = true;
        if !request.is_pending() {
            return false;
        }
        *previous = request.clone();
        true
    });
    if changed {
        commands.trigger(DevicesChanged);
    }
}

#[cfg(test)]
mod tests {
    fn test_viewer() -> lianyin_share::EndpointId {
        "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
            .parse()
            .unwrap()
    }

    #[test]
    fn output_route_ux_remote_candidate_requires_current_online_projection() {
        let mut device: lianyin_share::structs::player_state::AudioDeviceInfoSerializable =
            serde_json::from_value(serde_json::json!({
                "id": "remote:peer:speaker", "name": "Speaker", "device_type": "Speaker",
                "sample_rate": null, "channels": null, "is_default": false,
                "status": "Connected", "current_zone_id": "",
                "endpoint_id": "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
            }))
            .expect("valid cached remote device");
        assert!(
            super::blocked(test_viewer(), &device),
            "cached Connected does not prove a currently online candidate"
        );
        assert!(!device.visible_as_zone_candidate());
        device.candidate_online = Some(false);
        assert!(super::blocked(test_viewer(), &device));
        device.candidate_online = Some(true);
        assert!(device.visible_as_zone_candidate());
        assert!(!super::blocked(test_viewer(), &device));
        device.enabled = false;
        assert!(
            super::blocked(test_viewer(), &device),
            "online does not override device qualification"
        );
        device.enabled = true;
        device.endpoint_id = None;
        device.candidate_online = None;
        assert!(
            !super::blocked(test_viewer(), &device),
            "local devices do not require remote discovery"
        );

        device.id = format!("remote:{}:__default__", test_viewer());
        device.endpoint_id = Some(test_viewer());
        device.is_default = true;
        device.share_intent = lianyin_share::structs::player_state::LocalShareIntent::Shared;
        device.status = DeviceStatus::Disconnected;
        device.candidate_online = Some(true);
        let i18n = crate::i18n::build_i18n("zh-CN");
        let row = add_device_badge_view(test_viewer(), &device, &i18n, None);
        assert!(!row.blocked);
        assert!(row.subtitle.contains(&i18n.t("zone-clients-unavailable")));
        device.candidate_online = Some(false);
        assert!(super::blocked(test_viewer(), &device));
    }

    use super::*;
    fn sync_add_device_badges(world: &mut World) {
        use bevy::ecs::system::RunSystemOnce;
        world.run_system_once(super::sync_add_device_badges).unwrap();
    }
    fn page(world: &mut World) -> Entity {
        world.insert_resource(AddDeviceRequests::default());
        world.insert_resource(crate::i18n::build_i18n("zh-CN"));
        world.spawn_empty().id()
    }
    fn badge(world: &mut World) -> (Entity, Entity) {
        let label = world
            .spawn((AddDeviceLabel(String::new()), Text::new(""), Node::default()))
            .id();
        let button = world
            .spawn((
                AddDeviceAction {
                    viewer: test_viewer(),
                    request: ("zone".into(), "dev".into()),
                    blocked: false,
                },
                Node::default(),
            ))
            .id();
        world.entity_mut(button).add_child(label);
        (button, label)
    }
    #[test]
    fn add_badge_restores_normal_label_after_request_is_cleared() {
        let mut world = World::new();
        page(&mut world);
        let (button, label) = badge(&mut world);
        world
            .resource_mut::<AddDeviceRequests>()
            .0
            .insert(("zone".into(), "dev".into()), AddRequest::Pending(Uuid::now_v7()));
        sync_add_device_badges(&mut world);
        assert_eq!(world.get::<Text>(label).unwrap().0, "添加中");
        assert!(world.get::<InteractionDisabled>(button).is_some());
        world.resource_mut::<AddDeviceRequests>().0.clear();
        sync_add_device_badges(&mut world);
        assert_eq!(world.get::<Text>(label).unwrap().0, "");
        assert!(world.get::<InteractionDisabled>(button).is_none());
    }
    #[test]
    fn add_request_survives_page_replacement_and_rejects_old_results() {
        let mut world = World::new();
        let page = page(&mut world);
        let id = Uuid::now_v7();
        assert!(begin_request(
            &mut world.resource_mut::<AddDeviceRequests>().0,
            "zone",
            "dev",
            id
        ));
        assert!(!begin_request(
            &mut world.resource_mut::<AddDeviceRequests>().0,
            "other",
            "dev",
            Uuid::now_v7()
        ));
        world.despawn(page);
        let (old, _) = badge(&mut world);
        world.despawn(old);
        let (new, label) = badge(&mut world);
        sync_add_device_badges(&mut world);
        assert!(world.get::<InteractionDisabled>(new).is_some());
        assert_eq!(world.get::<Text>(label).unwrap().0, "添加中");
        assert!(complete_request(
            &mut world,
            ("zone".into(), "dev".into()),
            id,
            AddRequest::Failed
        ));
        sync_add_device_badges(&mut world);
        assert!(world.get::<InteractionDisabled>(new).is_none());
        assert_eq!(world.get::<Text>(label).unwrap().0, "重试");
        let next = Uuid::now_v7();
        assert!(begin_request(
            &mut world.resource_mut::<AddDeviceRequests>().0,
            "zone",
            "dev",
            next
        ));
        assert!(!complete_request(
            &mut world,
            ("zone".into(), "dev".into()),
            id,
            AddRequest::Confirmed
        ));
        assert!(
            matches!(world.resource::<AddDeviceRequests>().0.get(&("zone".into(), "dev".into())), Some(AddRequest::Pending(current)) if *current == next)
        );
    }

    #[test]
    fn fresh_projection_releases_confirmed_lock_for_later_readd() {
        let mut world = World::new();
        page(&mut world);
        world
            .resource_mut::<AddDeviceRequests>()
            .0
            .insert(("zone".into(), "dev".into()), AddRequest::Confirmed);
        let zone = ZoneInfo {
            id: "zone".into(),
            name: "Zone".into(),
            playback_state: lianyin_share::structs::player_state::PlaybackState::Stopped,
            current_track: None,
            volume: 1.0,
            devices: vec!["dev".into()],
            output_device_names: Default::default(),
            sort_order: 0,
        };
        reconcile_requests(&mut world, &[zone]);
        assert!(world.resource::<AddDeviceRequests>().0.is_empty());
        assert!(begin_request(
            &mut world.resource_mut::<AddDeviceRequests>().0,
            "zone",
            "dev",
            Uuid::now_v7()
        ));
    }

    #[test]
    fn terminal_join_releases_add_action_but_old_request_does_not() {
        use lianyin_share::structs::zone_control::{ZoneJoinAbortReason, ZoneJoinStatus, ZoneTarget};
        let mut world = World::new();
        page(&mut world);
        world.add_observer(on_join_progress);
        let request = ZoneJoinRequest {
            invitation: false,
            initial_capabilities: Default::default(),
            request_id: Uuid::new_v4(),
            target: ZoneTarget {
                zone_id: "zone".into(),
                host_endpoint_id: test_viewer(),
            },
            zone_name: "Room".into(),
            client_endpoint_id: test_viewer(),
            output: None,
            host_consented: false,
            client_consented: true,
            status: ZoneJoinStatus::AwaitingConsent,
            output_result: None,
        };
        let key = ("zone".into(), "dev".into());
        world
            .resource_mut::<AddDeviceRequests>()
            .0
            .insert(key.clone(), AddRequest::AwaitingConsent(request.clone()));
        let mut cancelled = request.clone();
        cancelled.status = ZoneJoinStatus::Aborted {
            reason: ZoneJoinAbortReason::Cancelled,
        };
        let mut old = cancelled.clone();
        old.request_id = Uuid::new_v4();
        world.trigger(crate::ui::ui_event::ZoneJoinProgressChanged { request: old });
        world.flush();
        assert!(world.resource::<AddDeviceRequests>().0.contains_key(&key));
        world.trigger(crate::ui::ui_event::ZoneJoinProgressChanged { request: cancelled });
        world.flush();
        assert!(world.resource::<AddDeviceRequests>().0.is_empty());
        assert!(begin_request(
            &mut world.resource_mut::<AddDeviceRequests>().0,
            "zone",
            "dev",
            Uuid::new_v4()
        ));

        let mut unavailable = request;
        unavailable.status = ZoneJoinStatus::Committed;
        unavailable.output_result = Some(lianyin_share::structs::zone_control::ZoneJoinOutputResult::Unavailable);
        world
            .resource_mut::<AddDeviceRequests>()
            .0
            .insert(key, AddRequest::JoinedOutputUnavailable(unavailable));
        reconcile_requests(&mut world, &[]);
        assert!(world.resource::<AddDeviceRequests>().0.is_empty());
    }

    #[test]
    fn legacy_output_does_not_confirm_rejected_remote_member_join() {
        for (device, expected_confirmed) in [("remote:provider:speaker", false), ("speaker", true)] {
            let zones = vec![ZoneInfo {
                id: "zone".into(),
                name: "Zone".into(),
                playback_state: lianyin_share::structs::player_state::PlaybackState::Stopped,
                current_track: None,
                volume: 1.0,
                devices: vec![device.into()],
                output_device_names: Default::default(),
                sort_order: 0,
            }];
            let outcome = resolve_failed_add(Ok(zones), "zone", device);
            assert_eq!(matches!(outcome, AddRequest::Confirmed), expected_confirmed);
            if !expected_confirmed {
                assert!(matches!(outcome, AddRequest::Failed));
            }
        }
    }

    #[test]
    fn unchanged_badge_does_not_write_layout_text_or_theme() {
        let mut world = World::new();
        page(&mut world);
        let (button, label) = badge(&mut world);
        sync_add_device_badges(&mut world);
        let ticks = (
            world.entity(label).get_ref::<Text>().unwrap().last_changed(),
            world.entity(label).get_ref::<Node>().unwrap().last_changed(),
            world
                .entity(button)
                .get_ref::<ThemeBackgroundColor>()
                .unwrap()
                .last_changed(),
        );
        world.increment_change_tick();
        sync_add_device_badges(&mut world);
        assert_eq!(
            ticks,
            (
                world.entity(label).get_ref::<Text>().unwrap().last_changed(),
                world.entity(label).get_ref::<Node>().unwrap().last_changed(),
                world
                    .entity(button)
                    .get_ref::<ThemeBackgroundColor>()
                    .unwrap()
                    .last_changed()
            )
        );
    }

    #[test]
    fn disabled_device_keeps_reason_instead_of_retry_prompt() {
        let mut world = World::new();
        page(&mut world);
        let (button, label) = badge(&mut world);
        world.get_mut::<AddDeviceAction>(button).unwrap().blocked = true;
        world.entity_mut(label).insert(AddDeviceLabel("已禁用".into()));
        world
            .resource_mut::<AddDeviceRequests>()
            .0
            .insert(("zone".into(), "dev".into()), AddRequest::Failed);
        sync_add_device_badges(&mut world);
        assert!(world.get::<InteractionDisabled>(button).is_some());
        assert_eq!(world.get::<Text>(label).unwrap().0, "已禁用");
    }
    #[test]
    fn available_tag_pointer_click_enters_pending_once() {
        use bevy::{
            camera::NormalizedRenderTarget,
            picking::{
                backend::HitData,
                events::{Pointer, PointerClick, PointerPress},
                pointer::{Location, PointerButton, PointerId},
            },
        };
        use bevy_resvg::vector::asset::SvgAsset;
        #[derive(Resource, Default)]
        struct Requests(usize);
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            bevy::ui_widgets::ButtonPlugin,
            ui_widget::DragGuardPlugin,
        ));
        app.init_resource::<Assets<Image>>();
        app.init_asset::<SvgAsset>();
        app.init_resource::<Requests>();
        app.add_observer(|_: On<AsyncTask>, mut requests: ResMut<Requests>| requests.0 += 1);
        page(app.world_mut());
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        let device: AudioDeviceInfoSerializable = serde_json::from_value(serde_json::json!({
            "id": "dev", "name": "Speaker", "device_type": "Speaker", "is_default": false,
            "status": "Connected", "current_zone_id": ""
        }))
        .unwrap();
        let button = app
            .world_mut()
            .spawn(add_device_badge(
                test_viewer(),
                device,
                "zone".into(),
                icons,
                crate::i18n::build_i18n("zh-CN"),
            ))
            .id();
        for child in app.world().get::<Children>(button).unwrap().iter() {
            assert_eq!(
                app.world().get::<bevy::picking::Pickable>(child),
                Some(&bevy::picking::Pickable::IGNORE),
                "decorative children must let picking hit the button root"
            );
        }
        let label = app
            .world()
            .get::<Children>(button)
            .unwrap()
            .iter()
            .find(|child| app.world().get::<AddDeviceLabel>(*child).is_some())
            .unwrap();
        app.world_mut().entity_mut(button).insert(Hovered(true));
        sync_add_device_badges(app.world_mut());
        assert_eq!(
            app.world().get::<ThemeBackgroundColor>(label).unwrap().0,
            tokens::ZONE_SOFT
        );
        app.world_mut().entity_mut(button).insert(Hovered(false));
        let target = button;
        let camera = app.world_mut().spawn_empty().id();
        for _ in 0..2 {
            let location = Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            };
            app.world_mut().trigger(PointerPress {
                pointer: Pointer::new(PointerId::Mouse, location.clone()),
                entity: target,
                button: PointerButton::Primary,
                hit: HitData::new(camera, 0.0, None, None),
                count: 1,
            });
            app.world_mut().flush();
            app.world_mut().trigger(PointerClick {
                pointer: Pointer::new(PointerId::Mouse, location),
                entity: target,
                button: PointerButton::Primary,
                hit: HitData::new(camera, 0.0, None, None),
                duration: std::time::Duration::ZERO,
                count: 1,
            });
            app.world_mut().flush();
            sync_add_device_badges(app.world_mut());
        }
        assert_eq!(
            app.world().resource::<Requests>().0,
            1,
            "pointer activation must reach the actual add observer exactly once"
        );
        assert!(matches!(
            app.world()
                .resource::<AddDeviceRequests>()
                .0
                .get(&("zone".into(), "dev".into())),
            Some(AddRequest::Pending(_))
        ));
        assert!(app.world().get::<InteractionDisabled>(button).is_some());
    }
}

/// Display-only configuration already loaded by the audio page. It neither
/// represents actual participation nor claims knowledge of other hosts.
#[derive(Component, Clone, Default, PartialEq, Eq)]
pub(super) struct OutputZoneRelations {
    loaded: bool,
    zones: Vec<(ZoneId, String, Vec<String>)>,
}

impl OutputZoneRelations {
    pub(super) fn new(zones: &[ZoneInfo]) -> Self {
        Self {
            loaded: true,
            zones: zones
                .iter()
                .filter(|zone| zone.id != lianyin_share::structs::player_state::DEFAULT_ZONE_ID)
                .map(|zone| (zone.id.clone(), zone.name.clone(), zone.devices.clone()))
                .collect(),
        }
    }

    pub(super) fn can_assign(&self, device: &str) -> bool {
        self.loaded
            && !self
                .zones
                .iter()
                .any(|(_, _, devices)| devices.iter().any(|id| id == device))
    }

    pub(super) fn choices(self) -> impl ExactSizeIterator<Item = (ZoneId, String)> {
        self.zones.into_iter().map(|(id, name, _)| (id, name))
    }

    pub(super) fn names(&self, device: &str) -> Vec<&str> {
        self.zones
            .iter()
            .filter(|(_, _, devices)| devices.iter().any(|id| id == device))
            .map(|(_, name, _)| name.as_str())
            .collect()
    }
}

#[derive(Component)]
struct OutputZoneRelationLabel(String);

pub(super) fn relation_label(device: String) -> impl Bundle {
    (
        OutputZoneRelationLabel(device),
        bevy_flair::prelude::ClassList::new("ordinary-output-relations"),
        Text::default(),
        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
        (
            Node {
                display: Display::None,
                ..default()
            },
            ui_widget::ui_text_font(13.0),
        ),
        bevy::text::LineHeight::Px(19.5),
        ThemeTextColor(tokens::ZONE_SECONDARY),
    )
}

pub(super) fn refresh_relation_labels(world: &mut World) {
    let mut projections = world.query::<&OutputZoneRelations>();
    let Some(projection) = projections.iter(world).next().cloned() else {
        return;
    };
    let Some(i18n) = world.get_resource::<I18n>() else {
        return;
    };
    let prefix = i18n.t("settings-audio-output-zone-relations");
    let mut labels = world.query::<(&OutputZoneRelationLabel, &mut Text, &mut Node)>();
    for (label, mut text, mut node) in labels.iter_mut(world) {
        let names = projection.names(&label.0);
        let display = if names.is_empty() { Display::None } else { Display::Flex };
        if node.display != display {
            node.display = display;
        }
        let value = if names.is_empty() {
            String::new()
        } else {
            format!("{prefix} {}", names.join(" · "))
        };
        if text.0 != value {
            text.0 = value;
        }
    }
    let visibility = world
        .query::<(Entity, &super::device_card::OutputAddToZoneButton)>()
        .iter(world)
        .map(|(entity, button)| {
            let available = world
                .get::<super::device_card::DeviceProjectionView>(button.0)
                .is_some_and(|view| !blocked(view.viewer, &view.device) && projection.can_assign(&view.device.id));
            (entity, available)
        })
        .collect::<Vec<_>>();
    for (entity, available) in visibility {
        if let Some(mut node) = world.get_mut::<Node>(entity) {
            let display = if available { Display::Flex } else { Display::None };
            if node.display != display {
                node.display = display;
            }
        }
    }
}

pub(super) fn update_output_zone_relations(world: &mut World, zones: &[ZoneInfo]) {
    let next = OutputZoneRelations::new(zones);
    let mut projections = world.query::<(Entity, &OutputZoneRelations)>();
    let Some((entity, previous)) = projections.iter(world).next() else {
        return;
    };
    if *previous == next {
        return;
    }
    world.entity_mut(entity).insert(next);
    refresh_relation_labels(world);
}
