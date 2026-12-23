//! Display locally known assignments immediately, then fill each joined region in place.
use super::*;
use bevy_flair::prelude::ClassList;
use ui_widget::design_system as ds;

#[derive(Component, Clone)]
pub(super) struct DeviceUsageRow {
    device_id: String,
    output_add_owner: Option<Entity>,
    default_zone: Option<ZoneTarget>,
    viewer: EndpointId,
}

#[derive(Component)]
struct UsageStatus {
    pending: usize,
    found: bool,
    unavailable: bool,
}

pub(crate) fn device_usage_row(
    device_id: String,
    label: String,
    output_add_owner: Option<Entity>,
    default_zone: Option<ZoneTarget>,
    viewer: EndpointId,
) -> impl Bundle {
    (
        DeviceUsageRow {
            device_id,
            output_add_owner,
            default_zone,
            viewer,
        },
        ClassList::new("output-zone-list"),
        bevy::ui::Node {
            flex_direction: bevy::ui::FlexDirection::Column,
            ..Default::default()
        },
        children![caption(label)],
    )
}

pub(super) fn load_device_usage(ev: On<Add<DeviceUsageRow>>, rows: Query<&DeviceUsageRow>, mut commands: Commands) {
    let entity = ev.entity;
    let Ok(row) = rows.get(entity) else { return };
    commands.trigger(read_device_usage(entity, row.device_id.clone(), None));
}

fn read_device_usage(entity: Entity, device_id: String, retry: Option<Entity>) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let usage = ivk
            .get_device_zone_usage(GetDeviceZoneUsageInvoke {
                device_id,
                scope: DeviceZoneUsageScope::Local,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Some(button) = retry {
                if usage.is_err() {
                    if let Ok(mut button) = world.get_entity_mut(button) {
                        button.remove::<bevy::ui::InteractionDisabled>();
                    }
                    return;
                }
                super::dialog_surface::prepare_subtree_removal(world, entity);
            }
            show_known_usage(world, entity, usage.ok());
        });
        Ok(cq)
    })
}

fn add_links(world: &mut World, parent: Entity, zones: Vec<ZoneSummary>, viewer: EndpointId) {
    let i18n = world.resource::<I18n>().clone();
    let icons = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.clone());
    for zone in zones {
        let host = if zone.target.host_endpoint_id == viewer {
            Some(i18n.t("settings-audio-zone-local-host"))
        } else {
            crate::emit_handler::current_discovered_clients(world)
                .and_then(|clients| {
                    clients
                        .iter()
                        .find(|client| client.endpoint_id == zone.target.host_endpoint_id.to_string())
                })
                .map(|client| format!("{} {}", i18n.t("zone-clients-host"), discovered_client_name(client)))
        };
        world.entity_mut(parent).with_child(device_zone_usage_link(
            zone.target,
            zone.name,
            host,
            icons.clone(),
            &i18n,
        ));
    }
}

fn show_known_usage(world: &mut World, root: Entity, usage: Option<DeviceZoneUsage>) {
    let Some(row) = world.get::<DeviceUsageRow>(root).cloned() else {
        return;
    };
    world.entity_mut(root).despawn_children();
    let i18n = world.resource::<I18n>().clone();
    let mut usage = usage.unwrap_or(DeviceZoneUsage {
        zones: vec![],
        unavailable: true,
        pending: vec![],
    });
    if let Some(target) = row
        .default_zone
        .filter(|target| !usage.zones.iter().any(|zone| &zone.target == target))
    {
        usage.zones.insert(
            0,
            ZoneSummary {
                target,
                name: i18n.t("settings-audio-zone-default-badge"),
            },
        );
    }
    let found = !usage.zones.is_empty();
    add_links(world, root, usage.zones, row.viewer);
    // Each host owns its own slot. A late reply can never replace a known row
    // or apply to a different device after this dialog is rebuilt.
    let requests: Vec<_> = usage
        .pending
        .into_iter()
        .map(|target| {
            let slot = world
                .spawn((
                    bevy::ui::Node {
                        flex_direction: bevy::ui::FlexDirection::Column,
                        ..Default::default()
                    },
                    ChildOf(root),
                ))
                .id();
            (target, slot)
        })
        .collect();
    let footer = world
        .spawn((
            UsageStatus {
                pending: requests.len(),
                found,
                unavailable: usage.unavailable,
            },
            ClassList::new("output-zone-status"),
            Node::default(),
            ChildOf(root),
        ))
        .id();
    render_usage_status(world, root, footer, row.output_add_owner);
    for (target, slot) in requests {
        let device_id = row.device_id.clone();
        world.trigger(AsyncTask::spawn(async move |ivk| {
            let result = ivk
                .get_device_zone_usage(GetDeviceZoneUsageInvoke {
                    device_id,
                    scope: DeviceZoneUsageScope::Joined(target),
                })
                .await;
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                let Some(mut status) = world.get_mut::<UsageStatus>(footer) else {
                    return;
                };
                status.pending -= 1;
                let zones = match result {
                    Ok(read) => {
                        status.unavailable |= read.unavailable;
                        read.zones
                    }
                    Err(_) => {
                        status.unavailable = true;
                        Vec::new()
                    }
                };
                status.found |= !zones.is_empty();
                add_links(world, slot, zones, row.viewer);
                render_usage_status(world, root, footer, row.output_add_owner);
            });
            Ok(cq)
        }));
    }
}

