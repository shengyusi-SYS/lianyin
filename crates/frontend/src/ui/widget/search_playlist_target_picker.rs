use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::Activate,
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    invoke::{
        AddSearchMusicToPlaylistInvoke, AddSearchMusicToPlaylistReturn, GetZoneDirectoryInvoke,
        GetZonePlaybackSnapshotInvoke, GetZoneQueuesInvoke, InvokeSenderTrait, QueueInsertPosition,
        RemoteZonePlaybackAuthority, ZoneQueueAddSource,
    },
    player_state::ZoneControlAuthorityState,
    zone_control::{JoinedZoneTarget, ZoneQueueInfo, ZoneQueueRef, ZoneTarget},
};
use ui_widget::controls::toast::ShowToast;

use crate::{
    invoke_sender::InvokeSender,
    plugin::{AsyncTask, DeferredTask},
    ui::{player_state_cache::PlayerStateCache, popup::PopupLayer},
};

use super::music_item_menu::SearchRow;
mod presentation;

#[derive(Event, Clone)]
pub(crate) struct OpenSearchPlaylistTargetPicker(pub ZoneQueueAddSource, pub QueueInsertPosition);

#[derive(Component, Event, Clone)]
pub(crate) struct PlayMusicNext(pub ZoneQueueAddSource, pub Option<SearchRow>);

#[derive(Resource, Default)]
struct PlayNextPending(bool, Option<SearchRow>);

#[derive(Component)]
struct SearchPlaylistTargetOverlay {
    generation: u64,
}

#[derive(Component)]
struct SearchPlaylistTargetLoading;

#[derive(Component)]
struct SearchPlaylistTargetClosing;

#[derive(Component)]
struct SearchPlaylistTargetScrollBody;

#[derive(Component)]
struct SearchPlaylistTargetSummary;

#[derive(Component)]
struct SearchPlaylistTargetConfirm {
    generation: u64,
}

#[derive(Component)]
struct SearchPlaylistTargetCancel {
    generation: u64,
}

#[derive(Component)]
struct SearchPlaylistTargetChoice {
    generation: u64,
    target: SelectedPlaylistTarget,
}

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
struct SearchPlaylistPositionChoice {
    generation: u64,
    position: QueueInsertPosition,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SelectedPlaylistTarget {
    zone_target: ZoneTarget,
    remote: Option<RemoteZonePlaybackAuthority>,
    zone_name: String,
    queue_id: String,
    queue_name: String,
}

struct SearchPlaylistTargetSession {
    generation: u64,
    target: ZoneQueueAddSource,
    overlay: Entity,
    selected: Option<SelectedPlaylistTarget>,
    submitting: bool,
}

#[derive(Resource, Default)]
struct SearchPlaylistTargetState {
    generation: u64,
    current: Option<SearchPlaylistTargetSession>,
}

#[derive(Clone)]
struct ZonePlaylistTargets {
    zone_target: ZoneTarget,
    remote: Option<RemoteZonePlaybackAuthority>,
    zone_name: String,
    browse_queue_id: Option<String>,
    queues: Vec<ZoneQueueInfo>,
}

pub struct SearchPlaylistTargetPickerPlugin;

impl Plugin for SearchPlaylistTargetPickerPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<SearchPlaylistTargetState>()
            .init_resource::<PlayNextPending>()
            .add_observer(play_music_next)
            .add_observer(open_search_playlist_target_picker)
            .add_observer(select_search_playlist_target)
            .add_observer(submit_search_playlist_target)
            .add_observer(cancel_search_playlist_target)
            .add_observer(close_search_playlist_target_request);
    }
}

fn session_matches(state: &SearchPlaylistTargetState, generation: u64, overlay: Entity) -> bool {
    state
        .current
        .as_ref()
        .is_some_and(|session| session.generation == generation && session.overlay == overlay)
}

fn active_authority_zone_id(cache: Option<&PlayerStateCache>) -> Option<&ZoneTarget> {
    let snapshot = cache?.control_authority_snapshot.as_ref()?;
    match &snapshot.authority {
        ZoneControlAuthorityState::Active { target } => Some(target),
        _ => None,
    }
}

fn defer_close(commands: &mut Commands, overlay: Entity) {
    commands
        .entity(overlay)
        .insert((Visibility::Hidden, InteractionDisabled, SearchPlaylistTargetClosing));
    commands.trigger(DeferredTask::next(move |commands| {
        commands.entity(overlay).despawn();
    }));
}

fn close_current_in_world(world: &mut World, generation: u64, overlay: Entity) -> bool {
    let matches = world
        .get_resource::<SearchPlaylistTargetState>()
        .is_some_and(|state| session_matches(state, generation, overlay));
    if !matches {
        return false;
    }
    world.resource_mut::<SearchPlaylistTargetState>().current = None;
    defer_close(&mut world.commands(), overlay);
    true
}

fn open_search_playlist_target_picker(
    ev: On<OpenSearchPlaylistTargetPicker>,
    mut commands: Commands,
    popup_layers: Query<Entity, With<PopupLayer>>,
    existing: Query<Entity, (With<SearchPlaylistTargetOverlay>, Without<SearchPlaylistTargetClosing>)>,
    mut state: ResMut<SearchPlaylistTargetState>,
) {
    let Ok(popup_layer) = popup_layers.single() else { return };
    for overlay in &existing {
        defer_close(&mut commands, overlay);
    }

    state.generation = state.generation.wrapping_add(1);
    let generation = state.generation;
    let position = ev.1;
    let overlay = commands
        .spawn((
            ChildOf(popup_layer),
            Name::new("SearchPlaylistTargetOverlay"),
            SearchPlaylistTargetOverlay { generation },
            ui_widget::DialogOverlay,
            ui_widget::ManagedDialogClose,
            super::picker_dialog::overlay_skin(),
            GlobalZIndex(230),
        ))
        .id();
    state.current = Some(SearchPlaylistTargetSession {
        generation,
        target: ev.0.clone(),
        overlay,
        selected: None,
        submitting: false,
    });
    commands.queue(move |world: &mut World| {
        if world
            .get_resource::<SearchPlaylistTargetState>()
            .is_some_and(|state| session_matches(state, generation, overlay))
        {
            presentation::mount(world, overlay, generation, position);
        }
    });

    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = local_targets(&ivk).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| match result {
            Ok((zones, joined)) => {
                if !append_targets(world, overlay, generation, zones, joined.len()) {
                    return;
                }
                for zone in joined {
                    world.trigger(AsyncTask::spawn(async move |ivk| {
                        let result = joined_target(&ivk, zone).await;
                        let mut queue = CommandQueue::default();
                        queue.push(move |world: &mut World| {
                            append_targets(world, overlay, generation, result.into_iter().collect(), 0);
                        });
                        Ok(queue)
                    }));
                }
            }
            Err(_) if close_current_in_world(world, generation, overlay) => {
                let message = world
                    .resource::<crate::i18n::I18n>()
                    .t("search-playlist-target-load-failed");
                world.trigger(ShowToast::warning(message).duration_ms(5000));
            }
            Err(_) => {}
        });
        Ok(cq)
    }));
}

