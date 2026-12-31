//! Stable joined cards. Only displayed facts participate in refreshes.
use super::*;
use crate::plugin::svg_icon::SvgIconsArc;
use crate::ui::playback_projection::outputs::OutputSummary;
use lianyin_share::structs::player_state::PlaybackState;
use ui_widget::retained;

#[derive(Clone, PartialEq)]
struct CardSnapshot {
    publication: crate::ui::player_state_cache::SharedViewPublication,
    name: String,
    caller_capabilities: ZoneCapabilities,
    outputs: OutputSummary,
    playing: bool,
}
impl CardSnapshot {
    fn matches(&self, snapshot: &ZoneSharedSnapshot) -> bool {
        self.name == snapshot.name
            && self.caller_capabilities == snapshot.caller_capabilities
            && self.outputs == OutputSummary::from_shared(snapshot)
            && self.playing == (snapshot.player.playback_state == Some(PlaybackState::Playing))
    }
}
impl From<&ZoneSharedSnapshot> for CardSnapshot {
    fn from(snapshot: &ZoneSharedSnapshot) -> Self {
        Self {
            publication: crate::ui::player_state_cache::SharedViewPublication {
                epoch: snapshot.host_runtime_epoch,
                revision: snapshot.snapshot_revision,
                observation_generation: 0,
            },
            name: snapshot.name.clone(),
            caller_capabilities: snapshot.caller_capabilities,
            outputs: OutputSummary::from_shared(snapshot),
            playing: snapshot.player.playback_state == Some(PlaybackState::Playing),
        }
    }
}

#[derive(Component)]
struct JoinedCard {
    entry: JoinedZoneTarget,
    host: String,
    reachable: Option<bool>,
    title: Entity,
    snapshot: Option<CardSnapshot>,
}

#[derive(Component)]
struct PendingJoinRow {
    request: ZoneJoinRequest,
    open_clients: bool,
}

fn open_pending(event: On<TapActivate>, rows: Query<&PendingJoinRow>, mut commands: Commands) {
    let Ok(row) = rows.get(event.entity) else { return };
    if row.open_clients {
        commands.trigger(OpenClientTab(row.request.target.clone(), Some(event.entity)));
    } else {
        commands.trigger(OpenZoneJoinProgress {
            request: row.request.clone(),
            source: event.entity,
        });
    }
}

#[cfg(test)]
mod focus_tests {
    use super::*;
    use bevy::{
        asset::AssetApp,
        input_focus::{FocusCause, InputFocus},
        ui_widgets::Button,
    };

