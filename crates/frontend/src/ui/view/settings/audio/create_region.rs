use bevy::{
    ecs::world::CommandQueue,
    input_focus::AutoFocus,
    prelude::*,
    text::{EditableText, TextEditChange},
    ui::{Checked, InteractionDisabled},
    ui_widgets::{Activate, ValueChange, observe},
};
use bevy_flair::prelude::ClassList;
use lianyin_share::{
    EndpointId,
    structs::{
        invoke::{CreateZoneInvoke, GetZoneControlPlaneSnapshotInvoke, InvokeSenderTrait},
        player_state::{AudioDeviceInfoSerializable, DeviceId, ZoneId, ZoneInfo},
        zone_control::ZoneTarget,
    },
};
use ui_widget::{TapActivate, TextInputProps, design_system as ds};

use super::{
    zone_actions::should_show_available_zone_device_entry,
    zone_add_device::{
        AddDeviceRequests, CreatedZoneOutputAttached, begin_created_zone_outputs, blocked,
        spawn_native_add_device_badge,
    },
};
use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::{player_state_cache::PlayerStateCache, popup::ordinary_modal, ui_event::ZoneListChanged},
};

#[derive(Component)]
struct CreateRegion {
    input: Entity,
    options: Entity,
    summary: Entity,
    error: Entity,
    confirm: Entity,
    cancel: Entity,
    preferred: Option<DeviceId>,
    assignment: Option<Entity>,
    viewer: Option<EndpointId>,
    guided: bool,
    busy: bool,
    created: Option<ZoneId>,
    choices: Vec<OutputChoice>,
    attaching: bool,
}

struct OutputChoice {
    row: Entity,
    device: AudioDeviceInfoSerializable,
}

/// Private handoff from the form to the setup guide.
#[derive(Event)]
pub(in crate::ui::view) struct SyncRegionCreated(pub ZoneTarget);

pub(in crate::ui::view::settings) fn install(app: &mut App) {
    app.add_observer(on_zone_list)
        .add_systems(Update, close_after_all_outputs);
}

