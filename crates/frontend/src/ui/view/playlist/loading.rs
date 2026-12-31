//! Queue page loading, separate from Router lifetime and submitted mutations.
use super::*;
use std::future::Future;

#[derive(Component, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlaylistLoadState {
    WaitingForPlayback,
    Loading,
    Ready,
    Stale,
    Failed,
}

#[derive(Component)]
pub(super) struct RetainedRefresh;

/// Error context from the actual Queue read, before its result becomes a CQ.
#[derive(Debug)]
pub(super) struct QueueReadIdentity {
    pub(super) target: ZoneTarget,
    pub(super) queue: MusicListId,
}

impl std::fmt::Display for QueueReadIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Queue refresh failed")
    }
}

#[derive(Component)]
struct LoadFeedback;

fn clear_feedback(world: &mut World, owner: Entity) {
    let children: Vec<_> = world.get::<Children>(owner).into_iter().flatten().copied().collect();
    for child in children {
        if world.get::<LoadFeedback>(child).is_some() {
            world.despawn(child);
        }
    }
}

pub(super) fn show_feedback(world: &mut World, owner: Entity, failed: bool) {
    if world.get::<super::native::NativeQueue>(owner).is_some() {
        return;
    }
    clear_feedback(world, owner);
    let i18n = world.resource::<crate::i18n::I18n>();
    let label = i18n.t(if failed { "playlist-refresh-failed" } else { "loading" });
    let retry = failed.then(|| {
        (
            ui_widget::design_system::labelled_button(
                (i18n.t("catalog-detail-retry")).into(),
                ui_widget::design_system::ButtonKind::Ghost,
                None,
            ),
            bevy::ui_widgets::observe(
                move |_: On<ui_widget::TapActivate>, mut pages: Query<&mut PlaylistLoadState>| {
                    if let Ok(mut state) = pages.get_mut(owner)
                        && *state == PlaylistLoadState::Failed
                    {
                        *state = PlaylistLoadState::Stale;
                    }
                },
            ),
        )
    });
    let indicator = (!failed).then(|| ui_widget::controls::spinner::spinner(()));
    let feedback = world
        .spawn((
            LoadFeedback,
            crate::ui::layout::ShellScrollStart,
            bevy::ui::Node {
                flex_direction: bevy::ui::FlexDirection::Column,
                align_items: bevy::ui::AlignItems::Center,
                justify_content: bevy::ui::JustifyContent::Center,
                row_gap: bevy::ui::Val::Px(12.0),
                column_gap: bevy::ui::Val::Px(12.0),
                padding: bevy::ui::UiRect::vertical(bevy::ui::Val::Px(16.0)),
                flex_shrink: 0.0,
                ..Default::default()
            },
            children![
                (Node::default(), Children::spawn(SpawnIter(indicator.into_iter()))),
                (Text::new(label), ThemeTextColor(tokens::TEXT_SECONDARY)),
                (Node::default(), Children::spawn(SpawnIter(retry.into_iter()))),
            ],
        ))
        .id();
    let index = usize::from(world.get::<super::native::PageBody>(owner).is_some());
    world.entity_mut(owner).insert_children(index, &[feedback]);
}

/// Only the notification identity is remembered; page data remains on its Entity.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct PlaylistPlaybackChange {
    zone_id: String,
    queue_id: Option<MusicListId>,
    working_order: Option<QueueWorkingOrderSummary>,
}

