//! 待处理请求区域 — 请求卡片、信任徽章、请求事件处理

use crate::plugin::{AsyncTask, DeferredTask, svg_icon::SvgIconsArc};
use bevy::{
    ecs::{relationship::RelatedSpawner, spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::observe,
};
use lianyin_share::structs::{
    identity::{DeviceType, OutboundTrust},
    invoke::{
        ApproveAccessRequestInvoke, CancelAccessRequestInvoke, InvokeSenderTrait, PendingCounterpartyDisplay,
        PendingRequestInfo, PendingRequestKind, RejectAccessRequestInvoke,
    },
    permission::{UserRelation, compute_tag_permissions},
};
use std::collections::HashMap;
use ui_widget::{ThemeBackgroundColor, ThemeTextColor, tokens};

use fluent_bundle::FluentArgs;

use super::{
    PendingRequestArea, PermissionDialogSubmitMode, RemoteClientQueries, network_elapsed_label, network_relation_label,
    network_role_label,
    pairing_feedback::{
        HeldPairingCard, PairingCard, PairingComparisonStatus, comparison_actions, comparison_panel, hold_pairing_card,
    },
    remote_card::short_endpoint_id,
};
use crate::ui::view::settings::SettingsTabContent;

use crate::ui::view::pending_requests::PendingReads;

fn outgoing_access_cancel_target(
    kind: &PendingRequestKind,
    request_id: uuid::Uuid,
    endpoint_id: &str,
) -> Option<CancelAccessRequestInvoke> {
    matches!(kind, PendingRequestKind::AccessRequestOutgoing { .. }).then(|| CancelAccessRequestInvoke {
        endpoint_id: endpoint_id.to_string(),
        request_id,
    })
}

fn pending_area_container_node(visible: bool) -> Node {
    Node {
        display: if visible { Display::Flex } else { Display::None },
        flex_direction: FlexDirection::Column,
        min_width: Val::ZERO,
        row_gap: px(6),
        ..default()
    }
}

fn access_approval_available(display: &PendingCounterpartyDisplay) -> bool {
    matches!(display, PendingCounterpartyDisplay::Resolved { .. })
}

fn pending_device_identifier(i18n: &crate::i18n::I18n, endpoint_short: String) -> String {
    let mut args = FluentArgs::new();
    args.set("id", endpoint_short);
    i18n.t_args("settings-network-pending-device-identifier", &args)
}

pub(super) fn pending_request_area(
    requests: Option<Vec<PendingRequestInfo>>,
    read_failed: bool,
    onboarding: bool,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let visible = read_failed || requests.as_ref().is_some_and(|requests| !requests.is_empty());
    let confirmed = super::ConfirmedPendingRequests(requests.clone().unwrap_or_default());
    (
        PendingRequestArea,
        Name::new("pending_request_area"),
        bevy_flair::prelude::ClassList::new("ly-network-pending-group"),
        pending_area_container_node(visible),
        Children::spawn(SpawnWith(move |s: &mut RelatedSpawner<ChildOf>| {
            s.spawn(pending_request_heading(&i18n));
            if read_failed {
                s.spawn(pending_read_error(&i18n));
            }
            for req in requests.unwrap_or_default() {
                s.spawn(pending_request_card(req, icons.clone(), i18n.clone()));
            }
            s.spawn((PendingActivation, crate::ui::assisted_activation::notice(&i18n, &icons)));
            if !onboarding {
                s.spawn((PendingActivation, crate::ui::assisted_activation::incoming_card()));
            }
        })),
        confirmed,
    )
}

#[derive(Component)]
struct PendingRequestHeading;
#[derive(Component)]
struct PendingRequestRow(uuid::Uuid);
#[derive(Component)]
struct PendingRequestDescription;
#[derive(Component)]
struct PendingActivation;
#[derive(Component)]
struct PendingReadNotice;
#[derive(Component)]
struct PendingReadRetry;
#[derive(Component)]
struct PendingReadLabel;

fn pending_request_heading(i18n: &crate::i18n::I18n) -> impl Bundle {
    (
        PendingRequestHeading,
        bevy_flair::prelude::ClassList::new("ly-network-pending-heading"),
        Text::new(i18n.t("settings-network-pending-title")),
        ui_widget::ui_text_font(13.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
        ThemeTextColor(tokens::TEXT_MUTED),
    )
}

fn pending_read_error(i18n: &crate::i18n::I18n) -> impl Bundle {
    use ui_widget::design_system as ds;
    (
        PendingReadNotice,
        bevy_flair::prelude::ClassList::new("ly-network-pending-notice"),
        Node {
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            flex_wrap: FlexWrap::Wrap,
            ..default()
        },
        children![
            (
                PendingReadLabel,
                Text::new(i18n.t("settings-network-pending-read-failed")),
                ui_widget::ui_text_font(13.0),
                ThemeTextColor(tokens::COLOR_DANGER)
            ),
            (
                PendingReadRetry,
                ds::labelled_button(
                    i18n.t("settings-network-clients-load-retry"),
                    ds::ButtonKind::Secondary,
                    None
                ),
                observe(|event: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.entity(event.entity).insert(InteractionDisabled);
                    commands.trigger(RefreshPendingArea);
                }),
            ),
        ],
    )
}

pub(crate) fn sync_pending_section(world: &mut World, area: Entity) {
    if world.get::<PendingRequestArea>(area).is_none() {
        return;
    }
    let visible = world.get::<Children>(area).is_some_and(|children| {
        children.iter().any(|child| {
            world.get::<PendingRequestRow>(child).is_some()
                || world.get::<HeldPairingCard>(child).is_some()
                || world.get::<PendingReadNotice>(child).is_some()
                || world.get::<PendingActivation>(child).is_some()
                    && world
                        .get::<Node>(child)
                        .is_some_and(|node| node.display != Display::None)
        })
    });
    let fallback = world.get::<ChildOf>(area).map_or(area, ChildOf::parent);
    super::sync_local_activation(world, fallback);
    ui_widget::focus::set_display(
        world,
        area,
        if visible { Display::Flex } else { Display::None },
        fallback,
    );
}

fn pending_notice(world: &World, area: Entity) -> Option<Entity> {
    world
        .get::<Children>(area)?
        .iter()
        .find(|&child| world.get::<PendingReadNotice>(child).is_some())
}

pub(super) fn set_pending_read_failed(world: &mut World, area: Entity, i18n: &crate::i18n::I18n) {
    if world.get::<PendingRequestArea>(area).is_none() {
        return;
    }
    if pending_notice(world, area).is_none() {
        let notice = world.spawn(pending_read_error(i18n)).id();
        world.entity_mut(area).insert_child(1, notice);
    }
    set_pending_retry_loading(world, area, i18n, false);
    sync_pending_section(world, area);
}

pub(super) fn set_pending_retry_loading(world: &mut World, area: Entity, i18n: &crate::i18n::I18n, loading: bool) {
    let Some(notice) = pending_notice(world, area) else {
        return;
    };
    let Some(children) = world.get::<Children>(notice) else {
        return;
    };
    let label = children.iter().find(|&e| world.get::<PendingReadLabel>(e).is_some());
    let button = children.iter().find(|&e| world.get::<PendingReadRetry>(e).is_some());
    if let Some(label) = label {
        if let Some(mut text) = world.get_mut::<Text>(label) {
            text.set_if_neq(Text::new(i18n.t(if loading {
                "loading"
            } else {
                "settings-network-pending-read-failed"
            })));
        }
        let color = ThemeTextColor(if loading {
            tokens::TEXT_MUTED
        } else {
            tokens::COLOR_DANGER
        });
        if world
            .get::<ThemeTextColor>(label)
            .is_none_or(|current| current.0 != color.0)
        {
            world.entity_mut(label).insert(color);
        }
    }
    if let Some(button) = button {
        if loading {
            world.entity_mut(button).insert(InteractionDisabled);
        } else {
            world.entity_mut(button).remove::<InteractionDisabled>();
        }
    }
}

fn pending_description(req: &PendingRequestInfo, i18n: &crate::i18n::I18n) -> String {
    let mut details = Vec::new();
    if !matches!(req.counterparty_display, PendingCounterpartyDisplay::Resolved { .. }) {
        details.push(pending_device_identifier(i18n, short_endpoint_id(&req.endpoint_id)));
    }
    details.extend(req.message.as_ref().filter(|message| !message.is_empty()).cloned());
    details.push(network_elapsed_label(i18n, req.elapsed_secs));
    details.join(" · ")
}

fn pending_card_identity(
    req: &PendingRequestInfo,
    icons: &SvgIconsArc,
    i18n: &crate::i18n::I18n,
) -> (bevy_resvg::prelude::UiSvg, String) {
    match &req.counterparty_display {
        PendingCounterpartyDisplay::Resolved {
            display_name,
            device_type,
        } => {
            let device_icon = match device_type {
                DeviceType::Desktop => icons.monitor(),
                DeviceType::Mobile => icons.smartphone(),
                DeviceType::HeadlessService => icons.hard_drive(),
            };
            (device_icon, display_name.clone())
        }
        PendingCounterpartyDisplay::Resolving => (icons.radio(), i18n.t("settings-network-pending-device-resolving")),
        PendingCounterpartyDisplay::TemporarilyUnavailable => {
            (icons.radio(), i18n.t("settings-network-pending-device-unavailable"))
        }
    }
}

fn pending_request_card(req: PendingRequestInfo, icons: SvgIconsArc, i18n: crate::i18n::I18n) -> impl Bundle {
    let approval_available = access_approval_available(&req.counterparty_display);
    let (device_icon, requester_name) = pending_card_identity(&req, &icons, &i18n);
    let pairing = PairingCard::from_pending(&req);
    let description =
        if pairing.is_some() && matches!(req.counterparty_display, PendingCounterpartyDisplay::Resolved { .. }) {
            None
        } else {
            Some(pending_description(&req, &i18n))
        };
    let kind = req.kind;
    let request_id = req.request_id;
    let endpoint_id = req.endpoint_id;
    (
        PendingRequestRow(request_id),
        Name::new("pending_request_card"),
        bevy_flair::prelude::ClassList::new("ly-remote-device-row ly-pending-device-row"),
        if pairing.is_some() {
            Node {
                padding: UiRect::all(px(12)),
                row_gap: px(8),
                column_gap: px(12),
                ..super::remote_card::device_row_node()
            }
        } else {
            super::remote_card::device_row_node()
        },
        Children::spawn(SpawnWith(move |row: &mut RelatedSpawner<ChildOf>| {
            row.spawn(super::remote_card::device_row_icon(device_icon));
            let content_i18n = i18n.clone();
            let content_kind = kind.clone();
            let title = requester_name.clone();
            let comparison = pairing.clone();
            row.spawn((
                Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    flex_basis: if comparison.is_some() { px(188) } else { px(144) },
                    min_width: Val::ZERO,
                    row_gap: Val::Px(3.0),
                    ..default()
                },
                Children::spawn(SpawnWith(move |copy: &mut RelatedSpawner<ChildOf>| {
                    copy.spawn((
                        Text::new(title),
                        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
                        bevy_flair::prelude::ClassList::new("ly-remote-device-name"),
                        ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
                        ThemeTextColor(tokens::TEXT_PRIMARY),
                    ));
                    if let Some(pairing) = comparison {
                        copy.spawn(comparison_panel(pairing, &content_i18n));
                    } else {
                        let status_i18n = content_i18n.clone();
                        copy.spawn((
                            Node {
                                flex_wrap: FlexWrap::Wrap,
                                align_items: AlignItems::Center,
                                column_gap: Val::Px(6.0),
                                row_gap: Val::Px(3.0),
                                ..default()
                            },
                            Children::spawn(SpawnWith(move |status: &mut RelatedSpawner<ChildOf>| {
                                spawn_pending_status(status, &content_kind, &status_i18n);
                            })),
                        ));
                    }
                    if let Some(description) = description {
                        copy.spawn((PendingRequestDescription, pending_caption(description)));
                    }
                })),
            ));
            if let Some(pairing) = pairing {
                use lianyin_share::structs::invoke::PairingStatus;
                if !matches!(pairing.view.status, PairingStatus::Finishing | PairingStatus::Bound) {
                    row.spawn(comparison_actions(endpoint_id, pairing, i18n));
                }
            } else {
                spawn_action_buttons(row, &kind, request_id, endpoint_id, approval_available, i18n);
            }
        })),
    )
}

