//! Stable detail rows. State remains in DetailOutputs/DetailMembers; these
//! components contain only identities and handles to the actual Native controls.
use super::super::dialog_surface::{self as surface, NativeMemberAction};
use super::*;
use crate::ui::widget::zone_members::invitation::{self, InviteFrom};
use crate::ui::widget::zone_volume::{OutputVolumeSlider, ZoneVolumeRequests, patch_output_percent};
use bevy_flair::prelude::*;
use ui_widget::design_system::{self as ds, ButtonKind, SliderOptions};

fn node(world: &mut World, parent: Entity, class: &str) -> Entity {
    world
        .spawn((Node::default(), ClassList::new(class), ChildOf(parent)))
        .id()
}
fn text(world: &mut World, parent: Entity, value: String, class: &str) -> Entity {
    world
        .spawn((
            Text::new(value),
            Node::default(),
            ClassList::new(class),
            ChildOf(parent),
        ))
        .id()
}
fn scene(world: &mut World, parent: Entity, value: impl Scene) -> Option<Entity> {
    match world.spawn_scene(value) {
        Ok(mut entity) => {
            entity.insert(ChildOf(parent));
            Some(entity.id())
        }
        Err(error) => {
            error!(?error, "could not mount Zone detail row");
            None
        }
    }
}
fn set_text(world: &mut World, entity: Entity, value: &str) {
    if let Some(mut text) = world.get_mut::<Text>(entity)
        && text.0 != value
    {
        text.0 = value.into();
    }
}
fn display(world: &mut World, entity: Entity, visible: bool) {
    let next = if visible { Display::Flex } else { Display::None };
    if let Some(mut node) = world.get_mut::<Node>(entity)
        && node.display != next
    {
        node.display = next;
    }
}
fn disabled(world: &mut World, entity: Entity, value: bool) {
    if world.get::<InteractionDisabled>(entity).is_some() != value {
        if value {
            world.entity_mut(entity).insert(InteractionDisabled);
        } else {
            world.entity_mut(entity).remove::<InteractionDisabled>();
        }
    }
}
fn action(
    world: &mut World,
    parent: Entity,
    target: ZoneTarget,
    command: MemberCommand,
    label: String,
) -> Option<Entity> {
    let danger = matches!(&command, MemberCommand::Remove { .. } | MemberCommand::Leave(_));
    let entity = scene(world, parent, ds::button(label, ButtonKind::Ghost))?;
    world
        .entity_mut(entity)
        .insert(NativeMemberAction { target, command })
        .observe(surface::member_action);
    if danger {
        world
            .entity_mut(entity)
            .insert(ClassList::new("button ghost zone-danger-action"));
    }
    Some(entity)
}
fn icon(world: &mut World, parent: Entity, output: bool) {
    if let Some(icons) = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.clone()) {
        let icon = if output { icons.speaker() } else { icons.monitor() };
        scene(world, parent, bsn! { @ds::svg_icon(icon) ClassList::new("icon") });
    }
}
#[derive(Component, PartialEq)]
struct Tags(Vec<(String, ui_widget::ThemeToken)>);
fn tags(world: &mut World, parent: Entity, next: Vec<(String, ui_widget::ThemeToken)>) {
    if world.get::<Tags>(parent).is_some_and(|current| current.0 == next) {
        return;
    }
    world.entity_mut(parent).despawn_children();
    for (label, token) in &next {
        let class = if *token == tokens::ZONE_SUCCESS {
            "zone-detail-tag is-success"
        } else if *token == tokens::ZONE_DANGER {
            "zone-detail-tag is-danger"
        } else if *token == tokens::ZONE_WARNING {
            "zone-detail-tag is-warning"
        } else {
            "zone-detail-tag"
        };
        text(world, parent, label.clone(), class);
    }
    world.entity_mut(parent).insert(Tags(next));
}
#[derive(Component, Clone, Copy)]
struct OutputParts {
    #[cfg(not(target_os = "ios"))]
    receiver: Entity,
    summary: Entity,
    rows: Entity,
    empty: Entity,
    actions: Entity,
}
#[derive(Component, Clone, Copy)]
struct SettingsParts {
    transport: Option<Entity>,
    source: Entity,
    mixing: Option<Entity>,
}
#[derive(Component, Clone)]
struct OutputRow {
    id: String,
    name: Entity,
    provider: Entity,
    tags: Entity,
    level: Entity,
    slider: Entity,
    remove: Entity,
}
#[derive(Component)]
struct RemoveOutput {
    zone: String,
    device: String,
}
fn remove_output(event: On<TapActivate>, actions: Query<&RemoveOutput>, mut commands: Commands) {
    let Ok(action) = actions.get(event.entity) else { return };
    crate::ui::view::settings::remove_zone_output(
        event.entity,
        action.zone.clone(),
        action.device.clone(),
        &mut commands,
    );
}