pub(super) fn invalidate_changed_playback(
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    cache: Option<Res<PlayerStateCache>>,
    mut previous: Local<Option<PlaylistPlaybackChange>>,
    mut pages: Query<(
        &mut PlaylistLoadState,
        Option<&PlaylistCurrentSort>,
        Option<&PlaylistPageSourceContext>,
        Option<&PlaylistAuthorityIdentity>,
        Has<PlaylistRootContainer>,
    )>,
) {
    let Some(projection) = projection.filter(|projection| projection.is_changed()) else {
        return;
    };
    let Some(snapshot) = projection.snapshot() else { return };
    let next = PlaylistPlaybackChange {
        zone_id: snapshot.zone_id.clone(),
        queue_id: snapshot.music_list_id.clone(),
        working_order: snapshot.active_working_order.clone(),
    };
    if previous.as_ref() == Some(&next) {
        return;
    }
    if let Some(old) = previous.as_ref() {
        for (mut state, current, source, authority, root) in &mut pages {
            let zone = source.map(|source| source.source_target.zone_id.as_str()).or_else(|| {
                authority.and_then(|bound| {
                    let local_endpoint_id = cache.as_ref()?.control_authority_snapshot.as_ref()?.local_endpoint_id?;
                    matches!(bound.authority, ZoneControlAuthorityState::Active { .. })
                        .then(|| bound.authority.local_zone_id(local_endpoint_id).map(String::as_str))
                        .flatten()
                })
            });
            if zone != Some(next.zone_id.as_str()) {
                continue;
            }
            // A workspace selection may differ from the playing Queue. Invalidate on a
            // playback target *change*, never force equality on every progress publication.
            let changed_root = root
                && (old.zone_id != next.zone_id || old.queue_id != next.queue_id)
                && next.queue_id.as_deref() != current.map(|current| current.playlist_id.as_str());
            let changed_order = current.is_some_and(|current| {
                next.queue_id.as_deref() == Some(current.playlist_id.as_str())
                    && (old.queue_id != next.queue_id || old.working_order != next.working_order)
                    && current.working_order != next.working_order
            });
            if (changed_root || changed_order) && *state != PlaylistLoadState::Stale {
                *state = PlaylistLoadState::Stale;
            }
        }
    }
    *previous = Some(next);
}

/// Every page load has one owner, request generation and terminal result.
pub(super) fn spawn_load<F, Fut>(world: &mut World, owner: Entity, generation: u64, load: F)
where
    F: FnOnce(InvokeSender) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<CommandQueue>> + Send + 'static,
{
    clear_feedback(world, owner);
    world.entity_mut(owner).remove::<RetainedRefresh>();
    let readable_at_start = world
        .get::<PlaylistPageSourceContext>(owner)
        .cloned()
        .zip(world.get::<surface::QueueSurfaceOwner>(owner).cloned());
    if world.get::<MusicListDataSource>(owner).is_none() {
        show_feedback(world, owner, false);
    }
    let write_at_start = world
        .get::<PlaylistCurrentSort>(owner)
        .map(|current| (current.playlist_id.clone(), current.write_gate));
    let workspace_snapshot_at_start = world.get_resource::<PlayerStateCache>().and_then(|cache| {
        cache
            .effective_current_target()
            .and_then(|target| cache.observed_snapshot(target))
            .map(|snapshot| (snapshot.host_runtime_epoch, snapshot.snapshot_revision))
    });
    let metadata_observation_at_start = world.get_resource::<PlayerStateCache>().and_then(|cache| {
        let target = world
            .get::<PlaylistPageSourceContext>(owner)
            .map(|source| &source.source_target)
            .or_else(|| cache.effective_current_target())?;
        Some((target.clone(), cache.view_observation_generation(target)))
    });
    world.entity_mut(owner).insert((
        PlaylistPageRequest {
            generation,
            write_at_start: write_at_start.clone(),
            workspace_snapshot_at_start,
            metadata_observation_at_start,
        },
        PlaylistLoadState::Loading,
    ));
    world.commands().trigger(AsyncTask::spawn(move |ivk| async move {
        let result = load(ivk).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if world.get::<PlaylistPageRequest>(owner).map(|value| value.generation) != Some(generation)
                || world.get::<PlaylistLoadState>(owner) != Some(&PlaylistLoadState::Loading)
            {
                return;
            }
            match result {
                Ok(mut content) => {
                    clear_feedback(world, owner);
                    content.apply(world);
                    // The existing business guard can reject a result after departure or a target change.
                    if let Some(mut state) = world.get_mut::<PlaylistLoadState>(owner)
                        && *state == PlaylistLoadState::Loading
                    {
                        *state = PlaylistLoadState::Stale;
                    }
                }
                Err(error) => {
                    error!(error = ?error, "playlist page load failed");
                    let retain = readable_at_start.as_ref().is_some_and(|(started, host)| {
                        surface::is_active(world, owner)
                            && world.get::<surface::QueueSurfaceOwner>(owner) == Some(host)
                            && host.accepts_queue(&started.queue_id)
                            && world.get::<PlaylistPageSourceContext>(owner).is_some_and(|current| {
                                current.source_target == started.source_target
                                    && current.queue_id == started.queue_id
                                    && current.authority_revision == started.authority_revision
                            })
                            && world
                                .get_resource::<PlayerStateCache>()
                                .is_some_and(|cache| route_guard::playlist_page_owner_is_current(cache, started))
                            && world
                                .get::<MusicListDataSource>(owner)
                                .is_some_and(|data| !data.items.is_empty())
                            && error.downcast_ref::<QueueReadIdentity>().is_none_or(|read| {
                                read.target == started.source_target && read.queue == started.queue_id
                            })
                    });
                    if retain {
                        world.entity_mut(owner).insert(RetainedRefresh);
                        if let Some(mut current) = world.get_mut::<PlaylistCurrentSort>(owner) {
                            current.write_gate.block_stale_snapshot();
                        }
                    }
                    if error.downcast_ref::<QueueReadIdentity>().is_some_and(|read| {
                        world
                            .get::<PlaylistPageSourceContext>(owner)
                            .is_some_and(|source| source.source_target != read.target || source.queue_id != read.queue)
                    }) {
                        observers::clear_playlist_root_container_metadata(world, owner);
                    }
                    let operation_warning = write_at_start.as_ref().and_then(|(queue, started)| {
                        let mut current = world.get_mut::<PlaylistCurrentSort>(owner)?;
                        (current.playlist_id == *queue)
                            .then(|| current.write_gate.defer_superseded_refresh(*started))
                            .flatten()
                            .flatten()
                    });
                    if let Some(mut state) = world.get_mut::<PlaylistLoadState>(owner) {
                        *state = PlaylistLoadState::Failed;
                    }
                    show_feedback(world, owner, true);
                    if let Some(key) = operation_warning {
                        world.commands().trigger(warning_event(key));
                    }
                }
            }
        });
        Ok(cq)
    }));
}

