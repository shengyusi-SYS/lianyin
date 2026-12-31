//! A short-lived handoff task. Roster, playback and queue ownership stay
//! with their existing projections. The dialog only retains this choice.
mod view;
use super::*;
use crate::{
    invoke_sender::InvokeSender,
    ui::{player_state_cache::PlayerStateCache, popup::ordinary_modal, source_label::SourceLabel},
};
use lianyin_share::structs::player_state::{PlaybackState, PlayerState, ZoneControlAuthorityState};
use ui_widget::design_system::{self as ds, ButtonKind};

pub(super) fn register(app: &mut App) {
    app.init_resource::<Copies>()
        .add_systems(Update, (sync_buttons, view::sync_progress));
}

#[derive(Component, Clone)]
pub(crate) enum TransferButton {
    Quick(ZoneTarget),
    Overview,
    Detail(ZoneTarget),
    Setup(ZoneTarget),
    SetupSwitch(ZoneTarget),
}

#[derive(EntityEvent)]
pub(crate) struct Completed {
    pub entity: Entity,
}

pub(crate) fn button(from: TransferButton, i18n: &I18n, icons: &SvgIconsArc) -> impl Bundle + use<> {
    let setup = matches!(from, TransferButton::Setup(_));
    let kind = if matches!(from, TransferButton::Detail(_)) {
        ButtonKind::Secondary
    } else {
        ButtonKind::Ghost
    };
    (
        ds::labelled_button(
            i18n.t(if setup {
                "transfer-to-this-zone"
            } else {
                "transfer-playback"
            }),
            kind,
            setup.then(|| icons.arrow_right_left()),
        ),
        from,
        observe(open),
    )
}

pub(super) fn can_offer(cache: &PlayerStateCache, roster: &ZoneClientUiState) -> bool {
    cache
        .effective_current_state()
        .is_some_and(|p| p.transferable_entry().is_some())
        && cache.control_authority_snapshot.as_ref().is_some_and(|snapshot| {
            matches!(snapshot.authority, ZoneControlAuthorityState::Active { .. })
                && snapshot.summaries.len() + roster.joined.as_ref().map_or(0, Vec::len) > 1
        })
}

fn sync_buttons(
    cache: Option<Res<PlayerStateCache>>,
    roster: Option<Res<ZoneClientUiState>>,
    mut buttons: Query<(Ref<TransferButton>, &mut Node)>,
) {
    if buttons.is_empty() {
        return;
    }
    let (Some(cache), Some(roster)) = (cache, roster) else {
        return;
    };
    let dirty = cache.is_changed() || roster.is_changed();
    if !dirty && !buttons.iter().any(|(button, _)| button.is_added()) {
        return;
    }
    let current = cache.effective_current_target();
    let authority = cache.control_authority_snapshot.as_ref();
    let source = cache
        .effective_current_state()
        .filter(|p| p.transferable_entry().is_some());
    let joined = |target: &ZoneTarget| {
        roster
            .joined
            .as_ref()
            .is_some_and(|entries| entries.iter().any(|entry| &entry.target == target))
    };
    let visible = can_offer(&cache, &roster);
    let eligible = |zone: &ZoneTarget| {
        let local = authority.and_then(|a| a.local_endpoint_id) == Some(zone.host_endpoint_id);
        if !local && !joined(zone) {
            return false;
        }
        if let Some(snapshot) = cache.current_observed_snapshot(zone) {
            return snapshot.can_receive_playback(source.is_some_and(seekable)).is_ok();
        }
        !local
            || cache.zone_sync_snapshot(&zone.zone_id).is_none_or(|sync| {
                sync.sync_state != lianyin_share::structs::player_state::ZoneSyncState::Frozen
                    && !sync.capability.eligible_device_ids.is_empty()
            })
    };
    for (button, mut node) in &mut buttons {
        if !dirty && !button.is_added() {
            continue;
        }
        let show = match &*button {
            TransferButton::Quick(zone) => visible && current == Some(zone),
            TransferButton::Overview => visible,
            TransferButton::Detail(zone) => visible && (current == Some(zone) || eligible(zone)),
            TransferButton::Setup(zone) | TransferButton::SetupSwitch(zone) => {
                current != Some(zone) && (visible && eligible(zone)) == matches!(*button, TransferButton::Setup(_))
            }
        };
        let display = if show { Display::Flex } else { Display::None };
        if node.display != display {
            node.display = display;
        }
    }
}

