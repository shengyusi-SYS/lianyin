//! Host-side editor. The detail dialog owns the entry and saved caption.
//! The lifetime of one child page bounds its draft and its async replies.
pub(super) mod draft;
mod panel;
mod wires;

use super::*;
use crate::ui::{player_state_cache::PlayerStateCache, view::settings};
use bevy::ui_widgets::RequestClose;
use bevy_flair::prelude::*;
use dialog_surface::InlinePage;
use draft::{Draft, Role};
use lianyin_share::structs::{
    audio_format::ChannelSource,
    player_state::{AudioDeviceInfoSerializable, DeviceStatus, ZonePreference},
};
use ui_widget::{
    ShowToast,
    design_system::{self as ds, ButtonKind},
};

#[derive(Component)]
struct Summary {
    label: String,
    muted: HashSet<String>,
}
#[derive(Component, FromTemplate)]
struct Caption(Entity);

#[derive(Component)]
struct Editor {
    owner: Entity,
    target: ZoneTarget,
    draft: Draft,
}

struct Label {
    name: String,
    provider: String,
    offline: bool,
}

pub(super) fn register(app: &mut App) {
    app.add_systems(Update, (sync_caption, panel::sync))
        .add_observer(panel::collapsed);
    app.add_systems(PostUpdate, wires::draw.after(bevy::ui::UiSystems::Layout));
}

pub(super) fn muted(world: &World, owner: Entity, id: &str) -> bool {
    world
        .get::<Summary>(owner)
        .is_some_and(|summary| summary.muted.contains(id))
}

/// The caption and output tags describe saved routing, never the editor draft.
/// Return whether an already mounted device row needs its tags refreshed.
pub(super) fn remember(
    world: &mut World,
    owner: Entity,
    viewer: EndpointId,
    details: &ZoneMemberDetails,
    i18n: &I18n,
) -> bool {
    if viewer != details.target.host_endpoint_id {
        return false;
    }
    let channels = &details.output_channels;
    let devices = &details.info.devices;
    let muted: HashSet<_> = devices
        .iter()
        .filter(|id| draft::silent(channels.get(*id)))
        .cloned()
        .collect();
    let label = if channels.is_empty() {
        i18n.t("zone-channels-auto")
    } else if !muted.is_empty() && muted.len() == devices.len() {
        i18n.t("zone-channels-silent")
    } else {
        let (key, count) = if muted.is_empty() {
            ("zone-channels-count", channels.len())
        } else {
            ("zone-channels-muted-count", muted.len())
        };
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", count as i64);
        i18n.t_args(key, &args)
    };
    let changed = world.get::<Summary>(owner).is_some_and(|old| old.muted != muted);
    world.entity_mut(owner).insert(Summary { label, muted });
    changed
}

fn sync_caption(summaries: Query<Ref<Summary>>, mut captions: Query<(Ref<Caption>, &mut Text)>) {
    for (caption, mut text) in &mut captions {
        if let Ok(summary) = summaries.get(caption.0)
            && (caption.is_added() || summary.is_changed())
            && text.0 != summary.label
        {
            text.0.clone_from(&summary.label);
        }
    }
}

pub(super) fn entry(owner: Entity, target: ZoneTarget, icons: &SvgIconsArc, i18n: &I18n) -> impl Scene + use<> {
    let title = i18n.t("zone-channels-title");
    let mut label = accesskit::Node::new(accesskit::Role::Button);
    label.set_label(title.clone());
    let arrow = icons.chevron_right();
    bsn! {
        @ds::button_with_content((), ButtonKind::Ghost) ClassList::new("button ghost audio-path-row")
        Name::new("zone-channels-entry") bevy::a11y::AccessibilityNode(label)
        on(move |event: On<TapActivate>, mut commands: Commands| {
            let opener = event.entity;
            let target = target.clone();
            commands.queue(move |world: &mut World| open(world, opener, owner, target));
        })
        Children [
            Text(title) ClassList::new("audio-path-label") Pickable::IGNORE
            -- Text::default() Caption(owner) ClassList::new("audio-path-caption") Pickable::IGNORE
            -- @ds::svg_icon(arrow) ClassList::new("icon") Pickable::IGNORE
        ]
    }
}