pub(super) fn mark_ready(world: &mut World, owner: Entity) {
    world.entity_mut(owner).remove::<RetainedRefresh>();
    if let Some(mut state) = world.get_mut::<PlaylistLoadState>(owner) {
        *state = PlaylistLoadState::Ready;
    }
}

/// The shared display projection updates adopted fields in place. In
/// particular this never changes page state, ordering, bindings or drag state.
pub(super) fn refresh_shared_metadata(
    cache: Option<Res<PlayerStateCache>>,
    mut pages: Query<(
        Entity,
        &PlaylistPageSourceContext,
        &mut QueueWindowState,
        &mut MusicListDataSource,
    )>,
    rows: Query<(Entity, &ui_widget::PooledListItem, &PooledMusicData)>,
    parents: Query<&ChildOf>,
    mut commands: Commands,
) {
    let Some(cache) = cache else { return };
    let mut changed = std::collections::HashMap::<Entity, std::collections::HashSet<MusicListEntryId>>::new();
    for (owner, source, mut window, mut data) in &mut pages {
        if !cache.is_changed() && !window.is_changed() {
            continue;
        }
        let Some(snapshot) = cache.current_observed_snapshot(&source.source_target) else {
            continue;
        };
        let Some(metadata) = snapshot
            .queue_metadata
            .as_ref()
            .filter(|metadata| metadata.queue_id == source.queue_id)
        else {
            continue;
        };
        let observation_generation = cache.view_observation_generation(&source.source_target);
        if window.metadata_epoch != metadata.epoch {
            if observation_generation <= window.metadata_observation_generation {
                continue;
            }
            window.metadata_revisions.clear();
            window.metadata_epoch = metadata.epoch;
        }
        if window.metadata_observation_generation != observation_generation {
            window.metadata_observation_generation = observation_generation;
        }
        for entry in &metadata.entries {
            if window
                .metadata_revisions
                .get(&entry.entry_id)
                .is_some_and(|revision| *revision >= metadata.revision)
            {
                continue;
            }
            let Some(item) = data.bypass_change_detection().items.iter_mut().find(|item| {
                item.playlist_track
                    .as_ref()
                    .is_some_and(|track| track.entry_id == entry.entry_id)
            }) else {
                continue;
            };
            if item.music != entry.music {
                item.music = entry.music.clone();
                changed.entry(owner).or_default().insert(entry.entry_id.clone());
            }
            window
                .metadata_revisions
                .insert(entry.entry_id.clone(), metadata.revision);
        }
        if changed.contains_key(&owner) {
            data.set_changed();
        }
    }
    if changed.is_empty() {
        return;
    }
    for (row, binding, item) in &rows {
        let Some(index) = binding.data_index else { continue };
        let Some(entry) = item.0.playlist_track.as_ref() else {
            continue;
        };
        let owner = pages.contains(row).then_some(row).or_else(|| {
            parents
                .iter_ancestors::<ChildOf>(row)
                .find(|owner| pages.contains(*owner))
        });
        if owner
            .and_then(|owner| changed.get(&owner))
            .is_some_and(|entries| entries.contains(&entry.entry_id))
        {
            commands
                .entity(row)
                .insert(ui_widget::NeedRebind { target_index: index });
        }
    }
}

