//! Stable detail rows. State remains in DetailOutputs/DetailMembers; these
//! components contain only identities and handles to the actual Native controls.
use super::super::dialog_surface::{self as surface, NativeMemberAction};
use super::*;
use crate::ui::widget::zone_members::invitation::{self, InviteFrom};
use crate::ui::widget::zone_volume::{OutputVolumeSlider, ZoneVolumeRequests, patch_output_percent};
use bevy_flair::prelude::*;
use ui_widget::{
    design_system::{self as ds, ButtonKind, SliderOptions},
    focus, retained,
};

use surface::{node, scene, text};

fn set_text(world: &mut World, entity: Entity, value: &str) {
    if let Some(mut text) = world.get_mut::<Text>(entity)
        && text.0 != value
    {
        text.0 = value.into();
    }
}
fn action(
    world: &mut World,
    parent: Entity,
    target: ZoneTarget,
    command: MemberCommand,
    label: String,
) -> Option<Entity> {
    let kind = match &command {
        MemberCommand::Remove { .. } | MemberCommand::Leave(_) => ButtonKind::Destructive,
        _ => ButtonKind::Ghost,
    };
    let entity = scene(world, parent, ds::button(label, kind))?;
    world
        .entity_mut(entity)
        .insert(NativeMemberAction { target, command })
        .observe(surface::member_action);
    Some(entity)
}
fn icon(world: &mut World, parent: Entity, output: bool) {
    if let Some(icons) = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.clone()) {
        let icon = if output { icons.speaker() } else { icons.monitor() };
        scene(world, parent, bsn! { @ds::svg_icon(icon) ClassList::new("icon") });
    }
}
#[derive(Component, PartialEq)]
struct Tags {
    labels: Vec<(String, ui_widget::ThemeToken)>,
    resume_version: Option<u64>,
}
fn tags(
    world: &mut World,
    parent: Entity,
    labels: Vec<(String, ui_widget::ThemeToken)>,
    resume: Option<(&str, &str, u64, &I18n)>,
) {
    let next = Tags {
        labels,
        resume_version: resume.map(|(_, _, version, _)| version),
    };
    if world.get::<Tags>(parent) == Some(&next) {
        return;
    }
    world.entity_mut(parent).despawn_children();
    for (label, token) in &next.labels {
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
    if let Some((zone, device, observed_version, i18n)) = resume
        && let Some(button) = scene(
            world,
            parent,
            ds::button(i18n.t("zone-output-resume"), ButtonKind::Ghost),
        )
    {
        world
            .entity_mut(button)
            .insert(OutputAction::Resume {
                observed_version,
                zone_id: zone.into(),
                device_id: device.into(),
            })
            .observe(submit_output_action);
    }
    world.entity_mut(parent).insert(next);
}
#[derive(Component, Clone, Copy)]
struct OutputParts {
    channels: Option<Entity>,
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
#[derive(Component, Clone)]
pub(super) enum OutputAction {
    Resume {
        zone_id: String,
        device_id: String,
        observed_version: u64,
    },
    Remove {
        zone_id: String,
        device_id: String,
    },
}
fn submit_output_action(
    event: On<TapActivate>,
    actions: Query<&OutputAction, Without<InteractionDisabled>>,
    mut commands: Commands,
) {
    let button = event.entity;
    let Ok(action) = actions.get(button).cloned() else {
        return;
    };
    commands.entity(button).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let (result, error_key) = match action {
            OutputAction::Resume {
                zone_id,
                device_id,
                observed_version,
            } => (
                ivk.resume_zone_output(ResumeZoneOutputInvoke {
                    zone_id,
                    device_id,
                    observed_version,
                })
                .await,
                "zone-output-resume-failed",
            ),
            OutputAction::Remove { zone_id, device_id } => (
                ivk.remove_device_from_zone(RemoveDeviceFromZoneInvoke { zone_id, device_id })
                    .await,
                "settings-audio-zone-remove-failed",
            ),
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Ok(mut submit) = world.get_entity_mut(button) {
                submit.remove::<InteractionDisabled>();
                if result.is_err() {
                    world.trigger(crate::ui::ui_event::WarningEvent {
                        i18n_key: error_key.into(),
                        args: Default::default(),
                    });
                }
            }
        });
        Ok(queue)
    }));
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

fn sync_settings(world: &mut World, state: &DetailOutputs, i18n: &I18n, focus_fallback: Entity) {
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
        focus::set_flex(world, mixing, editable, focus_fallback);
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
        focus::set_flex(world, section, editable || value.is_some(), focus_fallback);
        sync_preference_view(world, section, value, !editable, !state.host);
    }
}