fn seekable(player: &PlayerState) -> bool {
    player.playback_source.as_ref().is_none_or(|source| source.can_seek)
}

pub(crate) fn open(event: On<TapActivate>, buttons: Query<&TransferButton>, mut commands: Commands) {
    let Ok(placement) = buttons.get(event.entity) else {
        return;
    };
    let opener = event.entity;
    let placement = placement.clone();
    commands.queue(move |world: &mut World| {
        let Some(origin) = world.resource::<PlayerStateCache>().effective_current_target().cloned() else {
            return;
        };
        let preselected = match placement {
            TransferButton::Setup(target) | TransferButton::Detail(target) if target != origin => Some(target),
            TransferButton::Quick(target) if target != origin => return,
            _ => None,
        };
        let parent = std::iter::successors(Some(opener), |entity| {
            world.get::<ChildOf>(*entity).map(ChildOf::parent)
        })
        .find(|entity| world.get::<ds::DismissibleModal>(*entity).is_some());
        let title = world.resource::<I18n>().t("transfer-playback");
        let Some(modal) = ordinary_modal(
            world,
            parent.unwrap_or(opener),
            opener,
            "transfer-playback",
            title,
            None,
        ) else {
            return;
        };
        let root = modal.root;
        world.entity_mut(modal.slots.body).observe(ds::choice_navigation);
        world.entity_mut(root).insert(Task {
            opener,
            parent,
            preselected,
            slots: modal.slots,
        });
        load(world, root, origin);
    });
}

#[derive(Component)]
struct Task {
    opener: Entity,
    parent: Option<Entity>,
    preselected: Option<ZoneTarget>,
    slots: ds::DialogShell,
}

struct Source {
    cursor: TransferCursor,
    title: String,
    cover: String,
    name: String,
    summary: String,
    can_move: bool,
    seek: bool,
}

struct Receiver {
    target: ZoneTarget,
    name: String,
    host: String,
    state: Option<Result<Destination, &'static str>>,
}
impl Receiver {
    fn available(&self) -> Option<&Destination> {
        self.state.as_ref()?.as_ref().ok()
    }
}
struct Destination {
    input_id: u64,
    playing: Option<String>,
    queues: Vec<ZoneQueueInfo>,
    current: usize,
    reuse: Option<(usize, ZoneQueueReadVersion)>,
    versions: Option<Vec<(ZoneQueueReadVersion, u64)>>,
    loading: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Write {
    New,
    Replace,
    Append,
}
#[derive(Component)]
struct Draft {
    source: Source,
    receivers: Vec<Receiver>,
    selected: Option<usize>,
    mode: TransferMode,
    write: Write,
    queue_index: usize,
    pending: bool,
    error: Option<&'static str>,
    prepared: Option<TransferCursor>,
}
impl Draft {
    fn destination(&self) -> Option<(&Receiver, &Destination)> {
        let receiver = self.receivers.get(self.selected?)?;
        Some((receiver, receiver.available()?))
    }
    fn request(&self) -> Option<TransferZonePlaybackInvoke> {
        let (receiver, dest) = self.destination()?;
        let queue = if let Some(previous) = &self.prepared {
            TransferQueue::Prepared(previous.clone())
        } else if self.write == Write::New {
            match &dest.reuse {
                Some((index, version)) => TransferQueue::Reuse {
                    queue_id: dest.queues[*index].id.clone(),
                    version: version.clone(),
                },
                None => TransferQueue::New,
            }
        } else {
            let queue_id = dest.queues.get(self.queue_index)?.id.clone();
            let version = dest.versions.as_ref()?.get(self.queue_index)?.0.clone();
            if self.write == Write::Append {
                TransferQueue::Append { queue_id, version }
            } else {
                TransferQueue::Replace { queue_id, version }
            }
        };
        Some(TransferZonePlaybackInvoke {
            source: self.source.cursor.clone(),
            target: receiver.target.clone(),
            target_input_id: dest.input_id,
            mode: self.mode,
            queue,
        })
    }
    fn choose(&mut self, index: usize) {
        let Some(dest) = self.receivers[index].available() else {
            return;
        };
        if self.selected != Some(index) {
            self.selected = Some(index);
            self.queue_index = dest.current;
            self.prepared = None;
            if dest.queues.is_empty() {
                self.write = Write::New;
            }
        }
        self.error = None;
    }
}

// Session-local associations. Both order versions must still match, never
// infer equivalence from a queue name or the active song.
#[derive(Resource, Default)]
struct Copies(HashMap<ZoneQueueRef, (ZoneQueueReadVersion, Entity)>);
impl Copies {
    fn group(&self, cursor: &TransferCursor) -> Option<Entity> {
        self.0
            .get(&cursor.queue)
            .filter(|(v, _)| *v == cursor.version)
            .map(|(_, id)| *id)
    }
    fn remember(&mut self, root: Entity, source: &TransferCursor, destination: &TransferCursor) {
        let group = self.group(source).unwrap_or(root);
        for cursor in [source, destination] {
            self.0.insert(cursor.queue.clone(), (cursor.version.clone(), group));
        }
    }
}

async fn window(
    ivk: &InvokeSender,
    target: &ZoneTarget,
    queue_id: &str,
    expected_version: Option<ZoneQueueReadVersion>,
) -> anyhow::Result<(ZoneQueueReadVersion, u64)> {
    let window = ivk
        .get_zone_queue_window(GetZoneQueueWindowInvoke {
            target: target.clone(),
            queue_id: queue_id.into(),
            offset: 0,
            limit: 1,
            after_entry_id: None,
            expected_version,
        })
        .await?;
    Ok((window.version, window.total))
}

fn load(world: &mut World, root: Entity, origin: ZoneTarget) {
    view::loading(world, root, None);
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let source = async {
            let snapshot = ivk
                .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target: origin.clone() })
                .await?;
            let cursor = snapshot.transfer_cursor().ok_or(ZoneCommandError::StaleEntry)?;
            let (_, total) = window(&ivk, &origin, &cursor.queue.queue_id, Some(cursor.version.clone())).await?;
            anyhow::Ok((snapshot, cursor, total))
        }
        .await;
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| {
            if world.get::<Task>(root).is_none() {
                return;
            }
            match source {
                Ok((snapshot, cursor, total)) => show(world, root, snapshot, cursor, total),
                Err(error) => {
                    warn!(%error,"Could not read current transfer source");
                    view::loading(world, root, Some(origin));
                }
            }
        });
        Ok(commands)
    }));
}