// Both directories are local. A joined host may be offline, so never wait on it
// before presenting the queues owned by this device.
async fn local_targets(ivk: &InvokeSender) -> anyhow::Result<(Vec<ZonePlaylistTargets>, Vec<JoinedZoneTarget>)> {
    let directory = ivk
        .get_zone_directory(GetZoneDirectoryInvoke { endpoint_id: None })
        .await?;
    let mut joined = ivk.get_joined_zones().await?;
    joined.retain(|remote| !directory.zones.iter().any(|local| local.target == remote.target));
    let mut zones = Vec::with_capacity(directory.zones.len());
    for zone in directory.zones {
        zones.push(load_queues(ivk, zone.target, zone.name, None).await?);
    }
    Ok((zones, joined))
}

async fn joined_target(ivk: &InvokeSender, zone: JoinedZoneTarget) -> Option<ZonePlaylistTargets> {
    let snapshot = ivk
        .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke {
            target: zone.target.clone(),
        })
        .await
        .ok()?;
    if snapshot.target != zone.target
        || !snapshot
            .members
            .iter()
            .any(|member| member.membership_id == zone.membership_id)
        || !snapshot
            .caller_capabilities
            .allows(lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT)
    {
        return None;
    }
    let authority = RemoteZonePlaybackAuthority {
        host_runtime_epoch: snapshot.host_runtime_epoch,
        membership_id: zone.membership_id,
    };
    load_queues(ivk, zone.target, snapshot.name, Some(authority)).await.ok()
}

async fn load_queues(
    ivk: &InvokeSender,
    zone_target: ZoneTarget,
    zone_name: String,
    remote: Option<RemoteZonePlaybackAuthority>,
) -> anyhow::Result<ZonePlaylistTargets> {
    // The host snapshot doesn't contain this user's browsing selection.
    let snapshot = ivk
        .get_zone_queues(GetZoneQueuesInvoke {
            target: zone_target.clone(),
        })
        .await?;
    anyhow::ensure!(
        snapshot.directory.target == zone_target,
        "Queue directory target mismatch"
    );
    Ok(ZonePlaylistTargets {
        zone_target,
        remote,
        zone_name,
        browse_queue_id: snapshot.browse_queue_id,
        queues: snapshot.directory.queues,
    })
}

fn default_target(
    zones: &[ZonePlaylistTargets],
    authority_zone_id: Option<&ZoneTarget>,
) -> Option<SelectedPlaylistTarget> {
    let zone_id = authority_zone_id?;
    let zone = zones.iter().find(|zone| &zone.zone_target == zone_id)?;
    let queue_id = zone.browse_queue_id.as_ref()?;
    let queue = zone.queues.iter().find(|queue| &queue.id == queue_id)?;
    Some(SelectedPlaylistTarget {
        zone_target: zone.zone_target.clone(),
        remote: zone.remote,
        zone_name: zone.zone_name.clone(),
        queue_id: queue.id.clone(),
        queue_name: queue.name.clone(),
    })
}

fn summary_text(i18n: &crate::i18n::I18n, selected: Option<&SelectedPlaylistTarget>) -> String {
    let Some(selected) = selected else {
        return i18n.t("search-playlist-target-unselected");
    };
    let mut args = FluentArgs::new();
    args.set("zone", selected.zone_name.clone());
    args.set("queue", selected.queue_name.clone());
    i18n.t_args("search-playlist-target-summary", &args)
}

fn append_targets(
    world: &mut World,
    overlay: Entity,
    generation: u64,
    zones: Vec<ZonePlaylistTargets>,
    additional: usize,
) -> bool {
    world.resource_scope(|world, mut state: Mut<SearchPlaylistTargetState>| {
        let Some(session) = state.current.as_mut() else {
            return false;
        };
        if session.generation != generation || session.overlay != overlay {
            return false;
        }
        // Resolve against the current controller without replacing a user's selection.
        if session.selected.is_none() {
            session.selected = default_target(&zones, active_authority_zone_id(world.get_resource()));
        }
        presentation::append(world, session, zones, additional);
        true
    })
}

fn select_search_playlist_target(
    ev: On<Activate>,
    choices: Query<&SearchPlaylistTargetChoice>,
    mut state: ResMut<SearchPlaylistTargetState>,
    i18n: Res<crate::i18n::I18n>,
    mut commands: Commands,
) {
    let Ok(choice) = choices.get(ev.entity) else { return };
    let Some(session) = state.current.as_mut() else { return };
    if session.generation != choice.generation || session.submitting {
        return;
    }
    session.selected = Some(choice.target.clone());
    let overlay = session.overlay;
    let row = ev.entity;
    let summary = summary_text(&i18n, Some(&choice.target));
    commands.queue(move |world: &mut World| presentation::select(world, overlay, row, summary));
}

fn submit_search_playlist_target(
    ev: On<Activate>,
    confirms: Query<&SearchPlaylistTargetConfirm>,
    positions: Query<(&SearchPlaylistPositionChoice, Has<Checked>)>,
    mut state: ResMut<SearchPlaylistTargetState>,
    mut commands: Commands,
) {
    let Ok(confirm) = confirms.get(ev.entity) else { return };
    let generation = confirm.generation;
    let position = positions
        .iter()
        .find_map(|(choice, checked)| (checked && choice.generation == generation).then_some(choice.position))
        .unwrap_or(QueueInsertPosition::End);
    let Some(session) = state.current.as_mut() else { return };
    if session.generation != generation || session.submitting {
        return;
    }
    let Some(selected) = session.selected.clone() else {
        return;
    };
    session.submitting = true;
    let overlay = session.overlay;
    let target = session.target.clone();
    commands.queue(move |world: &mut World| {
        presentation::submitting(world, overlay, true);
        submit_queue_add(world, target, selected, position, Some((generation, overlay)));
    });
}