    // T2: real card reconciliation and controls; no backend, window or user data.
    #[test]
    fn retired_overview_rows_move_only_their_own_focus_to_the_visible_overview() {
        for pending in [false, true] {
            let mut app = App::new();
            app.add_plugins((
                TaskPoolPlugin::default(),
                bevy::asset::AssetPlugin::default(),
                bevy::scene::ScenePlugin,
            ))
            .init_asset::<bevy_resvg::vector::asset::SvgAsset>()
            .init_resource::<InputFocus>();
            let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
            app.insert_resource(ResSvgIcons { icons: icons.clone() });
            let i18n = crate::i18n::build_i18n("en");
            let overview = app.world_mut().spawn(Node::default()).id();
            let mut list = || {
                let group = app.world_mut().spawn((Node::default(), ChildOf(overview))).id();
                app.world_mut().spawn((Node::default(), ChildOf(group))).id()
            };
            let section = list();
            let management = JoinedZoneManagement {
                overview,
                progress: list(),
                incoming_requests: list(),
            };
            app.world_mut().entity_mut(section).insert(management);
            let target = crate::zone_test_support::target("focus-row");
            let entry = JoinedZoneTarget {
                target: target.clone(),
                relationship_epoch: 1,
                name: "Focus row".into(),
                membership_id: Uuid::from_u128(1),
                status: JoinedZoneStatus::Joined,
            };
            let request = ZoneJoinRequest {
                invitation: false,
                initial_capabilities: Default::default(),
                output_result: None,
                request_id: Uuid::from_u128(2),
                target: target.clone(),
                zone_name: "Focus row".into(),
                client_endpoint_id: target.host_endpoint_id,
                output: None,
                host_consented: false,
                client_consented: true,
                status: ZoneJoinStatus::AwaitingConsent,
            };
            let entries = if pending { vec![] } else { vec![entry] };
            let mut requests = if pending { vec![request] } else { vec![] };
            reconcile(
                app.world_mut(),
                section,
                &entries,
                &default(),
                &default(),
                &icons,
                &i18n,
            );
            reconcile_pending(app.world_mut(), management, &requests, None, &i18n);
            app.world_mut().flush();
            let button = app
                .world_mut()
                .query_filtered::<Entity, With<Button>>()
                .iter(app.world())
                .next()
                .unwrap();
            app.world_mut()
                .resource_mut::<InputFocus>()
                .set(button, FocusCause::Navigated);
            if pending {
                requests[0].zone_name = "Renamed".into();
                reconcile_pending(app.world_mut(), management, &requests, None, &i18n);
                assert_eq!(app.world().resource::<InputFocus>().get(), Some(button));
                assert!(
                    app.world_mut()
                        .query::<&Text>()
                        .iter(app.world())
                        .any(|text| text.0 == "Renamed")
                );
            }
            reconcile(app.world_mut(), section, &[], &default(), &default(), &icons, &i18n);
            reconcile_pending(app.world_mut(), management, &[], None, &i18n);
            assert!(app.world().get_entity(button).is_err());
            assert_eq!(app.world().resource::<InputFocus>().get(), Some(overview));

            reconcile(
                app.world_mut(),
                section,
                &entries,
                &default(),
                &default(),
                &icons,
                &i18n,
            );
            reconcile_pending(app.world_mut(), management, &requests, None, &i18n);
            let outside = app.world_mut().spawn(Node::default()).id();
            app.world_mut()
                .resource_mut::<InputFocus>()
                .set(outside, FocusCause::Navigated);
            reconcile(app.world_mut(), section, &[], &default(), &default(), &icons, &i18n);
            reconcile_pending(app.world_mut(), management, &[], None, &i18n);
            assert_eq!(app.world().resource::<InputFocus>().get(), Some(outside));
        }
    }
}

pub(super) fn reconcile(
    world: &mut World,
    section: Entity,
    entries: &[JoinedZoneTarget],
    names: &HashMap<EndpointId, (String, bool)>,
    snapshots: &HashMap<ZoneTarget, Arc<ZoneSharedSnapshot>>,
    icons: &SvgIconsArc,
    i18n: &I18n,
) {
    let Some(management) = world.get::<JoinedZoneManagement>(section).copied() else {
        return;
    };
    let mut existing = retained::by_key(world, section, |card: &JoinedCard| {
        (card.entry.target.clone(), card.entry.membership_id)
    });
    let mut ordered = Vec::with_capacity(entries.len());
    for entry in entries {
        let (host, reachable) = joined_host_label(entry, names);
        let entity = if let Some(entity) = existing.remove(&(entry.target.clone(), entry.membership_id)) {
            if let Some(mut card) = world.get_mut::<JoinedCard>(entity) {
                if card.entry != *entry {
                    card.entry.clone_from(entry);
                }
                if card.host != host {
                    card.host = host;
                }
                if card.reachable.is_none() && reachable.is_some() {
                    card.reachable = reachable;
                }
            }
            entity
        } else {
            spawn_overview_card(world, section, entry.clone(), host, reachable, icons)
        };
        ordered.push(entity);
        refresh_card(
            world,
            entity,
            snapshots
                .get(&entry.target)
                .map(|snapshot| CardSnapshot::from(snapshot.as_ref()))
                .as_ref(),
            i18n,
        );
    }
    retained::sync(world, section, &ordered, management.overview);
    set_group_visible(world, section, !ordered.is_empty());
}