fn change_output_level(
    event: On<ValueChange<f32>>,
    levels: Query<&OutputVolumeSlider, Without<InteractionDisabled>>,
    mut requests: ResMut<ZoneVolumeRequests>,
    mut commands: Commands,
) {
    let Ok(level) = levels.get(event.source) else { return };
    if !event.value.is_finite() {
        return;
    }
    let percent = event.value.clamp(0.0, 100.0).round();
    let slider = event.source;
    let label = level.label;
    requests.submit_output(level, percent, event.is_final, slider);
    commands.queue(move |world: &mut World| patch_output_percent(world, slider, label, percent));
}

fn sync_settings(world: &mut World, state: &DetailOutputs, i18n: &I18n) {
    use crate::ui::view::settings::{PreferenceField, sync_preference_view, zone_preference_pane};
    use lianyin_share::structs::player_state::ZonePreference;
    let root = state.settings;
    let parts = if let Some(parts) = world.get::<SettingsParts>(root) {
        *parts
    } else {
        let show_transport = !crate::local_preview(world)
            && state.target.zone_id != lianyin_share::structs::player_state::DEFAULT_ZONE_ID;
        let mut pane = |field: PreferenceField| {
            let section = node(world, root, "zone-detail-mode");
            text(world, section, i18n.t(field.title()), "zone-detail-label");
            world.spawn((
                zone_preference_pane(state.target.zone_id.clone(), field, i18n.clone()),
                ChildOf(section),
            ));
            section
        };
        let source = pane(PreferenceField::Source);
        let transport = show_transport.then(|| pane(PreferenceField::Transport));
        let mixing = state.host.then(|| {
            world
                .spawn((
                    crate::ui::view::settings::zone_mixing_panel(state.target.zone_id.clone(), i18n.clone()),
                    ChildOf(root),
                ))
                .id()
        });
        let parts = SettingsParts {
            source,
            transport,
            mixing,
        };
        world.entity_mut(root).insert(parts);
        parts
    };
    let editable = state.host && state.enabled;
    if let Some(mixing) = parts.mixing {
        display(world, mixing, editable);
    }
    for (section, field, fallback) in [
        (
            Some(parts.source),
            PreferenceField::Source,
            state.sync.source_preference().map(ZonePreference::Source),
        ),
        (
            parts.transport,
            PreferenceField::Transport,
            state.sync.transport_preference().map(ZonePreference::Transport),
        ),
    ] {
        let Some(section) = section else { continue };
        let snapshot = if state.host {
            world
                .get_resource::<PlayerStateCache>()
                .and_then(|cache| cache.zone_sync_snapshot(&state.target.zone_id))
        } else {
            world.get::<ZoneDetailBaseline>(state.owner).map(|b| &b.snapshot.sync)
        };
        let value = snapshot.map(|s| field.read(s)).or(fallback);
        display(world, section, editable || value.is_some());
        sync_preference_view(world, section, value, !editable, !state.host);
    }
}