fn finish_queue_add(
    world: &mut World,
    selected: SelectedPlaylistTarget,
    picker: Option<(u64, Entity)>,
    outcome: Option<&AddSearchMusicToPlaylistReturn>,
) {
    let success = outcome.is_some_and(|outcome| {
        outcome.receipt.queue
            == ZoneQueueRef {
                target: selected.zone_target.clone(),
                queue_id: selected.queue_id.clone(),
            }
            && outcome.receipt.result.is_ok()
    });
    if let Some((generation, overlay)) = picker {
        if !world
            .get_resource::<SearchPlaylistTargetState>()
            .is_some_and(|state| session_matches(state, generation, overlay))
        {
            return;
        }
        if success {
            close_current_in_world(world, generation, overlay);
        } else {
            if let Some(session) = world.resource_mut::<SearchPlaylistTargetState>().current.as_mut() {
                session.submitting = false;
            }
            presentation::submitting(world, overlay, false);
        }
    } else {
        world.resource_mut::<PlayNextPending>().0 = false;
    }
    let i18n = world.resource::<crate::i18n::I18n>();
    let incomplete = success && outcome.is_some_and(|result| !result.issues.is_empty());
    let message = if incomplete {
        i18n.t("playlist-update-incomplete")
    } else if success {
        let mut args = FluentArgs::new();
        args.set("zone", selected.zone_name);
        args.set("queue", selected.queue_name);
        i18n.t_args("search-playlist-target-success", &args)
    } else {
        i18n.t("search-playlist-target-failed")
    };
    let row = if picker.is_none() {
        world.resource_mut::<PlayNextPending>().1.take()
    } else {
        None
    };
    if let Some(row) = row {
        row.report(world, message);
        return;
    }
    let toast = if success && !incomplete {
        ShowToast::success(message)
    } else {
        ShowToast::warning(message)
    };
    world.commands().trigger(toast.duration_ms(4000));
}

fn submit_queue_add(
    world: &mut World,
    target: ZoneQueueAddSource,
    selected: SelectedPlaylistTarget,
    position: QueueInsertPosition,
    picker: Option<(u64, Entity)>,
) {
    let refresh = match crate::ui::view::playlist::begin_queue_add_refresh(
        world,
        &ZoneQueueRef {
            target: selected.zone_target.clone(),
            queue_id: selected.queue_id.clone(),
        },
    ) {
        Ok(refresh) => refresh,
        Err(()) => {
            finish_queue_add(world, selected, picker, None);
            return;
        }
    };
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .add_search_music_to_playlist(AddSearchMusicToPlaylistInvoke {
                source: target,
                zone_target: selected.zone_target.clone(),
                remote: selected.remote,
                queue_id: selected.queue_id.clone(),
                position,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            // Refresh even on failure/uncertain outcome, and even if the picker has since closed.
            if let Some(refresh) = refresh {
                world.commands().trigger(refresh);
            }
            finish_queue_add(world, selected, picker, result.as_ref().ok());
        });
        Ok(cq)
    }));
}

fn play_music_next(ev: On<PlayMusicNext>, mut commands: Commands, mut pending: ResMut<PlayNextPending>) {
    if pending.0 {
        return;
    }
    pending.0 = true;
    pending.1 = ev.1.clone();
    let target = ev.0.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = async {
            let authority = ivk.get_control_authority_snapshot().await?;
            let ZoneControlAuthorityState::Active { target: zone_target } = &authority.snapshot.authority else {
                return Ok(None);
            };
            let snapshot = ivk
                .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke {
                    target: zone_target.clone(),
                })
                .await?;
            anyhow::ensure!(
                snapshot.target == *zone_target && snapshot.workspace.target == *zone_target,
                "Queue target mismatch"
            );
            // The playing queue and its name share one host snapshot. Browsing another
            // queue only affects the manual picker, even while playback is paused.
            let Some(queue) = snapshot
                .workspace
                .queues
                .into_iter()
                .find(|queue| Some(&queue.id) == snapshot.player.music_list_id.as_ref())
            else {
                return Ok(None);
            };
            let remote = if authority.snapshot.local_endpoint_id == Some(zone_target.host_endpoint_id) {
                None
            } else {
                if !snapshot
                    .caller_capabilities
                    .allows(lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT)
                {
                    return Ok(None);
                }
                let Some(member) = snapshot
                    .members
                    .iter()
                    .find(|member| Some(member.endpoint_id) == authority.snapshot.local_endpoint_id)
                else {
                    return Ok(None);
                };
                Some(RemoteZonePlaybackAuthority {
                    host_runtime_epoch: snapshot.host_runtime_epoch,
                    membership_id: member.membership_id,
                })
            };
            let latest = ivk.get_control_authority_snapshot().await?;
            if latest.control_authority_revision != authority.control_authority_revision
                || latest.authority != authority.authority
            {
                return Ok(None);
            }
            Ok::<_, anyhow::Error>(Some(SelectedPlaylistTarget {
                zone_target: snapshot.target,
                remote,
                zone_name: snapshot.name,
                queue_id: queue.id,
                queue_name: queue.name,
            }))
        }
        .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| match result {
            Ok(Some(selected)) => submit_queue_add(world, target, selected, QueueInsertPosition::Next, None),
            Ok(None) => {
                *world.resource_mut::<PlayNextPending>() = PlayNextPending::default();
                world
                    .commands()
                    .trigger(OpenSearchPlaylistTargetPicker(target, QueueInsertPosition::Next));
            }
            Err(_) => {
                world.resource_mut::<PlayNextPending>().0 = false;
                let message = world.resource::<crate::i18n::I18n>().t("search-playlist-target-failed");
                let row = world.resource_mut::<PlayNextPending>().1.take();
                if let Some(row) = row {
                    row.report(world, message);
                } else {
                    world.commands().trigger(ShowToast::warning(message));
                }
            }
        });
        Ok(cq)
    }));
}

fn cancel_search_playlist_target(
    ev: On<Activate>,
    cancels: Query<&SearchPlaylistTargetCancel>,
    state: Res<SearchPlaylistTargetState>,
    mut commands: Commands,
) {
    let Ok(cancel) = cancels.get(ev.entity) else { return };
    let Some(session) = state.current.as_ref() else { return };
    if session.generation != cancel.generation || session.submitting {
        return;
    }
    let overlay = session.overlay;
    commands.trigger(ui_widget::RequestDialogClose { entity: overlay });
}

