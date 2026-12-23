//! Stable joined cards. Only displayed facts participate in refreshes.
use super::*;
use crate::plugin::svg_icon::SvgIconsArc;
use lianyin_share::structs::player_state::{DEFAULT_ZONE_ID, PlaybackState};

#[derive(Clone, PartialEq)]
struct CardSnapshot {
    publication: crate::ui::player_state_cache::SharedViewPublication,
    name: String,
    caller_capabilities: ZoneCapabilities,
    devices: Vec<String>,
    playing: bool,
}
impl CardSnapshot {
    fn matches(&self, snapshot: &ZoneSharedSnapshot) -> bool {
        self.name == snapshot.name
            && self.caller_capabilities == snapshot.caller_capabilities
            && self.devices == snapshot.devices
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
            devices: snapshot.devices.clone(),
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
struct PendingJoinRow(ZoneJoinRequest);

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
    fn retired_overview_rows_move_only_their_own_focus_to_section() {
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
            let section = app.world_mut().spawn(Node::default()).id();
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
            let requests = if pending { vec![request] } else { vec![] };
            reconcile(
                app.world_mut(),
                section,
                &entries,
                &default(),
                &default(),
                &icons,
                &i18n,
            );
            reconcile_pending(app.world_mut(), section, &requests, None, &i18n);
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
            reconcile(app.world_mut(), section, &[], &default(), &default(), &icons, &i18n);
            reconcile_pending(app.world_mut(), section, &[], None, &i18n);
            assert!(app.world().get_entity(button).is_err());
            assert_eq!(app.world().resource::<InputFocus>().get(), Some(section));

            reconcile(
                app.world_mut(),
                section,
                &entries,
                &default(),
                &default(),
                &icons,
                &i18n,
            );
            reconcile_pending(app.world_mut(), section, &requests, None, &i18n);
            let outside = app.world_mut().spawn(Node::default()).id();
            app.world_mut()
                .resource_mut::<InputFocus>()
                .set(outside, FocusCause::Navigated);
            reconcile(app.world_mut(), section, &[], &default(), &default(), &icons, &i18n);
            reconcile_pending(app.world_mut(), section, &[], None, &i18n);
            assert_eq!(app.world().resource::<InputFocus>().get(), Some(outside));
        }
    }
}

