//! Transient volume input shared by the player, Zone cards and output details.
use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use super::zone_popup::{self, RemoteQuickCard, RemoteQuickUnavailable};
use crate::{
    playback_display::PlaybackFallbackText,
    plugin::AsyncTask,
    ui::{
        observer::playback_failure::playback_invoke_command,
        player_state_cache::PlayerStateCache,
        volume::{gain_to_percent, percent_to_gain},
    },
};
use bevy::{
    prelude::*,
    ui::{InteractionDisabled, Pressed},
    ui_widgets::{Slider, SliderValue},
};
use lianyin_share::structs::{
    invoke::{
        ControlZonePlaybackInvoke, GetZonePlaybackSnapshotInvoke, InvokeSenderTrait, PlaybackAuthorityGuard,
        PlaybackReceipt, RemoteZonePlaybackAuthority, SetZoneVolumeInvoke, ZonePopupSetVolumeInvoke,
    },
    zone_control::{ZoneCommand, ZoneSharedSnapshot, ZoneTarget},
};

const VOLUME_INTERVAL: Duration = Duration::from_millis(100);

#[derive(Clone, Hash, PartialEq, Eq)]
enum VolumeKey {
    Local(String),
    Remote(ZoneTarget),
    Output(ZoneTarget, String),
}

impl VolumeKey {
    fn confirmation_target(&self) -> Option<&ZoneTarget> {
        match self {
            Self::Remote(target) | Self::Output(target, _) => Some(target),
            Self::Local(_) => None,
        }
    }

    fn awaiting_observation(&self, cache: &PlayerStateCache, epoch: uuid::Uuid, revision: u64) -> bool {
        self.confirmation_target().is_some_and(|target| {
            (!matches!(self, Self::Remote(_)) || cache.effective_current_target() == Some(target))
                && cache.current_observed_snapshot(target).is_some_and(|snapshot| {
                    snapshot.host_runtime_epoch == epoch && snapshot.snapshot_revision < revision
                })
        })
    }

    fn snapshot_percent(&self, snapshot: &ZoneSharedSnapshot) -> f32 {
        match self {
            Self::Output(_, output) => f32::from(snapshot.output_levels.get(output).copied().unwrap_or(100)),
            _ => gain_to_percent(snapshot.player.volume.unwrap_or(0.0)),
        }
    }
}

#[derive(Component, Clone)]
pub(crate) struct OutputVolumeSlider {
    pub target: ZoneTarget,
    pub output: String,
    pub remote: Option<RemoteZonePlaybackAuthority>,
    pub saved_percent: u8,
    pub label: Entity,
}

#[derive(Clone)]
enum VolumeRoute {
    Local(String),
    Remote(RemoteQuickCard),
    Selected(PlaybackAuthorityGuard),
    Output(OutputVolumeSlider),
}

impl VolumeRoute {
    fn matches_card(&self, card: &RemoteQuickCard) -> bool {
        let (target, epoch, membership) = match self {
            Self::Remote(start) => (
                &start.target,
                start.snapshot.as_ref().map(|s| s.host_runtime_epoch),
                Some(start.membership_id),
            ),
            Self::Selected(guard) => (
                &guard.target,
                guard.remote.as_ref().map(|r| r.host_runtime_epoch),
                guard.remote.as_ref().map(|r| r.membership_id),
            ),
            Self::Local(_) | Self::Output(_) => return false,
        };
        card.target == *target
            && Some(card.membership_id) == membership
            && card.snapshot.as_ref().map(|s| s.host_runtime_epoch) == epoch
    }

    fn accepts(&self, snapshot: &ZoneSharedSnapshot) -> bool {
        match self {
            Self::Remote(card) => {
                card.target == snapshot.target
                    && card
                        .snapshot
                        .as_ref()
                        .is_some_and(|start| start.host_runtime_epoch == snapshot.host_runtime_epoch)
                    && snapshot
                        .members
                        .iter()
                        .any(|m| m.endpoint_id == card.viewer && m.membership_id == card.membership_id)
            }
            Self::Selected(guard) => {
                guard.target == snapshot.target
                    && guard.remote.as_ref().is_none_or(|remote| {
                        remote.host_runtime_epoch == snapshot.host_runtime_epoch
                            && snapshot.members.iter().any(|m| m.membership_id == remote.membership_id)
                    })
            }
            Self::Output(slider) => {
                slider.target == snapshot.target
                    && snapshot.devices.contains(&slider.output)
                    && slider.remote.is_none_or(|remote| {
                        remote.host_runtime_epoch == snapshot.host_runtime_epoch
                            && snapshot
                                .members
                                .iter()
                                .any(|member| member.membership_id == remote.membership_id)
                    })
            }
            Self::Local(_) => false,
        }
    }
}