fn close_search_playlist_target_request(
    mut ev: On<ui_widget::RequestDialogClose>,
    overlays: Query<&SearchPlaylistTargetOverlay>,
    mut state: ResMut<SearchPlaylistTargetState>,
    mut commands: Commands,
) {
    let Ok(marker) = overlays.get(ev.entity) else { return };
    ev.propagate(false);
    let Some(session) = state.current.as_ref() else { return };
    if session.generation != marker.generation || session.overlay != ev.entity || session.submitting {
        return;
    }
    state.current = None;
    defer_close(&mut commands, ev.entity);
}

#[cfg(test)]
mod tests {
    use super::*;
    use lianyin_share::structs::{
        invoke::GetZoneQueuesReturn,
        invoke::Ivk,
        music::MusicId,
        player_state::{PlaybackState, PlayerState, ZoneSyncSnapshot},
        zone_control::*,
    };
    use tokio::sync::mpsc;
    use ui_widget::controls::toast::ToastLevel;

    #[derive(Resource, Default)]
    struct CapturedTasks(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct CapturedToasts(Vec<ShowToast>);

    fn capture_task(mut ev: On<AsyncTask>, mut tasks: ResMut<CapturedTasks>) {
        tasks.0.push(AsyncTask(ev.0.take()));
    }

    fn capture_toast(ev: On<ShowToast>, mut toasts: ResMut<CapturedToasts>) {
        toasts.0.push(ev.event().clone());
    }

    fn queue(id: &str, name: &str) -> ZoneQueueInfo {
        ZoneQueueInfo {
            id: id.to_string(),
            name: name.to_string(),
        }
    }

    fn queue_directory(current: Option<&str>) -> GetZoneQueuesReturn {
        GetZoneQueuesReturn {
            directory: ZoneQueues {
                target: crate::zone_test_support::target("zone-a"),
                revision: 1,
                queues: vec![ZoneQueueInfo {
                    id: "queue-a".into(),
                    name: "Road trip".into(),
                }],
            },
            browse_queue_id: current.map(str::to_owned),
        }
    }

    fn shared_snapshot() -> ZoneSharedSnapshot {
        let target = crate::zone_test_support::target("zone-a");
        ZoneSharedSnapshot {
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(1),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 1,
            input_id: 1,
            playback_intent: PlaybackState::Paused,
            name: "Living room".into(),
            player: PlayerState::new()
                .with_zone_id(target.zone_id.clone())
                .with_music_list_id("queue-a".into()),
            sync: ZoneSyncSnapshot {
                zone_id: target.zone_id.clone(),
                ..default()
            },
            devices: vec![],
            members: vec![],
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            workspace: queue_directory(Some("queue-a")).directory,
            queues: vec![],
            queue_metadata: None,
            cleanup: vec![],
        }
    }

    fn successful_add(target: ZoneTarget, queue_id: String) -> AddSearchMusicToPlaylistReturn {
        ZoneQueueEditOutcome {
            source_sharing: None,
            receipt: ZoneQueueEditReceipt {
                queue: ZoneQueueRef { target, queue_id },
                operation_id: ZoneEditOperationId {
                    session: ZoneInputSession {
                        host_runtime_epoch: uuid::Uuid::from_u128(1),
                        session_id: uuid::Uuid::from_u128(2),
                        membership_id: uuid::Uuid::from_u128(3),
                    },
                    sequence: 1,
                },
                result: Ok(ZoneQueueEditCommit {
                    version: None,
                    changed: true,
                    inserted_entries: vec![],
                }),
            },
            issues: vec![],
            superseded_zones: vec![],
        }
    }

    fn zones() -> Vec<ZonePlaylistTargets> {
        vec![
            ZonePlaylistTargets {
                zone_target: crate::zone_test_support::target("zone-a"),
                remote: None,
                zone_name: "Living room".into(),
                browse_queue_id: Some("queue-a".into()),
                queues: vec![queue("queue-a", "Same name")],
            },
            ZonePlaylistTargets {
                zone_target: crate::zone_test_support::target("zone-b"),
                remote: None,
                zone_name: "Phone".into(),
                browse_queue_id: Some("queue-b".into()),
                queues: vec![queue("queue-b", "Same name")],
            },
        ]
    }

    fn install_test_icons(app: &mut App) {
        app.init_resource::<Assets<Image>>();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons });
    }

    fn control_zone(world: &mut World, zone: &str, revision: u64) {
        let target = crate::zone_test_support::target(zone);
        world.init_resource::<PlayerStateCache>();
        world
            .resource_mut::<PlayerStateCache>()
            .apply_control_authority_snapshot(&lianyin_share::structs::player_state::ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(target.host_endpoint_id),
                control_authority_revision: revision,
                authority: ZoneControlAuthorityState::Active { target },
                summaries: Vec::new(),
            });
    }

    fn picker_base() -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            bevy_resvg::prelude::SvgPlugin,
        ))
        .add_plugins(bevy::input_focus::InputFocusPlugin)
        .add_plugins(bevy::ui_widgets::ButtonPlugin)
        .add_plugins(bevy::ui_widgets::RadioGroupPlugin)
        .add_plugins((ui_widget::DialogPlugin, ui_widget::design_system::OverlayPlugin))
        .add_plugins(SearchPlaylistTargetPickerPlugin)
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<CapturedTasks>()
        .init_resource::<CapturedToasts>()
        .add_observer(capture_task)
        .add_observer(capture_toast);
        install_test_icons(&mut app);
        app
    }

    fn picker_app(authority_zone_id: Option<&str>) -> (App, Entity) {
        let (mut app, overlay) = picker_shell(QueueInsertPosition::End);
        if let Some(zone) = authority_zone_id {
            control_zone(app.world_mut(), zone, 1);
        }
        append_targets(app.world_mut(), overlay, 1, zones(), 0);
        app.world_mut().flush();
        (app, overlay)
    }

    fn picker_shell(position: QueueInsertPosition) -> (App, Entity) {
        let mut app = picker_base();
        let overlay = app
            .world_mut()
            .spawn((
                SearchPlaylistTargetOverlay { generation: 1 },
                ui_widget::DialogOverlay,
                ui_widget::ManagedDialogClose,
            ))
            .id();
        app.world_mut().resource_mut::<SearchPlaylistTargetState>().current = Some(SearchPlaylistTargetSession {
            generation: 1,
            target: ZoneQueueAddSource::Music {
                selection: None,
                music_id: MusicId::from(uuid::Uuid::from_u128(7)),
                endpoint_id: Some("remote-a".into()),
            },
            overlay,
            selected: None,
            submitting: false,
        });
        presentation::mount(app.world_mut(), overlay, 1, position);
        app.world_mut().flush();
        (app, overlay)
    }

    fn is_descendant_of(world: &World, mut entity: Entity, ancestor: Entity) -> bool {
        while let Some(parent) = world.get::<ChildOf>(entity) {
            if parent.parent() == ancestor {
                return true;
            }
            entity = parent.parent();
        }
        false
    }

    #[tokio::test]
    async fn search_playlist_add_ui_shows_local_queues_before_remote_reply_and_keeps_focus() {
        let mut app = picker_base();
        let target = ZoneQueueAddSource::Music {
            selection: None,
            music_id: MusicId::from(uuid::Uuid::from_u128(7)),
            endpoint_id: None,
        };
        app.world_mut()
            .trigger(OpenSearchPlaylistTargetPicker(target.clone(), QueueInsertPosition::End));
        app.world_mut().flush();
        assert!(
            app.world_mut()
                .query_filtered::<Entity, With<SearchPlaylistTargetOverlay>>()
                .iter(app.world())
                .next()
                .is_none(),
            "the real open entry requires a PopupLayer"
        );
        assert!(app.world().resource::<CapturedTasks>().0.is_empty());

        let popup_layer = app.world_mut().spawn(PopupLayer).id();
        control_zone(app.world_mut(), "zone-b", 1);
        app.world_mut()
            .trigger(OpenSearchPlaylistTargetPicker(target, QueueInsertPosition::End));
        app.world_mut().flush();

        let overlay = app
            .world_mut()
            .query_filtered::<Entity, With<SearchPlaylistTargetOverlay>>()
            .single(app.world())
            .expect("real open entry creates one overlay");

        let loading = app
            .world_mut()
            .query_filtered::<Entity, With<SearchPlaylistTargetLoading>>()
            .single(app.world())
            .expect("loading content");
        assert_eq!(
            app.world().get::<ChildOf>(overlay).map(ChildOf::parent),
            Some(popup_layer)
        );
        let panel_before_load = app
            .world()
            .get::<ui_widget::design_system::ModalParts>(overlay)
            .expect("managed picker supplies its modal panel")
            .dialog;
        assert!(is_descendant_of(app.world(), panel_before_load, overlay));
        assert!(is_descendant_of(app.world(), loading, panel_before_load));
        app.world_mut()
            .resource_mut::<bevy::input_focus::InputFocus>()
            .set(panel_before_load, bevy::input_focus::FocusCause::Navigated);
        assert_eq!(
            app.world().get::<Text>(loading).map(|text| text.0.as_str()),
            Some("Loading queues…")
        );
        assert_eq!(app.world().resource::<CapturedTasks>().0.len(), 1);

        let mut task = app
            .world_mut()
            .resource_mut::<CapturedTasks>()
            .0
            .pop()
            .expect("open captures one load task");
        let run = task.0.take().expect("load task body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::GetZoneDirectory(zones_reply, _) = ivk_rx.recv().await.expect("zones invoke") else {
            panic!("directory invoke");
        };
        zones_reply
            .send(Ok(ZoneDirectory {
                schema_version: 1,
                zones: vec![ZoneSummary {
                    target: crate::zone_test_support::target("zone-a"),
                    name: "Living room".into(),
                }],
            }))
            .unwrap();
        let Ivk::GetJoinedZones(reply) = ivk_rx.recv().await.unwrap() else {
            panic!("joined zones");
        };
        let mut remote = crate::zone_test_support::target("remote");
        remote.host_endpoint_id = "22".repeat(32).parse().unwrap();
        reply
            .send(Ok(vec![JoinedZoneTarget {
                target: remote,
                relationship_epoch: 1,
                name: "Bedroom".into(),
                membership_id: uuid::Uuid::from_u128(13),
                status: JoinedZoneStatus::Joined,
            }]))
            .unwrap();
        let Ivk::GetZoneQueues(snapshot_reply, params) = ivk_rx.recv().await.unwrap() else {
            panic!("queues");
        };
        assert_eq!(params.target, crate::zone_test_support::target("zone-a"));
        snapshot_reply.send(Ok(queue_directory(Some("queue-a")))).unwrap();
        let mut cq = invocation.await.expect("task joins").expect("task returns CQ");
        control_zone(app.world_mut(), "zone-a", 2);
        cq.apply(app.world_mut());
        app.world_mut().flush();
        let session = app
            .world()
            .resource::<SearchPlaylistTargetState>()
            .current
            .as_ref()
            .unwrap();
        assert_eq!(
            session.selected.as_ref().map(|target| target.queue_id.as_str()),
            Some("queue-a"),
            "the initial selection follows the zone controlled when loading finishes"
        );
        assert_eq!(
            app.world()
                .get::<ui_widget::design_system::ModalParts>(overlay)
                .expect("loaded picker keeps its modal panel")
                .dialog,
            panel_before_load,
            "loading completion preserves the panel that owns native modal focus"
        );
        assert_eq!(
            app.world().resource::<bevy::input_focus::InputFocus>().get(),
            Some(panel_before_load)
        );
        let local_row = app
            .world_mut()
            .query_filtered::<Entity, (With<SearchPlaylistTargetChoice>, With<Checked>)>()
            .single(app.world())
            .expect("local queue is usable before any remote reply");
        let mut remote = app
            .world_mut()
            .resource_mut::<CapturedTasks>()
            .0
            .pop()
            .expect("joined zones load independently");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(remote.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetZonePlaybackSnapshot(reply, _) = ivk_rx.recv().await.unwrap() else {
            panic!("remote access check");
        };
        reply.send(Err(anyhow::anyhow!("offline"))).unwrap();
        invocation.await.unwrap().unwrap().apply(app.world_mut());
        assert!(!app.world().entities().contains(loading));
        assert!(app.world().get::<Checked>(local_row).is_some());
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<SearchPlaylistTargetScrollBody>>()
                .iter(app.world())
                .count(),
            1
        );
        let choice = app
            .world_mut()
            .query::<&SearchPlaylistTargetChoice>()
            .single(app.world())
            .expect("loaded target choice");
        assert_eq!(
            (choice.target.zone_name.as_str(), choice.target.queue_name.as_str()),
            ("Living room", "Road trip")
        );
    }

    #[test]
    fn search_playlist_target_directed_close_preserves_busy_session_then_closes_idle_session() {
        let (mut app, overlay) = picker_app(Some("zone-a"));
        app.world_mut()
            .resource_mut::<SearchPlaylistTargetState>()
            .current
            .as_mut()
            .unwrap()
            .submitting = true;
        app.world_mut()
            .trigger(ui_widget::RequestDialogClose { entity: overlay });
        app.world_mut().flush();
        assert!(session_matches(
            app.world().resource::<SearchPlaylistTargetState>(),
            1,
            overlay
        ));
        assert!(app.world().get::<SearchPlaylistTargetClosing>(overlay).is_none());

        app.world_mut()
            .resource_mut::<SearchPlaylistTargetState>()
            .current
            .as_mut()
            .unwrap()
            .submitting = false;
        app.world_mut()
            .trigger(ui_widget::RequestDialogClose { entity: overlay });
        app.world_mut().flush();
        assert!(
            app.world().resource::<SearchPlaylistTargetState>().current.is_none(),
            "targeted close must release the idle picker session"
        );
        assert_eq!(app.world().get::<Visibility>(overlay), Some(&Visibility::Hidden));
        assert!(app.world().get::<SearchPlaylistTargetClosing>(overlay).is_some());
    }

    #[test]
    fn search_playlist_add_ui_default_target_requires_exact_authority_zone_and_queue() {
        let zones = zones();
        let zone_b = crate::zone_test_support::target("zone-b");
        let selected = default_target(&zones, Some(&zone_b)).expect("exact authority target exists");
        assert_eq!(
            (selected.zone_target.zone_id.as_str(), selected.queue_id.as_str()),
            ("zone-b", "queue-b")
        );
        let mut invalid = zones.clone();
        invalid[1].browse_queue_id = Some("queue-a".into());
        assert!(default_target(&invalid, Some(&zone_b)).is_none());
        let mut other_host = zone_b.clone();
        other_host.host_endpoint_id = "22".repeat(32).parse().unwrap();
        assert!(default_target(&zones, Some(&other_host)).is_none());
    }

    #[test]
    fn search_playlist_add_ui_default_uses_only_active_authority_and_never_overwrites_user_target() {
        let (mut app, overlay) = picker_shell(QueueInsertPosition::End);
        let world = app.world_mut();
        let mut zones = zones();
        let b = zones.pop().unwrap();
        append_targets(world, overlay, 1, vec![b], 1);
        let first = world
            .query_filtered::<Entity, With<SearchPlaylistTargetChoice>>()
            .single(world)
            .unwrap();
        world.trigger(Activate { entity: first });
        world.flush();
        control_zone(world, "zone-a", 2);
        append_targets(world, overlay, 1, zones, 0);
        assert!(world.get::<Checked>(first).is_some());
        let session = world.resource::<SearchPlaylistTargetState>().current.as_ref().unwrap();
        assert_eq!(session.selected.as_ref().unwrap().queue_id, "queue-b");

        let mut cache = world.resource_mut::<PlayerStateCache>();
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.control_authority_snapshot.as_mut().unwrap().authority = ZoneControlAuthorityState::Frozen {
                last_target: Some(crate::zone_test_support::target("zone-a")),
            };
        });
        assert_eq!(active_authority_zone_id(Some(&cache)), None);
    }

    #[test]
    fn search_playlist_add_ui_layout_keeps_position_fixed_and_defaults_to_end() {
        let (mut app, _) = picker_app(Some("zone-a"));
        let body = app
            .world_mut()
            .query_filtered::<Entity, With<SearchPlaylistTargetScrollBody>>()
            .single(app.world())
            .expect("one scroll body");
        let positions: Vec<_> = app
            .world_mut()
            .query::<(Entity, &SearchPlaylistPositionChoice, Has<Checked>)>()
            .iter(app.world())
            .map(|(entity, choice, checked)| (entity, choice.position, checked))
            .collect();
        assert_eq!(positions.len(), 2);
        assert!(
            positions
                .iter()
                .any(|(_, position, checked)| { *position == QueueInsertPosition::End && *checked })
        );
        assert!(
            positions
                .iter()
                .all(|(entity, _, _)| !is_descendant_of(app.world(), *entity, body))
        );

        let choices: Vec<_> = app
            .world_mut()
            .query_filtered::<Entity, With<SearchPlaylistTargetChoice>>()
            .iter(app.world())
            .collect();
        assert_eq!(choices.len(), 2);
        assert!(
            choices
                .iter()
                .all(|entity| is_descendant_of(app.world(), *entity, body))
        );
        let checked = app
            .world_mut()
            .query_filtered::<&SearchPlaylistTargetChoice, With<Checked>>()
            .single(app.world())
            .expect("one default queue");
        assert_eq!(checked.target.queue_id, "queue-a");
    }

    #[test]
    fn search_playlist_add_ui_without_valid_default_disables_confirm() {
        let (mut app, _) = picker_app(None);
        let confirm = app
            .world_mut()
            .query_filtered::<Entity, With<SearchPlaylistTargetConfirm>>()
            .single(app.world())
            .expect("confirm button");
        assert!(app.world().get::<InteractionDisabled>(confirm).is_some());
        assert!(
            app.world()
                .resource::<SearchPlaylistTargetState>()
                .current
                .as_ref()
                .is_some_and(|session| session.selected.is_none())
        );
    }

    #[tokio::test]
    async fn search_playlist_add_ui_selects_exact_ids_then_confirm_submits_and_failure_preserves_target() {
        let (mut app, overlay) = picker_app(Some("zone-a"));
        let queue_b = app
            .world_mut()
            .query::<(Entity, &SearchPlaylistTargetChoice)>()
            .iter(app.world())
            .find_map(|(entity, choice)| (choice.target.queue_id == "queue-b").then_some(entity))
            .expect("queue-b choice");
        app.world_mut().trigger(Activate { entity: queue_b });
        app.world_mut().flush();
        assert!(app.world().resource::<CapturedTasks>().0.is_empty());
        let selected = app
            .world()
            .resource::<SearchPlaylistTargetState>()
            .current
            .as_ref()
            .and_then(|session| session.selected.as_ref())
            .expect("selected target");
        assert_eq!(
            (selected.zone_target.zone_id.as_str(), selected.queue_id.as_str()),
            ("zone-b", "queue-b")
        );
        let checked = app
            .world_mut()
            .query_filtered::<Entity, (With<SearchPlaylistTargetChoice>, With<Checked>)>()
            .single(app.world())
            .expect("selection moves to one queue");
        assert_eq!(checked, queue_b);
        let summary = app
            .world_mut()
            .query_filtered::<&Text, With<SearchPlaylistTargetSummary>>()
            .single(app.world())
            .expect("one selected-target summary");
        assert!(
            summary.0.contains("Phone / Same name"),
            "summary reflects the selected zone and queue: {}",
            summary.0
        );

        let next = app
            .world_mut()
            .query::<(Entity, &SearchPlaylistPositionChoice)>()
            .iter(app.world())
            .find_map(|(entity, choice)| (choice.position == QueueInsertPosition::Next).then_some(entity))
            .expect("next radio");
        let position_group = app
            .world()
            .get::<ChildOf>(next)
            .expect("radio belongs to group")
            .parent();
        app.world_mut()
            .entity_mut(position_group)
            .trigger(|source| bevy::ui_widgets::ValueChange {
                source,
                value: next,
                is_final: true,
            });
        app.world_mut().flush();
        let selected_after_position_change = app
            .world()
            .resource::<SearchPlaylistTargetState>()
            .current
            .as_ref()
            .and_then(|session| session.selected.as_ref())
            .expect("position change keeps target");
        assert_eq!(
            (
                selected_after_position_change.zone_target.zone_id.as_str(),
                selected_after_position_change.queue_id.as_str()
            ),
            ("zone-b", "queue-b")
        );

        let confirm = app
            .world_mut()
            .query_filtered::<Entity, With<SearchPlaylistTargetConfirm>>()
            .single(app.world())
            .expect("confirm button");
        app.world_mut().trigger(Activate { entity: confirm });
        app.world_mut().flush();
        app.world_mut().trigger(Activate { entity: confirm });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedTasks>().0);
        assert_eq!(tasks.len(), 1, "submitting session ignores repeated confirm");
        let mut task = tasks.pop().expect("confirm emits one task");
        let run = task.0.take().expect("task body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        let Ivk::AddSearchMusicToPlaylist(reply, params) = ivk_rx.recv().await.expect("invoke sent") else {
            panic!("unexpected invoke");
        };
        assert!(
            matches!(&params.source, ZoneQueueAddSource::Music { music_id, endpoint_id, .. } if *music_id == MusicId::from(uuid::Uuid::from_u128(7)) && endpoint_id.as_deref() == Some("remote-a"))
        );
        assert_eq!(
            (params.zone_target.zone_id.as_str(), params.queue_id.as_str()),
            ("zone-b", "queue-b")
        );
        assert_eq!(params.position, QueueInsertPosition::Next);
        reply.send(Err(anyhow::anyhow!("failed"))).expect("reply failure");
        let mut cq = invocation
            .await
            .expect("task does not panic")
            .expect("task returns command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();

        let session = app
            .world()
            .resource::<SearchPlaylistTargetState>()
            .current
            .as_ref()
            .expect("failure keeps dialog open");
        let selected = session.selected.as_ref().expect("failure keeps selection");
        assert_eq!(
            (selected.zone_target.zone_id.as_str(), selected.queue_id.as_str()),
            ("zone-b", "queue-b")
        );
        assert!(!session.submitting);
        assert!(app.world().get::<InteractionDisabled>(confirm).is_none());
        let toasts = &app.world().resource::<CapturedToasts>().0;
        assert_eq!(toasts.len(), 1);
        assert_eq!(toasts[0].level, ToastLevel::Warning);

        app.world_mut().trigger(Activate { entity: confirm });
        app.world_mut().flush();
        let mut success_task = app
            .world_mut()
            .resource_mut::<CapturedTasks>()
            .0
            .pop()
            .expect("retry emits one task");
        let success_run = success_task.0.take().expect("success task body");
        let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
        let success_invocation = tokio::spawn(success_run(InvokeSender { ivk_tx }));
        let Ivk::AddSearchMusicToPlaylist(reply, params) = ivk_rx.recv().await.expect("retry invoke sent") else {
            panic!("unexpected retry invoke");
        };
        assert_eq!(
            (params.zone_target.zone_id.as_str(), params.queue_id.as_str()),
            ("zone-b", "queue-b")
        );
        reply
            .send(Ok(successful_add(params.zone_target, params.queue_id)))
            .expect("reply success");
        let mut cq = success_invocation
            .await
            .expect("success task does not panic")
            .expect("success task returns command queue");
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert!(app.world().resource::<SearchPlaylistTargetState>().current.is_none());
        assert_eq!(app.world().get::<Visibility>(overlay), Some(&Visibility::Hidden));
        let toasts = &app.world().resource::<CapturedToasts>().0;
        assert_eq!(toasts.len(), 2);
        assert_eq!(toasts[1].level, ToastLevel::Success);
    }
    #[tokio::test]
    async fn play_next_resolves_authority_target_and_falls_back_without_replaying() {
        use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};
        #[derive(Resource, Default)]
        struct Fallbacks(Vec<QueueInsertPosition>);
        for scenario in [
            "active",
            "remote",
            "entry",
            "frozen",
            "changed",
            "no-queue",
            "failure",
            "rejected",
            "wrong-target",
        ] {
            let (mut app, _) = picker_app(None);
            if scenario == "active" {
                let mut hidden = crate::ui::view::playlist::test_playlist_current_sort("queue-a", None);
                let generation = hidden.write_gate.begin_mutation().unwrap();
                assert!(hidden.write_gate.block_mutation(generation));
                app.world_mut().spawn(hidden);
            }
            app.init_resource::<Fallbacks>().add_observer(
                |ev: On<OpenSearchPlaylistTargetPicker>, mut seen: ResMut<Fallbacks>| {
                    seen.0.push(ev.1);
                },
            );
            let target = ZoneQueueAddSource::Music {
                selection: None,
                music_id: MusicId::from(uuid::Uuid::from_u128(99)),
                endpoint_id: Some("remote-source".into()),
            };
            let target = if scenario == "entry" {
                ZoneQueueAddSource::Entry {
                    entry: lianyin_share::structs::zone_control::ZoneEntryRef {
                        target: crate::zone_test_support::target("zone-a"),
                        queue_id: "queue-b".into(),
                        entry_id: uuid::Uuid::from_u128(101).into(),
                    },
                }
            } else {
                target
            };
            app.world_mut().trigger(PlayMusicNext(target.clone(), None));
            app.world_mut().trigger(PlayMusicNext(target.clone(), None));
            app.world_mut().flush();
            assert_eq!(
                app.world().resource::<CapturedTasks>().0.len(),
                1,
                "duplicate activation while resolving is suppressed"
            );
            let mut task = app.world_mut().resource_mut::<CapturedTasks>().0.pop().unwrap();
            let (ivk_tx, mut rx) = mpsc::channel(1);
            let running = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
            let mut control_target = crate::zone_test_support::target("zone-a");
            if scenario == "remote" {
                control_target.host_endpoint_id = "22".repeat(32).parse().unwrap();
            }
            let authority = ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                summaries: vec![],
                control_authority_revision: 4,
                authority: if scenario == "frozen" {
                    ZoneControlAuthorityState::Frozen {
                        last_target: Some(crate::zone_test_support::target("zone-a")),
                    }
                } else {
                    ZoneControlAuthorityState::Active {
                        target: control_target.clone(),
                    }
                },
            };
            let Ivk::GetControlAuthoritySnapshot(reply) = rx.recv().await.unwrap() else {
                panic!("authority first");
            };
            reply
                .send(Ok(lianyin_share::structs::emit::ControlAuthorityChangedMsg {
                    publication_revision: 4,
                    snapshot: authority.clone(),
                }))
                .unwrap();
            if scenario != "frozen" {
                let Ivk::GetZonePlaybackSnapshot(reply, params) = rx.recv().await.unwrap() else {
                    panic!("snapshot");
                };
                assert_eq!(params.target, control_target);
                let mut snapshot = shared_snapshot();
                if scenario == "no-queue" {
                    snapshot.player.music_list_id = None;
                }
                if scenario == "entry" {
                    snapshot.workspace.queues.insert(0, queue("queue-b", "Browsing"));
                }
                snapshot.target = control_target.clone();
                snapshot.workspace.target = control_target.clone();
                if scenario == "remote" {
                    snapshot.members.push(ZoneClientMembership {
                        endpoint_id: crate::zone_test_support::target("").host_endpoint_id,
                        membership_id: uuid::Uuid::from_u128(33),
                        relationship_epoch: 0,
                        capabilities: ZoneCapabilities::ALL,
                    });
                }
                reply.send(Ok(snapshot)).unwrap();
            }
            if !matches!(scenario, "frozen" | "no-queue") {
                let Ivk::GetControlAuthoritySnapshot(reply) = rx.recv().await.unwrap() else {
                    panic!("recheck authority");
                };
                let latest = if scenario == "changed" {
                    ZoneControlAuthoritySnapshot {
                        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                        summaries: vec![],
                        control_authority_revision: 5,
                        authority: ZoneControlAuthorityState::Active {
                            target: crate::zone_test_support::target("zone-b"),
                        },
                    }
                } else {
                    authority
                };
                reply
                    .send(Ok(lianyin_share::structs::emit::ControlAuthorityChangedMsg {
                        publication_revision: 5,
                        snapshot: latest,
                    }))
                    .unwrap();
            }
            running.await.unwrap().unwrap().apply(app.world_mut());
            app.world_mut().flush();
            if matches!(scenario, "frozen" | "changed" | "no-queue") {
                assert_eq!(app.world().resource::<Fallbacks>().0, vec![QueueInsertPosition::Next]);
                assert!(
                    app.world().resource::<CapturedTasks>().0.is_empty(),
                    "no write without a valid automatic target"
                );
            } else {
                assert!(app.world().resource::<Fallbacks>().0.is_empty());
                let mut task = app.world_mut().resource_mut::<CapturedTasks>().0.pop().unwrap();
                let (ivk_tx, mut rx) = mpsc::channel(1);
                let running = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
                let Ivk::AddSearchMusicToPlaylist(reply, params) = rx.recv().await.unwrap() else {
                    panic!("single add");
                };
                assert!(params.source == target);
                assert_eq!(
                    (params.zone_target.zone_id.as_str(), params.queue_id.as_str()),
                    ("zone-a", "queue-a")
                );
                assert_eq!(params.position, QueueInsertPosition::Next);
                assert_eq!(params.zone_target, control_target);
                assert_eq!(
                    params.remote,
                    (scenario == "remote").then_some(RemoteZonePlaybackAuthority {
                        host_runtime_epoch: uuid::Uuid::from_u128(1),
                        membership_id: uuid::Uuid::from_u128(33),
                    })
                );
                reply
                    .send(if scenario == "failure" {
                        Err(anyhow::anyhow!("failed"))
                    } else {
                        let mut outcome = successful_add(params.zone_target, params.queue_id);
                        if scenario == "rejected" {
                            outcome.receipt.result = Err(ZoneAccessError::CapabilityDenied.into());
                        }
                        if scenario == "wrong-target" {
                            outcome.receipt.queue.target.host_endpoint_id = "22".repeat(32).parse().unwrap();
                        }
                        Ok(outcome)
                    })
                    .unwrap();
                running.await.unwrap().unwrap().apply(app.world_mut());
                app.world_mut().flush();
                assert!(
                    app.world().resource::<CapturedTasks>().0.is_empty(),
                    "writes are not replayed"
                );
                assert_eq!(
                    app.world().resource::<CapturedToasts>().0.last().unwrap().level,
                    if matches!(scenario, "failure" | "rejected" | "wrong-target") {
                        ToastLevel::Warning
                    } else {
                        ToastLevel::Success
                    }
                );
            }
            assert!(!app.world().resource::<PlayNextPending>().0);
        }
    }

    #[test]
    fn play_next_picker_defaults_to_next_without_changing_normal_entry() {
        let (mut app, _) = picker_shell(QueueInsertPosition::Next);
        let checked: Vec<_> = app
            .world_mut()
            .query::<(&SearchPlaylistPositionChoice, Has<Checked>)>()
            .iter(app.world())
            .filter_map(|(choice, checked)| checked.then_some(choice.position))
            .collect();
        assert_eq!(checked, vec![QueueInsertPosition::Next]);
    }
}