fn joined_host_label(entry: &JoinedZoneTarget, names: &HashMap<EndpointId, (String, bool)>) -> (String, Option<bool>) {
    names
        .get(&entry.target.host_endpoint_id)
        .map(|(name, reachable)| {
            let name = if name.is_empty() {
                peer_display_name(None, &entry.target.host_endpoint_id.to_string())
            } else {
                name.clone()
            };
            (name, Some(*reachable))
        })
        .unwrap_or_else(|| {
            (
                peer_display_name(None, &entry.target.host_endpoint_id.to_string()),
                None,
            )
        })
}

pub(super) fn refresh_joined_hosts(world: &mut World, names: &HashMap<EndpointId, (String, bool)>) {
    let i18n = world.resource::<I18n>().clone();
    let mut cards = world.query::<(Entity, &mut JoinedCard)>();
    let updates = cards
        .iter_mut(world)
        .filter_map(|(entity, mut card)| {
            let (host, reachable) = joined_host_label(&card.entry, names);
            let evidence = card.snapshot.is_none().then_some(reachable).flatten();
            if card.host == host && evidence.is_none_or(|value| card.reachable == Some(value)) {
                return None;
            }
            card.host = host;
            card.reachable = evidence.or(card.reachable);
            Some(entity)
        })
        .collect::<Vec<_>>();
    for entity in updates {
        refresh_card(world, entity, None, &i18n);
    }
}

pub(super) fn reconcile_pending(
    world: &mut World,
    management: JoinedZoneManagement,
    requests: &[ZoneJoinRequest],
    incoming_overview_viewer: Option<&EndpointId>,
    i18n: &I18n,
) {
    let section = if incoming_overview_viewer.is_some() {
        management.incoming_requests
    } else {
        management.progress
    };
    let mut existing = retained::by_key(world, section, |row: &PendingJoinRow| row.request.request_id);
    let mut ordered = Vec::with_capacity(requests.len());
    let viewer = incoming_overview_viewer
        .copied()
        .or_else(|| roster::joined_viewer(world));
    for request in requests {
        let hosted_here = viewer == Some(request.target.host_endpoint_id);
        let peer = if hosted_here {
            request.client_endpoint_id
        } else {
            request.target.host_endpoint_id
        };
        let name = invitation::peer_name(world, peer);
        let previous = existing.remove(&request.request_id);
        let open_clients = incoming_overview_viewer.is_some() && hosted_here;
        let row = if incoming_overview_viewer.is_some() {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("zone", request.zone_name.as_str());
            args.set("peer", name);
            let label = i18n.t_args(
                if hosted_here {
                    "connection-pending-zone-join"
                } else if request.invitation {
                    "zone-invite-pending"
                } else {
                    "connection-pending-provider-join"
                },
                &args,
            );
            if let Some(row) = previous {
                crate::ui::view::connection::update_action_row(world, row, label, None);
                row
            } else {
                let icons = world.resource::<ResSvgIcons>().icons.clone();
                world
                    .spawn((
                        ChildOf(section),
                        crate::ui::view::connection::action_row(label, icons.radio(), &icons, observe(open_pending)),
                    ))
                    .id()
            }
        } else {
            let row = if let Some(row) = previous {
                update_overview_row_label(world, row, request.zone_name.clone());
                row
            } else {
                let icons = world.resource::<ResSvgIcons>().icons.clone();
                spawn_overview_row(world, section, request.zone_name.clone(), &icons, observe(open_pending))
            };
            update_overview_row(world, row, name, status_label(request, hosted_here, i18n), false);
            row
        };
        if world
            .get::<PendingJoinRow>(row)
            .is_none_or(|old| old.request != *request || old.open_clients != open_clients)
        {
            world.entity_mut(row).insert(PendingJoinRow {
                request: request.clone(),
                open_clients,
            });
        }
        ordered.push(row);
    }
    retained::sync(world, section, &ordered, management.overview);
    if incoming_overview_viewer.is_none() {
        set_group_visible(world, section, !ordered.is_empty());
    }
}

pub(super) fn set_group_visible(world: &mut World, section: Entity, visible: bool) {
    if let Some(parent) = world.get::<ChildOf>(section) {
        ui_widget::design_system::set_flex_visible(world, parent.parent(), visible);
    }
}