pub(super) fn pairing_focus_target(world: &mut World, request_id: uuid::Uuid) -> Option<Entity> {
    let area = world
        .query_filtered::<Entity, With<PendingRequestArea>>()
        .single(world)
        .ok()?;
    let row = world.get::<Children>(area)?.iter().find(|&child| {
        world
            .get::<PendingRequestRow>(child)
            .is_some_and(|row| row.0 == request_id)
    })?;
    let mut children = world.query::<&Children>();
    children
        .query(world)
        .iter_descendants::<Children>(row)
        .find(|&entity| world.get::<PairingComparisonStatus>(entity).is_some())
}

fn pending_caption(value: String) -> impl Bundle {
    (
        Text::new(value),
        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
        bevy_flair::prelude::ClassList::new("ly-remote-device-caption"),
        ui_widget::ui_text_font(13.0),
        ThemeTextColor(tokens::TEXT_MUTED),
    )
}

fn spawn_pending_status(row: &mut RelatedSpawner<ChildOf>, kind: &PendingRequestKind, i18n: &crate::i18n::I18n) {
    use super::remote_card::status_badge;
    match kind {
        PendingRequestKind::AccessRequestIncoming {
            requested_role,
            requested_relation,
        }
        | PendingRequestKind::AccessRequestOutgoing {
            requested_role,
            requested_relation,
        } => {
            let key = if matches!(kind, PendingRequestKind::AccessRequestOutgoing { .. }) {
                "settings-network-pending-waiting-access-response"
            } else {
                "settings-network-request-access"
            };
            row.spawn(pending_caption(i18n.t(key)));
            for label in [
                network_role_label(i18n, *requested_role),
                network_relation_label(i18n, *requested_relation),
            ] {
                row.spawn(status_badge(label, tokens::TEXT_MUTED, tokens::SURFACE_SOFT));
            }
        }
        PendingRequestKind::PairingInitiator { .. } | PendingRequestKind::PairingResponder { .. } => {}
    }
}

