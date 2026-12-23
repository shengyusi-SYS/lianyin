//! 权限配置弹窗 — 角色和关系选择、预览、保存

use crate::plugin::AsyncTask;
use crate::plugin::svg_icon::SvgIconsArc;
use bevy::{
    ecs::{spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::{Activate, Button, SelectedTab, ValueChange, observe},
};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    identity::DirectAddress,
    invoke::{
        ApproveAccessRequestInvoke, InvokeSenderTrait, RemoveDirectAddressInvoke, SendAccessRequestInvoke,
        SendAccessRequestReturn,
    },
    permission::{DeviceRole, PermissionDef, PermissionManager, Permissions, UserRelation, compute_tag_permissions},
};
use ui_widget::controls::toast::ShowToast;
use ui_widget::{SelectChanged, SelectOption, SelectProps, ThemeTextColor, design_system as ds, tokens};

use crate::ui::popup::PopupLayer;

use super::{
    CustomPermissions, CustomToggleSummary, OpenAddDirectDialog, OpenPermissionDialog, OpenReadonlyPermissionDialog,
    PermToggleSwitch, PermissionDialogActiveTab, PermissionDialogBodyContent, PermissionDialogDeviceBasics,
    PermissionDialogSubmitMode, PermissionDialogTab, PermissionDialogTarget, PermissionPreviewContainer,
    SelectedRelation, SelectedRole, network_device_type_label, network_relation_label, network_role_label,
};

#[derive(Component)]
struct PermToggleBit(u8);

#[derive(Component)]
struct PermissionDialogTabButton(PermissionDialogTab);

fn permission_dialog_shows_custom_relation(submit_mode: PermissionDialogSubmitMode) -> bool {
    submit_mode != PermissionDialogSubmitMode::SendAccessRequest
}

fn exposed_permission_definitions() -> Vec<PermissionDef> {
    PermissionManager::get_definitions()
        .into_iter()
        .filter(|definition| {
            matches!(
                definition.key,
                "LIB_READ_META"
                    | "LIB_READ_DETAIL"
                    | "LIB_STREAM_AUDIO"
                    | "LIB_DOWNLOAD_ORIGINAL"
                    | "AUDIO_SOURCE_READ"
                    | "HW_ENUMERATE"
                    | "HW_CONTROL"
                    | "HW_OCCUPY"
            )
        })
        .collect()
}

fn permission_is_enabled_for_display(perms: Permissions, definition: &PermissionDef) -> bool {
    // 当前产品入口只有同时具备控制和编组权限时才能使用远端音频设备，UI 合并展示两位。
    if definition.key == "HW_CONTROL" {
        perms.contains(Permissions::HW_CONTROL | Permissions::SYS_GROUPING)
    } else {
        perms.bits() & (1u64 << definition.bit_offset) != 0
    }
}

fn custom_permission_is_available(role: DeviceRole, current_perms: Permissions, definition: &PermissionDef) -> bool {
    let role_allows = role.base_permissions().bits() & (1u64 << definition.bit_offset) != 0;
    let dependency_allows = match definition.depends_on {
        None => true,
        Some(dependency_key) => PermissionManager::get_definitions()
            .iter()
            .find(|candidate| candidate.key == dependency_key)
            .is_some_and(|dependency| current_perms.bits() & (1u64 << dependency.bit_offset) != 0),
    };
    role_allows && dependency_allows
}

fn normalize_custom_permissions(perms: Permissions) -> Permissions {
    let definitions = exposed_permission_definitions();
    let exposed_bits = definitions
        .iter()
        .fold(Permissions::SYS_GROUPING.bits(), |bits, definition| {
            bits | (1u64 << definition.bit_offset)
        });
    let mut normalized = (perms & Permissions::from_bits_truncate(exposed_bits)).normalize();
    if normalized.contains(Permissions::HW_CONTROL) {
        normalized.insert(Permissions::SYS_GROUPING);
    } else {
        normalized.remove(Permissions::SYS_GROUPING);
    }
    normalized
}

fn send_access_request_warning_key(outcome: SendAccessRequestReturn) -> Option<&'static str> {
    match outcome {
        SendAccessRequestReturn::Admitted => None,
        SendAccessRequestReturn::RateLimited => Some("settings-network-access-request-rate-limited"),
        SendAccessRequestReturn::Busy => Some("settings-network-access-request-busy"),
        SendAccessRequestReturn::Conflict => Some("settings-network-access-request-conflict"),
        SendAccessRequestReturn::Forbidden => Some("settings-network-access-request-forbidden"),
    }
}

fn initial_permission_dialog_tab(
    submit_mode: PermissionDialogSubmitMode,
    basics: Option<&PermissionDialogDeviceBasics>,
) -> PermissionDialogTab {
    match submit_mode {
        PermissionDialogSubmitMode::UpdatePermissions if basics.is_some() => PermissionDialogTab::Basics,
        PermissionDialogSubmitMode::SendAccessRequest | PermissionDialogSubmitMode::UpdatePermissions => {
            PermissionDialogTab::Permissions
        }
        PermissionDialogSubmitMode::ApproveAccessRequest => PermissionDialogTab::Permissions,
    }
}

fn readonly_initial_permission_dialog_tab(basics: Option<&PermissionDialogDeviceBasics>) -> PermissionDialogTab {
    if basics.is_some() {
        PermissionDialogTab::Basics
    } else {
        PermissionDialogTab::Permissions
    }
}

use crate::ui::widget::zone_members::invitation;

fn collaboration_change(
    button: Entity,
    form: &super::super::dialog_form::DialogForm,
    drafts: &Query<&invitation::PolicyDraft>,
    grants: &Query<&invitation::Grant>,
) -> Option<(Entity, lianyin_share::structs::invoke::SetZonePeerPolicyInvoke)> {
    let root = form.field(button, |id| drafts.contains(*id))?;
    let draft = drafts.get(root).ok()?;
    invitation::changed_policy(draft, grants.get(draft.editor).ok()?).map(|change| (root, change))
}

#[cfg(test)]
fn readonly_dialog_allows_permission_editing() -> bool {
    false
}

#[derive(Clone)]
struct PermissionDialogEditContext {
    submit_mode: PermissionDialogSubmitMode,
    default_role: DeviceRole,
    default_relation: UserRelation,
    initial_custom_permissions: Permissions,
}

#[derive(Clone)]
struct PermissionDialogReadonlyContext {
    remote_permissions: Permissions,
}

#[derive(Clone)]
enum PermissionDialogContentContext {
    Edit(PermissionDialogEditContext),
    Readonly(PermissionDialogReadonlyContext),
}

fn spawn_permission_dialog_content(
    body: &mut ChildSpawner,
    tab: PermissionDialogTab,
    basics: Option<PermissionDialogDeviceBasics>,
    context: PermissionDialogContentContext,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    match tab {
        PermissionDialogTab::Collaboration => {
            if let Some(peer) = basics.and_then(|b| b.endpoint_id.parse().ok()) {
                let root = invitation::policy_tab(body, peer);
                if matches!(context, PermissionDialogContentContext::Readonly(_)) {
                    body.world_mut().entity_mut(root).observe(sync_policy_actions);
                }
            }
        }
        PermissionDialogTab::Basics => {
            if let Some(basics) = basics {
                spawn_permission_dialog_basics_tab(body, basics, icons, i18n);
            }
        }
        PermissionDialogTab::Permissions => match context {
            PermissionDialogContentContext::Edit(context) => {
                spawn_permission_edit_tab(
                    body,
                    context.submit_mode,
                    context.default_role,
                    context.default_relation,
                    context.initial_custom_permissions,
                    icons,
                    i18n,
                );
            }
            PermissionDialogContentContext::Readonly(context) => {
                spawn_readonly_permission_content(body, context.remote_permissions, i18n);
            }
        },
    }
}

#[derive(Component)]
#[require(PendingAddressRemovals)]
struct PermissionDialogBasicsState(Option<PermissionDialogDeviceBasics>);

#[derive(Component, Default)]
struct PendingAddressRemovals(std::collections::HashSet<(String, u16)>);

fn spawn_permission_dialog_scroll_content(
    body: &mut ChildSpawner,
    tab: PermissionDialogTab,
    basics: Option<PermissionDialogDeviceBasics>,
    context: PermissionDialogContentContext,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    body.spawn((
        ui_widget::scroll_viewport_frame(),
        ClassList::new("network-permission-frame"),
        Children::spawn(SpawnWith(move |frame: &mut ChildSpawner| {
            let content_basics = basics.clone();
            let content_context = context.clone();
            let icons_for_content = icons.clone();
            let i18n_for_content = i18n.clone();
            let content = frame
                .spawn((
                    PermissionDialogBodyContent,
                    PermissionDialogBasicsState(basics.clone()),
                    ClassList::new("network-permission-scroll"),
                    Node {
                        flex_direction: FlexDirection::Column,
                        flex_grow: 1.0,
                        flex_shrink: 1.0,
                        flex_basis: Val::Percent(0.0),
                        padding: UiRect::all(Val::Px(3.0)),
                        overflow: Overflow {
                            y: OverflowAxis::Scroll,
                            ..default()
                        },
                        ..default()
                    },
                    ui_widget::EnhancedScroll,
                    ScrollPosition(Vec2::ZERO),
                    Children::spawn(SpawnWith(move |content: &mut ChildSpawner| {
                        let viewport = content.target_entity();
                        mount_retained_permission_section(
                            content.world_mut(),
                            viewport,
                            viewport,
                            tab,
                            content_basics,
                            content_context,
                            icons_for_content,
                            i18n_for_content,
                        );
                    })),
                ))
                .id();
            frame.spawn(ui_widget::scrollbar(content));
        })),
    ));
}