fn spawn_overview_card(
    world: &mut World,
    parent: Entity,
    entry: JoinedZoneTarget,
    host: String,
    reachable: Option<bool>,
    icons: &SvgIconsArc,
) -> Entity {
    let target = entry.target.clone();
    let row = spawn_overview_row(
        world,
        parent,
        entry.name.clone(),
        icons,
        observe(move |event: On<TapActivate>, mut commands: Commands| {
            commands.trigger(OpenZoneMemberDetails {
                target: target.clone(),
                above: false,
                source: Some(event.entity),
            });
        }),
    );
    let Some(parts) = world.get::<OverviewZoneRowParts>(row) else {
        return row;
    };
    let title = parts.title;
    world.entity_mut(row).insert(JoinedCard {
        entry,
        host,
        reachable,
        title,
        snapshot: None,
    });
    row
}

fn refresh_overview_card(world: &mut World, entity: Entity, name: &str, snapshot: Option<&CardSnapshot>, i18n: &I18n) {
    let Some(card) = world.get::<JoinedCard>(entity) else {
        return;
    };
    let title = card.title;
    let cache = world.get_resource::<crate::ui::player_state_cache::PlayerStateCache>();
    let selected = cache.is_some_and(|cache| cache.effective_current_target() == Some(&card.entry.target));
    let unavailable = card.reachable == Some(false)
        || cache.is_some_and(|cache| cache.shared_observation_stopped(&card.entry.target));
    let view_only = snapshot.is_some_and(|snapshot| snapshot.caller_capabilities.permissions().is_empty());
    let state = if network_disabled(world) {
        Some("connection-network-unavailable")
    } else if unavailable {
        Some("settings-network-offline")
    } else if view_only {
        Some("connection-view-only")
    } else {
        snapshot.and_then(|snapshot| snapshot.outputs.region_status(snapshot.playing))
    };
    let status = if selected {
        i18n.t("connection-zone-selected")
    } else {
        state.map(|key| i18n.t(key)).unwrap_or_default()
    };
    let mut description = card.host.clone();
    if selected && let Some(state) = state {
        description.push_str(" · ");
        description.push_str(&i18n.t(state));
    }
    set_text(world, title, name.to_owned());
    update_overview_row(world, entity, description, status, selected);
    if let Some(mut card) = world.get_mut::<JoinedCard>(entity)
        && card.snapshot.as_ref() != snapshot
    {
        card.snapshot = snapshot.cloned();
    }
}

fn set_text(world: &mut World, entity: Entity, value: String) {
    if let Some(mut text) = world.get_mut::<Text>(entity) {
        if text.0 != value {
            text.0 = value;
        }
    }
}

fn refresh_card(world: &mut World, entity: Entity, snapshot: Option<&CardSnapshot>, i18n: &I18n) {
    let Some(card) = world.get::<JoinedCard>(entity) else {
        return;
    };
    let closed = world
        .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
        .is_some_and(|cache| cache.shared_observation_closed(&card.entry.target));
    let mut incoming = snapshot.cloned();
    if let Some(next) = &mut incoming {
        next.publication.observation_generation = world
            .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
            .map_or(0, |cache| cache.view_observation_generation(&card.entry.target));
    }
    let snapshot = incoming.as_ref().filter(|next| {
        card.snapshot
            .as_ref()
            .is_none_or(|current| current.publication.accepts_observation(next.publication))
    });
    let retained = (!closed && snapshot.is_none()).then(|| card.snapshot.clone()).flatten();
    let snapshot = if closed { None } else { snapshot.or(retained.as_ref()) };
    let name = snapshot
        .map(|snapshot| snapshot.name.clone())
        .unwrap_or_else(|| card.entry.name.clone());
    refresh_overview_card(world, entity, &name, snapshot, i18n);
}

