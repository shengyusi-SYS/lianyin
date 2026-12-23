//! Local presentation of remote identities. Never changes stored source metadata.
use std::collections::HashMap;

use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::{invoke::InvokeSenderTrait, sharing::ContentSource};

use crate::{display_invalidation::DisplayInvalidation, plugin::AsyncTask};

#[derive(Component, Clone, Default, PartialEq, Eq)]
pub(crate) struct SourceLabel {
    endpoint: String,
    fallback: String,
    prefix: String,
    suffix: String,
}

impl SourceLabel {
    pub(crate) fn new(endpoint: &str, fallback: &str) -> Self {
        Self {
            endpoint: endpoint.into(),
            fallback: fallback.into(),
            ..Default::default()
        }
    }

    pub(crate) fn source(source: &ContentSource) -> Self {
        Self::new(&source.origin_endpoint_id, &source.origin_display_name)
    }

    pub(crate) fn suffix(mut self, suffix: String) -> Self {
        self.suffix = suffix;
        self
    }
    pub(crate) fn prefix(mut self, prefix: String) -> Self {
        self.prefix = prefix;
        self
    }

    pub(crate) fn initial_text(&self) -> String {
        self.render(&SourceNames::default())
    }

    pub(crate) fn text(&self, world: &World) -> String {
        world
            .get_resource::<SourceNames>()
            .map_or_else(|| self.render(&SourceNames::default()), |names| self.render(names))
    }

    fn render(&self, names: &SourceNames) -> String {
        let short = || self.endpoint.get(..8).unwrap_or(&self.endpoint);
        let name = match names.0.get(&self.endpoint) {
            Some(value) if !value.is_empty() => value.as_str(),
            Some(_) => short(),
            None if !self.fallback.is_empty() => &self.fallback,
            None => short(),
        };
        format!("{}{}{}", self.prefix, name, self.suffix)
    }
}

#[derive(Resource, Default)]
struct SourceNames(HashMap<String, String>);
#[derive(Resource, Default)]
struct ReadState {
    requested: bool,
    generation: u64,
    in_flight: Option<u64>,
    dirty: bool,
}
#[derive(Event)]
pub(crate) struct RefreshSourceNames;

pub(crate) struct SourceLabelPlugin;
impl Plugin for SourceLabelPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SourceNames>()
            .init_resource::<ReadState>()
            .add_observer(refresh)
            .add_observer(
                |_: On<crate::ui::ui_event::PeerIdentityChanged>, state: Res<ReadState>, mut commands: Commands| {
                    if state.requested {
                        commands.trigger(RefreshSourceNames);
                    }
                },
            )
            .add_observer(
                |event: On<crate::ui::ui_event::NetworkRelationshipsRefreshed>,
                 mut state: ResMut<ReadState>,
                 mut names: ResMut<SourceNames>| {
                    if !event.read.is_current() {
                        return;
                    }
                    state.generation += 1;
                    state.dirty = false;
                    state.requested = true;
                    let current = client_names(&event.clients);
                    if names.0 != current {
                        names.0 = current;
                    }
                },
            )
            .add_systems(Update, (initialize, paint).chain());
    }
}

fn initialize(labels: Query<&SourceLabel, Added<SourceLabel>>, mut state: ResMut<ReadState>, mut commands: Commands) {
    if !state.requested && labels.iter().any(|label| !label.endpoint.is_empty()) {
        state.requested = true;
        commands.trigger(RefreshSourceNames);
    }
}

fn client_names(clients: &[lianyin_share::structs::invoke::DiscoveredClientInfo]) -> HashMap<String, String> {
    clients
        .iter()
        .map(|client| {
            let name = if client.nickname.is_empty() {
                &client.display_name
            } else {
                &client.nickname
            };
            (client.endpoint_id.clone(), name.clone())
        })
        .collect()
}

fn refresh(
    _: On<RefreshSourceNames>,
    mut state: ResMut<ReadState>,
    source: Option<Res<DisplayInvalidation>>,
    mut commands: Commands,
) {
    state.generation += 1;
    if state.in_flight.is_some() {
        state.dirty = true;
        return;
    }
    let generation = state.generation;
    state.in_flight = Some(generation);
    let read = source
        .as_deref()
        .map(DisplayInvalidation::client_read)
        .unwrap_or_default();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.get_discovered_clients().await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let mut state = world.resource_mut::<ReadState>();
            if state.in_flight != Some(generation) {
                return;
            }
            state.in_flight = None;
            let current = state.generation == generation && read.is_current();
            let follow_up = std::mem::take(&mut state.dirty);
            if current && result.is_err() {
                state.requested = false;
            }
            drop(state);
            if current {
                match result {
                    Ok(clients) => {
                        let names = client_names(&clients);
                        if world.resource::<SourceNames>().0 != names {
                            world.resource_mut::<SourceNames>().0 = names;
                        }
                    }
                    Err(error) => warn!(%error, "source label names unavailable; retaining existing presentation"),
                }
            }
            if follow_up {
                world.commands().trigger(RefreshSourceNames);
            }
        });
        Ok(cq)
    }));
}

