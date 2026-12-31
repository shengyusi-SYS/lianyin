//! 权限配置弹窗 — 角色和关系选择、预览、保存

use crate::plugin::AsyncTask;
use crate::plugin::svg_icon::SvgIconsArc;
use bevy::{
    ecs::{spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, Button, ValueChange, observe},
};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    identity::DirectAddress,
    invoke::{
        ApproveAccessRequestInvoke, InvokeSenderTrait, RemoveDirectAddressInvoke, SendAccessRequestInvoke,
        SendAccessRequestReturn,
    },
    permission::{Permissions, UserRelation},
};
use ui_widget::controls::toast::ShowToast;
use ui_widget::{ThemeTextColor, design_system as ds, tokens};

use crate::ui::popup::PopupLayer;

use super::{
    OpenAddDirectDialog, OpenPermissionDialog, OpenReadonlyPermissionDialog, PermissionDialogDeviceBasics,
    PermissionDialogSubmitMode, PermissionDialogTab, network_device_type_label,
};
use crate::ui::widget::zone_members::invitation;
mod editor;
use editor::PermissionDraft;

fn permission_dialog_shows_custom_relation(submit_mode: PermissionDialogSubmitMode) -> bool {
    submit_mode != PermissionDialogSubmitMode::SendAccessRequest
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

fn collaboration_change(
    button: Entity,
    form: &ui_widget::DialogForm,
    drafts: &Query<&invitation::PolicyDraft>,
    grants: &Query<&invitation::Grant>,
) -> Option<(Entity, lianyin_share::structs::invoke::SetZonePeerPolicyInvoke)> {
    let root = form.field(button, |id| drafts.contains(*id))?;
    let draft = drafts.get(root).ok()?;
    invitation::changed_policy(draft, grants.get(draft.editor).ok()?).map(|change| (root, change))
}

#[derive(Clone, Copy)]
enum PermissionDialogContentContext {
    Edit {
        form: Entity,
        submit_mode: PermissionDialogSubmitMode,
    },
    Readonly(Permissions),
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
            PermissionDialogContentContext::Edit { form, submit_mode } => {
                editor::spawn_editor(body, form, submit_mode, icons, &i18n);
            }
            PermissionDialogContentContext::Readonly(permissions) => {
                editor::spawn_readonly(body, permissions, &i18n);
            }
        },
    }
}

#[derive(Component)]
#[require(PendingAddressRemovals)]
struct PermissionDialogBasicsState(Option<PermissionDialogDeviceBasics>);

#[derive(Component, Default)]
struct PendingAddressRemovals(std::collections::HashSet<(String, u16)>);

fn spawn_permission_dialog_body(
    body: &mut ChildSpawner,
    default_title: String,
    tab: PermissionDialogTab,
    basics: Option<PermissionDialogDeviceBasics>,
    context: PermissionDialogContentContext,
    icons: SvgIconsArc,
    i18n: crate::i18n::I18n,
) {
    let parent = body.target_entity();
    let world = body.world_mut();
    let bar = basics
        .as_ref()
        .and_then(|device| spawn_permission_dialog_tab_buttons(world, parent, tab, device.collaboration, &i18n));
    let frame = world
        .spawn((
            ChildOf(parent),
            ui_widget::scroll_viewport_frame(),
            ClassList::new("network-permission-frame"),
        ))
        .id();
    let viewport = world
        .spawn((
            ChildOf(frame),
            PermissionDialogBasicsState(basics),
            ClassList::new("network-permission-scroll"),
            Node {
                flex_direction: FlexDirection::Column,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::Percent(0.0),
                overflow: Overflow {
                    y: OverflowAxis::Scroll,
                    ..default()
                },
                ..default()
            },
            ui_widget::EnhancedScroll,
            ScrollPosition(Vec2::ZERO),
        ))
        .id();
    world.spawn((ChildOf(frame), ui_widget::scrollbar(viewport)));

    let collaboration_title = i18n.t("zone-collaboration");
    let mount = move |world: &mut World, focus, tab| {
        let (section, created) = ui_widget::show_retained_section(world, viewport, tab, focus);
        if created {
            let basics = world
                .get::<PermissionDialogBasicsState>(viewport)
                .and_then(|state| state.0.clone());
            world.get_mut::<Node>(section).unwrap().row_gap = Val::Px(12.0);
            world.entity_mut(section).with_children(|content| {
                spawn_permission_dialog_content(content, tab, basics, context, icons.clone(), i18n.clone());
            });
        }
    };
    mount(world, viewport, tab);
    let Some(bar) = bar else { return };
    world.entity_mut(bar).observe(
        move |event: On<ui_widget::TabChanged>,
              mut commands: Commands,
              form: ui_widget::DialogForm,
              labels: Query<&ClassList, With<Text>>| {
            let title = form.field(bar, |id| {
                labels.get(*id).is_ok_and(|class| class.contains("ly-dialog-title"))
            });
            let index = event.index;
            let mount = mount.clone();
            let default_title = default_title.clone();
            let collaboration_title = collaboration_title.clone();
            commands.queue(move |world: &mut World| {
                let Some(selected) = ui_widget::tab_button(world, bar, index) else {
                    return;
                };
                let Some(&tab) = world.get::<PermissionDialogTab>(selected) else {
                    return;
                };
                if world.get_entity(viewport).is_err() {
                    return;
                }
                if let Some(title) = title {
                    let label = if tab == PermissionDialogTab::Collaboration {
                        collaboration_title
                    } else {
                        default_title
                    };
                    if let Some(mut text) = world.get_mut::<Text>(title) {
                        text.set_if_neq(Text::new(label));
                    }
                }
                crate::ui::catalog_refresh::reset_scroll_viewport(world, viewport);
                mount(world, selected, tab);
            });
        },
    );
}