pub(super) fn apply_read(
    world: &mut World,
    entry: &JoinedZoneTarget,
    snapshot: Arc<ZoneSharedSnapshot>,
    read_start: crate::ui::player_state_cache::SharedViewReadStart,
    i18n: &I18n,
) {
    if world
        .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
        .is_some_and(|cache| !cache.view_read_is_current(&entry.target, read_start))
    {
        return;
    }
    if snapshot.target != entry.target {
        return;
    }
    let viewer = world
        .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
        .and_then(|cache| cache.control_authority_snapshot.as_ref())
        .and_then(|authority| authority.local_endpoint_id);
    if viewer.is_some_and(|viewer| {
        !snapshot
            .members
            .iter()
            .any(|member| member.endpoint_id == viewer && member.membership_id == entry.membership_id)
    }) {
        return;
    }
    let accepts_read = |epoch, revision| {
        if epoch == snapshot.host_runtime_epoch {
            revision <= snapshot.snapshot_revision
        } else {
            Some(epoch) == read_start.epoch
        }
    };
    let targets = {
        let mut cards = world.query::<(Entity, &JoinedCard)>();
        cards
            .iter(world)
            .filter_map(|(entity, card)| {
                (card.entry.target == entry.target
                    && card.entry.membership_id == entry.membership_id
                    && card
                        .snapshot
                        .as_ref()
                        .is_none_or(|current| accepts_read(current.publication.epoch, current.publication.revision)))
                .then_some(entity)
            })
            .collect::<Vec<_>>()
    };
    let mut adopted = !targets.is_empty();
    let mut next = CardSnapshot::from(snapshot.as_ref());
    if let Some(cache) = world.get_resource::<crate::ui::player_state_cache::PlayerStateCache>() {
        next.publication = cache.view_publication(&snapshot);
    }
    for entity in targets {
        if let Some(mut card) = world.get_mut::<JoinedCard>(entity) {
            card.reachable = Some(true);
            card.snapshot = Some(next.clone());
        }
        refresh_card(world, entity, None, i18n);
    }
    let targets = {
        let mut cards = world.query::<(Entity, &super::super::zone_popup::RemoteQuickCard)>();
        cards
            .iter(world)
            .filter_map(|(entity, card)| {
                (card.target == entry.target
                    && card.membership_id == entry.membership_id
                    && card
                        .snapshot
                        .as_ref()
                        .is_none_or(|current| accepts_read(current.host_runtime_epoch, current.snapshot_revision)))
                .then_some(entity)
            })
            .collect::<Vec<_>>()
    };
    adopted |= !targets.is_empty();
    for entity in targets {
        if let Some(mut card) = world.get_mut::<super::super::zone_popup::RemoteQuickCard>(entity) {
            card.observation_generation = next.publication.observation_generation;
            card.snapshot = Some(Arc::clone(&snapshot));
        }
        world
            .entity_mut(entity)
            .remove::<super::super::zone_popup::RemoteQuickUnavailable>();
        super::super::zone_popup::patch_remote_quick_card(world, entity);
    }
    // Names follow the same accepted publication as the visible cards.
    if adopted
        && world
            .resource::<ZoneClientUiState>()
            .name_publications
            .get(&entry.target)
            .is_none_or(|previous| accepts_read(previous.epoch, previous.revision))
    {
        world
            .resource_mut::<ZoneClientUiState>()
            .publish_name(&entry.target, &snapshot.name, next.publication);
        let mut labels = world.query::<(&ZoneTargetName, &mut Text)>();
        for (binding, text) in labels.iter_mut(world) {
            if binding.target == entry.target {
                binding.update_text(text, &snapshot.name);
            }
        }
    }
}

pub(crate) fn refresh_joined_overview(world: &mut World) {
    let rows = world
        .query_filtered::<Entity, With<JoinedCard>>()
        .iter(world)
        .collect::<Vec<_>>();
    let i18n = world.resource::<I18n>().clone();
    for row in rows {
        refresh_card(world, row, None, &i18n);
    }
}