#[derive(Default)]
struct VolumeInput {
    route: Option<VolumeRoute>,
    pending: Option<f32>,
    in_flight: bool,
    ending: bool,
    last_sent: Option<Instant>,
    preview: f32,
    source: Option<Entity>,
    // A confirmed host value can precede its stream publication at this client.
    confirmed: Option<(uuid::Uuid, u64)>,
}

#[derive(Resource, Default)]
pub(crate) struct ZoneVolumeRequests(HashMap<VolumeKey, VolumeInput>);

impl ZoneVolumeRequests {
    /// Drop only this control's unsent samples; its already submitted operation
    /// still owns completion and cannot settle a replacement request early.
    pub(crate) fn cancel_source(&mut self, source: Entity) {
        for state in self.0.values_mut().filter(|state| state.source == Some(source)) {
            state.pending = None;
            state.ending = true;
            state.confirmed = None;
        }
    }

    fn offer(&mut self, key: VolumeKey, route: VolumeRoute, percent: f32, is_final: bool, source: Entity) {
        let state = self.0.entry(key).or_default();
        state.preview = percent.clamp(0., 100.);
        state.route = Some(route);
        state.source = Some(source);
        state.pending = Some(percent_to_gain(state.preview));
        state.ending = is_final;
        state.confirmed = None;
    }

    pub(crate) fn submit_local(&mut self, zone: String, percent: f32, final_value: bool, source: Entity) {
        self.offer(
            VolumeKey::Local(zone.clone()),
            VolumeRoute::Local(zone),
            percent,
            final_value,
            source,
        );
    }

    pub(crate) fn submit_remote(&mut self, card: RemoteQuickCard, percent: f32, final_value: bool, source: Entity) {
        self.offer(
            VolumeKey::Remote(card.target.clone()),
            VolumeRoute::Remote(card),
            percent,
            final_value,
            source,
        );
    }

    pub(crate) fn submit_selected(
        &mut self,
        guard: PlaybackAuthorityGuard,
        percent: f32,
        final_value: bool,
        source: Entity,
    ) {
        let key = if guard.remote.is_some() {
            VolumeKey::Remote(guard.target.clone())
        } else {
            VolumeKey::Local(guard.target.zone_id.clone())
        };
        self.offer(key, VolumeRoute::Selected(guard), percent, final_value, source);
    }

    pub(super) fn submit_output(
        &mut self,
        slider: &OutputVolumeSlider,
        percent: f32,
        final_value: bool,
        source: Entity,
    ) {
        self.offer(
            VolumeKey::Output(slider.target.clone(), slider.output.clone()),
            VolumeRoute::Output(slider.clone()),
            percent,
            final_value,
            source,
        );
    }

    pub(super) fn output_preview(&self, target: &ZoneTarget, output: &str) -> Option<f32> {
        if self.0.is_empty() {
            return None;
        }
        self.0
            .get(&VolumeKey::Output(target.clone(), output.to_owned()))
            .map(|state| state.preview)
    }

    pub(crate) fn local_preview(&self, zone: &str) -> Option<f32> {
        if self.0.is_empty() {
            return None;
        }
        self.0.get(&VolumeKey::Local(zone.to_owned())).map(|s| s.preview)
    }

    pub(crate) fn remote_preview(&self, target: &ZoneTarget) -> Option<f32> {
        if self.0.is_empty() {
            return None;
        }
        self.0.get(&VolumeKey::Remote(target.clone())).map(|s| s.preview)
    }

    pub(crate) fn selected_preview(&self, cache: &PlayerStateCache) -> Option<f32> {
        let target = cache.effective_current_target()?;
        let local = cache.control_authority_snapshot.as_ref()?.local_endpoint_id?;
        if target.host_endpoint_id == local {
            self.local_preview(&target.zone_id)
        } else {
            self.remote_preview(target)
        }
    }
}

pub(crate) fn register(app: &mut App) {
    app.init_resource::<ZoneVolumeRequests>()
        .add_observer(cancel_pointer_input)
        .add_systems(Update, dispatch_zone_volume);
}

fn cancel_pointer_input(event: On<PointerCancel>, mut requests: ResMut<ZoneVolumeRequests>) {
    if requests.0.values().any(|input| input.source == Some(event.entity)) {
        requests.cancel_source(event.entity);
    }
}