fn mount_retained_permission_section(
    world: &mut World,
    viewport: Entity,
    focus: Entity,
    tab: PermissionDialogTab,
    basics: Option<PermissionDialogDeviceBasics>,
    context: PermissionDialogContentContext,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    let (section, created) = crate::ui::widget::section_tabs::show_retained_section(world, viewport, tab, focus);
    if created {
        world.get_mut::<Node>(section).unwrap().row_gap = Val::Px(12.0);
        world.entity_mut(section).with_children(|content| {
            spawn_permission_dialog_content(content, tab, basics, context, icons, i18n);
        });
    }
}

#[derive(Component)]
struct PolicyAction(bool);

fn sync_policy_actions(
    event: On<invitation::PolicyEdited>,
    form: super::super::dialog_form::DialogForm,
    drafts: Query<&invitation::PolicyDraft>,
    grants: Query<&invitation::Grant>,
    mut actions: Query<(&PolicyAction, &mut Node)>,
) {
    let edited = collaboration_change(event.entity, &form, &drafts, &grants).is_some();
    for show_on_edit in [true, false] {
        if let Some(id) = form.field(event.entity, |id| {
            actions.get(*id).is_ok_and(|(a, _)| a.0 == show_on_edit)
        }) && let Ok((_, mut node)) = actions.get_mut(id)
        {
            node.display = if show_on_edit == edited {
                Display::Flex
            } else {
                Display::None
            };
        }
    }
}

fn spawn_permission_dialog_tab_buttons(
    default_title: String,
    collaboration: bool,
    body: &mut ChildSpawner,
    active_tab: PermissionDialogTab,
    context: PermissionDialogContentContext,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    let parent = body.target_entity();
    let world = body.world_mut();
    let Ok(mut bar) = world.spawn_scene(ds::tabs(i18n.t("permission-dialog-tab-permissions"), ())) else {
        return;
    };
    bar.insert((ChildOf(parent), ClassList::new("ly-tabs network-permission-tabs")));
    let bar = bar.id();
    let mut selected = None;
    for (tab, label_key) in [
        (PermissionDialogTab::Basics, "permission-dialog-tab-basics"),
        (PermissionDialogTab::Permissions, "permission-dialog-tab-permissions"),
        (PermissionDialogTab::Collaboration, "zone-collaboration"),
    ] {
        if tab == PermissionDialogTab::Collaboration && !collaboration {
            continue;
        }
        let label = i18n.t(label_key);
        let Ok(mut header) = world.spawn_scene(ds::tab(label.clone(), bsn_list! { Text(label) })) else {
            continue;
        };
        header.insert((ChildOf(bar), PermissionDialogTabButton(tab)));
        if tab == active_tab {
            selected = Some(header.id());
        }
    }
    world.entity_mut(bar).insert(SelectedTab(selected)).observe(
        move |event: On<ValueChange<Option<Entity>>>,
              mut commands: Commands,
              form: super::super::dialog_form::DialogForm,
              mut labels: Query<(&ClassList, &mut Text)>,
              mut active_q: Query<&mut PermissionDialogActiveTab>,
              headers: Query<&PermissionDialogTabButton>,
              content_q: Query<(Entity, &PermissionDialogBasicsState), With<PermissionDialogBodyContent>>| {
            let Some(selected) = event.value else { return };
            let Ok(PermissionDialogTabButton(tab)) = headers.get(selected) else {
                return;
            };
            let Ok(mut active) = active_q.single_mut() else { return };
            if active.0 == *tab {
                return;
            }
            let Ok((content_entity, basics_state)) = content_q.single() else {
                return;
            };
            let tab = *tab;
            active.0 = tab;
            let zones = tab == PermissionDialogTab::Collaboration;
            if let Some(id) = form.field(selected, |id| {
                labels
                    .get(*id)
                    .is_ok_and(|(class, _)| class.contains("ly-dialog-title"))
            }) && let Ok((_, mut title)) = labels.get_mut(id)
            {
                title.0 = if zones {
                    i18n.t("zone-collaboration")
                } else {
                    default_title.clone()
                };
            }
            commands.entity(event.source).insert(SelectedTab(Some(selected)));
            let basics = basics_state.0.clone();
            let context = context.clone();
            let icons = icons.clone();
            let i18n = i18n.clone();
            commands.queue(move |world: &mut World| {
                if world.get_entity(content_entity).is_ok() {
                    crate::ui::catalog_refresh::reset_scroll_viewport(world, content_entity);
                    mount_retained_permission_section(
                        world,
                        content_entity,
                        selected,
                        tab,
                        basics,
                        context,
                        icons,
                        i18n,
                    );
                }
            });
        },
    );
}

fn spawn_permission_dialog_basics_tab(
    body: &mut ChildSpawner,
    basics: PermissionDialogDeviceBasics,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    let status_key = if basics.is_reachable {
        "settings-network-online"
    } else {
        "settings-network-offline"
    };
    body.spawn((
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |s: &mut ChildSpawner| {
            s.spawn(permission_basics_row(
                i18n.t("permission-dialog-basics-device-type"),
                network_device_type_label(&i18n, basics.device_type),
            ));
            s.spawn(permission_basics_row(
                i18n.t("permission-dialog-basics-status"),
                i18n.t(status_key),
            ));
            s.spawn(permission_basics_row(
                i18n.t("permission-dialog-basics-endpoint"),
                shorten_endpoint_id(&basics.endpoint_id),
            ));
            s.spawn((
                Node::default(),
                ClassList::new("network-permission-inset"),
                Children::spawn(SpawnWith(move |addresses: &mut ChildSpawner| {
                    addresses.spawn((
                        Node::default(),
                        ClassList::new("network-permission-address-header"),
                        children![
                            permission_section_heading(i18n.t("permission-dialog-basics-direct-addresses")),
                            (
                                ds::labelled_button(
                                    i18n.t("permission-dialog-basics-add-direct-address"),
                                    ds::ButtonKind::Secondary,
                                    Some(icons.plus()),
                                ),
                                observe(|event: On<ui_widget::TapActivate>, mut commands: Commands| {
                                    commands.trigger(ui_widget::RequestDialogClose { entity: event.entity });
                                    commands.trigger(OpenAddDirectDialog);
                                }),
                            ),
                        ],
                    ));
                    if basics.direct_addresses.is_empty() {
                        addresses.spawn((
                            Text::new(i18n.t("permission-dialog-basics-no-direct-address")),
                            ui_widget::ui_text_font(13.0),
                            ThemeTextColor(tokens::TEXT_MUTED),
                        ));
                    }
                    for address in basics.direct_addresses {
                        addresses.spawn(direct_address_row(
                            basics.endpoint_id.clone(),
                            address,
                            icons.clone(),
                            i18n.clone(),
                        ));
                    }
                })),
            ));
        })),
    ));
}

fn permission_dialog_title_key(submit_mode: PermissionDialogSubmitMode) -> &'static str {
    match submit_mode {
        PermissionDialogSubmitMode::SendAccessRequest => "settings-network-permission-request-title",
        PermissionDialogSubmitMode::UpdatePermissions => "settings-network-permission-title",
        PermissionDialogSubmitMode::ApproveAccessRequest => "settings-network-permission-approve-title",
    }
}

fn permission_dialog_description_key(submit_mode: PermissionDialogSubmitMode) -> &'static str {
    match submit_mode {
        PermissionDialogSubmitMode::SendAccessRequest => "settings-network-permission-request-desc",
        PermissionDialogSubmitMode::UpdatePermissions => "settings-network-permission-desc",
        PermissionDialogSubmitMode::ApproveAccessRequest => "settings-network-permission-approve-desc",
    }
}

fn permission_dialog_role_label_key(submit_mode: PermissionDialogSubmitMode) -> &'static str {
    match submit_mode {
        PermissionDialogSubmitMode::SendAccessRequest => "settings-network-permission-requested-role",
        PermissionDialogSubmitMode::UpdatePermissions | PermissionDialogSubmitMode::ApproveAccessRequest => {
            "settings-network-permission-local-role"
        }
    }
}

fn permission_dialog_primary_action_key(submit_mode: PermissionDialogSubmitMode) -> &'static str {
    match submit_mode {
        PermissionDialogSubmitMode::SendAccessRequest => "settings-network-permission-action-send",
        PermissionDialogSubmitMode::UpdatePermissions => "settings-network-permission-action-save",
        PermissionDialogSubmitMode::ApproveAccessRequest => "settings-network-permission-action-approve",
    }
}