pub(super) fn register(app: &mut App) {
    app.add_observer(
        |_: On<crate::ui::ui_event::ControlAuthorityChanged>,
         cards: Query<Entity, With<JoinedCard>>,
         mut commands: Commands| {
            if !cards.is_empty() {
                commands.queue(refresh_joined_overview);
            }
        },
    );
    app.add_observer(
        |event: On<crate::ui::ui_event::ZoneSharedStateChanged>,
         cache: Res<crate::ui::player_state_cache::PlayerStateCache>,
         mut cards: Query<(Entity, &mut JoinedCard)>,
         i18n: Res<I18n>,
         mut commands: Commands| {
            let available = cache.shared_target_available(&event.target);
            let closed = cache.shared_observation_closed(&event.target);
            let reachable = if available {
                Some(true)
            } else if closed || cache.shared_observation_error(&event.target).is_some() {
                Some(false)
            } else {
                None
            };
            let mut updates = Vec::new();
            for (entity, mut card) in &mut cards {
                if card.entry.target != event.target {
                    continue;
                }
                let snapshot =
                    cache.observed_snapshot_after(&event.target, card.snapshot.as_ref().map(|s| s.publication));
                let changed = reachable.is_some_and(|value| card.reachable != Some(value))
                    || closed
                    || snapshot.is_some_and(|next| card.snapshot.as_ref().is_none_or(|old| !old.matches(next)));
                if let Some(snapshot) = snapshot
                    && let Some(current) = &mut card.snapshot
                {
                    current.publication = cache.view_publication(snapshot);
                }
                if !changed {
                    continue;
                }
                card.reachable = reachable.or(card.reachable);
                let next = snapshot.map(|snapshot| {
                    let mut next = CardSnapshot::from(snapshot.as_ref());
                    next.publication = cache.view_publication(snapshot);
                    next
                });
                updates.push((entity, next));
            }
            if updates.is_empty() {
                return;
            }
            let i18n = i18n.clone();
            commands.queue(move |world: &mut World| {
                for (entity, snapshot) in updates {
                    refresh_card(world, entity, snapshot.as_ref(), &i18n);
                }
            });
        },
    );
}

