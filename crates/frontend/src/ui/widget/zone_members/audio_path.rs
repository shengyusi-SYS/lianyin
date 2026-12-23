//! One live path for the player shortcut and the output tab. Neither entry
//! changes which zone the user controls.
mod format;

use super::{ZoneOutputCachedNames, ZoneTarget, dialog_surface, invitation, live_details};
use crate::{
    i18n::I18n,
    plugin::svg_icon::{ResSvgIcons, SvgIconsArc},
    ui::{
        playback_display_clock::PlaybackDisplayClockSet,
        playback_projection::current_zone::CurrentZonePlaybackProjection, player_state_cache::PlayerStateCache,
        zone_view_interests::ZoneViewTarget,
    },
};
use bevy::{prelude::*, ui_widgets::RequestClose};
use bevy_flair::prelude::*;
use bevy_resvg::prelude::UiSvg;
use lianyin_share::structs::{
    player_state::{
        AudioPath, AudioPathSource, PlaybackBackgroundIdentity, PlaybackSelectionPhase, PlayerState, ZoneSyncState,
        ZoneTransportPreference,
    },
    zone_control::ZoneSharedSnapshot,
};
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ButtonKind},
};

#[derive(Component, Clone)]
struct Entry(Option<ZoneTarget>);

#[derive(Component, Default, Clone)]
struct Caption(Option<AudioPathSource>);

#[derive(Component)]
struct Panel {
    root: Entity,
    opener: Entity,
    path: AudioPath,
}

pub(super) fn register(app: &mut App) {
    app.add_systems(Update, sync.in_set(PlaybackDisplayClockSet::Consumers));
}

pub(crate) fn entry(target: Option<ZoneTarget>, icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    let label = i18n.t("audio-path-title");
    let mut a11y = accesskit::Node::new(accesskit::Role::Button);
    a11y.set_label(label.clone());
    let heading = target
        .is_some()
        .then(|| bsn! { Text(label) ClassList::new("audio-path-label") Pickable::IGNORE });
    let class = if target.is_some() {
        "button ghost audio-path-row"
    } else {
        "button ghost player-path"
    };
    let arrow = icons.chevron_right();
    bsn! {
        @ds::button_with_content((), ButtonKind::Ghost) ClassList::new(class)
        Name::new("audio-path-entry") ~{Entry(target)} bevy::a11y::AccessibilityNode(a11y) on(open)
        Children [
            {heading}
            -- Text::default() Caption::default() ClassList::new("audio-path-caption") Pickable::IGNORE
            -- @ds::svg_icon(arrow) ClassList::new("icon") Pickable::IGNORE
        ]
    }
}

struct Live<'a> {
    snapshot: &'a ZoneSharedSnapshot,
    path: &'a AudioPath,
}

fn matches_execution(player: &PlayerState, path: &AudioPath) -> bool {
    crate::ui::playback_projection::source_notices(player).is_empty()
        && player
            .selection
            .as_ref()
            .is_none_or(|s| s.phase == PlaybackSelectionPhase::Adopted)
        && player
            .precise_progress
            .is_some_and(|progress| progress.execution_id == path.execution_id)
}

impl Entry {
    fn live<'a>(
        &self,
        cache: &'a PlayerStateCache,
        current: Option<&CurrentZonePlaybackProjection>,
    ) -> Option<Live<'a>> {
        let target = self.0.as_ref().or_else(|| current?.target())?;
        // Unlike retained card content, this generation must be available now.
        let snapshot = cache.current_observed_snapshot(target)?;
        let path = snapshot.sync.audio_path.as_deref()?;
        if snapshot.sync.sync_state == ZoneSyncState::Frozen
            || path.outputs.is_empty()
            || !matches_execution(&snapshot.player, path)
        {
            return None;
        }
        // The player can already be previewing another selection while the
        // local observer is delivering the previous execution.
        if self.0.is_none() && !matches_execution(current?.snapshot()?, path) {
            return None;
        }
        Some(Live { snapshot, path })
    }
}