pub(super) fn sync_outputs(world: &mut World, root: Entity, i18n: &I18n) {
    let Some(state) = world.get::<DetailOutputs>(root).cloned() else {
        return;
    };
    if world
        .get_resource::<PlayerStateCache>()
        .is_some_and(|cache| cache.shared_observation_closed(&state.target))
    {
        super::super::dialog_surface::prepare_subtree_removal(world, root);
        world.entity_mut(root).despawn_children().remove::<OutputParts>();
        super::super::dialog_surface::prepare_subtree_removal(world, state.settings);
        world
            .entity_mut(state.settings)
            .despawn_children()
            .remove::<SettingsParts>();
        return;
    }
    let parts = if let Some(parts) = world.get::<OutputParts>(root) {
        *parts
    } else {
        if let Some(icons) = world.get_resource::<ResSvgIcons>() {
            let entry = super::super::audio_path::entry(Some(state.target.clone()), &icons.icons, i18n);
            scene(world, root, entry);
        }
        let parts = OutputParts {
            #[cfg(not(target_os = "ios"))]
            receiver: node(world, root, "zone-detail-receiver"),
            summary: node(world, root, "zone-detail-sync-summary"),
            rows: node(world, root, "zone-detail-output-list"),
            empty: text(world, root, i18n.t("zone-clients-no-outputs"), "zone-detail-status"),
            actions: node(world, root, "zone-detail-output-actions"),
        };
        let target = state.target.clone();
        let icon = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.plus());
        world
            .spawn((
                ds::labelled_button(i18n.t("settings-audio-zone-add-output"), ButtonKind::Secondary, icon),
                ChildOf(parts.actions),
            ))
            .observe(move |event: On<TapActivate>, mut commands: Commands| {
                commands.trigger(crate::ui::view::settings::OpenZoneOutputPicker(
                    target.clone(),
                    Some(event.entity),
                ))
            });
        world.entity_mut(root).insert(parts);
        parts
    };
    #[cfg(not(target_os = "ios"))]
    receiver::sync(world, parts.receiver, &state, i18n);
    let summary = state.sync.summary_labels(i18n);
    display(world, parts.summary, !summary.is_empty());
    tags(world, parts.summary, summary);
    let custom = state.target.zone_id != lianyin_share::structs::player_state::DEFAULT_ZONE_ID;
    display(world, parts.actions, custom && state.host && state.enabled);
    sync_settings(world, &state, i18n);
    let mut ids = state.items.clone();
    for id in state
        .sync
        .device_ids()
        .into_iter()
        .chain(state.cleanup.iter().map(|cleanup| cleanup.device_id.clone()))
    {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    display(world, parts.empty, ids.is_empty() && state.enabled);
    let mut old = world
        .query::<(Entity, &OutputRow, &ChildOf)>()
        .iter(world)
        .filter(|(_, _, parent)| parent.parent() == parts.rows)
        .map(|(entity, row, _)| (row.id.clone(), entity))
        .collect::<HashMap<_, _>>();
    let mut ordered = Vec::new();
    let mut directories = world.query::<&ZoneOutputNames>();
    let mut cached = world.query::<&ZoneOutputCachedNames>();
    let mut fallbacks = world.query::<&ZoneOutputFallbackNames>();
    for id in ids {
        let row = if let Some(row) = old.remove(&id) {
            row
        } else {
            let row = node(world, parts.rows, "zone-detail-output-item");
            let header = node(world, row, "zone-detail-output-row");
            icon(world, header, true);
            let copy = node(world, header, "zone-detail-copy");
            let name = text(
                world,
                copy,
                i18n.t("settings-audio-output-unavailable"),
                "zone-detail-name",
            );
            world.entity_mut(name).insert(OutputLabel {
                target: state.target.clone(),
                device: id.clone(),
                cached_name: None,
                prefix: None,
                suffix: None,
                provider_name: None,
            });
            let provider = text(world, copy, String::new(), "zone-detail-muted");
            let labels = node(world, copy, "zone-detail-tags");
            let controls = node(world, header, "zone-detail-output-controls");
            let level = node(world, row, "zone-detail-output-level");
            text(world, level, i18n.t("zone-output-level"), "zone-detail-level-label");
            let percent = state.output_levels.get(&id).copied().unwrap_or(100);
            let Some(slider) = scene(
                world,
                level,
                ds::slider_with_options(
                    f32::from(percent),
                    0.0,
                    100.0,
                    SliderOptions {
                        label: i18n.t("zone-output-level"),
                        step: 1.0,
                        precision: 0,
                    },
                ),
            ) else {
                continue;
            };
            let label = text(world, level, format!("{percent}%"), "zone-detail-level-value");
            world
                .entity_mut(slider)
                .insert(OutputVolumeSlider {
                    target: state.target.clone(),
                    output: id.clone(),
                    remote: state.remote_volume,
                    saved_percent: percent,
                    label,
                })
                .observe(change_output_level);
            let (provider_id, device) = output_provider(&state.target, &id);
            let key = if provider_id == state.viewer {
                device.into()
            } else {
                format!("remote:{provider_id}:{device}")
            };
            let viewer = state.viewer;
            if let Some(view) = scene(
                world,
                controls,
                ds::button(i18n.t("connection-output-view"), ButtonKind::Ghost),
            ) {
                world
                    .entity_mut(view)
                    .observe(move |event: On<TapActivate>, mut commands: Commands| {
                        let key = key.clone();
                        let source = event.entity;
                        commands.queue(move |world: &mut World| {
                            crate::ui::view::settings::open_output_details(world, viewer, key, source)
                        });
                    });
            }
            let Some(remove) = scene(
                world,
                controls,
                ds::button(i18n.t("zone-output-remove"), ButtonKind::Ghost),
            ) else {
                continue;
            };
            world
                .entity_mut(remove)
                .insert(RemoveOutput {
                    zone: state.target.zone_id.clone(),
                    device: id.clone(),
                })
                .observe(remove_output);
            world.entity_mut(row).insert(OutputRow {
                id: id.clone(),
                name,
                provider,
                tags: labels,
                level,
                slider,
                remove,
            });
            row
        };
        let Some(view) = world.get::<OutputRow>(row).cloned() else {
            continue;
        };
        let provider = output_provider(&state.target, &id).0;
        let provider_name = state
            .provider_names
            .get(&provider)
            .filter(|name| !name.trim().is_empty())
            .cloned();
        let provider_label = if provider == state.viewer {
            String::new()
        } else {
            provider_name
                .clone()
                .unwrap_or_else(|| peer_display_name(None, &provider.to_string()))
        };
        set_text(world, view.provider, &provider_label);
        display(world, view.provider, !provider_label.is_empty());
        if let Some(mut label) = world.get_mut::<OutputLabel>(view.name)
            && label.provider_name != provider_name
        {
            label.provider_name = provider_name;
        }
        let labels = state.sync.device_tags(&id, i18n);
        display(world, view.tags, !labels.is_empty());
        tags(world, view.tags, labels);
        let cleanup = state
            .cleanup
            .iter()
            .find(|cleanup| cleanup.device_id == id)
            .map(|cleanup| {
                i18n.t(match cleanup.state {
                    ZoneOutputCleanupState::InProgress => "zone-clients-output-stopping",
                    ZoneOutputCleanupState::Unconfirmed => "zone-clients-output-stop-unconfirmed",
                })
            })
            .unwrap_or_default();
        if let Some(mut label) = world.get_mut::<OutputLabel>(view.name) {
            let suffix = (!cleanup.is_empty()).then_some(cleanup);
            if label.suffix != suffix {
                label.suffix = suffix;
            }
        }
        if let Some(label) = world.get::<OutputLabel>(view.name) {
            let value = output_label_text(
                label,
                directories.iter(world),
                cached.iter(world),
                fallbacks.iter(world),
                i18n,
            );
            set_text(world, view.name, &value);
        }
        let configured = state.items.contains(&id);
        let percent = state.output_levels.get(&id).copied().unwrap_or(100);
        if let Some(mut slider) = world.get_mut::<OutputVolumeSlider>(view.slider) {
            slider.saved_percent = percent;
            slider.remote = state.remote_volume;
            let label = slider.label;
            let value = world
                .get_resource::<ZoneVolumeRequests>()
                .and_then(|requests| requests.output_preview(&state.target, &id))
                .unwrap_or(f32::from(percent));
            patch_output_percent(world, view.slider, label, value);
        }
        display(world, view.level, configured);
        disabled(
            world,
            view.slider,
            !configured || !state.enabled || (!state.host && state.remote_volume.is_none()),
        );
        display(world, view.remove, custom && state.host && configured);
        disabled(world, view.remove, !state.enabled);
        ordered.push(row);
    }
    for row in old.into_values() {
        super::super::dialog_surface::prepare_subtree_removal(world, row);
        world.despawn(row);
    }
    if world
        .get::<Children>(parts.rows)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default()
        != ordered
    {
        world.entity_mut(parts.rows).replace_children(&ordered);
    }
}
#[derive(Component)]
struct MemberRow {
    endpoint: EndpointId,
    membership: Option<Uuid>,
    name: Entity,
    summary: Entity,
    provided: Option<Entity>,
    permission: Option<MemberPermissionParts>,
}
struct MemberPermissionParts {
    preset: Entity,
    switches: Vec<(Permissions, Entity, Entity)>,
    remove: Entity,
}
#[derive(Component)]
struct Grant {
    target: ZoneTarget,
    endpoint: EndpointId,
    membership: Uuid,
    action: Permissions,
}
fn grant(event: On<ValueChange<bool>>, bindings: Query<&Grant>, mut commands: Commands) {
    let Ok(binding) = bindings.get(event.source) else {
        return;
    };
    commands.trigger(MemberAction {
        target: binding.target.clone(),
        command: MemberCommand::Grant {
            endpoint: binding.endpoint,
            membership_id: binding.membership,
            action: binding.action,
            enabled: event.value,
        },
    });
}
fn button_label(world: &mut World, button: Entity, label: &str) {
    let children = world
        .get::<Children>(button)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    for child in children {
        if world.get::<Text>(child).is_some() {
            set_text(world, child, label);
        }
    }
}
#[derive(Component)]
struct ProvidedOutput(String);
fn provided(world: &mut World, parent: Entity, state: &DetailMembers, endpoint: EndpointId, name: &str, i18n: &I18n) {
    let ids = state
        .devices
        .iter()
        .filter(|id| output_provider(&state.target, id).0 == endpoint)
        .cloned()
        .collect::<Vec<_>>();
    display(world, parent, !ids.is_empty());
    let mut old = world
        .query::<(Entity, &ProvidedOutput, &ChildOf)>()
        .iter(world)
        .filter(|(_, _, parent_of)| parent_of.parent() == parent)
        .map(|(entity, id, _)| (id.0.clone(), entity))
        .collect::<HashMap<_, _>>();
    let mut ordered = Vec::new();
    for id in ids {
        let entity = if let Some(entity) = old.remove(&id) {
            entity
        } else {
            let entity = node(world, parent, "zone-detail-client-output-caption");
            text(world, entity, "·".into(), "zone-detail-muted");
            world.entity_mut(entity).insert(ProvidedOutput(id.clone()));
            let label = text(
                world,
                entity,
                i18n.t("settings-audio-output-unavailable"),
                "zone-detail-muted",
            );
            world.entity_mut(label).insert((
                bevy::picking::Pickable::IGNORE,
                OutputLabel {
                    target: state.target.clone(),
                    device: id.clone(),
                    cached_name: None,
                    prefix: None,
                    suffix: None,
                    provider_name: Some(name.into()),
                },
            ));
            entity
        };
        ordered.push(entity);
    }
    for entity in old.into_values() {
        super::super::dialog_surface::prepare_subtree_removal(world, entity);
        world.despawn(entity);
    }
    if world
        .get::<Children>(parent)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default()
        != ordered
    {
        world.entity_mut(parent).replace_children(&ordered);
    }
}
#[derive(Component, Clone, Copy)]
struct MemberParts {
    joins: Entity,
    members: Entity,
}
#[derive(Component, Clone, Copy)]
struct PendingJoin {
    id: Uuid,
    name: Entity,
    status: Entity,
    client: Entity,
    accept: Entity,
    decline: Entity,
    cancel: Entity,
    refresh: Entity,
    progress: Entity,
    actions: Entity,
}