fn show(world: &mut World, root: Entity, snapshot: ZoneSharedSnapshot, cursor: TransferCursor, total: u64) {
    let Some(local) = super::roster::joined_viewer(world) else {
        return view::loading(world, root, Some(snapshot.target));
    };
    let cache = world.resource::<PlayerStateCache>();
    let i18n = world.resource::<I18n>();
    let name = snapshot
        .workspace
        .queues
        .iter()
        .find(|q| q.id == cursor.queue.queue_id)
        .map_or("", |q| q.name.as_str());
    let source = Source {
        title: snapshot.player.title.clone().unwrap_or_default(),
        name: snapshot.name.clone(),
        summary: format!("{} · {} · {}", snapshot.name, name, view::count(i18n, total)),
        cover: snapshot.player.cover_hash.clone().unwrap_or_default(),
        can_move: snapshot.caller_capabilities.allows(Permissions::ZONE_TRANSPORT),
        seek: seekable(&snapshot.player),
        cursor,
    };
    let mut receivers = Vec::new();
    let mut push = |target: ZoneTarget, name: String| {
        if target == snapshot.target || receivers.iter().any(|row: &Receiver| row.target == target) {
            return;
        }
        let host = if target.host_endpoint_id == local {
            i18n.t("zone-quick-local")
        } else {
            SourceLabel::new(&target.host_endpoint_id.to_string(), "").text(world)
        };
        receivers.push(Receiver {
            target,
            name,
            host,
            state: None,
        });
    };
    if let Some(auth) = &cache.control_authority_snapshot {
        for zone in &auth.summaries {
            push(
                ZoneTarget {
                    host_endpoint_id: local,
                    zone_id: zone.zone_id.clone(),
                },
                cache
                    .zone_roster
                    .get(&zone.zone_id)
                    .map(|labels| labels.name.clone())
                    .unwrap_or_else(|| zone.zone_id.clone()),
            );
        }
    }
    for joined in super::joined_targets(world) {
        push(joined.target.clone(), joined.name.clone());
    }
    if receivers.is_empty() {
        return view::loading(world, root, Some(snapshot.target));
    }
    let mode = if source.can_move {
        TransferMode::Move
    } else {
        TransferMode::Copy
    };
    let count = receivers.len();
    world.entity_mut(root).insert(Draft {
        source,
        receivers,
        mode,
        write: Write::New,
        selected: None,
        queue_index: 0,
        pending: false,
        error: None,
        prepared: None,
    });
    let rows = view::mount(world, root, &snapshot.player);
    for index in 0..count {
        read_target(world, root, rows, index);
    }
}