fn open(world: &mut World, opener: Entity, owner: Entity, target: ZoneTarget) {
    let context = dialog_surface::context(world, opener, Some(opener));
    let i18n = world.resource::<I18n>();
    let loading = i18n.t("zone-clients-loading");
    let title = i18n.t("zone-channels-title");
    let zone = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.current_observed_snapshot(&target))
        .map(|s| s.name.clone())
        .unwrap_or_default();
    let Some(shell) =
        dialog_surface::inline_page(world, &context, "zone-channels", &title, Some((target.clone(), zone)))
    else {
        return;
    };
    world.spawn((
        Text::new(loading),
        ClassList::new("zone-detail-status"),
        ChildOf(shell.body),
    ));
    // Both reads are local. A CLI edit made since the parent opened is visible here.
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let loaded = futures_util::try_join!(
            ivk.get_zone_member_details(GetZoneMemberDetailsInvoke { target }),
            ivk.get_output_devices()
        );
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !world.entities().contains(shell.root) || !world.entities().contains(owner) {
                return;
            }
            let i18n = world.resource::<I18n>().clone();
            let (details, devices) = match loaded {
                Ok(result) => result,
                Err(error) => {
                    warn!(%error, "could not load Zone output ports");
                    world.trigger(RequestClose { source: shell.root });
                    world.trigger(ShowToast::warning(i18n.t("zone-channels-read-failed")));
                    return;
                }
            };
            if remember(world, owner, details.target.host_endpoint_id, &details, &i18n) {
                live_details::refresh_output_tags(world, owner, &i18n);
            }
            let viewer = details.target.host_endpoint_id;
            let (outputs, labels): (Vec<_>, Vec<_>) = details
                .info
                .devices
                .iter()
                .map(|id| {
                    let device = devices
                        .iter()
                        .find(|dev| settings::matches_zone_output(dev, viewer, id));
                    let width = device.and_then(|dev| dev.channels).unwrap_or(0);
                    ((id.as_str(), width), output_label(world, &details, id, device, &i18n))
                })
                .unzip();
            let draft = Draft::new(outputs, &details.output_channels);
            let editor = Editor {
                owner,
                target: details.target,
                draft,
            };
            world.entity_mut(shell.body).despawn_children();
            panel::mount(world, &shell, &editor.draft, &labels, &i18n);
            world.entity_mut(shell.root).insert(editor);
        });
        Ok(cq)
    }));
}

fn output_label(
    world: &World,
    details: &ZoneMemberDetails,
    id: &str,
    device: Option<&AudioDeviceInfoSerializable>,
    i18n: &I18n,
) -> Label {
    let (peer, key) = output_provider(&details.target, id);
    let provider = if peer == details.target.host_endpoint_id {
        i18n.t("zone-quick-local")
    } else {
        device
            .and_then(|d| d.client_name.clone())
            .unwrap_or_else(|| invitation::peer_name(world, peer))
    };
    let name = device
        .map(settings::audio_device_name)
        .or_else(|| details.output_device_names.get(id).map(String::as_str))
        .filter(|name| !name.trim().is_empty() && *name != id && *name != key)
        .map(|name| {
            name.strip_prefix(&provider)
                .and_then(|tail| tail.strip_prefix(':'))
                .unwrap_or(name)
                .to_owned()
        })
        .or_else(|| default_output_name(&details.target, id, i18n))
        .unwrap_or_else(|| i18n.t("zone-clients-output"));
    let offline = device.is_none_or(|d| d.status == DeviceStatus::Disconnected || d.candidate_online == Some(false));
    Label {
        name,
        provider,
        offline,
    }
}

fn save(page: Entity, editor: &Editor, actions: &mut InlinePage, commands: &mut Commands) {
    if actions.busy {
        return;
    }
    let changes = editor.draft.changes();
    if changes.is_empty() {
        return;
    }
    let owner = editor.owner;
    let zone_id = editor.target.zone_id.clone();
    actions.busy = true;
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = settings::save_zone_preference(&ivk, zone_id, ZonePreference::Channels(changes)).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(mut actions) = world.get_mut::<InlinePage>(page) else {
                return;
            };
            actions.busy = false;
            let i18n = world.resource::<I18n>();
            let failure = match result {
                Ok(SetZonePreferenceOutcome::Accepted { .. }) => {
                    let saved = i18n.t("zone-channels-saved");
                    world.trigger(RequestClose { source: page });
                    // Other outputs may have been edited via CLI while this draft was open.
                    world.trigger(RefreshDialog(owner));
                    world.trigger(ShowToast::success(saved));
                    return;
                }
                Ok(SetZonePreferenceOutcome::Rejected { .. }) => "settings-audio-zone-transport-stale",
                Err(error) => {
                    warn!(%error, "could not save Zone channel assignments");
                    "zone-channels-save-failed"
                }
            };
            world.trigger(ShowToast::warning(i18n.t(failure)));
        });
        Ok(cq)
    }));
}