pub(super) fn reconcile_quick(
    world: &mut World,
    section: Entity,
    viewer: EndpointId,
    entries: &[JoinedZoneTarget],
    names: &HashMap<EndpointId, (String, bool)>,
    icons: &SvgIconsArc,
) {
    let mut existing = retained::by_key(world, section, |card: &super::super::zone_popup::RemoteQuickCard| {
        (card.target.clone(), card.membership_id)
    });
    let mut ordered = Vec::with_capacity(entries.len());
    let i18n = world.resource::<I18n>().clone();
    for entry in entries {
        let snapshot = world
            .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
            .and_then(|cache| cache.observed_snapshot_after(&entry.target, None));
        if let Some(entity) = existing.remove(&(entry.target.clone(), entry.membership_id)) {
            if snapshot.is_some() {
                super::super::zone_popup::patch_remote_quick_card(world, entity);
            }
            ordered.push(entity);
            continue;
        }
        let (host, _) = joined_host_label(entry, names);
        let entity = match world.spawn_scene(super::super::zone_popup::native::remote(
            viewer,
            entry.target.clone(),
            entry.membership_id,
            entry.name.clone(),
            host,
            snapshot.cloned(),
            icons.clone(),
            i18n.clone(),
        )) {
            Ok(entity) => entity.id(),
            Err(error) => {
                error!(?error, "could not mount joined Zone card");
                continue;
            }
        };
        ordered.push(entity);
    }
    retained::sync_with(
        world,
        section,
        &ordered,
        super::super::zone_popup::surface::prepare_subtree_removal,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_overview_and_quick_cards_reject_stale_observations() {
        // T2: actual card projection, stream observer and late typed read.
        let mut app = App::new();
        let world = app.world_mut();
        let i18n = crate::i18n::build_i18n("en");
        world.insert_resource(i18n.clone());
        let title = world.spawn(Text::new("")).id();
        let target = crate::zone_test_support::target("room");
        let card = world
            .spawn(JoinedCard {
                entry: JoinedZoneTarget {
                    target: target.clone(),
                    relationship_epoch: 1,
                    name: "Room".into(),
                    membership_id: Uuid::from_u128(1),
                    status: JoinedZoneStatus::Joined,
                },
                host: "Host".into(),
                reachable: Some(true),
                title,
                snapshot: None,
            })
            .id();
        let mut streamed = ZoneSharedSnapshot {
            target: target.clone(),
            host_runtime_epoch: Uuid::nil(),
            snapshot_revision: 3,
            input_id: 0,
            playback_intent: lianyin_share::structs::player_state::PlaybackState::Paused,
            name: "Studio".into(),
            player: Default::default(),
            sync: Default::default(),
            devices: vec!["speaker".into()],
            output_levels: Default::default(),
            output_device_names: HashMap::new(),
            members: Vec::new(),
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queues: Vec::new(),
            queue_metadata: None,
            cleanup: Vec::new(),
        };
        let mut observed = crate::ui::player_state_cache::PlayerStateCache::default();
        observed.begin_shared_observation(&target, 1);
        assert!(observed.apply_shared_snapshot(1, &streamed));
        world.insert_resource(observed);
        register(&mut app);
        app.world_mut()
            .trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
        app.update();
        let world = app.world_mut();
        assert_eq!(world.get::<Text>(title).unwrap().0, "Studio");
        world.init_resource::<ZoneClientUiState>();
        let entry = world.get::<JoinedCard>(card).unwrap().entry.clone();
        let read_start = world
            .resource::<crate::ui::player_state_cache::PlayerStateCache>()
            .view_read_start(&target);
        streamed.snapshot_revision = 2;
        streamed.name = "Room".into();
        streamed.devices = vec!["intermediate-output".into()];
        apply_read(world, &entry, Arc::new(streamed.clone()), read_start, &i18n);
        assert_eq!(world.get::<Text>(title).unwrap().0, "Studio");
        assert_eq!(
            world
                .get::<JoinedCard>(card)
                .unwrap()
                .snapshot
                .as_ref()
                .unwrap()
                .publication
                .revision,
            3
        );

        // A late read must not restore output details after membership is closed.
        let mut cache = crate::ui::player_state_cache::PlayerStateCache::default();
        assert!(cache.begin_shared_observation(&target, 1));
        assert!(cache.mark_shared_unavailable(&target, 1, ZoneAccessError::NotMember));
        world.insert_resource(cache);
        refresh_card(world, card, Some(&CardSnapshot::from(&streamed)), &i18n);
        assert!(world.get::<JoinedCard>(card).unwrap().snapshot.is_none());
        let quick = world
            .spawn((
                super::super::super::zone_popup::RemoteQuickCard {
                    observation_generation: 1,
                    viewer: target.host_endpoint_id,
                    target: target.clone(),
                    membership_id: entry.membership_id,
                    snapshot: None,
                },
                super::super::super::zone_popup::RemoteQuickUnavailable,
            ))
            .id();
        apply_read(world, &entry, Arc::new(streamed.clone()), read_start, &i18n);
        assert!(
            world
                .get::<super::super::super::zone_popup::RemoteQuickCard>(quick)
                .unwrap()
                .snapshot
                .is_none()
        );
        assert!(
            world
                .get::<super::super::super::zone_popup::RemoteQuickUnavailable>(quick)
                .is_some(),
            "a late read cannot reopen terminal membership"
        );
        assert!(
            world
                .resource_mut::<crate::ui::player_state_cache::PlayerStateCache>()
                .begin_shared_observation(&target, 2)
        );
        apply_read(world, &entry, Arc::new(streamed.clone()), read_start, &i18n);
        assert!(
            world
                .get::<super::super::super::zone_popup::RemoteQuickUnavailable>(quick)
                .is_some(),
            "Started alone does not revive an old read"
        );
        let new_read = world
            .resource::<crate::ui::player_state_cache::PlayerStateCache>()
            .view_read_start(&target);
        streamed.name = "Listening room".into();
        apply_read(world, &entry, Arc::new(streamed.clone()), new_read, &i18n);
        assert_eq!(world.get::<Text>(title).unwrap().0, "Listening room");
        assert!(
            world
                .get::<super::super::super::zone_popup::RemoteQuickUnavailable>(quick)
                .is_none(),
            "a newly qualified direct read can recover the view"
        );
    }
}