fn sync(
    cache: Option<Res<PlayerStateCache>>,
    current: Option<Res<CurrentZonePlaybackProjection>>,
    i18n: Res<I18n>,
    mut entries: Query<(Ref<Entry>, &ChildOf, &Children, &mut Node)>,
    interests: Query<&ZoneViewTarget>,
    mut captions: Query<(&mut Text, &mut Caption)>,
    mut panels: Query<(Entity, &mut Panel, &mut ZoneOutputCachedNames)>,
    mut commands: Commands,
) {
    let Some(cache) = cache else { return };
    let changed = cache.is_changed() || current.as_ref().is_some_and(|p| p.is_changed());
    let current = current.as_deref();
    for (entry, parent, children, mut node) in &mut entries {
        if !changed && !entry.is_added() {
            continue;
        }
        if entry.0.is_none() {
            // Demand belongs to the visible metadata row, not its initially
            // hidden button. The ordinary zone dialog already owns a watch.
            let row = parent.parent();
            let target = current.and_then(|p| p.snapshot()?.precise_progress.and(p.target()));
            if interests.get(row).ok().map(|t| &t.0) != target {
                if let Some(target) = target {
                    commands.entity(row).insert(ZoneViewTarget(target.clone()));
                } else {
                    commands.entity(row).remove::<ZoneViewTarget>();
                }
            }
        }
        let live = entry.live(&cache, current);
        let display = if live.is_some() { Display::Flex } else { Display::None };
        let changed_visibility = node.display != display;
        if changed_visibility {
            node.display = display;
        }
        let Some(live) = live else { continue };
        let input = entry.0.is_none()
            && live
                .snapshot
                .player
                .playback_source
                .as_ref()
                .is_some_and(|s| matches!(s.background, PlaybackBackgroundIdentity::Input { .. }));
        let source = if input { None } else { live.path.source.as_ref() };
        for child in children {
            let Ok((mut text, mut caption)) = captions.get_mut(*child) else {
                continue;
            };
            // Position ticks share the cache with the current execution.
            if !changed_visibility && !caption.is_added() && caption.0.as_ref() == source {
                continue;
            }
            caption.0 = source.cloned();
            let mut value = format::source(source, true, &i18n);
            if entry.0.is_none() && value.is_empty() {
                value = i18n.t("audio-path-title");
            }
            if text.0 != value {
                text.0 = value;
            }
        }
    }
    for (body, mut panel, mut names) in &mut panels {
        if !changed && !panel.is_added() {
            continue;
        }
        let live = entries
            .get(panel.opener)
            .ok()
            .and_then(|(entry, ..)| entry.live(&cache, current));
        let Some(live) = live.filter(|live| live.snapshot.target == names.target) else {
            commands.trigger(RequestClose { source: panel.root });
            continue;
        };
        if names.names != live.snapshot.output_device_names {
            names.names.clone_from(&live.snapshot.output_device_names);
        }
        if panel.path != *live.path {
            panel.path.clone_from(live.path);
            commands.queue(move |world: &mut World| render(world, body));
        }
    }
}

fn open(event: On<TapActivate>, mut commands: Commands) {
    let opener = event.entity;
    commands.queue(move |world: &mut World| {
        let Some(entry) = world.get::<Entry>(opener) else {
            return;
        };
        let Some(live) = entry.live(world.resource::<PlayerStateCache>(), world.get_resource()) else {
            return;
        };
        let inline = entry.0.is_some();
        let path = live.path.clone();
        let zone_name = live.snapshot.name.clone();
        let names = ZoneOutputCachedNames {
            target: live.snapshot.target.clone(),
            names: live.snapshot.output_device_names.clone(),
        };
        let title = world.resource::<I18n>().t("audio-path-title");
        let context = dialog_surface::context(world, opener, Some(opener));
        let shell = if inline {
            dialog_surface::inline_page(world, &context, &title, Some((names.target.clone(), zone_name)))
        } else {
            dialog_surface::spawn(world, context, title, String::new(), "player-audio-path")
        };
        let Some(shell) = shell else { return };
        if !inline {
            world
                .get_mut::<ClassList>(shell.root)
                .unwrap()
                .add("player-path-barrier");
            world.get_mut::<Node>(shell.footer).unwrap().display = Display::None;
        }
        world.entity_mut(shell.body).insert((
            Panel {
                root: shell.root,
                opener,
                path,
            },
            names,
        ));
        render(world, shell.body);
    });
}