fn paint(
    names: Res<SourceNames>,
    mut queries: ParamSet<(
        Query<(&SourceLabel, &mut Text)>,
        Query<(&SourceLabel, &mut Text), Or<(Changed<SourceLabel>, Changed<Text>)>>,
    )>,
) {
    let update = |label: &SourceLabel, mut text: Mut<Text>| {
        let value = label.render(&names);
        if text.0 != value {
            text.0 = value;
        }
    };
    if names.is_changed() {
        for (label, text) in &mut queries.p0() {
            update(label, text);
        }
    } else {
        for (label, text) in &mut queries.p1() {
            update(label, text);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_label_uses_current_local_name_and_falls_back_only_when_record_missing() {
        let label = SourceLabel::new("1234567890", "Saved name");
        let mut names = SourceNames::default();
        assert_eq!(label.render(&names), "Saved name");
        names.0.insert("1234567890".into(), "Living room".into());
        assert_eq!(label.render(&names), "Living room");
        names.0.insert("1234567890".into(), String::new());
        assert_eq!(label.render(&names), "12345678");
        assert_eq!(SourceLabel::new("", "/Music/Album").render(&names), "/Music/Album");
    }

    // T2: exercise the production ECS writer; no network/plugin request owner needed.
    #[test]
    fn source_label_patches_existing_text_and_preserves_unchanged_ticks() {
        let mut app = App::new();
        app.init_resource::<SourceNames>().add_systems(Update, paint);
        let entity = app
            .world_mut()
            .spawn((SourceLabel::new("peer", "Saved"), Text::new("remote://peer/library")))
            .id();
        app.update();
        assert_eq!(app.world().get::<Text>(entity).unwrap().0, "Saved");
        app.world_mut()
            .resource_mut::<SourceNames>()
            .0
            .insert("peer".into(), "Office".into());
        app.update();
        assert_eq!(app.world().get::<Text>(entity).unwrap().0, "Office");
        let tick = app.world().entity(entity).get_ref::<Text>().unwrap().last_changed();
        app.update();
        assert_eq!(
            app.world().entity(entity).get_ref::<Text>().unwrap().last_changed(),
            tick
        );
        let new_entity = app
            .world_mut()
            .spawn((SourceLabel::new("peer", "Old"), Text::new("Old")))
            .id();
        app.update();
        assert_eq!(app.world().get::<Text>(new_entity).unwrap().0, "Office");
    }
    #[derive(Resource, Default)]
    struct Tasks(Vec<AsyncTask>);

    // T2: initial Invoke reply and real notification feed the same mounted consumer.
    #[tokio::test]
    async fn network_notification_batch_source_label_reads_offline_names_and_reuses_confirmed_snapshot() {
        use lianyin_share::structs::{
            identity::{DeviceType, InboundTrust, OutboundTrust, PeerRelationshipView},
            invoke::{DiscoveredClientInfo, Ivk},
            permission::Permissions,
        };
        let mut app = App::new();
        app.add_plugins(SourceLabelPlugin)
            .init_resource::<Tasks>()
            .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
                tasks.0.push(AsyncTask(event.0.take()));
            });
        let entity = app
            .world_mut()
            .spawn((SourceLabel::new("peer", "Old"), Text::new("Old")))
            .id();
        app.update();
        let mut task = app
            .world_mut()
            .resource_mut::<Tasks>()
            .0
            .pop()
            .expect("initial name read");
        let (ivk_tx, mut receiver) = tokio::sync::mpsc::channel(1);
        let future = tokio::spawn(task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx }));
        let mut client = DiscoveredClientInfo {
            endpoint_id: "peer".into(),
            display_name: "Computer".into(),
            nickname: "Office".into(),
            device_type: DeviceType::Desktop,
            is_reachable: false,
            browse_availability: Default::default(),
            outbound_trust: OutboundTrust::Unknown,
            inbound_trust: InboundTrust::Authorized,
            remote_permissions: Permissions::empty(),
            granted_permissions: Permissions::empty(),
            granted_role: None,
            granted_relation: None,
            offering: None,
            last_seen_ts: 0,
            direct_addresses: vec![],
            relationship_view: PeerRelationshipView {
                endpoint_id: "peer".into(),
                facts: Default::default(),
            },
        };
        let Ivk::GetDiscoveredClients(reply) = receiver.recv().await.unwrap() else {
            panic!("expected local name snapshot")
        };
        reply.send(Ok(vec![client.clone()])).unwrap();
        future.await.unwrap().unwrap().apply(app.world_mut());
        app.update();
        assert_eq!(app.world().get::<Text>(entity).unwrap().0, "Office");
        client.nickname.clear();
        app.world_mut()
            .trigger(crate::ui::ui_event::NetworkRelationshipsRefreshed {
                clients: vec![client].into(),
                read: Default::default(),
                refresh_pending: false,
            });
        app.update();
        assert_eq!(app.world().get::<Text>(entity).unwrap().0, "Computer");
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "the confirmed snapshot must not trigger another client lookup"
        );
        assert_eq!(app.world().get::<SourceLabel>(entity).unwrap().fallback, "Old");
    }
}