fn permission_basics_row(label: String, value: String) -> impl Bundle {
    (
        ClassList::new("network-permission-fact"),
        Node::default(),
        children![
            (
                Text::new(label),
                ui_widget::ui_text_font(13.0),
                ThemeTextColor(tokens::TEXT_MUTED)
            ),
            (
                Text::new(value),
                ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
                ThemeTextColor(tokens::TEXT_PRIMARY)
            ),
        ],
    )
}

#[derive(Component)]
struct DirectAddressRow {
    host: String,
    port: u16,
}

fn direct_address_row(
    endpoint_id: String,
    address: DirectAddress,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let kind_label = if address.manual {
        i18n.t("permission-dialog-basics-address-manual")
    } else {
        i18n.t("permission-dialog-basics-address-auto")
    };
    let host = address.host.clone();
    let port = address.port;
    (
        DirectAddressRow {
            host: host.clone(),
            port,
        },
        Node {
            align_items: AlignItems::Center,
            row_gap: Val::Px(8.0),
            column_gap: Val::Px(8.0),
            padding: UiRect::vertical(Val::Px(4.0)),
            min_width: Val::Px(0.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |s: &mut ChildSpawner| {
            s.spawn(permission_option_copy(format!("{host}:{port}"), kind_label));
            {
                let endpoint_id = endpoint_id.clone();
                let remove_host = address.host.clone();
                let remove_port = address.port;
                let failure_message = i18n.t("permission-dialog-address-remove-failed");
                s.spawn((
                    ds::icon_button_root(i18n.t("delete"), ds::ButtonKind::Destructive),
                    children![ds::button_icon(icons.trash_2())],
                    observe(
                        move |ev: On<Activate>,
                              mut commands: Commands,
                              parents: Query<&ChildOf>,
                              disabled: Query<Has<InteractionDisabled>, With<Button>>,
                              mut states: Query<&mut PendingAddressRemovals>| {
                            let button = ev.event_target();
                            if disabled.get(button) != Ok(false) {
                                return;
                            }
                            let Ok(parent) = parents.get(ev.event_target()) else {
                                return;
                            };
                            let row = parent.parent();
                            let Some(content) = parents.iter_ancestors(row).find(|entity| states.contains(*entity))
                            else {
                                return;
                            };
                            let Ok(mut pending) = states.get_mut(content) else {
                                return;
                            };
                            if !pending.0.insert((remove_host.clone(), remove_port)) {
                                return;
                            }
                            commands.entity(button).insert(InteractionDisabled);
                            let empty_message = i18n.t("permission-dialog-basics-no-direct-address");
                            let endpoint_id = endpoint_id.clone();
                            let host = remove_host.clone();
                            let failure_message = failure_message.clone();
                            commands.trigger(AsyncTask::spawn(async move |ivk| {
                                let result = ivk
                                    .remove_direct_address(RemoveDirectAddressInvoke {
                                        endpoint_id,
                                        host: host.clone(),
                                        port: remove_port,
                                    })
                                    .await;
                                let mut cq = CommandQueue::default();
                                cq.push(move |world: &mut World| {
                                    if let Some(mut pending) = world.get_mut::<PendingAddressRemovals>(content) {
                                        pending.0.remove(&(host.clone(), remove_port));
                                    }
                                    if result.is_ok() {
                                        apply_direct_address_removal(
                                            world,
                                            content,
                                            row,
                                            &host,
                                            remove_port,
                                            empty_message,
                                        );
                                        world.trigger(super::super::ReloadNetworkTab { preserve_ready: true });
                                    } else {
                                        // The old row may have been recreated while switching tabs.
                                        if let Ok(mut button) = world.get_entity_mut(button) {
                                            button.remove::<InteractionDisabled>();
                                        }
                                        warn!("Direct address removal failed");
                                        world.trigger(ShowToast::warning(failure_message));
                                    }
                                });
                                Ok(cq)
                            }));
                        },
                    ),
                ));
            }
        })),
    )
}

fn apply_direct_address_removal(
    world: &mut World,
    content: Entity,
    row: Entity,
    host: &str,
    port: u16,
    empty_message: String,
) {
    let Some(mut state) = world.get_mut::<PermissionDialogBasicsState>(content) else {
        return;
    };
    let Some(basics) = state.0.as_mut() else {
        return;
    };
    basics
        .direct_addresses
        .retain(|address| address.host != host || address.port != port);
    let empty = basics.direct_addresses.is_empty();
    let row = if world.get_entity(row).is_ok() {
        Some(row)
    } else {
        let mut rows = world.query::<(Entity, &DirectAddressRow)>();
        rows.iter(world).find_map(|(entity, address)| {
            if address.host != host || address.port != port {
                return None;
            }
            let mut ancestor = entity;
            while let Some(parent) = world.get::<ChildOf>(ancestor) {
                ancestor = parent.parent();
                if ancestor == content {
                    return Some(entity);
                }
            }
            None
        })
    };
    if let Some(row) = row
        && let Ok(mut row) = world.get_entity_mut(row)
    {
        if empty {
            row.despawn_children();
            row.insert(Children::spawn(SpawnWith(move |s: &mut ChildSpawner| {
                s.spawn((
                    Text::new(empty_message),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(11.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_MUTED),
                ));
            })));
        } else {
            row.despawn();
        }
    }
}

fn shorten_endpoint_id(endpoint_id: &str) -> String {
    if endpoint_id.len() > 16 {
        format!("{}...", &endpoint_id[..16])
    } else {
        endpoint_id.to_string()
    }
}