#[derive(Component)]
struct PolicySave(Entity);

fn sync_policy_actions(
    event: On<invitation::PolicyEdited>,
    form: ui_widget::DialogForm,
    drafts: Query<&invitation::PolicyDraft>,
    grants: Query<&invitation::Grant>,
    actions: Query<&PolicySave>,
    nodes: Query<&Node>,
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
) {
    let Some(dismiss) = form.field(event.entity, |id| actions.contains(*id)) else {
        return;
    };
    let Ok(&PolicySave(save)) = actions.get(dismiss) else {
        return;
    };
    let Ok(draft) = drafts.get(event.entity) else { return };
    let Ok(grant) = grants.get(draft.editor) else { return };
    let edited = invitation::changed_policy(draft, grant).is_some();
    if nodes
        .get(save)
        .is_ok_and(|node| (node.display != Display::None) == edited)
    {
        return;
    }
    let label = i18n.t(if edited { "cancel" } else { "close" });
    commands.queue(move |world: &mut World| {
        ds::set_button_caption(world, dismiss, label);
        ui_widget::focus::set_flex(world, save, edited, dismiss);
    });
}

fn spawn_permission_dialog_tab_buttons(
    world: &mut World,
    parent: Entity,
    active_tab: PermissionDialogTab,
    collaboration: bool,
    i18n: &crate::i18n::I18n,
) -> Option<Entity> {
    let mut bar = world
        .spawn_scene(ds::tabs(
            i18n.t("permission-dialog-tab-permissions"),
            active_tab as usize,
            (),
        ))
        .ok()?;
    bar.insert(ChildOf(parent));
    let bar = bar.id();
    for (tab, label_key) in [
        (PermissionDialogTab::Basics, "permission-dialog-tab-basics"),
        (PermissionDialogTab::Permissions, "permission-dialog-tab-permissions"),
        (PermissionDialogTab::Collaboration, "zone-collaboration"),
    ] {
        if tab == PermissionDialogTab::Collaboration && !collaboration {
            continue;
        }
        let label = i18n.t(label_key);
        if let Ok(mut header) = world.spawn_scene(ds::tab(tab as usize, label, ())) {
            header.insert((ChildOf(bar), tab));
        }
    }
    Some(bar)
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
            permission_basics_row(
                s,
                i18n.t("permission-dialog-basics-device-type"),
                network_device_type_label(&i18n, basics.device_type),
            );
            permission_basics_row(s, i18n.t("permission-dialog-basics-status"), i18n.t(status_key));
            permission_basics_row(
                s,
                i18n.t("permission-dialog-basics-endpoint"),
                shorten_endpoint_id(&basics.endpoint_id),
            );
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

fn permission_option_copy(label: String, description: String) -> impl Bundle {
    use crate::ui::widget::setting_row::{settings_row_copy, settings_row_description, settings_row_title};
    settings_row_copy(settings_row_title(label), settings_row_description(description))
}

fn permission_basics_row(body: &mut ChildSpawner, label: String, value: String) -> Entity {
    let row = body
        .spawn((ClassList::new("network-permission-fact"), Node::default()))
        .with_child((
            Text::new(label),
            ui_widget::ui_text_font(13.0),
            ThemeTextColor(tokens::TEXT_MUTED),
        ))
        .id();
    body.world_mut()
        .spawn((
            ChildOf(row),
            Text::new(value),
            ui_widget::ui_text_font(14.0).with_font_weight(bevy::text::FontWeight::MEDIUM),
            ThemeTextColor(tokens::TEXT_PRIMARY),
        ))
        .id()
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
                    ds::icon_button_bundle(i18n.t("delete"), icons.trash_2(), ds::ButtonKind::Destructive),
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

    let initial = PermissionDraft::new(&ev);
    let request_id = ev.request_id;
    let submit_mode = ev.submit_mode;
    let basics = ev.basics.clone();
    let initial_tab = initial_permission_dialog_tab(submit_mode, basics.as_ref());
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
        (i18n.t("close"), icons_arc.x()),
        // Body
        SpawnWith(move |body: &mut ChildSpawner| {
            let form = body.target_entity();
            body.world_mut().entity_mut(form).insert(initial);
            spawn_permission_dialog_body(
                body,
                default_title,
                initial_tab,
                basics,
                PermissionDialogContentContext::Edit { form, submit_mode },
                icons_for_body,
                i18n,
            );
        }),
        // Footer
        SpawnWith(move |footer: &mut ChildSpawner| {
            // 取消
            footer.spawn((
                ds::labelled_button(cancel_label, ds::ButtonKind::Ghost, None),
                observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ));
            // 保存 — 从状态实体读取实际选择
            footer.spawn((
                ds::labelled_button(save_label, ds::ButtonKind::Primary, None),
                observe(
                    move |ev: On<Activate>,
                          mut commands: Commands,
                          form: ui_widget::DialogForm,
                          headers: Query<&PermissionDialogTab>,
                          drafts: Query<&invitation::PolicyDraft>,
                          grants: Query<&invitation::Grant>,
                          state_q: Query<&PermissionDraft>| {
                        let button = ev.entity;
                        let Some(state) = form.field(button, |id| state_q.contains(*id)) else {
                            return;
                        };
                        let Ok(&draft) = state_q.get(state) else {
                            return;
                        };
                        let selected_role = draft.role;
                        let selected_relation = draft.relation;
                        let perms = draft.permissions();
                        let eid = endpoint_id.clone();
                        let policy = collaboration_change(button, &form, &drafts, &grants);
                        let permission_header = form.field(button, |id| {
                            headers
                                .get(*id)
                                .is_ok_and(|header| *header == PermissionDialogTab::Permissions)
                        });
                        let only_policy = policy.is_some()
                            && matches!(submit_mode, PermissionDialogSubmitMode::UpdatePermissions)
                            && draft.same_grant(initial);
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

fn permission_section_heading(title: String) -> impl Bundle {
    (
        Text::new(title),
        ui_widget::ui_text_font(13.0).with_font_weight(bevy::text::FontWeight::SEMIBOLD),
        ThemeTextColor(tokens::TEXT_PRIMARY),
    )
}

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
            spawn_permission_dialog_body(
                body,
                default_title,
                initial_tab,
                basics,
                PermissionDialogContentContext::Readonly(remote_permissions),
                icons_arc,
                i18n,
            );
        }),
        // Footer
        SpawnWith(move |footer: &mut ChildSpawner| {
            let dismiss = footer
                .spawn((
                    ds::labelled_button(close_label, ds::ButtonKind::Ghost, None),
                    observe(|ev: On<Activate>, mut commands: Commands| {
                        commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                    }),
                ))
                .id();
            if collaboration {
                let save = footer
                    .spawn((
                        ds::labelled_button(save_label, ds::ButtonKind::Primary, None),
                        observe(
                            |ev: On<Activate>,
                             mut commands: Commands,
                             form: ui_widget::DialogForm,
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
                    ))
                    .id();
                footer.world_mut().entity_mut(dismiss).insert(PolicySave(save));
                ui_widget::focus::set_flex(footer.world_mut(), save, false, dismiss);
            }
        }),
    );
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
    fn readonly_dialog_starts_with_basics_when_available() {
        assert_eq!(
            readonly_initial_permission_dialog_tab(None),
            PermissionDialogTab::Permissions
        );
        assert_eq!(
            readonly_initial_permission_dialog_tab(Some(&basics())),
            PermissionDialogTab::Basics
        );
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
}