pub(in crate::ui::view) fn open(
    world: &mut World,
    parent: Entity,
    opener: Entity,
    guided: bool,
    preferred: Option<DeviceId>,
) {
    let i18n = world.resource::<I18n>().clone();
    let description = guided.then(|| i18n.t("connection-create-sync"));
    let Some(modal) = ordinary_modal(
        world,
        parent,
        opener,
        "connection-create-region",
        i18n.t("connection-create-region"),
        description,
    ) else {
        return;
    };
    modal.close_button(world);
    let root = modal.root;
    let field = world
        .spawn((
            ChildOf(modal.slots.body),
            Node {
                flex_direction: FlexDirection::Column,
                row_gap: px(8),
                ..default()
            },
            ClassList::new("ly-dialog-field"),
            children![(
                Text::new(i18n.t("connection-region-name")),
                ClassList::new("ly-dialog-field-label")
            )],
        ))
        .id();
    let input = world
        .spawn((
            ChildOf(field),
            ui_widget::dialog_input(TextInputProps {
                placeholder: i18n.t("connection-region-placeholder"),
                max_characters: Some(64),
                ..default()
            }),
            AutoFocus,
            observe(move |_: On<TextEditChange>, mut commands: Commands| {
                commands.queue(move |world: &mut World| update_form(world, root));
            }),
        ))
        .id();
    let outputs_field = world
        .spawn((
            ChildOf(modal.slots.body),
            Node::default(),
            ClassList::new("ordinary-create-output-field"),
        ))
        .id();
    let heading = world
        .spawn((
            ChildOf(outputs_field),
            Node::default(),
            ClassList::new("ordinary-create-output-heading"),
            children![(
                Text::new(i18n.t("settings-audio-outputs")),
                ClassList::new("ly-dialog-field-label")
            )],
        ))
        .id();
    let summary = world
        .spawn((
            ChildOf(heading),
            Text::new(i18n.t("connection-create-outputs-optional")),
            ClassList::new("ordinary-action-caption"),
        ))
        .id();
    let options = world
        .spawn((
            ChildOf(outputs_field),
            Node::default(),
            ClassList::new("ordinary-create-outputs"),
            children![(
                Text::new(i18n.t("zone-clients-loading")),
                ClassList::new("ordinary-action-caption")
            )],
        ))
        .id();
    let error = world
        .spawn((
            ChildOf(modal.slots.body),
            Node {
                display: Display::None,
                ..default()
            },
            Text::default(),
            ClassList::new("ordinary-action-error"),
        ))
        .id();
    let cancel = world
        .spawn((
            ChildOf(modal.slots.footer),
            ds::labelled_button(i18n.t("cancel"), ds::ButtonKind::Ghost, None),
            observe(move |_: On<TapActivate>, mut commands: Commands| {
                commands.trigger(ds::RequestClose { source: root })
            }),
        ))
        .id();
    let confirm = world
        .spawn((
            ChildOf(modal.slots.footer),
            ds::labelled_button(i18n.t("connection-create-submit"), ds::ButtonKind::Primary, None),
            InteractionDisabled,
            observe(move |_: On<Activate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| submit(world, root));
            }),
        ))
        .id();
    world
        .entity_mut(input)
        .observe(crate::ui::popup::submit_form_on_enter(confirm));
    world.entity_mut(root).insert(CreateRegion {
        input,
        options,
        summary,
        error,
        confirm,
        cancel,
        preferred: preferred.clone(),
        assignment: preferred.as_ref().map(|_| parent),
        viewer: None,
        guided,
        busy: false,
        created: None,
        choices: Vec::new(),
        attaching: false,
    });
    let viewer = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.control_authority_snapshot.as_ref())
        .and_then(|snapshot| snapshot.local_endpoint_id);
    world.commands().trigger(AsyncTask::spawn(async move |sender| {
        let result = async {
            let viewer = match viewer {
                Some(viewer) => Some(viewer),
                None => {
                    sender
                        .get_zone_control_plane_snapshot(GetZoneControlPlaneSnapshotInvoke)
                        .await?
                        .authority
                        .local_endpoint_id
                }
            };
            let (zones, outputs) = futures_util::try_join!(sender.get_all_zones(), sender.get_output_devices())?;
            Ok::<_, anyhow::Error>((viewer, zones, outputs))
        }
        .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| show_choices(world, root, preferred, result));
        Ok(queue)
    }));
}

fn show_choices(
    world: &mut World,
    root: Entity,
    preferred: Option<DeviceId>,
    result: anyhow::Result<(Option<EndpointId>, Vec<ZoneInfo>, Vec<AudioDeviceInfoSerializable>)>,
) {
    let Some(form) = world.get::<CreateRegion>(root).filter(|form| form.created.is_none()) else {
        return;
    };
    let options = form.options;
    let guided = form.guided;
    let i18n = world.resource::<I18n>().clone();
    world.entity_mut(options).despawn_children();
    let mut viewer = None;
    let mut choices = Vec::new();
    let status = match result {
        Ok((endpoint, zones, mut outputs)) => {
            viewer = endpoint;
            if guided {
                outputs.sort_by_key(|output| !output.id.starts_with("remote:"));
            }
            if let Some(endpoint) = endpoint {
                for device in outputs.into_iter().filter(|device| {
                    !blocked(endpoint, device) && should_show_available_zone_device_entry(&zones, "", &device.id)
                }) {
                    let is_preferred = preferred.as_ref() == Some(&device.id);
                    let name = device
                        .nickname
                        .clone()
                        .filter(|name| !name.trim().is_empty())
                        .unwrap_or_else(|| device.name.clone());
                    let provider = device
                        .client_name
                        .clone()
                        .unwrap_or_else(|| i18n.t("settings-audio-source-local"));
                    let row = world
                        .spawn((
                            ChildOf(options),
                            ui_widget::checkbox(
                                (
                                    ClassList::new("ordinary-create-output"),
                                    observe(move |event: On<ValueChange<bool>>, mut commands: Commands| {
                                        let entity = event.event_target();
                                        let checked = event.value;
                                        commands.queue(move |world: &mut World| {
                                            if world.get::<CreateRegion>(root).is_some_and(|form| !form.busy) {
                                                if checked {
                                                    world.entity_mut(entity).insert(Checked);
                                                } else {
                                                    world.entity_mut(entity).remove::<Checked>();
                                                }
                                                update_form(world, root);
                                            }
                                        });
                                    }),
                                ),
                                Spawn((
                                    Node::default(),
                                    ClassList::new("ordinary-action-copy"),
                                    Pickable::IGNORE,
                                    children![
                                        (
                                            Text::new(name),
                                            ClassList::new("ordinary-action-title"),
                                            Pickable::IGNORE
                                        ),
                                        (
                                            Text::new(provider),
                                            ClassList::new("ordinary-action-caption"),
                                            Pickable::IGNORE
                                        ),
                                    ],
                                )),
                            ),
                        ))
                        .id();
                    if is_preferred {
                        world.entity_mut(row).insert(Checked);
                    }
                    choices.push(OutputChoice { row, device });
                }
            }
            "connection-create-outputs-empty"
        }
        Err(error) => {
            warn!(%error, "could not load outputs for region creation");
            "connection-create-outputs-unavailable"
        }
    };
    if preferred
        .as_ref()
        .is_some_and(|id| !choices.iter().any(|choice| &choice.device.id == id))
    {
        let error = world.get::<CreateRegion>(root).unwrap().error;
        set_error(world, error, Some("settings-audio-output-unavailable"));
    }
    if choices.is_empty() {
        world.spawn((
            ChildOf(options),
            Text::new(i18n.t(status)),
            ClassList::new("ordinary-action-caption"),
        ));
    }
    let mut form = world.get_mut::<CreateRegion>(root).unwrap();
    form.viewer = viewer;
    form.choices = choices;
    update_form(world, root);
}