pub(super) fn reconcile(
    world: &mut World,
    section: Entity,
    entries: &[JoinedZoneTarget],
    names: &HashMap<EndpointId, (String, bool)>,
    snapshots: &HashMap<ZoneTarget, ZoneSharedSnapshot>,
    icons: &SvgIconsArc,
    i18n: &I18n,
) {
    let focus_fallback = joined_focus_fallback(world, section);
    let existing: Vec<_> = world
        .query::<(Entity, &ChildOf, &JoinedCard)>()
        .iter(world)
        .filter(|(_, parent, _)| parent.parent() == section)
        .map(|(entity, _, card)| (entity, card.entry.target.clone(), card.entry.membership_id))
        .collect();
    for (entity, target, membership) in &existing {
        if !entries
            .iter()
            .any(|entry| &entry.target == target && entry.membership_id == *membership)
        {
            ui_widget::focus::leave_subtree(world, *entity, focus_fallback);
            world.entity_mut(*entity).despawn();
        }
    }
    for entry in entries {
        let (host, reachable) = joined_host_label(entry, names);
        let entity = if let Some((entity, _, _)) = existing
            .iter()
            .find(|(_, target, membership)| target == &entry.target && *membership == entry.membership_id)
        {
            if let Some(mut card) = world.get_mut::<JoinedCard>(*entity) {
                card.entry = entry.clone();
                card.host = host;
                if card.reachable.is_none() {
                    card.reachable = reachable;
                }
            }
            *entity
        } else {
            spawn_overview_card(world, section, entry.clone(), host, reachable, icons)
        };
        refresh_card(
            world,
            entity,
            snapshots.get(&entry.target).map(CardSnapshot::from).as_ref(),
            i18n,
        );
    }
    update_overview_group_visibility(world, section);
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
    section: Entity,
    requests: &[ZoneJoinRequest],
    incoming_overview_viewer: Option<&EndpointId>,
    i18n: &I18n,
) {
    let focus_fallback = joined_focus_fallback(world, section);
    let pending: Vec<_> = world
        .query::<(Entity, &ChildOf, &PendingJoinRow)>()
        .iter(world)
        .filter(|(_, parent, _)| parent.parent() == section)
        .map(|(entity, _, row)| (entity, row.0.clone()))
        .collect();
    for (entity, old) in &pending {
        if !requests.iter().any(|request| request.is_pending() && request == old) {
            ui_widget::focus::leave_subtree(world, *entity, focus_fallback);
            world.entity_mut(*entity).despawn();
        }
    }
    for request in requests.iter().filter(|request| request.is_pending()) {
        if pending.iter().any(|(_, old)| old == request) {
            continue;
        }
        let request = request.clone();
        if let Some(viewer) = incoming_overview_viewer {
            let icons = world.resource::<ResSvgIcons>().icons.clone();
            let hosted_here = &request.target.host_endpoint_id == viewer;
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("zone", request.zone_name.as_str());
            args.set(
                "peer",
                invitation::peer_name(
                    world,
                    if hosted_here {
                        request.client_endpoint_id
                    } else {
                        request.target.host_endpoint_id
                    },
                ),
            );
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
            let action_request = request.clone();
            world.spawn((
                ChildOf(section),
                PendingJoinRow(request),
                crate::ui::view::connection::action_row(
                    label,
                    icons.radio(),
                    &icons,
                    observe(move |event: On<TapActivate>, mut commands: Commands| {
                        if hosted_here {
                            commands.trigger(OpenClientTab(action_request.target.clone(), Some(event.event_target())));
                        } else {
                            commands.trigger(OpenZoneJoinProgress {
                                request: action_request.clone(),
                                source: event.entity,
                            });
                        }
                    }),
                ),
            ));
        } else {
            let icons = world.resource::<ResSvgIcons>().icons.clone();
            let action_request = request.clone();
            let row = spawn_overview_row(
                world,
                section,
                request.zone_name.clone(),
                &icons,
                observe(move |event: On<TapActivate>, mut commands: Commands| {
                    commands.trigger(OpenZoneJoinProgress {
                        request: action_request.clone(),
                        source: event.entity,
                    });
                }),
            );
            let host = roster::joined_viewer(world) == Some(request.target.host_endpoint_id);
            let peer = if host {
                request.client_endpoint_id
            } else {
                request.target.host_endpoint_id
            };
            let name = invitation::peer_name(world, peer);
            let status = status_label(&request, host, i18n);
            update_overview_row(world, row, name, status, false);
            world.entity_mut(row).insert(PendingJoinRow(request));
        }
    }
    if incoming_overview_viewer.is_none() {
        update_overview_group_visibility(world, section);
    }
}

fn joined_focus_fallback(world: &World, section: Entity) -> Entity {
    if world.get::<JoinedZoneManagement>(section).is_none() {
        return section;
    }
    world
        .get::<ChildOf>(section)
        .and_then(|group| world.get::<ChildOf>(group.parent()))
        .map(ChildOf::parent)
        .unwrap_or(section)
}

