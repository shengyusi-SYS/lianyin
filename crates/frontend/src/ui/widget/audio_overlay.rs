//! The current Zone's overlay, shared by the player and its compact bars.
use bevy::{ecs::world::CommandQueue, prelude::*, ui::InteractionDisabled, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::{
    audio_input::AudioInputRequestStatus,
    invoke::{GetZoneAudioInputsInvoke, InvokeSenderTrait, StopAudioInputInvoke},
    player_state::PlaybackState,
};
use ui_widget::{TapActivate, design_system as ds};
use uuid::Uuid;

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::{
        playback_projection::{
            context_reader::CurrentPlaybackContextReader, current_zone::CurrentZonePlaybackProjection,
        },
        player_state_cache::PlayerStateCache,
        ui_event::WarningEvent,
    },
};

#[derive(Component, Default)]
struct OverlayStatus {
    target: Option<(lianyin_share::structs::zone_control::ZoneTarget, Uuid)>,
    busy: bool,
}
/// The bar retains one status node across both shell layouts.
#[derive(Component, Clone, Copy, PartialEq, Eq)]
#[require(OverlayStatus, Node)]
pub(crate) enum Surface {
    Header,
    Bar,
}

/// The playback bar and the full player keep their background controls mounted across an overlay.
#[derive(Component)]
#[require(ClassList)]
pub(crate) struct OverlayHost;

pub(crate) fn bar_title() -> impl Bundle {
    (
        Caption::Name,
        Text::default(),
        TextLayout::no_wrap(),
        ClassList::new("overlay-bar-title"),
        Pickable::IGNORE,
    )
}

#[derive(Component, Clone)]
pub(crate) enum Caption {
    State { active: String, paused: String },
    Name,
    EmptyTitle(String),
}

#[derive(Component)]
struct OverlayStop;

pub(super) struct AudioOverlayPlugin;
impl Plugin for AudioOverlayPlugin {
    fn build(&self, app: &mut App) {
        app.add_observer(mount)
            .add_systems(Update, (read_current_inputs, sync_status));
    }
}

fn mount(
    event: On<Add<Surface>>,
    surfaces: Query<&Surface>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
    mut commands: Commands,
) {
    let Ok(&surface) = surfaces.get(event.event_target()) else {
        return;
    };
    let class = if surface == Surface::Header {
        "audio-overlay"
    } else {
        "audio-overlay compact"
    };
    commands
        .entity(event.event_target())
        .insert((Name::new("audio-overlay"), ClassList::new(class)))
        .with_children(|children| {
            for (svg, class) in [
                (icons.icons.audio_lines(), "overlay-symbol wave"),
                (icons.icons.pause_filled(), "overlay-symbol pause"),
            ] {
                children.spawn((
                    svg,
                    Node::default(),
                    TextColor::default(),
                    ClassList::new(class),
                    Pickable::IGNORE,
                ));
            }
            children.spawn((
                Caption::State {
                    active: i18n.t("player-overlay"),
                    paused: i18n.t("player-overlay-paused"),
                },
                Text::default(),
                TextLayout::no_wrap(),
                ClassList::new("overlay-state"),
                Pickable::IGNORE,
            ));
            if surface == Surface::Header {
                children.spawn((
                    Node::default(),
                    ClassList::new("overlay-name"),
                    Pickable::IGNORE,
                    children![(Caption::Name, Text::default(), TextLayout::no_wrap(), Pickable::IGNORE)],
                ));
            }
            children.spawn((
                OverlayStop,
                Name::new("stop-audio-overlay"),
                ds::icon_button_root(i18n.t("player-overlay-stop"), ds::ButtonKind::Ghost),
                observe(stop),
                children![(
                    Node::default(),
                    ClassList::new("overlay-stop-disc"),
                    Pickable::IGNORE,
                    children![(Node::default(), ClassList::new("overlay-stop-mark"), Pickable::IGNORE)],
                )],
            ));
        });
}

fn read_current_inputs(
    cache: Res<PlayerStateCache>,
    projection: Res<CurrentZonePlaybackProjection>,
    rows: Query<Ref<OverlayStatus>>,
    mut bound: Local<Option<String>>,
    mut commands: Commands,
) {
    if rows.is_empty() {
        return;
    }
    let zone = CurrentPlaybackContextReader::local_zone_id(&projection, &cache);
    let baseline = zone.and_then(|id| cache.audio_inputs_version(id));
    // Opening the full player adds a second surface to the same subscription.
    if bound.as_deref() == zone && (baseline.is_some() || !rows.iter().any(|row| row.is_added())) {
        return;
    }
    *bound = zone.map(str::to_owned);
    let Some(zone_id) = bound.clone() else { return };
    commands.trigger(AsyncTask::spawn(async move |sender| {
        let result = sender.get_zone_audio_inputs(GetZoneAudioInputsInvoke { zone_id }).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| match result {
            Ok(snapshot) => {
                world
                    .resource_mut::<PlayerStateCache>()
                    .apply_audio_inputs_read(snapshot, baseline);
            }
            Err(error) => debug!(?error, "Unable to read current Zone audio inputs"),
        });
        Ok(cq)
    }));
}