pub(super) fn invalidate_queue_views(world: &mut World, queue_id: &str, except: Option<Entity>) {
    let mut pages = world.query::<(Entity, &PlaylistCurrentSort, &mut PlaylistLoadState)>();
    for (owner, current, mut state) in pages.iter_mut(world) {
        if current.playlist_id == queue_id && Some(owner) != except && *state != PlaylistLoadState::Stale {
            *state = PlaylistLoadState::Stale;
        }
    }
}

pub(super) fn on_authority_changed(
    event: On<ControlAuthorityChanged>,
    mut pages: Query<(
        Entity,
        &mut PlaylistLoadState,
        Option<&PlaylistAuthorityIdentity>,
        Option<&surface::DisplayedPlayingQueue>,
    )>,
    mut commands: Commands,
) {
    let next = PlaylistAuthorityIdentity::from_snapshot(&event.snapshot);
    for (owner, mut state, bound, displayed) in &mut pages {
        if displayed.is_some_and(|queue| next.authority.target() != Some(&queue.0.target)) {
            commands
                .entity(owner)
                .remove::<(surface::DisplayedPlayingQueue, locate::LocatePlayingQueue)>();
        }
        if bound != Some(&next) && *state != PlaylistLoadState::Stale {
            *state = PlaylistLoadState::Stale;
        }
    }
}

pub(super) fn on_playlists_changed(
    _: On<crate::ui::ui_event::SetLeftPlaylists>,
    mut pages: Query<&mut PlaylistLoadState>,
) {
    for mut state in &mut pages {
        if *state != PlaylistLoadState::Stale {
            *state = PlaylistLoadState::Stale;
        }
    }
}

pub(super) fn reconcile_active_page(
    navigation: Res<PageNavigationState>,
    cache: Option<Res<PlayerStateCache>>,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    sorts: Query<&PlaylistCurrentSort>,
    contexts: Query<&PlaylistPageSourceContext>,
    mut pages: Query<&mut PlaylistLoadState>,
    surfaces: surface::QueueSurfaces,
    mut commands: Commands,
) {
    if navigation.has_pending() {
        return;
    }
    let Some(owner) = surfaces.active_container() else {
        return;
    };
    let Some(surface) = surfaces.active_owner(owner) else {
        return;
    };
    let Ok(mut state) = pages.get_mut(owner) else { return };
    if surface.host_page == owner
        && let Some(playback) = projection.as_deref().filter(|p| p.pending_queue_entry())
    {
        if matches!(surface.selection, surface::QueueSurfaceSelection::FollowZoneBrowse) {
            if let Some(request) = playback.ready_queue_entry() {
                commands.queue(move |world: &mut World| {
                    if let Some(queue) = locate::take_playing_queue(world, owner, Some(request)) {
                        surface::show_playing_queue(world, owner, queue);
                    }
                });
            } else {
                state.set_if_neq(PlaylistLoadState::WaitingForPlayback);
            }
            return;
        }
        commands.queue(move |world: &mut World| {
            if surface::is_active(world, owner) {
                CurrentZonePlaybackProjection::dismiss_queue_entry(world);
            }
        });
    }
    if !matches!(*state, PlaylistLoadState::Stale | PlaylistLoadState::WaitingForPlayback)
        && !(*state == PlaylistLoadState::Failed && navigation.is_changed())
    {
        return;
    }
    if sorts.get(owner).is_ok_and(|current| {
        current.write_gate.is_in_flight()
            && (!matches!(surface.selection, surface::QueueSurfaceSelection::FollowZoneBrowse)
                || projection
                    .as_ref()
                    .and_then(|projection| projection.snapshot())
                    .and_then(|state| state.music_list_id.as_deref())
                    == Some(current.playlist_id.as_str()))
    }) && contexts
        .get(owner)
        .ok()
        .zip(cache.as_deref())
        .is_some_and(|(context, cache)| cache.effective_current_target() == Some(&context.source_target))
    {
        return;
    }
    *state = PlaylistLoadState::Loading;
    commands.queue(move |world: &mut World| {
        if surface::is_active(world, owner) {
            surface::request(world, owner);
        }
    });
}