fn read_target(world: &mut World, root: Entity, rows: Entity, index: usize) {
    let draft = world.get::<Draft>(root).unwrap();
    if draft.receivers[index].state.is_some() {
        return view::add_target(world, root, index);
    }
    let target = draft.receivers[index].target.clone();
    let seek = draft.source.seek;
    let copies = world.resource::<Copies>();
    let reuse = copies.group(&draft.source.cursor).and_then(|family| {
        copies
            .0
            .iter()
            .find(|(queue, (_, group))| queue.target == target && *group == family)
            .map(|(queue, (version, _))| (queue.queue_id.clone(), version.clone()))
    });
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let snapshot = ivk
            .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke { target: target.clone() })
            .await;
        let (name, result) = match snapshot {
            Err(error) => (
                None,
                Err(super::zone_access_warning_key(&error).unwrap_or("status-offline")),
            ),
            Ok(snapshot) if snapshot.caller_capabilities.permissions().is_empty() => {
                (Some(snapshot.name), Err("zone-clients-view-only"))
            }
            Ok(snapshot) => {
                let result = match snapshot.can_receive_playback(seek) {
                    Err(reason) => Err(view::blocked(reason)),
                    Ok(()) => {
                        let queues = snapshot.workspace.queues;
                        let current = queues
                            .iter()
                            .position(|q| Some(&q.id) == snapshot.player.music_list_id.as_ref())
                            .unwrap_or(0);
                        let playing = (snapshot.playback_intent == PlaybackState::Playing)
                            .then_some(snapshot.player.title)
                            .flatten();
                        let reuse = if let Some((id, version)) = reuse
                            && let Some(pos) = queues.iter().position(|q| q.id == id)
                            && window(&ivk, &target, &id, Some(version.clone())).await.is_ok()
                        {
                            Some((pos, version))
                        } else {
                            None
                        };
                        Ok(Destination {
                            input_id: snapshot.input_id,
                            playing,
                            queues,
                            current,
                            reuse,
                            versions: None,
                            loading: false,
                        })
                    }
                };
                (Some(snapshot.name), result)
            }
        };
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| {
            if !world.entities().contains(rows) {
                return;
            }
            let preselected = world.get::<Task>(root).unwrap().preselected.clone();
            let Some(mut draft) = world.get_mut::<Draft>(root) else {
                return;
            };
            let row = &mut draft.receivers[index];
            if let Some(name) = name {
                row.name = name;
            }
            row.state = Some(result);
            if draft.selected.is_none() && !draft.pending {
                if preselected.as_ref() == Some(&target) && draft.receivers[index].available().is_some() {
                    draft.choose(index);
                } else if preselected.is_none() && draft.receivers.iter().all(|r| r.state.is_some()) {
                    let mut available = draft
                        .receivers
                        .iter()
                        .enumerate()
                        .filter(|(_, r)| r.available().is_some());
                    if let Some((only, _)) = available.next()
                        && available.next().is_none()
                    {
                        draft.choose(only);
                    }
                }
            }
            view::add_target(world, root, index);
            view::update(world, root);
        });
        Ok(commands)
    }));
}

#[derive(Component, Clone, Copy)]
enum Choice {
    Destination(usize),
    Mode(TransferMode),
    Queue(Write),
}

fn change(world: &mut World, root: Entity, choice: Choice) {
    let Some(mut draft) = world.get_mut::<Draft>(root) else {
        return;
    };
    if draft.pending {
        return;
    }
    match choice {
        Choice::Destination(index) => draft.choose(index),
        Choice::Mode(mode) => {
            draft.mode = mode;
            draft.error = None;
        }
        Choice::Queue(write) => {
            if draft.write != write {
                draft.prepared = None;
            }
            draft.write = write;
            draft.error = None;
        }
    }
    read_options(world, root);
    view::update(world, root);
}