fn sync_status(
    cache: Res<PlayerStateCache>,
    projection: Res<CurrentZonePlaybackProjection>,
    viewport: Option<Res<crate::ui::viewport::ViewportSize>>,
    mut rows: Query<(&mut OverlayStatus, &mut Node, &mut ClassList, &Surface), Without<OverlayStop>>,
    mut hosts: Query<&mut ClassList, (With<OverlayHost>, Without<Surface>)>,
    mut labels: Query<(&Caption, &mut Text)>,
    buttons: Query<(Entity, &ChildOf, &Node, Has<InteractionDisabled>), With<OverlayStop>>,
    mut commands: Commands,
) {
    if !cache.is_changed()
        && !projection.is_changed()
        && !viewport.as_ref().is_some_and(|v| v.is_changed())
        && !rows.iter_mut().any(|(status, ..)| status.is_changed())
    {
        return;
    }
    let input = projection.target().and_then(|target| {
        if let Some(zone) = CurrentPlaybackContextReader::local_zone_id(&projection, &cache) {
            let input = cache.zone_audio_inputs(zone)?.overlay.as_ref()?;
            return (!matches!(input.status, AudioInputRequestStatus::Ended { .. })).then_some((
                input.id,
                input.title.as_str(),
                true,
            ));
        }
        let overlay = cache.shared_snapshot(target)?.overlay.as_ref()?;
        Some((overlay.id, overlay.title.as_str(), overlay.can_stop))
    });
    let target = input
        .filter(|(_, _, can)| *can && projection.transport_available())
        .and_then(|(id, _, _)| projection.target().map(|t| (t, id)));
    let paused = projection
        .snapshot()
        .and_then(|snapshot| snapshot.playback_state)
        .is_some_and(|state| matches!(state, PlaybackState::Paused | PlaybackState::Pausing));
    let wide = viewport
        .as_deref()
        .is_some_and(|size| *size >= crate::ui::viewport::ViewportSize::Wide);
    for (mut row, mut node, mut classes, surface) in &mut rows {
        let target = if *surface == Surface::Header || wide {
            target
        } else {
            None
        };
        if row.target.as_ref().map(|(zone, id)| (zone, *id)) != target {
            row.target = target.map(|(zone, id)| (zone.clone(), id));
            row.busy = false;
        }
        let display = if input.is_some() { Display::Flex } else { Display::None };
        if node.display != display {
            node.display = display;
        }
        if input.is_some() {
            for (class, active) in [("paused", paused), ("can-stop", target.is_some())] {
                ds::set_class(&mut classes, class, active);
            }
        }
    }
    for mut host in &mut hosts {
        for (class, active) in [
            ("standalone-input", projection.presentation().standalone_input),
            ("has-overlay", input.is_some()),
            ("overlay-only", input.is_some() && projection.presentation().idle),
        ] {
            ds::set_class(&mut host, class, active);
        }
    }
    for (caption, mut text) in &mut labels {
        let label = match caption {
            Caption::State { active, paused: hold } => {
                if paused {
                    hold.as_str()
                } else {
                    active.as_str()
                }
            }
            Caption::Name => input.map_or("", |(_, title, _)| title),
            Caption::EmptyTitle(empty) => input.map_or(empty.as_str(), |(_, title, _)| title),
        };
        if text.0 != label {
            label.clone_into(&mut text.0);
        }
    }
    for (entity, parent, node, disabled) in &buttons {
        let Ok((row, ..)) = rows.get(parent.parent()) else {
            continue;
        };
        ui_widget::focus::sync_flex(&mut commands, entity, node, row.target.is_some(), parent.parent());
        let next = row.busy;
        if next != disabled {
            if next {
                commands.entity(entity).insert(InteractionDisabled);
            } else {
                commands.entity(entity).remove::<InteractionDisabled>();
            }
        }
    }
}

fn stop(
    event: On<TapActivate>,
    projection: Res<CurrentZonePlaybackProjection>,
    buttons: Query<&ChildOf, With<OverlayStop>>,
    mut rows: Query<&mut OverlayStatus>,
    mut commands: Commands,
) {
    let Ok(parent) = buttons.get(event.entity) else { return };
    let owner = parent.parent();
    let Ok(mut row) = rows.get_mut(owner) else { return };
    let Some((target, id)) = row.target.clone() else {
        return;
    };
    if row.busy || !projection.transport_available() || projection.target() != Some(&target) {
        return;
    }
    row.busy = true;
    commands.trigger(AsyncTask::spawn(async move |sender| {
        let result = sender
            .stop_audio_input(StopAudioInputInvoke {
                host: Some(target.host_endpoint_id),
                zone_id: target.zone_id.clone(),
                id,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(mut row) = world.get_mut::<OverlayStatus>(owner) else {
                return;
            };
            if row.target.as_ref() != Some(&(target, id)) {
                return;
            }
            row.busy = false;
            if result.is_err() {
                world.trigger(WarningEvent {
                    i18n_key: "player-overlay-stop-failed".into(),
                    args: default(),
                });
            }
        });
        Ok(cq)
    }));
}
