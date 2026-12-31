//! Shared initial grant editor for invitations, applications and per-peer defaults.
use super::*;
use crate::ui::widget::setting_row::{
    mount_settings_row, settings_row_with_initial_switch, settings_row_with_real_select,
};
use ui_widget::{SelectChanged, SelectOption, SelectProps, design_system as ds, focus};

pub(super) const ACTIONS: [(Permissions, &str); 5] = [
    (Permissions::ZONE_TRANSPORT, "zone-clients-transport"),
    (Permissions::ZONE_VOLUME, "zone-clients-volume"),
    (Permissions::ZONE_SEEK, "zone-clients-seek"),
    (Permissions::ZONE_QUEUE_EDIT, "zone-clients-queue-edit"),
    (Permissions::ZONE_OVERLAY, "zone-clients-overlay"),
];
const PRESETS: [&str; 4] = [
    "zone-clients-view-only",
    "zone-grant-play",
    "zone-grant-edit",
    "zone-grant-custom",
];

fn playback() -> Permissions {
    Permissions::ZONE_TRANSPORT | Permissions::ZONE_SEEK | Permissions::ZONE_VOLUME
}

fn preset(bits: Permissions) -> usize {
    if bits.is_empty() {
        0
    } else if bits == playback() {
        1
    } else if bits == ZoneCapabilities::CONTROL_AND_EDIT.permissions() {
        2
    } else {
        3
    }
}

pub(super) fn permission_name(value: ZoneCapabilities, i18n: &I18n) -> String {
    let index = preset(value.permissions());
    if index != 3 {
        return i18n.t(PRESETS[index]);
    }
    ACTIONS
        .iter()
        .filter(|(bit, _)| value.allows(*bit))
        .map(|(_, key)| i18n.t(key))
        .collect::<Vec<_>>()
        .join(if i18n.locale().starts_with("zh") { "、" } else { ", " })
}

#[derive(Component)]
pub(crate) struct Grant(pub(super) Permissions);

fn options(world: &World, labels: impl Iterator<Item = String>, selected: usize) -> SelectProps {
    SelectProps {
        chevron: world
            .get_resource::<ResSvgIcons>()
            .map(|icons| icons.icons.chevron_down().0),
        options: labels
            .enumerate()
            .map(|(index, label)| SelectOption::new(index.to_string(), label))
            .collect(),
        selected: Some(selected.to_string()),
        ..default()
    }
}

pub(super) fn grant_editor(world: &mut World, root: Entity, value: ZoneCapabilities, i18n: &I18n) {
    let bits = value.permissions();
    let initial = preset(bits);
    let props = options(world, PRESETS.iter().map(|key| i18n.t(key)), initial);
    let custom = world
        .spawn((
            focus::flex_node(column(), initial == 3),
            bevy_flair::prelude::ClassList::new("zone-custom-actions"),
        ))
        .id();
    world
        .entity_mut(root)
        .insert(Grant(bits))
        .with_child(settings_row_with_real_select(
            i18n.t("zone-grant-initial"),
            "",
            props,
            observe(move |ev: On<SelectChanged>, mut commands: Commands| {
                let next = match ev.value.as_str() {
                    "0" => Some(Permissions::empty()),
                    "1" => Some(playback()),
                    "2" => Some(ZoneCapabilities::CONTROL_AND_EDIT.permissions()),
                    "3" => None,
                    _ => return,
                };
                let selector = ev.source;
                commands.queue(move |world: &mut World| {
                    let Some(mut grant) = world.get_mut::<Grant>(root) else {
                        return;
                    };
                    let bits = grant.0;
                    if let Some(next) = next {
                        if next != bits {
                            grant.0 = next;
                            world.trigger(PolicyEdited { entity: root });
                        }
                        focus::set_flex(world, custom, false, selector);
                    } else {
                        custom_switches(world, root, custom, bits);
                        focus::set_flex(world, custom, true, selector);
                    }
                });
            }),
            true,
        ))
        .add_child(custom);
    if initial == 3 {
        custom_switches(world, root, custom, bits);
    }
}

#[derive(Component, Clone, Copy)]
struct GrantToggles([Entity; ACTIONS.len()]);

fn custom_switches(world: &mut World, root: Entity, custom: Entity, bits: Permissions) {
    let controls = if let Some(&GrantToggles(controls)) = world.get::<GrantToggles>(custom) {
        controls
    } else {
        let controls = ACTIONS.map(|(bit, key)| {
            let label = world.resource::<I18n>().t(key);
            let control = ds::switch_control(
                label.clone(),
                (
                    observe(bevy::ui_widgets::checkbox_self_update),
                    observe(
                        move |ev: On<ValueChange<bool>>, mut grants: Query<&mut Grant>, mut commands: Commands| {
                            if let Ok(mut grant) = grants.get_mut(root)
                                && grant.0.contains(bit) != ev.value
                            {
                                grant.0.set(bit, ev.value);
                                commands.trigger(PolicyEdited { entity: root });
                            }
                        },
                    ),
                ),
            );
            mount_settings_row(world, custom, label, "", control)
        });
        world.entity_mut(custom).insert(GrantToggles(controls));
        controls
    };
    for (id, (flag, _)) in controls.into_iter().zip(ACTIONS) {
        ds::set_checked(world, id, bits.contains(flag));
    }
}