pub(crate) fn dispatch_zone_volume(
    mut requests: ResMut<ZoneVolumeRequests>,
    sources: Query<(
        Has<InteractionDisabled>,
        Has<Slider>,
        Has<Pressed>,
        Option<&OutputVolumeSlider>,
    )>,
    parts: Query<&zone_popup::RemoteQuickPart>,
    cards: Query<(&RemoteQuickCard, Has<RemoteQuickUnavailable>)>,
    cache: Option<Res<PlayerStateCache>>,
    mut commands: Commands,
    mut demand: Option<ResMut<ui_widget::UiUpdateDemand>>,
) {
    if requests.0.is_empty() {
        return;
    }
    let now = Instant::now();
    let mut retired = Vec::new();
    for (key, state) in &mut requests.0 {
        let Some(route) = state.route.clone() else { continue };
        let source = state.source.and_then(|entity| sources.get(entity).ok());
        let rebound = match &route {
            VolumeRoute::Selected(guard) => cache
                .as_ref()
                .is_some_and(|cache| cache.current_playback_guard().as_ref() != Some(guard)),
            VolumeRoute::Remote(_) => state
                .source
                .and_then(|entity| parts.get(entity).ok())
                .is_some_and(|part| {
                    cards
                        .get(part.owner)
                        .map_or(true, |(card, unavailable)| unavailable || !route.matches_card(card))
                }),
            VolumeRoute::Output(start) => source.and_then(|(_, _, _, slider)| slider).is_none_or(|current| {
                current.target != start.target || current.output != start.output || current.remote != start.remote
            }),
            VolumeRoute::Local(_) => false,
        };
        if rebound || source.is_some_and(|(disabled, _, _, _)| disabled) {
            state.pending = None;
            state.ending = true;
            state.confirmed = None;
            if !state.in_flight {
                retired.push(key.clone());
            }
            continue;
        }
        if source.is_none() || source.is_some_and(|(_, slider, pressed, _)| slider && !pressed) {
            state.ending = true;
        }
        if state.in_flight {
            continue;
        }
        if let Some((epoch, revision)) = state.confirmed {
            let waiting = cache
                .as_ref()
                .is_some_and(|cache| key.awaiting_observation(cache, epoch, revision));
            if !waiting {
                retired.push(key.clone());
            }
            continue;
        }
        if state.pending.is_none() && !state.ending {
            continue;
        }
        let read_target = key.confirmation_target().cloned();
        if state.pending.is_none() && read_target.is_none() {
            retired.push(key.clone());
            continue;
        }
        if !state.ending
            && let Some(last) = state.last_sent
            && now.duration_since(last) < VOLUME_INTERVAL
        {
            if let Some(demand) = demand.as_deref_mut() {
                demand.wake_at(last + VOLUME_INTERVAL);
            }
            continue;
        }
        let volume = state.pending.take();
        let finishing = state.ending;
        state.in_flight = true;
        state.last_sent = Some(now);
        let key = key.clone();
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let zone_id = match &key {
                VolumeKey::Local(id) => id.clone(),
                VolumeKey::Remote(target) | VolumeKey::Output(target, _) => target.zone_id.clone(),
            };
            let result = if let Some(volume) = volume {
                match &route {
                    VolumeRoute::Local(zone_id) => {
                        ivk.zone_popup_set_volume(ZonePopupSetVolumeInvoke {
                            zone_id: zone_id.clone(),
                            volume,
                        })
                        .await
                    }
                    VolumeRoute::Selected(guard) => {
                        ivk.set_zone_volume(SetZoneVolumeInvoke {
                            guard: guard.clone(),
                            volume,
                            output: None,
                        })
                        .await
                    }
                    VolumeRoute::Output(slider) => {
                        let input = ControlZonePlaybackInvoke {
                            target: slider.target.clone(),
                            remote: slider.remote,
                            command: ZoneCommand::SetVolume {
                                volume,
                                output: Some(slider.output.clone()),
                            },
                        };
                        let ticket = crate::invoke_sender::reserve_playback_request();
                        crate::invoke_sender::ordered_playback(ticket, ivk.control_zone_playback(input)).await
                    }
                    VolumeRoute::Remote(card) => {
                        let input = card
                            .snapshot
                            .as_ref()
                            .ok_or_else(|| {
                                anyhow::anyhow!(lianyin_share::structs::zone_control::ZoneAccessError::HostUnavailable)
                            })
                            .and_then(|snapshot| {
                                zone_popup::remote_quick_command(
                                    card,
                                    snapshot,
                                    zone_popup::RemoteQuickAction::Volume(volume),
                                )
                            });
                        match input {
                            Ok(input) => {
                                let ticket = crate::invoke_sender::reserve_playback_request();
                                crate::invoke_sender::ordered_playback(ticket, ivk.control_zone_playback(input)).await
                            }
                            Err(error) => Err(error),
                        }
                    }
                }
            } else {
                Ok(PlaybackReceipt::Handled {
                    zone_id: zone_id.clone(),
                })
            };
            let failed = result.is_err();
            let refreshed = if !failed
                && finishing
                && let Some(target) = read_target
            {
                ivk.get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target })
                    .await
                    .ok()
            } else {
                None
            };
            let mut queue = playback_invoke_command(result, "zone_volume", Some(zone_id));
            queue.push(move |world: &mut World| {
                let done = world
                    .get_resource_mut::<ZoneVolumeRequests>()
                    .and_then(|mut requests| {
                        let state = requests.0.get_mut(&key)?;
                        state.in_flight = false;
                        Some(finishing && state.ending && state.pending.is_none())
                    })
                    .unwrap_or(false);
                if !done {
                    return;
                }
                let refreshed = refreshed.filter(|snapshot| route.accepts(snapshot));
                let awaiting_stream = refreshed.as_ref().is_some_and(|snapshot| {
                    world.get_resource::<PlayerStateCache>().is_some_and(|cache| {
                        key.awaiting_observation(cache, snapshot.host_runtime_epoch, snapshot.snapshot_revision)
                    })
                });
                if awaiting_stream && !failed {
                    if let Some(mut requests) = world.get_resource_mut::<ZoneVolumeRequests>()
                        && let Some(state) = requests.0.get_mut(&key)
                        && let Some(snapshot) = &refreshed
                    {
                        state.confirmed = Some((snapshot.host_runtime_epoch, snapshot.snapshot_revision));
                        state.preview = key.snapshot_percent(snapshot);
                    }
                } else {
                    world.resource_mut::<ZoneVolumeRequests>().0.remove(&key);
                }
                refresh_volume_views(world, &key, Some(&route), refreshed);
            });
            Ok(queue)
        }));
    }
    for key in retired {
        requests.0.remove(&key);
        commands.queue(move |world: &mut World| refresh_volume_views(world, &key, None, None));
    }
}