/// 根据请求类型生成不同的操作按钮
pub(super) fn pending_actions_node() -> Node {
    Node {
        align_items: AlignItems::Center,
        justify_content: JustifyContent::FlexEnd,
        flex_wrap: FlexWrap::Wrap,
        row_gap: Val::Px(8.0),
        column_gap: Val::Px(8.0),
        max_width: Val::Percent(100.0),
        margin: UiRect::left(Val::Auto),
        ..default()
    }
}

#[derive(Clone)]
enum DismissRequest {
    RejectAccess(uuid::Uuid),
    CancelAccess(CancelAccessRequestInvoke),
}

fn dismiss_request_button(label: String, action: DismissRequest, i18n: &crate::i18n::I18n) -> impl Bundle {
    let failure = i18n.t("settings-network-pending-action-failed");
    (
        ui_widget::design_system::labelled_button(label, ui_widget::design_system::ButtonKind::Ghost, None),
        observe(move |event: On<ui_widget::TapActivate>, mut commands: Commands| {
            let action = action.clone();
            let failure = failure.clone();
            let button = event.entity;
            commands.entity(button).insert(InteractionDisabled);
            commands.trigger(AsyncTask::spawn(async move |ivk| {
                let result = match action {
                    DismissRequest::RejectAccess(id) => ivk
                        .reject_access_request(RejectAccessRequestInvoke { request_id: id })
                        .await
                        .map(|_| ()),
                    DismissRequest::CancelAccess(request) => ivk.cancel_access_request(request).await.map(|_| ()),
                };
                let mut queue = CommandQueue::default();
                queue.push(move |world: &mut World| {
                    if let Ok(mut button) = world.get_entity_mut(button) {
                        button.remove::<InteractionDisabled>();
                    }
                    if let Err(error) = result {
                        tracing::warn!(%error, "Pending device action failed");
                        world.trigger(ui_widget::ShowToast::warning(failure));
                    }
                });
                Ok(queue)
            }));
        }),
    )
}