#[derive(Component, PartialEq)]
struct JoinProgressAction(ZoneJoinRequest);

fn open_join_progress(event: On<TapActivate>, actions: Query<&JoinProgressAction>, mut commands: Commands) {
    if let Ok(action) = actions.get(event.entity) {
        commands.trigger(super::super::OpenZoneJoinProgress {
            request: action.0.clone(),
            source: event.entity,
        });
    }
}

fn sync_joins(world: &mut World, parent: Entity, state: &DetailMembers, i18n: &I18n) {
    let focus_fallback = std::iter::successors(Some(parent), |entity| {
        world.get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .find_map(|entity| world.get::<ds::ModalParts>(entity).map(|parts| parts.dialog))
    .unwrap_or(state.owner);
    let mut old = world
        .query::<(Entity, &PendingJoin, &ChildOf)>()
        .iter(world)
        .filter(|(_, _, parent_of)| parent_of.parent() == parent)
        .map(|(entity, row, _)| (row.id, entity))
        .collect::<HashMap<_, _>>();
    let mut ordered = Vec::new();
    for request in state
        .joins
        .iter()
        .filter(|request| !state.closed && request.is_pending())
    {
        let row = if let Some(row) = old.remove(&request.request_id) {
            row
        } else {
            let row = node(
                world,
                parent,
                if request.invitation && state.viewer == request.target.host_endpoint_id {
                    "zone-detail-join-request is-sent-invite"
                } else {
                    "zone-detail-join-request"
                },
            );
            let copy = node(world, row, "zone-detail-join-copy");
            let name = text(world, copy, String::new(), "zone-detail-name");
            let status = text(world, copy, String::new(), "zone-detail-muted");
            let client = text(world, copy, String::new(), "zone-detail-muted");
            let editor = if request.output.is_none()
                && request.needs_decision(state.viewer)
                && state.viewer == request.target.host_endpoint_id
            {
                let editor = node(world, row, "zone-detail-join-grant");
                invitation::grant_editor(world, editor, ZoneCapabilities::default(), i18n);
                Some(editor)
            } else {
                None
            };
            let actions = node(world, row, "zone-detail-join-actions");
            let Some(accept) = action(
                world,
                actions,
                request.target.clone(),
                MemberCommand::Decide {
                    request_id: request.request_id,
                    accept: true,
                    editor,
                },
                i18n.t(if request.invitation {
                    "zone-invite-join"
                } else {
                    "zone-clients-approve"
                }),
            ) else {
                continue;
            };
            let Some(decline) = action(
                world,
                actions,
                request.target.clone(),
                MemberCommand::Decide {
                    request_id: request.request_id,
                    accept: false,
                    editor: None,
                },
                i18n.t("zone-clients-decline"),
            ) else {
                continue;
            };
            let Some(cancel) = action(
                world,
                actions,
                request.target.clone(),
                MemberCommand::Cancel(request.request_id),
                i18n.t(if request.invitation {
                    "zone-invite-withdraw"
                } else {
                    "zone-clients-cancel"
                }),
            ) else {
                continue;
            };
            let Some(refresh) = action(
                world,
                actions,
                request.target.clone(),
                MemberCommand::RefreshJoin(request.request_id),
                i18n.t("zone-clients-refresh"),
            ) else {
                continue;
            };
            let Some(progress) = scene(
                world,
                actions,
                ds::button(i18n.t("zone-clients-view-progress"), ButtonKind::Secondary),
            ) else {
                continue;
            };
            world.entity_mut(progress).observe(open_join_progress);
            if let Some(output) = &request.output {
                let label = text(world, copy, i18n.t("zone-clients-output"), "zone-detail-muted");
                world.entity_mut(label).insert(OutputLabel {
                    target: ZoneTarget {
                        host_endpoint_id: request.client_endpoint_id,
                        zone_id: request.target.zone_id.clone(),
                    },
                    device: output.device_id.clone(),
                    cached_name: None,
                    prefix: Some(i18n.t("zone-clients-output")),
                    suffix: None,
                    provider_name: None,
                });
            }
            world.entity_mut(row).insert(PendingJoin {
                id: request.request_id,
                name,
                status,
                client,
                accept,
                decline,
                cancel,
                refresh,
                progress,
                actions,
            });
            row
        };
        let Some(parts) = world.get::<PendingJoin>(row).copied() else {
            continue;
        };
        let host = state.viewer == request.target.host_endpoint_id;
        let needs_consent = request.needs_decision(state.viewer);
        let approval = host && needs_consent && request.client_consented && request.output.is_none();
        if world
            .get::<JoinProgressAction>(parts.progress)
            .is_none_or(|action| &action.0 != request)
        {
            world
                .entity_mut(parts.progress)
                .insert(JoinProgressAction(request.clone()));
        }
        let client = state
            .names
            .get(&request.client_endpoint_id)
            .cloned()
            .unwrap_or_else(|| peer_display_name(None, &request.client_endpoint_id.to_string()));
        if let Some(mut classes) = world.get_mut::<ClassList>(row)
            && classes.contains("is-local-approval") != approval
        {
            if approval {
                classes.add("is-local-approval");
            } else {
                classes.remove("is-local-approval");
            }
            world
                .entity_mut(parts.accept)
                .insert(ClassList::new(if approval { "button" } else { "button ghost" }));
        }
        set_text(
            world,
            parts.name,
            if approval || request.invitation && host {
                &client
            } else {
                &request.zone_name
            },
        );
        set_text(
            world,
            parts.status,
            &if approval {
                i18n.t("zone-clients-incoming-request")
            } else {
                status_label(request, host, i18n)
            },
        );
        set_text(world, parts.client, &client);
        display(world, parts.client, !approval && !(host && request.invitation));
        for (button, visible) in [
            (parts.accept, needs_consent),
            (parts.decline, needs_consent),
            (
                parts.cancel,
                request.can_withdraw(state.viewer) && !(request.invitation && host),
            ),
            (parts.refresh, needs_consent && !approval),
            (parts.progress, !needs_consent),
        ] {
            ui_widget::focus::set_display(
                world,
                button,
                if visible { Display::Flex } else { Display::None },
                focus_fallback,
            );
        }
        let order = if approval {
            [parts.decline, parts.accept, parts.cancel, parts.refresh, parts.progress]
        } else {
            [parts.accept, parts.decline, parts.cancel, parts.refresh, parts.progress]
        };
        if !world
            .get::<Children>(parts.actions)
            .is_some_and(|children| children.iter().eq(order))
        {
            world.entity_mut(parts.actions).replace_children(&order);
        }
        for button in order {
            disabled(world, button, !state.enabled);
        }
        ordered.push(row);
    }
    for row in old.into_values() {
        super::super::dialog_surface::prepare_subtree_removal(world, row);
        world.despawn(row);
    }
    if world
        .get::<Children>(parent)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default()
        != ordered
    {
        world.entity_mut(parent).replace_children(&ordered);
    }
    display(world, parent, !ordered.is_empty());
}

pub(super) fn sync_members(world: &mut World, root: Entity, i18n: &I18n) {
    let Some(state) = world.get::<DetailMembers>(root).cloned() else {
        return;
    };
    if state.closed {
        super::super::dialog_surface::prepare_subtree_removal(world, root);
        world.entity_mut(root).despawn_children().remove::<MemberParts>();
        return;
    }
    let parts = if let Some(parts) = world.get::<MemberParts>(root) {
        *parts
    } else {
        if state.viewer == state.target.host_endpoint_id {
            let owner = state.owner;
            let target = state.target.clone();
            let icon = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.plus());
            let button = world
                .spawn((
                    ds::labelled_button(i18n.t("zone-invite"), ButtonKind::Secondary, icon),
                    ChildOf(root),
                ))
                .id();
            world.entity_mut(button).observe(
                move |ev: On<TapActivate>,
                      mut commands: Commands,
                      controls: Query<&DetailControls>,
                      names: Query<&DetailName>| {
                    let name = names
                        .iter()
                        .find(|n| n.owner == owner)
                        .map(|n| n.value.clone())
                        .or_else(|| controls.get(owner).ok().map(|c| c.initial_name.clone()))
                        .unwrap_or_default();
                    invitation::open(&mut commands, ev.entity, InviteFrom::Zone(target.clone(), name));
                },
            );
        }
        let parts = MemberParts {
            joins: node(world, root, "zone-detail-pending-joins"),
            members: node(world, root, "zone-detail-member-list"),
        };
        world.entity_mut(root).insert(parts);
        parts
    };
    sync_joins(world, parts.joins, &state, i18n);
    let root = parts.members;
    let mut old = world
        .query::<(Entity, &MemberRow, &ChildOf)>()
        .iter(world)
        .filter(|(_, _, parent)| parent.parent() == root)
        .map(|(entity, row, _)| ((row.endpoint, row.membership), entity))
        .collect::<HashMap<_, _>>();
    let mut identities = Vec::new();
    if !state.closed {
        identities.push((state.target.host_endpoint_id, None, ZoneCapabilities::ALL));
        identities.extend(
            state
                .members
                .iter()
                .filter(|member| member.endpoint_id != state.target.host_endpoint_id)
                .map(|member| (member.endpoint_id, Some(member.membership_id), member.capabilities)),
        );
    }
    let mut ordered = Vec::new();
    for (endpoint, membership, caps) in identities {
        let name = state
            .names
            .get(&endpoint)
            .cloned()
            .unwrap_or_else(|| peer_display_name(None, &endpoint.to_string()));
        let row = if let Some(row) = old.remove(&(endpoint, membership)) {
            row
        } else {
            let row = node(world, root, "zone-detail-client-row");
            let header = node(world, row, "zone-detail-client-heading");
            let glyph = node(world, header, "zone-detail-client-glyph");
            icon(world, glyph, false);
            let copy = node(world, header, "zone-detail-copy");
            let name = text(world, copy, String::new(), "zone-detail-name");
            let captions = if membership.is_some() {
                node(world, copy, "zone-detail-client-captions")
            } else {
                copy
            };
            let summary = text(world, captions, String::new(), "zone-detail-muted");
            let provided = membership.map(|_| node(world, captions, "zone-detail-client-output-captions"));
            let permission =
                if let Some(membership) = membership {
                    world.entity_mut(row).insert((
                        ui_widget::CollapsiblePanel { expanded: false },
                        MemberPermissionPanel {
                            owner: state.owner,
                            endpoint,
                            membership_id: membership,
                        },
                    ));
                    let chevron = world
                        .get_resource::<ResSvgIcons>()
                        .map(|icons| icons.icons.chevron_up());
                    let chevron = chevron.map(|icon| bsn! {
                    @ds::svg_icon(icon) ClassList::new("button-icon")
                    template(|_| Ok(ui_widget::CollapsibleChevron))
                    template(|_| Ok(ui_widget::CollapsibleChevronWhenClosed(Rot2::radians(std::f32::consts::PI))))
                });
                    let label = i18n.t("zone-clients-permissions");
                    if let Some(button) = scene(
                        world,
                        header,
                        ds::button_with_content(
                            bsn_list! { Text(label) ClassList::new("button-label") Pickable::IGNORE -- @{chevron} },
                            ButtonKind::Ghost,
                        ),
                    ) {
                        world.entity_mut(button).insert((
                            ClassList::new("button ghost zone-detail-permission-toggle"),
                            ui_widget::CollapsibleHeader,
                        ));
                    }
                    let body = node(world, row, "zone-detail-permissions");
                    world
                        .entity_mut(body)
                        .insert((ui_widget::CollapsibleContent, MemberPermissionSurface));
                    let title = node(world, body, "zone-detail-permission-heading");
                    text(
                        world,
                        title,
                        i18n.t("zone-clients-allowed-actions"),
                        "zone-detail-label",
                    );
                    let Some(preset) = action(
                        world,
                        title,
                        state.target.clone(),
                        MemberCommand::Preset {
                            endpoint,
                            membership_id: membership,
                            capabilities: ZoneCapabilities::ALL,
                        },
                        i18n.t("zone-clients-all-actions"),
                    ) else {
                        continue;
                    };
                    let mut switches = Vec::new();
                    for (action_key, label) in invitation::ACTIONS {
                        let line = node(world, body, "zone-detail-permission-row");
                        text(world, line, i18n.t(label), "zone-detail-label");
                        let Some(toggle) = scene(world, line, ds::switch(i18n.t(label))) else {
                            continue;
                        };
                        world
                            .entity_mut(toggle)
                            .insert(Grant {
                                target: state.target.clone(),
                                endpoint,
                                membership,
                                action: action_key,
                            })
                            .observe(grant);
                        let value = text(world, line, String::new(), "zone-detail-muted");
                        switches.push((action_key, toggle, value));
                    }
                    let Some(remove) = action(
                        world,
                        body,
                        state.target.clone(),
                        MemberCommand::Remove {
                            endpoint,
                            membership_id: membership,
                        },
                        i18n.t("zone-clients-remove"),
                    ) else {
                        continue;
                    };
                    Some(MemberPermissionParts {
                        preset,
                        switches,
                        remove,
                    })
                } else {
                    None
                };
            world.entity_mut(row).insert(MemberRow {
                endpoint,
                membership,
                name,
                summary,
                provided,
                permission,
            });
            row
        };
        let Some(handles) = world
            .get::<MemberRow>(row)
            .map(|row| (row.name, row.summary, row.provided))
        else {
            continue;
        };
        set_text(world, handles.0, &name);
        let summary = if membership.is_none() {
            i18n.t("zone-clients-host-role")
        } else {
            invitation::permission_name(caps, i18n)
        };
        set_text(world, handles.1, &summary);
        if let Some(outputs) = handles.2 {
            provided(world, outputs, &state, endpoint, &name, i18n);
        }
        if let Some(membership) = membership {
            let expanded = world
                .get::<MemberExpansion>(state.owner)
                .is_some_and(|state| state.0.contains(&(endpoint, membership)));
            if world
                .get::<ui_widget::CollapsiblePanel>(row)
                .is_some_and(|panel| panel.expanded != expanded)
            {
                world.entity_mut(row).insert(ui_widget::CollapsiblePanel { expanded });
            }
        }
        let editable = state.viewer == state.target.host_endpoint_id && state.enabled;
        let permission = world
            .get::<MemberRow>(row)
            .and_then(|row| row.permission.as_ref())
            .map(|parts| (parts.preset, parts.remove, parts.switches.clone()));
        if let Some((preset, remove, switches)) = permission
            && let Some(membership) = membership
        {
            display(world, preset, editable);
            display(world, remove, editable);
            let all = caps == ZoneCapabilities::ALL;
            button_label(
                world,
                preset,
                &i18n.t(if all {
                    "zone-clients-set-view-only"
                } else {
                    "zone-clients-all-actions"
                }),
            );
            let next = MemberCommand::Preset {
                endpoint,
                membership_id: membership,
                capabilities: if all {
                    ZoneCapabilities::default()
                } else {
                    ZoneCapabilities::ALL
                },
            };
            if let Some(mut binding) = world.get_mut::<NativeMemberAction>(preset)
                && binding.command != next
            {
                binding.command = next;
            }
            for (action, toggle, value) in switches {
                let allowed = caps.allows(action);
                let checked = world.get::<Checked>(toggle).is_some();
                if allowed != checked {
                    if allowed {
                        world.entity_mut(toggle).insert(Checked);
                    } else {
                        world.entity_mut(toggle).remove::<Checked>();
                    }
                }
                display(world, toggle, editable);
                disabled(world, toggle, !editable);
                display(world, value, !editable);
                set_text(
                    world,
                    value,
                    &i18n.t(if allowed {
                        "zone-clients-permission-allowed"
                    } else {
                        "zone-clients-permission-denied"
                    }),
                );
            }
        }
        ordered.push(row);
    }
    for row in old.into_values() {
        super::super::dialog_surface::prepare_subtree_removal(world, row);
        world.despawn(row);
    }
    if world
        .get::<Children>(root)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default()
        != ordered
    {
        world.entity_mut(root).replace_children(&ordered);
    }
}

#[cfg(not(target_os = "ios"))]
mod receiver;