/// 打开 Tag 组合权限配置弹窗
pub(crate) fn on_open_permission_dialog(
    ev: On<OpenPermissionDialog>,
    mut commands: Commands,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let endpoint_id = ev.endpoint_id.clone();
    let icons_arc = icons.icons.clone();
    let i18n = i18n.clone();

    let default_role = ev.granted_role.unwrap_or(DeviceRole::Full);
    let default_relation = ev.granted_relation.unwrap_or(UserRelation::Friend);
    let request_id = ev.request_id;
    let submit_mode = ev.submit_mode;
    let basics = ev.basics.clone();
    let initial_tab = initial_permission_dialog_tab(submit_mode, basics.as_ref());
    let initial_custom_permissions = normalize_custom_permissions(
        ev.initial_permissions
            .unwrap_or_else(|| compute_tag_permissions(default_role, UserRelation::Custom)),
    );
    let edit_context = PermissionDialogEditContext {
        submit_mode,
        default_role,
        default_relation,
        initial_custom_permissions,
    };

    let dialog_title = i18n.t(permission_dialog_title_key(submit_mode));
    let cancel_label = i18n.t("cancel");
    let save_label = i18n.t(permission_dialog_primary_action_key(submit_mode));

    let icons_for_body = icons_arc.clone();
    let description = basics
        .as_ref()
        .map(|device| device.display_name.clone())
        .unwrap_or_default();
    let default_title = dialog_title.clone();
    ui_widget::spawn_form_dialog(
        &mut commands,
        popup_layer,
        &dialog_title,
        description,
        540.0,
        icons_arc.x(),
        // Body
        SpawnWith(move |body: &mut ChildSpawner| {
            // ── 状态实体（不可见） ──
            body.spawn((
                Node {
                    display: Display::None,
                    ..default()
                },
                SelectedRole(default_role),
                SelectedRelation(default_relation),
                PermissionDialogTarget(endpoint_id.clone()),
                CustomPermissions(initial_custom_permissions),
                PermissionDialogActiveTab(initial_tab),
            ));

            if basics.is_some() {
                spawn_permission_dialog_tab_buttons(
                    default_title.clone(),
                    basics.as_ref().is_some_and(|b| b.collaboration),
                    body,
                    initial_tab,
                    PermissionDialogContentContext::Edit(edit_context.clone()),
                    icons_for_body.clone(),
                    i18n.clone(),
                );
            }

            spawn_permission_dialog_scroll_content(
                body,
                initial_tab,
                basics.clone(),
                PermissionDialogContentContext::Edit(edit_context.clone()),
                icons_for_body.clone(),
                i18n.clone(),
            );
        }),
        // Footer
        SpawnWith(move |footer: &mut ChildSpawner| {
            // 取消
            footer.spawn((
                ds::labelled_button(cancel_label.clone(), ds::ButtonKind::Ghost, None),
                observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ));
            // 保存 — 从状态实体读取实际选择
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (save_label.clone()).into(),
                    ui_widget::design_system::ButtonKind::Primary,
                    None,
                ),
                observe(
                    move |ev: On<Activate>,
                          mut commands: Commands,
                          form: super::super::dialog_form::DialogForm,
                          headers: Query<&PermissionDialogTabButton>,
                          drafts: Query<&invitation::PolicyDraft>,
                          grants: Query<&invitation::Grant>,
                          state_q: Query<(
                        &SelectedRole,
                        &SelectedRelation,
                        &PermissionDialogTarget,
                        &CustomPermissions,
                    )>| {
                        let button = ev.entity;
                        let Some(state) = form.field(button, |id| state_q.contains(*id)) else {
                            return;
                        };
                        let Ok((role, relation, target, custom_perms)) = state_q.get(state) else {
                            return;
                        };
                        let perms = if relation.0 == UserRelation::Custom {
                            normalize_custom_permissions(custom_perms.0)
                        } else {
                            compute_tag_permissions(role.0, relation.0)
                        }
                        .normalize();
                        let selected_role = role.0;
                        let selected_relation = relation.0;
                        let eid = target.0.clone();
                        let policy = collaboration_change(button, &form, &drafts, &grants);
                        let permission_header = form.field(button, |id| {
                            headers
                                .get(*id)
                                .is_ok_and(|header| header.0 == PermissionDialogTab::Permissions)
                        });
                        let only_policy = policy.is_some()
                            && matches!(submit_mode, PermissionDialogSubmitMode::UpdatePermissions)
                            && selected_role == default_role
                            && selected_relation == default_relation
                            && (selected_relation != UserRelation::Custom
                                || custom_perms.0 == initial_custom_permissions);
                        commands.entity(button).insert(bevy::ui::InteractionDisabled);
                        commands.trigger(AsyncTask::spawn(async move |ivk| {
                            let mut saved_policy = None;
                            let result = async {
                                if let Some((root, change)) = policy {
                                    let saved = change.policy;
                                    ivk.set_zone_peer_policy(change).await?;
                                    saved_policy = Some((root, saved));
                                }
                                if only_policy {
                                    return Ok(None);
                                }
                                match submit_mode {
                                    PermissionDialogSubmitMode::SendAccessRequest => ivk
                                        .send_access_request(SendAccessRequestInvoke {
                                            endpoint_id: eid,
                                            message: None,
                                            requested_role: selected_role,
                                            requested_relation: selected_relation,
                                        })
                                        .await
                                        .map(send_access_request_warning_key),
                                    PermissionDialogSubmitMode::UpdatePermissions => ivk
                                        .update_permissions(lianyin_share::structs::invoke::UpdatePermissionsInvoke {
                                            endpoint_id: eid,
                                            permissions: perms,
                                            device_role: Some(selected_role),
                                            user_relation: Some(selected_relation),
                                        })
                                        .await
                                        .map(|()| None),
                                    PermissionDialogSubmitMode::ApproveAccessRequest => {
                                        if let Some(request_id) = request_id {
                                            ivk.approve_access_request(ApproveAccessRequestInvoke {
                                                request_id,
                                                custom_permissions: (selected_relation == UserRelation::Custom)
                                                    .then_some(perms),
                                                device_role: selected_role,
                                                user_relation: selected_relation,
                                            })
                                            .await
                                            .map(|()| None)
                                        } else {
                                            Err(lianyin_share::structs::invoke::AccessRequestNotPending.into())
                                        }
                                    }
                                }
                            }
                            .await;
                            let mut cq = CommandQueue::default();
                            cq.push(move |world: &mut World| {
                                let error = match result {
                                    Ok(warning) => warning,
                                    Err(error)
                                        if error.is::<lianyin_share::structs::invoke::AccessRequestNotPending>() =>
                                    {
                                        world.trigger(crate::ui::ui_event::WarningEvent {
                                            i18n_key: "settings-network-access-ended".into(),
                                            args: Default::default(),
                                        });
                                        None
                                    }
                                    Err(_) if let Some((root, saved)) = saved_policy => {
                                        if let Some(mut draft) = world.get_mut::<invitation::PolicyDraft>(root) {
                                            draft.saved = saved;
                                        }
                                        if let Some(header) = permission_header
                                            && let Some(parent) = world.get::<ChildOf>(header)
                                        {
                                            world.trigger(ValueChange {
                                                source: parent.parent(),
                                                value: Some(header),
                                                is_final: true,
                                            });
                                        }
                                        Some("settings-network-policy-only-saved")
                                    }
                                    Err(_) => Some("settings-network-permission-submit-failed"),
                                };
                                super::super::dialog_form::finish_submit(world, button, error);
                            });
                            Ok(cq)
                        }));
                    },
                ),
            ));
        }),
    );
}

fn spawn_permission_edit_tab(
    body: &mut ChildSpawner,
    submit_mode: PermissionDialogSubmitMode,
    default_role: DeviceRole,
    default_relation: UserRelation,
    initial_custom_permissions: Permissions,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    let role_label = i18n.t(permission_dialog_role_label_key(submit_mode));
    let relation_label = i18n.t("settings-network-permission-peer-relation");
    body.spawn((
        Text::new(i18n.t(permission_dialog_description_key(submit_mode))),
        ui_widget::ui_text_font(13.0),
        ThemeTextColor(tokens::TEXT_MUTED),
    ));
    let role_i18n = i18n.clone();
    let relation_i18n = i18n.clone();
    body.spawn((
        ClassList::new("network-permission-selects"),
        Node::default(),
        children![
            permission_selector_row(
                role_label,
                ui_widget::select(
                    SelectProps {
                        chevron: Some(icons.chevron_down().0),
                        ..permission_options(DEVICE_ROLES, default_role, |value| network_role_label(&i18n, value))
                    },
                    observe(
                        move |event: On<SelectChanged>,
                              mut state: Query<(&mut SelectedRole, &SelectedRelation, &mut CustomPermissions)>,
                              preview: Query<(Entity, &PermissionPreviewContainer)>,
                              children: Query<&Children>,
                              mut commands: Commands| {
                            let Some(role) = selected_permission_option(DEVICE_ROLES, &event.value) else {
                                return;
                            };
                            let Ok((mut current_role, relation, mut custom)) = state.single_mut() else {
                                return;
                            };
                            current_role.0 = role;
                            let permissions = current_permissions(role, relation.0, &mut custom);
                            update_permission_preview(
                                &mut commands,
                                &preview,
                                &children,
                                role,
                                relation.0,
                                permissions,
                                role_i18n.clone(),
                            );
                        }
                    ),
                ),
            ),
            permission_selector_row(
                relation_label,
                ui_widget::select(
                    SelectProps {
                        chevron: Some(icons.chevron_down().0),
                        ..permission_options(
                            &USER_RELATIONS[..if permission_dialog_shows_custom_relation(submit_mode) {
                                4
                            } else {
                                3
                            }],
                            default_relation,
                            |value| network_relation_label(&i18n, value),
                        )
                    },
                    observe(
                        move |event: On<SelectChanged>,
                              mut state: Query<(&SelectedRole, &mut SelectedRelation, &mut CustomPermissions)>,
                              preview: Query<(Entity, &PermissionPreviewContainer)>,
                              children: Query<&Children>,
                              mut commands: Commands| {
                            let Some(relation) = selected_permission_option(USER_RELATIONS, &event.value) else {
                                return;
                            };
                            let Ok((role, mut current_relation, mut custom)) = state.single_mut() else {
                                return;
                            };
                            current_relation.0 = relation;
                            let permissions = current_permissions(role.0, relation, &mut custom);
                            update_permission_preview(
                                &mut commands,
                                &preview,
                                &children,
                                role.0,
                                relation,
                                permissions,
                                relation_i18n.clone(),
                            );
                        }
                    ),
                ),
            ),
        ],
    ));
    let initial_perms = if default_relation == UserRelation::Custom {
        initial_custom_permissions
    } else {
        compute_tag_permissions(default_role, default_relation)
    };
    body.spawn((
        PermissionPreviewContainer,
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: Val::Px(12.0),
            ..default()
        },
        Children::spawn(SpawnWith(move |s: &mut ChildSpawner| {
            spawn_preview_content(s, default_role, default_relation, initial_perms, &i18n);
        })),
    ));
}

const DEVICE_ROLES: &[(&str, DeviceRole)] = &[
    ("full", DeviceRole::Full),
    ("library", DeviceRole::Library),
    ("player", DeviceRole::Player),
];
const USER_RELATIONS: &[(&str, UserRelation)] = &[
    ("family", UserRelation::Family),
    ("friend", UserRelation::Friend),
    ("guest", UserRelation::Guest),
    ("custom", UserRelation::Custom),
];

fn permission_options<T: Copy + Eq>(options: &[(&str, T)], selected: T, label: impl Fn(T) -> String) -> SelectProps {
    SelectProps {
        options: options
            .iter()
            .map(|&(key, value)| SelectOption::new(key, label(value)))
            .collect(),
        selected: options
            .iter()
            .find(|&&(_, value)| value == selected)
            .map(|&(key, _)| key.to_owned()),
        ..default()
    }
}

fn selected_permission_option<T: Copy>(options: &[(&str, T)], key: &str) -> Option<T> {
    options
        .iter()
        .find(|&&(option, _)| option == key)
        .map(|&(_, value)| value)
}

fn permission_selector_row(label: String, selector: impl Bundle) -> impl Bundle {
    (
        Node::default(),
        ClassList::new("network-permission-select-row"),
        children![
            (
                Text::new(label),
                ui_widget::ui_text_font(14.0),
                ThemeTextColor(tokens::TEXT_PRIMARY)
            ),
            selector,
        ],
    )
}