fn update_overview_group_visibility(world: &mut World, section: Entity) {
    let populated = world.get::<Children>(section).is_some_and(|children| {
        children
            .iter()
            .any(|child| world.get::<JoinedCard>(child).is_some() || world.get::<PendingJoinRow>(child).is_some())
    });
    let group = world.get::<ChildOf>(section).map(ChildOf::parent);
    if let Some(mut node) = group.and_then(|group| world.get_mut::<Node>(group)) {
        let display = if populated { Display::Flex } else { Display::None };
        if node.display != display {
            node.display = display;
        }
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
    } else if card.entry.target.zone_id != DEFAULT_ZONE_ID
        && snapshot.is_some_and(|snapshot| snapshot.devices.is_empty())
    {
        Some("connection-no-output")
    } else if snapshot.is_some_and(|snapshot| snapshot.playing) {
        Some("player-playing")
    } else {
        None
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
    snapshot: Option<&ZoneSharedSnapshot>,
    read_start: crate::ui::player_state_cache::SharedViewReadStart,
    i18n: &I18n,
) {
    if world
        .get_resource::<crate::ui::player_state_cache::PlayerStateCache>()
        .is_some_and(|cache| !cache.view_read_is_current(&entry.target, read_start))
    {
        return;
    }
    let Some(snapshot) = snapshot.filter(|snapshot| snapshot.target == entry.target) else {
        return;
    };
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
    let mut next = CardSnapshot::from(snapshot);
    if let Some(cache) = world.get_resource::<crate::ui::player_state_cache::PlayerStateCache>() {
        next.publication = cache.view_publication(snapshot);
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
            card.snapshot = Some(std::sync::Arc::new(snapshot.clone()));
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
                    let mut next = CardSnapshot::from(snapshot);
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

#[derive(Component)]
struct QuickCardIdentity(ZoneTarget, Uuid);

pub(super) fn reconcile_quick(
    world: &mut World,
    section: Entity,
    viewer: EndpointId,
    entries: &[JoinedZoneTarget],
    names: &HashMap<EndpointId, (String, bool)>,
    snapshots: &HashMap<ZoneTarget, ZoneSharedSnapshot>,
    icons: &SvgIconsArc,
) {
    let existing: Vec<_> = world
        .query::<(Entity, &ChildOf, &QuickCardIdentity)>()
        .iter(world)
        .filter(|(_, parent, _)| parent.parent() == section)
        .map(|(entity, _, key)| (entity, key.0.clone(), key.1))
        .collect();
    for (entity, target, membership) in &existing {
        if !entries
            .iter()
            .any(|entry| &entry.target == target && entry.membership_id == *membership)
        {
            super::super::zone_popup::surface::retire_subtree(world, *entity);
            continue;
        }
        if let Some(snapshot) = snapshots.get(target) {
            super::super::zone_popup::refresh_remote_quick_card(world, *entity, snapshot);
        }
    }
    let i18n = world.resource::<I18n>().clone();
    for entry in entries {
        if existing
            .iter()
            .any(|(_, target, membership)| target == &entry.target && *membership == entry.membership_id)
        {
            continue;
        }
        let (host, _) = names.get(&entry.target.host_endpoint_id).cloned().unwrap_or_else(|| {
            (
                peer_display_name(None, &entry.target.host_endpoint_id.to_string()),
                false,
            )
        });
        let entity = match world.spawn_scene(super::super::zone_popup::native::remote(
            viewer,
            entry.target.clone(),
            entry.membership_id,
            entry.name.clone(),
            host,
            snapshots.get(&entry.target).cloned(),
            icons.clone(),
            i18n.clone(),
        )) {
            Ok(entity) => entity.id(),
            Err(error) => {
                error!(?error, "could not mount joined Zone card");
                continue;
            }
        };
        world.entity_mut(entity).insert((
            QuickCardIdentity(entry.target.clone(), entry.membership_id),
            ChildOf(section),
        ));
    }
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
        apply_read(world, &entry, Some(&streamed), read_start, &i18n);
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
        apply_read(world, &entry, Some(&streamed), read_start, &i18n);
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
        apply_read(world, &entry, Some(&streamed), read_start, &i18n);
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
        apply_read(world, &entry, Some(&streamed), new_read, &i18n);
        assert_eq!(world.get::<Text>(title).unwrap().0, "Listening room");
        assert!(
            world
                .get::<super::super::super::zone_popup::RemoteQuickUnavailable>(quick)
                .is_none(),
            "a newly qualified direct read can recover the view"
        );
    }
}
