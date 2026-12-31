//! Local membership roster and independent per-target display reads.
use super::*;
use crate::ui::widget::zone_popup;

pub(super) fn register(app: &mut App) {
    app.add_observer(refresh_section)
        .add_observer(|_: On<Add<JoinedZoneManagement>>, mut commands: Commands| {
            commands.trigger(RefreshZoneClientMembers);
        });
}

pub(super) fn joined_host_directory(clients: &[DiscoveredClientInfo]) -> HashMap<EndpointId, (String, bool)> {
    clients
        .iter()
        .filter_map(|client| {
            Some((
                client.endpoint_id.parse().ok()?,
                (discovered_client_name(client).to_owned(), client.is_reachable),
            ))
        })
        .collect()
}

pub(super) fn relationship_epoch_changed(state: &ZoneClientUiState, clients: &[DiscoveredClientInfo]) -> bool {
    state.joined.as_ref().is_some_and(|joined| {
        joined.iter().any(|entry| {
            clients.iter().any(|client| {
                client.endpoint_id.parse::<EndpointId>().ok() == Some(entry.target.host_endpoint_id)
                    && client.relationship_view.facts.relationship_epoch != entry.relationship_epoch
            })
        })
    })
}

pub(super) fn invalidate(state: &mut ZoneClientUiState) {
    state.joined = None;
    state.dirty = state.in_flight.is_some();
    state.generation = Uuid::new_v4();
}

pub(crate) fn joined_viewer(world: &World) -> Option<EndpointId> {
    world
        .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()?
        .control_authority_snapshot
        .as_ref()?
        .local_endpoint_id
}

fn render_joined_sections(world: &mut World, viewer: Option<EndpointId>) {
    let Some(mut joined) = world.resource::<ZoneClientUiState>().joined.clone() else {
        return;
    };
    // The overview can keep a stopped observation for its name. Quick
    // controls separately require a current publication.
    let mut retained = HashMap::new();
    if let Some(cache) = world.get_resource::<crate::ui::player_state_cache::PlayerStateCache>() {
        let state = world.resource::<ZoneClientUiState>();
        for entry in &joined {
            let target = &entry.target;
            if let Some(snapshot) = cache.observed_snapshot_handle(target)
                && (cache.current_shared_observation_generation(target).is_some()
                    || cache.shared_observation_stopped(target)
                        && state
                            .name_publications
                            .get(target)
                            .is_none_or(|previous| previous.accepts_observation(cache.view_publication(snapshot))))
            {
                retained.insert(target.clone(), Arc::clone(snapshot));
            }
        }
    }
    update_joined_names(world, &mut joined, &retained);

    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<I18n>().clone();
    let names = joined_host_directory(crate::emit_handler::current_discovered_clients(world).unwrap_or_default());
    let sections = world
        .query_filtered::<(Entity, Has<JoinedZoneManagement>), Or<(With<ZoneClientMembersSection>, With<JoinedZoneManagement>)>>()
        .iter(world)
        .collect::<Vec<_>>();
    let quick_visible = viewer.is_some() && quick_joined_surface_visible(world);
    for (entity, management) in sections {
        if management {
            presentation::reconcile(world, entity, &joined, &names, &retained, &icons, &i18n);
        } else if quick_visible
            && let Some(viewer) = viewer
            && world
                .get::<zone_popup::native::ZoneListOwner>(entity)
                .is_none_or(|owner| zone_popup::surface::shown(world, owner.0))
        {
            presentation::reconcile_quick(world, entity, viewer, &joined, &names, &icons);
        }
    }
}

fn quick_joined_surface_visible(world: &mut World) -> bool {
    world
        .query_filtered::<&Visibility, With<zone_popup::NativeZoneSurface>>()
        .iter(world)
        .any(|visibility| *visibility != Visibility::Hidden)
}

#[derive(Component)]
struct RosterRetry;

// Keep known rows during a refresh. An initial error needs a visible action
// even though the empty "joined" group normally stays hidden.
fn update_joined_roster_status(world: &mut World, failed: bool) {
    use crate::ui::view::connection::{action_row_with_status, update_action_row};
    let sections: Vec<_> = world
        .query_filtered::<Entity, With<JoinedZoneManagement>>()
        .iter(world)
        .collect();
    for section in sections {
        let existing = world.get::<Children>(section).and_then(|rows| rows.first().copied());
        let i18n = world.resource::<I18n>();
        if let Some(row) = existing {
            if world.get::<RosterRetry>(row).is_some() {
                let label = i18n.t(if failed {
                    "zone-clients-refresh"
                } else {
                    "zone-clients-loading"
                });
                let status = failed.then(|| i18n.t("zone-clients-unavailable"));
                update_action_row(world, row, label, status);
                ui_widget::design_system::set_disabled(world, row, !failed);
            }
        } else if failed {
            let icons = &world.resource::<ResSvgIcons>().icons;
            let row = action_row_with_status(
                i18n.t("zone-clients-refresh"),
                Some(i18n.t("zone-clients-unavailable")),
                icons.refresh_cw(),
                icons,
                observe(|_: On<TapActivate>, mut commands: Commands| commands.trigger(RefreshZoneClientMembers)),
            );
            world.spawn((ChildOf(section), RosterRetry, row));
            presentation::set_group_visible(world, section, true);
        }
    }
}