fn refresh_volume_views(
    world: &mut World,
    key: &VolumeKey,
    route: Option<&VolumeRoute>,
    refreshed: Option<ZoneSharedSnapshot>,
) {
    if let VolumeKey::Output(target, output) = key {
        let preview = world
            .get_resource::<ZoneVolumeRequests>()
            .and_then(|requests| requests.output_preview(target, output));
        let mut query = world.query::<(Entity, &OutputVolumeSlider)>();
        let sliders = query
            .iter(world)
            .filter(|(_, slider)| slider.target == *target && slider.output == *output)
            .map(|(entity, slider)| (entity, slider.clone()))
            .collect::<Vec<_>>();
        for (entity, slider) in sliders {
            let observed = world
                .get_resource::<PlayerStateCache>()
                .and_then(|cache| cache.current_observed_snapshot(target));
            let route = VolumeRoute::Output(slider.clone());
            let confirmed = refreshed
                .as_ref()
                .filter(|snapshot| route.accepts(snapshot) && readback_covers_observation(snapshot, observed))
                .or_else(|| observed.filter(|snapshot| route.accepts(snapshot)));
            let percent = preview
                .or_else(|| confirmed.map(|snapshot| key.snapshot_percent(snapshot)))
                .unwrap_or(f32::from(slider.saved_percent));
            patch_output_percent(world, entity, slider.label, percent);
        }
        return;
    } else if let VolumeKey::Remote(target) = key {
        let owners = {
            let mut cards = world.query::<(Entity, &RemoteQuickCard)>();
            cards
                .iter(world)
                .filter_map(|(entity, card)| {
                    (&card.target == target && route.is_none_or(|route| route.matches_card(card))).then_some(entity)
                })
                .collect::<Vec<_>>()
        };
        let refreshed = refreshed.map(std::sync::Arc::new);
        for owner in owners {
            if let Some(snapshot) = &refreshed
                && world.get::<RemoteQuickUnavailable>(owner).is_none()
            {
                zone_popup::refresh_remote_quick_card(world, owner, snapshot);
            } else {
                zone_popup::patch_remote_quick_card(world, owner);
            }
        }
    } else if let VolumeKey::Local(zone) = key {
        let state = world
            .get_resource::<PlayerStateCache>()
            .and_then(|cache| cache.states_by_zone.get(zone))
            .cloned();
        if let (Some(state), Some(i18n)) = (state, world.get_resource::<crate::i18n::I18n>()) {
            let fallback = PlaybackFallbackText {
                title: i18n.t("app-name"),
                artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
            };
            zone_popup::apply_zone_popup_player_state(world, &state, &fallback, false);
        }
    }
}