fn failure(world: &mut World, error: anyhow::Error) {
    warn!(%error,"Zone collaboration failed");
    world.trigger(crate::ui::ui_event::WarningEvent {
        i18n_key: zone_access_warning_key(&error)
            .unwrap_or("zone-clients-operation-failed")
            .into(),
        args: HashMap::new(),
    });
}

#[derive(Component)]
pub(crate) struct PolicyDraft {
    pub editor: Entity,
    peer: EndpointId,
    pub saved: ZonePeerPolicy,
    draft: ZonePeerPolicy,
}

pub(crate) fn changed_policy(draft: &PolicyDraft, grant: &Grant) -> Option<SetZonePeerPolicyInvoke> {
    let mut policy = draft.draft;
    if policy.auto_approve {
        policy.initial_capabilities = ZoneCapabilities::try_from(grant.0).ok()?;
    }
    (policy != draft.saved).then_some(SetZonePeerPolicyInvoke {
        endpoint_id: draft.peer,
        policy,
    })
}

#[derive(EntityEvent)]
#[entity_event(propagate, auto_propagate)]
pub(crate) struct PolicyEdited {
    pub entity: Entity,
}

pub(crate) fn policy_tab(body: &mut ChildSpawner, peer: EndpointId) -> Entity {
    let root = body
        .spawn((column(), bevy_flair::prelude::ClassList::new("zone-policy")))
        .id();
    let world = body.world_mut();
    let i18n = world.resource::<I18n>().clone();
    world
        .entity_mut(root)
        .with_child(caption(i18n.t("zone-clients-loading")));
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let policy = ivk.get_zone_peer_policy(peer).await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if !world.entities().contains(root) {
                return;
            }
            world.entity_mut(root).despawn_children();
            let policy = match policy {
                Ok(policy) => policy,
                Err(error) => {
                    world
                        .entity_mut(root)
                        .with_child(caption(i18n.t("zone-clients-operation-failed")));
                    failure(world, error);
                    return;
                }
            };
            let editor = world.spawn(focus::flex_node(column(), policy.auto_approve)).id();
            world.entity_mut(root).insert(PolicyDraft {
                editor,
                peer,
                saved: policy,
                draft: policy,
            });
            for (approve, key, checked) in [
                (false, "zone-auto-accept", policy.auto_accept),
                (true, "zone-auto-approve", policy.auto_approve),
            ] {
                world.entity_mut(root).with_child(settings_row_with_initial_switch(
                    i18n.t(key),
                    String::new(),
                    checked,
                    (
                        observe(bevy::ui_widgets::checkbox_self_update),
                        observe(
                            move |ev: On<ValueChange<bool>>,
                                  mut drafts: Query<&mut PolicyDraft>,
                                  mut commands: Commands,
                                  nodes: Query<&Node>| {
                                let Ok(mut draft) = drafts.get_mut(root) else { return };
                                if approve {
                                    draft.draft.auto_approve = ev.value;
                                    if let Ok(node) = nodes.get(editor) {
                                        focus::sync_flex(&mut commands, editor, node, ev.value, ev.source);
                                    }
                                } else {
                                    draft.draft.auto_accept = ev.value;
                                }
                                commands.trigger(PolicyEdited { entity: root });
                            },
                        ),
                    ),
                ));
            }
            world.entity_mut(root).add_child(editor);
            grant_editor(world, editor, policy.initial_capabilities, &i18n);
        });
        Ok(queue)
    }));
    root
}

fn column() -> Node {
    Node {
        flex_direction: FlexDirection::Column,
        width: Val::Percent(100.),
        min_width: Val::Px(0.),
        ..default()
    }
}

#[derive(Clone)]
pub(crate) enum InviteFrom {
    Device(EndpointId, String),
    Zone(ZoneTarget, String),
}

#[derive(Clone)]
struct Choice {
    label: String,
    target: ZoneTarget,
    peer: EndpointId,
}