fn current_permissions(role: DeviceRole, relation: UserRelation, custom: &mut CustomPermissions) -> Permissions {
    if relation == UserRelation::Custom {
        custom.0 = normalize_custom_permissions(custom.0 & role.base_permissions());
        custom.0
    } else {
        compute_tag_permissions(role, relation)
    }
}

/// 为权限预览区生成内容
fn spawn_preview_content(
    s: &mut ChildSpawner,
    role: DeviceRole,
    relation: UserRelation,
    perms: Permissions,
    i18n: &crate::i18n::I18n,
) {
    let perms = if relation == UserRelation::Custom {
        normalize_custom_permissions(perms)
    } else {
        perms.normalize()
    };
    if relation == UserRelation::Custom {
        spawn_custom_toggle_content(s, role, perms, i18n);
    } else {
        spawn_static_preview_content(s, role, relation, perms, i18n);
    }
}

/// 静态权限预览（非 Custom 模式）
fn spawn_static_preview_content(
    s: &mut ChildSpawner,
    role: DeviceRole,
    relation: UserRelation,
    perms: Permissions,
    i18n: &crate::i18n::I18n,
) {
    let mut args = FluentArgs::new();
    args.set("role", network_role_label(i18n, role));
    args.set("relation", network_relation_label(i18n, relation));
    s.spawn((
        ClassList::new("network-permission-inset"),
        Node::default(),
        children![
            permission_section_heading(i18n.t_args("settings-network-permission-preview", &args)),
            permission_basics_row(
                i18n.t("settings-network-permission-library"),
                perm_lib_desc(i18n, perms)
            ),
            permission_basics_row(i18n.t("settings-network-permission-device"), perm_hw_desc(i18n, perms)),
        ],
    ));
}