pub(super) fn sync_outputs(world: &mut World, root: Entity, i18n: &I18n) {
    let Some(state) = world.get::<DetailOutputs>(root).cloned() else {
        return;
    };
    let closed = world
        .get_resource::<PlayerStateCache>()
        .is_some_and(|cache| cache.shared_observation_closed(&state.target));
    super::update_badge(world, state.owner, 0, if closed { 0 } else { state.items.len() }, false);
    if closed {
        ds::leave_dialog_subtree(world, root);
        world.entity_mut(root).despawn_children().remove::<OutputParts>();
        ds::leave_dialog_subtree(world, state.settings);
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
            channels: state
                .host
                .then(|| {
                    let icons = world.get_resource::<ResSvgIcons>()?.icons.clone();
                    scene(
                        world,
                        root,
                        channels::entry(state.owner, state.target.clone(), &icons, i18n),
                    )
                })
                .flatten(),
            #[cfg(not(target_os = "ios"))]
            receiver: node(world, root, "zone-detail-receiver"),
            summary: node(world, root, "zone-detail-sync-summary"),
            rows: node(world, root, "zone-detail-output-list"),
            empty: text(
                world,
                root,
                crate::ui::playback_projection::outputs::OutputSummary::new(&state.target.zone_id, &[], None)
                    .label(i18n),
                "zone-detail-status",
            ),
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
    let has_summary = !summary.is_empty();
    ds::set_flex_visible(world, parts.summary, has_summary);
    tags(world, parts.summary, summary, None);
    let custom = state.target.zone_id != lianyin_share::structs::player_state::DEFAULT_ZONE_ID;
    let focus_fallback = ds::containing_dialog(world, root).unwrap_or(state.owner);
    if let Some(entry) = parts.channels {
        focus::set_flex(world, entry, state.enabled && !state.items.is_empty(), focus_fallback);
    }
    focus::set_flex(
        world,
        parts.actions,
        custom && state.host && state.enabled,
        focus_fallback,
    );
    sync_settings(world, &state, i18n, focus_fallback);
    let mut ids = state.items.clone();
    for id in state
        .sync
        .device_ids()
        .chain(state.cleanup.iter().map(|cleanup| &cleanup.device_id))
    {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ds::set_flex_visible(world, parts.empty, ids.is_empty() && state.enabled && !has_summary);
    let mut old = retained::by_key(world, parts.rows, |row: &OutputRow| row.id.clone());
    let mut ordered = Vec::with_capacity(ids.len());
    for id in ids {
        let row = if let Some(row) = old.remove(&id) {
            row
        } else {
            let row = node(world, parts.rows, "zone-detail-output-item");
            let header = node(world, row, "zone-detail-output-row");
            icon(world, header, true);
            let copy = node(world, header, "zone-detail-copy");
            let name = text(world, copy, String::new(), "zone-detail-name");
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
                .insert(OutputAction::Remove {
                    zone_id: state.target.zone_id.clone(),
                    device_id: id.clone(),
                })
                .observe(submit_output_action);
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
            .map(String::as_str)
            .filter(|name| !name.trim().is_empty());
        let provider_label = if provider == state.viewer {
            String::new()
        } else {
            provider_name
                .map(str::to_owned)
                .unwrap_or_else(|| peer_display_name(None, &provider.to_string()))
        };
        set_text(world, view.provider, &provider_label);
        ds::set_flex_visible(world, view.provider, !provider_label.is_empty());
        let cleanup = state
            .cleanup
            .iter()
            .find(|cleanup| cleanup.device_id == id)
            .map(|cleanup| cleanup.state);
        OutputLabel::bind(world, view.name, &state.target, &id, provider_name, cleanup);
        let configured = state.items.contains(&id);
        let mut labels = state.sync.device_tags(&id, i18n);
        if configured && state.host && channels::muted(world, state.owner, &id) {
            labels.push((i18n.t("zone-channels-muted-device"), tokens::ZONE_SECONDARY));
        }
        ds::set_flex_visible(world, view.tags, !labels.is_empty());
        let resume = state
            .sync
            .resume_version(&id)
            .filter(|_| state.host && state.enabled && configured)
            .map(|version| (state.target.zone_id.as_str(), id.as_str(), version, i18n));
        tags(world, view.tags, labels, resume);
        let percent = state.output_levels.get(&id).copied().unwrap_or(100);
        if let Some(mut slider) = world.get_mut::<OutputVolumeSlider>(view.slider) {
            if slider.saved_percent != percent {
                slider.saved_percent = percent;
            }
            if slider.remote != state.remote_volume {
                slider.remote = state.remote_volume;
            }
            let label = slider.label;
            let value = world
                .get_resource::<ZoneVolumeRequests>()
                .and_then(|requests| requests.output_preview(&state.target, &id))
                .unwrap_or(f32::from(percent));
            patch_output_percent(world, view.slider, label, value);
        }
        focus::set_flex(world, view.level, configured, focus_fallback);
        ds::set_disabled(
            world,
            view.slider,
            !configured || !state.enabled || (!state.host && state.remote_volume.is_none()),
        );
        focus::set_flex(world, view.remove, custom && state.host && configured, focus_fallback);
        ds::set_disabled(world, view.remove, !state.enabled);
        ordered.push(row);
    }
    retained::sync(world, parts.rows, &ordered, focus_fallback);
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
#[derive(Component)]
struct ProvidedOutput(Entity);

fn provided(world: &mut World, parent: Entity, target: &ZoneTarget, devices: &[&str], name: &str) {
    ds::set_flex_visible(world, parent, !devices.is_empty());
    let mut old = retained::rows::<ProvidedOutput>(world, parent)
        .filter_map(|(entity, row)| Some((world.get::<OutputLabel>(row.0)?.device.clone(), (entity, row.0))))
        .collect::<HashMap<_, _>>();
    let mut ordered = Vec::with_capacity(devices.len());
    for &id in devices {
        let (entity, label) = old.remove(id).unwrap_or_else(|| {
            let entity = node(world, parent, "zone-detail-client-output-caption");
            text(world, entity, "·".into(), "zone-detail-muted");
            let label = text(world, entity, String::new(), "zone-detail-muted");
            world.entity_mut(label).insert(bevy::picking::Pickable::IGNORE);
            world.entity_mut(entity).insert(ProvidedOutput(label));
            (entity, label)
        });
        OutputLabel::bind(world, label, target, id, Some(name), None);
        ordered.push(entity);
    }
    retained::sync(world, parent, &ordered, parent);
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

fn sync_joins(world: &mut World, parent: Entity, state: &DetailMembers, i18n: &I18n, focus_fallback: Entity) {
    let mut old = retained::by_key(world, parent, |row: &PendingJoin| row.id);
    let mut ordered = Vec::with_capacity(state.joins.len());
    for request in state.joins.iter().filter(|request| request.is_pending()) {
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
            if let Some(output) = OutputLabel::for_request(request) {
                let label = text(world, copy, String::new(), "zone-detail-muted");
                world.entity_mut(label).insert(output);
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
            ds::set_class(&mut classes, "is-local-approval", approval);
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
        ds::set_flex_visible(world, parts.client, !approval && !(host && request.invitation));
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
            focus::set_flex(world, button, visible, focus_fallback);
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
            ds::set_disabled(world, button, !state.enabled);
        }
        ordered.push(row);
    }
    retained::sync(world, parent, &ordered, focus_fallback);
    ds::set_flex_visible(world, parent, !ordered.is_empty());
}

pub(super) fn sync_members(world: &mut World, root: Entity, i18n: &I18n) {
    let Some(state) = world.get::<DetailMembers>(root).cloned() else {
        return;
    };
    super::update_badge(
        world,
        state.owner,
        1,
        state.displayed_count(),
        !state.closed && state.joins.iter().any(ZoneJoinRequest::is_pending),
    );
    prune_expansion(world, state.owner, &state.members);
    if state.closed {
        ds::leave_dialog_subtree(world, root);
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
                        .get(owner)
                        .ok()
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
    let focus_fallback = ds::containing_dialog(world, root).unwrap_or(state.owner);
    sync_joins(world, parts.joins, &state, i18n, focus_fallback);
    let root = parts.members;
    let mut old = retained::by_key(world, root, |row: &MemberRow| (row.endpoint, row.membership));
    let mut outputs = HashMap::<_, Vec<&str>>::new();
    for device in &state.devices {
        let provider = output_provider(&state.target, device).0;
        outputs.entry(provider).or_default().push(device);
    }
    let host = state.target.host_endpoint_id;
    let identities = std::iter::once((host, None, ZoneCapabilities::ALL)).chain(
        state
            .members
            .iter()
            .filter(|member| member.endpoint_id != host)
            .map(|member| (member.endpoint_id, Some(member.membership_id), member.capabilities)),
    );
    let mut ordered = Vec::with_capacity(state.members.len() + 1);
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
        if let Some(captions) = handles.2 {
            provided(
                world,
                captions,
                &state.target,
                outputs.get(&endpoint).map_or(&[], Vec::as_slice),
                &name,
            );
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
            focus::set_flex(world, preset, editable, focus_fallback);
            focus::set_flex(world, remove, editable, focus_fallback);
            let all = caps == ZoneCapabilities::ALL;
            ds::set_button_caption(
                world,
                preset,
                i18n.t(if all {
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
                ds::set_checked(world, toggle, allowed);
                focus::set_flex(world, toggle, editable, focus_fallback);
                ds::set_disabled(world, toggle, !editable);
                ds::set_flex_visible(world, value, !editable);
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
    retained::sync(world, root, &ordered, focus_fallback);
}

#[cfg(not(target_os = "ios"))]
mod receiver;