fn readback_covers_observation(readback: &ZoneSharedSnapshot, observed: Option<&ZoneSharedSnapshot>) -> bool {
    observed.is_none_or(|current| {
        current.host_runtime_epoch == readback.host_runtime_epoch
            && current.snapshot_revision <= readback.snapshot_revision
    })
}

pub(super) fn patch_output_percent(world: &mut World, slider: Entity, label: Entity, percent: f32) {
    if world.get::<SliderValue>(slider).is_some_and(|value| value.0 != percent) {
        world.entity_mut(slider).insert(SliderValue(percent));
    }
    let next = format!("{}%", percent.round() as u8);
    if let Some(mut value) = world.get_mut::<Text>(label)
        && value.0 != next
    {
        value.0 = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bevy::{
        camera::NormalizedRenderTarget,
        picking::{
            backend::HitData,
            events::{Pointer, PointerCancel},
            pointer::{Location, PointerId},
        },
    };
    #[derive(Resource, Default)]
    struct Calls(usize);

    // A released slider can receive the delayed command read after another
    // client has already changed the realized level on its observation stream.
    #[test]
    fn output_volume_readback_keeps_the_newer_observed_level() {
        use lianyin_share::structs::{player_state::PlaybackState, zone_control::ZoneQueues};

        let target = crate::zone_test_support::target("room");
        let output = "speaker".to_owned();
        let mut snapshot = ZoneSharedSnapshot {
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(1),
            snapshot_revision: 1,
            input_id: 0,
            playback_intent: PlaybackState::Stopped,
            name: "Room".into(),
            player: Default::default(),
            sync: Default::default(),
            devices: vec![output.clone()],
            output_device_names: Default::default(),
            output_levels: [(output.clone(), 65)].into(),
            members: Vec::new(),
            overlay: None,
            caller_capabilities: Default::default(),
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queues: Vec::new(),
            queue_metadata: None,
            cleanup: Vec::new(),
        };
        let delayed = snapshot.clone();
        snapshot.snapshot_revision = 2;
        snapshot.output_levels.insert(output.clone(), 40);
        let mut cache = PlayerStateCache::default();
        assert!(cache.begin_shared_observation(&target, 1));
        assert!(cache.apply_shared_snapshot(1, &snapshot));
        let mut world = World::new();
        world.insert_resource(cache);
        let label = world.spawn(Text::new("40%")).id();
        let slider = world
            .spawn((
                SliderValue(40.0),
                OutputVolumeSlider {
                    target: target.clone(),
                    output: output.clone(),
                    remote: None,
                    saved_percent: 40,
                    label,
                },
            ))
            .id();
        refresh_volume_views(&mut world, &VolumeKey::Output(target, output), None, Some(delayed));
        assert_eq!(world.get::<SliderValue>(slider).unwrap().0, 40.0);
        assert_eq!(world.get::<Text>(label).unwrap().0, "40%");
    }

    // T2: raw cancellation -> shared request owner -> real dispatch/AsyncTask boundary.
    #[test]
    fn volume_cancel_discards_unsent_samples_without_cancelling_other_sources() {
        let mut app = App::new();
        register(&mut app);
        app.init_resource::<Calls>()
            .add_observer(|_: On<AsyncTask>, mut calls: ResMut<Calls>| calls.0 += 1);
        let source = app.world_mut().spawn((Slider::default(), Pressed)).id();
        app.world_mut()
            .resource_mut::<ZoneVolumeRequests>()
            .submit_local("cancelled".into(), 60., false, source);
        app.world_mut().trigger(PointerCancel {
            entity: source,
            pointer: Pointer::new(
                PointerId::Mouse,
                Location {
                    target: NormalizedRenderTarget::None { width: 1, height: 1 },
                    position: Vec2::ZERO,
                },
            ),
            hit: HitData::new(source, 0., None, None),
        });
        app.world_mut().flush();
        app.update();
        assert_eq!(
            app.world().resource::<Calls>().0,
            0,
            "cancel cannot flush an unsent preview"
        );
        let other = app.world_mut().spawn((Slider::default(), Pressed)).id();
        app.world_mut()
            .resource_mut::<ZoneVolumeRequests>()
            .submit_local("other".into(), 40., true, other);
        app.update();
        assert_eq!(
            app.world().resource::<Calls>().0,
            1,
            "normal final input still dispatches"
        );
    }
}