fn spawn_action_buttons(
    s: &mut RelatedSpawner<ChildOf>,
    kind: &PendingRequestKind,
    request_id: uuid::Uuid,
    endpoint_id: String,
    approval_available: bool,
    i18n: crate::i18n::I18n,
) {
    match kind {
        PendingRequestKind::AccessRequestIncoming {
            requested_role,
            requested_relation,
        } => {
            let rid_approve = request_id;
            let rid_reject = request_id;
            let is_custom = *requested_relation == UserRelation::Custom;
            let role_for_dialog = *requested_role;
            let relation_for_dialog = *requested_relation;
            let eid_for_dialog = endpoint_id.clone();
            s.spawn((
                pending_actions_node(),
                bevy_flair::prelude::ClassList::new("ly-remote-device-actions"),
                Children::spawn(SpawnWith(move |btns: &mut RelatedSpawner<ChildOf>| {
                    if is_custom {
                        // Custom → "查看" + "拒绝"
                        let view_label = i18n.t("button-view");
                        let reject_label = i18n.t("button-reject");
                        let view_button = (
                            ui_widget::design_system::labelled_button(
                                view_label,
                                ui_widget::design_system::ButtonKind::Secondary,
                                None,
                            ),
                            observe(move |_ev: On<ui_widget::TapActivate>, mut commands: Commands| {
                                commands.trigger(super::OpenPermissionDialog {
                                    endpoint_id: eid_for_dialog.clone(),
                                    request_id: Some(request_id),
                                    initial_permissions: None,
                                    granted_role: Some(role_for_dialog),
                                    granted_relation: Some(UserRelation::Custom),
                                    submit_mode: PermissionDialogSubmitMode::ApproveAccessRequest,
                                    basics: None,
                                });
                            }),
                        );
                        if approval_available {
                            btns.spawn(view_button);
                        } else {
                            btns.spawn((view_button, InteractionDisabled));
                        }
                        btns.spawn(dismiss_request_button(
                            reject_label,
                            DismissRequest::RejectAccess(rid_reject),
                            &i18n,
                        ));
                    } else {
                        // Non-Custom → "同意" + "自定义" + "拒绝"
                        let accept_label = i18n.t("button-accept");
                        let approval_failure = i18n.t("settings-network-permission-submit-failed");
                        let custom_label = i18n.t("button-custom");
                        let reject_label = i18n.t("button-reject");
                        let accept_button = (
                            ui_widget::design_system::labelled_button(
                                accept_label,
                                ui_widget::design_system::ButtonKind::Secondary,
                                None,
                            ),
                            observe(move |event: On<ui_widget::TapActivate>, mut commands: Commands| {
                                let rid = rid_approve;
                                let button = event.entity;
                                let failure_message = approval_failure.clone();
                                commands.entity(button).insert(InteractionDisabled);
                                commands.trigger(AsyncTask::spawn(async move |ivk| {
                                    let result = ivk
                                        .approve_access_request(ApproveAccessRequestInvoke {
                                            request_id: rid,
                                            custom_permissions: None,
                                            device_role: role_for_dialog,
                                            user_relation: relation_for_dialog,
                                        })
                                        .await;
                                    if let Err(error) = &result {
                                        tracing::warn!(%error, "Unable to approve the access request");
                                    }
                                    let mut queue = CommandQueue::default();
                                    queue.push(move |world: &mut World| {
                                        if let Ok(mut button) = world.get_entity_mut(button) {
                                            button.remove::<InteractionDisabled>();
                                        }
                                        if result.is_err() {
                                            world.trigger(ui_widget::controls::toast::ShowToast::warning(
                                                failure_message,
                                            ));
                                        }
                                    });
                                    Ok(queue)
                                }));
                            }),
                        );
                        if approval_available {
                            btns.spawn(accept_button);
                        } else {
                            btns.spawn((accept_button, InteractionDisabled));
                        }
                        let custom_button = (
                            ui_widget::design_system::labelled_button(
                                custom_label,
                                ui_widget::design_system::ButtonKind::Ghost,
                                None,
                            ),
                            observe(move |_ev: On<ui_widget::TapActivate>, mut commands: Commands| {
                                commands.trigger(super::OpenPermissionDialog {
                                    endpoint_id: eid_for_dialog.clone(),
                                    request_id: Some(request_id),
                                    initial_permissions: Some(compute_tag_permissions(
                                        role_for_dialog,
                                        relation_for_dialog,
                                    )),
                                    granted_role: Some(role_for_dialog),
                                    granted_relation: Some(relation_for_dialog),
                                    submit_mode: PermissionDialogSubmitMode::ApproveAccessRequest,
                                    basics: None,
                                });
                            }),
                        );
                        if approval_available {
                            btns.spawn(custom_button);
                        } else {
                            btns.spawn((custom_button, InteractionDisabled));
                        }
                        btns.spawn(dismiss_request_button(
                            reject_label,
                            DismissRequest::RejectAccess(rid_reject),
                            &i18n,
                        ));
                    }
                })),
            ));
        }
        PendingRequestKind::AccessRequestOutgoing { .. } => {
            let cancel = outgoing_access_cancel_target(kind, request_id, &endpoint_id)
                .expect("outgoing access request must expose a cancel target");
            s.spawn((
                pending_actions_node(),
                bevy_flair::prelude::ClassList::new("ly-remote-device-actions"),
                Children::spawn(SpawnWith(move |btns: &mut RelatedSpawner<ChildOf>| {
                    btns.spawn(dismiss_request_button(
                        i18n.t("settings-network-cancel-access"),
                        DismissRequest::CancelAccess(cancel),
                        &i18n,
                    ));
                })),
            ));
        }
        PendingRequestKind::PairingInitiator { .. } | PendingRequestKind::PairingResponder { .. } => {}
    }
}