fn update_form(world: &mut World, root: Entity) {
    let Some(form) = world.get::<CreateRegion>(root).filter(|form| !form.attaching) else {
        return;
    };
    let selected = form
        .choices
        .iter()
        .filter(|choice| world.get::<Checked>(choice.row).is_some())
        .count();
    let preferred_available = form
        .preferred
        .as_ref()
        .is_none_or(|id| form.choices.iter().any(|choice| &choice.device.id == id));
    let enabled = !form.busy
        && preferred_available
        && world
            .get::<EditableText>(form.input)
            .is_some_and(|input| !input.value().trim().is_empty());
    let summary = form.summary;
    let confirm = form.confirm;
    let i18n = world.resource::<I18n>();
    let count = if selected == 0 {
        i18n.t("connection-create-outputs-optional")
    } else {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", selected as i64);
        i18n.t_args("connection-create-outputs-selected", &args)
    };
    let label = i18n.t(if selected == 0 {
        "connection-create-submit"
    } else {
        "connection-create-submit-with-outputs"
    });
    *world.get_mut::<Text>(summary).unwrap() = Text::new(count);
    set_button_label(world, confirm, label);
    if enabled {
        world.entity_mut(confirm).remove::<InteractionDisabled>();
    } else {
        world.entity_mut(confirm).insert(InteractionDisabled);
    }
}

fn set_button_label(world: &mut World, button: Entity, label: String) {
    if let Some(child) = world
        .get::<Children>(button)
        .and_then(|children| children.first())
        .copied()
        && let Some(mut text) = world.get_mut::<Text>(child)
    {
        *text = Text::new(label);
    }
}

fn set_error(world: &mut World, entity: Entity, error: Option<&str>) {
    let Some(error) = error else {
        world.get_mut::<Node>(entity).unwrap().display = Display::None;
        return;
    };
    let label = world.resource::<I18n>().t(error);
    *world.get_mut::<Text>(entity).unwrap() = Text::new(label);
    world.get_mut::<Node>(entity).unwrap().display = Display::Flex;
}