/// Shared Queue revisions invalidate only their existing page owner. Transport
/// unavailability retains the loaded list; a Deleted projection clears it.
pub(super) fn invalidate_shared_queue(
    cache: Option<Res<PlayerStateCache>>,
    mut pages: Query<(
        Entity,
        &PlaylistPageSourceContext,
        &QueueWindowState,
        &mut PlaylistLoadState,
    )>,
    mut commands: Commands,
) {
    let Some(cache) = cache.filter(|cache| cache.is_changed()) else {
        return;
    };
    for (owner, source, window, mut state) in &mut pages {
        if !cache.shared_target_available(&source.source_target) {
            continue;
        }
        let Some(snapshot) = cache.observed_snapshot(&source.source_target) else {
            continue;
        };
        let Some(queue) = snapshot.queues.iter().find(|queue| queue.queue_id == source.queue_id) else {
            continue;
        };
        match &queue.state {
            lianyin_share::structs::zone_control::ZoneQueueVersionState::Deleted => {
                let queue_id = source.queue_id.clone();
                let target = source.source_target.clone();
                commands.queue(move |world: &mut World| {
                    if world
                        .get::<PlaylistPageSourceContext>(owner)
                        .is_none_or(|source| source.source_target != target || source.queue_id != queue_id)
                    {
                        return;
                    }
                    if let Some(mut data) = world.get_mut::<MusicListDataSource>(owner) {
                        data.items.clear();
                        data.total_count = 0;
                        data.remembered_entry = None;
                    }
                    observers::refresh_playlist_list_contents(world, owner, &queue_id, 0);
                });
            }
            lianyin_share::structs::zone_control::ZoneQueueVersionState::Available {
                baseline_revision,
                working_order,
            } => {
                if (window.version.baseline_revision != *baseline_revision
                    || &window.version.working_order != working_order)
                    && *state == PlaylistLoadState::Ready
                {
                    *state = PlaylistLoadState::Stale;
                }
            }
        }
    }
}

/// Adopt the host's lightweight workspace without rebuilding entries or inputs.
pub(super) fn sync_shared_workspace(
    cache: Option<Res<PlayerStateCache>>,
    mut pages: Query<(
        Entity,
        &mut AllPlaylistsMeta,
        Option<&PlaylistCurrentSort>,
        &mut PlaylistLoadState,
    )>,
    selectors: Query<(&PlaylistSelectorBtn, &Children)>,
    mut texts: Query<&mut Text>,
) {
    let Some(cache) = cache.filter(|cache| cache.is_changed()) else {
        return;
    };
    for (owner, mut directory, current, mut state) in &mut pages {
        let Some(target) = directory.target.as_ref() else {
            continue;
        };
        if !cache.shared_target_available(target) {
            continue;
        }
        let Some(snapshot) = cache.observed_snapshot(target) else {
            continue;
        };
        let next = &snapshot.workspace;
        let publication = (snapshot.host_runtime_epoch, snapshot.snapshot_revision);
        if directory.observed_publication == Some(publication) {
            continue;
        }
        if &next.target != target || next.revision < directory.revision {
            continue;
        }
        // Receipt bookkeeping is not a directory edit. Playback-only host
        // publications must not invalidate the Native menu subtree.
        directory.bypass_change_detection().observed_publication = Some(publication);
        if directory.revision == next.revision && directory.queues.as_ref() == next.queues {
            continue;
        }
        if current.is_some_and(|current| {
            !current.write_gate.is_in_flight() && !next.queues.iter().any(|queue| queue.id == current.playlist_id)
        }) || (current.is_none() && !next.queues.is_empty())
        {
            if *state == PlaylistLoadState::Ready {
                *state = PlaylistLoadState::Stale;
            }
        }
        directory.revision = next.revision;
        directory.queues = next.queues.as_slice().into();
        if let Some(name) = current
            .and_then(|current| directory.queues.iter().find(|queue| queue.id == current.playlist_id))
            .map(|queue| &queue.name)
        {
            for (selector, children) in &selectors {
                if selector.container_id != owner {
                    continue;
                }
                for child in children.iter() {
                    if let Ok(mut text) = texts.get_mut(child)
                        && &text.0 != name
                    {
                        text.0 = name.clone();
                    }
                }
            }
        }
    }
}