/// 信任级别徽章（含图标），预留组件，当前未使用
#[allow(dead_code)]
pub(super) fn trust_badge(
    text: &str,
    text_token: ui_widget::ThemeToken,
    bg_token: ui_widget::ThemeToken,
    trust_level: OutboundTrust,
    icons: SvgIconsArc,
) -> impl Bundle {
    let trust_icon = match trust_level {
        OutboundTrust::Bound => icons.link(),
        OutboundTrust::Authorized => icons.shield_check(),
        OutboundTrust::Unknown => icons.globe(),
        OutboundTrust::Blocked => icons.shield_x(),
    };
    (
        Node {
            align_items: AlignItems::Center,
            row_gap: Val::Px(2.0),
            column_gap: Val::Px(2.0),
            padding: UiRect::axes(Val::Px(8.0), Val::Px(2.0)),
            border_radius: BorderRadius::all(Val::Px(9999.0)),
            ..default()
        },
        ThemeBackgroundColor(bg_token),
        children![
            (
                trust_icon,
                Node {
                    width: Val::Px(11.0),
                    height: Val::Px(11.0),
                    ..default()
                },
                ThemeTextColor(text_token.clone())
            ),
            (
                Text::new(text.to_string()),
                TextFont {
                    font_size: bevy::text::FontSize::Px(10.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
                ThemeTextColor(text_token),
            )
        ],
    )
}

// ═══════════════════════════════════════════════════════════════════════════
// 待处理请求事件
// ═══════════════════════════════════════════════════════════════════════════

#[derive(Event)]
pub(crate) struct RefreshPendingArea;

/// Invalidate immediately, then coalesce notifications before dispatch.
pub(crate) fn on_refresh_pending_area<E: Event>(
    _event: On<E>,
    mut commands: Commands,
    mut owner: Query<(Entity, &mut PendingReads), With<SettingsTabContent>>,
    pending_area: Query<Entity, With<PendingRequestArea>>,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
) {
    if owner.is_empty() {
        return;
    }
    let Ok((owner_entity, mut refresh_gen)) = owner.single_mut() else {
        tracing::warn!("Pending request refresh skipped because the stable settings owner is ambiguous");
        return;
    };
    let Ok(pa_entity) = pending_area.single() else {
        tracing::warn!("Pending request refresh skipped because the active area is unavailable or ambiguous");
        return;
    };
    refresh_gen.advance(owner_entity);
    if refresh_gen.queued_area.replace(pa_entity).is_some() {
        return;
    }
    let icons_arc = icons.icons.clone();
    let i18n = i18n.clone();
    commands.trigger(DeferredTask::next(move |commands| {
        commands.queue(move |world: &mut World| {
            let Some(mut refresh) = world.get_mut::<PendingReads>(owner_entity) else {
                return;
            };
            let Some(pa_entity) = refresh.queued_area.take() else {
                return;
            };
            let read = refresh.current(owner_entity);
            if world.get::<PendingRequestArea>(pa_entity).is_none() {
                return;
            }
            set_pending_retry_loading(world, pa_entity, &i18n, true);
            world.commands().trigger(read.task(move |world, pending| {
                if world.get::<SettingsTabContent>(owner_entity).is_none()
                    || world
                        .query_filtered::<Entity, With<PendingRequestArea>>()
                        .single(world)
                        .ok()
                        != Some(pa_entity)
                {
                    return;
                }
                if let Some(pending) = pending {
                    apply_pending_request_snapshot(world, pa_entity, pending, icons_arc, i18n);
                } else {
                    set_pending_read_failed(world, pa_entity, &i18n);
                }
            }));
        });
    }));
}

// Pairing progress and attempt counts have their own session-qualified presentation.
fn same_pending_row(left: &PendingRequestInfo, right: &PendingRequestInfo) -> bool {
    if left.request_id != right.request_id
        || left.endpoint_id != right.endpoint_id
        || left.counterparty_display != right.counterparty_display
        || left.message != right.message
    {
        return false;
    }
    match (&left.kind, &right.kind) {
        (
            PendingRequestKind::PairingInitiator {
                pairing_session_id: left,
                comparison: left_view,
            },
            PendingRequestKind::PairingInitiator {
                pairing_session_id: right,
                comparison: right_view,
            },
        )
        | (
            PendingRequestKind::PairingResponder {
                pairing_session_id: left,
                comparison: left_view,
            },
            PendingRequestKind::PairingResponder {
                pairing_session_id: right,
                comparison: right_view,
            },
        ) => left == right && left_view == right_view,
        (
            PendingRequestKind::AccessRequestIncoming {
                requested_role: role,
                requested_relation: relation,
            },
            PendingRequestKind::AccessRequestIncoming {
                requested_role: old_role,
                requested_relation: old_relation,
            },
        )
        | (
            PendingRequestKind::AccessRequestOutgoing {
                requested_role: role,
                requested_relation: relation,
            },
            PendingRequestKind::AccessRequestOutgoing {
                requested_role: old_role,
                requested_relation: old_relation,
            },
        ) => role == old_role && relation == old_relation,
        _ => false,
    }
}

pub(super) fn apply_pending_request_snapshot(
    world: &mut World,
    pending_area_entity: Entity,
    pending: Vec<PendingRequestInfo>,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    if world.get::<PendingRequestArea>(pending_area_entity).is_none() {
        return;
    }

    let action_locks = super::PendingActionLocks::from_requests(&pending);
    if let Ok(mut lock) = world.query::<&mut super::CachedPendingActionLocks>().single_mut(world)
        && lock.0 != action_locks
    {
        lock.0 = action_locks;
        world
            .run_system_cached_with(refresh_remote_client_cards, (icons.clone(), i18n.clone()))
            .expect("remote client refresh uses only queries and optional network status");
    }
    apply_pending_rows(world, pending_area_entity, pending, icons, i18n);
}

pub(super) fn apply_pending_rows(
    world: &mut World,
    pending_area_entity: Entity,
    pending: Vec<PendingRequestInfo>,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    if let Some(notice) = pending_notice(world, pending_area_entity) {
        ui_widget::focus::leave_subtree(world, notice, pending_area_entity);
        world.despawn(notice);
        sync_pending_section(world, pending_area_entity);
    }
    let previous = world.get::<super::ConfirmedPendingRequests>(pending_area_entity);
    if previous.is_some_and(|previous| {
        previous.0.len() == pending.len()
            && previous
                .0
                .iter()
                .zip(&pending)
                .all(|(old, new)| old.elapsed_secs == new.elapsed_secs && same_pending_row(old, new))
    }) {
        return;
    }
    let old_entities: Vec<_> = world
        .get::<Children>(pending_area_entity)
        .into_iter()
        .flat_map(|children| children.iter())
        .collect();
    let old_rows: HashMap<_, _> = old_entities
        .iter()
        .filter_map(|&entity| world.get::<PendingRequestRow>(entity).map(|row| (row.0, entity)))
        .collect();
    let reusable: HashMap<_, _> = previous
        .into_iter()
        .flat_map(|previous| &previous.0)
        .filter_map(|previous| {
            old_rows
                .get(&previous.request_id)
                .map(|&row| (previous.request_id, (row, previous)))
        })
        .collect();
    let reuse: Vec<_> = pending
        .iter()
        .map(|request| {
            reusable
                .get(&request.request_id)
                .filter(|(_, old)| same_pending_row(old, request))
                .map(|&(row, old)| (row, old.elapsed_secs))
        })
        .collect();

    let completed: Vec<_> = reusable
        .values()
        .filter_map(|&(row, request)| {
            let pairing = PairingCard::from_pending(request)?;
            (!pending.iter().any(|current| current.endpoint_id == request.endpoint_id))
                .then(|| (row, (*request).clone(), pairing.session))
        })
        .collect();

    for (row, request, session) in completed {
        let (icon, title) = pending_card_identity(&request, &icons, &i18n);
        if hold_pairing_card(
            world,
            row,
            &request.endpoint_id,
            Some(session),
            title,
            icon,
            pending_area_entity,
            &i18n,
        ) {
            world.entity_mut(row).remove::<PendingRequestRow>();
        }
    }

    let mut order = Vec::with_capacity(pending.len() + 3);
    order.extend(
        old_entities
            .iter()
            .copied()
            .find(|&entity| world.get::<PendingRequestHeading>(entity).is_some()),
    );
    for (request, reuse) in pending.iter().zip(reuse) {
        let entity = if let Some((row, old_elapsed)) = reuse {
            if old_elapsed != request.elapsed_secs {
                let description = crate::ui::catalog_refresh::descendants(world, row)
                    .into_iter()
                    .find(|&entity| world.get::<PendingRequestDescription>(entity).is_some());
                if let Some(mut text) = description.and_then(|entity| world.get_mut::<Text>(entity)) {
                    text.set_if_neq(Text::new(pending_description(request, &i18n)));
                }
            }
            row
        } else {
            world
                .spawn((
                    ChildOf(pending_area_entity),
                    pending_request_card(request.clone(), icons.clone(), i18n.clone()),
                ))
                .id()
        };
        order.push(entity);
    }
    order.extend(old_entities.iter().copied().filter(|&entity| {
        world.get::<PendingActivation>(entity).is_some() || world.get::<HeldPairingCard>(entity).is_some()
    }));
    let keep: std::collections::HashSet<_> = order.iter().copied().collect();
    for entity in old_entities {
        if !keep.contains(&entity) {
            ui_widget::focus::leave_subtree(world, entity, pending_area_entity);
            world.despawn(entity);
        }
    }
    if world
        .get::<Children>(pending_area_entity)
        .is_none_or(|children| children.as_ref() != order.as_slice())
    {
        world.entity_mut(pending_area_entity).replace_children(&order);
    }
    world
        .entity_mut(pending_area_entity)
        .insert(super::ConfirmedPendingRequests(pending));
    sync_pending_section(world, pending_area_entity);
}

fn refresh_remote_client_cards(
    In((icons, i18n)): In<(SvgIconsArc, crate::i18n::I18n)>,
    devices: RemoteClientQueries,
    mut commands: Commands,
) {
    let clients = devices.clients.single().map_or(&[][..], |data| data.0.as_slice());
    let candidates = devices.candidates.single().map_or(&[][..], |data| data.0.as_slice());
    devices.project(&mut commands, &icons, &i18n, devices.running(), clients, candidates);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::ui_event::PendingRequestsChanged;
    use lianyin_share::structs::invoke::{PairingComparisonView, PairingStatus};
    use lianyin_share::structs::permission::DeviceRole;

    #[test]
    fn pending_access_elapsed_update_preserves_the_row_and_its_controls() {
        let (mut app, icons, i18n, _) = super::super::tests::client_list_app();
        let mut request = PendingRequestInfo {
            request_id: uuid::Uuid::new_v4(),
            endpoint_id: "test-peer".into(),
            counterparty_display: PendingCounterpartyDisplay::Resolving,
            message: None,
            elapsed_secs: 0,
            kind: PendingRequestKind::AccessRequestOutgoing {
                requested_role: DeviceRole::Library,
                requested_relation: UserRelation::Friend,
            },
        };
        let world = app.world_mut();
        let area = world
            .spawn(pending_request_area(
                Some(vec![request.clone()]),
                false,
                true,
                icons.clone(),
                i18n.clone(),
            ))
            .id();
        world.flush();
        let row = world.get::<Children>(area).unwrap()[1];
        let original = crate::ui::catalog_refresh::descendants(world, row);
        let description = original
            .iter()
            .copied()
            .find(|entity| world.get::<PendingRequestDescription>(*entity).is_some())
            .unwrap();
        let before = world.get::<Text>(description).unwrap().clone();

        set_pending_read_failed(world, area, &i18n);
        let notice = pending_notice(world, area).expect("read failure remains visible beside confirmed requests");
        assert!(world.get::<PendingRequestRow>(row).is_some());
        set_pending_retry_loading(world, area, &i18n, true);
        assert!(
            world
                .get::<Children>(notice)
                .unwrap()
                .iter()
                .any(|child| world.get::<InteractionDisabled>(child).is_some())
        );
        request.elapsed_secs = 125;
        let pending = vec![request];
        apply_pending_request_snapshot(world, area, pending, icons, i18n);
        world.flush();

        assert_eq!(world.get::<Children>(area).unwrap()[1], row);
        assert!(pending_notice(world, area).is_none());
        assert_eq!(crate::ui::catalog_refresh::descendants(world, row), original);
        assert_ne!(world.get::<Text>(description), Some(&before));
    }

    // T2/default: real observers and the existing deferred-task schedule must
    // collapse duplicate invalidations before spawning an Invoke task. The
    // in-memory channel is not serviced; no backend or external I/O is started.
    #[tokio::test]
    async fn pending_notifications_coalesce_before_dispatch_and_drop_removed_owner() {
        use bevy::asset::{AssetApp, AssetPlugin};
        #[derive(Resource, Default)]
        struct SpawnedTasks(usize);
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            crate::plugin::async_task::AsyncTaskPlugin,
        ));
        app.init_asset::<bevy_resvg::vector::asset::SvgAsset>();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        let (ivk_tx, _ivk_rx) = tokio::sync::mpsc::channel(8);
        let (_emit_tx, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        app.insert_resource(crate::ResourceClientCtx {
            invoke_sender: crate::invoke_sender::InvokeSender { ivk_tx },
            emt_rx,
            rt: tokio::runtime::Handle::current(),
        });
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons })
            .insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<SpawnedTasks>()
            .add_observer(on_refresh_pending_area::<PendingRequestsChanged>)
            .add_observer(on_refresh_pending_area::<RefreshPendingArea>)
            .add_observer(|_: On<AsyncTask>, mut count: ResMut<SpawnedTasks>| count.0 += 1);
        let owner = app
            .world_mut()
            .spawn((SettingsTabContent, PendingReads::default()))
            .id();
        app.world_mut().spawn(PendingRequestArea);
        app.world_mut().trigger(RefreshPendingArea);
        app.world_mut().trigger(RefreshPendingArea);
        app.update();
        app.update();
        assert_eq!(app.world().resource::<SpawnedTasks>().0, 1);
        app.world_mut().trigger(PendingRequestsChanged { count: 2 });
        app.world_mut().despawn(owner);
        app.update();
        app.update();
        assert_eq!(app.world().resource::<SpawnedTasks>().0, 1);
    }

    fn comparison_view() -> PairingComparisonView {
        PairingComparisonView {
            code: Some("024164".into()),
            status: PairingStatus::CompareCodes,
            locally_confirmed: false,
        }
    }

    #[test]
    fn comparison_pairing_same_row_updates_on_consent_even_when_count_and_ids_do_not_change() {
        let session = uuid::Uuid::from_u128(20);
        for initiator in [false, true] {
            let request = |comparison| {
                pending_request(if initiator {
                    PendingRequestKind::PairingInitiator {
                        pairing_session_id: session,
                        comparison,
                    }
                } else {
                    PendingRequestKind::PairingResponder {
                        pairing_session_id: session,
                        comparison,
                    }
                })
            };
            let before = request(comparison_view());
            let after = request(PairingComparisonView {
                status: PairingStatus::WaitingForPeer,
                locally_confirmed: true,
                ..comparison_view()
            });
            assert!(!same_pending_row(&before, &after));
            let before = super::super::PendingActionLocks::from_requests(&[before]);
            let after = super::super::PendingActionLocks::from_requests(&[after]);
            assert_ne!(before, after);
            let exact = after.pairing("peer-a").unwrap();
            assert_eq!(exact.session.request_id, uuid::Uuid::nil());
            assert_eq!(exact.session.pairing_session_id, session);
            assert_eq!(exact.view.code.as_deref(), Some("024164"));
        }
    }

    fn pending_request(kind: PendingRequestKind) -> PendingRequestInfo {
        PendingRequestInfo {
            request_id: uuid::Uuid::nil(),
            endpoint_id: "peer-a".to_string(),
            counterparty_display: PendingCounterpartyDisplay::Resolved {
                display_name: "Peer A".to_string(),
                device_type: DeviceType::Desktop,
            },
            message: None,
            elapsed_secs: 0,
            kind,
        }
    }

    #[test]
    fn outgoing_access_cancel_action_is_exact_and_excludes_other_pending_kinds() {
        let request_id = uuid::Uuid::now_v7();
        let outgoing = PendingRequestKind::AccessRequestOutgoing {
            requested_role: DeviceRole::Library,
            requested_relation: UserRelation::Friend,
        };
        let cancel = outgoing_access_cancel_target(&outgoing, request_id, "peer-a")
            .expect("outgoing access should expose cancel");
        assert_eq!(cancel.request_id, request_id);
        assert_eq!(cancel.endpoint_id, "peer-a");

        let excluded = [
            PendingRequestKind::AccessRequestIncoming {
                requested_role: DeviceRole::Library,
                requested_relation: UserRelation::Friend,
            },
            PendingRequestKind::PairingInitiator {
                comparison: comparison_view(),
                pairing_session_id: uuid::Uuid::now_v7(),
            },
            PendingRequestKind::PairingResponder {
                comparison: comparison_view(),
                pairing_session_id: uuid::Uuid::now_v7(),
            },
        ];
        for kind in excluded {
            assert!(outgoing_access_cancel_target(&kind, request_id, "peer-a").is_none());
        }
    }

    #[test]
    fn incoming_access_approval_requires_resolved_counterparty() {
        assert!(access_approval_available(&PendingCounterpartyDisplay::Resolved {
            display_name: "Peer".to_string(),
            device_type: DeviceType::Desktop,
        }));
        assert!(!access_approval_available(&PendingCounterpartyDisplay::Resolving));
        assert!(!access_approval_available(
            &PendingCounterpartyDisplay::TemporarilyUnavailable
        ));
    }

    #[test]
    fn pending_area_container_node_resets_layout_when_empty() {
        let empty = pending_area_container_node(false);
        assert_eq!(empty.display, Display::None);
        assert_eq!(empty.flex_direction, FlexDirection::Column);
        assert_eq!(empty.row_gap, px(6));
        assert_eq!(empty.margin.bottom, Val::ZERO);

        let populated = pending_area_container_node(true);
        assert_eq!(populated.display, Display::Flex);
        assert_eq!(populated.flex_direction, FlexDirection::Column);
        assert_eq!(populated.row_gap, Val::Px(6.0));
        assert_eq!(populated.margin.bottom, Val::ZERO);
    }
}