// The normal "new" path never opens any destination lists. Specific edits
// need versioned counts only for the selected region, not every region.
fn read_options(world: &mut World, root: Entity) {
    let Some(mut draft) = world.get_mut::<Draft>(root) else {
        return;
    };
    let Some(index) = draft.selected else { return };
    if draft.write == Write::New {
        return;
    }
    let row = &mut draft.receivers[index];
    let Some(Ok(dest)) = &mut row.state else { return };
    if dest.loading || dest.versions.is_some() {
        return;
    }
    dest.loading = true;
    let target = row.target.clone();
    let queues = dest.queues.clone();
    draft.error = None;
    let rows = world.get::<view::Parts>(root).unwrap().rows;
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let loaded =
            futures_util::future::try_join_all(queues.iter().map(|q| window(&ivk, &target, &q.id, None))).await;
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| {
            if !world.entities().contains(rows) {
                return;
            }
            let Some(mut draft) = world.get_mut::<Draft>(root) else {
                return;
            };
            let Some(Ok(dest)) = &mut draft.receivers[index].state else {
                return;
            };
            dest.loading = false;
            dest.versions = loaded.ok();
            if draft.selected == Some(index) && draft.write != Write::New {
                if draft.destination().is_some_and(|(_, d)| d.versions.is_none()) {
                    draft.error = Some("transfer-read-failed");
                }
                view::update(world, root);
            }
        });
        Ok(commands)
    }));
}

fn submit(world: &mut World, root: Entity) {
    let Some(mut draft) = world.get_mut::<Draft>(root) else {
        return;
    };
    if draft.pending {
        return;
    }
    let Some(request) = draft.request() else {
        read_options(world, root);
        view::update(world, root);
        return;
    };
    let name = draft.destination().unwrap().0.name.clone();
    let origin = draft.source.name.clone();
    let mode = draft.mode;
    let remember = draft.write != Write::Append;
    let source = draft.source.cursor.clone();
    draft.pending = true;
    draft.error = None;
    view::update(world, root);
    world.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk.transfer_zone_playback(request).await;
        let mut commands = CommandQueue::default();
        commands.push(move |world: &mut World| {
            let error = match result {
                Ok(reply) => match reply.result {
                    TransferResult::Ready {
                        paused,
                        pause_failed,
                        selection_failed,
                    } => {
                        if remember {
                            world
                                .resource_mut::<Copies>()
                                .remember(root, &source, &reply.destination);
                        }
                        if let Some(task) = world.get::<Task>(root) {
                            let opener = task.opener;
                            let parent = task.parent;
                            world.trigger(ds::RequestClose { source: root });
                            if let Some(parent) = parent
                                && world.get::<ds::DismissibleModal>(parent).is_some()
                            {
                                world.trigger(ds::RequestClose { source: parent });
                            }
                            if world.entities().contains(opener) {
                                world.trigger(Completed { entity: opener });
                            }
                            world.trigger(crate::ui::widget::zone_popup::DismissZonePopupFamily);
                        }
                        view::success(world, &origin, &name, mode, paused, pause_failed, selection_failed);
                        return;
                    }
                    TransferResult::Changed => "transfer-changed",
                    failed => {
                        if let Some(mut draft) = world.get_mut::<Draft>(root) {
                            draft.prepared = Some(reply.destination);
                        }
                        if failed == TransferResult::LoadFailed {
                            "transfer-load-failed"
                        } else {
                            "transfer-unconfirmed"
                        }
                    }
                },
                Err(error) => {
                    warn!(%error,"Playback transfer declined");
                    let edit = error
                        .downcast_ref::<ZoneQueueEditAttemptError>()
                        .map(|e| &e.failure)
                        .or_else(|| {
                            error
                                .downcast_ref::<ZoneWorkspaceEditAttemptError>()
                                .map(|e| &e.failure)
                        });
                    if matches!(edit, Some(ZoneEditInputFailure::Unconfirmed(_))) {
                        "transfer-edit-unknown"
                    } else if let Some(reason) = error.downcast_ref::<TransferUnavailable>() {
                        view::blocked(*reason)
                    } else {
                        super::zone_access_warning_key(&error).unwrap_or("transfer-changed")
                    }
                }
            };
            if error == "transfer-changed" && world.get::<Task>(root).is_some() {
                // Re-read the current occurrence and choices on retry. Never
                // submit a known stale cursor a second time.
                let current = world.resource::<PlayerStateCache>().effective_current_target().cloned();
                view::loading(world, root, Some(current.unwrap_or(source.queue.target)));
            } else if let Some(mut draft) = world.get_mut::<Draft>(root) {
                draft.pending = false;
                draft.error = Some(error);
                view::update(world, root);
            } else {
                world.trigger(ui_widget::ShowToast::warning(world.resource::<I18n>().t(error)));
            }
        });
        Ok(commands)
    }));
}