pub(crate) fn open(commands: &mut Commands, source: Entity, from: InviteFrom) {
    commands.queue(move |world: &mut World| {
        let Ok(layer) = world.query_filtered::<Entity, With<PopupLayer>>().single(world) else {
            return;
        };
        let context = dialog_surface::context(world, layer, Some(source));
        let i18n = world.resource::<I18n>().clone();
        let (key, name) = match &from {
            InviteFrom::Device(_, name) | InviteFrom::Zone(_, name) => ("zone-invite", name.clone()),
        };
        let Some(shell) = dialog_surface::spawn(world, context, i18n.t(key), name, "zone-invite") else {
            return;
        };
        let picker = Picker {
            body: shell.body,
            footer: shell.footer,
            source,
        };
        world.entity_mut(shell.footer).with_child((
            ds::labelled_button(i18n.t("cancel").into(), ds::ButtonKind::Ghost, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.trigger(ui_widget::RequestDialogClose { entity: shell.root })
            }),
        ));
        picker.load(world, from);
    });
}

pub(super) fn peer_name(world: &World, peer: EndpointId) -> String {
    super::known_peer_name(world, peer)
        .map(str::to_owned)
        .unwrap_or_else(|| peer_display_name(None, &peer.to_string()))
}

#[derive(Clone, Copy)]
struct Picker {
    body: Entity,
    footer: Entity,
    source: Entity,
}

#[derive(Component)]
struct Submit;