fn submit(world: &mut World, root: Entity) {
    let Some(form) = world
        .get::<CreateRegion>(root)
        .filter(|form| !form.busy && !form.attaching)
    else {
        return;
    };
    if world.get::<InteractionDisabled>(form.confirm).is_some() {
        return;
    }
    let Some(name) = world
        .get::<EditableText>(form.input)
        .map(|text| text.value().trim().to_owned())
        .filter(|name| !name.is_empty())
    else {
        return;
    };
    let viewer = form.viewer.or_else(|| {
        world
            .get_resource::<PlayerStateCache>()
            .and_then(|cache| cache.control_authority_snapshot.as_ref())
            .and_then(|snapshot| snapshot.local_endpoint_id)
    });
    let (existing, guided, error) = (form.created.clone(), form.guided, form.error);
    let outputs = form
        .choices
        .iter()
        .filter(|choice| world.get::<Checked>(choice.row).is_some())
        .map(|choice| choice.device.clone())
        .collect::<Vec<_>>();
    world.get_mut::<CreateRegion>(root).unwrap().busy = true;
    update_form(world, root);
    set_error(world, error, None);

    world.commands().trigger(AsyncTask::spawn(async move |sender| {
        let mut queue = CommandQueue::default();
        let created = match existing {
            Some(zone) => Ok(zone),
            None => {
                sender
                    .create_zone(CreateZoneInvoke {
                        name,
                        device_ids: Vec::new(),
                    })
                    .await
            }
        };
        let zone = match created {
            Ok(zone) => zone,
            Err(error) => {
                warn!(%error, "could not create region");
                queue.push(move |world: &mut World| failed(world, root, None, "connection-create-failed"));
                return Ok(queue);
            }
        };
        let viewer = if guided && viewer.is_none() {
            match sender
                .get_zone_control_plane_snapshot(GetZoneControlPlaneSnapshotInvoke)
                .await
            {
                Ok(snapshot) if snapshot.authority.local_endpoint_id.is_some() => snapshot.authority.local_endpoint_id,
                result => {
                    if let Err(error) = result {
                        warn!(%error, "could not resolve the region host");
                    }
                    queue.push(move |world: &mut World| failed(world, root, Some(zone), "connection-create-failed"));
                    return Ok(queue);
                }
            }
        } else {
            viewer
        };
        queue.push(move |world: &mut World| finish_creation(world, root, zone, viewer, guided, outputs));
        Ok(queue)
    }));
}

fn failed(world: &mut World, root: Entity, zone: Option<ZoneId>, key: &'static str) {
    let Some(mut form) = world.get_mut::<CreateRegion>(root) else {
        return;
    };
    form.created = zone;
    form.busy = false;
    let error = form.error;
    if form.created.is_some() {
        let input = form.input;
        world.entity_mut(input).insert(InteractionDisabled);
    }
    update_form(world, root);
    set_error(world, error, Some(key));
}

fn finish_creation(
    world: &mut World,
    root: Entity,
    zone: ZoneId,
    viewer: Option<EndpointId>,
    guided: bool,
    outputs: Vec<AudioDeviceInfoSerializable>,
) {
    if guided && let Some(viewer) = viewer {
        world.trigger(SyncRegionCreated(ZoneTarget {
            zone_id: zone.clone(),
            host_endpoint_id: viewer,
        }));
    }
    let selected = outputs.iter().map(|output| output.id.clone()).collect::<Vec<_>>();
    if selected.is_empty() {
        close_if_active(world, root);
        return;
    }
    // Submitted selections continue through the regular owner even if the user closes the form.
    begin_created_zone_outputs(world, &zone, &selected);
    let Some(form) = world.get::<CreateRegion>(root) else {
        return;
    };
    let Some(viewer) = viewer else { return };
    let (list, input, summary, confirm, cancel) = (form.options, form.input, form.summary, form.confirm, form.cancel);
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    world.entity_mut(input).insert(InteractionDisabled);
    world.entity_mut(list).despawn_children();
    let choices = outputs
        .into_iter()
        .filter_map(|device| {
            let row = spawn_native_add_device_badge(
                world,
                viewer,
                device.clone(),
                zone.clone(),
                icons.clone(),
                i18n.clone(),
                None,
            )?;
            world.entity_mut(row).insert(ChildOf(list));
            Some(OutputChoice { row, device })
        })
        .collect();
    ui_widget::focus::leave_subtree(world, confirm, cancel);
    world.entity_mut(confirm).despawn();
    set_button_label(world, cancel, i18n.t("connection-create-continue-later"));
    *world.get_mut::<Text>(summary).unwrap() = Text::new(i18n.t("connection-create-outputs-progress"));
    let mut form = world.get_mut::<CreateRegion>(root).unwrap();
    form.attaching = true;
    form.created = Some(zone);
    form.choices = choices;
}