fn render_usage_status(world: &mut World, root: Entity, footer: Entity, owner: Option<Entity>) {
    let status = world.get::<UsageStatus>(footer).unwrap();
    let (pending, found, unavailable) = (status.pending, status.found, status.unavailable);
    let i18n = world.resource::<I18n>().clone();
    let mut row = world.entity_mut(footer);
    row.despawn_children();
    if pending > 0 {
        row.with_child(caption(i18n.t("zone-clients-usage-loading")));
    } else if unavailable {
        row.with_child(ds::wrapping_label(
            i18n.t("zone-clients-usage-unavailable"),
            "output-zone-notice",
        ));
        row.with_child((
            ds::touch_button(i18n.t("zone-clients-refresh"), ds::ButtonKind::Secondary, None),
            bevy::ui_widgets::observe(
                move |event: On<TapActivate>,
                      rows: Query<&DeviceUsageRow>,
                      disabled: Query<(), With<bevy::ui::InteractionDisabled>>,
                      mut commands: Commands| {
                    let Ok(row) = rows.get(root) else { return };
                    let button = event.entity;
                    if disabled.contains(button) {
                        return;
                    }
                    commands.entity(button).insert(bevy::ui::InteractionDisabled);
                    commands.trigger(read_device_usage(root, row.device_id.clone(), Some(button)));
                },
            ),
        ));
    } else if !found {
        row.with_child(ds::wrapping_label(
            i18n.t("zone-clients-usage-empty"),
            "output-status-note",
        ));
        if let Some(owner) = owner {
            row.with_child(crate::ui::view::settings::output_add_to_zone_button(owner, &i18n));
        }
    }
}

fn device_zone_usage_link(
    target: ZoneTarget,
    name: String,
    host: Option<String>,
    icons: Option<crate::plugin::svg_icon::SvgIconsArc>,
    i18n: &I18n,
) -> impl Bundle + use<> {
    let (button, hovered, tab, mut classes) = ds::button_root(ds::ButtonKind::Ghost);
    classes.add("output-zone-link");
    let view = i18n.t("button-view");
    (
        button,
        hovered,
        tab,
        classes,
        Node::default(),
        Children::spawn(SpawnWith(move |row: &mut RelatedSpawner<ChildOf>| {
            if let Some(icons) = &icons {
                row.spawn(ds::button_icon(icons.radio()));
            }
            row.spawn(ds::choice_copy(name, host.unwrap_or_default()));
            row.spawn((
                Text::new(view),
                ClassList::new("output-zone-view"),
                bevy::picking::Pickable::IGNORE,
            ));
            if let Some(icons) = &icons {
                row.spawn(ds::button_icon(icons.chevron_right()));
            }
        })),
        observe(move |event: On<TapActivate>, mut commands: Commands| {
            commands.trigger(OpenZoneMemberDetails {
                target: target.clone(),
                above: true,
                source: Some(event.event_target()),
            });
        }),
    )
}