impl Picker {
    fn load(self, world: &mut World, from: InviteFrom) {
        let i18n = world.resource::<I18n>().clone();
        world
            .entity_mut(self.body)
            .despawn_children()
            .with_child(caption(i18n.t("zone-clients-loading")));
        world.trigger(AsyncTask::spawn(async move |ivk| {
            let result: anyhow::Result<(&str, Vec<Choice>)> = async {
                Ok(match &from {
                    InviteFrom::Device(peer, _) => (
                        "zone-invite-local",
                        ivk.get_zone_directory(GetZoneDirectoryInvoke { endpoint_id: None })
                            .await?
                            .zones
                            .into_iter()
                            .map(|z| Choice {
                                label: z.name,
                                target: z.target,
                                peer: *peer,
                            })
                            .collect(),
                    ),
                    InviteFrom::Zone(target, _) => (
                        "zone-devices",
                        ivk.get_discovered_clients()
                            .await?
                            .into_iter()
                            .filter(|p| p.is_reachable && can_choose_zone_peer(p))
                            .filter_map(|p| {
                                Some(Choice {
                                    label: discovered_client_name(&p).to_owned(),
                                    target: target.clone(),
                                    peer: p.endpoint_id.parse().ok()?,
                                })
                            })
                            .collect(),
                    ),
                })
            }
            .await;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                if !world.entities().contains(self.body) {
                    return;
                }
                world.entity_mut(self.body).despawn_children();
                let (key, choices) = match result {
                    Ok(result) => result,
                    Err(error) => {
                        failure(world, error);
                        self.retry(world, from);
                        return;
                    }
                };
                let Some(first) = choices.first().cloned() else {
                    self.retry(world, from);
                    return;
                };
                let props = options(world, choices.iter().map(|c| c.label.clone()), 0);
                world.entity_mut(self.body).with_child(settings_row_with_real_select(
                    i18n.t(key),
                    "",
                    props,
                    observe(move |ev: On<SelectChanged>, mut commands: Commands| {
                        if let Some(choice) = ev.value.parse::<usize>().ok().and_then(|i| choices.get(i)).cloned() {
                            commands.queue(move |world: &mut World| self.choose(world, choice));
                        }
                    }),
                    false,
                ));
                self.choose(world, first);
            });
            Ok(queue)
        }));
    }

    fn retry(self, world: &mut World, from: InviteFrom) {
        let i18n = world.resource::<I18n>().clone();
        world
            .entity_mut(self.body)
            .with_child(caption(i18n.t("zone-invite-empty")))
            .with_child((
                ds::labelled_button(i18n.t("zone-clients-refresh").into(), ds::ButtonKind::Secondary, None),
                observe(move |_: On<TapActivate>, mut commands: Commands| {
                    let from = from.clone();
                    commands.queue(move |world: &mut World| self.load(world, from));
                }),
            ));
    }

    fn choose(self, world: &mut World, choice: Choice) {
        if !world.entities().contains(self.body) {
            return;
        }
        for parent in [self.body, self.footer] {
            let stale = world
                .get::<Children>(parent)
                .and_then(|children| children.iter().find(|child| world.get::<Submit>(*child).is_some()));
            if let Some(entity) = stale {
                world.despawn(entity);
            }
        }
        let i18n = world.resource::<I18n>().clone();
        let root = world
            .spawn((ChildOf(self.body), column(), Submit))
            .with_child(caption(i18n.t("zone-clients-loading")))
            .id();
        world.trigger(AsyncTask::spawn(async move |ivk| {
            let details = ivk
                .get_zone_member_details(GetZoneMemberDetailsInvoke {
                    target: choice.target.clone(),
                })
                .await;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| {
                if !world.entities().contains(root) {
                    return;
                }
                world.entity_mut(root).despawn_children();
                let details = match details {
                    Ok(details) => details,
                    Err(error) => {
                        failure(world, error);
                        world.entity_mut(root).with_child((
                            ds::labelled_button(i18n.t("zone-clients-refresh").into(), ds::ButtonKind::Secondary, None),
                            observe(move |_: On<TapActivate>, mut commands: Commands| {
                                let choice = choice.clone();
                                commands.queue(move |world: &mut World| self.choose(world, choice));
                            }),
                        ));
                        return;
                    }
                };
                if let Some(member) = details.members.iter().find(|m| m.endpoint_id == choice.peer) {
                    world.entity_mut(root).with_child(caption(format!(
                        "{} · {}",
                        i18n.t("zone-clients-joined"),
                        permission_name(member.capabilities, &i18n)
                    )));
                    return;
                }
                let pending = details
                    .joins
                    .into_iter()
                    .find(|r| r.client_endpoint_id == choice.peer && r.output.is_none() && r.is_pending());
                self.form(world, root, choice, pending);
            });
            Ok(queue)
        }));
    }

    fn form(self, world: &mut World, root: Entity, choice: Choice, pending: Option<ZoneJoinRequest>) {
        let i18n = world.resource::<I18n>().clone();
        let approving = pending
            .as_ref()
            .is_some_and(|r| r.needs_decision(choice.target.host_endpoint_id));
        let key = if approving {
            "zone-clients-approve"
        } else if pending.is_some() {
            "zone-clients-join-progress"
        } else {
            "zone-invite-send"
        };
        if let Some(request) = &pending {
            world.entity_mut(root).with_child(caption(if approving {
                i18n.t("zone-invite-applied")
            } else {
                status_label(request, true, &i18n)
            }));
            if !approving {
                world
                    .entity_mut(root)
                    .with_child(caption(permission_name(request.initial_capabilities, &i18n)));
            }
        }
        if approving || pending.is_none() {
            grant_editor(world, root, ZoneCapabilities::default(), &i18n);
        }
        world.entity_mut(self.footer).with_child((
            Submit,
            ds::labelled_button(i18n.t(key).into(), ds::ButtonKind::Primary, None),
            observe(
                move |ev: On<TapActivate>, mut commands: Commands, grants: Query<&Grant>| {
                    if !approving && let Some(request) = pending.clone() {
                        commands.trigger(ui_widget::RequestDialogClose { entity: root });
                        commands.trigger(OpenZoneJoinProgress {
                            request,
                            source: self.source,
                        });
                        return;
                    }
                    let Ok(grant) = grants.get(root) else {
                        return;
                    };
                    let Ok(initial_capabilities) = ZoneCapabilities::try_from(grant.0) else {
                        return;
                    };
                    let button = ev.entity;
                    let target = choice.target.clone();
                    let peer = choice.peer;
                    let id = pending.as_ref().map(|r| r.request_id);
                    commands.entity(button).insert(InteractionDisabled);
                    commands.trigger(AsyncTask::spawn(async move |ivk| {
                        let result = if let Some(request_id) = id {
                            ivk.respond_zone_join(RespondZoneJoinInvoke {
                                target,
                                request_id,
                                accept: true,
                                initial_capabilities,
                            })
                            .await
                        } else {
                            ivk.invite_zone_client(InviteZoneClientInvoke {
                                retry_request_id: None,
                                target,
                                client_endpoint_id: peer,
                                initial_capabilities,
                            })
                            .await
                        };
                        let mut queue = CommandQueue::default();
                        queue.push(move |world: &mut World| {
                            // A new selection can retire this form while the host is responding.
                            let current = world.entities().contains(button);
                            match result {
                                Ok(request) => {
                                    world.trigger(crate::ui::ui_event::ZoneJoinProgressChanged {
                                        request: request.clone(),
                                    });
                                    world.trigger(ZoneMembersChanged {
                                        target: request.target.clone(),
                                    });
                                    if current {
                                        world.trigger(ui_widget::RequestDialogClose { entity: button });
                                        world.trigger(OpenZoneJoinProgress {
                                            request,
                                            source: self.source,
                                        });
                                    } else {
                                        world.trigger(ui_widget::ShowToast::info(format!(
                                            "{} · {}",
                                            request.zone_name,
                                            status_label(&request, true, world.resource::<I18n>())
                                        )));
                                    }
                                }
                                Err(error) => {
                                    if let Ok(mut button) = world.get_entity_mut(button) {
                                        button.remove::<InteractionDisabled>();
                                    }
                                    failure(world, error);
                                }
                            }
                        });
                        Ok(queue)
                    }));
                },
            ),
        ));
    }
}