fn on_zone_list(event: On<ZoneListChanged>, forms: Query<&CreateRegion>, mut commands: Commands) {
    for form in &forms {
        if !form.attaching {
            continue;
        }
        let Some(zone) = event.zones.iter().find(|zone| Some(&zone.id) == form.created.as_ref()) else {
            continue;
        };
        for choice in &form.choices {
            if zone.devices.contains(&choice.device.id) {
                commands.entity(choice.row).insert(CreatedZoneOutputAttached);
            } else {
                commands.entity(choice.row).remove::<CreatedZoneOutputAttached>();
            }
        }
    }
}

fn close_after_all_outputs(
    overlays: Option<Res<ds::OpenOverlays>>,
    requests: Option<Res<AddDeviceRequests>>,
    forms: Query<&CreateRegion>,
    attached: Query<(), With<CreatedZoneOutputAttached>>,
    mut commands: Commands,
) {
    let (Some(root), Some(requests)) = (overlays.and_then(|overlays| overlays.top()), requests) else {
        return;
    };
    let Ok(form) = forms.get(root) else { return };
    let Some(zone) = form.created.as_ref().filter(|_| form.attaching) else {
        return;
    };
    if !form.choices.is_empty()
        && form
            .choices
            .iter()
            .all(|choice| attached.contains(choice.row) || requests.confirmed(zone, &choice.device.id))
    {
        commands.trigger(ds::RequestClose { source: root });
        if let Some(assignment) = form.assignment
            && form
                .choices
                .iter()
                .any(|choice| form.preferred.as_ref() == Some(&choice.device.id))
        {
            commands.trigger(ds::RequestClose { source: assignment });
        }
    }
}

fn close_if_active(world: &mut World, root: Entity) {
    if world.get_resource::<ds::OpenOverlays>().and_then(ds::OpenOverlays::top) == Some(root) {
        world.trigger(ds::RequestClose { source: root });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invoke_sender::InvokeSender;
    use lianyin_share::structs::invoke::Ivk;

    #[derive(Resource, Default)]
    struct Submitted(Option<AsyncTask>);

    #[tokio::test]
    async fn retrying_sync_after_region_creation_reuses_the_created_region() {
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"))
            .init_resource::<Submitted>()
            .add_observer(|mut task: On<AsyncTask>, mut submitted: ResMut<Submitted>| {
                submitted.0 = Some(AsyncTask(task.0.take()));
            });
        let world = app.world_mut();
        let input = world.spawn(EditableText::new("Living room")).id();
        let options = world.spawn_empty().id();
        let summary = world.spawn(Text::default()).id();
        let error = world.spawn((Text::default(), Node::default())).id();
        let confirm = world.spawn_empty().id();
        let cancel = world.spawn_empty().id();
        let root = world
            .spawn(CreateRegion {
                input,
                options,
                summary,
                error,
                confirm,
                cancel,
                preferred: None,
                assignment: None,
                viewer: None,
                guided: true,
                busy: true,
                created: None,
                choices: Vec::new(),
                attaching: false,
            })
            .id();
        failed(
            world,
            root,
            Some("created-zone".into()),
            "settings-audio-zone-guided-mode-failed",
        );
        submit(world, root);
        world.flush();

        let task = world.resource_mut::<Submitted>().0.take().unwrap().0.unwrap();
        let (ivk_tx, mut receiver) = tokio::sync::mpsc::channel(1);
        let run = tokio::spawn(task(InvokeSender { ivk_tx }));
        let Ivk::GetZoneControlPlaneSnapshot(reply, _) = receiver.recv().await.unwrap() else {
            panic!("retry should read authority for the existing region, without creating another one");
        };
        reply.send(Err(anyhow::anyhow!("authority unavailable"))).unwrap();
        run.await.unwrap().unwrap().apply(world);
        assert_eq!(
            world.get::<CreateRegion>(root).unwrap().created.as_deref(),
            Some("created-zone")
        );
        assert!(!world.get::<CreateRegion>(root).unwrap().busy);
    }
}