pub(super) fn refresh_section(_: On<RefreshZoneClientMembers>, mut commands: Commands) {
    commands.queue(refresh_joined_sections);
}

fn refresh_joined_sections(world: &mut World) {
    if world
        .query_filtered::<Entity, With<JoinedZoneManagement>>()
        .iter(world)
        .next()
        .is_none()
        && !quick_joined_surface_visible(world)
    {
        return;
    }
    render_joined_sections(world, joined_viewer(world));
    let mut state = world.resource_mut::<ZoneClientUiState>();
    if state.in_flight.is_some() {
        return;
    }
    let request = Uuid::new_v4();
    state.in_flight = Some(request);
    update_joined_roster_status(world, false);
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let loaded = ivk.get_joined_zones().await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let mut state = world.resource_mut::<ZoneClientUiState>();
            if state.in_flight != Some(request) {
                return;
            }
            state.in_flight = None;
            if std::mem::take(&mut state.dirty) {
                world.commands().trigger(RefreshZoneClientMembers);
                return;
            }
            let joined = match loaded {
                Ok(value) => value,
                Err(error) => {
                    warn!(%error, "joined Zone refresh failed; retaining content");
                    update_joined_roster_status(world, true);
                    return;
                }
            };
            state
                .joined_names
                .retain(|target, _| joined.iter().any(|entry| &entry.target == target));
            state
                .name_publications
                .retain(|target, _| joined.iter().any(|entry| &entry.target == target));
            let changed = state.joined.as_ref() != Some(&joined);
            if changed {
                state.generation = Uuid::new_v4();
                state.joined = Some(joined.clone());
            }
            let generation = state.generation;
            let load_client_names =
                !joined.is_empty() && crate::emit_handler::current_discovered_clients(world).is_none();
            let viewer = joined_viewer(world);
            render_joined_sections(world, viewer);
            if changed {
                world.trigger(JoinedZoneRosterChanged);
            }
            if load_client_names {
                crate::emit_handler::request_client_snapshot(&mut world.commands());
            }
            if viewer.is_none() && !joined.is_empty() && quick_joined_surface_visible(world) {
                world.trigger(AsyncTask::spawn(async move |ivk| {
                    let viewer = ivk.get_local_identity().await?.public_key.parse()?;
                    let mut cq = CommandQueue::default();
                    cq.push(move |world: &mut World| render_joined_sections(world, Some(viewer)));
                    Ok(cq)
                }));
            }
            load_joined_section_details(world, generation, joined);
        });
        Ok(cq)
    }));
}

fn load_joined_section_details(world: &mut World, generation: Uuid, joined: Vec<JoinedZoneTarget>) {
    let i18n = world.resource::<I18n>().clone();
    if world
        .query_filtered::<Entity, With<JoinedZoneManagement>>()
        .iter(world)
        .next()
        .is_some()
    {
        let request = Uuid::new_v4();
        world.resource_mut::<ZoneClientUiState>().pending_read = request;
        let i18n = i18n.clone();
        world.trigger(AsyncTask::spawn(async move |ivk| {
            let requests = ivk.get_pending_zone_joins().await?;
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                let state = world.resource::<ZoneClientUiState>();
                if state.generation != generation || state.pending_read != request {
                    return;
                }
                let sections: Vec<_> = world.query::<&JoinedZoneManagement>().iter(world).copied().collect();
                let viewer = joined_viewer(world);
                let (incoming, outgoing): (Vec<_>, Vec<_>) = requests
                    .into_iter()
                    .filter(ZoneJoinRequest::is_pending)
                    .partition(|request| viewer.is_some_and(|viewer| request.needs_decision(viewer)));
                for management in sections {
                    if let Some(viewer) = viewer {
                        presentation::reconcile_pending(world, management, &incoming, Some(&viewer), &i18n);
                        world.trigger(IncomingZoneRequestsChanged {
                            list: management.incoming_requests,
                            count: incoming.len(),
                        });
                    }
                    presentation::reconcile_pending(world, management, &outgoing, None, &i18n);
                }
            });
            Ok(cq)
        }));
    }
    for entry in joined {
        let read_start = world
            .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
            .map(|cache| cache.view_read_start(&entry.target))
            .unwrap_or_default();
        let i18n = i18n.clone();
        world.trigger(AsyncTask::spawn(async move |ivk| {
            let snapshot = ivk
                .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke {
                    target: entry.target.clone(),
                })
                .await;
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                if world.resource::<ZoneClientUiState>().generation != generation {
                    return;
                }
                if let Ok(snapshot) = snapshot {
                    presentation::apply_read(world, &entry, Arc::new(snapshot), read_start, &i18n);
                }
            });
            Ok(cq)
        }));
    }
}