fn render(world: &mut World, body: Entity) {
    let Some(panel) = world.get::<Panel>(body) else { return };
    let path = &panel.path;
    let target = &world.get::<ZoneOutputCachedNames>(body).unwrap().target;
    let i18n = world.resource::<I18n>();
    let icons = &world.resource::<ResSvgIcons>().icons;
    let local = world
        .resource::<PlayerStateCache>()
        .control_authority_snapshot
        .as_ref()
        .and_then(|a| a.local_endpoint_id);
    let host = if Some(target.host_endpoint_id) == local {
        i18n.t("zone-quick-local")
    } else {
        invitation::peer_name(world, target.host_endpoint_id)
    };
    let remote = path
        .outputs
        .iter()
        .any(|output| live_details::output_provider(target, &output.device_id).0 != target.host_endpoint_id);
    // Only a distributed original file needs a decode/mix step at each
    // output. A local file has no transfer step, but can still be mixed.
    let decode_per_output = remote && path.supply == ZoneTransportPreference::Raw;
    let mut steps = vec![step(
        icons.music(),
        i18n.t("audio-path-source"),
        [format::source(path.source.as_ref(), false, i18n), host]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        None,
    )];
    if path.mixing && !decode_per_output {
        steps.push(step(
            icons.audio_lines(),
            i18n.t("audio-path-mixing"),
            i18n.t("audio-path-f32"),
            None,
        ));
    }
    if remote || path.supply == ZoneTransportPreference::Opus {
        steps.push(step(
            icons.arrow_right_left(),
            i18n.t("audio-path-transport"),
            format::transport(path, i18n),
            None,
        ));
    }
    for output in &path.outputs {
        let label = live_details::OutputLabel {
            target: target.clone(),
            device: output.device_id.clone(),
            cached_name: None,
            prefix: None,
            suffix: None,
            provider_name: None,
        };
        steps.push(step(
            icons.speaker(),
            String::new(),
            format::output(path, output.device_format.as_ref(), decode_per_output, i18n),
            Some(label),
        ));
    }
    world.entity_mut(body).despawn_children();
    match world.spawn_scene(
        bsn! { Node::default() Name::new("audio-path-steps") ClassList::new("audio-path-steps") Children [{steps}] },
    ) {
        Ok(mut list) => {
            list.insert(ChildOf(body));
        }
        Err(error) => error!(?error, "could not mount audio path"),
    }
}

fn step(icon: UiSvg, title: String, detail: String, output: Option<live_details::OutputLabel>) -> impl Scene {
    let output = output.map(|label| bsn! { ~{label} });
    let detail = (!detail.is_empty()).then(|| bsn! {Text(detail) ClassList::new("audio-path-detail")});
    bsn! {
        Node::default() ClassList::new("audio-path-step") Children [
            Node::default() ClassList::new("audio-path-rail") Children [
                Node::default() ClassList::new("audio-path-icon") Children [ @ds::svg_icon(icon) ClassList::new("icon") ]
                -- Node::default() ClassList::new("audio-path-line")
            ]
            -- Node::default() ClassList::new("audio-path-copy") Children [
                Text(title) ClassList::new("audio-path-name") @{output}
                -- {detail}
            ]
        ]
    }
}