fn permission_section_heading(title: String) -> impl Bundle {
    (
        Text::new(title),
        ui_widget::ui_text_font(13.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

/// Custom 模式下的交互式 Toggle 列表
fn spawn_custom_toggle_content(
    s: &mut ChildSpawner,
    role: DeviceRole,
    current_perms: Permissions,
    i18n: &crate::i18n::I18n,
) {
    let current_perms = normalize_custom_permissions(current_perms);
    let defs = exposed_permission_definitions();
    let total = custom_permission_total(role);
    let enabled_count = custom_enabled_count(role, current_perms);
    let reset_label = i18n.t("settings-network-permission-reset");
    let i18n_reset = i18n.clone();

    // 摘要行
    s.spawn((
        Node {
            align_items: AlignItems::Center,
            justify_content: JustifyContent::SpaceBetween,
            margin: UiRect::bottom(Val::Px(8.0)),
            ..default()
        },
        children![
            (
                CustomToggleSummary,
                Text::new(format_custom_summary(i18n, enabled_count, total)),
                TextFont {
                    font_size: bevy::text::FontSize::Px(12.0),
                    weight: bevy::text::FontWeight::SEMIBOLD,
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_PRIMARY),
            ),
            (
                ui_widget::design_system::labelled_button(
                    (reset_label).into(),
                    ui_widget::design_system::ButtonKind::Ghost,
                    None
                ),
                observe(
                    move |_ev: On<Activate>,
                          mut state_q: Query<(&SelectedRole, &mut CustomPermissions)>,
                          preview_q: Query<(Entity, &PermissionPreviewContainer)>,
                          children_q: Query<&Children>,
                          mut commands: Commands| {
                        let Ok((sel_role, mut custom_perms)) = state_q.single_mut() else {
                            return;
                        };
                        let reset_perms =
                            normalize_custom_permissions(compute_tag_permissions(sel_role.0, UserRelation::Custom));
                        custom_perms.0 = reset_perms;
                        update_permission_preview(
                            &mut commands,
                            &preview_q,
                            &children_q,
                            sel_role.0,
                            UserRelation::Custom,
                            reset_perms,
                            i18n_reset.clone(),
                        );
                    },
                )
            ),
        ],
    ));

    for group in defs.chunk_by(|left, right| left.category == right.category) {
        s.spawn(permission_section_heading(permission_category_label(i18n, &group[0])));
        s.spawn((Node::default(), ClassList::new("network-permission-options")))
            .with_children(|rows| {
                for def in group {
                    let available = custom_permission_is_available(role, current_perms, def);
                    let enabled = permission_is_enabled_for_display(current_perms, def);
                    rows.spawn(perm_toggle_row(
                        permission_label(i18n, def),
                        permission_description(i18n, def),
                        def.bit_offset,
                        enabled && available,
                        available,
                        i18n.clone(),
                    ));
                }
            });
    }
}

/// 单个权限 Toggle 行
fn perm_toggle_row(
    label: String,
    description: String,
    bit_offset: u8,
    checked: bool,
    available: bool,
    i18n: crate::i18n::I18n,
) -> impl Bundle {
    let switch_label = label.clone();
    (
        ClassList::new("network-permission-option"),
        Node::default(),
        Children::spawn(SpawnWith(move |s: &mut ChildSpawner| {
            s.spawn(permission_option_copy(label, description));
            // Switch
            let mut ent = s.spawn(ds::switch_control(switch_label, PermToggleSwitch));
            ent.insert(PermToggleBit(bit_offset));
            if checked {
                ent.insert(Checked);
            }
            if !available {
                ent.insert(InteractionDisabled);
            }
            ent.observe(
                move |_ev: On<ValueChange<bool>>,
                      mut state_q: Query<&mut CustomPermissions>,
                      bit_q: Query<(Entity, &PermToggleBit, Has<Checked>)>,
                      role_q: Query<&SelectedRole>,
                      preview_q: Query<(Entity, &PermissionPreviewContainer)>,
                      children_q: Query<&Children>,
                      mut summary_q: Query<&mut Text, With<CustomToggleSummary>>,
                      mut commands: Commands| {
                    let Ok(mut custom_perms) = state_q.single_mut() else {
                        return;
                    };
                    let normalized = toggle_custom_permission(custom_perms.0, bit_offset, _ev.value);
                    let normalized_bits = normalized.bits();
                    custom_perms.0 = normalized;

                    for (entity, toggle_bit, is_checked) in bit_q.iter() {
                        let should_check = ((normalized_bits >> toggle_bit.0) & 1) == 1;
                        if should_check && !is_checked {
                            commands.entity(entity).insert(Checked);
                        } else if !should_check && is_checked {
                            commands.entity(entity).remove::<Checked>();
                        }
                    }

                    // 更新摘要计数
                    let selected_role = role_q.single().map(|role| role.0).unwrap_or(DeviceRole::Full);
                    let enabled_count = custom_enabled_count(selected_role, normalized);
                    let total = custom_permission_total(selected_role);
                    if let Ok(mut text) = summary_q.single_mut() {
                        *text = Text::new(format_custom_summary(&i18n, enabled_count, total));
                    }

                    update_permission_preview(
                        &mut commands,
                        &preview_q,
                        &children_q,
                        selected_role,
                        UserRelation::Custom,
                        normalized,
                        i18n.clone(),
                    );
                },
            );
        })),
    )
}

fn toggle_custom_permission(perms: Permissions, bit_offset: u8, enabled: bool) -> Permissions {
    let mut bits = perms.bits();
    let permission = Permissions::from_bits_truncate(1u64 << bit_offset);
    // 保留底层独立权限位，以后出现独立产品入口时只需拆分 UI 映射。
    let ui_controlled_permissions = if permission == Permissions::HW_CONTROL {
        Permissions::HW_CONTROL | Permissions::SYS_GROUPING
    } else {
        permission
    };
    if enabled {
        bits |= ui_controlled_permissions.bits();
    } else {
        bits &= !ui_controlled_permissions.bits();
    }
    normalize_custom_permissions(Permissions::from_bits_truncate(bits))
}

fn perm_lib_desc(i18n: &crate::i18n::I18n, perms: Permissions) -> String {
    if perms.contains(Permissions::LIB_STREAM_AUDIO | Permissions::LIB_READ_DETAIL) {
        i18n.t("settings-network-perm-lib-stream")
    } else if perms.contains(Permissions::LIB_READ_META) {
        i18n.t("settings-network-perm-browse-only")
    } else {
        i18n.t("settings-network-perm-none")
    }
}

fn perm_hw_desc(i18n: &crate::i18n::I18n, perms: Permissions) -> String {
    let perms = perms.normalize();
    let can_control_and_group = perms.contains(Permissions::HW_CONTROL | Permissions::SYS_GROUPING);
    if can_control_and_group && perms.contains(Permissions::HW_OCCUPY) {
        i18n.t("settings-network-perm-hw-occupy")
    } else if can_control_and_group {
        i18n.t("settings-network-perm-hw-control")
    } else if perms.contains(Permissions::HW_ENUMERATE) {
        i18n.t("settings-network-perm-browse-only")
    } else {
        i18n.t("settings-network-perm-none")
    }
}

/// 更新权限预览区内容
fn update_permission_preview(
    commands: &mut Commands,
    preview_q: &Query<(Entity, &PermissionPreviewContainer)>,
    children_q: &Query<&Children>,
    role: DeviceRole,
    relation: UserRelation,
    perms: Permissions,
    i18n: crate::i18n::I18n,
) {
    let Ok((preview_entity, _)) = preview_q.single() else {
        return;
    };

    // 删除所有旧子节点
    if let Ok(children) = children_q.get(preview_entity) {
        for child in children.iter() {
            commands.entity(child).despawn();
        }
    }

    // 重新生成预览内容（路由到 Custom/Static 模式）
    commands
        .entity(preview_entity)
        .insert(Children::spawn(SpawnWith(move |s: &mut ChildSpawner| {
            spawn_preview_content(s, role, relation, perms, &i18n);
        })));
}

// ─── Readonly 权限查看弹窗 ──────────────────────────────────────────────────

/// 打开只读权限查看弹窗（展示对方授予我们的权限）
pub(crate) fn on_open_readonly_permission_dialog(
    ev: On<OpenReadonlyPermissionDialog>,
    mut commands: Commands,
    icons: Res<crate::plugin::svg_icon::ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let icons_arc = icons.icons.clone();
    let display_name = ev.display_name.clone();
    let remote_permissions = ev.remote_permissions;
    let basics = ev.basics.clone();
    let initial_tab = readonly_initial_permission_dialog_tab(basics.as_ref());
    let readonly_context = PermissionDialogReadonlyContext { remote_permissions };
    let i18n = i18n.clone();

    let mut title_args = FluentArgs::new();
    title_args.set("name", display_name.clone());
    let dialog_title = i18n.t_args(
        if ev.inbound {
            "settings-network-granted-title"
        } else {
            "settings-network-permission-title"
        },
        &title_args,
    );
    let collaboration = basics.as_ref().is_some_and(|b| b.collaboration);
    let cancel_label = i18n.t("cancel");
    let close_label = i18n.t("close");
    let save_label = i18n.t("settings-network-permission-action-save");

    let description = display_name;
    let default_title = dialog_title.clone();
    ui_widget::spawn_form_dialog(
        &mut commands,
        popup_layer,
        &dialog_title,
        description,
        540.0,
        None,
        // Body
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn((
                Node {
                    display: Display::None,
                    ..default()
                },
                PermissionDialogActiveTab(initial_tab),
            ));

            if basics.is_some() {
                spawn_permission_dialog_tab_buttons(
                    default_title.clone(),
                    basics.as_ref().is_some_and(|b| b.collaboration),
                    body,
                    initial_tab,
                    PermissionDialogContentContext::Readonly(readonly_context.clone()),
                    icons_arc.clone(),
                    i18n.clone(),
                );
            }

            spawn_permission_dialog_scroll_content(
                body,
                initial_tab,
                basics.clone(),
                PermissionDialogContentContext::Readonly(readonly_context.clone()),
                icons_arc.clone(),
                i18n.clone(),
            );
        }),
        // Footer
        SpawnWith(move |footer: &mut ChildSpawner| {
            let dismiss = |label| {
                (
                    ds::labelled_button(label, ds::ButtonKind::Ghost, None),
                    observe(|ev: On<Activate>, mut commands: Commands| {
                        commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                    }),
                )
            };
            footer
                .spawn((PolicyAction(false), Node::default()))
                .with_child(dismiss(close_label));
            if collaboration {
                footer
                    .spawn((
                        PolicyAction(true),
                        Node {
                            display: Display::None,
                            column_gap: Val::Px(8.),
                            ..default()
                        },
                    ))
                    .with_child(dismiss(cancel_label))
                    .with_child((
                        ds::labelled_button(save_label.into(), ds::ButtonKind::Primary, None),
                        observe(
                            |ev: On<Activate>,
                             mut commands: Commands,
                             form: super::super::dialog_form::DialogForm,
                             drafts: Query<&invitation::PolicyDraft>,
                             grants: Query<&invitation::Grant>| {
                                let button = ev.entity;
                                let Some((_, change)) = collaboration_change(button, &form, &drafts, &grants) else {
                                    commands.trigger(ui_widget::RequestDialogClose { entity: button });
                                    return;
                                };
                                commands.entity(button).insert(bevy::ui::InteractionDisabled);
                                commands.trigger(AsyncTask::spawn(async move |ivk| {
                                    let error = ivk
                                        .set_zone_peer_policy(change)
                                        .await
                                        .err()
                                        .map(|_| "settings-network-permission-submit-failed");
                                    let mut queue = CommandQueue::default();
                                    queue.push(move |world: &mut World| {
                                        super::super::dialog_form::finish_submit(world, button, error)
                                    });
                                    Ok(queue)
                                }));
                            },
                        ),
                    ));
            }
        }),
    );
}

fn spawn_readonly_permission_content(
    body: &mut ChildSpawner,
    remote_permissions: Permissions,
    i18n: crate::i18n::I18n,
) {
    let defs = exposed_permission_definitions();
    for group in defs.chunk_by(|left, right| left.category == right.category) {
        body.spawn(permission_section_heading(permission_category_label(&i18n, &group[0])));
        body.spawn((Node::default(), ClassList::new("network-permission-options")))
            .with_children(|rows| {
                for def in group {
                    let granted = permission_is_enabled_for_display(remote_permissions, def);
                    let status_key = if granted {
                        "settings-network-permission-granted"
                    } else {
                        "settings-network-permission-not-granted"
                    };
                    rows.spawn((
                        ClassList::new("network-permission-option"),
                        Node::default(),
                        children![
                            permission_option_copy(permission_label(&i18n, def), permission_description(&i18n, def)),
                            super::remote_card::status_badge(
                                i18n.t(status_key),
                                if granted { tokens::ACCENT } else { tokens::TEXT_MUTED },
                                if granted {
                                    tokens::ACCENT_DIM
                                } else {
                                    tokens::BG_TERTIARY
                                },
                            ),
                        ],
                    ));
                }
            });
    }
}

fn permission_option_copy(label: String, description: String) -> impl Bundle {
    (
        ClassList::new("network-permission-option-copy"),
        Node::default(),
        children![
            (
                Text::new(label),
                ui_widget::ui_text_font(14.0),
                ThemeTextColor(tokens::TEXT_PRIMARY)
            ),
            (
                Text::new(description),
                ui_widget::ui_text_font(13.0),
                ThemeTextColor(tokens::TEXT_MUTED)
            ),
        ],
    )
}

fn custom_enabled_count(role: DeviceRole, perms: Permissions) -> usize {
    let bits = normalize_custom_permissions(perms & role.base_permissions()).bits();
    exposed_permission_definitions()
        .iter()
        .filter(|d| (bits >> d.bit_offset) & 1 == 1)
        .count()
}

fn custom_permission_total(role: DeviceRole) -> usize {
    let base_bits = role.base_permissions().bits();
    exposed_permission_definitions()
        .iter()
        .filter(|definition| base_bits & (1u64 << definition.bit_offset) != 0)
        .count()
}

fn format_custom_summary(i18n: &crate::i18n::I18n, enabled_count: usize, total: usize) -> String {
    let mut args = FluentArgs::new();
    args.set("enabled", enabled_count);
    args.set("total", total);
    i18n.t_args("settings-network-permission-custom-summary", &args)
}

fn permission_category_label(i18n: &crate::i18n::I18n, def: &PermissionDef) -> String {
    let key = if def.key.starts_with("LIB_") {
        "settings-network-permission-category-library"
    } else if def.key == "AUDIO_SOURCE_READ" {
        "nav-resources"
    } else if def.key.starts_with("ZONE_") {
        "settings-network-permission-category-playback"
    } else if def.key.starts_with("HW_") {
        "settings-network-permission-category-hardware"
    } else if def.key.starts_with("SYS_") {
        "settings-network-permission-category-system"
    } else {
        return def.category.to_string();
    };
    i18n.t(key)
}

fn permission_label(i18n: &crate::i18n::I18n, def: &PermissionDef) -> String {
    let Some(key) = permission_definition_key(def.key, true) else {
        return def.label.to_string();
    };
    i18n.t(key)
}

fn permission_description(i18n: &crate::i18n::I18n, def: &PermissionDef) -> String {
    let Some(key) = permission_definition_key(def.key, false) else {
        return def.description.to_string();
    };
    i18n.t(key)
}

fn permission_definition_key(def_key: &str, is_label: bool) -> Option<&'static str> {
    let suffix = if is_label { "label" } else { "desc" };
    Some(match (def_key, suffix) {
        ("LIB_READ_META", "label") => "settings-network-permission-def-lib-read-meta-label",
        ("LIB_READ_META", "desc") => "settings-network-permission-def-lib-read-meta-desc",
        ("LIB_READ_DETAIL", "label") => "settings-network-permission-def-lib-read-detail-label",
        ("LIB_READ_DETAIL", "desc") => "settings-network-permission-def-lib-read-detail-desc",
        ("LIB_STREAM_AUDIO", "label") => "settings-network-permission-def-lib-stream-audio-label",
        ("LIB_STREAM_AUDIO", "desc") => "settings-network-permission-def-lib-stream-audio-desc",
        ("AUDIO_SOURCE_READ", "label") => "settings-network-permission-def-audio-source-read-label",
        ("AUDIO_SOURCE_READ", "desc") => "settings-network-permission-def-audio-source-read-desc",
        ("LIB_WRITE_META", "label") => "settings-network-permission-def-lib-write-meta-label",
        ("LIB_WRITE_META", "desc") => "settings-network-permission-def-lib-write-meta-desc",
        ("LIB_DELETE_FILE", "label") => "settings-network-permission-def-lib-delete-file-label",
        ("LIB_DELETE_FILE", "desc") => "settings-network-permission-def-lib-delete-file-desc",
        ("LIB_READ_PRIVATE", "label") => "settings-network-permission-def-lib-read-private-label",
        ("LIB_READ_PRIVATE", "desc") => "settings-network-permission-def-lib-read-private-desc",
        ("LIB_DOWNLOAD_ORIGINAL", "label") => "settings-network-permission-def-lib-download-original-label",
        ("LIB_DOWNLOAD_ORIGINAL", "desc") => "settings-network-permission-def-lib-download-original-desc",
        ("LIB_DOWNLOAD_TRANSCODED", "label") => "settings-network-permission-def-lib-download-transcoded-label",
        ("LIB_DOWNLOAD_TRANSCODED", "desc") => "settings-network-permission-def-lib-download-transcoded-desc",
        ("ZONE_TRANSPORT", "label") => "settings-network-permission-def-zone-transport-label",
        ("ZONE_TRANSPORT", "desc") => "settings-network-permission-def-zone-transport-desc",
        ("ZONE_VOLUME", "label") => "settings-network-permission-def-zone-volume-label",
        ("ZONE_VOLUME", "desc") => "settings-network-permission-def-zone-volume-desc",
        ("ZONE_SEEK", "label") => "settings-network-permission-def-zone-seek-label",
        ("ZONE_SEEK", "desc") => "settings-network-permission-def-zone-seek-desc",
        ("ZONE_QUEUE_EDIT", "label") => "settings-network-permission-def-zone-queue-edit-label",
        ("ZONE_QUEUE_EDIT", "desc") => "settings-network-permission-def-zone-queue-edit-desc",
        ("HW_ENUMERATE", "label") => "settings-network-permission-def-hw-enumerate-label",
        ("HW_ENUMERATE", "desc") => "settings-network-permission-def-hw-enumerate-desc",
        ("HW_CONTROL", "label") => "settings-network-permission-def-hw-control-label",
        ("HW_CONTROL", "desc") => "settings-network-permission-def-hw-control-desc",
        ("HW_OCCUPY", "label") => "settings-network-permission-def-hw-occupy-label",
        ("HW_OCCUPY", "desc") => "settings-network-permission-def-hw-occupy-desc",
        ("HW_CONFIG_DSP", "label") => "settings-network-permission-def-hw-config-dsp-label",
        ("HW_CONFIG_DSP", "desc") => "settings-network-permission-def-hw-config-dsp-desc",
        ("SYS_GROUPING", "label") => "settings-network-permission-def-sys-grouping-label",
        ("SYS_GROUPING", "desc") => "settings-network-permission-def-sys-grouping-desc",
        ("SYS_MANAGE_PEERS", "label") => "settings-network-permission-def-sys-manage-peers-label",
        ("SYS_MANAGE_PEERS", "desc") => "settings-network-permission-def-sys-manage-peers-desc",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Resource, Default)]
    struct CapturedTasks(Vec<AsyncTask>);

    fn capture_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    // T2/default: exercise the real button observer, Invoke boundary and UI completion
    // together. A direct helper call misses incorrect event targets and duplicate clicks.
    #[tokio::test]
    async fn address_delete_click_applies_result_and_blocks_duplicate_submission() {
        check_address_delete(false).await;
    }

    #[tokio::test]
    async fn address_delete_failure_preserves_row_and_allows_retry() {
        check_address_delete(true).await;
    }

    async fn check_address_delete(fail: bool) {
        use crate::{invoke_sender::InvokeSender, plugin::svg_icon::Icons};
        use lianyin_share::structs::invoke::Ivk;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_asset::<bevy_resvg::prelude::SvgAsset>();
        app.init_resource::<CapturedTasks>().add_observer(capture_task);
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        let data = basics();
        let content = app
            .world_mut()
            .spawn(PermissionDialogBasicsState(Some(data.clone())))
            .id();
        let row = app
            .world_mut()
            .spawn(direct_address_row(
                data.endpoint_id.clone(),
                data.direct_addresses[0].clone(),
                icons.clone(),
                crate::i18n::build_i18n("en"),
            ))
            .id();
        app.world_mut().entity_mut(content).add_child(row);
        let mut button = app
            .world()
            .get::<Children>(row)
            .unwrap()
            .iter()
            .find(|child| app.world().get::<Button>(*child).is_some())
            .unwrap();
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<CapturedTasks>().0.len(),
            1,
            "pending deletion must not submit twice"
        );
        if !fail {
            // Switching tabs recreates the row while its original request is pending.
            app.world_mut().entity_mut(row).despawn();
            let replacement = app
                .world_mut()
                .spawn(direct_address_row(
                    data.endpoint_id,
                    data.direct_addresses[0].clone(),
                    icons,
                    crate::i18n::build_i18n("en"),
                ))
                .id();
            app.world_mut().entity_mut(content).add_child(replacement);
            button = app
                .world()
                .get::<Children>(replacement)
                .unwrap()
                .iter()
                .find(|child| app.world().get::<Button>(*child).is_some())
                .unwrap();
            app.world_mut().trigger(Activate { entity: button });
            app.world_mut().flush();
            assert_eq!(app.world().resource::<CapturedTasks>().0.len(), 1);
        }
        let mut task = app.world_mut().resource_mut::<CapturedTasks>().0.pop().unwrap();
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
        let invocation = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        match ivk_rx.recv().await.unwrap() {
            Ivk::RemoveDirectAddress(reply, params) => {
                assert_eq!(params.host, "192.168.1.5");
                reply
                    .send(if fail {
                        Err(anyhow::anyhow!("synthetic deletion failure"))
                    } else {
                        Ok(())
                    })
                    .unwrap();
            }
            _ => panic!("expected address deletion"),
        }
        invocation.await.unwrap().unwrap().apply(app.world_mut());
        if fail {
            assert!(app.world().get_entity(button).is_ok());
            assert!(app.world().get::<InteractionDisabled>(button).is_none());
            assert_eq!(
                app.world()
                    .get::<PermissionDialogBasicsState>(content)
                    .unwrap()
                    .0
                    .as_ref()
                    .unwrap()
                    .direct_addresses
                    .len(),
                1
            );
            app.world_mut().trigger(Activate { entity: button });
            app.world_mut().flush();
            assert_eq!(app.world().resource::<CapturedTasks>().0.len(), 1);
            return;
        }
        assert!(app.world().get_entity(button).is_err());
        assert!(
            app.world()
                .get::<PermissionDialogBasicsState>(content)
                .unwrap()
                .0
                .as_ref()
                .unwrap()
                .direct_addresses
                .is_empty()
        );
    }

    #[test]
    fn direct_address_rows_offer_icon_only_delete_for_manual_and_automatic_addresses() {
        use crate::plugin::svg_icon::Icons;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.init_asset::<bevy_resvg::prelude::SvgAsset>();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        for manual in [false, true] {
            let row = app
                .world_mut()
                .spawn(direct_address_row(
                    "peer-a".into(),
                    DirectAddress {
                        host: "192.0.2.1".into(),
                        port: 12121,
                        manual,
                        last_observed_at: None,
                    },
                    icons.clone(),
                    crate::i18n::build_i18n("en"),
                ))
                .id();
            let children = app.world().get::<Children>(row).unwrap();
            let buttons: Vec<_> = children
                .iter()
                .filter(|child| app.world().get::<Button>(*child).is_some())
                .collect();
            assert_eq!(buttons.len(), 1);
            let content = app.world().get::<Children>(buttons[0]).unwrap();
            assert_eq!(content.len(), 1);
            assert!(content.iter().all(|child| app.world().get::<Text>(child).is_none()));
            assert!(
                content
                    .iter()
                    .any(|child| { app.world().get::<bevy_resvg::raster::component::UiSvg>(child).is_some() })
            );
        }
    }

    #[test]
    fn access_request_business_outcomes_map_to_warning_without_error_channel() {
        assert_eq!(send_access_request_warning_key(SendAccessRequestReturn::Admitted), None);
        assert_eq!(
            send_access_request_warning_key(SendAccessRequestReturn::RateLimited),
            Some("settings-network-access-request-rate-limited")
        );
        assert!(send_access_request_warning_key(SendAccessRequestReturn::Busy).is_some());
        assert!(send_access_request_warning_key(SendAccessRequestReturn::Conflict).is_some());
        assert!(send_access_request_warning_key(SendAccessRequestReturn::Forbidden).is_some());
    }
    use lianyin_share::structs::identity::{DeviceType, DirectAddress};

    fn basics() -> PermissionDialogDeviceBasics {
        PermissionDialogDeviceBasics {
            collaboration: true,
            endpoint_id: "peer-a".to_string(),
            display_name: "Peer A".to_string(),
            device_type: DeviceType::Desktop,
            is_reachable: true,
            direct_addresses: vec![DirectAddress {
                host: "192.168.1.5".to_string(),
                port: 12121,
                manual: true,
                last_observed_at: None,
            }],
        }
    }

    #[test]
    fn deleting_addresses_keeps_dialog_and_updates_tab_state() {
        let mut world = World::new();
        let mut data = basics();
        data.direct_addresses.push(DirectAddress {
            host: "192.0.2.2".into(),
            port: 12121,
            manual: false,
            last_observed_at: None,
        });
        let content = world.spawn(PermissionDialogBasicsState(Some(data))).id();
        let first = world.spawn_empty().id();
        let last = world.spawn_empty().id();
        world.entity_mut(content).add_children(&[first, last]);
        apply_direct_address_removal(&mut world, content, first, "192.168.1.5", 12121, "No addresses".into());
        assert!(world.get_entity(content).is_ok());
        assert!(world.get_entity(first).is_err());
        assert_eq!(
            world
                .get::<PermissionDialogBasicsState>(content)
                .unwrap()
                .0
                .as_ref()
                .unwrap()
                .direct_addresses
                .len(),
            1
        );
        // Switching tabs recreates rows while the removal request is in flight.
        world.entity_mut(last).despawn();
        let recreated = world
            .spawn(DirectAddressRow {
                host: "192.0.2.2".into(),
                port: 12121,
            })
            .id();
        world.entity_mut(content).add_child(recreated);
        apply_direct_address_removal(&mut world, content, last, "192.0.2.2", 12121, "No addresses".into());
        assert!(
            world
                .get::<PermissionDialogBasicsState>(content)
                .unwrap()
                .0
                .as_ref()
                .unwrap()
                .direct_addresses
                .is_empty()
        );
        let child = world.get::<Children>(recreated).unwrap()[0];
        assert_eq!(world.get::<Text>(child).unwrap().0, "No addresses");
    }

    #[test]
    fn send_access_request_dialog_starts_on_permissions_tab() {
        assert_eq!(
            initial_permission_dialog_tab(PermissionDialogSubmitMode::SendAccessRequest, Some(&basics())),
            PermissionDialogTab::Permissions
        );
    }

    #[test]
    fn update_permissions_dialog_starts_on_basics_tab() {
        assert_eq!(
            initial_permission_dialog_tab(PermissionDialogSubmitMode::UpdatePermissions, Some(&basics())),
            PermissionDialogTab::Basics
        );
    }

    #[test]
    fn approve_access_request_dialog_starts_on_permissions_tab() {
        assert_eq!(
            initial_permission_dialog_tab(PermissionDialogSubmitMode::ApproveAccessRequest, Some(&basics())),
            PermissionDialogTab::Permissions
        );
    }

    #[test]
    fn permission_dialog_copy_keys_follow_submit_mode() {
        assert_eq!(
            permission_dialog_title_key(PermissionDialogSubmitMode::SendAccessRequest),
            "settings-network-permission-request-title"
        );
        assert_eq!(
            permission_dialog_description_key(PermissionDialogSubmitMode::SendAccessRequest),
            "settings-network-permission-request-desc"
        );
        assert_eq!(
            permission_dialog_role_label_key(PermissionDialogSubmitMode::SendAccessRequest),
            "settings-network-permission-requested-role"
        );
        assert_eq!(
            permission_dialog_primary_action_key(PermissionDialogSubmitMode::SendAccessRequest),
            "settings-network-permission-action-send"
        );

        assert_eq!(
            permission_dialog_title_key(PermissionDialogSubmitMode::ApproveAccessRequest),
            "settings-network-permission-approve-title"
        );
        assert_eq!(
            permission_dialog_description_key(PermissionDialogSubmitMode::ApproveAccessRequest),
            "settings-network-permission-approve-desc"
        );
        assert_eq!(
            permission_dialog_role_label_key(PermissionDialogSubmitMode::ApproveAccessRequest),
            "settings-network-permission-local-role"
        );
        assert_eq!(
            permission_dialog_primary_action_key(PermissionDialogSubmitMode::ApproveAccessRequest),
            "settings-network-permission-action-approve"
        );

        assert_eq!(
            permission_dialog_title_key(PermissionDialogSubmitMode::UpdatePermissions),
            "settings-network-permission-title"
        );
        assert_eq!(
            permission_dialog_description_key(PermissionDialogSubmitMode::UpdatePermissions),
            "settings-network-permission-desc"
        );
        assert_eq!(
            permission_dialog_role_label_key(PermissionDialogSubmitMode::UpdatePermissions),
            "settings-network-permission-local-role"
        );
        assert_eq!(
            permission_dialog_primary_action_key(PermissionDialogSubmitMode::UpdatePermissions),
            "settings-network-permission-action-save"
        );
    }

    #[test]
    fn readonly_dialog_does_not_allow_permission_editing() {
        assert_eq!(
            readonly_initial_permission_dialog_tab(None),
            PermissionDialogTab::Permissions
        );
        assert_eq!(
            readonly_initial_permission_dialog_tab(Some(&basics())),
            PermissionDialogTab::Basics
        );
        assert!(!readonly_dialog_allows_permission_editing());
    }

    #[test]
    fn custom_enabled_count_is_clipped_by_selected_role() {
        let full_count = custom_enabled_count(DeviceRole::Full, Permissions::all());
        let library_count = custom_enabled_count(DeviceRole::Library, Permissions::all());
        let player_count = custom_enabled_count(DeviceRole::Player, Permissions::all());

        assert_eq!(full_count, 8);
        assert_eq!(library_count, 5);
        assert_eq!(player_count, 3);
    }

    #[test]
    fn request_dialog_hides_custom_relation() {
        assert!(!permission_dialog_shows_custom_relation(
            PermissionDialogSubmitMode::SendAccessRequest
        ));
        assert!(permission_dialog_shows_custom_relation(
            PermissionDialogSubmitMode::ApproveAccessRequest
        ));
        assert!(permission_dialog_shows_custom_relation(
            PermissionDialogSubmitMode::UpdatePermissions
        ));
    }

    #[test]
    fn permission_dialog_exposes_combined_control_capability_once() {
        let keys: Vec<_> = exposed_permission_definitions()
            .into_iter()
            .map(|definition| definition.key)
            .collect();

        assert_eq!(
            keys,
            [
                "LIB_READ_META",
                "LIB_READ_DETAIL",
                "LIB_STREAM_AUDIO",
                "LIB_DOWNLOAD_ORIGINAL",
                "AUDIO_SOURCE_READ",
                "HW_ENUMERATE",
                "HW_CONTROL",
                "HW_OCCUPY",
            ]
        );
    }

    #[test]
    fn custom_permissions_keep_only_visible_capabilities_and_grouping_backing_bit() {
        let expected = Permissions::LIB_READ_META
            | Permissions::LIB_READ_DETAIL
            | Permissions::LIB_STREAM_AUDIO
            | Permissions::LIB_DOWNLOAD_ORIGINAL
            | Permissions::AUDIO_SOURCE_READ
            | Permissions::HW_ENUMERATE
            | Permissions::HW_CONTROL
            | Permissions::HW_OCCUPY
            | Permissions::SYS_GROUPING;

        assert_eq!(normalize_custom_permissions(Permissions::all()), expected);
    }

    #[test]
    fn toggle_custom_permission_uses_event_value() {
        let toggled_on = toggle_custom_permission(Permissions::empty(), 0, true);
        assert_eq!(toggled_on.bits() & 1, 1);

        let toggled_off = toggle_custom_permission(toggled_on, 0, false);
        assert_eq!(toggled_off.bits() & 1, 0);
    }

    #[test]
    fn hardware_control_ui_toggle_updates_grouping_permission_together() {
        let control_definition = PermissionManager::get_definitions()
            .into_iter()
            .find(|definition| definition.key == "HW_CONTROL")
            .unwrap();
        let toggled_on = toggle_custom_permission(Permissions::HW_ENUMERATE, control_definition.bit_offset, true);
        assert!(toggled_on.contains(Permissions::HW_CONTROL | Permissions::SYS_GROUPING));
        assert!(permission_is_enabled_for_display(toggled_on, &control_definition));
        assert!(!permission_is_enabled_for_display(
            Permissions::HW_ENUMERATE | Permissions::HW_CONTROL,
            &control_definition
        ));

        let toggled_off = toggle_custom_permission(toggled_on, control_definition.bit_offset, false);
        assert!(!toggled_off.intersects(Permissions::HW_CONTROL | Permissions::SYS_GROUPING));
    }
}
