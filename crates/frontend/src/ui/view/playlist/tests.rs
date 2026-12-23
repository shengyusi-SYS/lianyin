use super::*;
use crate::router_setup::{PageArgs, TestNavigationPlugin};
use crate::ui::ui_event::{ControlAuthorityChanged, PlayerStateChange};
use bevy::asset::AssetPlugin;
use bevy::{
    camera::NormalizedRenderTarget,
    picking::{
        backend::HitData,
        pointer::{Location, PointerButton, PointerId},
    },
    ui_widgets::Activate,
};
use lianyin_share::structs::invoke::GetZoneQueuesReturn;
use lianyin_share::structs::invoke::{GetPlaylistReturn, GetPlaylistTracksReturn, Ivk, PlaylistTrackEntry};
use lianyin_share::structs::music::{MusicId, MusicMeta};
use lianyin_share::structs::music_list::ListKind;
use lianyin_share::structs::player_state::{
    ZoneAuthoritySummary, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState, ZoneInfo, ZoneSyncState,
};
use lianyin_share::structs::playlist_order::{WorkingBaseKind, ZoneWorkspaceSnapshot};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

#[test]
fn zone_shared_control_metadata_updates_only_the_browsed_entries_in_place() {
    // T1: real cache projection and page consumer; no replacement list builder.
    use bevy::ecs::system::RunSystemOnce;
    use lianyin_share::structs::{
        emit::{ZoneSharedObservationMsg, ZoneSharedObservationUpdate},
        player_state::{PlaybackState, PlayerState, ZoneSyncSnapshot},
        zone_control::{ZoneCapabilities, ZoneEntryMetadata, ZoneQueueMetadata, ZoneSharedSnapshot},
    };
    let target = crate::zone_test_support::target("shared-view");
    let epoch = uuid::Uuid::from_u128(300);
    let entry_id = MusicListEntryId::new();
    let old = MusicMeta {
        id: MusicId::new(),
        title: "Before".into(),
        cover_hash: "old-cover".into(),
        ..Default::default()
    };
    let adopted = MusicMeta {
        title: "Adopted".into(),
        cover_hash: "new-cover".into(),
        ..old.clone()
    };
    let untouched_id = MusicListEntryId::new();
    let untouched = MusicMeta {
        id: MusicId::new(),
        title: "Other entry".into(),
        cover_hash: "other-cover".into(),
        ..Default::default()
    };
    let version = ZoneQueueReadVersion {
        baseline_revision: 9,
        working_order: None,
    };
    let data = MusicListDataSource::from_playlist_tracks(
        "browsing".into(),
        vec![
            PlaylistTrackEntry {
                live_source: None,
                entry_id: entry_id.clone(),
                music_id: old.id.clone(),
                music: old.clone(),
                sort_order: 0,
            },
            PlaylistTrackEntry {
                live_source: None,
                entry_id: untouched_id.clone(),
                music_id: untouched.id.clone(),
                music: untouched.clone(),
                sort_order: 1,
            },
        ],
        2,
    );
    let row_data = data.items[0].clone();
    let untouched_row_data = data.items[1].clone();
    let mut world = World::new();
    let owner = world
        .spawn((
            PlaylistPageSourceContext {
                source_target: target.clone(),
                queue_id: "browsing".into(),
                authority_revision: 1,
            },
            QueueWindowState {
                version: version.clone(),
                metadata_epoch: epoch,
                metadata_observation_generation: 1,
                metadata_revisions: [(entry_id.clone(), 1), (untouched_id, 1)].into(),
            },
            data,
            loading::PlaylistLoadState::Ready,
        ))
        .id();
    let row = world
        .spawn((
            ChildOf(owner),
            ui_widget::PooledListItem { data_index: Some(0) },
            PooledMusicData(row_data),
        ))
        .id();
    let untouched_row = world
        .spawn((
            ChildOf(owner),
            ui_widget::PooledListItem { data_index: Some(1) },
            PooledMusicData(untouched_row_data),
        ))
        .id();
    let mut snapshot = ZoneSharedSnapshot {
        workspace: lianyin_share::structs::zone_control::ZoneQueues {
            target: target.clone(),
            revision: 0,
            queues: Vec::new(),
        },
        target: target.clone(),
        host_runtime_epoch: uuid::Uuid::from_u128(400),
        output_levels: Default::default(),
        output_device_names: Default::default(),
        snapshot_revision: 1,
        input_id: 7,
        playback_intent: PlaybackState::Paused,
        name: "Shared".into(),
        player: PlayerState::new().with_zone_id(target.zone_id.clone()),
        sync: ZoneSyncSnapshot {
            zone_id: target.zone_id.clone(),
            ..Default::default()
        },
        devices: vec![],
        members: vec![],
        overlay: None,
        caller_capabilities: ZoneCapabilities::ALL,
        queues: vec![],
        cleanup: vec![],
        queue_metadata: Some(ZoneQueueMetadata {
            queue_id: "browsing".into(),
            epoch,
            revision: 2,
            entries: vec![ZoneEntryMetadata {
                entry_id: entry_id.clone(),
                music: adopted.clone(),
            }],
        }),
    };
    let mut cache = PlayerStateCache::default();
    cache.begin_shared_observation(&target, 1);
    assert!(cache.apply_shared_snapshot(1, &snapshot));
    world.insert_resource(cache);
    world.run_system_once(loading::refresh_shared_metadata).unwrap();
    world.flush();
    assert_eq!(world.get::<MusicListDataSource>(owner).unwrap().items[0].music, adopted);
    assert_eq!(
        world.get::<MusicListDataSource>(owner).unwrap().items[0]
            .playlist_track
            .as_ref()
            .unwrap()
            .music_id,
        old.id
    );
    assert_eq!(world.get::<QueueWindowState>(owner).unwrap().version, version);
    assert_eq!(
        world.get::<loading::PlaylistLoadState>(owner),
        Some(&loading::PlaylistLoadState::Ready)
    );
    assert!(world.get::<ui_widget::NeedRebind>(row).is_some());
    assert_eq!(
        world.get::<MusicListDataSource>(owner).unwrap().items[1].music,
        untouched
    );
    assert!(world.get::<ui_widget::NeedRebind>(untouched_row).is_none());
    world.entity_mut(row).remove::<ui_widget::NeedRebind>();

    // A fresher state frame cannot replay older adopted fields into the page.
    snapshot.snapshot_revision += 1;
    let metadata = snapshot.queue_metadata.as_mut().unwrap();
    metadata.revision = 1;
    metadata.entries[0].music = old;
    world
        .resource_mut::<PlayerStateCache>()
        .apply_shared_snapshot(1, &snapshot);
    world.run_system_once(loading::refresh_shared_metadata).unwrap();
    world.flush();
    assert_eq!(world.get::<MusicListDataSource>(owner).unwrap().items[0].music, adopted);
    assert!(world.get::<ui_widget::NeedRebind>(row).is_none());
    assert_eq!(
        world.get::<MusicListDataSource>(owner).unwrap().items[1].music,
        untouched
    );
    assert!(world.get::<ui_widget::NeedRebind>(untouched_row).is_none());
    // The direct window read already belongs to a replacement metadata epoch,
    // while the previous stream is still available at this client.
    world.get_mut::<QueueWindowState>(owner).unwrap().metadata_epoch = uuid::Uuid::from_u128(999);
    world.run_system_once(loading::refresh_shared_metadata).unwrap();
    assert_eq!(world.get::<MusicListDataSource>(owner).unwrap().items[0].music, adopted);
    loading::spawn_load(&mut world, owner, 77, |_| async { Ok(CommandQueue::default()) });
    let mut cache = world.resource_mut::<PlayerStateCache>();
    assert!(cache.apply_shared_observation(&ZoneSharedObservationMsg {
        target: target.clone(),
        generation: 2,
        update: ZoneSharedObservationUpdate::ScopeChanged,
    }));
    assert!(
        cache.shared_target_available(&target),
        "scrolling does not disconnect playback controls"
    );
    // A newly read window can already belong to the replacement metadata epoch.
    // Retaining the old display while the baseline is pending is not adoption.
    world.get_mut::<QueueWindowState>(owner).unwrap().metadata_epoch = uuid::Uuid::from_u128(999);
    world.run_system_once(loading::refresh_shared_metadata).unwrap();
    assert_eq!(world.get::<MusicListDataSource>(owner).unwrap().items[0].music, adopted);
    // An E1 window reply reaches the page after G2 already received E2.
    snapshot.host_runtime_epoch = uuid::Uuid::from_u128(401);
    let metadata = snapshot.queue_metadata.as_mut().unwrap();
    metadata.epoch = uuid::Uuid::from_u128(1000);
    metadata.revision = 3;
    metadata.entries[0].music.title = "Reconnected metadata".into();
    let expected = metadata.entries[0].music.clone();
    assert!(
        world
            .resource_mut::<PlayerStateCache>()
            .apply_shared_snapshot(2, &snapshot)
    );
    let mut late = world.get::<QueueWindowState>(owner).unwrap().clone();
    late.metadata_epoch = epoch;
    late.metadata_revisions.clear();
    install_queue_window_state(&mut world, owner, &target, late);
    world.run_system_once(loading::refresh_shared_metadata).unwrap();
    assert_eq!(
        world.get::<MusicListDataSource>(owner).unwrap().items[0].music,
        expected
    );
}

fn workspace_edit_outcome(deleted: Vec<String>) -> lianyin_share::structs::zone_control::ZoneWorkspaceEditOutcome {
    use lianyin_share::structs::zone_control::*;
    ZoneWorkspaceEditOutcome {
        source_sharing: None,
        receipt: ZoneWorkspaceEditReceipt {
            target: crate::zone_test_support::target("zone-a"),
            operation_id: queue_edit_outcome("queue-a", Ok(())).receipt.operation_id,
            result: Ok(ZoneWorkspaceEditCommit {
                revision: 1,
                changed: true,
                deleted_queue_ids: deleted,
                created_queue: None,
            }),
        },
        issues: vec![],
        superseded_zones: vec![],
    }
}

#[derive(Resource, Default)]
struct PlaylistContractSignals {
    refreshes: Vec<RefreshPlaylistView>,
    warnings: Vec<String>,
    async_tasks: usize,
    save_dismisses: usize,
}

#[derive(Resource, Default)]
struct CapturedPlaylistTasks(Vec<crate::plugin::AsyncTask>);

fn capture_playlist_task(mut ev: On<crate::plugin::AsyncTask>, mut tasks: ResMut<CapturedPlaylistTasks>) {
    tasks.0.push(crate::plugin::AsyncTask(ev.0.take()));
}

async fn apply_single_captured_playlist_task(app: &mut App, reply: impl FnOnce(Ivk)) {
    let mut reply = Some(reply);
    apply_captured_playlist_calls(app, move |request| {
        reply.take().expect("exactly one Invoke expected")(request)
    })
    .await;
}

async fn apply_captured_playlist_calls(app: &mut App, reply: impl FnMut(Ivk)) {
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
    assert_eq!(tasks.len(), 1, "observer must emit exactly one invoke task");
    apply_playlist_task(app, tasks.pop().unwrap(), reply).await;
}

async fn apply_playlist_task(app: &mut App, mut task: crate::plugin::AsyncTask, mut reply: impl FnMut(Ivk)) {
    let run = task.0.take().expect("captured playlist task has a body");
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
    while let Some(request) = ivk_rx.recv().await {
        reply(request);
    }
    let mut cq = invocation
        .await
        .expect("playlist mutation task does not panic")
        .expect("playlist mutation task returns a command queue");
    cq.apply(app.world_mut());
    app.world_mut().flush();
}

fn trigger_playlist_drag_drop(app: &mut App, container_id: Entity, authority_guard: PlaylistMoveAuthorityGuard) {
    let zone_target = app
        .world()
        .get::<PlaylistPageSourceContext>(container_id)
        .unwrap()
        .source_target
        .clone();
    let moved_entry_id = app.world().get::<MusicListDataSource>(container_id).unwrap().items[0]
        .playlist_track
        .as_ref()
        .unwrap()
        .entry_id
        .clone();
    let route_scope = if app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .route_id
        == R_PLAYLISTS
    {
        PlaylistDragRouteScope::RootWorkspaceQueue
    } else {
        PlaylistDragRouteScope::DetailRouteQueue
    };
    let remote = app
        .world()
        .resource::<PlayerStateCache>()
        .current_playback_guard()
        .and_then(|guard| guard.remote);
    app.world_mut().resource_mut::<PlaylistDragState>().session = Some(pointer_drag_session(PlaylistDragSession {
        remote,
        zone_target,
        playlist_id: "queue-a".to_string(),
        moved_entry_id,
        source_index: 0,
        container_id,
        route_scope,
        authority_guard,
        hover_target: Some(PlaylistMoveTarget::Tail),
        hover_index: Some(1),
        track_count: 2,
    }));
    let drop_target = app.world_mut().spawn_empty().id();
    let dropped = container_id;
    let camera = app.world_mut().spawn_empty().id();
    app.world_mut().trigger(PointerDragDrop {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: drop_target,
        button: PointerButton::Primary,
        dropped,
        hit: HitData::new(camera, 0.0, None, None),
    });
    app.world_mut().flush();
}

fn playlist_selector_option_entities(world: &mut World) -> Vec<Entity> {
    let panel = {
        let mut panels = world.query_filtered::<Entity, With<PlaylistDropdownPanel>>();
        panels.single(world).expect("production selector opens its panel")
    };
    let mut descendants = world
        .get::<Children>(panel)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut options = Vec::new();
    while let Some(entity) = descendants.pop() {
        if world.get::<management_dialog::QueueSelectButton>(entity).is_some() {
            options.push(entity);
        }
        if let Some(children) = world.get::<Children>(entity) {
            descendants.extend(children.iter());
        }
    }
    options
}

fn mutation_caller_app(editable_authority: Option<PlaylistEditableAuthoritySnapshot>) -> (App, Entity) {
    let mut app = playlist_refresh_contract_app();
    app.init_resource::<CapturedPlaylistTasks>()
        .add_observer(capture_playlist_task);
    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", editable_authority));
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("moved", 10), playlist_track("anchor", 10)],
            2,
        ));
    (app, container)
}

fn assert_single_owned_failure_refresh(app: &App, container: Entity, warning_key: &'static str) -> u64 {
    let signals = app.world().resource::<PlaylistContractSignals>();
    assert_eq!(signals.refreshes.len(), 1, "failure emits exactly one refresh");
    assert!(
        signals.warnings.is_empty(),
        "operation warning is owned by the refresh gate"
    );
    let refresh = &signals.refreshes[0];
    assert_eq!(refresh.container_id, container);
    assert_eq!(refresh.playlist_id, "queue-a");
    assert_eq!(refresh.operation_warning_key, Some(warning_key));
    let generation = refresh.mutation_generation;
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("playlist owner remains")
            .write_gate
            .owns_mutation(generation),
        "caller cannot replace or synthesize the mutation owner before refresh admission"
    );
    generation
}

// Selector-only additions: real modal infrastructure, no async runner.
fn install_selector_dialog_fixture(app: &mut App) {
    if !app.is_plugin_added::<bevy::app::TaskPoolPlugin>() {
        app.add_plugins(bevy::app::TaskPoolPlugin::default());
    }
    if !app.is_plugin_added::<AssetPlugin>() {
        app.add_plugins(AssetPlugin::default());
    }
    app.init_asset::<bevy_resvg::prelude::SvgAsset>();
    app.insert_resource(crate::i18n::build_i18n("en"));
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    // The real router owns PopupLayer; a second layer makes popup.single() fail.
    install_queue_modal_fixture(app);
    crate::plugin::async_task::install_deferred_tasks(app);
}

fn install_queue_modal_fixture(app: &mut App) {
    if !app.is_plugin_added::<ui_widget::design_system::OverlayPlugin>() {
        app.add_plugins(ui_widget::design_system::OverlayPlugin);
    }
    app.init_resource::<bevy::input_focus::InputFocus>()
        .init_resource::<bevy::input_focus::InputFocusVisible>()
        .init_resource::<bevy::diagnostic::FrameCount>();
}

fn playlist_contract_app() -> App {
    let mut app = App::new();
    // UIPlugin installs this before any Update; plugin fixtures also need it
    // while settle_navigation drives their first frame, before a target is bound.
    app.init_resource::<PlayerStateCache>();
    app.insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<PlaylistContractSignals>()
        .add_observer(
            |ev: On<RefreshPlaylistView>, mut signals: ResMut<PlaylistContractSignals>| {
                signals.refreshes.push(ev.event().clone());
            },
        )
        .add_observer(
            |ev: On<crate::ui::ui_event::WarningEvent>, mut signals: ResMut<PlaylistContractSignals>| {
                signals.warnings.push(ev.i18n_key.clone());
            },
        )
        .add_observer(
            |_: On<crate::plugin::AsyncTask>, mut signals: ResMut<PlaylistContractSignals>| {
                signals.async_tasks += 1;
            },
        )
        .add_observer(
            |_: On<save_dialog::DismissSavePlaylistAsMusiclistDialog>, mut signals: ResMut<PlaylistContractSignals>| {
                signals.save_dismisses += 1
            },
        );
    app
}

fn playlist_track(seed: &str, duration_ms: u32) -> PlaylistTrackEntry {
    PlaylistTrackEntry {
        live_source: None,
        entry_id: explicit_entry(seed),
        sort_order: 0,
        music_id: music_id(seed),
        music: MusicMeta {
            id: music_id(seed),
            duration_ms,
            ..Default::default()
        },
    }
}

fn playlist_refresh_contract_app() -> App {
    let mut app = playlist_contract_app();
    app.add_plugins(TestNavigationPlugin::default());
    register_page_fixture(
        &mut app,
        R_PLAYLIST_DETAIL,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")])))
    })
    .expect("navigation resources")
    .expect("playlist detail route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);
    app
}

#[test]
fn music_metadata_projection_updates_duplicate_entries_without_settling_the_write_gate() {
    use crate::ui::{ui_event::MusicMetadataUpdated, widget::pooled_music_list::PooledMusicListPlugin};

    use lianyin_share::structs::{emit::MusicMetadataUpdatedMsg, resource::MusicIdentityRedirect};
    // T2: metadata -> real row projection, while an existing edit owns the gate.
    let mut app = playlist_refresh_contract_app();
    app.add_plugins(PooledMusicListPlugin);
    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    let mut current = test_playlist_current_sort("queue-a", None);
    let mutation = current.write_gate.begin_mutation().unwrap();
    current.write_gate.begin_refresh(mutation, None).unwrap();
    let before_gate = current.write_gate;
    app.world_mut().entity_mut(container).insert(current);
    let original = music_id("raw");
    let adopted = MusicMeta {
        id: music_id("effective"),
        title: "Adopted".into(),
        duration_ms: 60_000,
        ..default()
    };
    let entries = [explicit_entry("first"), explicit_entry("repeat")];
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".into(),
            entries
                .iter()
                .enumerate()
                .map(|(i, entry)| PlaylistTrackEntry {
                    live_source: None,
                    entry_id: entry.clone(),
                    sort_order: i as i64,
                    music_id: original.clone(),
                    music: MusicMeta {
                        id: original.clone(),
                        ..default()
                    },
                })
                .collect(),
            2,
        ));
    app.world_mut().trigger(MusicMetadataUpdated(MusicMetadataUpdatedMsg {
        metas: vec![adopted.clone()],
        redirects: vec![MusicIdentityRedirect {
            previous_id: original.clone(),
            effective_id: adopted.id.clone(),
        }],
        ..Default::default()
    }));
    app.world_mut().flush();
    let source = app.world().get::<MusicListDataSource>(container).unwrap();
    assert_eq!(
        source
            .items
            .iter()
            .map(|item| &item.playlist_track.as_ref().unwrap().entry_id)
            .collect::<Vec<_>>(),
        entries.iter().collect::<Vec<_>>()
    );
    assert!(
        source
            .items
            .iter()
            .all(|item| item.reference_music_id() == &original && item.music == adopted)
    );
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(container).unwrap().write_gate,
        before_gate
    );
    assert_eq!(app.world().resource::<PlaylistContractSignals>().async_tasks, 0);
    assert!(app.world().resource::<PlaylistContractSignals>().refreshes.is_empty());
}

fn capture_playlist_refresh_guard(app: &App, container: Entity, generation: u64) -> PlaylistApplyGuard {
    let world = app.world();
    let owner = world
        .get::<surface::QueueSurfaceOwner>(container)
        .expect("registered content owner");
    let source = world
        .get::<PlaylistPageSourceContext>(container)
        .expect("loaded Queue source");
    let request = world
        .get::<PlaylistPageRequest>(container)
        .expect("loaded Queue request");
    let zone = current_playlist_zone_id(world);
    let mut guard = current_playlist_route_guard(
        owner,
        container,
        zone.as_deref(),
        &source.queue_id,
        Some((container, request.generation)),
    )
    .expect("current surface selection accepts the Queue");
    guard.request_generation = Some(request.generation);
    assert!(
        playlist_apply_guard_matches(world, &guard),
        "response starts with a valid active owner and authority"
    );
    assert!(
        world
            .get::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .accepts_refresh(generation)
    );
    guard
}

async fn production_playlist_refresh_queue(
    tracks: GetPlaylistTracksReturn,
    container_id: Entity,
    refresh_generation: u64,
    guard: PlaylistApplyGuard,
) -> CommandQueue {
    production_playlist_refresh_queue_with_sort(tracks, container_id, refresh_generation, guard, None, None).await
}

async fn production_playlist_refresh_queue_with_sort(
    tracks: GetPlaylistTracksReturn,
    container_id: Entity,
    refresh_generation: u64,
    guard: PlaylistApplyGuard,
    sort_field: Option<SortField>,
    sort_order: Option<SortOrder>,
) -> CommandQueue {
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let responder = tokio::spawn(async move {
        let Some(Ivk::GetPlaylistTracks(reply, params)) = ivk_rx.recv().await else {
            panic!("playlist refresh must request playlist tracks");
        };
        assert_eq!(params.playlist_id, "queue-a");
        reply.send(Ok(tracks)).expect("reply playlist tracks");
        let Some(Ivk::GetPlayerState(reply, params)) = ivk_rx.recv().await else {
            panic!("active authority refresh must read its captured Zone");
        };
        assert_eq!(params.zone_id, "zone-a");
        reply
            .send(Ok(PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())))
            .expect("reply captured Zone state");
    });
    let queue = observers::refresh_playlist_track_order(
        InvokeSender { ivk_tx },
        "queue-a".to_string(),
        container_id,
        guard,
        sort_field,
        sort_order,
        refresh_generation,
    )
    .await
    .expect("production playlist refresh returns a command queue");
    responder.await.expect("playlist refresh responder completes");
    queue
}

fn playlist(id: &str) -> MusicList {
    MusicList {
        id: id.to_string(),
        ..Default::default()
    }
}

fn register_page_fixture(
    app: &mut App,
    route: impl Into<String>,
    builder: impl Fn(&mut World, Entity, &PageArgs) -> Entity + Send + Sync + 'static,
) {
    let route = route.into();
    let fixture_route = route.clone();
    crate::router_setup::register_page_fixture(app, route, move |world, parent, args| {
        let container = builder(world, parent, args);
        if world.get::<surface::QueueSurfaceOwner>(container).is_none() {
            let selection = match fixture_route.as_str() {
                R_PLAYLISTS => Some(surface::QueueSurfaceSelection::FollowZoneBrowse),
                R_PLAYLIST_DETAIL => args
                    .raw("id")
                    .map(|id| surface::QueueSurfaceSelection::PinnedQueue(id.into())),
                _ => None,
            };
            if let Some(selection) = selection {
                world.entity_mut(container).insert(surface::QueueSurfaceOwner {
                    host_page: container,
                    selection,
                });
            }
        }
        container
    });
}

fn routed_playlist_app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin));
    configure_routed_playlist_app(app)
}

fn configure_routed_playlist_app(mut app: App) -> App {
    if !app.is_plugin_added::<ui_widget::DialogPlugin>() {
        app.add_plugins(ui_widget::DialogPlugin);
    }
    install_queue_modal_fixture(&mut app);
    crate::plugin::async_task::install_deferred_tasks(&mut app);
    app.add_plugins(PlaylistViewPlugin)
        .init_asset::<bevy_resvg::prelude::SvgAsset>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<CapturedPlaylistTasks>()
        .add_observer(capture_playlist_task);
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    // The real router owns PopupLayer; a second layer makes popup.single() fail.
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_publication(&lianyin_share::structs::emit::ControlAuthorityChangedMsg {
        publication_revision: 1,
        snapshot: playlist_test_authority_snapshot(1, Some("zone-a")),
    });
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".into())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-a".into()),
    );
    app.insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache))
        .insert_resource(cache);
    register_page_fixture(&mut app, R_PLAYLISTS, build_playlists);
    register_page_fixture(&mut app, R_PLAYLIST_DETAIL, build_playlist_detail);
    app
}

fn routed_playlist_owner(app: &App) -> Entity {
    app.world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap()
}

fn player_queue_host(world: &mut World, parent: Entity, _: &PageArgs) -> Entity {
    let host = world
        .spawn((
            ChildOf(parent),
            bevy::ui::Node {
                flex_direction: bevy::ui::FlexDirection::Column,
                width: bevy::ui::Val::Percent(100.0),
                height: bevy::ui::Val::Percent(100.0),
                overflow: bevy::ui::Overflow::hidden(),
                ..Default::default()
            },
        ))
        .id();
    let container = world
        .spawn((
            ChildOf(host),
            bevy::ui::Node {
                flex_direction: bevy::ui::FlexDirection::Column,
                width: bevy::ui::Val::Percent(100.0),
                height: bevy::ui::Val::Percent(100.0),
                overflow: bevy::ui::Overflow::hidden(),
                ..Default::default()
            },
        ))
        .id();
    surface::initialize_queue_surface(world, container, host, surface::QueueSurfaceSelection::FollowZoneBrowse);
    host
}

fn native_queue_app() -> App {
    let mut app = routed_playlist_app();
    app.init_resource::<bevy::input_focus::InputFocus>();
    register_page_fixture(&mut app, R_PLAYER, |world, parent, _| {
        let host = world.spawn((ChildOf(parent), Node::default())).id();
        let owner = world.spawn((ChildOf(host), Node::default())).id();
        native::mount(world, owner, ());
        surface::initialize_queue_surface(world, owner, host, surface::QueueSurfaceSelection::FollowZoneBrowse);
        host
    });
    push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    app
}

fn native_queue_class_entity(world: &mut World, class: &'static str) -> Entity {
    world
        .query::<(Entity, &bevy_flair::prelude::ClassList)>()
        .iter(world)
        .find_map(|(entity, classes)| classes.contains(class).then_some(entity))
        .unwrap_or_else(|| panic!("Native queue must contain {class}"))
}

#[tokio::test]
async fn native_queue_publishes_browse_entries_for_embedded_surface() {
    // T2: actual Native load, production interest publisher and typed Invoke.
    // The fixture supplies a bound pooled row; it does not run a backend or remote GUI.
    let mut app = native_queue_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    assert_ne!(owner, routed_playlist_owner(&app));
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 2, None)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    app.update();
    let data = app.world().get::<MusicListDataSource>(owner).unwrap();
    assert_eq!(data.zone_queue.as_ref().unwrap().queue_id, "queue-b");
    assert_eq!(data.items.len(), 2, "the initial window read already succeeded");
    let displayed = data.items[0].clone();
    assert_eq!(
        app.world()
            .resource::<CurrentZonePlaybackProjection>()
            .snapshot()
            .unwrap()
            .music_list_id
            .as_deref(),
        Some("queue-a"),
        "browsing B does not select it for playback"
    );
    let target = crate::zone_test_support::target("zone-a");
    let list = native_queue_class_entity(app.world_mut(), "queue-list");
    app.world_mut().spawn((
        ChildOf(list),
        ui_widget::PooledListItem { data_index: Some(0) },
        PooledMusicData(displayed),
    ));
    // A displayed extra card contributes its own complete Target. A same-name
    // Zone on another host must not collapse into the selected local target.
    let extra_target = lianyin_share::structs::zone_control::ZoneTarget {
        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap(),
        zone_id: "zone-a".into(),
    };
    let host = routed_playlist_owner(&app);
    let surface = app
        .world_mut()
        .spawn((
            Node::default(),
            Visibility::Visible,
            crate::ui::widget::zone_popup::NativeZoneSurface,
            ChildOf(host),
        ))
        .id();
    let body = app.world_mut().spawn((Node::default(), ChildOf(surface))).id();
    app.world_mut()
        .entity_mut(body)
        .insert(crate::ui::widget::zone_popup::native::NativeExpandedTarget {
            owner: body,
            target: extra_target.clone(),
        });
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(8);
    let backend_owner = crate::invoke_sender::InvokeSender { ivk_tx };
    app.insert_resource(crate::playback_ingress::interests::spawn(
        &tokio::runtime::Handle::current(),
        &backend_owner,
    ));
    crate::ui::zone_view_interests::install(&mut app);
    app.update();

    {
        let request = tokio::time::timeout(std::time::Duration::from_secs(2), ivk_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let Ivk::SetZoneViewInterests(reply, interests) = request else {
            panic!("the actual publisher must send its typed view interest")
        };
        assert_eq!(
            interests.queue,
            Some(lianyin_share::structs::zone_control::ZoneQueueRef {
                target,
                queue_id: "queue-b".into(),
            }),
            "the embedded Queue container owns the browse subscription"
        );
        assert_eq!(
            interests.queue_entries,
            vec![explicit_entry("retained-song-0"), explicit_entry("retained-song-1")],
            "the bound row includes its neighboring entry from the same demand window"
        );
        assert_eq!(interests.targets, vec![extra_target]);
        reply.send(Ok(())).unwrap();
    }
}

#[tokio::test]
async fn native_queue_empty_directory_settles_ready_without_reloading() {
    // T2: the real Native branch, typed directory response, loading CQ and
    // subsequent Update consumer must agree on a successful empty result.
    let mut app = native_queue_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    assert!(app.world().get::<native::NativeQueue>(owner).is_some());
    routed_playlist_task_queue_with_workspace(&mut app, "", "", 0, None, vec![])
        .await
        .apply(app.world_mut());
    app.world_mut().flush();

    assert!(app.world().get::<MusicListDataSource>(owner).unwrap().items.is_empty());
    assert_eq!(
        app.world().get::<loading::PlaylistLoadState>(owner),
        Some(&loading::PlaylistLoadState::Ready),
        "an accepted empty directory completes the Native load"
    );
    for _ in 0..3 {
        app.update();
        assert!(
            app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
            "a successful empty directory must not request another load on Update"
        );
        assert_eq!(
            app.world().get::<loading::PlaylistLoadState>(owner),
            Some(&loading::PlaylistLoadState::Ready)
        );
    }
}

#[tokio::test]
async fn native_queue_failed_load_retry_click_recovers_on_same_owner() {
    // T2: the existing Invoke failure, real DS Retry observer and loading
    // consumer. No route/authority change or direct state transition retries it.
    let mut app = native_queue_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    let host = routed_playlist_owner(&app);
    let authority = app.world().get::<PlaylistAuthorityIdentity>(owner).cloned();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::GetZoneQueues(reply, _) = request else {
            panic!("the Native root starts with the actual directory read")
        };
        reply.send(Err(anyhow::anyhow!("synthetic directory failure"))).unwrap();
    })
    .await;
    app.update();
    app.update();
    assert_eq!(
        app.world().get::<loading::PlaylistLoadState>(owner),
        Some(&loading::PlaylistLoadState::Failed)
    );
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    let retry_label = app.world().resource::<crate::i18n::I18n>().t("catalog-detail-retry");
    let label = app
        .world_mut()
        .query::<(Entity, &Text)>()
        .iter(app.world())
        .find_map(|(entity, text)| (text.0 == retry_label).then_some(entity))
        .expect("a failed Native load offers the real Retry control");
    let retry = {
        let mut parents = app.world_mut().query::<&ChildOf>();
        parents
            .query(app.world())
            .iter_ancestors(label)
            .find(|entity| app.world().get::<bevy::ui_widgets::Button>(*entity).is_some())
            .expect("Retry is a DS button with its production activation observer")
    };
    assert_ne!(app.world().get::<Node>(retry).unwrap().display, Display::None);
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(retry).is_none());
    let mut parents = app.world_mut().query::<&ChildOf>();
    let parents = parents.query(app.world());
    assert!(parents.iter_ancestors(retry).any(|entity| entity == owner));
    for entity in std::iter::once(retry).chain(parents.iter_ancestors(retry)) {
        assert_ne!(app.world().get::<Visibility>(entity), Some(&Visibility::Hidden));
        assert_ne!(
            app.world().get::<Node>(entity).map(|node| node.display),
            Some(Display::None)
        );
    }

    let selector = native_queue_class_entity(app.world_mut(), "queue-selector");
    let selector_trigger = selector;
    app.world_mut()
        .resource_mut::<bevy::input_focus::InputFocus>()
        .set(retry, bevy::input_focus::FocusCause::Pressed);
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    app.update();
    assert_eq!(
        app.world().get::<loading::PlaylistLoadState>(owner),
        Some(&loading::PlaylistLoadState::Loading),
        "Retry activation must reach the existing Stale-to-Loading consumer"
    );
    assert_eq!(app.world().resource::<CapturedPlaylistTasks>().0.len(), 1);
    assert_eq!(app.world().get::<Node>(retry).unwrap().display, Display::None);
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(retry).is_some());
    assert_eq!(
        app.world().resource::<bevy::input_focus::InputFocus>().get(),
        Some(selector_trigger),
        "hiding the focused Retry must hand focus to the retained queue header"
    );
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();

    assert_eq!(routed_playlist_owner(&app), host);
    assert_eq!(surface::active_container(app.world_mut()), Some(owner));
    assert_eq!(app.world().get::<PlaylistAuthorityIdentity>(owner), authority.as_ref());
    assert_eq!(
        app.world().get::<loading::PlaylistLoadState>(owner),
        Some(&loading::PlaylistLoadState::Ready)
    );
    assert_eq!(app.world().get::<MusicListDataSource>(owner).unwrap().items.len(), 2);
    assert_eq!(app.world().get::<Node>(retry).unwrap().display, Display::None);
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(retry).is_some());
    assert_eq!(
        app.world().resource::<bevy::input_focus::InputFocus>().get(),
        Some(selector_trigger),
        "the recovered queue keeps focus inside its stable header"
    );
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}

#[tokio::test]
async fn native_queue_refresh_preserves_scroll_instead_of_reapplying_resume_entry() {
    // T2: apply two production window loads to the retained Native surface.
    // The remembered first entry is only an initial-open scroll target.
    let mut app = native_queue_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 80)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    let list = native_queue_class_entity(app.world_mut(), "queue-list");
    assert_eq!(
        app.world().get::<PlaylistPendingFocus>(list).map(|focus| focus.0),
        Some(0)
    );
    app.update();
    app.update();
    app.world_mut().entity_mut(list).remove::<PlaylistPendingFocus>();
    app.world_mut()
        .entity_mut(list)
        .insert(ScrollPosition(Vec2::new(0.0, 520.0)));
    *app.world_mut().get_mut::<loading::PlaylistLoadState>(owner).unwrap() = loading::PlaylistLoadState::Stale;
    app.update();
    routed_playlist_task_queue(&mut app, "queue-a", 80)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    assert_eq!(native_queue_class_entity(app.world_mut(), "queue-list"), list);
    assert!(
        app.world().get::<PlaylistPendingFocus>(list).is_none(),
        "refresh must not queue a scroll to the remembered entry"
    );
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 520.0);
}

#[tokio::test]
async fn native_queue_playback_publication_preserves_menu_items() {
    // T2: real snapshot adoption and Native directory projection; a playback
    // publication must not replace an already mounted menu's children.
    use lianyin_share::structs::{
        player_state::{PlaybackState, ZoneSyncSnapshot},
        zone_control::{ZoneCapabilities, ZoneQueues, ZoneSharedSnapshot},
    };
    let mut app = native_queue_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    app.update();
    let directory = app.world().get::<AllPlaylistsMeta>(owner).unwrap();
    let target = directory.target.clone().unwrap();
    let mut snapshot = ZoneSharedSnapshot {
        workspace: ZoneQueues {
            target: target.clone(),
            revision: directory.revision,
            queues: directory.queues.clone(),
        },
        target: target.clone(),
        host_runtime_epoch: uuid::Uuid::from_u128(700),
        output_levels: Default::default(),
        output_device_names: Default::default(),
        snapshot_revision: 1,
        input_id: 1,
        playback_intent: PlaybackState::Playing,
        name: "Fixture".into(),
        player: PlayerState::new().with_zone_id(target.zone_id.clone()),
        sync: ZoneSyncSnapshot {
            zone_id: target.zone_id.clone(),
            ..Default::default()
        },
        devices: vec![],
        members: vec![],
        overlay: None,
        caller_capabilities: ZoneCapabilities::ALL,
        queues: vec![],
        cleanup: vec![],
        queue_metadata: None,
    };
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .begin_shared_observation(&target, 1);
    assert!(
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_shared_snapshot(1, &snapshot)
    );
    app.update();
    app.update();
    let selector = native_queue_class_entity(app.world_mut(), "queue-selector");
    assert!(app.world().get::<PlaylistSelectorBtn>(selector).is_some());
    assert!(app.world().get::<ui_widget::design_system::Popup>(selector).is_none());
    let menu = native_queue_class_entity(app.world_mut(), "queue-more");
    let panel = app.world().get::<ui_widget::design_system::Popup>(menu).unwrap().panel;
    assert!(app.world().get::<Children>(panel).is_none_or(|items| items.is_empty()));
    app.world_mut().trigger(bevy::ui_widgets::MenuEvent {
        source: menu,
        action: bevy::ui_widgets::MenuAction::Toggle,
    });
    app.world_mut().flush();
    let items = app.world().get::<Children>(panel).unwrap().iter().collect::<Vec<_>>();

    snapshot.snapshot_revision += 1;
    assert!(
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_shared_snapshot(1, &snapshot)
    );
    app.update();
    app.update();
    assert_eq!(
        app.world().get::<Children>(panel).unwrap().iter().collect::<Vec<_>>(),
        items,
        "playback publication alone must preserve the existing menu items"
    );

    snapshot.snapshot_revision += 1;
    snapshot.workspace.revision += 1;
    snapshot.workspace.queues[0].name = "Renamed queue".into();
    assert!(
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_shared_snapshot(1, &snapshot)
    );
    app.update();
    app.update();
    assert_eq!(
        app.world().get::<Children>(panel).unwrap().iter().collect::<Vec<_>>(),
        items,
        "a rename updates its existing choice without retiring valid input"
    );
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0 == "Renamed queue")
    );
    assert_eq!(
        app.world().get::<AllPlaylistsMeta>(owner).unwrap().queues[0].name,
        "Renamed queue"
    );
}

#[tokio::test]
async fn native_queue_duration_update_preserves_single_row_controls() {
    // Metadata adoption must keep the existing editor and menu entities alive.
    let mut app = native_queue_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    app.update();
    let header = native_queue_class_entity(app.world_mut(), "queue-header");
    let editor = |world: &World| {
        world
            .get::<crate::ui::widget::track_filter::TrackFilter>(owner)
            .unwrap()
            .editor
    };
    let search = editor(app.world());
    let menus: Vec<_> = app
        .world_mut()
        .query::<(Entity, &ui_widget::design_system::Popup)>()
        .iter(app.world())
        .map(|(entity, popup)| {
            (
                entity,
                popup.trigger,
                popup.panel,
                app.world()
                    .get::<Children>(popup.panel)
                    .into_iter()
                    .flatten()
                    .copied()
                    .collect::<Vec<_>>(),
            )
        })
        .collect();
    app.world_mut().get_mut::<MusicListDataSource>(owner).unwrap().items[0]
        .music
        .duration_ms = 61_000;
    app.update();
    app.update();

    assert_eq!(native_queue_class_entity(app.world_mut(), "queue-header"), header);
    assert_eq!(editor(app.world()), search);
    assert!(app.world().get::<ui_widget::TextInputValue>(search).is_some());
    for (entity, trigger, panel, items) in menus {
        let popup = app.world().get::<ui_widget::design_system::Popup>(entity).unwrap();
        assert_eq!((popup.trigger, popup.panel), (trigger, panel));
        assert_eq!(
            app.world()
                .get::<Children>(panel)
                .into_iter()
                .flatten()
                .copied()
                .collect::<Vec<_>>(),
            items
        );
    }
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}

#[tokio::test]
async fn queue_surface_loads_browse_queue_under_player_host_and_existing_routes() {
    // T2: production route activation, Queue reads and CQ installation. Only
    // the Invoke boundary is replaced by the existing in-memory fixture.

    for route in [R_PLAYLISTS, R_PLAYLIST_DETAIL, R_PLAYER] {
        let mut app = routed_playlist_app();
        register_page_fixture(&mut app, R_PLAYER, player_queue_host);
        let args = if route == R_PLAYLIST_DETAIL {
            PageArgs::from([("id", "queue-b")])
        } else {
            PageArgs::new()
        };
        push_page_fixture(app.world_mut(), route, args);
        crate::router_setup::test_support::settle_navigation(&mut app);
        let host = routed_playlist_owner(&app);
        let container = if route == R_PLAYER {
            let mut surfaces = app.world_mut().query::<(Entity, &surface::QueueSurfaceOwner)>();
            let container = surfaces
                .iter(app.world())
                .find_map(|(entity, owner)| (owner.host_page == host).then_some(entity))
                .expect("player fixture initializes a queue surface");
            assert_ne!(container, host);
            container
        } else {
            host
        };

        let mut result = routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 2, None).await;
        result.apply(app.world_mut());
        app.world_mut().flush();

        let data = app.world().get::<MusicListDataSource>(container);
        assert!(
            data.is_some(),
            "{route} must install the accepted Queue window on its content container"
        );
        let data = data.unwrap();
        assert_eq!(data.zone_queue.as_ref().unwrap().queue_id, "queue-b");
        assert_eq!(
            data.zone_queue.as_ref().unwrap().queue_id,
            app.world()
                .get::<PlaylistPageSourceContext>(container)
                .unwrap()
                .queue_id,
        );
        assert_eq!(data.items.len(), 2);
        assert_eq!(
            data.items[1].playlist_track.as_ref().unwrap().entry_id,
            explicit_entry("retained-song-1"),
        );
        assert_eq!(
            app.world().get::<loading::PlaylistLoadState>(container),
            Some(&loading::PlaylistLoadState::Ready),
        );
    }
}

#[tokio::test]
async fn queue_surface_late_window_does_not_populate_departed_player_host() {
    // T2: deliver the real loading CQ after navigation has left its host.
    let mut app = routed_playlist_app();
    register_page_fixture(&mut app, R_PLAYER, player_queue_host);
    push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let host = routed_playlist_owner(&app);
    let container = surface::active_container(app.world_mut()).expect("mounted queue container");
    assert_ne!(host, container);
    let mut result = routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 2, None).await;

    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert!(
        app.world().get_entity(host).is_ok(),
        "the player route retains its host on departure"
    );
    assert!(app.world().get_entity(container).is_ok());
    assert!(!surface::is_active(app.world(), container));
    result.apply(app.world_mut());
    app.world_mut().flush();

    assert!(app.world().get::<MusicListDataSource>(container).is_none());
    assert!(
        app.world().get_entity(container).is_ok(),
        "rejecting late Queue data must preserve the retained content host"
    );
}

async fn routed_playlist_task_queue(app: &mut App, workspace_queue: &str, track_count: usize) -> CommandQueue {
    routed_playlist_task_queue_with_order(app, workspace_queue, track_count, None).await
}

async fn routed_playlist_task_queue_with_order(
    app: &mut App,
    workspace_queue: &str,
    track_count: usize,
    working_order: Option<QueueWorkingOrderSummary>,
) -> CommandQueue {
    routed_playlist_task_queue_with_targets(app, workspace_queue, workspace_queue, track_count, working_order).await
}

async fn routed_playlist_task_queue_with_targets(
    app: &mut App,
    workspace_queue: &str,
    playing_queue: &str,
    track_count: usize,
    working_order: Option<QueueWorkingOrderSummary>,
) -> CommandQueue {
    routed_playlist_task_queue_with_workspace(
        app,
        workspace_queue,
        playing_queue,
        track_count,
        working_order,
        vec![playlist("queue-a"), playlist("queue-b")],
    )
    .await
}

#[derive(Resource)]
struct PlaylistReadVersionFixture(ZoneQueueReadVersion);

#[derive(Resource)]
struct PlaylistSortFixture(SortField, SortOrder);

#[derive(Resource)]
struct PlaylistTitleFixture(&'static str);

#[derive(Resource)]
struct PlaylistExpectedWindow(&'static str);

async fn routed_playlist_task_queue_with_workspace(
    app: &mut App,
    workspace_queue: &str,
    playing_queue: &str,
    track_count: usize,
    working_order: Option<QueueWorkingOrderSummary>,
    queues: Vec<MusicList>,
) -> CommandQueue {
    let expected_target = app
        .world()
        .resource::<PlayerStateCache>()
        .effective_current_target()
        .expect("fixture target")
        .clone();
    let routed_queue = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .filter(|page| page.route_id == R_PLAYLIST_DETAIL)
        .and_then(|page| page.params.raw("id"));
    let expected_queue = app
        .world()
        .get_resource::<PlaylistExpectedWindow>()
        .map(|fixture| fixture.0)
        .or(routed_queue)
        .or_else(|| {
            queues
                .iter()
                .any(|queue| queue.id == workspace_queue)
                .then_some(workspace_queue)
        })
        .or_else(|| {
            queues
                .iter()
                .any(|queue| queue.id == playing_queue)
                .then_some(playing_queue)
        })
        .or_else(|| queues.first().map(|queue| queue.id.as_str()))
        .unwrap_or_default()
        .to_owned();
    let directory_revision = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .and_then(|page| page.instance())
        .and_then(|owner| app.world().get::<AllPlaylistsMeta>(owner))
        .map_or(0, |directory| directory.revision);
    let remote = expected_target.host_endpoint_id != crate::zone_test_support::target("").host_endpoint_id;
    let read_version = app
        .world()
        .get_resource::<PlaylistReadVersionFixture>()
        .map(|fixture| fixture.0.clone())
        .unwrap_or(ZoneQueueReadVersion {
            baseline_revision: 1,
            working_order: None,
        });
    let (sort_field, sort_order) = app
        .world()
        .get_resource::<PlaylistSortFixture>()
        .map(|sort| (sort.0, sort.1))
        .unwrap_or((SortField::SortOrder, SortOrder::Asc));
    let memory = app
        .world()
        .get_resource::<PlaylistMemoryFixture>()
        .map(|fixture| fixture.0.clone());
    let title = app
        .world()
        .get_resource::<PlaylistTitleFixture>()
        .map(|fixture| fixture.0);
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
    assert_eq!(tasks.len(), 1, "one production page load");
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let invocation = tokio::spawn(tasks[0].0.take().unwrap()(InvokeSender { ivk_tx }));
    while let Some(request) = ivk_rx.recv().await {
        match request {
            Ivk::GetZoneQueues(reply, params) => {
                assert_eq!(params.target, expected_target);
                reply
                    .send(Ok(lianyin_share::structs::invoke::GetZoneQueuesReturn {
                        directory: lianyin_share::structs::zone_control::ZoneQueues {
                            revision: directory_revision,
                            target: expected_target.clone(),
                            queues: queues
                                .iter()
                                .map(|queue| ZoneQueueInfo {
                                    id: queue.id.clone(),
                                    name: queue.name.clone(),
                                })
                                .collect(),
                        },
                        browse_queue_id: queues
                            .iter()
                            .any(|queue| queue.id == workspace_queue)
                            .then(|| workspace_queue.into()),
                    }))
                    .unwrap();
            }
            Ivk::GetZoneQueueWindow(reply, params) => {
                assert_eq!(params.target, expected_target);
                assert_eq!(params.queue_id, expected_queue);
                assert_eq!(params.offset, 0);
                assert_eq!(params.expected_version, None);
                let items: Vec<_> = (0..track_count)
                    .map(|index| {
                        let mut track = playlist_track(&format!("retained-song-{index}"), 1000);
                        if let Some(title) = title {
                            track.music.title = format!("{title} {index}");
                        }
                        track
                    })
                    .collect();
                let resume_entry_id = memory
                    .as_ref()
                    .and_then(|memory| {
                        memory
                            .current_entry_id
                            .iter()
                            .chain(memory.last_entry_id.iter())
                            .find(|id| items.iter().any(|entry| entry.entry_id == **id))
                            .cloned()
                    })
                    .filter(|id| items.iter().any(|entry| entry.entry_id == *id))
                    .or_else(|| items.first().map(|entry| entry.entry_id.clone()));
                reply
                    .send(Ok(lianyin_share::structs::zone_control::ZoneQueueWindow {
                        sort_field,
                        sort_order,
                        editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                            guard: move_guard(&expected_queue),
                        }),
                        metadata_revision: 0,
                        metadata_epoch: uuid::Uuid::nil(),
                        target: expected_target.clone(),
                        queue_id: expected_queue.clone(),
                        version: read_version.clone(),
                        items,
                        total: track_count as u64,
                        has_more: false,
                        resume_entry_id,
                    }))
                    .unwrap();
            }
            Ivk::GetZoneWorkspaceSnapshot(reply, params) => reply
                .send(Ok(ZoneWorkspaceSnapshot {
                    zone_id: params.zone_id,
                    queues: queues.clone(),
                    current_queue_id: Some(workspace_queue.into()),
                    ..default()
                }))
                .unwrap(),
            Ivk::GetPlayerState(reply, params) => {
                let revision = if params.zone_id == "zone-b" { 2 } else { 1 };
                reply
                    .send(Ok(PlayerState::new()
                        .with_zone_id(params.zone_id)
                        .with_control_authority_revision(revision)
                        .with_music_list_id(playing_queue.into())))
                    .unwrap();
            }
            Ivk::GetPlaylist(reply, params) => {
                assert!(!remote, "remote Queue cannot read a local playlist");
                reply
                    .send(Ok(GetPlaylistReturn {
                        music_list: queues
                            .iter()
                            .find(|queue| queue.id == params.id)
                            .cloned()
                            .unwrap_or_else(|| playlist(&params.id)),
                        music_ids: vec![music_id("retained-song")],
                    }))
                    .unwrap();
            }
            Ivk::GetPlaylistTracks(reply, _) => reply
                .send(Ok(GetPlaylistTracksReturn {
                    items: (0..track_count)
                        .map(|index| playlist_track(&format!("retained-song-{index}"), 1000))
                        .collect(),
                    total: track_count as u64,
                    has_more: false,
                    resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                    working_order: working_order.clone(),
                    queue_playback_state: memory.clone(),
                    editable_authority: None,
                }))
                .unwrap(),
            _ => panic!("unexpected invoke in routed playlist load"),
        }
    }
    invocation.await.unwrap().unwrap()
}

async fn routed_playlist_load_queue(app: &mut App, workspace_queue: &str) -> CommandQueue {
    routed_playlist_task_queue(app, workspace_queue, 1).await
}

async fn apply_routed_playlist_load(app: &mut App) {
    let mut cq = routed_playlist_load_queue(app, "queue-a").await;
    cq.apply(app.world_mut());
    app.world_mut().flush();
    app.update();
}

async fn sort_completion_after_leaving_journey(leave_before_reorder_reply: bool) {
    // T2: production SortSelected/Reorder/refresh, with the CQ delivered after a real route departure.
    let mut app = routed_playlist_app();
    app.add_observer(on_playlist_sort_selected);
    push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")]));
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: explicit_entry("retained-song-0"),
                }),
        );
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    app.insert_resource(PlaylistSortDialogOwner {
        container_id: owner,
        queue: lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".into(),
        },
        expected_version: ZoneQueueReadVersion {
            baseline_revision: 1,
            working_order: None,
        },
    });
    app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: PAGE_TAG,
    });
    app.world_mut().flush();
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
    assert_eq!(tasks.len(), 1, "one actual reorder command");
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let reorder = tokio::spawn(tasks[0].0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::ReorderPlaylist(reply, request) = ivk_rx.recv().await.unwrap() else {
        panic!("expected reorder")
    };
    assert_eq!(
        (request.playlist_id.as_str(), request.sort_field),
        ("queue-a", SortField::Title)
    );
    if leave_before_reorder_reply {
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
    }
    reply.send(Ok(queue_edit_outcome("queue-a", Ok(())))).unwrap();
    let mut completed = reorder.await.unwrap().unwrap();
    completed.apply(app.world_mut());
    app.world_mut().flush();
    app.insert_resource(PlaylistSortFixture(SortField::Title, SortOrder::Asc));
    if !leave_before_reorder_reply {
        app.update();
        let mut refreshed = routed_playlist_load_queue(&mut app, "queue-a").await;
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        refreshed.apply(app.world_mut());
        app.world_mut().flush();
    }
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_HOME
    );
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_in_flight(),
        "a finished operation must leave its in-flight phase; a fresh view is still needed before editing"
    );
    assert!(
        app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
        "view refresh waits for the page to return"
    );
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let current = app.world().get::<PlaylistCurrentSort>(owner).unwrap();
    assert!(current.write_gate.is_ready());
    assert_eq!(
        current.sort_field,
        SortField::Title,
        "committed host sort survives deferred view refresh"
    );
    assert!(app.world().get::<MusicListDataSource>(owner).is_some());
}

#[tokio::test]
async fn workspace_queue_remove_failure_settles_while_another_queue_is_playing() {
    // T2: actual root builder, remove producer, typed failure and canonical consumer.
    use crate::ui::widget::{
        music_item_menu::{MusicItemMenuTarget, MusicItemRemoveTarget, RemoveMusicItemRequested},
        pooled_music_list::PooledMusicListPlugin,
    };
    let mut app = routed_playlist_app();
    let (invoke_tx, _invoke_rx) = mpsc::channel(1);
    let (_emit_tx, emit_rx) = mpsc::unbounded_channel();
    app.insert_resource(crate::ResourceClientCtx {
        invoke_sender: InvokeSender { ivk_tx: invoke_tx },
        emt_rx: emit_rx,
        rt: tokio::runtime::Handle::current(),
    })
    .init_resource::<Assets<Image>>()
    .init_resource::<crate::ui::widget::control_bar::CurrentPlayingTrack>()
    .init_resource::<crate::plugin::ui_redraw_burst::UiRedrawBurst>()
    .add_message::<bevy::window::RequestRedraw>()
    .init_resource::<PlaylistContractSignals>()
    .add_observer(
        |event: On<crate::ui::ui_event::WarningEvent>, mut signals: ResMut<PlaylistContractSignals>| {
            signals.warnings.push(event.i18n_key.clone());
        },
    )
    .add_plugins(PooledMusicListPlugin);
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 2, None)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(owner)
        .unwrap()
        .editable_authority = Some(PlaylistEditableAuthoritySnapshot {
        guard: move_guard("queue-b"),
    });
    let item = app.world().get::<MusicListDataSource>(owner).unwrap().items[0].clone();
    app.world_mut().trigger(RemoveMusicItemRequested(MusicItemMenuTarget {
        music_id: item.music.id,
        remove: Some(MusicItemRemoveTarget::Queue {
            container: Some(owner),
            queue: lianyin_share::structs::zone_control::ZoneQueueRef {
                target: crate::zone_test_support::target("zone-a"),
                queue_id: "queue-b".into(),
            },
            entry_id: item.playlist_track.unwrap().entry_id,
        }),
        can_add_to_musiclist: true,
    }));
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::RemovePlaylistTrack(reply, args) = request else {
            panic!("remove producer");
        };
        assert_eq!(args.playlist_id, "queue-b");
        reply.send(Err(anyhow::anyhow!("synthetic remove failure"))).unwrap();
    })
    .await;
    // An unknown deletion result may have removed the Queue. The existing
    // page loader refreshes both the directory and its window next frame.
    app.update();
    assert_eq!(
        app.world().resource::<CapturedPlaylistTasks>().0.len(),
        1,
        "workspace B still owns canonical refresh while A plays"
    );
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 2, None)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().warnings,
        vec!["playlist-remove-failed"]
    );
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert!(app.world().get_entity(owner).is_ok());
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_eq!(routed_playlist_owner(&app), owner);
    let current = app
        .world()
        .get::<PlaylistCurrentSort>(routed_playlist_owner(&app))
        .unwrap();
    assert_eq!(current.playlist_id, "queue-b");
    assert!(current.write_gate.is_ready());
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}

#[tokio::test]
async fn root_retarget_load_replaces_old_refresh_in_the_same_zone() {
    // T2: real reorder/canonical CQ, same-Zone publication, new root load and old reply.
    let mut app = routed_playlist_app();
    app.add_plugins(crate::ui::player_state_cache::PlayerStateCachePlugin)
        .add_observer(on_playlist_sort_selected);
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: explicit_entry("retained-song-0"),
                }),
        );
    refresh_current_zone_projection_resource(app.world_mut());
    app.insert_resource(PlaylistSortDialogOwner {
        container_id: owner,
        queue: lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".into(),
        },
        expected_version: ZoneQueueReadVersion {
            baseline_revision: 1,
            working_order: None,
        },
    });
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(owner)
        .unwrap()
        .editable_authority = Some(PlaylistEditableAuthoritySnapshot {
        guard: move_guard("queue-a"),
    });
    app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: PAGE_TAG,
    });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::ReorderPlaylist(reply, _) = request else {
            panic!("reorder producer");
        };
        reply.send(Ok(queue_edit_outcome("queue-a", Ok(())))).unwrap();
    })
    .await;
    app.update();
    let mut old_refresh = routed_playlist_task_queue(&mut app, "queue-a", 2).await;
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    app.world_mut().trigger(PlayerStateChange {
        cache_already_applied: false,
        state: PlayerState::new()
            .with_zone_id("zone-a".into())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-b".into()),
    });
    app.world_mut().flush();
    app.update();
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-b", 3, None)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(owner).unwrap().playlist_id,
        "queue-b"
    );
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    old_refresh.apply(app.world_mut());
    app.world_mut().flush();
    for _ in 0..4 {
        app.update();
    }
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(owner).unwrap().playlist_id,
        "queue-b"
    );
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    assert_eq!(app.world().get::<MusicListDataSource>(owner).unwrap().total_count, 3);
    assert!(
        app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
        "replacement cannot loop loading"
    );
}

#[tokio::test]
async fn queue_sort_reply_after_leaving_settles_and_refreshes_on_return() {
    sort_completion_after_leaving_journey(true).await;
}

#[tokio::test]
async fn queue_canonical_refresh_delivered_after_leaving_settles_on_return() {
    sort_completion_after_leaving_journey(false).await;
}

#[tokio::test]
async fn queue_drag_reply_after_leaving_settles_and_refreshes_on_return() {
    // T2: a real Drop observer sends the typed command before a real Router departure.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")]));
    crate::router_setup::test_support::settle_navigation(&mut app);
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    let guard = move_guard("queue-a");
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(owner)
        .unwrap()
        .editable_authority = Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() });
    trigger_playlist_drag_drop(&mut app, owner, guard);
    let mut task = app
        .world_mut()
        .resource_mut::<CapturedPlaylistTasks>()
        .0
        .pop()
        .expect("drop sends a command");
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let running = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::MovePlaylistEntry(reply, request) = rx.recv().await.unwrap() else {
        panic!("move command")
    };
    assert_eq!(request.queue_id, "queue-a");
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    reply.send(Ok(queue_edit_outcome("queue-a", Ok(())))).unwrap();
    running.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    assert!(app.world().resource::<PlaylistDragState>().drop_in_flight.is_none());
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_in_flight(),
        "completed hidden move cannot strand its original owner"
    );
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    assert_eq!(app.world().get::<MusicListDataSource>(owner).unwrap().total_count, 2);
}

#[tokio::test]
async fn queue_selector_reply_after_leaving_does_not_navigate_and_root_reloads_workspace() {
    // T2: production selector and workspace command; no backend Emit is promised by SetCurrentQueue.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut().entity_mut(owner).insert(AllPlaylistsMeta {
        queues: vec![playlist("queue-b")]
            .into_iter()
            .map(|queue| ZoneQueueInfo {
                id: queue.id,
                name: queue.name,
            })
            .collect(),
        ..Default::default()
    });
    let selector = app
        .world_mut()
        .query::<(Entity, &PlaylistSelectorBtn)>()
        .iter(app.world())
        .find(|(_, button)| button.container_id == owner)
        .unwrap()
        .0;
    app.world_mut().trigger(ui_widget::TapActivate { entity: selector });
    app.world_mut().flush();
    let option = playlist_selector_option_entities(app.world_mut()).pop().unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: option });
    app.world_mut().flush();
    let mut task = app.world_mut().resource_mut::<CapturedPlaylistTasks>().0.pop().unwrap();
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let running = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::SetZoneBrowseQueue(reply, request) = rx.recv().await.unwrap() else {
        panic!("workspace selection")
    };
    assert_eq!(request.queue_id, "queue-b");
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    reply.send(Ok(())).unwrap();
    running.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_HOME,
        "a finished background selection cannot redirect the new page"
    );
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_load_queue(&mut app, "queue-b")
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(owner).unwrap().playlist_id,
        "queue-b"
    );
}

#[tokio::test]
async fn queue_sidebar_adopts_selection_saved_by_another_surface() {
    let mut app = routed_playlist_app();
    register_page_fixture(&mut app, R_PLAYER, player_queue_host);
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let sidebar = routed_playlist_owner(&app);
    apply_routed_playlist_load(&mut app).await;
    push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let panel = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    selector::select_queue(app.world_mut(), panel, "queue-b".into());
    app.world_mut().flush();
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::SetZoneBrowseQueue(reply, selection) = request else {
            panic!("explicit selection submits a browse write");
        };
        assert_eq!(selection.queue_id, "queue-b");
        reply.send(Ok(())).unwrap();
    })
    .await;
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 2, None)
        .await
        .apply(app.world_mut());
    assert_eq!(routed_playlist_owner(&app), sidebar);
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(sidebar).unwrap().playlist_id,
        "queue-b"
    );
}

#[tokio::test]
async fn queue_locate_from_another_queue_replaces_current_history_entry() {
    // T2: toolbar tap, browse receipt, real routes and scroll layout.
    let mut app = configure_routed_playlist_app(crate::router_setup::test_support::normal_ui_layout_app());
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: explicit_entry("retained-song-25"),
                }),
        );
    refresh_current_zone_projection_resource(app.world_mut());
    app.finish();
    app.cleanup();
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let home_owner = routed_playlist_owner(&app);
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let browse_owner = routed_playlist_owner(&app);
    let browse_depth = app.world().resource::<PageNavigationState>().depth();
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 40, None)
        .await
        .apply(app.world_mut());
    for _ in 0..5 {
        app.update();
    }
    let list = |app: &mut App, owner| {
        app.world_mut()
            .query::<(Entity, &PlaylistListOwner, &ScrollPosition)>()
            .iter(app.world())
            .find_map(|(entity, page, _)| (page.0 == owner).then_some(entity))
            .expect("visible Queue viewport")
    };
    let button = app
        .world_mut()
        .query::<(Entity, &PlaylistLocateButton)>()
        .iter(app.world())
        .find_map(|(entity, button)| (button.container_id == browse_owner).then_some(entity))
        .unwrap();
    assert!(
        app.world().get::<bevy::ui::InteractionDisabled>(button).is_none(),
        "Locate must be available while browsing B and playing A"
    );
    app.world_mut().trigger(ui_widget::TapActivate { entity: button });
    app.world_mut().flush();
    apply_locate_browse_receipt(&mut app).await;
    crate::router_setup::test_support::settle_navigation(&mut app);
    let playing_owner = routed_playlist_owner(&app);
    assert_ne!(playing_owner, browse_owner);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .params
            .raw("id"),
        Some("queue-a")
    );
    routed_playlist_task_queue_with_targets(&mut app, "queue-a", "queue-a", 40, None)
        .await
        .apply(app.world_mut());
    for _ in 0..5 {
        app.update();
    }
    let playing_list = list(&mut app, playing_owner);
    assert!(app.world().get::<ScrollPosition>(playing_list).unwrap().y > 600.0);
    assert_eq!(
        app.world().resource::<PageNavigationState>().depth(),
        browse_depth,
        "cross-Queue Locate replaces the current history entry"
    );
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_eq!(routed_playlist_owner(&app), home_owner);
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_task_queue_with_targets(&mut app, "queue-a", "queue-a", 40, None)
        .await
        .apply(app.world_mut());
    assert_eq!(
        app.world()
            .get::<PlaylistCurrentSort>(routed_playlist_owner(&app))
            .unwrap()
            .playlist_id,
        "queue-a"
    );
}

async fn apply_locate_browse_receipt(app: &mut App) {
    apply_single_captured_playlist_task(app, |request| {
        let Ivk::SetZoneBrowseQueue(reply, selection) = request else {
            panic!("Locate saves the ordinary browse selection");
        };
        assert_eq!(selection.target, crate::zone_test_support::target("zone-a"));
        assert_eq!(selection.queue_id, "queue-a");
        reply.send(Ok(())).unwrap();
    })
    .await;
}

#[tokio::test]
async fn queue_first_browse_opens_the_playing_queue_when_there_is_no_browse_choice() {
    let mut app = routed_playlist_app();
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-b".into()),
        );
    refresh_current_zone_projection_resource(app.world_mut());
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_task_queue_with_targets(&mut app, "", "queue-b", 2, None)
        .await
        .apply(app.world_mut());
    assert_eq!(
        app.world()
            .get::<PlaylistPageSourceContext>(routed_playlist_owner(&app))
            .unwrap()
            .queue_id,
        "queue-b"
    );
}

#[tokio::test]
async fn native_queue_locate_saves_the_playing_queue_without_replacing_its_host() {
    let mut app = native_queue_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 2, None)
        .await
        .apply(app.world_mut());
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: explicit_entry("retained-song-1"),
                }),
        );
    refresh_current_zone_projection_resource(app.world_mut());
    let button = app
        .world_mut()
        .query::<(Entity, &PlaylistLocateButton)>()
        .iter(app.world())
        .find_map(|(entity, button)| (button.container_id == owner).then_some(entity))
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: button });
    app.world_mut().flush();
    let read = app.world_mut().resource_mut::<CapturedPlaylistTasks>().0.pop().unwrap();
    apply_locate_browse_receipt(&mut app).await;
    app.world_mut().resource_mut::<CapturedPlaylistTasks>().0.push(read);
    app.insert_resource(PlaylistExpectedWindow("queue-a"));
    routed_playlist_task_queue_with_targets(&mut app, "queue-a", "queue-a", 2, None)
        .await
        .apply(app.world_mut());
    assert_eq!(surface::active_container(app.world_mut()), Some(owner));
    assert_eq!(
        app.world().get::<PlaylistPageSourceContext>(owner).unwrap().queue_id,
        "queue-a"
    );
}

#[tokio::test]
async fn queue_locate_reveals_last_track_above_bottom_chrome_in_active_detail() {
    // T2: real root/detail owners, Bevy layout and the Locate action through scroll settlement.
    let mut app = configure_routed_playlist_app(crate::router_setup::test_support::normal_ui_layout_app());
    app.finish();
    app.cleanup();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_task_queue(&mut app, "queue-a", 40)
        .await
        .apply(app.world_mut());
    let root = routed_playlist_owner(&app);
    for _ in 0..5 {
        app.update();
    }
    push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")]));
    crate::router_setup::test_support::settle_navigation(&mut app);
    routed_playlist_task_queue(&mut app, "queue-a", 40)
        .await
        .apply(app.world_mut());
    for _ in 0..5 {
        app.update();
    }
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())
                .with_play_cursor(PlayCursor::ExplicitEntry {
                    entry_id: explicit_entry("retained-song-39"),
                }),
        );
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    let button = app
        .world_mut()
        .query::<(Entity, &PlaylistLocateButton)>()
        .iter(app.world())
        .find(|(_, button)| button.container_id == owner)
        .unwrap()
        .0;
    let viewport_for = |app: &mut App, owner: Entity| {
        app.world_mut()
            .query::<(Entity, &PlaylistListOwner, &PooledList)>()
            .iter(app.world())
            .find_map(|(entity, page, _)| (page.0 == owner).then_some(entity))
            .unwrap()
    };
    let viewport = viewport_for(&mut app, owner);
    let hidden_viewport = viewport_for(&mut app, root);
    let hidden_scroll = app.world().get::<ScrollPosition>(hidden_viewport).unwrap().y;
    // Stand in for the bottom padding applied by the shell on this scroll owner.
    app.world_mut().get_mut::<Node>(viewport).unwrap().padding.bottom = Val::Px(176.0);
    app.update();
    let list = app.world().get::<PooledList>(viewport).unwrap();
    let row_end = calculate_content_height(list.total_count, list.item_height, list.gap);
    let node = app.world().get::<ComputedNode>(viewport).unwrap();
    let full_height = node.size().y * node.inverse_scale_factor();
    let under_chrome = row_end - full_height + 4.0;
    app.world_mut().get_mut::<ScrollPosition>(viewport).unwrap().y = under_chrome;
    app.update();

    app.world_mut().trigger(ui_widget::TapActivate { entity: button });
    app.world_mut().flush();
    apply_locate_browse_receipt(&mut app).await;
    for _ in 0..5 {
        app.update();
    }
    assert!(
        app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
        "loaded stable entry needs no index reread"
    );
    let node = app.world().get::<ComputedNode>(viewport).unwrap();
    let inset = node.content_inset();
    let visible_end =
        (node.scroll_position.y + node.size().y - inset.min_inset.y - inset.max_inset.y) * node.inverse_scale_factor();
    assert!(
        visible_end + 1.0 >= row_end,
        "the last row must clear the bottom chrome"
    );
    assert_eq!(
        app.world().get::<ScrollPosition>(hidden_viewport).unwrap().y,
        hidden_scroll
    );
}

#[tokio::test]
async fn hidden_queue_pages_follow_queue_and_order_publications_without_reloading_for_progress_ticks() {
    // T2: production cache ingress and real Router reentry; neither change promises a list Emit.
    for queue_changes in [true, false] {
        let mut app = routed_playlist_app();
        app.add_plugins(crate::ui::player_state_cache::PlayerStateCachePlugin);
        push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        apply_routed_playlist_load(&mut app).await;
        let owner = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        app.world_mut().trigger(PlayerStateChange {
            cache_already_applied: false,
            state: PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())
                .with_playback_position(lianyin_share::structs::player_state::PlaybackPosition {
                    current_ms: 100,
                    total_ms: 1000,
                    buffer_fill: 1.0,
                }),
        });
        app.world_mut().flush();
        app.update();
        assert_eq!(
            app.world().get::<loading::PlaylistLoadState>(owner),
            Some(&loading::PlaylistLoadState::Ready)
        );
        let queue = if queue_changes { "queue-b" } else { "queue-a" };
        let order = QueueWorkingOrderSummary {
            queue_id: queue.into(),
            current_epoch: Some(8),
            ..default()
        };
        let mut state = PlayerState::new()
            .with_zone_id("zone-a".into())
            .with_control_authority_revision(1)
            .with_music_list_id(queue.into());
        state.active_working_order = Some(order.clone());
        app.world_mut().trigger(PlayerStateChange {
            state,
            cache_already_applied: false,
        });
        app.world_mut().flush();
        app.update();
        assert!(
            app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
            "hidden pages do not load eagerly"
        );
        assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        crate::router_setup::test_support::settle_navigation(&mut app);
        routed_playlist_task_queue_with_order(&mut app, queue, 2, Some(order))
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        let current = app.world().get::<PlaylistCurrentSort>(owner).unwrap();
        assert_eq!(current.playlist_id, queue);
        assert_eq!(current.working_order.as_ref().unwrap().current_epoch, Some(8));
        assert_eq!(app.world().get::<MusicListDataSource>(owner).unwrap().total_count, 2);
    }
}

#[tokio::test]
async fn queue_delete_reply_after_leaving_finishes_and_invalid_detail_returns_to_parent_without_back_loop() {
    // T2: real Delete invocation, retained owner and failed detail read after Back.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")]));
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(owner)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    app.world_mut().trigger(DeletePlaylistEvent {
        zone_target: crate::zone_test_support::target("zone-a"),
        remote: None,
        expected_revision: 0,
        playlist_id: "queue-a".into(),
        container_id: owner,
        generation,
    });
    app.world_mut().flush();
    let mut task = app.world_mut().resource_mut::<CapturedPlaylistTasks>().0.pop().unwrap();
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let running = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::DeletePlaylist(reply, request) = rx.recv().await.unwrap() else {
        panic!("delete command")
    };
    assert_eq!(request.playlist_id, "queue-a");
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    reply.send(Ok(workspace_edit_outcome(vec!["queue-a".into()]))).unwrap();
    running.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_HOME
    );
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_in_flight()
    );
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::GetZoneQueues(reply, params) = request else {
            panic!("fresh target directory read")
        };
        let target = crate::zone_test_support::target("zone-a");
        assert_eq!(params.target, target);
        reply
            .send(Ok(GetZoneQueuesReturn {
                directory: lianyin_share::structs::zone_control::ZoneQueues {
                    revision: 0,
                    target,
                    queues: vec![],
                },
                browse_queue_id: None,
            }))
            .unwrap();
    })
    .await;
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert!(app.world().get::<MusicListDataSource>(owner).is_none());
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_PLAYLISTS
    );
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_HOME
    );
}

fn open_more_menu(app: &mut App, owner: Entity) -> Entity {
    let mut parents = app.world_mut().query::<&ChildOf>();
    let menu = app
        .world_mut()
        .query::<(Entity, &bevy_flair::prelude::ClassList)>()
        .iter(app.world())
        .find_map(|(entity, classes)| {
            (classes.contains("queue-more") && parents.query(app.world()).iter_ancestors(entity).any(|p| p == owner))
                .then_some(entity)
        })
        .unwrap();
    let panel = app.world().get::<ui_widget::design_system::Popup>(menu).unwrap().panel;
    app.world_mut().trigger(bevy::ui_widgets::MenuEvent {
        source: menu,
        action: bevy::ui_widgets::MenuAction::Toggle,
    });
    app.world_mut().flush();
    let actions = app
        .world()
        .get::<Children>(panel)
        .unwrap()
        .iter()
        .filter(|&item| app.world().get::<bevy::ui_widgets::MenuItem>(item).is_some());
    assert_eq!(actions.count(), 4);
    panel
}

#[tokio::test]
async fn queue_temporary_menus_close_when_their_source_page_leaves() {
    for selector_menu in [true, false] {
        let mut app = routed_playlist_app();
        push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        apply_routed_playlist_load(&mut app).await;
        let owner = routed_playlist_owner(&app);
        let panel = if selector_menu {
            let button = native_queue_class_entity(app.world_mut(), "queue-selector");
            app.world_mut().trigger(ui_widget::TapActivate { entity: button });
            app.world_mut().flush();
            app.world_mut()
                .query_filtered::<Entity, With<PlaylistDropdownPanel>>()
                .single(app.world())
                .unwrap()
        } else {
            open_more_menu(&mut app, owner)
        };
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        app.update();
        app.update();
        assert!(
            app.world().get_entity(panel).is_err() || app.world().get::<Visibility>(panel) == Some(&Visibility::Hidden)
        );
    }
}

#[tokio::test]
async fn hidden_queue_write_gate_does_not_close_the_active_queues_more_menu() {
    // T2: two retained production pages; a menu follows its actual owner's write gate.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let root = routed_playlist_owner(&app);
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(root)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-b")]));
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let detail = routed_playlist_owner(&app);
    let panel = open_more_menu(&mut app, detail);
    app.update();
    assert!(
        app.world().get::<Visibility>(panel) != Some(&Visibility::Hidden),
        "the hidden Queue cannot dismiss another owner's menu"
    );
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(detail)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    app.update();
    assert!(
        app.world().get::<Visibility>(panel) == Some(&Visibility::Hidden),
        "its own write gate still closes the menu"
    );
}

fn remote_copy_destination(
    id: &str,
) -> (
    lianyin_share::structs::zone_control::JoinedZoneTarget,
    lianyin_share::structs::zone_control::ZoneSharedSnapshot,
) {
    use lianyin_share::structs::zone_control::*;
    let mut destination = crate::zone_test_support::target(id);
    destination.host_endpoint_id = "22".repeat(32).parse().unwrap();
    let member = uuid::Uuid::from_u128(7);
    let epoch = uuid::Uuid::from_u128(8);
    let capabilities =
        ZoneCapabilities::try_from(lianyin_share::structs::permission::Permissions::ZONE_QUEUE_EDIT).unwrap();
    let snapshot = ZoneSharedSnapshot {
        target: destination.clone(),
        host_runtime_epoch: epoch,
        output_levels: Default::default(),
        output_device_names: Default::default(),
        snapshot_revision: 1,
        input_id: 0,
        playback_intent: Default::default(),
        name: "Target Zone".into(),
        player: Default::default(),
        sync: Default::default(),
        devices: Vec::new(),
        members: vec![ZoneClientMembership {
            endpoint_id: crate::zone_test_support::target("").host_endpoint_id,
            relationship_epoch: 1,
            membership_id: member,
            capabilities,
        }],
        overlay: None,
        caller_capabilities: capabilities,
        workspace: ZoneQueues {
            target: destination.clone(),
            revision: 5,
            queues: Vec::new(),
        },
        queues: Vec::new(),
        queue_metadata: None,
        cleanup: Vec::new(),
    };
    let joined = JoinedZoneTarget {
        target: destination,
        relationship_epoch: 1,
        name: snapshot.name.clone(),
        membership_id: member,
        status: JoinedZoneStatus::Joined,
    };
    (joined, snapshot)
}

fn copy_dialog_root(app: &mut App) -> Option<Entity> {
    app.world_mut()
        .query_filtered::<Entity, With<copy_to_zone_dialog::CopyPlaylistToZoneDialogOverlay>>()
        .single(app.world())
        .ok()
}

async fn open_queue_copy_with_local_destination() -> (App, Entity) {
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = routed_playlist_owner(&app);
    app.insert_resource(crate::ui::widget::zone_popup::ZonePopupRoster {
        revision: 1,
        zones: vec![zone_info("zone-a"), zone_info("zone-b")],
    });
    copy_to_zone_dialog::open(app.world_mut(), owner, "queue-a", "Queue A".into());
    app.world_mut().flush();
    let button = app
        .world_mut()
        .query_filtered::<Entity, (
            With<ui_widget::design_system::ChoiceItem>,
            Without<bevy::ui::InteractionDisabled>,
        )>()
        .single(app.world())
        .expect("the other local zone is usable before the joined roster arrives");
    (app, button)
}

#[tokio::test]
async fn queue_copy_does_not_wait_for_a_slow_peer_or_unlock_during_a_write() {
    use bevy::ui::InteractionDisabled;
    use ui_widget::design_system::ChoiceItem;
    let (mut app, local) = open_queue_copy_with_local_destination().await;
    let root = copy_dialog_root(&mut app).unwrap();
    let (known, baseline) = remote_copy_destination("observed");
    let (slow, reply_snapshot) = remote_copy_destination("slow");
    let mut cache = app.world_mut().resource_mut::<PlayerStateCache>();
    cache.begin_shared_observation(&known.target, 1);
    assert!(cache.apply_shared_snapshot(1, &baseline));
    apply_single_captured_playlist_task(&mut app, |request| match request {
        Ivk::GetJoinedZones(reply) => reply.send(Ok(vec![known, slow])).unwrap(),
        _ => panic!("only the missing joined list should load"),
    })
    .await;

    let mut enabled = app
        .world_mut()
        .query_filtered::<Entity, (With<ChoiceItem>, Without<InteractionDisabled>)>();
    assert_eq!(
        enabled.iter(app.world()).count(),
        2,
        "the live remote snapshot is usable immediately"
    );
    let mut reads = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
    assert_eq!(reads.len(), 1);
    app.world_mut().trigger(Activate { entity: local });
    app.world_mut().flush();
    app.world_mut().trigger(ui_widget::RequestDialogClose { entity: root });
    app.world_mut().flush();
    assert_eq!(
        copy_dialog_root(&mut app),
        Some(root),
        "a pending write cannot be dismissed"
    );
    apply_playlist_task(&mut app, reads.pop().unwrap(), |request| match request {
        Ivk::GetZonePlaybackSnapshot(reply, params) => {
            assert_eq!(params.target, reply_snapshot.target);
            reply.send(Ok(reply_snapshot.clone())).unwrap();
        }
        _ => panic!("only the slow target needs a permission read"),
    })
    .await;
    assert_eq!(enabled.iter(app.world()).count(), 0);
    apply_single_captured_playlist_task(&mut app, |request| match request {
        Ivk::GetZoneQueues(reply, params) => {
            assert_eq!(params.target, crate::zone_test_support::target("zone-b"));
            reply.send(Err(anyhow::anyhow!("busy"))).unwrap();
        }
        _ => panic!("the local copy must start independently of the remote lookup"),
    })
    .await;
    assert_eq!(
        enabled.iter(app.world()).count(),
        3,
        "all writable rows recover on retry"
    );
    app.world_mut().trigger(ui_widget::RequestDialogClose { entity: root });
    app.world_mut().flush();
    assert!(copy_dialog_root(&mut app).is_none());
}

#[tokio::test]
async fn queue_copy_options_that_finish_after_leaving_cannot_open_a_popup_on_the_new_page() {
    let (mut app, _) = open_queue_copy_with_local_destination().await;
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert!(copy_dialog_root(&mut app).is_none());
    apply_single_captured_playlist_task(&mut app, |request| match request {
        Ivk::GetJoinedZones(reply) => reply.send(Ok(Vec::new())).unwrap(),
        _ => panic!("the published local roster must not be reloaded"),
    })
    .await;
    assert!(copy_dialog_root(&mut app).is_none());
}

#[tokio::test]
async fn queue_drag_session_ends_when_another_instance_of_the_same_detail_becomes_active() {
    // T2: same route and Queue, distinct search identity; only the actual owner is interactive.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")]));
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    let guard = move_guard("queue-a");
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(owner)
        .unwrap()
        .editable_authority = Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() });
    let mut session = drag_session(PlaylistDragRouteScope::DetailRouteQueue, guard);
    session.container_id = owner;
    app.world_mut().resource_mut::<PlaylistDragState>().session = Some(pointer_drag_session(session));
    push_page_fixture(
        app.world_mut(),
        R_PLAYLIST_DETAIL,
        PageArgs::from([("id", "queue-a"), ("visit", "other")]),
    );
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_ne!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance(),
        Some(owner)
    );
    assert!(
        app.world().resource::<PlaylistDragState>().session.is_none(),
        "a same-Queue route cannot inherit the old owner's unfinished gesture"
    );
}

async fn queue_scroll_back_journey(route: &'static str, next_queue: &str, expected: f32) {
    // T2: real UI layout/camera, production Queue builders and typed data; no OS window or GPU.
    let mut app = configure_routed_playlist_app(crate::router_setup::test_support::normal_ui_layout_app());
    app.finish();
    app.cleanup();
    let args = if route == R_PLAYLIST_DETAIL {
        PageArgs::from([("id", "queue-a")])
    } else {
        PageArgs::new()
    };
    push_page_fixture(app.world_mut(), route, args.clone());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 40)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    for _ in 0..5 {
        app.update();
    }
    let body = app
        .world_mut()
        .query::<(Entity, &PlaylistListOwner, &ScrollPosition)>()
        .iter(app.world())
        .find(|(_, page, _)| page.0 == owner)
        .unwrap()
        .0;
    assert!(
        app.world().get::<ComputedNode>(body).unwrap().size().y > 0.0,
        "real viewport layout"
    );
    app.world_mut().get_mut::<ScrollPosition>(body).unwrap().y = 200.0;
    app.update();
    assert_eq!(app.world().get::<ScrollPosition>(body).unwrap().y, 200.0);
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    push_page_fixture(app.world_mut(), route, args);
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance(),
        Some(owner)
    );
    assert!(
        app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
        "valid main navigation reuses loaded data"
    );
    for _ in 0..5 {
        app.update();
    }
    app.world_mut().get_mut::<ScrollPosition>(body).unwrap().y = 400.0;
    app.update();
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    app.world_mut()
        .trigger(crate::ui::ui_event::SetLeftPlaylists(vec![playlist(next_queue)]));
    app.world_mut().flush();
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_eq!(
        app.world().get::<ScrollPosition>(body).unwrap().y,
        400.0,
        "the old visit cannot be restored against pending content"
    );
    routed_playlist_task_queue(&mut app, next_queue, 16)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    for _ in 0..4 {
        app.update();
    }
    let body = app
        .world_mut()
        .query::<(Entity, &PlaylistListOwner, &ScrollPosition)>()
        .iter(app.world())
        .find(|(_, page, _)| page.0 == owner)
        .unwrap()
        .0;
    assert!(app.world().get::<ComputedNode>(body).unwrap().size().y > 0.0);
    assert_eq!(
        app.world().get::<ScrollPosition>(body).unwrap().y,
        expected,
        "Back uses the earlier visit's position only for its original business domain"
    );
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(owner).unwrap().playlist_id,
        next_queue
    );
}

#[tokio::test]
async fn queue_back_restores_the_earlier_visit_after_reloading_with_real_ui_layout() {
    for route in [R_PLAYLISTS, R_PLAYLIST_DETAIL] {
        queue_scroll_back_journey(route, "queue-a", 200.0).await;
    }
}

#[tokio::test]
async fn queue_root_retargeting_does_not_restore_the_previous_queues_scroll_position() {
    queue_scroll_back_journey(R_PLAYLISTS, "queue-b", 0.0).await;
}

#[tokio::test]
async fn queue_initial_load_that_finishes_after_leaving_converges_on_return() {
    // T2: production load result crosses a real route departure, then the retained page is revisited.
    for route in [R_PLAYLISTS, R_PLAYLIST_DETAIL] {
        let mut app = routed_playlist_app();
        let args = if route == R_PLAYLIST_DETAIL {
            PageArgs::from([("id", "queue-a")])
        } else {
            PageArgs::new()
        };
        push_page_fixture(app.world_mut(), route, args);
        crate::router_setup::test_support::settle_navigation(&mut app);
        let owner = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        let mut initial_result = routed_playlist_load_queue(&mut app, "queue-a").await;
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        initial_result.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_HOME
        );
        assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        crate::router_setup::test_support::settle_navigation(&mut app);
        // A still-valid result can apply while hidden, or the existing route guard may require one reload.
        if !app.world().resource::<CapturedPlaylistTasks>().0.is_empty() {
            apply_routed_playlist_load(&mut app).await;
        }
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance(),
            Some(owner)
        );
        assert!(
            app.world().get::<MusicListDataSource>(owner).is_some(),
            "a discarded initial result cannot strand the retained page"
        );
    }
}

#[tokio::test]
async fn queue_root_reloads_the_new_authority_zone_after_a_hidden_change() {
    // T2: actual loaded root, authority ingress facts/event while hidden, then a fresh typed workspace result.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let publication = lianyin_share::structs::emit::ControlAuthorityChangedMsg {
        publication_revision: 2,
        snapshot: playlist_test_authority_snapshot(2, Some("zone-b")),
    };
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_publication(&publication);
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 2,
        snapshot: publication.snapshot,
    });
    app.world_mut().flush();
    assert!(
        app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
        "hidden invalidation does not start background page loads"
    );
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let mut loaded = routed_playlist_load_queue(&mut app, "queue-b").await;
    loaded.apply(app.world_mut());
    app.world_mut().flush();
    let context = app.world().get::<PlaylistPageSourceContext>(owner).unwrap();
    assert_eq!(
        (context.source_target.zone_id.as_str(), context.queue_id.as_str()),
        ("zone-b", "queue-b")
    );
}

#[tokio::test]
async fn hidden_queue_metadata_change_refreshes_without_losing_its_display_sort() {
    // T2: a real retained page consumes a business invalidation, keeping the committed same-target sort state.
    let mut app = routed_playlist_app();
    app.insert_resource(PlaylistSortFixture(SortField::Title, SortOrder::Asc));
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(owner).unwrap().sort_field,
        SortField::Title
    );
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    app.world_mut().trigger(crate::ui::ui_event::SetLeftPlaylists(vec![
        playlist("queue-a"),
        playlist("queue-b"),
    ]));
    app.world_mut().flush();
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(owner).unwrap().sort_field,
        SortField::Title
    );
}

#[tokio::test]
async fn canonical_refresh_updates_only_its_page_when_root_and_detail_share_a_queue() {
    // T2: real root/detail list builders and mutation refresh, with the same Queue in two owners.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let root = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")]));
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let detail = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(detail)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    app.world_mut().trigger(mutation_refresh_request(
        "queue-a".into(),
        detail,
        generation,
        None,
        None,
        None,
    ));
    app.world_mut().flush();
    app.update();
    let mut refreshed = routed_playlist_task_queue(&mut app, "queue-a", 2).await;
    refreshed.apply(app.world_mut());
    app.world_mut().flush();
    let sizes: std::collections::HashMap<_, _> = app
        .world_mut()
        .query::<(&UiPlaylistContainer, &PlaylistListOwner, &PooledList)>()
        .iter(app.world())
        .map(|(_, owner, list)| (owner.0, list.total_count))
        .collect();
    assert_eq!(
        sizes.get(&root),
        Some(&1),
        "refresh must not change the hidden root's viewport"
    );
    assert_eq!(
        sizes.get(&detail),
        Some(&2),
        "the refreshing detail's viewport must receive its data"
    );
}

#[tokio::test]
async fn queue_root_and_detail_keep_loaded_state_across_global_navigation_and_back() {
    // T2: production Router and Queue builders retain only the opted-in Queue pages.
    for route in [R_PLAYLISTS, R_PLAYLIST_DETAIL] {
        let mut app = routed_playlist_app();
        let args = if route == R_PLAYLIST_DETAIL {
            PageArgs::from([("id", "queue-a")])
        } else {
            PageArgs::new()
        };
        push_page_fixture(app.world_mut(), route, args.clone());
        crate::router_setup::test_support::settle_navigation(&mut app);
        apply_routed_playlist_load(&mut app).await;
        for (destination, destination_args) in [
            (R_HOME, PageArgs::new()),
            (R_SETTINGS_GENERAL, PageArgs::new()),
            (R_PLAYER, PageArgs::new()),
            (
                R_LIBRARY_DETAIL,
                PageArgs::from([("lib_id", "another-library"), ("name", "query page")]),
            ),
        ] {
            let owner = app
                .world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance()
                .unwrap();
            let viewport = app
                .world_mut()
                .query::<(Entity, &PlaylistListOwner)>()
                .iter(app.world())
                .find(|(_, page)| page.0 == owner)
                .unwrap()
                .0;
            app.world_mut()
                .get_mut::<PlaylistCurrentSort>(owner)
                .unwrap()
                .sort_field = SortField::Title;
            push_page_fixture(app.world_mut(), destination, destination_args);
            crate::router_setup::test_support::settle_navigation(&mut app);
            assert!(
                app.world().get_entity(owner).is_ok(),
                "{route} retains its owner on departure"
            );
            assert!(
                app.world().get_entity(viewport).is_ok(),
                "{route} retains its list UI subtree"
            );
            if destination == R_HOME {
                push_page_fixture(app.world_mut(), route, args.clone());
            } else {
                assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
            }
            crate::router_setup::test_support::settle_navigation(&mut app);
            let returned = app
                .world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance()
                .unwrap();
            assert_eq!(returned, owner);
            assert!(
                app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
                "a valid return reuses loaded data"
            );
            assert_eq!(app.world().get::<MusicListDataSource>(returned).unwrap().items.len(), 1);
            assert_eq!(
                app.world().get::<PlaylistCurrentSort>(returned).unwrap().sort_field,
                SortField::Title,
                "return preserves the same Queue page display sort"
            );
        }
    }
}

#[tokio::test]
async fn returning_to_queue_root_uses_its_own_copy_source_after_loading_a_detail() {
    use lianyin_share::structs::zone_control::*;
    // T2: two real retained Queue owners, production copy action and rendered target options.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let root = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    push_page_fixture(app.world_mut(), R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-b")]));
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance(),
        Some(root)
    );
    copy_to_zone_dialog::open(app.world_mut(), root, "queue-a", "Queue A".into());
    app.world_mut().flush();
    let dialog = copy_dialog_root(&mut app).expect("open the copy dialog before the first directory result");
    let (joined, snapshot) = remote_copy_destination("zone-a");
    let destination = joined.target.clone();
    let member = joined.membership_id;
    let epoch = snapshot.host_runtime_epoch;
    let directory_reads = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
    for task in directory_reads {
        apply_playlist_task(&mut app, task, |request| match request {
            Ivk::GetAllZones(reply) => {
                let mut source = zone_info("zone-a");
                source.name = "Source Zone".into();
                reply.send(Ok(vec![source])).unwrap();
            }
            Ivk::GetJoinedZones(reply) => {
                reply.send(Ok(vec![joined.clone()])).unwrap();
            }
            _ => panic!("only the local directories may be fetched before the target row exists"),
        })
        .await;
    }
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0 == "Target Zone")
    );
    let mut texts = app.world_mut().query::<&Text>();
    assert!(texts.iter(app.world()).any(|text| text.0.starts_with("Source Zone · ")));
    assert!(!texts.iter(app.world()).any(|text| text.0 == "Source Zone"));
    let button = app
        .world_mut()
        .query_filtered::<Entity, With<ui_widget::design_system::ChoiceItem>>()
        .single(app.world())
        .expect("the remote zone with the same ID is a separate destination");
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(button).is_some());
    apply_single_captured_playlist_task(&mut app, |request| match request {
        Ivk::GetZonePlaybackSnapshot(reply, params) => {
            assert_eq!(params.target, destination);
            reply.send(Ok(snapshot.clone())).unwrap();
        }
        _ => panic!("only the missing permission should be read"),
    })
    .await;
    assert_eq!(copy_dialog_root(&mut app), Some(dialog));
    assert!(
        app.world()
            .get::<ui_widget::design_system::ChoiceItem>(button)
            .is_some()
    );
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(button).is_none());
    app.world_mut().trigger(Activate { entity: button });
    app.world_mut().flush();
    let mut submitted = false;
    apply_captured_playlist_calls(&mut app, |request| match request {
        Ivk::GetZonePlaybackSnapshot(reply, params) => {
            assert_eq!(params.target, destination);
            reply.send(Ok(snapshot.clone())).unwrap();
        }
        Ivk::GetZoneQueues(reply, params) => {
            assert_eq!(params.target, destination);
            reply
                .send(Ok(lianyin_share::structs::invoke::GetZoneQueuesReturn {
                    directory: ZoneQueues {
                        target: destination.clone(),
                        revision: 5,
                        queues: Vec::new(),
                    },
                    browse_queue_id: None,
                }))
                .unwrap();
        }
        Ivk::CopyPlaylistVisibleOrderToZone(reply, params) => {
            assert_eq!(
                params.source,
                ZoneQueueRef {
                    target: crate::zone_test_support::target("zone-a"),
                    queue_id: "queue-a".into()
                }
            );
            assert_eq!(
                params.expected_version,
                Some(ZoneQueueReadVersion {
                    baseline_revision: 1,
                    working_order: None
                })
            );
            assert_eq!(params.target, destination);
            assert_eq!(
                params.remote,
                Some(lianyin_share::structs::invoke::RemoteZonePlaybackAuthority {
                    host_runtime_epoch: epoch,
                    membership_id: member
                })
            );
            assert_eq!(params.expected_revision, 5);
            submitted = true;
            reply
                .send(Ok(ZoneWorkspaceEditOutcome {
                    source_sharing: None,
                    receipt: ZoneWorkspaceEditReceipt {
                        target: destination.clone(),
                        operation_id: ZoneEditOperationId {
                            session: ZoneInputSession {
                                host_runtime_epoch: epoch,
                                session_id: uuid::Uuid::from_u128(9),
                                membership_id: member,
                            },
                            sequence: 1,
                        },
                        result: Ok(ZoneWorkspaceEditCommit {
                            revision: 6,
                            changed: true,
                            deleted_queue_ids: Vec::new(),
                            created_queue: Some(ZoneCreatedQueue {
                                queue: ZoneQueueInfo {
                                    id: "copied".into(),
                                    name: "Queue A".into(),
                                },
                                version: ZoneQueueReadVersion {
                                    baseline_revision: 1,
                                    working_order: None,
                                },
                                entry_ids: Vec::new(),
                            }),
                        }),
                    },
                    issues: Vec::new(),
                    superseded_zones: Vec::new(),
                }))
                .unwrap();
        }
        _ => panic!("copy should only read the destination and submit the captured source"),
    })
    .await;
    assert!(submitted);
    assert!(copy_dialog_root(&mut app).is_none());
    assert_eq!(
        app.world().resource::<PlayerStateCache>().effective_current_target(),
        Some(&crate::zone_test_support::target("zone-a"))
    );
}

fn hydrated_playlist_projection(queue_id: &str) -> CurrentZonePlaybackProjection {
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id(queue_id.to_string())
            .with_play_cursor(PlayCursor::ExplicitEntry {
                entry_id: explicit_entry(queue_id),
            }),
    );
    crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache)
}

fn hydrated_playlist_projection_without_queue() -> CurrentZonePlaybackProjection {
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    let fallback_generation = cache.begin_current_zone_hydration_fallback();
    assert!(
        cache.apply_player_state_hydration_fallback(
            fallback_generation,
            &PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_control_authority_revision(1),
        )
    );
    crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache)
}

fn unhydrated_playlist_projection(queue_id: &str) -> CurrentZonePlaybackProjection {
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id(queue_id.to_string()),
    );
    crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache)
}

fn bind_playlist_page_owner(app: &mut App, owner: Entity, queue_id: &str) {
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    app.world_mut().insert_resource(cache);
    app.world_mut().entity_mut(owner).insert(PlaylistPageSourceContext {
        source_target: crate::zone_test_support::target("zone-a".to_string()),
        queue_id: queue_id.to_string(),
        authority_revision: 1,
    });
}

#[test]
fn all_playlists_meta_is_derived_only_from_workspace_snapshot() {
    let workspace_queue = MusicList {
        id: "queue-in-workspace".to_string(),
        name: "Workspace Queue".to_string(),
        kind: ListKind::Queue,
        ..Default::default()
    };
    let global_queue = MusicList {
        id: "queue-outside-workspace".to_string(),
        name: "Global Queue".to_string(),
        kind: ListKind::Queue,
        ..Default::default()
    };
    let workspace_snapshot = ZoneWorkspaceSnapshot {
        zone_id: "zone-a".to_string(),
        queues: vec![workspace_queue.clone()],
        ..Default::default()
    };

    let meta = all_playlists_meta_from_workspace_snapshot(Some(&workspace_snapshot));

    assert!(meta.queues.iter().any(|queue| queue.id == workspace_queue.id));
    assert!(!meta.queues.iter().any(|queue| queue.id == global_queue.id));

    let empty_meta = all_playlists_meta_from_workspace_snapshot(None);
    assert!(empty_meta.queues.is_empty());
}

fn explicit_entry(seed: &str) -> MusicListEntryId {
    let mut bytes = [0_u8; 16];
    for (index, byte) in format!("entry:{seed}").bytes().enumerate() {
        let primary = index % 16;
        let secondary = (index * 7 + 3) % 16;
        bytes[primary] = bytes[primary].wrapping_add(byte);
        bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).into()
}

fn music_id(seed: &str) -> MusicId {
    let mut bytes = [0_u8; 16];
    for (index, byte) in format!("music:{seed}").bytes().enumerate() {
        let primary = index % 16;
        let secondary = (index * 5 + 1) % 16;
        bytes[primary] = bytes[primary].wrapping_add(byte);
        bytes[secondary] ^= byte.rotate_left((index % 8) as u32);
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    uuid::Uuid::from_bytes(bytes).into()
}

fn zone_info(id: &str) -> ZoneInfo {
    ZoneInfo {
        id: id.to_string(),
        name: "Test Zone".to_string(),
        playback_state: lianyin_share::structs::player_state::PlaybackState::Stopped,
        current_track: None,
        volume: 1.0,
        devices: vec![],
        output_device_names: Default::default(),
        sort_order: 0,
    }
}

fn move_guard(queue_id: &str) -> PlaylistMoveAuthorityGuard {
    PlaylistMoveAuthorityGuard {
        queue_id: queue_id.to_string(),
        working_order_epoch: 7,
        authority_revision: 11,
        order_mode: PlaybackOrderMode::Sequential,
        working_state: WorkingOrderAuthorityState::Ready,
        current_base_kind: WorkingBaseKind::DefaultBaseline,
        shuffle_base_kind: None,
    }
}

#[test]
fn playlists_root_bootstrap_without_authority_zone_renders_fail_closed_empty_state() {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins)
        .add_plugins(AssetPlugin::default())
        .add_plugins(bevy_resvg::prelude::SvgPlugin)
        .add_plugins(TestNavigationPlugin::default());
    app.init_resource::<Assets<Image>>();

    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);

    let asset_server = app.world().resource::<AssetServer>().clone();
    app.world_mut().insert_resource(crate::i18n::build_i18n("zh-CN"));
    app.world_mut().insert_resource(crate::plugin::svg_icon::ResSvgIcons {
        icons: crate::plugin::svg_icon::Icons::new(asset_server),
    });
    let container_id = routed_playlist_owner(&app);
    app.world_mut().entity_mut(container_id).insert((
        PlaylistRootContainer,
        PlaylistPageRequest::new(1),
        AllPlaylistsMeta {
            queues: vec![playlist("queue-a")]
                .into_iter()
                .map(|queue| ZoneQueueInfo {
                    id: queue.id,
                    name: queue.name,
                })
                .collect(),
            ..Default::default()
        },
    ));
    let mut cq = fail_closed_playlists_root_bootstrap_queue(
        container_id,
        PlaylistAuthorityIdentity {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 0,
            authority: ZoneControlAuthorityState::Frozen { last_target: None },
        },
        PlaylistApplyGuard::root(None, None, container_id, 1),
    );
    cq.apply(app.world_mut());
    app.world_mut().flush();

    assert!(app.world().get::<AllPlaylistsMeta>(container_id).is_none());

    let mut descendants = Vec::new();
    let mut stack = vec![container_id];
    let mut children_q = app.world_mut().query::<&Children>();
    while let Some(entity) = stack.pop() {
        descendants.push(entity);
        if let Ok(children) = children_q.get(app.world(), entity) {
            stack.extend(children.iter());
        }
    }

    let mut names_q = app.world_mut().query::<&Name>();
    assert!(descendants.into_iter().any(|entity| {
        names_q
            .get(app.world(), entity)
            .ok()
            .is_some_and(|name| name.as_str() == "playlist_empty")
    }));
}

#[test]
fn playlist_root_late_fail_closed_bootstrap_does_not_overwrite_newer_authority_identity() {
    let mut app = App::new();
    app.add_plugins(MinimalPlugins)
        .add_plugins(AssetPlugin::default())
        .add_plugins(bevy_resvg::prelude::SvgPlugin)
        .add_plugins(TestNavigationPlugin::default());
    app.init_resource::<Assets<Image>>();

    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);

    let asset_server = app.world().resource::<AssetServer>().clone();
    app.world_mut().insert_resource(crate::i18n::build_i18n("zh-CN"));
    app.world_mut().insert_resource(crate::plugin::svg_icon::ResSvgIcons {
        icons: crate::plugin::svg_icon::Icons::new(asset_server),
    });

    let newer_identity = playlist_test_authority_identity(8, Some("zone-new"));
    let older_identity = PlaylistAuthorityIdentity {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 7,
        authority: ZoneControlAuthorityState::Frozen { last_target: None },
    };
    let container_id = routed_playlist_owner(&app);
    app.world_mut().entity_mut(container_id).insert((
        PlaylistRootContainer,
        PlaylistPageRequest::new(12),
        newer_identity.clone(),
    ));
    let current_guard = PlaylistApplyGuard::root(None, None, container_id, 12);
    assert!(playlist_apply_guard_matches(app.world(), &current_guard));
    let existing_child = app
        .world_mut()
        .spawn((ChildOf(container_id), Name::new("newer_playlist_child")))
        .id();
    app.world_mut().flush();

    let old_request_guard = PlaylistApplyGuard::root(None, None, container_id, 11);
    assert!(!playlist_apply_guard_matches(app.world(), &old_request_guard));
    let mut cq = fail_closed_playlists_root_bootstrap_queue(container_id, older_identity.clone(), old_request_guard);
    cq.apply(app.world_mut());
    app.world_mut().flush();

    assert!(
        playlist_apply_guard_matches(app.world(), &current_guard),
        "same-generation result reaches the authority identity check"
    );
    let mut same_generation_cq =
        fail_closed_playlists_root_bootstrap_queue(container_id, older_identity, current_guard);
    same_generation_cq.apply(app.world_mut());
    app.world_mut().flush();

    assert_eq!(
        app.world()
            .get::<PlaylistPageRequest>(container_id)
            .expect("newer root request generation remains")
            .generation,
        12
    );
    assert_eq!(
        app.world().get::<PlaylistAuthorityIdentity>(container_id),
        Some(&newer_identity)
    );
    assert_eq!(
        app.world()
            .get::<Children>(container_id)
            .map(|children| children.iter().collect::<Vec<_>>()),
        Some(vec![existing_child]),
        "late fail-closed bootstrap must preserve the newer root page children"
    );
}

fn current_sort_with_authority(
    playlist_id: &str,
    editable_authority: Option<PlaylistEditableAuthoritySnapshot>,
) -> PlaylistCurrentSort {
    PlaylistCurrentSort {
        playlist_id: playlist_id.to_string(),
        sort_field: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
        working_order: Some(QueueWorkingOrderSummary {
            queue_id: playlist_id.to_string(),
            state: WorkingOrderAuthorityState::Ready,
            current_epoch: Some(7),
            origin: None,
            baseline_revision: 1,
            build_generation: None,
            pending_build_target: None,
            pending_base_epoch: None,
        }),
        editable_authority,
        write_gate: PlaylistWriteGate::default(),
    }
}

#[test]
fn playlist_write_gate_serializes_mutation_until_matching_refresh() {
    let mut gate = PlaylistWriteGate::default();
    let generation = gate.begin_mutation().expect("ready gate starts mutation");
    assert!(!gate.is_ready());
    assert_eq!(gate.begin_mutation(), None);
    assert!(gate.begin_refresh(generation, None).is_some());
    assert!(gate.finish_refresh(generation).is_some());
    assert!(gate.is_ready());
}

#[test]
fn playlist_write_gate_refresh_failure_is_fail_closed() {
    let mut gate = PlaylistWriteGate::default();
    let generation = gate.begin_mutation().expect("mutation starts");
    gate.begin_refresh(generation, None).expect("canonical refresh starts");
    assert!(gate.block_refresh(generation));
    assert!(!gate.is_ready());
    assert!(gate.begin_mutation().is_none());
    assert!(
        gate.for_new_owner().is_ready(),
        "a replacement owner recovers from Blocked"
    );
}

#[tokio::test]
async fn playlist_same_owner_canonical_rebuild_settles_refreshing_gate() {
    let mut app = playlist_refresh_contract_app();
    register_page_fixture(&mut app, R_PLAYLISTS, |world, _, _| world.spawn_empty().id());
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let container = routed_playlist_owner(&app);
    app.world_mut().entity_mut(container).insert((
        current_sort_with_authority("queue-a", None),
        PlaylistPageRequest::new(7),
    ));
    bind_playlist_page_owner(&mut app, container, "queue-a");
    let root_guard = PlaylistApplyGuard::root_for_queue(Some("zone-a".into()), container, 7, "queue-a".to_string());
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("builder-canonical", 10)],
            1,
        ));
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist owner exists")
        .write_gate
        .begin_mutation()
        .expect("mutation starts");
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist owner exists")
        .write_gate
        .begin_refresh(generation, Some("playlist-remove-failed"))
        .expect("mutation-owned refresh starts");
    let refresh_guard = capture_playlist_refresh_guard(&app, container, generation);
    let mut stale_refresh = production_playlist_refresh_queue(
        GetPlaylistTracksReturn {
            items: vec![playlist_track("stale-refresh", 20)],
            total: 1,
            has_more: false,
            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            working_order: None,
            queue_playback_state: None,
            editable_authority: None,
        },
        container,
        generation,
        refresh_guard.clone(),
    )
    .await;

    let (rebuilt_gate, rebuild_warning_key) =
        playlist_write_gate_for_rebuild(app.world(), container, "queue-a", &root_guard);
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("same owner remains")
        .write_gate = rebuilt_gate;
    if let Some(warning_key) = rebuild_warning_key {
        app.world_mut().commands().trigger(warning_event(warning_key));
    }
    app.world_mut().flush();

    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("same owner remains")
            .write_gate
            .is_ready(),
        "a canonical same-owner rebuild settles an in-flight refresh"
    );
    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().warnings,
        vec!["playlist-remove-failed"],
        "the rebuild publishes the pending mutation warning once"
    );
    assert!(
        playlist_apply_guard_matches(app.world(), &refresh_guard),
        "only the settled mutation gate rejects this response"
    );
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .accepts_refresh(generation)
    );
    stale_refresh.apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items[0]
            .music
            .id,
        music_id("builder-canonical"),
        "the superseded refresh CQ cannot overwrite the canonical rebuild"
    );

    let mutating_container = app.world_mut().spawn(current_sort_with_authority("queue-a", None)).id();
    let mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(mutating_container)
        .expect("mutating owner exists")
        .write_gate
        .begin_mutation()
        .expect("mutation starts");
    assert!(
        playlist_write_gate_for_rebuild(
            app.world(),
            mutating_container,
            "queue-a",
            &PlaylistApplyGuard::detail("queue-a".to_string(), None),
        )
        .0
        .owns_mutation(mutation),
        "canonical rebuild does not settle a mutation before its refresh starts"
    );
}

#[test]
fn playlist_detail_builder_cannot_settle_mutation_owned_refresh() {
    let mut app = playlist_refresh_contract_app();
    let container = app.world_mut().spawn(current_sort_with_authority("queue-a", None)).id();
    let detail_response_guard = PlaylistApplyGuard::detail("queue-a".to_string(), Some("zone-a".to_string()));
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("detail owner exists")
        .write_gate
        .begin_mutation()
        .expect("mutation starts after the detail response was fetched");
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("detail owner exists")
        .write_gate
        .begin_refresh(generation, Some("playlist-remove-failed"))
        .expect("mutation-owned refresh starts before the detail response applies");

    let (rebuilt_gate, rebuild_warning_key) =
        playlist_write_gate_for_rebuild(app.world(), container, "queue-a", &detail_response_guard);

    assert!(
        !rebuilt_gate.is_ready(),
        "a detail builder without Root generation provenance cannot reopen the owned refresh"
    );
    assert_eq!(rebuild_warning_key, None);
    let mut rebuilt_gate = rebuilt_gate;
    assert_eq!(
        rebuilt_gate.finish_refresh(generation),
        Some(Some("playlist-remove-failed")),
        "the mutation-owned refresh remains the only terminal that can settle its warning"
    );
}

#[test]
fn playlist_root_fail_closed_refresh_blocks_only_matching_unresolved_mutation() {
    fn root_app(projection: Option<CurrentZonePlaybackProjection>) -> (App, Entity, u64) {
        let mut app = playlist_contract_app();
        app.add_plugins(TestNavigationPlugin::default())
            .init_resource::<PlaylistPageRequestSequence>()
            .init_resource::<CapturedPlaylistTasks>()
            .add_observer(capture_playlist_task)
            .add_observer(observers::on_refresh_playlist_view);
        register_page_fixture(
            &mut app,
            R_PLAYLISTS,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
        })
        .expect("navigation resources")
        .expect("playlist root route queues");
        crate::router_setup::test_support::settle_navigation(&mut app);
        app.world_mut().insert_resource(PlayerStateCache::default());
        if let Some(projection) = projection {
            app.world_mut().insert_resource(projection);
        }
        let container = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        app.world_mut()
            .entity_mut(container)
            .insert(current_sort_with_authority("queue-a", None));
        let generation = app
            .world_mut()
            .get_mut::<PlaylistCurrentSort>(container)
            .expect("playlist owner exists")
            .write_gate
            .begin_mutation()
            .expect("mutation starts");
        (app, container, generation)
    }

    let (mut unresolved, container, generation) = root_app(None);
    unresolved.world_mut().trigger(mutation_refresh_request(
        "queue-a".to_string(),
        container,
        generation,
        None,
        None,
        None,
    ));
    unresolved.world_mut().flush();
    let mut gate = unresolved
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("playlist owner remains")
        .write_gate;
    assert!(!gate.is_ready(), "fail-closed mutation recovery is explicitly blocked");
    assert_eq!(gate.begin_mutation(), None, "blocked gate rejects the next mutation");
    assert!(
        gate.for_new_owner().is_ready(),
        "a replacement owner recovers the blocked gate"
    );
    assert!(unresolved.world().resource::<CapturedPlaylistTasks>().0.is_empty());

    let (mut explicit_other, container, generation) = root_app(Some(unhydrated_playlist_projection("queue-b")));
    explicit_other.world_mut().trigger(mutation_refresh_request(
        "queue-a".to_string(),
        container,
        generation,
        None,
        None,
        None,
    ));
    explicit_other.world_mut().flush();
    let gate = explicit_other
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("queue A remains the actual page owner")
        .write_gate;
    assert!(
        !gate.is_in_flight(),
        "a completed A operation leaves its terminal state"
    );
    assert!(!gate.is_ready(), "unresolved source context requires a fresh page read");
    assert!(explicit_other.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}

#[tokio::test]
async fn playlist_write_gate_production_failure_observers_forward_owned_refresh() {
    let (mut sort_app, sort_container) = mutation_caller_app(Some(PlaylistEditableAuthoritySnapshot {
        guard: move_guard("queue-a"),
    }));
    bind_playlist_page_owner(&mut sort_app, sort_container, "queue-a");
    sort_app.add_observer(on_playlist_sort_selected);
    sort_app
        .world_mut()
        .insert_resource(hydrated_playlist_projection("queue-a"));
    sort_app.world_mut().insert_resource(PlaylistSortDialogOwner {
        container_id: sort_container,
        queue: lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".into(),
        },
        expected_version: ZoneQueueReadVersion {
            baseline_revision: 1,
            working_order: None,
        },
    });
    sort_app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: PAGE_TAG,
    });
    sort_app.world_mut().flush();
    apply_single_captured_playlist_task(&mut sort_app, |invoke| match invoke {
        Ivk::ReorderPlaylist(reply, params) => {
            assert_eq!(params.playlist_id, "queue-a");
            assert_eq!(params.sort_field, SortField::Title);
            assert_eq!(params.sort_order, SortOrder::Asc);
            reply
                .send(Err(anyhow::anyhow!("synthetic reorder failure")))
                .expect("reply reorder failure");
        }
        _ => panic!("unexpected sort invoke"),
    })
    .await;
    assert_single_owned_failure_refresh(&sort_app, sort_container, "playlist-sort-failed");

    let (mut delete_app, delete_container) = mutation_caller_app(None);
    delete_app.add_observer(on_delete_playlist_event);
    let delete_generation = delete_app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(delete_container)
        .expect("delete owner exists")
        .write_gate
        .begin_mutation()
        .expect("delete mutation starts before invoke");
    delete_app.world_mut().trigger(DeletePlaylistEvent {
        zone_target: crate::zone_test_support::target("zone-a"),
        remote: None,
        expected_revision: 0,
        playlist_id: "queue-a".to_string(),
        container_id: delete_container,
        generation: delete_generation,
    });
    delete_app.world_mut().flush();
    apply_single_captured_playlist_task(&mut delete_app, |invoke| match invoke {
        Ivk::DeletePlaylist(reply, params) => {
            assert_eq!(params.playlist_id, "queue-a");
            reply
                .send(Err(anyhow::anyhow!("synthetic delete failure")))
                .expect("reply delete failure");
        }
        _ => panic!("unexpected delete invoke"),
    })
    .await;
    assert_eq!(
        assert_single_owned_failure_refresh(&delete_app, delete_container, "playlist-delete-failed"),
        delete_generation
    );

    let guard = move_guard("queue-a");
    let (mut drag_app, drag_container) =
        mutation_caller_app(Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }));
    bind_playlist_page_owner(&mut drag_app, drag_container, "queue-a");
    drag_app
        .init_resource::<PlaylistDragState>()
        .add_observer(drag::on_playlist_drag_drop_row);
    drag_app.world_mut().resource_mut::<PlaylistDragState>().session =
        Some(pointer_drag_session(PlaylistDragSession {
            remote: None,
            zone_target: crate::zone_test_support::target("zone-a"),
            playlist_id: "queue-a".to_string(),
            moved_entry_id: explicit_entry("moved"),
            source_index: 0,
            container_id: drag_container,
            route_scope: PlaylistDragRouteScope::DetailRouteQueue,
            authority_guard: guard.clone(),
            hover_target: Some(PlaylistMoveTarget::Tail),
            hover_index: Some(1),
            track_count: 2,
        }));
    let drop_target = drag_app.world_mut().spawn_empty().id();
    let dropped = drag_container;
    let camera = drag_app.world_mut().spawn_empty().id();
    drag_app.world_mut().trigger(PointerDragDrop {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: drop_target,
        button: PointerButton::Primary,
        dropped,
        hit: HitData::new(camera, 0.0, None, None),
    });
    drag_app.world_mut().flush();
    let drag_generation = drag_app
        .world()
        .resource::<PlaylistDragState>()
        .drop_in_flight
        .as_ref()
        .expect("drop submission records its owner")
        .generation;
    apply_single_captured_playlist_task(&mut drag_app, |invoke| match invoke {
        Ivk::MovePlaylistEntry(reply, params) => {
            assert_eq!(params.queue_id, "queue-a");
            assert_eq!(params.authority_guard, guard);
            reply
                .send(Err(anyhow::anyhow!("synthetic move failure")))
                .expect("reply move failure");
        }
        _ => panic!("unexpected move invoke"),
    })
    .await;
    assert_eq!(
        assert_single_owned_failure_refresh(&drag_app, drag_container, "playlist-move-failed"),
        drag_generation
    );
    assert!(
        drag_app
            .world()
            .resource::<PlaylistDragState>()
            .drop_in_flight
            .is_none()
    );
}

#[tokio::test]
async fn playlist_queue_switch_wins_over_late_mutation_refresh() {
    let mut app = playlist_refresh_contract_app();
    register_page_fixture(&mut app, R_PLAYLISTS, |world, _, _| world.spawn_empty().id());
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let container = routed_playlist_owner(&app);
    app.world_mut().entity_mut(container).insert((
        current_sort_with_authority("queue-a", None),
        PlaylistPageRequest::new(11),
    ));
    bind_playlist_page_owner(&mut app, container, "queue-a");
    let root_guard = PlaylistApplyGuard::root_for_queue(Some("zone-a".into()), container, 11, "queue-a".to_string());
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("baseline", 10)],
            1,
        ));
    let old_mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate
        .begin_mutation()
        .expect("old owner mutation starts");
    let preserved_mutation = playlist_write_gate_for_rebuild(app.world(), container, "queue-a", &root_guard).0;
    assert!(preserved_mutation.owns_mutation(old_mutation));
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate = preserved_mutation;
    let old_refresh = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate
        .begin_refresh(old_mutation, None)
        .expect("old owner refresh starts");

    let refresh_guard = capture_playlist_refresh_guard(&app, container, old_refresh);
    let mut old_queue = production_playlist_refresh_queue(
        GetPlaylistTracksReturn {
            items: vec![playlist_track("stale", 20)],
            total: 1,
            has_more: false,
            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            working_order: Some(QueueWorkingOrderSummary {
                queue_id: "queue-a".to_string(),
                current_epoch: Some(99),
                ..Default::default()
            }),
            queue_playback_state: None,
            editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                guard: move_guard("queue-a"),
            }),
        },
        container,
        old_refresh,
        refresh_guard.clone(),
    )
    .await;

    let preserved = playlist_write_gate_for_rebuild(app.world(), container, "queue-a", &root_guard).0;
    assert!(preserved.is_ready());
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate = preserved;

    let next_owner_gate = playlist_write_gate_for_rebuild(app.world(), container, "queue-b", &root_guard).0;
    app.world_mut().entity_mut(container).insert(PlaylistCurrentSort {
        playlist_id: "queue-b".to_string(),
        write_gate: next_owner_gate,
        ..current_sort_with_authority("queue-b", None)
    });
    app.world_mut()
        .get_mut::<PlaylistPageSourceContext>(container)
        .unwrap()
        .queue_id = "queue-b".into();
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-b".into(),
            vec![playlist_track("baseline", 10)],
            1,
        ));
    assert_eq!(
        app.world_mut()
            .get_mut::<PlaylistCurrentSort>(container)
            .expect("new playlist owner exists")
            .write_gate
            .begin_refresh(old_mutation, None),
        None
    );
    let next_generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("new playlist owner exists")
        .write_gate
        .begin_mutation()
        .expect("new owner mutation starts");
    assert_ne!(next_generation, old_refresh);

    let returned_owner_gate = playlist_write_gate_for_rebuild(app.world(), container, "queue-a", &root_guard).0;
    app.world_mut().entity_mut(container).insert(PlaylistCurrentSort {
        playlist_id: "queue-a".to_string(),
        write_gate: returned_owner_gate,
        ..current_sort_with_authority("queue-a", None)
    });
    app.world_mut()
        .get_mut::<PlaylistPageSourceContext>(container)
        .unwrap()
        .queue_id = "queue-a".into();
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".into(),
            vec![playlist_track("baseline", 10)],
            1,
        ));
    let returned_generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("returned playlist owner exists")
        .write_gate
        .begin_mutation()
        .expect("returned owner mutation starts");
    assert_ne!(returned_generation, old_refresh);
    let (returned_resolved_view, returned_working_order, returned_editable_authority) = {
        let current = app
            .world()
            .get::<PlaylistCurrentSort>(container)
            .expect("returned playlist owner exists before stale refresh");
        (
            current.resolved_view.clone(),
            current.working_order.clone(),
            current.editable_authority.clone(),
        )
    };

    assert!(
        playlist_apply_guard_matches(app.world(), &refresh_guard),
        "returned Queue A has the original active source, request and authority"
    );
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .accepts_refresh(old_refresh)
    );
    old_queue.apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items[0]
            .music
            .id,
        music_id("baseline")
    );
    let current = app
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("returned playlist owner remains");
    assert_eq!(current.playlist_id, "queue-a");
    assert_eq!(current.resolved_view, returned_resolved_view);
    assert_eq!(current.working_order, returned_working_order);
    assert_eq!(current.editable_authority, returned_editable_authority);
    assert!(current.write_gate.owns_mutation(returned_generation));

    let blocked_container = app.world_mut().spawn(current_sort_with_authority("queue-a", None)).id();
    let blocked_mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(blocked_container)
        .expect("blocked playlist fixture exists")
        .write_gate
        .begin_mutation()
        .expect("mutation starts before blocking");
    let blocked_generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(blocked_container)
        .expect("blocked playlist fixture exists")
        .write_gate
        .begin_refresh(blocked_mutation, None)
        .expect("canonical refresh starts before blocking");
    assert!(
        app.world_mut()
            .get_mut::<PlaylistCurrentSort>(blocked_container)
            .expect("blocked playlist fixture exists")
            .write_gate
            .block_refresh(blocked_generation)
    );
    let preserved_blocked = playlist_write_gate_for_rebuild(
        app.world(),
        blocked_container,
        "queue-a",
        &PlaylistApplyGuard::detail("queue-a".to_string(), None),
    )
    .0;
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(blocked_container)
        .expect("blocked playlist fixture exists")
        .write_gate = preserved_blocked;
    assert!(
        app.world_mut()
            .get_mut::<PlaylistCurrentSort>(blocked_container)
            .expect("blocked playlist fixture exists")
            .write_gate
            .begin_mutation()
            .is_none(),
        "same-owner rebuild cannot unlock a blocked gate"
    );

    let mut root_app = App::new();
    root_app.add_plugins(TestNavigationPlugin::default());
    register_page_fixture(
        &mut root_app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(root_app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .unwrap();
    crate::router_setup::test_support::settle_navigation(&mut root_app);
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-b".to_string())
            .with_play_cursor(PlayCursor::ExplicitEntry {
                entry_id: explicit_entry("queue-b"),
            }),
    );
    root_app
        .world_mut()
        .insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache));
    root_app.world_mut().insert_resource(cache);
    let root_container = root_app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    root_app.world_mut().entity_mut(root_container).insert((
        PlaylistPageRequest::new(9),
        current_sort_with_authority("queue-b", None),
        PlaylistPageSourceContext {
            source_target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-b".into(),
            authority_revision: 1,
        },
    ));
    let stale_queue_guard =
        PlaylistApplyGuard::root_for_queue(Some("zone-a".to_string()), root_container, 9, "queue-a".to_string());
    assert!(
        !playlist_apply_guard_matches(root_app.world(), &stale_queue_guard),
        "actual page Queue B invalidates A even with the same route, Zone, owner and read generation"
    );
    root_app
        .world_mut()
        .entity_mut(root_container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-b".to_string(),
            vec![playlist_track("root-baseline", 10)],
            1,
        ));
    let replacement_generation = root_app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(root_container)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    root_app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(root_container)
        .unwrap()
        .write_gate
        .begin_refresh(replacement_generation, None)
        .unwrap();
    let (ivk_tx, mut ivk_rx) = mpsc::channel(2);
    let responder = tokio::spawn(async move {
        while let Some(invoke) = ivk_rx.recv().await {
            match invoke {
                Ivk::GetPlaylistTracks(reply, _) => reply
                    .send(Ok(GetPlaylistTracksReturn {
                        items: vec![playlist_track("root-stale", 20)],
                        total: 1,
                        has_more: false,
                        resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                        working_order: None,
                        queue_playback_state: None,
                        editable_authority: None,
                    }))
                    .unwrap(),
                Ivk::GetPlayerState(reply, _) => reply
                    .send(Ok(PlayerState::new()
                        .with_zone_id("zone-a".to_string())
                        .with_music_list_id("queue-a".to_string())))
                    .unwrap(),
                _ => panic!("unexpected invoke for stale root refresh"),
            }
        }
    });
    let mut stale_cq = observers::refresh_playlist_track_order(
        InvokeSender { ivk_tx },
        "queue-a".to_string(),
        root_container,
        stale_queue_guard.clone(),
        None,
        None,
        replacement_generation,
    )
    .await
    .unwrap();
    responder.await.unwrap();
    stale_cq.apply(root_app.world_mut());
    assert_eq!(
        root_app
            .world()
            .get::<MusicListDataSource>(root_container)
            .expect("the fixture page owns its list data")
            .items[0]
            .music
            .id,
        music_id("root-baseline")
    );
    assert!(
        root_app
            .world()
            .get::<PlaylistCurrentSort>(root_container)
            .unwrap()
            .write_gate
            .accepts_refresh(replacement_generation),
        "stale queue result does not cancel the current gate owner"
    );
    let current_queue_guard =
        PlaylistApplyGuard::root_for_queue(Some("zone-a".to_string()), root_container, 9, "queue-b".to_string());
    assert!(playlist_apply_guard_matches(root_app.world(), &current_queue_guard));
    root_app.world_mut().remove_resource::<PlayerStateCache>();
    assert!(
        !playlist_apply_guard_matches(root_app.world(), &current_queue_guard),
        "missing authority context rejects the canonical result"
    );
}

#[tokio::test]
async fn playlist_drag_success_applies_canonical_order() {
    let mut app = playlist_refresh_contract_app();
    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .entity_mut(container)
        .insert(PlaylistPageRequest::new(1));
    bind_playlist_page_owner(&mut app, container, "queue-a");
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", None));
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("old", 10)],
            1,
        ));
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_refresh(generation, None)
        .unwrap();
    let mut refreshed_guard = move_guard("queue-a");
    refreshed_guard.working_order_epoch = 8;
    let refresh_guard = capture_playlist_refresh_guard(&app, container, generation);
    let mut refreshed_track = playlist_track("new", 20);
    let live = lianyin_share::structs::invoke::QueueLiveSource {
        owner: Some(crate::zone_test_support::target("zone-a").host_endpoint_id),
    };
    refreshed_track.live_source = Some(live.clone());
    let mut cq = production_playlist_refresh_queue(
        GetPlaylistTracksReturn {
            items: vec![refreshed_track],
            total: 1,
            has_more: false,
            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            working_order: Some(QueueWorkingOrderSummary {
                queue_id: "queue-a".to_string(),
                current_epoch: Some(8),
                ..Default::default()
            }),
            queue_playback_state: None,
            editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                guard: refreshed_guard.clone(),
            }),
        },
        container,
        generation,
        refresh_guard,
    )
    .await;
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("playlist sort fixture exists")
            .write_gate
            .is_ready()
    );
    cq.apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world()
            .get::<PlaylistPageSourceContext>(container)
            .unwrap()
            .queue_id,
        "queue-a"
    );
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items[0]
            .music
            .id,
        music_id("new")
    );
    assert_eq!(
        app.world().get::<MusicListDataSource>(container).unwrap().items[0].live_source(),
        Some(&live)
    );
    let current = app
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture remains");
    assert_eq!(
        current.working_order.as_ref().and_then(|order| order.current_epoch),
        Some(8)
    );
    assert_eq!(
        current.editable_authority.as_ref().map(|authority| &authority.guard),
        Some(&refreshed_guard)
    );
    assert!(current.write_gate.is_ready());
}

#[tokio::test]
async fn playlist_mutation_failure_refreshes_without_replay() {
    // T2: a workspace rejection refreshes directory and entries through the real
    // page loader, preserving the request's owner and never resending Delete.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let container = routed_playlist_owner(&app);
    app.init_resource::<PlaylistContractSignals>()
        .add_observer(
            |_: On<crate::plugin::AsyncTask>, mut signals: ResMut<PlaylistContractSignals>| signals.async_tasks += 1,
        )
        .add_observer(
            |ev: On<crate::ui::ui_event::WarningEvent>, mut signals: ResMut<PlaylistContractSignals>| {
                signals.warnings.push(ev.i18n_key.clone())
            },
        );
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    app.world_mut().trigger(DeletePlaylistEvent {
        zone_target: crate::zone_test_support::target("zone-a"),
        remote: None,
        expected_revision: 0,
        playlist_id: "queue-a".into(),
        container_id: container,
        generation,
    });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |invoke| {
        let Ivk::DeletePlaylist(reply, args) = invoke else {
            panic!("one delete attempt")
        };
        assert_eq!(args.expected_revision, 0);
        let mut outcome = workspace_edit_outcome(vec![]);
        outcome.receipt.result = Err(lianyin_share::structs::zone_control::ZoneEditError::OrderContextChanged);
        reply.send(Ok(outcome)).unwrap();
    })
    .await;
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .is_ready()
    );
    app.update();
    routed_playlist_task_queue_with_workspace(&mut app, "queue-a", "queue-a", 2, None, vec![playlist("queue-a")])
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .is_ready()
    );
    assert_eq!(
        app.world().get::<MusicListDataSource>(container).unwrap().items.len(),
        2
    );
    assert_eq!(app.world().get::<AllPlaylistsMeta>(container).unwrap().queues.len(), 1);
    let signals = app.world().resource::<PlaylistContractSignals>();
    assert_eq!(signals.warnings, vec!["playlist-delete-failed"]);
    assert_eq!(
        signals.async_tasks, 2,
        "one delete attempt and one canonical page refresh"
    );
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}

#[test]
fn playlist_root_drag_failure_uses_same_refresh_path_as_detail() {
    for scope in [
        PlaylistDragRouteScope::RootWorkspaceQueue,
        PlaylistDragRouteScope::DetailRouteQueue,
    ] {
        let mut app = playlist_contract_app();
        app.add_plugins(TestNavigationPlugin::default());
        register_page_fixture(
            &mut app,
            R_PLAYLISTS,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        register_page_fixture(
            &mut app,
            R_PLAYLIST_DETAIL,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        let (route, params) = match scope {
            PlaylistDragRouteScope::RootWorkspaceQueue => (R_PLAYLISTS, PageArgs::new()),
            PlaylistDragRouteScope::DetailRouteQueue => (R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")])),
        };
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(route, params))
        })
        .expect("navigation resources")
        .unwrap();
        crate::router_setup::test_support::settle_navigation(&mut app);
        if matches!(scope, PlaylistDragRouteScope::RootWorkspaceQueue) {
            let mut cache = PlayerStateCache::default();
            cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
                local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
                control_authority_revision: 1,
                authority: ZoneControlAuthorityState::Active {
                    target: crate::zone_test_support::target("zone-a".to_string()),
                },
                summaries: Vec::new(),
            });
            cache.apply_current_zone_changed(&zone_info("zone-a"));
            cache.apply_player_state_change(
                &PlayerState::new()
                    .with_zone_id("zone-a".to_string())
                    .with_control_authority_revision(1)
                    .with_music_list_id("queue-a".to_string()),
            );
            app.world_mut()
                .insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache));
        }
        let container = app.world_mut().spawn(current_sort_with_authority("queue-a", None)).id();
        let generation = app
            .world_mut()
            .get_mut::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .begin_mutation()
            .unwrap();
        bind_playlist_page_owner(&mut app, container, "queue-a");
        drag::apply_playlist_drag_response(
            app.world_mut(),
            PlaylistDropInFlight {
                zone_target: crate::zone_test_support::target("zone-a"),
                playlist_id: "queue-a".to_string(),
                container_id: container,
                route_scope: scope,
                authority_guard: move_guard("queue-a"),
                generation,
            },
            Err(anyhow::anyhow!("stale")),
        );
        app.world_mut().flush();
        let signals = app.world().resource::<PlaylistContractSignals>();
        assert_eq!(signals.refreshes.len(), 1);
        assert_eq!(signals.refreshes[0].mutation_generation, generation);
        assert_eq!(signals.refreshes[0].operation_warning_key, Some("playlist-move-failed"));
    }
}

#[tokio::test]
async fn playlist_late_refresh_cannot_apply_list_or_reopen_gate() {
    let mut app = playlist_refresh_contract_app();
    let container = routed_playlist_owner(&app);
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority(
            "queue-a",
            Some(PlaylistEditableAuthoritySnapshot {
                guard: move_guard("queue-a"),
            }),
        ));
    app.world_mut()
        .entity_mut(container)
        .insert(PlaylistPageRequest::new(1));
    bind_playlist_page_owner(&mut app, container, "queue-a");
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("current", 10)],
            1,
        ));
    let (initial_resolved_view, initial_working_order, initial_editable_authority) = {
        let current = app
            .world()
            .get::<PlaylistCurrentSort>(container)
            .expect("playlist sort fixture exists");
        (
            current.resolved_view.clone(),
            current.working_order.clone(),
            current.editable_authority.clone(),
        )
    };
    let older_mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    let older = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_refresh(older_mutation, None)
        .unwrap();
    let mut late_guard = move_guard("queue-a");
    late_guard.authority_revision += 100;
    let refresh_guard = capture_playlist_refresh_guard(&app, container, older);
    let mut cq = production_playlist_refresh_queue(
        GetPlaylistTracksReturn {
            items: vec![playlist_track("late", 20)],
            total: 1,
            has_more: false,
            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            working_order: Some(QueueWorkingOrderSummary {
                queue_id: "queue-a".to_string(),
                current_epoch: Some(99),
                ..Default::default()
            }),
            queue_playback_state: None,
            editable_authority: Some(PlaylistEditableAuthoritySnapshot { guard: late_guard }),
        },
        container,
        older,
        refresh_guard.clone(),
    )
    .await;
    let replacement_gate = app
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate
        .for_new_owner();
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate = replacement_gate;
    let current_mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate
        .begin_mutation()
        .expect("replacement mutation starts");
    let current = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate
        .begin_refresh(current_mutation, None)
        .expect("replacement canonical refresh starts");
    assert!(
        playlist_apply_guard_matches(app.world(), &refresh_guard),
        "host, selection and authority still accept this response"
    );
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .accepts_refresh(older)
    );
    cq.apply(app.world_mut());
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items[0]
            .music
            .id,
        music_id("current")
    );
    let current_sort = app
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture remains");
    assert_eq!(current_sort.resolved_view, initial_resolved_view);
    assert_eq!(current_sort.working_order, initial_working_order);
    assert_eq!(current_sort.editable_authority, initial_editable_authority);
    assert!(
        current_sort.write_gate.accepts_refresh(current),
        "late CQ cannot reopen or replace the current refresh generation"
    );
}

#[tokio::test]
async fn playlist_mutation_refresh_failure_stays_blocked_until_new_owner() {
    let (mut app, container) = mutation_caller_app(None);
    app.init_resource::<PlaylistPageRequestSequence>()
        .add_observer(observers::on_refresh_playlist_view);
    bind_playlist_page_owner(&mut app, container, "queue-a");
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("existing", 10)],
            1,
        ));
    let mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist owner exists")
        .write_gate
        .begin_mutation()
        .expect("mutation starts");
    app.world_mut().trigger(mutation_refresh_request(
        "queue-a".to_string(),
        container,
        mutation,
        None,
        None,
        None,
    ));
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |invoke| match invoke {
        Ivk::GetPlaylistTracks(reply, params) => {
            assert_eq!(params.playlist_id, "queue-a");
            reply
                .send(Err(anyhow::anyhow!("synthetic refresh failure")))
                .expect("reply refresh failure");
        }
        _ => panic!("unexpected refresh invoke"),
    })
    .await;
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items[0]
            .music
            .id,
        music_id("existing")
    );
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .is_ready()
    );
    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().warnings,
        vec!["playlist-refresh-failed"]
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-b")])))
    })
    .expect("navigation resources")
    .expect("enter queue B detail route");
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert!(
        app.world().get_entity(container).is_ok(),
        "the old Queue retains its blocked write gate"
    );
    let replacement = routed_playlist_owner(&app);
    assert_ne!(replacement, container);
    let next_owner_gate = playlist_write_gate_for_rebuild(
        app.world(),
        replacement,
        "queue-b",
        &PlaylistApplyGuard::detail("queue-b".to_string(), None),
    )
    .0;
    assert!(
        next_owner_gate.is_ready(),
        "a different Queue does not inherit the retained page's blocked gate"
    );
}

#[test]
fn playlist_remove_local_projection_does_not_reopen_write_gate() {
    let mut app = playlist_contract_app();
    app.add_observer(observers::on_playlist_track_removed_locally);
    let container = app.world_mut().spawn(current_sort_with_authority("queue-a", None)).id();
    bind_playlist_page_owner(&mut app, container, "queue-a");
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("a", 60_000), playlist_track("b", 120_000)],
            2,
        ));
    let mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_refresh(mutation, None)
        .unwrap();
    app.world_mut().spawn((
        ChildOf(container),
        PlaylistListOwner(container),
        UiPlaylistContainer {
            playlist_id: "queue-a".to_string(),
        },
        PooledListBundle::new(2, MUSIC_ITEM_HEIGHT, MUSIC_ITEM_GAP),
    ));
    app.world_mut().trigger(PlaylistTrackRemovedLocally {
        queue: lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".to_string(),
        },
        entry_id: explicit_entry("a"),
    });
    app.world_mut().flush();
    let data = app
        .world()
        .get::<MusicListDataSource>(container)
        .expect("the fixture page owns its list data");
    assert_eq!(data.total_count, 1);
    assert_eq!(data.items[0].music.id, music_id("b"));
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .accepts_refresh(mutation)
    );
}

#[tokio::test]
async fn playlist_sort_refresh_keeps_selected_metadata() {
    let mut gate = PlaylistWriteGate::default();
    let mutation = gate.begin_mutation().expect("mutation starts");
    let owned = gate
        .begin_refresh(mutation, Some("playlist-move-failed"))
        .expect("owned refresh starts");
    assert_eq!(gate.finish_refresh(owned), Some(Some("playlist-move-failed")));

    let mut app = playlist_refresh_contract_app();
    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .entity_mut(container)
        .insert(PlaylistPageRequest::new(1));
    bind_playlist_page_owner(&mut app, container, "queue-a");
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", None));
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("old", 10)],
            1,
        ));
    let mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate
        .begin_mutation()
        .expect("mutation starts");
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate
        .begin_refresh(mutation, Some("playlist-move-failed"))
        .expect("mutation-owned refresh starts");
    let refresh_guard = capture_playlist_refresh_guard(&app, container, mutation);
    let mut cq = production_playlist_refresh_queue_with_sort(
        GetPlaylistTracksReturn {
            items: vec![playlist_track("canonical", 20)],
            total: 1,
            has_more: false,
            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            working_order: Some(QueueWorkingOrderSummary {
                queue_id: "queue-a".to_string(),
                current_epoch: Some(8),
                ..Default::default()
            }),
            queue_playback_state: None,
            editable_authority: None,
        },
        container,
        mutation,
        refresh_guard,
        Some(SortField::Title),
        Some(SortOrder::Desc),
    )
    .await;
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("playlist sort fixture remains")
            .write_gate
            .accepts_refresh(mutation),
        "canonical response remains owned by the mutation generation"
    );
    cq.apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world()
            .get::<PlaylistPageSourceContext>(container)
            .unwrap()
            .queue_id,
        "queue-a"
    );
    let current = app.world().get::<PlaylistCurrentSort>(container).unwrap();
    assert_eq!(
        (current.sort_field, current.sort_order),
        (SortField::Title, SortOrder::Desc)
    );
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items[0]
            .music
            .id,
        music_id("canonical")
    );
}

#[tokio::test]
async fn playlist_delete_then_drag_waits_for_canonical_refresh() {
    // This local-authority refresh reads tracks and PlayerState from the same
    // captured Zone. Reply to both real Invokes; do not change its owner mid-flight.
    async fn reply_canonical_refresh(app: &mut App, tracks_reply: impl FnOnce(Ivk)) {
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
        assert_eq!(tasks.len(), 1, "one owned canonical refresh");
        let run = tasks.pop().unwrap().0.take().unwrap();
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
        tracks_reply(rx.recv().await.expect("canonical tracks request"));
        let Ivk::GetPlayerState(reply, args) = rx.recv().await.expect("canonical player state request") else {
            panic!("expected captured Zone player state");
        };
        assert_eq!(args.zone_id, "zone-a");
        reply
            .send(Ok(PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())))
            .unwrap();
        invocation.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
    }

    let initial_guard = move_guard("queue-a");
    let (mut app, container) = mutation_caller_app(Some(PlaylistEditableAuthoritySnapshot {
        guard: initial_guard.clone(),
    }));
    app.init_resource::<PlaylistPageRequestSequence>()
        .init_resource::<PlaylistDragState>()
        .add_observer(observers::on_playlist_track_removed_locally)
        .add_observer(observers::on_refresh_playlist_view)
        .add_observer(drag::on_playlist_drag_drop_row);
    bind_playlist_page_owner(&mut app, container, "queue-a");
    app.world_mut().insert_resource(hydrated_playlist_projection("queue-a"));
    app.world_mut()
        .entity_mut(container)
        .insert(MusicListDataSource::from_playlist_tracks(
            "queue-a".to_string(),
            vec![playlist_track("deleted", 10), playlist_track("moved", 20)],
            2,
        ));
    app.world_mut().spawn((
        ChildOf(container),
        PlaylistListOwner(container),
        UiPlaylistContainer {
            playlist_id: "queue-a".to_string(),
        },
        PooledListBundle::new(2, MUSIC_ITEM_HEIGHT, MUSIC_ITEM_GAP),
    ));

    let delete_generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("delete owner exists")
        .write_gate
        .begin_mutation()
        .expect("delete owns the write gate");
    app.world_mut().trigger(PlaylistTrackRemovedLocally {
        queue: lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".to_string(),
        },
        entry_id: explicit_entry("deleted"),
    });
    app.world_mut().trigger(mutation_refresh_request(
        "queue-a".to_string(),
        container,
        delete_generation,
        None,
        None,
        None,
    ));
    app.world_mut().flush();
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items[0]
            .music
            .id,
        music_id("moved"),
        "the production success projection removes the deleted entry immediately"
    );

    trigger_playlist_drag_drop(&mut app, container, initial_guard);
    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().async_tasks,
        1,
        "drag submission is rejected while the delete-owned refresh is pending"
    );
    assert!(app.world().resource::<PlaylistDragState>().drop_in_flight.is_none());

    let mut refreshed_guard = move_guard("queue-a");
    refreshed_guard.working_order_epoch = 8;
    reply_canonical_refresh(&mut app, |invoke| match invoke {
        Ivk::GetPlaylistTracks(reply, params) => {
            assert_eq!(params.playlist_id, "queue-a");
            reply
                .send(Ok(GetPlaylistTracksReturn {
                    items: vec![playlist_track("moved", 20), playlist_track("after-delete", 30)],
                    total: 2,
                    has_more: false,
                    resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                    working_order: Some(QueueWorkingOrderSummary {
                        queue_id: "queue-a".to_string(),
                        current_epoch: Some(8),
                        ..Default::default()
                    }),
                    queue_playback_state: None,
                    editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                        guard: refreshed_guard.clone(),
                    }),
                }))
                .expect("reply delete canonical refresh");
        }
        _ => panic!("unexpected delete refresh invoke"),
    })
    .await;
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("refreshed owner remains")
            .write_gate
            .is_ready()
    );

    trigger_playlist_drag_drop(&mut app, container, refreshed_guard.clone());
    let drag_generation = app
        .world()
        .resource::<PlaylistDragState>()
        .drop_in_flight
        .as_ref()
        .expect("drag starts after canonical refresh")
        .generation;
    assert!(drag_generation > delete_generation);
    apply_single_captured_playlist_task(&mut app, |invoke| match invoke {
        Ivk::MovePlaylistEntry(reply, params) => {
            assert_eq!(params.queue_id, "queue-a");
            assert_eq!(params.authority_guard, refreshed_guard);
            reply
                .send(Ok(queue_edit_outcome("queue-a", Ok(()))))
                .expect("reply successful drag");
        }
        _ => panic!("unexpected drag invoke"),
    })
    .await;

    let mut final_guard = move_guard("queue-a");
    final_guard.working_order_epoch = 9;
    reply_canonical_refresh(&mut app, |invoke| match invoke {
        Ivk::GetPlaylistTracks(reply, params) => {
            assert_eq!(params.playlist_id, "queue-a");
            reply
                .send(Ok(GetPlaylistTracksReturn {
                    items: vec![playlist_track("after-delete", 30), playlist_track("moved", 20)],
                    total: 2,
                    has_more: false,
                    resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                    working_order: Some(QueueWorkingOrderSummary {
                        queue_id: "queue-a".to_string(),
                        current_epoch: Some(9),
                        ..Default::default()
                    }),
                    queue_playback_state: None,
                    editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                        guard: final_guard.clone(),
                    }),
                }))
                .expect("reply drag canonical refresh");
        }
        _ => panic!("unexpected drag refresh invoke"),
    })
    .await;
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(container)
            .expect("the fixture page owns its list data")
            .items
            .iter()
            .map(|item| item.music.id.clone())
            .collect::<Vec<_>>(),
        vec![music_id("after-delete"), music_id("moved")]
    );
    assert_eq!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .and_then(|current| current.editable_authority.as_ref())
            .map(|authority| &authority.guard),
        Some(&final_guard)
    );
}

#[test]
fn playlist_sort_dialog_rejects_changed_queue() {
    let (mut app, container) = mutation_caller_app(None);
    app.add_observer(on_playlist_sort_selected);
    app.world_mut().insert_resource(hydrated_playlist_projection("queue-b"));
    app.world_mut().insert_resource(PlaylistSortDialogOwner {
        container_id: container,
        queue: lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".into(),
        },
        expected_version: ZoneQueueReadVersion {
            baseline_revision: 1,
            working_order: None,
        },
    });
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-b", None));

    app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: PAGE_TAG,
    });
    app.world_mut().flush();

    assert_eq!(app.world().resource::<PlaylistContractSignals>().async_tasks, 0);
    assert!(app.world().get_resource::<PlaylistSortDialogOwner>().is_none());
}

#[test]
fn playlist_selector_rejects_closed_gate_or_changed_owner() {
    let mut app = playlist_refresh_contract_app();
    install_selector_dialog_fixture(&mut app);
    app.init_resource::<CapturedPlaylistTasks>()
        .add_observer(capture_playlist_task);
    let playlists_meta = AllPlaylistsMeta {
        queues: vec![playlist("queue-b")]
            .into_iter()
            .map(|queue| ZoneQueueInfo {
                id: queue.id,
                name: queue.name,
            })
            .collect(),
        ..Default::default()
    };
    app.world_mut().insert_resource(hydrated_playlist_projection("queue-a"));
    let container = routed_playlist_owner(&app);
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", None));
    bind_playlist_page_owner(&mut app, container, "queue-a");
    app.world_mut().entity_mut(container).insert(playlists_meta);
    let selector = app
        .world_mut()
        .spawn((
            PlaylistSelectorBtn {
                container_id: container,
            },
            bevy::ui_widgets::observe(selector::on_selector_click),
        ))
        .id();

    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("selector owner exists")
        .write_gate
        .begin_mutation()
        .expect("mutation closes selector gate");
    sync_playlist_toolbar_buttons(app.world_mut());
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(selector).is_some());
    app.world_mut().trigger(ui_widget::TapActivate { entity: selector });
    app.world_mut().flush();
    let panel_count = {
        let world = app.world_mut();
        let mut panels = world.query_filtered::<Entity, With<PlaylistDropdownPanel>>();
        panels.iter(world).count()
    };
    assert_eq!(
        panel_count, 0,
        "the production open observer rejects a disabled selector"
    );
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("selector owner remains")
            .write_gate
            .owns_mutation(generation)
    );

    {
        let mut current = app
            .world_mut()
            .get_mut::<PlaylistCurrentSort>(container)
            .expect("selector owner remains");
        current
            .write_gate
            .begin_refresh(generation, None)
            .expect("canonical refresh takes ownership");
        current
            .write_gate
            .finish_refresh(generation)
            .expect("canonical refresh reopens selector");
    }
    sync_playlist_toolbar_buttons(app.world_mut());
    assert!(app.world().get::<bevy::ui::InteractionDisabled>(selector).is_none());
    app.world_mut().trigger(ui_widget::TapActivate { entity: selector });
    app.world_mut().flush();
    let option = playlist_selector_option_entities(app.world_mut())
        .pop()
        .expect("selector panel contains a playlist option");

    app.world_mut().insert_resource(hydrated_playlist_projection("queue-b"));
    bind_playlist_page_owner(&mut app, container, "queue-b");
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-b", None));
    app.world_mut().trigger(ui_widget::TapActivate { entity: option });
    app.world_mut().flush();

    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().async_tasks,
        0,
        "the production option observer does not create an Invoke task after owner drift"
    );
    assert!(
        app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
        "changed-owner option selection cannot reach Invoke"
    );
}

#[test]
fn playlist_plugin_same_queue_player_ticks_do_not_refresh_or_advance_root_state() {
    let mut app = playlist_contract_app();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin::default(), PlaylistViewPlugin));
    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);

    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-a".to_string()),
    );
    app.world_mut().insert_resource(hydrated_playlist_projection("queue-a"));
    app.world_mut().insert_resource(cache);

    let container = app
        .world_mut()
        .spawn((
            PlaylistRootContainer,
            PlaylistPageRequest::new(41),
            current_sort_with_authority("queue-a", None),
        ))
        .id();
    let gate_before_ticks = app
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("root owner exists")
        .write_gate;

    for epoch in [8, 9] {
        app.world_mut().trigger(PlayerStateChange {
            state: PlayerState::new()
                .with_zone_id("zone-a".to_string())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".to_string())
                .with_active_working_order(QueueWorkingOrderSummary {
                    queue_id: "queue-a".to_string(),
                    current_epoch: Some(epoch),
                    ..Default::default()
                }),
            cache_already_applied: false,
        });
        app.world_mut().flush();
    }

    let signals = app.world().resource::<PlaylistContractSignals>();
    assert!(
        signals.refreshes.is_empty(),
        "player ticks must not emit mutation refreshes"
    );
    assert_eq!(signals.async_tasks, 0, "player ticks must not start playlist builders");
    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 0);
    assert_eq!(
        app.world().get::<PlaylistPageRequest>(container).unwrap().generation,
        41
    );
    assert_eq!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("root owner remains")
            .write_gate,
        gate_before_ticks,
        "player ticks must not alter the playlist write gate"
    );
}

fn playlist_test_authority_snapshot(
    control_authority_revision: u64,
    zone_id: Option<&str>,
) -> ZoneControlAuthoritySnapshot {
    ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target(zone_id.expect("test authority has a zone").to_string()),
        },
        summaries: Vec::new(),
    }
}

fn playlist_test_authority_identity(
    control_authority_revision: u64,
    zone_id: Option<&str>,
) -> PlaylistAuthorityIdentity {
    PlaylistAuthorityIdentity {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision,
        authority: playlist_test_authority_snapshot(control_authority_revision, zone_id).authority,
    }
}

fn playlist_authority_observer_root_app(identity: PlaylistAuthorityIdentity) -> (App, Entity) {
    let mut app = playlist_contract_app();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin::default(), PlaylistViewPlugin));
    app.world_mut().insert_resource(PlayerStateCache::default());
    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);

    let root = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut().entity_mut(root).insert((
        PlaylistRootContainer,
        PlaylistPageRequest::new(41),
        identity,
        loading::PlaylistLoadState::Ready,
    ));
    app.world_mut()
        .spawn((ChildOf(root), Name::new("existing_playlist_child")));
    app.world_mut().flush();
    (app, root)
}

#[test]
fn playlist_plugin_same_authority_publication_does_not_rebuild_root() {
    let identity = playlist_test_authority_identity(7, Some("zone-a"));
    let (mut app, root) = playlist_authority_observer_root_app(identity.clone());
    let children_before = app
        .world()
        .get::<Children>(root)
        .map(|children| children.iter().collect::<Vec<_>>())
        .expect("root has existing page children");

    let mut summary_publication = playlist_test_authority_snapshot(7, Some("zone-a"));
    summary_publication.summaries.push(ZoneAuthoritySummary {
        zone_id: "zone-a".to_string(),
        sync_state: ZoneSyncState::Disabled,
        snapshot_version: Some(2),
        can_accept_controls: true,
        is_available: true,
    });
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 8,
        snapshot: summary_publication,
    });
    app.world_mut().flush();

    let signals = app.world().resource::<PlaylistContractSignals>();
    assert_eq!(
        signals.async_tasks, 0,
        "summary-only publication must not start a root builder"
    );
    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 0);
    assert_eq!(
        app.world()
            .get::<PlaylistPageRequest>(root)
            .expect("root request generation remains")
            .generation,
        41
    );
    assert_eq!(app.world().get::<PlaylistAuthorityIdentity>(root), Some(&identity));
    assert_eq!(
        app.world()
            .get::<Children>(root)
            .map(|children| children.iter().collect::<Vec<_>>()),
        Some(children_before),
        "summary-only publication must preserve page children"
    );
}

#[test]
fn playlist_plugin_same_authority_publication_does_not_clear_detail_meta() {
    let mut app = playlist_contract_app();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin::default(), PlaylistViewPlugin));
    app.world_mut().insert_resource(PlayerStateCache::default());
    register_page_fixture(
        &mut app,
        R_PLAYLIST_DETAIL,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")])))
    })
    .expect("navigation resources")
    .expect("playlist detail route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);

    let identity = playlist_test_authority_identity(7, Some("zone-a"));
    let container = app
        .world_mut()
        .spawn((current_sort_with_authority("queue-a", None), identity.clone()))
        .id();
    app.world_mut().entity_mut(container).insert(AllPlaylistsMeta {
        queues: vec![playlist("queue-a"), playlist("queue-b")]
            .into_iter()
            .map(|queue| ZoneQueueInfo {
                id: queue.id,
                name: queue.name,
            })
            .collect(),
        ..Default::default()
    });
    let mut summary_publication = playlist_test_authority_snapshot(7, Some("zone-a"));
    summary_publication.summaries.push(ZoneAuthoritySummary {
        zone_id: "zone-a".to_string(),
        sync_state: ZoneSyncState::Disabled,
        snapshot_version: Some(3),
        can_accept_controls: true,
        is_available: true,
    });
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 8,
        snapshot: summary_publication,
    });
    app.world_mut().flush();

    assert_eq!(app.world().resource::<PlaylistContractSignals>().async_tasks, 0);
    assert_eq!(
        app.world()
            .get::<AllPlaylistsMeta>(container)
            .expect("detail owns its metadata")
            .queues
            .iter()
            .map(|playlist| playlist.id.as_str())
            .collect::<Vec<_>>(),
        vec!["queue-a", "queue-b"]
    );
    assert_eq!(app.world().get::<PlaylistAuthorityIdentity>(container), Some(&identity));
}

#[test]
fn playlist_plugin_real_authority_change_starts_one_root_request_and_merges_same_identity_publication() {
    let (mut app, root) = playlist_authority_observer_root_app(playlist_test_authority_identity(7, Some("zone-a")));
    let next_identity = playlist_test_authority_snapshot(8, Some("zone-b"));
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_control_authority_publication(&lianyin_share::structs::emit::ControlAuthorityChangedMsg {
            publication_revision: 9,
            snapshot: next_identity.clone(),
        });
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 9,
        snapshot: next_identity.clone(),
    });
    app.world_mut().flush();
    app.update();

    assert_eq!(app.world().resource::<PlaylistContractSignals>().async_tasks, 1);
    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 1);
    assert_eq!(
        app.world()
            .get::<PlaylistPageRequest>(root)
            .expect("root request generation is replaced")
            .generation,
        1
    );
    assert_eq!(
        app.world().get::<PlaylistAuthorityIdentity>(root),
        Some(&PlaylistAuthorityIdentity {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 8,
            authority: next_identity.authority.clone(),
        })
    );

    let mut same_identity_summary = next_identity;
    same_identity_summary.summaries.push(ZoneAuthoritySummary {
        zone_id: "zone-b".to_string(),
        sync_state: ZoneSyncState::Disabled,
        snapshot_version: Some(4),
        can_accept_controls: true,
        is_available: true,
    });
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 10,
        snapshot: same_identity_summary,
    });
    app.world_mut().flush();

    assert_eq!(app.world().resource::<PlaylistContractSignals>().async_tasks, 1);
    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 1);
    assert_eq!(
        app.world()
            .get::<PlaylistPageRequest>(root)
            .expect("root request generation remains")
            .generation,
        1
    );
}

#[test]
fn playlist_plugin_player_tick_during_initial_root_build_keeps_first_builder_current() {
    let mut app = playlist_contract_app();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin::default(), PlaylistViewPlugin));
    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);

    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-a".to_string()),
    );
    app.world_mut().insert_resource(hydrated_playlist_projection("queue-a"));
    app.world_mut().insert_resource(cache);

    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut().entity_mut(container).insert((
        PlaylistRootContainer,
        PlaylistPageRequest::new(41),
        loading::PlaylistLoadState::Loading,
    ));
    let first_builder_guard = PlaylistApplyGuard::root(Some("zone-a".to_string()), None, container, 41);
    assert!(playlist_apply_guard_matches(app.world(), &first_builder_guard));

    app.world_mut().trigger(PlayerStateChange {
        state: PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-a".to_string()),
        cache_already_applied: false,
    });
    app.world_mut().flush();

    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 0);
    assert_eq!(
        app.world().get::<PlaylistPageRequest>(container).unwrap().generation,
        41,
        "player tick must not supersede the initial root builder"
    );
    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().async_tasks,
        0,
        "player tick must not start a second root builder"
    );
    assert!(
        playlist_apply_guard_matches(app.world(), &first_builder_guard),
        "the first root builder remains eligible to apply"
    );
}

#[tokio::test]
async fn playlist_plugin_authority_zone_change_fences_stale_mutation_refresh() {
    let mut app = playlist_contract_app();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin::default(), PlaylistViewPlugin))
        .init_resource::<CapturedPlaylistTasks>()
        .add_observer(capture_playlist_task);
    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);

    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-a".to_string())
            .with_play_cursor(PlayCursor::ExplicitEntry {
                entry_id: explicit_entry("queue-a"),
            }),
    );
    app.world_mut()
        .insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache));
    app.world_mut().insert_resource(cache);

    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut().entity_mut(container).insert((
        PlaylistRootContainer,
        PlaylistPageRequest::new(41),
        current_sort_with_authority("queue-a", None),
        PlaylistPageSourceContext {
            source_target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".into(),
            authority_revision: 1,
        },
        playlist_test_authority_identity(1, Some("zone-a")),
        loading::PlaylistLoadState::Ready,
    ));
    let mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("root owner exists")
        .write_gate
        .begin_mutation()
        .expect("mutation starts");
    let zone_b_snapshot = ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-b".to_string()),
        },
        summaries: Vec::new(),
    };
    {
        let mut cache = app.world_mut().resource_mut::<PlayerStateCache>();
        cache.apply_control_authority_publication(&lianyin_share::structs::emit::ControlAuthorityChangedMsg {
            publication_revision: 2,
            snapshot: zone_b_snapshot.clone(),
        });
        cache.apply_current_zone_changed(&zone_info("zone-b"));
        cache.apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-b".to_string())
                .with_control_authority_revision(2)
                .with_music_list_id("queue-b".to_string()),
        );
    }
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 2,
        snapshot: zone_b_snapshot,
    });
    app.world_mut().flush();
    app.update();

    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 1);
    assert_eq!(
        app.world().get::<PlaylistPageRequest>(container).unwrap().generation,
        1,
        "authority change establishes the new Root generation owner"
    );
    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().async_tasks,
        1,
        "authority change starts one Root builder"
    );

    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
    assert_eq!(tasks.len(), 1);
    let mut task = tasks.pop().expect("authority Root builder is captured");
    let run = task.0.take().expect("authority Root builder has a body");
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
    let Ivk::GetZoneQueues(reply, params) = ivk_rx.recv().await.expect("authority Root builder requests workspace")
    else {
        panic!("unexpected authority Root builder invoke");
    };
    assert_eq!(
        params.target.zone_id, "zone-b",
        "authority builder targets the new zone"
    );
    reply
        .send(Err(anyhow::anyhow!("stop after observing target zone")))
        .expect("reply synthetic workspace failure");
    let mut failed = invocation
        .await
        .expect("authority load does not panic")
        .expect("load failure produces its page terminal result");
    failed.apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world().get::<loading::PlaylistLoadState>(container),
        Some(&loading::PlaylistLoadState::Failed)
    );

    app.world_mut().trigger(mutation_refresh_request(
        "queue-a".to_string(),
        container,
        mutation,
        None,
        None,
        None,
    ));
    app.world_mut().flush();

    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 1);
    assert_eq!(app.world().get::<PlaylistPageRequest>(container).unwrap().generation, 1);
    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().async_tasks,
        1,
        "stale mutation refresh does not start an invoke task"
    );
    let gate = app
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("old queue metadata remains until the new builder applies")
        .write_gate;
    assert!(
        !gate.is_in_flight(),
        "submitted A operation completes after authority changes"
    );
    assert!(!gate.is_ready(), "A requires a fresh canonical read before more edits");
}

#[tokio::test]
async fn playlist_plugin_late_stale_refresh_failure_preserves_new_root_owner() {
    let mut app = playlist_contract_app();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin::default(), PlaylistViewPlugin))
        .init_resource::<CapturedPlaylistTasks>()
        .add_observer(capture_playlist_task);
    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);

    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-a".to_string())
            .with_play_cursor(PlayCursor::ExplicitEntry {
                entry_id: explicit_entry("queue-a"),
            }),
    );
    app.world_mut()
        .insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache));
    app.world_mut().insert_resource(cache);
    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut().entity_mut(container).insert((
        PlaylistRootContainer,
        PlaylistPageRequest::new(0),
        current_sort_with_authority("queue-a", None),
        PlaylistPageSourceContext {
            source_target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".into(),
            authority_revision: 1,
        },
        playlist_test_authority_identity(1, Some("zone-a")),
        loading::PlaylistLoadState::Ready,
    ));

    let mutation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("queue-a owner exists")
        .write_gate
        .begin_mutation()
        .expect("queue-a mutation starts");
    app.world_mut().trigger(mutation_refresh_request(
        "queue-a".to_string(),
        container,
        mutation,
        None,
        None,
        None,
    ));
    app.world_mut().flush();
    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 1);
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
    assert_eq!(tasks.len(), 1);
    let mut stale_task = tasks.pop().expect("queue-a refresh task is captured");
    let stale_run = stale_task.0.take().expect("queue-a refresh task has a body");
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let stale_invocation = tokio::spawn(stale_run(InvokeSender { ivk_tx }));
    let Ivk::GetPlaylistTracks(reply, params) = ivk_rx.recv().await.expect("queue-a refresh requests tracks") else {
        panic!("unexpected queue-a refresh invoke");
    };
    assert_eq!(params.playlist_id, "queue-a");

    let zone_b_snapshot = ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-b".to_string()),
        },
        summaries: Vec::new(),
    };
    {
        let mut cache = app.world_mut().resource_mut::<PlayerStateCache>();
        cache.apply_control_authority_publication(&lianyin_share::structs::emit::ControlAuthorityChangedMsg {
            publication_revision: 2,
            snapshot: zone_b_snapshot.clone(),
        });
        cache.apply_current_zone_changed(&zone_info("zone-b"));
        cache.apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-b".to_string())
                .with_control_authority_revision(2)
                .with_music_list_id("queue-b".to_string()),
        );
    }
    crate::ui::playback_projection::current_zone::refresh_current_zone_projection_resource(app.world_mut());
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 2,
        snapshot: zone_b_snapshot,
    });
    app.world_mut().flush();
    app.update();
    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 2);
    assert_eq!(
        app.world().get::<PlaylistPageRequest>(container).unwrap().generation,
        2,
        "authority Root builder supersedes the stale refresh generation"
    );
    assert_eq!(
        app.world().resource::<CapturedPlaylistTasks>().0.len(),
        1,
        "the authority change queues one replacement Root builder"
    );
    let gate_before_failure = app
        .world()
        .get::<PlaylistCurrentSort>(container)
        .expect("old queue metadata remains while the new builder is pending")
        .write_gate;

    reply
        .send(Err(anyhow::anyhow!("late queue-a refresh failure")))
        .expect("reply late queue-a failure");
    let mut failure_cq = stale_invocation
        .await
        .expect("stale refresh task does not panic")
        .expect("stale refresh failure returns a command queue");
    failure_cq.apply(app.world_mut());
    app.world_mut().flush();

    assert_eq!(app.world().resource::<PlaylistPageRequestSequence>().0, 2);
    assert_eq!(
        app.world().get::<PlaylistPageRequest>(container).unwrap().generation,
        2,
        "late stale failure cannot invalidate the new Root generation"
    );
    assert_eq!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("new Root lifecycle remains current")
            .write_gate,
        gate_before_failure,
        "late stale failure cannot block or alter the owner gate"
    );
    assert!(
        app.world().resource::<PlaylistContractSignals>().warnings.is_empty(),
        "late stale failure cannot emit a refresh-failed warning"
    );
}

#[test]
fn playlist_drag_response_accepts_advanced_authority_for_owned_mutation() {
    let mut app = playlist_contract_app();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin::default()));
    crate::router_setup::test_support::settle_navigation(&mut app);
    register_page_fixture(
        &mut app,
        R_PLAYLIST_DETAIL,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")])))
    })
    .expect("navigation resources")
    .expect("route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);
    let mut advanced = move_guard("queue-a");
    advanced.authority_revision += 1;
    let container = app
        .world_mut()
        .spawn(current_sort_with_authority(
            "queue-a",
            Some(PlaylistEditableAuthoritySnapshot { guard: advanced }),
        ))
        .id();
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("sort state")
        .write_gate
        .begin_mutation()
        .expect("mutation starts");
    let pending = PlaylistDropInFlight {
        zone_target: crate::zone_test_support::target("zone-a"),
        playlist_id: "queue-a".to_string(),
        container_id: container,
        route_scope: PlaylistDragRouteScope::DetailRouteQueue,
        authority_guard: move_guard("queue-a"),
        generation,
    };
    bind_playlist_page_owner(&mut app, container, "queue-a");
    drag::apply_playlist_drag_response(app.world_mut(), pending, Ok(queue_edit_outcome("queue-a", Ok(()))));
    app.world_mut().flush();

    let signals = app.world().resource::<PlaylistContractSignals>();
    assert_eq!(signals.refreshes.len(), 1);
    assert_eq!(signals.refreshes[0].mutation_generation, generation);
    assert_eq!(signals.refreshes[0].operation_warning_key, None);
}

#[tokio::test]
async fn playlist_save_dialog_rejects_submit_after_write_gate_closes() {
    for remote in [false, true] {
        let mut app = routed_playlist_app();
        app.init_resource::<PlaylistContractSignals>()
            .add_observer(
                |_: On<save_dialog::DismissSavePlaylistAsMusiclistDialog>,
                 mut signals: ResMut<PlaylistContractSignals>| signals.save_dismisses += 1,
            )
            .add_observer(
                |ev: On<crate::ui::ui_event::WarningEvent>, mut signals: ResMut<PlaylistContractSignals>| {
                    signals.warnings.push(ev.i18n_key.clone())
                },
            )
            .add_observer(
                |_: On<crate::plugin::AsyncTask>, mut signals: ResMut<PlaylistContractSignals>| {
                    signals.async_tasks += 1
                },
            );
        let mut target = crate::zone_test_support::target("zone-a");
        if remote {
            target.host_endpoint_id = "22".repeat(32).parse().unwrap();
            let mut authority = playlist_test_authority_snapshot(2, Some("zone-a"));
            authority.authority = ZoneControlAuthorityState::Active { target: target.clone() };
            app.world_mut()
                .resource_mut::<PlayerStateCache>()
                .apply_control_authority_publication(&lianyin_share::structs::emit::ControlAuthorityChangedMsg {
                    publication_revision: 2,
                    snapshot: authority,
                });
            refresh_current_zone_projection_resource(app.world_mut());
        }
        let queue = lianyin_share::structs::zone_control::ZoneQueueRef {
            target,
            queue_id: "queue-a".into(),
        };
        let version = ZoneQueueReadVersion {
            baseline_revision: 7,
            working_order: None,
        };
        app.insert_resource(PlaylistReadVersionFixture(version.clone()));
        push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        apply_routed_playlist_load(&mut app).await;
        let container = routed_playlist_owner(&app);
        app.world_mut().resource_mut::<PlaylistContractSignals>().async_tasks = 0;
        let open = || OpenSavePlaylistAsMusiclistDialog {
            queue: queue.clone(),
            playlist_name: "Queue A".into(),
            container_id: container,
        };
        app.world_mut().trigger(open());
        app.world_mut().flush();
        let confirm_label = app
            .world()
            .resource::<crate::i18n::I18n>()
            .t("musiclist-save-from-playlist");
        let label_entity = app
            .world_mut()
            .query::<(Entity, &Text)>()
            .iter(app.world())
            .find_map(|(entity, text)| (text.to_string() == confirm_label).then_some(entity))
            .unwrap();
        let confirm = app.world().get::<ChildOf>(label_entity).unwrap().parent();
        let input = app
            .world_mut()
            .query_filtered::<Entity, With<save_dialog::SavePlaylistAsMusiclistNameInput>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<ui_widget::TextInputValue>(input).unwrap().0 = "My draft".into();
        app.world_mut()
            .get_mut::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .begin_mutation()
            .unwrap();
        app.world_mut().trigger(Activate { entity: confirm });
        app.world_mut().flush();
        let signals = app.world().resource::<PlaylistContractSignals>();
        assert_eq!(signals.save_dismisses, 0, "unavailable source retains the draft");
        assert_eq!(signals.warnings, vec!["musiclist-save-failed"]);
        assert_eq!(signals.async_tasks, 0);
        app.world_mut()
            .get_mut::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate = PlaylistWriteGate::default();
        app.world_mut().trigger(Activate { entity: confirm });
        app.world_mut().flush();
        apply_single_captured_playlist_task(&mut app, |invoke| {
            let Ivk::SavePlaylistAsMusiclist(reply, params) = invoke else {
                panic!("save invoke")
            };
            assert_eq!(params.queue, queue);
            assert_eq!(params.expected_version, Some(version.clone()));
            assert_eq!(params.name, "My draft");
            reply
                .send(Err(
                    lianyin_share::structs::zone_control::ZoneAccessError::StaleRevision.into(),
                ))
                .unwrap();
        })
        .await;
        let state = app
            .world()
            .resource::<save_dialog::SavePlaylistAsMusiclistDialogState>();
        assert!(state.open && !state.submitting);
        assert_eq!(
            app.world().get::<ui_widget::TextInputValue>(input).unwrap().0,
            "My draft"
        );
        assert!(app.world().get::<bevy::ui::InteractionDisabled>(confirm).is_none());

        assert_eq!(
            app.world().get::<loading::PlaylistLoadState>(container),
            Some(&loading::PlaylistLoadState::Stale)
        );
        assert_eq!(
            app.world()
                .resource::<PlaylistContractSignals>()
                .warnings
                .last()
                .map(String::as_str),
            Some("musiclist-save-queue-changed")
        );
        assert!(
            app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
            "conflict never resubmits automatically"
        );
        app.world_mut().trigger(Activate { entity: confirm });
        app.world_mut().flush();
        assert!(
            app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
            "wait for canonical refresh before retrying"
        );
        let refreshed_version = ZoneQueueReadVersion {
            baseline_revision: 8,
            working_order: None,
        };
        app.insert_resource(PlaylistReadVersionFixture(refreshed_version.clone()));
        app.update();
        routed_playlist_task_queue(&mut app, "queue-a", 2)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world().get::<QueueWindowState>(container).unwrap().version,
            refreshed_version
        );
        assert!(
            app.world()
                .get::<PlaylistCurrentSort>(container)
                .unwrap()
                .write_gate
                .is_ready()
        );
        assert_eq!(
            app.world().get::<ui_widget::TextInputValue>(input).unwrap().0,
            "My draft",
            "page reload preserves the save overlay draft"
        );
        app.world_mut().trigger(Activate { entity: confirm });
        app.world_mut().flush();
        apply_single_captured_playlist_task(&mut app, |invoke| {
            let Ivk::SavePlaylistAsMusiclist(reply, params) = invoke else {
                panic!("explicit retry save")
            };
            assert_eq!(params.queue, queue);
            assert_eq!(params.expected_version, Some(refreshed_version.clone()));
            assert_eq!(params.name, "My draft");
            reply
                .send(Ok(lianyin_share::structs::invoke::SavePlaylistAsMusiclistReturn {
                    musiclist: lianyin_share::structs::music_list::MusicList {
                        name: params.name,
                        ..Default::default()
                    },
                }))
                .unwrap();
        })
        .await;
        assert!(
            !app.world()
                .resource::<save_dialog::SavePlaylistAsMusiclistDialogState>()
                .open
        );
        app.world_mut().trigger(open());
        app.world_mut().flush();
        let label_entity = app
            .world_mut()
            .query::<(Entity, &Text)>()
            .iter(app.world())
            .find_map(|(entity, text)| (text.to_string() == confirm_label).then_some(entity))
            .unwrap();
        let confirm = app.world().get::<ChildOf>(label_entity).unwrap().parent();
        let input = app
            .world_mut()
            .query_filtered::<Entity, With<save_dialog::SavePlaylistAsMusiclistNameInput>>()
            .single(app.world())
            .unwrap();
        app.world_mut().get_mut::<ui_widget::TextInputValue>(input).unwrap().0 = "Another draft".into();
        app.world_mut().trigger(Activate { entity: confirm });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<CapturedPlaylistTasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let running = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::SavePlaylistAsMusiclist(reply, _) = rx.recv().await.unwrap() else {
            panic!("save invoke")
        };
        app.world_mut()
            .trigger(save_dialog::DismissSavePlaylistAsMusiclistDialog);
        app.world_mut().flush();
        app.world_mut().trigger(open());
        app.world_mut().flush();
        let generation = app
            .world()
            .resource::<save_dialog::SavePlaylistAsMusiclistDialogState>()
            .generation;
        reply
            .send(Ok(lianyin_share::structs::invoke::SavePlaylistAsMusiclistReturn {
                musiclist: lianyin_share::structs::music_list::MusicList {
                    name: "Old save".into(),
                    ..Default::default()
                },
            }))
            .unwrap();
        running.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        let state = app
            .world()
            .resource::<save_dialog::SavePlaylistAsMusiclistDialogState>();
        assert!(state.open && !state.submitting);
        assert_eq!(state.generation, generation);
        assert_eq!(
            app.world().resource::<PlaylistContractSignals>().save_dismisses,
            2,
            "old success must not dismiss the new dialog"
        );
    }
}

#[tokio::test]
async fn playlist_copy_dialog_rejects_submit_after_write_gate_closes() {
    let (mut app, button) = open_queue_copy_with_local_destination().await;
    let owner = routed_playlist_owner(&app);
    let pending = app.world().resource::<CapturedPlaylistTasks>().0.len();
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(owner)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    app.world_mut().trigger(Activate { entity: button });
    app.world_mut().flush();
    assert!(copy_dialog_root(&mut app).is_none());
    assert_eq!(app.world().resource::<CapturedPlaylistTasks>().0.len(), pending);
}

#[test]
fn playlist_delete_success_requires_current_mutation_owner() {
    fn app_at_detail() -> App {
        let mut app = App::new();
        app.add_plugins(TestNavigationPlugin::default());
        register_page_fixture(
            &mut app,
            R_PLAYLISTS,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        register_page_fixture(
            &mut app,
            R_PLAYLIST_DETAIL,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-a")])))
        })
        .expect("navigation resources")
        .unwrap();
        crate::router_setup::test_support::settle_navigation(&mut app);
        app
    }
    let mut stale = app_at_detail();
    let container = stale
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    stale
        .world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", None));
    let generation = stale
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    stale
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .block_mutation(generation);
    apply_playlist_delete_success(stale.world_mut(), "queue-a", container, generation);
    crate::router_setup::test_support::settle_navigation(&mut stale);
    assert_eq!(
        stale
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id
            .as_str(),
        R_PLAYLIST_DETAIL
    );

    let mut owned = app_at_detail();
    let container = owned
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    owned
        .world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", None));
    let generation = owned
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .unwrap()
        .write_gate
        .begin_mutation()
        .unwrap();
    apply_playlist_delete_success(owned.world_mut(), "queue-a", container, generation);
    crate::router_setup::test_support::settle_navigation(&mut owned);
    assert_eq!(
        owned
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id
            .as_str(),
        R_PLAYLISTS
    );
    assert_eq!(owned.world().resource::<PageNavigationState>().depth(), 1);

    let mut pending = app_at_detail();
    let container = pending
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    pending
        .world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", None));
    let generation = pending
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("playlist sort fixture exists")
        .write_gate
        .begin_mutation()
        .expect("delete mutation starts");
    with_page_navigation(pending.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLIST_DETAIL, PageArgs::from([("id", "queue-b")])))
    })
    .expect("navigation resources")
    .expect("user navigation queues");
    apply_playlist_delete_success(pending.world_mut(), "queue-a", container, generation);
    crate::router_setup::test_support::settle_navigation(&mut pending);
    let frame = pending
        .world()
        .resource::<PageNavigationState>()
        .current()
        .expect("pending user navigation commits");
    assert_eq!(frame.route_id.as_str(), R_PLAYLIST_DETAIL);
    assert_eq!(frame.params.raw("id"), Some("queue-b"));
}

#[tokio::test]
async fn playlist_root_delete_success_accepts_emit_before_reply_terminal() {
    run_queue_deletion_playlist_outcome(Default::default(), false).await;
}

#[tokio::test]
async fn queue_deletion_playlist_partial_and_superseded_results_refresh_truthfully() {
    use lianyin_share::structs::invoke::{QueueDeletionOutcome, QueueMutationIssue, QueueMutationIssueKind};
    for superseded in [false, true] {
        run_queue_deletion_playlist_outcome(
            QueueDeletionOutcome {
                issues: vec![QueueMutationIssue {
                    kind: QueueMutationIssueKind::WorkspacePersistence,
                    zone_id: None,
                    reason: "fixture persistence failed".into(),
                }],
                superseded_zones: if superseded { vec!["zone-a".into()] } else { vec![] },
                ..Default::default()
            },
            true,
        )
        .await;
    }
    run_queue_deletion_playlist_outcome(
        QueueDeletionOutcome {
            issues: vec![],
            superseded_zones: vec!["zone-a".into()],
            ..Default::default()
        },
        false,
    )
    .await;
}

async fn run_queue_deletion_playlist_outcome(
    outcome: lianyin_share::structs::invoke::QueueDeletionOutcome,
    warning: bool,
) {
    let mut app = playlist_contract_app();
    app.add_plugins(TestNavigationPlugin::default())
        .init_resource::<CapturedPlaylistTasks>()
        .add_observer(capture_playlist_task)
        .add_observer(on_delete_playlist_event);
    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);
    app.world_mut().insert_resource(hydrated_playlist_projection("queue-a"));
    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", None));
    bind_playlist_page_owner(&mut app, container, "queue-a");
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("delete owner exists")
        .write_gate
        .begin_mutation()
        .expect("delete mutation starts");
    app.world_mut().trigger(DeletePlaylistEvent {
        zone_target: crate::zone_test_support::target("zone-a"),
        remote: None,
        expected_revision: 0,
        playlist_id: "queue-a".to_string(),
        container_id: container,
        generation,
    });
    app.world_mut().flush();

    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
    let mut task = tasks.pop().expect("delete task is captured");
    let run = task.0.take().expect("delete task has a body");
    let (ivk_tx, mut ivk_rx) = mpsc::channel(1);
    let invocation = tokio::spawn(run(InvokeSender { ivk_tx }));
    let Ivk::DeletePlaylist(reply, params) = ivk_rx.recv().await.expect("delete invoke is sent") else {
        panic!("unexpected delete invoke");
    };
    assert_eq!(params.playlist_id, "queue-a");
    app.world_mut()
        .insert_resource(hydrated_playlist_projection_without_queue());
    let mut receipt = workspace_edit_outcome(vec!["queue-a".into()]);
    receipt.issues = outcome.issues;
    receipt.superseded_zones = outcome.superseded_zones;
    reply
        .send(Ok(receipt))
        .expect("reply committed deletion after clear emit");
    let mut cq = invocation
        .await
        .expect("delete task does not panic")
        .expect("delete task returns a command queue");
    cq.apply(app.world_mut());
    app.world_mut().flush();

    assert_eq!(
        app.world().resource::<PlaylistContractSignals>().warnings,
        if warning {
            vec!["playlist-delete-incomplete".to_string()]
        } else {
            vec![]
        }
    );
    assert!(
        app.world().resource::<PageNavigationState>().has_pending(),
        "the expected no-queue terminal still schedules the canonical root rebuild"
    );
    crate::router_setup::test_support::settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .map(|frame| frame.route_id.as_str()),
        Some(R_PLAYLISTS)
    );

    let mut stale_b = playlist_contract_app();
    stale_b.add_plugins(TestNavigationPlugin::default());
    register_page_fixture(
        &mut stale_b,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(stale_b.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut stale_b);
    stale_b
        .world_mut()
        .insert_resource(hydrated_playlist_projection("queue-b"));
    let stale_container = stale_b
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    stale_b
        .world_mut()
        .entity_mut(stale_container)
        .insert(current_sort_with_authority("queue-a", None));
    let stale_generation = stale_b
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(stale_container)
        .expect("stale A owner exists")
        .write_gate
        .begin_mutation()
        .expect("stale A mutation starts");
    apply_playlist_delete_success(stale_b.world_mut(), "queue-a", stale_container, stale_generation);
    assert!(
        !stale_b.world().resource::<PageNavigationState>().has_pending(),
        "an explicit queue B projection still rejects stale queue A success"
    );
}

#[test]
fn playlist_root_delete_success_blocks_unresolved_projection() {
    fn assert_unresolved_projection_blocks(projection: Option<CurrentZonePlaybackProjection>) {
        let mut app = playlist_contract_app();
        app.add_plugins(TestNavigationPlugin::default());
        register_page_fixture(
            &mut app,
            R_PLAYLISTS,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
        })
        .expect("navigation resources")
        .expect("playlist root route queues");
        crate::router_setup::test_support::settle_navigation(&mut app);
        if let Some(projection) = projection {
            app.world_mut().insert_resource(projection);
        }
        let container = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        app.world_mut()
            .entity_mut(container)
            .insert(current_sort_with_authority("queue-a", None));
        let generation = app
            .world_mut()
            .get_mut::<PlaylistCurrentSort>(container)
            .expect("delete owner exists")
            .write_gate
            .begin_mutation()
            .expect("delete mutation starts");

        apply_playlist_delete_success(app.world_mut(), "queue-a", container, generation);
        app.world_mut().flush();

        assert!(
            !app.world().resource::<PageNavigationState>().has_pending(),
            "an unresolved owner cannot navigate or rebuild"
        );
        let mut gate = app
            .world()
            .get::<PlaylistCurrentSort>(container)
            .expect("delete owner remains")
            .write_gate;
        assert!(!gate.is_ready(), "unresolved delete success is fail-closed");
        assert_eq!(gate.begin_mutation(), None, "blocked gate rejects a new mutation");
        assert!(
            gate.for_new_owner().is_ready(),
            "a replacement route owner recovers the blocked delete gate"
        );
        assert_eq!(
            app.world().resource::<PlaylistContractSignals>().warnings,
            vec!["playlist-refresh-failed"],
            "unresolved ownership reports refresh failure, not delete failure"
        );
    }

    assert_unresolved_projection_blocks(None);
    assert_unresolved_projection_blocks(Some(unhydrated_playlist_projection("queue-a")));
}

#[test]
fn playlist_root_delete_success_rejects_unhydrated_explicit_other() {
    let mut app = playlist_contract_app();
    app.add_plugins(TestNavigationPlugin::default());
    register_page_fixture(
        &mut app,
        R_PLAYLISTS,
        |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
    );
    with_page_navigation(app.world_mut(), |navigation| {
        navigation.push(page_location(R_PLAYLISTS, PageArgs::new()))
    })
    .expect("navigation resources")
    .expect("playlist root route queues");
    crate::router_setup::test_support::settle_navigation(&mut app);
    app.world_mut()
        .insert_resource(unhydrated_playlist_projection("queue-b"));
    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    app.world_mut()
        .entity_mut(container)
        .insert(current_sort_with_authority("queue-a", None));
    bind_playlist_page_owner(&mut app, container, "queue-b");
    let generation = app
        .world_mut()
        .get_mut::<PlaylistCurrentSort>(container)
        .expect("stale A owner exists")
        .write_gate
        .begin_mutation()
        .expect("stale A mutation starts");

    apply_playlist_delete_success(app.world_mut(), "queue-a", container, generation);
    app.world_mut().flush();

    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(container)
            .expect("stale A owner remains")
            .write_gate
            .owns_mutation(generation),
        "an explicit B snapshot is stale even before hydration completes"
    );
    assert!(app.world().resource::<PlaylistContractSignals>().warnings.is_empty());
    assert!(!app.world().resource::<PageNavigationState>().has_pending());
}

// Authority/refresh tests inject only business state; their synthetic Drop source
// is the owner entity. Gesture lifecycle regressions use real Start observers.
fn pointer_drag_session(move_state: PlaylistDragSession) -> PlaylistPointerDragSession {
    PlaylistPointerDragSession {
        pointer: PointerId::Mouse,
        button: PointerButton::Primary,
        source: move_state.container_id,
        target: NormalizedRenderTarget::None { width: 1, height: 1 },
        move_state,
    }
}

fn drag_session(
    route_scope: PlaylistDragRouteScope,
    authority_guard: PlaylistMoveAuthorityGuard,
) -> PlaylistDragSession {
    PlaylistDragSession {
        remote: None,
        zone_target: crate::zone_test_support::target("zone-a"),
        playlist_id: authority_guard.queue_id.clone(),
        moved_entry_id: explicit_entry("moved"),
        source_index: 1,
        container_id: Entity::PLACEHOLDER,
        route_scope,
        authority_guard,
        hover_target: None,
        hover_index: None,
        track_count: 0,
    }
}

#[test]
fn playlist_drag_is_disabled_until_first_queue_authority_alignment_finishes() {
    let current = current_sort_with_authority("queue-a", None);

    assert!(capture_playlist_move_authority_guard(&current).is_none());
}

#[test]
fn zone_shared_queue_drag_survives_content_revision_in_same_order_context() {
    let guard = move_guard("queue-a");
    let current = current_sort_with_authority(
        "queue-a",
        Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }),
    );
    let mut next_guard = guard.clone();
    next_guard.authority_revision += 1;
    let next = current_sort_with_authority("queue-a", Some(PlaylistEditableAuthoritySnapshot { guard: next_guard }));

    let session = drag_session(PlaylistDragRouteScope::RootWorkspaceQueue, guard);
    assert!(playlist_drag_session_matches_current_state(
        &session,
        Some(&surface::QueueSurfaceSelection::FollowZoneBrowse),
        Some(&current),
    ));
    assert!(playlist_drag_session_matches_current_state(
        &session,
        Some(&surface::QueueSurfaceSelection::FollowZoneBrowse),
        Some(&next),
    ));
}

#[test]
fn playlist_drag_drop_preflight_rejects_route_or_authority_drift() {
    let guard = move_guard("queue-a");
    let session = drag_session(PlaylistDragRouteScope::RootWorkspaceQueue, guard.clone());
    let mut current = current_sort_with_authority(
        "queue-a",
        Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }),
    );

    assert!(playlist_drag_session_matches_current_state(
        &session,
        Some(&surface::QueueSurfaceSelection::FollowZoneBrowse),
        Some(&current),
    ));
    assert!(!playlist_drag_session_matches_current_state(
        &session,
        None,
        Some(&current),
    ));
    let other_queue = current_sort_with_authority(
        "queue-b",
        Some(PlaylistEditableAuthoritySnapshot {
            guard: move_guard("queue-b"),
        }),
    );
    assert!(!playlist_drag_session_matches_current_state(
        &session,
        Some(&surface::QueueSurfaceSelection::FollowZoneBrowse),
        Some(&other_queue),
    ));
    current.write_gate.begin_mutation().expect("ready gate starts mutation");
    assert!(!playlist_drag_session_matches_current_state(
        &session,
        Some(&surface::QueueSurfaceSelection::FollowZoneBrowse),
        Some(&current),
    ));

    let mut next_guard = guard;
    next_guard.working_order_epoch += 1;
    let drifted = current_sort_with_authority("queue-a", Some(PlaylistEditableAuthoritySnapshot { guard: next_guard }));
    assert!(!playlist_drag_session_matches_current_state(
        &session,
        Some(&surface::QueueSurfaceSelection::FollowZoneBrowse),
        Some(&drifted),
    ));
}

#[tokio::test]
async fn native_queue_filtered_drop_submits_entry_anchor_and_owns_refresh_gate() {
    // T2: real Drop observer and Move Invoke. A filtered last row is an entry
    // anchor, even when its current canonical position happens to be the tail.
    let guard = move_guard("queue-a");
    let (mut app, owner) = mutation_caller_app(Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }));
    app.init_resource::<PlaylistDragState>()
        .add_observer(drag::on_playlist_drag_drop_row);
    bind_playlist_page_owner(&mut app, owner, "queue-a");
    let mut data = MusicListDataSource::from_playlist_tracks(
        "queue-a".into(),
        vec![
            playlist_track("hidden", 10),
            playlist_track("moved", 10),
            playlist_track("anchor", 10),
        ],
        3,
    );
    data.items[0].music.title = "Other".into();
    data.items[1].music.title = "Needle first".into();
    data.items[2].music.title = "Needle last".into();
    let anchor = data.items[2].clone();
    app.world_mut().entity_mut(owner).insert((
        data,
        crate::ui::widget::pooled_music_list::MusicListFilter { query: "needle".into() },
    ));
    let mut session = drag_session(PlaylistDragRouteScope::DetailRouteQueue, guard.clone());
    session.container_id = owner;
    session.source_index = 1;
    session.track_count = 3;
    app.world_mut().resource_mut::<PlaylistDragState>().session = Some(pointer_drag_session(session));
    let row = app
        .world_mut()
        .spawn((
            ChildOf(owner),
            PooledMusicData(anchor),
            PooledListItem { data_index: Some(1) },
        ))
        .id();
    let camera = app.world_mut().spawn_empty().id();
    app.world_mut().trigger(PointerDragDrop {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: row,
        button: PointerButton::Primary,
        dropped: owner,
        hit: HitData::new(camera, 0.0, None, None),
    });
    app.world_mut().flush();
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::MovePlaylistEntry(reply, params) = request else {
            panic!("entry move")
        };
        assert_eq!(params.moved_entry_id, explicit_entry("moved"));
        assert_eq!(params.target, PlaylistMoveTarget::After(explicit_entry("anchor")));
        assert_eq!(params.authority_guard, guard);
        reply
            .send(Ok(queue_edit_outcome(
                "queue-a",
                Err(lianyin_share::structs::zone_control::ZoneEditError::OrderContextChanged),
            )))
            .unwrap();
    })
    .await;
    assert_single_owned_failure_refresh(&app, owner, "playlist-move-failed");
}

#[tokio::test]
async fn zone_shared_queue_drag_refresh_keeps_entry_and_anchor_through_drop() {
    // T2: page data refresh, the production gesture system and the real Drop -> Invoke consumer.
    use bevy::ecs::system::RunSystemOnce;
    let original = move_guard("queue-a");
    let (mut app, owner) = mutation_caller_app(Some(PlaylistEditableAuthoritySnapshot {
        guard: original.clone(),
    }));
    app.init_resource::<PlaylistDragState>()
        .add_observer(drag::on_playlist_drag_drop_row);
    bind_playlist_page_owner(&mut app, owner, "queue-a");
    let mut session = drag_session(PlaylistDragRouteScope::DetailRouteQueue, original.clone());
    session.container_id = owner;
    session.source_index = 0;
    session.hover_target = Some(PlaylistMoveTarget::Before(explicit_entry("anchor")));
    session.hover_index = Some(1);
    session.track_count = 2;
    app.world_mut().resource_mut::<PlaylistDragState>().session = Some(pointer_drag_session(session));

    // Another edit inserts ahead of the dragged item and appends at the tail.
    let data = MusicListDataSource::from_playlist_tracks(
        "queue-a".into(),
        vec![
            playlist_track("inserted", 10),
            playlist_track("moved", 10),
            playlist_track("anchor", 10),
            playlist_track("appended", 10),
        ],
        4,
    );
    let pooled_anchor = data.items[2].clone();
    app.world_mut().entity_mut(owner).insert(data);
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(owner)
        .unwrap()
        .editable_authority
        .as_mut()
        .unwrap()
        .guard
        .authority_revision += 1;
    app.world_mut()
        .run_system_once(drag::cancel_invalid_playlist_drag_session_system)
        .unwrap();
    let gesture = &app
        .world()
        .resource::<PlaylistDragState>()
        .session
        .as_ref()
        .unwrap()
        .move_state;
    assert_eq!(gesture.source_index, 1);
    assert_eq!(gesture.hover_index, Some(2));
    assert_eq!(gesture.track_count, 4);
    assert_eq!(gesture.authority_guard, original, "keep the original request identity");

    // A pooled row can still have its previous visual index when the drop arrives.
    let row = app
        .world_mut()
        .spawn((PooledMusicData(pooled_anchor), PooledListItem { data_index: Some(1) }))
        .id();
    let camera = app.world_mut().spawn_empty().id();
    app.world_mut().trigger(PointerDragDrop {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: row,
        button: PointerButton::Primary,
        dropped: owner,
        hit: HitData::new(camera, 0.0, None, None),
    });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |invoke| match invoke {
        Ivk::MovePlaylistEntry(reply, request) => {
            assert_eq!(request.moved_entry_id, explicit_entry("moved"));
            assert_eq!(request.target, PlaylistMoveTarget::Before(explicit_entry("anchor")));
            assert_eq!(request.authority_guard, original);
            assert_eq!(request.zone_target, crate::zone_test_support::target("zone-a"));
            reply
                .send(Ok(queue_edit_outcome(
                    "queue-a",
                    Err(lianyin_share::structs::zone_control::ZoneEditError::OrderContextChanged),
                )))
                .unwrap();
        }
        _ => panic!("expected one stable-entry move"),
    })
    .await;

    assert_eq!(
        app.world()
            .resource::<PlaylistContractSignals>()
            .refreshes
            .last()
            .unwrap()
            .operation_warning_key,
        Some("playlist-move-failed")
    );

    // Removing the chosen anchor cancels a later gesture instead of retargeting another row.
    app.world_mut().entity_mut(owner).insert(current_sort_with_authority(
        "queue-a",
        Some(PlaylistEditableAuthoritySnapshot {
            guard: original.clone(),
        }),
    ));
    let mut session = drag_session(PlaylistDragRouteScope::DetailRouteQueue, original);
    session.container_id = owner;
    session.hover_target = Some(PlaylistMoveTarget::Before(explicit_entry("anchor")));
    app.world_mut().resource_mut::<PlaylistDragState>().session = Some(pointer_drag_session(session));
    app.world_mut()
        .get_mut::<MusicListDataSource>(owner)
        .unwrap()
        .items
        .retain(|item| item.playlist_track.as_ref().unwrap().entry_id != explicit_entry("anchor"));
    app.world_mut()
        .run_system_once(drag::cancel_invalid_playlist_drag_session_system)
        .unwrap();
    assert!(app.world().resource::<PlaylistDragState>().session.is_none());
}

#[test]
fn playlist_drag_start_uses_owning_gate_and_takes_over_scroll() {
    for route in [R_PLAYLIST_DETAIL, R_PLAYLISTS] {
        // T2: editing the published owner does not require a playing Queue.
        assert_playlist_drag_start_uses_owning_container_write_gate(route);
    }
}

fn assert_playlist_drag_start_uses_owning_container_write_gate(route: &'static str) {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin::default()))
        .add_plugins(ui_widget::ScrollPlugin)
        .init_resource::<bevy::picking::hover::HoverMap>()
        .add_message::<bevy::input::touch::TouchInput>()
        .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
            std::time::Duration::from_millis(16),
        ))
        .init_resource::<PlaylistDragState>()
        .add_observer(drag::on_playlist_drag_handle_start);
    crate::router_setup::test_support::settle_navigation(&mut app);

    {
        register_page_fixture(
            &mut app,
            route,
            |world: &mut World, _parent: Entity, _params: &PageArgs| world.spawn_empty().id(),
        );
        with_page_navigation(app.world_mut(), |navigation| {
            navigation.push(page_location(route, PageArgs::from([("id", "queue-a")])))
        })
        .expect("navigation resources")
        .expect("playlist detail route is queued");
    }
    crate::router_setup::test_support::settle_navigation(&mut app);

    let guard = move_guard("queue-a");
    let other_container = app
        .world_mut()
        .spawn(current_sort_with_authority(
            "queue-a",
            Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }),
        ))
        .id();
    let owning_container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    bind_playlist_page_owner(&mut app, owning_container, "queue-a");
    app.world_mut()
        .entity_mut(owning_container)
        .insert(current_sort_with_authority(
            "queue-a",
            Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }),
        ));
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(owning_container)
        .expect("owning container has sort state")
        .write_gate
        .begin_mutation()
        .expect("owning gate starts mutation");

    let row = app
        .world_mut()
        .spawn((ChildOf(owning_container), PooledListItem { data_index: Some(1) }))
        .id();
    let handle = app
        .world_mut()
        .spawn((
            PooledPlaylistDragHandle {
                playlist_id: Some("queue-a".to_string()),
                entry_id: Some(explicit_entry("moved")),
                data_index: 1,
            },
            ChildOf(row),
        ))
        .id();
    let camera = app.world_mut().spawn_empty().id();
    let drag_start = || PointerDragStart {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: handle,
        button: PointerButton::Primary,
        hit: HitData::new(camera, 0.0, None, None),
    };

    app.world_mut().trigger(drag_start());
    assert!(app.world().resource::<PlaylistDragState>().session.is_none());

    app.world_mut()
        .entity_mut(owning_container)
        .insert(current_sort_with_authority(
            "queue-a",
            Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }),
        ));
    app.world_mut()
        .get_mut::<PlaylistCurrentSort>(other_container)
        .expect("other container has sort state")
        .write_gate
        .begin_mutation()
        .expect("other gate starts mutation");
    app.world_mut().resource_mut::<PlaylistDragState>().session = None;

    let viewport = app
        .world_mut()
        .spawn((
            PlaylistListOwner(owning_container),
            ui_widget::SmoothScroll,
            Node {
                overflow: Overflow::scroll_y(),
                ..default()
            },
            ScrollPosition(Vec2::new(0., 100.)),
            ComputedNode {
                size: Vec2::splat(100.),
                content_size: Vec2::new(100., 1000.),
                inverse_scale_factor: 1.,
                ..default()
            },
        ))
        .id();
    app.world_mut().trigger(ui_widget::Scroll {
        entity: viewport,
        delta: Vec2::new(0., 120.),
        original_delta: Vec2::new(0., 120.),
        source: ui_widget::ScrollSource::Wheel,
        unit: bevy::input::mouse::MouseScrollUnit::Line,
    });
    app.update();
    let at_start = app.world().get::<ScrollPosition>(viewport).unwrap().y;
    assert!(at_start > 100. && at_start < 220.);

    app.world_mut().trigger(drag_start());
    let session = app
        .world()
        .resource::<PlaylistDragState>()
        .session
        .as_ref()
        .expect("owning ready gate starts drag");
    assert_eq!(session.move_state.container_id, owning_container);
    for _ in 0..60 {
        app.update();
    }
    assert_eq!(app.world().get::<ScrollPosition>(viewport).unwrap().y, at_start);
}

#[test]
fn playlist_drag_scope_keeps_workspace_root_and_fixed_detail_distinct() {
    assert_eq!(
        playlist_drag_route_scope(&surface::QueueSurfaceSelection::FollowZoneBrowse, "queue-a"),
        Some(PlaylistDragRouteScope::RootWorkspaceQueue)
    );
    assert_eq!(
        playlist_drag_route_scope(
            &surface::QueueSurfaceSelection::PinnedQueue("queue-b".into()),
            "queue-a"
        ),
        None
    );
    assert_eq!(
        playlist_drag_route_scope(
            &surface::QueueSurfaceSelection::PinnedQueue("queue-a".into()),
            "queue-a"
        ),
        Some(PlaylistDragRouteScope::DetailRouteQueue)
    );
}

#[test]
fn current_playlist_zone_id_prefers_effective_authority_when_projection_absent() {
    let mut world = World::default();
    let mut cache = PlayerStateCache::default();
    cache.apply_current_zone_changed(&zone_info("legacy-zone"));
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-b".to_string()),
        },
        summaries: Vec::new(),
    });
    world.insert_resource(cache);

    assert_eq!(current_playlist_zone_id(&world).as_deref(), Some("zone-b"));
}

#[test]
fn current_playlist_zone_id_is_none_when_authority_is_frozen_without_zone() {
    let mut world = World::default();
    let mut cache = PlayerStateCache::default();
    cache.apply_current_zone_changed(&zone_info("legacy-zone"));
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Frozen { last_target: None },
        summaries: Vec::new(),
    });
    world.insert_resource(cache);

    assert_eq!(current_playlist_zone_id(&world), None);
}

#[test]
fn current_playlist_zone_id_is_none_when_authority_is_frozen_with_last_zone() {
    let mut world = World::default();
    let mut cache = PlayerStateCache::default();
    cache.apply_current_zone_changed(&zone_info("legacy-zone"));
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::zone_test_support::target("zone-b".to_string())),
        },
        summaries: Vec::new(),
    });
    world.insert_resource(cache);

    assert_eq!(current_playlist_zone_id(&world), None);
}

#[test]
fn current_playlist_zone_id_returns_none_when_authority_is_revision_zero() {
    let mut world = World::default();
    let mut cache = PlayerStateCache::default();
    cache.apply_current_zone_changed(&zone_info("legacy-zone"));
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 0,
        authority: ZoneControlAuthorityState::Frozen { last_target: None },
        summaries: Vec::new(),
    });
    world.insert_resource(cache);

    // revision 0 means authority was never established; no zone should be resolved.
    assert_eq!(current_playlist_zone_id(&world), None);
}

#[test]
fn playlist_current_zone_change_follow_boundary_is_root_only() {
    assert!(playlist_route_follows_current_zone_change(R_PLAYLISTS));
    assert!(!playlist_route_follows_current_zone_change(R_PLAYLIST_DETAIL));
}

#[test]
fn playlist_current_zone_change_target_zone_prefers_effective_authority() {
    let mut cache = PlayerStateCache::default();
    cache.apply_current_zone_changed(&zone_info("legacy-zone"));
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-b".to_string()),
        },
        summaries: Vec::new(),
    });

    assert_eq!(
        playlist_current_zone_change_target_zone_id(&cache, "event-zone"),
        Some("zone-b".to_string())
    );
}

#[test]
fn playlist_current_zone_change_target_zone_is_none_when_authority_has_no_zone() {
    let mut cache = PlayerStateCache::default();
    cache.apply_current_zone_changed(&zone_info("legacy-zone"));
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Frozen { last_target: None },
        summaries: Vec::new(),
    });

    assert_eq!(playlist_current_zone_change_target_zone_id(&cache, "event-zone"), None);
}

#[test]
fn playlist_current_zone_change_target_zone_is_none_when_authority_is_frozen_with_last_zone() {
    let mut cache = PlayerStateCache::default();
    cache.apply_current_zone_changed(&zone_info("legacy-zone"));
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Frozen {
            last_target: Some(crate::zone_test_support::target("zone-b".to_string())),
        },
        summaries: Vec::new(),
    });

    assert_eq!(playlist_current_zone_change_target_zone_id(&cache, "event-zone"), None);
}

#[test]
fn copy_to_zone_source_context_matches_page_context() {
    let page_ctx = PlaylistPageSourceContext {
        source_target: crate::zone_test_support::target("zone-a".to_string()),
        queue_id: "queue-a".to_string(),
        authority_revision: 1,
    };

    assert_eq!(
        resolve_copy_to_zone_source_context(Some(&page_ctx)),
        Some(lianyin_share::structs::zone_control::ZoneQueueRef {
            target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".into(),
        }),
    );
}

#[test]
fn playlist_drag_drop_target_resolution_requires_materialized_anchor() {
    let moved = explicit_entry("moved");
    let hover = explicit_entry("hover");
    let first = explicit_entry("first");
    let last = explicit_entry("last");

    assert_eq!(
        resolve_playlist_drop_target(2, 3, &hover, &moved, 5),
        Some(PlaylistMoveTarget::After(hover.clone()))
    );
    assert_eq!(
        resolve_playlist_drop_target(4, 2, &hover, &moved, 6),
        Some(PlaylistMoveTarget::Before(hover))
    );
    assert_eq!(
        resolve_playlist_drop_target(2, 0, &first, &moved, 6),
        Some(PlaylistMoveTarget::Head)
    );
    assert_eq!(
        resolve_playlist_drop_target(1, 5, &last, &moved, 6),
        Some(PlaylistMoveTarget::Tail)
    );
    assert_eq!(resolve_playlist_drop_target(2, 2, &moved, &moved, 6), None);
}

#[test]
fn playlist_drag_indicator_top_matches_target_semantics() {
    let before_top = playlist_drop_indicator_top(2, &PlaylistMoveTarget::Before(explicit_entry("a")), 8);
    let after_top = playlist_drop_indicator_top(2, &PlaylistMoveTarget::After(explicit_entry("a")), 8);
    let head_top = playlist_drop_indicator_top(3, &PlaylistMoveTarget::Head, 8);
    let tail_top = playlist_drop_indicator_top(3, &PlaylistMoveTarget::Tail, 8);

    assert_eq!(head_top, 0.0);
    assert!(before_top > head_top);
    assert!(after_top > before_top);
    assert!(tail_top > after_top);
}

#[test]
fn playlist_drag_indicator_idle_frames_stay_clean_and_real_drag_changes_update() {
    // T1: run the real system against retained UI components; no Router or window
    // is needed to observe the change ticks consumed by Bevy's layout system.
    let mut world = World::new();
    world.insert_resource(Time::<()>::default());
    world.init_resource::<PlaylistDragState>();
    let owner = world.spawn_empty().id();
    let indicator = world
        .spawn((
            PlaylistDragIndicator {
                playlist_id: "queue-a".to_string(),
                container_id: owner,
            },
            Node {
                display: Display::None,
                ..default()
            },
            Visibility::Hidden,
        ))
        .id();
    let mut schedule = Schedule::default();
    schedule.add_systems(drag::update_playlist_drag_visual_feedback_system);
    schedule.run(&mut world);
    world.clear_trackers();
    schedule.run(&mut world);
    assert!(!world.entity(indicator).get_ref::<Node>().unwrap().is_changed());
    assert!(!world.entity(indicator).get_ref::<Visibility>().unwrap().is_changed());

    world.resource_mut::<PlaylistDragState>().session = Some(pointer_drag_session(PlaylistDragSession {
        remote: None,
        zone_target: crate::zone_test_support::target("zone-a"),
        playlist_id: "queue-a".to_string(),
        moved_entry_id: explicit_entry("moved"),
        source_index: 0,
        container_id: owner,
        route_scope: PlaylistDragRouteScope::DetailRouteQueue,
        authority_guard: move_guard("queue-a"),
        hover_target: Some(PlaylistMoveTarget::Tail),
        hover_index: Some(1),
        track_count: 2,
    }));
    schedule.run(&mut world);
    assert_eq!(world.get::<Node>(indicator).unwrap().display, Display::Flex);
    assert_eq!(*world.get::<Visibility>(indicator).unwrap(), Visibility::Inherited);
    assert_ne!(world.get::<Node>(indicator).unwrap().top, Val::Px(0.0));
    world.clear_trackers();
    schedule.run(&mut world);
    assert!(!world.entity(indicator).get_ref::<Node>().unwrap().is_changed());
    assert!(!world.entity(indicator).get_ref::<Visibility>().unwrap().is_changed());

    let mut state = world.resource_mut::<PlaylistDragState>();
    let session = &mut state.session.as_mut().unwrap().move_state;
    session.hover_target = Some(PlaylistMoveTarget::Head);
    session.hover_index = Some(0);
    schedule.run(&mut world);
    assert_eq!(world.get::<Node>(indicator).unwrap().top, Val::Px(0.0));

    world.resource_mut::<PlaylistDragState>().session = None;
    schedule.run(&mut world);
    assert_eq!(world.get::<Node>(indicator).unwrap().display, Display::None);
    assert_eq!(*world.get::<Visibility>(indicator).unwrap(), Visibility::Hidden);
    world.clear_trackers();
    schedule.run(&mut world);
    assert!(!world.entity(indicator).get_ref::<Node>().unwrap().is_changed());
    assert!(!world.entity(indicator).get_ref::<Visibility>().unwrap().is_changed());
}

#[test]
fn playlist_drag_row_shift_matches_insert_direction() {
    assert!(playlist_drag_row_shift_px(3, Some(3), Some(&PlaylistMoveTarget::Before(explicit_entry("a")))) > 0.0);
    assert!(playlist_drag_row_shift_px(3, Some(3), Some(&PlaylistMoveTarget::Head)) > 0.0);
    assert!(playlist_drag_row_shift_px(3, Some(3), Some(&PlaylistMoveTarget::After(explicit_entry("a")))) < 0.0);
    assert!(playlist_drag_row_shift_px(3, Some(3), Some(&PlaylistMoveTarget::Tail)) < 0.0);
    assert_eq!(
        playlist_drag_row_shift_px(2, Some(3), Some(&PlaylistMoveTarget::Tail)),
        0.0
    );
    assert_eq!(
        playlist_drag_row_shift_px(3, None, Some(&PlaylistMoveTarget::Tail)),
        0.0
    );
}

#[test]
fn playlist_drag_edge_auto_scroll_only_activates_inside_hot_zone() {
    assert_eq!(edge_auto_scroll_delta(50.0, 0.0, 400.0, 48.0, 24.0), 0.0);
    assert!(edge_auto_scroll_delta(10.0, 0.0, 400.0, 48.0, 24.0) < 0.0);
    assert!(edge_auto_scroll_delta(390.0, 0.0, 400.0, 48.0, 24.0) > 0.0);
}

#[test]
fn stale_drop_response_is_ignored_after_guard_or_playlist_changes() {
    let guard = move_guard("queue-a");
    let pending = PlaylistDropInFlight {
        zone_target: crate::zone_test_support::target("zone-a"),
        playlist_id: "queue-a".to_string(),
        container_id: Entity::PLACEHOLDER,
        route_scope: PlaylistDragRouteScope::RootWorkspaceQueue,
        authority_guard: guard.clone(),
        generation: 1,
    };
    assert!(playlist_drop_response_matches_pending(
        Some(&pending),
        "queue-a",
        Entity::PLACEHOLDER,
        &PlaylistDragRouteScope::RootWorkspaceQueue,
        &guard
    ));

    let mut stale_guard = guard.clone();
    stale_guard.authority_revision += 1;
    assert!(!playlist_drop_response_matches_pending(
        Some(&pending),
        "queue-a",
        Entity::PLACEHOLDER,
        &PlaylistDragRouteScope::RootWorkspaceQueue,
        &stale_guard
    ));
    assert!(!playlist_drop_response_matches_pending(
        Some(&pending),
        "queue-b",
        Entity::PLACEHOLDER,
        &PlaylistDragRouteScope::RootWorkspaceQueue,
        &guard
    ));
    assert!(!playlist_drop_response_matches_pending(
        Some(&pending),
        "queue-a",
        Entity::from_raw_u32(7).expect("entity"),
        &PlaylistDragRouteScope::RootWorkspaceQueue,
        &guard
    ));
    assert!(!playlist_drop_response_matches_pending(
        Some(&pending),
        "queue-a",
        Entity::PLACEHOLDER,
        &PlaylistDragRouteScope::DetailRouteQueue,
        &guard
    ));
    assert!(!playlist_drop_response_matches_pending(
        None,
        "queue-a",
        Entity::PLACEHOLDER,
        &PlaylistDragRouteScope::RootWorkspaceQueue,
        &guard
    ));
}

#[test]
fn playlist_drag_second_drag_is_blocked_while_first_drop_is_in_flight() {
    let state = PlaylistDragState {
        session: None,
        drop_in_flight: Some(PlaylistDropInFlight {
            zone_target: crate::zone_test_support::target("zone-a"),
            playlist_id: "queue-a".to_string(),
            container_id: Entity::PLACEHOLDER,
            route_scope: PlaylistDragRouteScope::RootWorkspaceQueue,
            authority_guard: move_guard("queue-a"),
            generation: 1,
        }),
    };

    assert!(state.is_busy());
}

#[test]
fn playlist_drag_sort_and_delete_actions_are_blocked_while_drop_is_in_flight() {
    let state = PlaylistDragState {
        session: None,
        drop_in_flight: Some(PlaylistDropInFlight {
            zone_target: crate::zone_test_support::target("zone-a"),
            playlist_id: "queue-a".to_string(),
            container_id: Entity::PLACEHOLDER,
            route_scope: PlaylistDragRouteScope::DetailRouteQueue,
            authority_guard: move_guard("queue-a"),
            generation: 1,
        }),
    };

    assert!(state.is_busy());
}

#[test]
fn shuffle_ready_drag_uses_shuffle_baseline_authority_guard() {
    let mut guard = move_guard("queue-a");
    guard.order_mode = PlaybackOrderMode::Shuffle;
    guard.current_base_kind = WorkingBaseKind::DefaultBaseline;
    guard.shuffle_base_kind = Some(WorkingBaseKind::SortedBaseline);
    let current = current_sort_with_authority(
        "queue-a",
        Some(PlaylistEditableAuthoritySnapshot { guard: guard.clone() }),
    );

    assert_eq!(capture_playlist_move_authority_guard(&current), Some(guard));
}

#[test]
fn remove_playlist_track_from_data_source_updates_counts_without_rebuild() {
    let mut data_source = MusicListDataSource::from_playlist_tracks(
        "playlist-1".to_string(),
        vec![
            PlaylistTrackEntry {
                live_source: None,
                entry_id: explicit_entry("entry-a"),
                sort_order: 0,
                music_id: music_id("song-a"),
                music: MusicMeta {
                    id: music_id("song-a"),
                    duration_ms: 30_000,
                    ..Default::default()
                },
            },
            PlaylistTrackEntry {
                live_source: None,
                entry_id: explicit_entry("entry-b"),
                sort_order: 1,
                music_id: music_id("song-b"),
                music: MusicMeta {
                    id: music_id("song-b"),
                    duration_ms: 45_000,
                    ..Default::default()
                },
            },
        ],
        2,
    );

    let update = remove_playlist_track_from_data_source(&mut data_source, "playlist-1", &explicit_entry("entry-a"))
        .expect("entry should be removed");

    assert_eq!(data_source.items.len(), 1);
    assert_eq!(data_source.total_count, 1);
    assert_eq!(data_source.items[0].music.id, music_id("song-b"));
    assert_eq!(update.removed_index, 0);
    assert_eq!(update.total_count, 1);
}

#[test]
fn remove_playlist_track_from_data_source_ignores_other_playlists() {
    let mut data_source = MusicListDataSource::from_playlist_tracks(
        "playlist-1".to_string(),
        vec![PlaylistTrackEntry {
            live_source: None,
            entry_id: explicit_entry("entry-a"),
            sort_order: 0,
            music_id: music_id("song-a"),
            music: MusicMeta {
                id: music_id("song-a"),
                duration_ms: 30_000,
                ..Default::default()
            },
        }],
        1,
    );

    let update = remove_playlist_track_from_data_source(&mut data_source, "playlist-2", &explicit_entry("entry-a"));

    assert!(update.is_none());
    assert_eq!(data_source.items.len(), 1);
    assert_eq!(data_source.total_count, 1);
}

#[test]
fn cached_playlist_selection_requires_matching_current_zone() {
    let playlists = vec![playlist("queue-a")];
    let cached_state = PlayerState::new()
        .with_zone_id("zone-a".to_string())
        .with_music_list_id("queue-a".to_string())
        .with_play_cursor(PlayCursor::ExplicitEntry {
            entry_id: explicit_entry("queue-a"),
        });

    assert_eq!(
        cached_playlist_selection(&playlists, Some("zone-a"), Some(&cached_state)),
        Some(PlaylistSelection {
            playlist_id: "queue-a".to_string(),
            scroll_to_entry_id: None,
        })
    );
    assert_eq!(
        cached_playlist_selection(&playlists, Some("zone-b"), Some(&cached_state)),
        None
    );
}

#[test]
fn playlists_root_does_not_short_circuit_on_cached_selection() {
    let playlists = vec![playlist("queue-a"), playlist("queue-b")];
    let cached_state = PlayerState::new()
        .with_zone_id("zone-a".to_string())
        .with_music_list_id("queue-a".to_string())
        .with_play_cursor(PlayCursor::ExplicitEntry {
            entry_id: explicit_entry("queue-a"),
        });
    let fresh_state = PlayerState::new()
        .with_zone_id("zone-a".to_string())
        .with_music_list_id("queue-b".to_string())
        .with_play_cursor(PlayCursor::ExplicitEntry {
            entry_id: explicit_entry("queue-b"),
        });

    assert_eq!(
        cached_playlist_selection(&playlists, Some("zone-a"), Some(&cached_state)),
        Some(PlaylistSelection {
            playlist_id: "queue-a".to_string(),
            scroll_to_entry_id: None,
        })
    );
    assert_eq!(
        resolve_root_playlist_selection(&playlists, &fresh_state),
        Some(PlaylistSelection {
            playlist_id: "queue-b".to_string(),
            scroll_to_entry_id: None,
        })
    );
}

#[test]
fn playlists_root_still_respects_detail_route_explicit_id() {
    let guard = PlaylistApplyGuard::detail("queue-a".to_string(), Some("zone-a".to_string()));

    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::PinnedQueue("queue-a".into()),
        None,
        None,
        &guard,
    ));
    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::PinnedQueue("queue-b".into()),
        None,
        None,
        &guard,
    ));
    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::PinnedQueue("queue-a".into()),
        Some("zone-b"),
        None,
        &guard,
    ));
    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::FollowZoneBrowse,
        Some("zone-a"),
        None,
        &guard,
    ));
}

#[test]
fn playlists_detail_fail_closed_guard_rejects_restored_current_zone() {
    let guard = PlaylistApplyGuard::detail_fail_closed("queue-a".to_string());

    assert!(playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::PinnedQueue("queue-a".into()),
        None,
        None,
        &guard,
    ));
    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::PinnedQueue("queue-a".into()),
        Some("zone-b"),
        None,
        &guard,
    ));
}

#[test]
fn playlists_detail_zone_guard_rejects_stale_apply_when_current_zone_is_missing() {
    let guard = PlaylistApplyGuard::detail("queue-a".to_string(), Some("zone-a".to_string()));

    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::PinnedQueue("queue-a".into()),
        None,
        None,
        &guard,
    ));
}

#[test]
fn clear_playlist_root_container_metadata_clears_only_its_owners_content() {
    let mut world = World::default();
    let container_id = world
        .spawn((
            test_playlist_current_sort("queue-a", None),
            MusicListDataSource::from_metas(vec![MusicMeta::default()]),
            PlaylistPageSourceContext {
                queue_id: "queue-a".into(),
                source_target: crate::zone_test_support::target("zone-a"),
                authority_revision: 1,
            },
            AllPlaylistsMeta {
                queues: vec![playlist("queue-a")]
                    .into_iter()
                    .map(|queue| ZoneQueueInfo {
                        id: queue.id,
                        name: queue.name,
                    })
                    .collect(),
                ..Default::default()
            },
        ))
        .id();
    let other = world
        .spawn((
            test_playlist_current_sort("queue-b", None),
            MusicListDataSource::from_metas(vec![MusicMeta::default()]),
            PlaylistPageSourceContext {
                queue_id: "queue-b".into(),
                source_target: crate::zone_test_support::target("zone-a"),
                authority_revision: 1,
            },
            AllPlaylistsMeta {
                queues: vec![playlist("queue-b")]
                    .into_iter()
                    .map(|queue| ZoneQueueInfo {
                        id: queue.id,
                        name: queue.name,
                    })
                    .collect(),
                ..Default::default()
            },
        ))
        .id();

    clear_playlist_root_container_metadata(&mut world, container_id);

    assert!(world.get::<PlaylistCurrentSort>(container_id).is_none());
    assert!(world.get::<MusicListDataSource>(container_id).is_none());
    assert!(world.get::<PlaylistPageSourceContext>(container_id).is_none());
    assert!(world.get::<AllPlaylistsMeta>(container_id).is_none());
    assert_eq!(world.get::<PlaylistCurrentSort>(other).unwrap().playlist_id, "queue-b");
    assert_eq!(world.get::<MusicListDataSource>(other).unwrap().items.len(), 1);
    assert_eq!(
        world.get::<PlaylistPageSourceContext>(other).unwrap().queue_id,
        "queue-b"
    );
    assert_eq!(world.get::<AllPlaylistsMeta>(other).unwrap().queues[0].id, "queue-b");
}

#[test]
fn clear_playlist_root_fail_closed_state_clears_playlist_meta() {
    let mut world = World::default();
    let container_id = world.spawn_empty().id();
    world.entity_mut(container_id).insert(AllPlaylistsMeta {
        queues: vec![playlist("queue-a")]
            .into_iter()
            .map(|queue| ZoneQueueInfo {
                id: queue.id,
                name: queue.name,
            })
            .collect(),
        ..Default::default()
    });

    clear_playlist_root_fail_closed_state(&mut world, container_id);

    assert!(world.get::<AllPlaylistsMeta>(container_id).is_none());
}

#[test]
fn playlists_root_shows_placeholder_when_current_queue_missing() {
    let playlists = vec![playlist("queue-a"), playlist("queue-b")];
    let fresh_state = PlayerState::new()
        .with_zone_id("zone-a".to_string())
        .with_music_list_id("queue-missing".to_string());

    assert_eq!(resolve_root_playlist_selection(&playlists, &fresh_state), None);
}

#[test]
fn playlists_root_prefers_fresh_player_state_over_stale_cache_with_same_zone() {
    let playlists = vec![playlist("queue-a"), playlist("queue-b")];
    let cached_state = PlayerState::new()
        .with_zone_id("zone-a".to_string())
        .with_music_list_id("queue-a".to_string())
        .with_play_cursor(PlayCursor::ExplicitEntry {
            entry_id: explicit_entry("queue-a"),
        });
    let fresh_state = PlayerState::new()
        .with_zone_id("zone-a".to_string())
        .with_music_list_id("queue-b".to_string())
        .with_play_cursor(PlayCursor::ExplicitEntry {
            entry_id: explicit_entry("queue-b"),
        });

    assert!(cached_playlist_selection(&playlists, Some("zone-a"), Some(&cached_state)).is_some());
    assert_eq!(
        resolve_root_playlist_selection(&playlists, &fresh_state),
        Some(PlaylistSelection {
            playlist_id: "queue-b".to_string(),
            scroll_to_entry_id: None,
        })
    );
}

#[test]
fn sort_button_is_disabled_while_browsed_queue_is_shuffled() {
    let mut guard = move_guard("queue-a");
    guard.order_mode = PlaybackOrderMode::Shuffle;
    guard.shuffle_base_kind = Some(WorkingBaseKind::DefaultBaseline);
    let current = current_sort_with_authority("queue-a", Some(PlaylistEditableAuthoritySnapshot { guard }));
    assert!(playlist_sort_button_disabled(&current));
    assert!(!playlist_membership_edit_disabled(&current));
}

#[test]
fn pending_disables_sort_and_membership_edits() {
    let current = PlaylistCurrentSort {
        playlist_id: "queue-a".to_string(),
        sort_field: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
        working_order: Some(QueueWorkingOrderSummary {
            queue_id: "queue-a".to_string(),
            state: WorkingOrderAuthorityState::ShufflePending,
            ..Default::default()
        }),
        editable_authority: None,
        write_gate: PlaylistWriteGate::default(),
    };

    assert!(playlist_sort_button_disabled(&current));
    assert!(playlist_membership_edit_disabled(&current));
}

#[test]
fn playlist_buttons_disable_while_write_gate_closed() {
    let mut world = World::default();
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-a".to_string())
            .with_play_cursor(PlayCursor::ExplicitEntry {
                entry_id: explicit_entry("queue-a"),
            })
            .with_playback_order_mode(PlaybackOrderMode::Sequential)
            .with_active_working_order(QueueWorkingOrderSummary {
                queue_id: "queue-a".to_string(),
                state: WorkingOrderAuthorityState::Ready,
                ..Default::default()
            }),
    );
    world.insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache));

    world.insert_resource(cache);
    let container_id = world
        .spawn(current_sort_with_authority(
            "queue-a",
            Some(PlaylistEditableAuthoritySnapshot {
                guard: move_guard("queue-a"),
            }),
        ))
        .id();
    world.entity_mut(container_id).insert(PlaylistPageSourceContext {
        source_target: crate::zone_test_support::target("zone-a"),
        queue_id: "queue-a".into(),
        authority_revision: 1,
    });
    let locate_button = world.spawn(PlaylistLocateButton { container_id }).id();
    let selector = world.spawn(PlaylistSelectorBtn { container_id }).id();

    let assert_disabled = |world: &World, expected: bool| {
        assert!(world.get::<bevy::ui::InteractionDisabled>(locate_button).is_none());
        assert_eq!(world.get::<bevy::ui::InteractionDisabled>(selector).is_some(), expected);
        let current = world.get::<PlaylistCurrentSort>(container_id).unwrap();
        assert_eq!(playlist_membership_edit_disabled(current), expected);
        assert_eq!(playlist_sort_button_disabled(current), expected);
    };

    sync_playlist_toolbar_buttons(&mut world);
    assert_disabled(&world, false);

    let mutation = world
        .get_mut::<PlaylistCurrentSort>(container_id)
        .expect("playlist container has sort state")
        .write_gate
        .begin_mutation()
        .expect("ready gate starts mutation");
    sync_playlist_toolbar_buttons(&mut world);
    assert_disabled(&world, true);

    world
        .get_mut::<PlaylistCurrentSort>(container_id)
        .expect("playlist container has sort state")
        .write_gate
        .begin_refresh(mutation, None)
        .expect("matching mutation starts refresh");
    sync_playlist_toolbar_buttons(&mut world);
    assert_disabled(&world, true);

    world
        .get_mut::<PlaylistCurrentSort>(container_id)
        .expect("playlist container has sort state")
        .write_gate
        .block_refresh(mutation);
    sync_playlist_toolbar_buttons(&mut world);
    assert_disabled(&world, true);

    let replacement_gate = world
        .get::<PlaylistCurrentSort>(container_id)
        .expect("playlist container has sort state")
        .write_gate
        .for_new_owner();
    let mut replacement = current_sort_with_authority(
        "queue-a",
        Some(PlaylistEditableAuthoritySnapshot {
            guard: move_guard("queue-a"),
        }),
    );
    replacement.write_gate = replacement_gate;
    world.entity_mut(container_id).insert(replacement);
    sync_playlist_toolbar_buttons(&mut world);
    assert_disabled(&world, false);
}

#[test]
fn frame_playlist_toolbar_does_not_require_exclusive_world() {
    // T1: retained toolbar projections must not be an exclusive scheduling barrier.
    use bevy::ecs::system::{IntoSystem, System};
    let mut world = World::new();
    let mut toolbar = IntoSystem::into_system(super::toolbar::sync_playlist_toolbar_buttons_system);
    assert!(!toolbar.initialize(&mut world).is_exclusive());
}

#[test]
fn sync_playlist_toolbar_buttons_updates_existing_button_entities() {
    let mut world = World::default();
    let mut schedule = Schedule::default();
    schedule.add_systems(super::toolbar::sync_playlist_toolbar_buttons_system);
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone-a".to_string()),
        },
        summaries: Vec::new(),
    });
    cache.apply_current_zone_changed(&zone_info("zone-a"));
    cache.apply_player_state_change(
        &PlayerState::new()
            .with_zone_id("zone-a".to_string())
            .with_control_authority_revision(1)
            .with_music_list_id("queue-a".to_string())
            .with_play_cursor(PlayCursor::ExplicitEntry {
                entry_id: explicit_entry("queue-a"),
            })
            .with_playback_order_mode(PlaybackOrderMode::Shuffle)
            .with_active_working_order(QueueWorkingOrderSummary {
                queue_id: "queue-a".to_string(),
                state: WorkingOrderAuthorityState::Ready,
                ..Default::default()
            }),
    );
    let page_context = PlaylistPageSourceContext {
        source_target: crate::zone_test_support::target("zone-a".to_string()),
        queue_id: "queue-a".to_string(),
        authority_revision: 1,
    };
    world.insert_resource(crate::ui::playback_projection::current_zone::project_current_zone_playback(&cache));
    world.insert_resource(cache);

    let container_id = world
        .spawn(PlaylistCurrentSort {
            playlist_id: "queue-a".to_string(),
            sort_field: SortField::SortOrder,
            sort_order: SortOrder::Asc,
            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
            working_order: Some(QueueWorkingOrderSummary {
                queue_id: "queue-a".to_string(),
                state: WorkingOrderAuthorityState::Ready,
                ..Default::default()
            }),
            editable_authority: None,
            write_gate: PlaylistWriteGate::default(),
        })
        .id();
    world.entity_mut(container_id).insert(page_context);
    world.entity_mut(container_id).insert(QueueWindowState {
        version: ZoneQueueReadVersion {
            baseline_revision: 1,
            working_order: None,
        },
        metadata_epoch: uuid::Uuid::from_u128(1),
        metadata_observation_generation: 0,
        metadata_revisions: Default::default(),
    });
    let _locate_button = world.spawn(PlaylistLocateButton { container_id }).id();
    let selector = world.spawn(PlaylistSelectorBtn { container_id }).id();

    schedule.run(&mut world);

    assert!(world.get::<bevy::ui::InteractionDisabled>(selector).is_none());
    let current = world.get::<PlaylistCurrentSort>(container_id).unwrap();
    assert!(playlist_sort_button_disabled(current));
    assert!(!playlist_membership_edit_disabled(current));

    world.entity_mut(container_id).insert(PlaylistCurrentSort {
        playlist_id: "queue-a".to_string(),
        sort_field: SortField::SortOrder,
        sort_order: SortOrder::Asc,
        resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
        working_order: Some(QueueWorkingOrderSummary {
            queue_id: "queue-a".to_string(),
            state: WorkingOrderAuthorityState::ShufflePending,
            ..Default::default()
        }),
        editable_authority: None,
        write_gate: PlaylistWriteGate::default(),
    });

    schedule.run(&mut world);

    assert!(world.get::<bevy::ui::InteractionDisabled>(selector).is_none());
    let current = world.get::<PlaylistCurrentSort>(container_id).unwrap();
    assert!(playlist_sort_button_disabled(current));
    assert!(playlist_membership_edit_disabled(current));
}

#[test]
fn playlists_root_discards_stale_bootstrap_results_after_current_zone_changed() {
    let guard = PlaylistApplyGuard::root(
        Some("zone-b".to_string()),
        Some("zone-a".to_string()),
        Entity::PLACEHOLDER,
        2,
    );

    assert!(playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::FollowZoneBrowse,
        Some("zone-b"),
        Some(2),
        &guard,
    ));
    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::FollowZoneBrowse,
        Some("zone-b"),
        Some(3),
        &guard,
    ));
    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::FollowZoneBrowse,
        Some("zone-c"),
        Some(2),
        &guard,
    ));
}

#[tokio::test]
async fn playlists_root_build_reads_target_directory_and_window() {
    let (tx, mut rx) = mpsc::channel(16);
    let ivk = InvokeSender { ivk_tx: tx };
    let calls = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let recorded_calls = Arc::clone(&calls);

    let responder = tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            match message {
                Ivk::GetZoneQueues(reply, params) => {
                    recorded_calls.lock().expect("calls lock").push("get_zone_queues");
                    reply
                        .send(Ok(lianyin_share::structs::invoke::GetZoneQueuesReturn {
                            directory: lianyin_share::structs::zone_control::ZoneQueues {
                                revision: 0,
                                target: params.target,
                                queues: vec![ZoneQueueInfo {
                                    id: "queue-b".into(),
                                    name: "Queue B".into(),
                                }],
                            },
                            browse_queue_id: Some("queue-b".into()),
                        }))
                        .expect("reply workspace snapshot");
                }
                Ivk::GetPlayerState(reply, params) => {
                    recorded_calls.lock().expect("calls lock").push("get_player_state");
                    reply
                        .send(Ok(PlayerState::new()
                            .with_zone_id(params.zone_id.clone())
                            .with_music_list_id("queue-b".to_string())))
                        .expect("reply player state");
                }
                Ivk::GetZoneQueueWindow(reply, params) => {
                    recorded_calls.lock().unwrap().push("get_zone_queue_window");
                    reply
                        .send(Ok(lianyin_share::structs::zone_control::ZoneQueueWindow {
                            sort_field: SortField::SortOrder,
                            sort_order: SortOrder::Asc,
                            editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                                guard: move_guard(&params.queue_id),
                            }),
                            metadata_revision: 0,
                            metadata_epoch: uuid::Uuid::nil(),
                            target: params.target,
                            queue_id: params.queue_id,
                            version: ZoneQueueReadVersion {
                                baseline_revision: 1,
                                working_order: None,
                            },
                            items: vec![],
                            total: 0,
                            has_more: false,
                            resume_entry_id: None,
                        }))
                        .unwrap();
                }
                Ivk::GetPlaylist(reply, params) => {
                    recorded_calls.lock().expect("calls lock").push("get_playlist");
                    reply
                        .send(Ok(GetPlaylistReturn {
                            music_list: playlist(&params.id),
                            music_ids: vec![],
                        }))
                        .expect("reply playlist");
                }
                Ivk::GetPlaylistTracks(reply, _params) => {
                    recorded_calls.lock().expect("calls lock").push("get_playlist_tracks");
                    reply
                        .send(Ok(GetPlaylistTracksReturn {
                            items: vec![],
                            total: 0,
                            has_more: false,
                            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                            working_order: None,
                            queue_playback_state: None,
                            editable_authority: None,
                        }))
                        .expect("reply playlist tracks");
                }
                Ivk::GetPlaylistTrackIndex(_, _) => {
                    panic!("unexpected track index lookup for root bootstrap without explicit cursor");
                }
                _ => panic!("unexpected invoke during root bootstrap test"),
            }
        }
    });

    let _ = build_playlists_root(
        ivk,
        Entity::PLACEHOLDER,
        "zone-fresh".to_string(),
        Some("zone-stale".to_string()),
        1,
        None,
        playlist_test_authority_identity(1, Some("zone-fresh")),
        Entity::PLACEHOLDER,
        QueueBrowseHints::default(),
    )
    .await
    .expect("root bootstrap command queue");

    responder.await.expect("responder task");

    let calls = calls.lock().expect("calls lock").clone();
    assert_eq!(&calls[..2], &["get_zone_queues", "get_zone_queue_window"]);
    assert_eq!(
        calls.iter().filter(|call| **call == "get_zone_queues").count(),
        1,
        "root selection and selector metadata use the same workspace snapshot"
    );
    assert!(
        !calls.contains(&"get_player_state"),
        "personal browsing does not read host current selection"
    );
}

#[tokio::test]
async fn playlists_root_build_never_requests_current_zone_snapshot() {
    let (tx, mut rx) = mpsc::channel(8);
    let ivk = InvokeSender { ivk_tx: tx };
    let calls = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let recorded_calls = Arc::clone(&calls);

    let responder = tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            match message {
                Ivk::GetZoneQueues(reply, params) => {
                    recorded_calls.lock().expect("calls lock").push("get_zone_queues");
                    reply
                        .send(Ok(lianyin_share::structs::invoke::GetZoneQueuesReturn {
                            directory: lianyin_share::structs::zone_control::ZoneQueues {
                                revision: 0,
                                target: params.target,
                                queues: vec![],
                            },
                            browse_queue_id: None,
                        }))
                        .expect("reply workspace snapshot");
                }
                Ivk::GetPlayerState(reply, params) => {
                    recorded_calls.lock().expect("calls lock").push("get_player_state");
                    reply
                        .send(Ok(PlayerState::new().with_zone_id(params.zone_id.clone())))
                        .expect("reply player state");
                }
                _ => panic!("unexpected invoke during stale root bootstrap test"),
            }
        }
    });

    let _ = build_playlists_root(
        ivk,
        Entity::PLACEHOLDER,
        "zone-auth".to_string(),
        Some("zone-stale".to_string()),
        1,
        None,
        playlist_test_authority_identity(1, Some("zone-auth")),
        Entity::PLACEHOLDER,
        QueueBrowseHints::default(),
    )
    .await
    .expect("root bootstrap command queue");

    responder.await.expect("responder task");

    let calls = calls.lock().expect("calls lock").clone();
    assert!(!calls.iter().any(|call| *call == "get_current_zone_snapshot"));
}

#[tokio::test]
async fn playlists_root_workspace_rebuild_does_not_request_current_zone_snapshot() {
    let (tx, mut rx) = mpsc::channel(8);
    let ivk = InvokeSender { ivk_tx: tx };
    let calls = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let recorded_calls = Arc::clone(&calls);

    let responder = tokio::spawn(async move {
        while let Some(message) = rx.recv().await {
            match message {
                Ivk::GetZoneQueues(reply, params) => {
                    recorded_calls.lock().expect("calls lock").push("get_zone_queues");
                    reply
                        .send(Ok(lianyin_share::structs::invoke::GetZoneQueuesReturn {
                            directory: lianyin_share::structs::zone_control::ZoneQueues {
                                revision: 0,
                                target: params.target,
                                queues: vec![ZoneQueueInfo {
                                    id: "queue-b".into(),
                                    name: "Queue B".into(),
                                }],
                            },
                            browse_queue_id: Some("queue-b".into()),
                        }))
                        .expect("reply workspace snapshot");
                }
                Ivk::GetPlayerState(reply, params) => {
                    recorded_calls.lock().expect("calls lock").push("get_player_state");
                    reply
                        .send(Ok(PlayerState::new()
                            .with_zone_id(params.zone_id.clone())
                            .with_music_list_id("queue-b".to_string())))
                        .expect("reply player state");
                }
                Ivk::GetZoneQueueWindow(reply, params) => {
                    recorded_calls.lock().unwrap().push("get_zone_queue_window");
                    reply
                        .send(Ok(lianyin_share::structs::zone_control::ZoneQueueWindow {
                            sort_field: SortField::SortOrder,
                            sort_order: SortOrder::Asc,
                            editable_authority: Some(PlaylistEditableAuthoritySnapshot {
                                guard: move_guard(&params.queue_id),
                            }),
                            metadata_revision: 0,
                            metadata_epoch: uuid::Uuid::nil(),
                            target: params.target,
                            queue_id: params.queue_id,
                            version: ZoneQueueReadVersion {
                                baseline_revision: 1,
                                working_order: None,
                            },
                            items: vec![],
                            total: 0,
                            has_more: false,
                            resume_entry_id: None,
                        }))
                        .unwrap();
                }
                Ivk::GetPlaylist(reply, params) => {
                    recorded_calls.lock().expect("calls lock").push("get_playlist");
                    reply
                        .send(Ok(GetPlaylistReturn {
                            music_list: playlist(&params.id),
                            music_ids: vec![],
                        }))
                        .expect("reply playlist");
                }
                Ivk::GetPlaylistTracks(reply, _params) => {
                    recorded_calls.lock().expect("calls lock").push("get_playlist_tracks");
                    reply
                        .send(Ok(GetPlaylistTracksReturn {
                            items: vec![],
                            total: 0,
                            has_more: false,
                            resolved_view: ResolvedPlaylistTrackOrderView::QueueWorkingOrder,
                            working_order: None,
                            queue_playback_state: None,
                            editable_authority: None,
                        }))
                        .expect("reply playlist tracks");
                }
                Ivk::GetPlaylistTrackIndex(_, _) => {
                    panic!("unexpected track index lookup for workspace rebuild without explicit cursor");
                }
                _ => panic!("unexpected invoke during workspace rebuild test"),
            }
        }
    });

    let _ = build_playlists_root(
        ivk,
        Entity::PLACEHOLDER,
        "zone-auth".to_string(),
        Some("zone-auth".to_string()),
        1,
        None,
        playlist_test_authority_identity(1, Some("zone-auth")),
        Entity::PLACEHOLDER,
        QueueBrowseHints::default(),
    )
    .await
    .expect("workspace rebuild command queue");

    responder.await.expect("responder task");

    let calls = calls.lock().expect("calls lock").clone();
    assert_eq!(&calls[..2], &["get_zone_queues", "get_zone_queue_window"]);
}

#[test]
fn bootstrap_playlist_selection_rejects_missing_playlist() {
    let playlists = vec![playlist("queue-a")];
    let state = PlayerState::new()
        .with_zone_id("zone-a".to_string())
        .with_music_list_id("queue-b".to_string());

    assert_eq!(bootstrap_playlist_selection(&playlists, &state), None);
}

#[test]
fn playlist_entry_from_state_requires_explicit_entry_cursor() {
    let entry_id = explicit_entry("queue-a");
    let state = PlayerState::new()
        .with_music_list_id("queue-a".to_string())
        .with_play_cursor(PlayCursor::ExplicitEntry {
            entry_id: entry_id.clone(),
        });

    assert_eq!(playlist_entry_from_state(&state, "queue-a"), Some(entry_id));
    assert_eq!(
        playlist_entry_from_state(&PlayerState::new().with_music_list_id("queue-a".to_string()), "queue-a"),
        None
    );
    assert_eq!(playlist_entry_from_state(&state, "queue-b"), None);
}

#[test]
fn root_zone_guard_allows_stale_zone_until_bootstrap_applies() {
    assert!(root_zone_guard_matches(
        Some("zone-old"),
        Some("zone-new"),
        Some("zone-old")
    ));
    assert!(root_zone_guard_matches(None, Some("zone-new"), None));
    assert!(!root_zone_guard_matches(
        Some("zone-other"),
        Some("zone-new"),
        Some("zone-old")
    ));
}

// ─── Task 2: Pinned / Authority-Follow detail route mode ────────────────

/// Pinned playlist detail 不会被 authority 或 queue 变更隐式重定向。
#[test]
fn pinned_playlist_detail_route_is_not_retargeted_by_authority_or_queue_changes() {
    // Pinned detail: explicit playlist_id + zone_id，路由匹配检查不依赖 authority queue。
    let guard = PlaylistApplyGuard::detail("queue-a".to_string(), Some("zone-a".to_string()));

    // 路由为 R_PLAYLIST_DETAIL 且 id 匹配时 guard 才有效
    assert!(!playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::FollowZoneBrowse,
        Some("zone-a"),
        None,
        &guard,
    ));
    // 即使 authority queue 切换为 queue-b，guard 仍然匹配（因为 detail route 不关心 authority queue）
    assert!(playlist_apply_guard_matches_state(
        &surface::QueueSurfaceSelection::PinnedQueue("queue-a".into()),
        Some("zone-a"),
        None,
        &guard,
    ));
}

#[test]
fn queue_add_joins_only_the_active_destination_page_write_gate() {
    use lianyin_share::structs::zone_control::ZoneQueueRef;
    // T2: published page identity distinguishes two retained owners of the same Queue.
    let mut app = playlist_refresh_contract_app();
    let container = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    let mut hidden = current_sort_with_authority("queue-a", None);
    let generation = hidden.write_gate.begin_mutation().unwrap();
    assert!(hidden.write_gate.block_mutation(generation));
    app.world_mut().spawn(hidden);
    app.world_mut().entity_mut(container).insert((
        current_sort_with_authority("queue-a", None),
        PlaylistPageSourceContext {
            source_target: crate::zone_test_support::target("zone-a"),
            queue_id: "queue-a".into(),
            authority_revision: 1,
        },
    ));
    let queue = ZoneQueueRef {
        target: crate::zone_test_support::target("zone-a"),
        queue_id: "queue-a".into(),
    };
    let mut other = queue.clone();
    other.queue_id = "queue-b".into();
    assert!(begin_queue_add_refresh(app.world_mut(), &other).unwrap().is_none());
    other.queue_id = queue.queue_id.clone();
    other.target.zone_id = "zone-other".into();
    assert!(begin_queue_add_refresh(app.world_mut(), &other).unwrap().is_none());
    let request = begin_queue_add_refresh(app.world_mut(), &queue).unwrap().unwrap();
    assert_eq!(request.container_id, container);
    assert_eq!(request.playlist_id, "queue-a");
    assert!(
        begin_queue_add_refresh(app.world_mut(), &queue).is_err(),
        "a second write cannot overtake refresh"
    );
    assert!(
        app.world_mut()
            .get_mut::<PlaylistCurrentSort>(container)
            .unwrap()
            .write_gate
            .begin_refresh(request.mutation_generation, None)
            .is_some()
    );
}

fn queue_management_control(world: &mut World, queue: &str, control: &str) -> Entity {
    let row_name = format!("queue_management_row_{queue}");
    let row = world
        .query::<(Entity, &Name)>()
        .iter(world)
        .find_map(|(entity, name)| (name.as_str() == row_name).then_some(entity))
        .expect("visible queue row");
    world
        .get::<Children>(row)
        .unwrap()
        .iter()
        .find(|entity| world.get::<Name>(*entity).is_some_and(|name| name.as_str() == control))
        .expect("visible queue action")
}

#[tokio::test]
async fn queue_management_rename_retry_and_closed_dialog_committed_move() {
    // T2: the actual controls, Invoke boundary and deferred Dialog lifetime must agree.
    let mut app = routed_playlist_app();
    app.init_resource::<PlaylistContractSignals>().add_observer(
        |event: On<crate::ui::ui_event::WarningEvent>, mut signals: ResMut<PlaylistContractSignals>| {
            signals.warnings.push(event.i18n_key.clone());
        },
    );
    // PointerTraversal reads Option<&Window> even for offscreen child-to-parent
    // bubbling. Its read-only query requires the type to be registered, which
    // WindowPlugin supplies in the real UI; this minimal fixture has no window.
    app.world_mut().register_component::<Window>();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    let owner = routed_playlist_owner(&app);
    let selector = app
        .world_mut()
        .query::<(Entity, &PlaylistSelectorBtn)>()
        .iter(app.world())
        .find_map(|(e, s)| (s.container_id == owner).then_some(e))
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: selector });
    app.world_mut().flush();
    let unchanged_handle = queue_management_control(app.world_mut(), "queue-a", "queue_drag_handle");
    let rename = queue_management_control(app.world_mut(), "queue-b", "queue_rename");
    app.world_mut().trigger(ui_widget::TapActivate { entity: rename });
    app.world_mut().flush();
    let input = app
        .world_mut()
        .query_filtered::<Entity, With<management_dialog::NameInput>>()
        .single(app.world())
        .unwrap();
    app.world_mut().get_mut::<ui_widget::TextInputValue>(input).unwrap().0 = "Evening queue".into();
    app.world_mut().trigger(crate::ui::ui_event::SetLeftPlaylists(vec![
        playlist("queue-a"),
        playlist("queue-b"),
    ]));
    app.update();
    routed_playlist_task_queue_with_workspace(
        &mut app,
        "queue-a",
        "queue-a",
        3,
        None,
        vec![playlist("queue-a"), playlist("queue-b")],
    )
    .await
    .apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world().get::<ui_widget::TextInputValue>(input).unwrap().0,
        "Evening queue"
    );
    let save = queue_management_control(app.world_mut(), "queue-b", "queue_rename_save");
    app.world_mut().trigger(ui_widget::TapActivate { entity: save });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::RenamePlaylist(reply, args) = request else {
            panic!("rename invoke")
        };
        assert_eq!(
            (
                args.zone_target.zone_id.as_str(),
                args.playlist_id.as_str(),
                args.name.as_str()
            ),
            ("zone-a", "queue-b", "Evening queue")
        );
        assert_eq!(args.zone_target, crate::zone_test_support::target("zone-a"));
        assert!(args.remote.is_none());
        assert_eq!(args.expected_name, playlist("queue-b").name.trim());
        reply
            .send(Ok(queue_edit_outcome(
                "queue-b",
                Err(lianyin_share::structs::zone_control::ZoneEditError::NameConflict {
                    current_name: "Changed elsewhere".into(),
                }),
            )))
            .unwrap();
    })
    .await;
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    app.update();
    apply_routed_playlist_load(&mut app).await;
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    assert_eq!(
        app.world().get::<ui_widget::TextInputValue>(input).unwrap().0,
        "Evening queue"
    );
    app.world_mut().trigger(ui_widget::TapActivate { entity: save });
    app.world_mut().flush();
    let renamed = MusicList {
        name: "Evening queue".into(),
        ..playlist("queue-b")
    };
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::RenamePlaylist(reply, args) = request else {
            panic!("retry rename invoke")
        };
        assert_eq!(args.expected_name, "Changed elsewhere");
        assert_eq!(args.name, "Evening queue");
        reply.send(Ok(queue_edit_outcome("queue-b", Ok(())))).unwrap();
    })
    .await;
    app.update();
    routed_playlist_task_queue_with_workspace(
        &mut app,
        "queue-a",
        "queue-a",
        1,
        None,
        vec![playlist("queue-a"), renamed.clone()],
    )
    .await
    .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    let dialog = app
        .world_mut()
        .query_filtered::<Entity, With<PlaylistDropdownPanel>>()
        .single(app.world())
        .unwrap();
    assert_eq!(
        queue_management_control(app.world_mut(), "queue-a", "queue_drag_handle"),
        unchanged_handle,
        "renaming another queue and refreshing page metadata must preserve this row"
    );
    let source = queue_management_control(app.world_mut(), "queue-b", "queue_drag_handle");
    let target_handle = queue_management_control(app.world_mut(), "queue-a", "queue_drag_handle");
    let target = app.world().get::<ChildOf>(target_handle).unwrap().parent();
    // Real picking hits the handle SVG and destination label, not their owners.
    let picked_source = app
        .world()
        .get::<Children>(source)
        .unwrap()
        .iter()
        .find(|entity| app.world().get::<bevy_resvg::prelude::UiSvg>(*entity).is_some())
        .unwrap();
    let select = app
        .world()
        .get::<Children>(target)
        .unwrap()
        .iter()
        .find(|entity| {
            app.world()
                .get::<management_dialog::QueueSelectButton>(*entity)
                .is_some()
        })
        .unwrap();
    let picked_target = app
        .world()
        .get::<Children>(select)
        .unwrap()
        .iter()
        .find(|entity| app.world().get::<Text>(*entity).is_some())
        .unwrap();
    let camera = app.world_mut().spawn_empty().id();
    app.world_mut().trigger(PointerDragStart {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: picked_source,
        button: PointerButton::Primary,
        hit: HitData::new(camera, 0.0, None, None),
    });
    app.world_mut().flush();
    app.world_mut().get_mut::<AllPlaylistsMeta>(owner).unwrap().revision = 7;
    app.update();
    app.world_mut().trigger(bevy::picking::events::PointerDragEnter {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: picked_target,
        button: PointerButton::Primary,
        dragged: picked_source,
        hit: HitData::new(camera, 0.0, None, None),
    });
    app.world_mut().flush();
    assert_eq!(
        app.world().get::<ui_widget::ThemeBorderColor>(target).unwrap().0,
        tokens::ACCENT,
        "child-origin drag must highlight the actual destination row"
    );
    app.world_mut().trigger(PointerDragDrop {
        pointer: Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        ),
        entity: picked_target,
        button: PointerButton::Primary,
        dropped: picked_source,
        hit: HitData::new(camera, 0.0, None, None),
    });
    app.world_mut().flush();
    app.world_mut()
        .trigger(bevy::ui_widgets::RequestClose { source: dialog });
    app.world_mut().flush();
    assert_eq!(app.world().get::<Visibility>(dialog), Some(&Visibility::Hidden));
    app.update();
    app.update();
    assert!(app.world().get_entity(dialog).is_err());
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::MoveZoneWorkspaceQueue(reply, args) = request else {
            panic!("move invoke survives dialog close")
        };
        assert_eq!(args.playlist_id, "queue-b");
        assert_eq!(args.before_queue_id.as_deref(), Some("queue-a"));
        assert_eq!(args.zone_target, crate::zone_test_support::target("zone-a"));
        assert_eq!(args.expected_revision, 0);
        reply.send(Ok(workspace_edit_outcome(vec![]))).unwrap();
    })
    .await;
    assert_eq!(
        app.world()
            .get::<AllPlaylistsMeta>(owner)
            .unwrap()
            .queues
            .iter()
            .map(|q| q.id.as_str())
            .collect::<Vec<_>>(),
        vec!["queue-a", "queue-b"],
        "a receipt does not replace the canonical directory"
    );
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    app.update();
    routed_playlist_task_queue_with_workspace(
        &mut app,
        "queue-a",
        "queue-a",
        1,
        None,
        vec![renamed, playlist("queue-a")],
    )
    .await
    .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    assert!(
        app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(owner).unwrap().playlist_id,
        "queue-a"
    );
    // A different member deletes B while its draft is open; A's page remains.
    // The surviving controls must stay usable without closing the dialog.
    let selector = app
        .world_mut()
        .query::<(Entity, &PlaylistSelectorBtn)>()
        .iter(app.world())
        .find_map(|(entity, button)| (button.container_id == owner).then_some(entity))
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: selector });
    app.world_mut().flush();
    let dialog = app
        .world_mut()
        .query_filtered::<Entity, With<PlaylistDropdownPanel>>()
        .single(app.world())
        .unwrap();
    let rename = queue_management_control(app.world_mut(), "queue-b", "queue_rename");
    app.world_mut().trigger(ui_widget::TapActivate { entity: rename });
    app.world_mut().flush();
    let removed_input = app
        .world_mut()
        .query_filtered::<Entity, With<management_dialog::NameInput>>()
        .single(app.world())
        .unwrap();
    app.world_mut()
        .get_mut::<ui_widget::TextInputValue>(removed_input)
        .unwrap()
        .0 = "Deleted draft".into();
    app.world_mut()
        .trigger(crate::ui::ui_event::SetLeftPlaylists(vec![playlist("queue-a")]));
    app.update();
    routed_playlist_task_queue_with_workspace(&mut app, "queue-a", "queue-a", 1, None, vec![playlist("queue-a")])
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    assert!(app.world().get_entity(dialog).is_ok());
    assert!(app.world().get_entity(removed_input).is_err());
    let rename = queue_management_control(app.world_mut(), "queue-a", "queue_rename");
    app.world_mut().trigger(ui_widget::TapActivate { entity: rename });
    app.world_mut().flush();
    let input = app
        .world_mut()
        .query_filtered::<Entity, With<management_dialog::NameInput>>()
        .single(app.world())
        .expect("deleting the draft's Queue must release editing for surviving rows");
    app.world_mut().get_mut::<ui_widget::TextInputValue>(input).unwrap().0 = "Surviving queue".into();
    let save = queue_management_control(app.world_mut(), "queue-a", "queue_rename_save");
    app.world_mut().trigger(ui_widget::TapActivate { entity: save });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::RenamePlaylist(reply, args) = request else {
            panic!("rename surviving Queue")
        };
        assert_eq!(args.playlist_id, "queue-a");
        assert_eq!(args.name, "Surviving queue");
        assert_eq!(args.expected_name, playlist("queue-a").name.trim());
        reply.send(Ok(queue_edit_outcome("queue-a", Ok(())))).unwrap();
    })
    .await;
    assert!(
        app.world()
            .resource::<PlaylistContractSignals>()
            .warnings
            .iter()
            .any(|key| key == "playlist-rename-target-removed")
    );
}

#[tokio::test]
async fn queue_management_delete_selected_retains_dialog_and_other_row() {
    // T2: deletion changes the route owner; the actual overlay must survive
    // that handoff while retaining the remaining row and its controls.
    let mut app = routed_playlist_app();
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    apply_routed_playlist_load(&mut app).await;
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_player_state_change(
            &PlayerState::new()
                .with_zone_id("zone-a".into())
                .with_control_authority_revision(1)
                .with_music_list_id("queue-a".into())
                .with_playback_state(lianyin_share::structs::player_state::PlaybackState::Playing),
        );
    let owner = routed_playlist_owner(&app);
    let selector = app
        .world_mut()
        .query::<(Entity, &PlaylistSelectorBtn)>()
        .iter(app.world())
        .find_map(|(entity, button)| (button.container_id == owner).then_some(entity))
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: selector });
    app.world_mut().flush();
    let dialog = app
        .world_mut()
        .query_filtered::<Entity, With<PlaylistDropdownPanel>>()
        .single(app.world())
        .unwrap();
    let retained = queue_management_control(app.world_mut(), "queue-b", "queue_drag_handle");
    for id in ["queue-a", "queue-b"] {
        let button = queue_management_control(app.world_mut(), id, "queue_remove");
        app.world_mut().trigger(ui_widget::TapActivate { entity: button });
        app.world_mut().flush();
        if id == "queue-a" {
            assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
            let confirm = app
                .world_mut()
                .query::<(Entity, &Name)>()
                .iter(app.world())
                .find_map(|(entity, name)| (name.as_str() == "queue_remove_confirm").then_some(entity))
                .expect("only removing the playing queue interrupts playback");
            app.world_mut().trigger(ui_widget::TapActivate { entity: confirm });
            app.world_mut().flush();
        }
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<CapturedPlaylistTasks>().0);
        assert_eq!(tasks.len(), 1);
        let mut task = tasks.pop().unwrap();
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let running = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::DeletePlaylist(reply, args) = rx.recv().await.unwrap() else {
            panic!("delete queue")
        };
        assert_eq!(args.playlist_id, id);
        assert_eq!(args.zone_target, crate::zone_test_support::target("zone-a"));
        assert_eq!(args.expected_revision, 0);
        reply.send(Ok(workspace_edit_outcome(vec![id.into()]))).unwrap();
        running.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        crate::router_setup::test_support::settle_navigation(&mut app);
        assert!(app.world().get_entity(dialog).is_ok());
        assert_ne!(app.world().get::<Visibility>(dialog), Some(&Visibility::Hidden));
        if id == "queue-a" {
            routed_playlist_task_queue_with_workspace(
                &mut app,
                "queue-b",
                "queue-b",
                1,
                None,
                vec![playlist("queue-b")],
            )
            .await
            .apply(app.world_mut());
            app.world_mut().flush();
            app.update();
            assert_eq!(
                queue_management_control(app.world_mut(), "queue-b", "queue_drag_handle"),
                retained
            );
        } else {
            routed_playlist_task_queue_with_workspace(&mut app, "", "", 0, None, vec![])
                .await
                .apply(app.world_mut());
            app.world_mut().flush();
            app.update();
            let empty_owner = routed_playlist_owner(&app);
            let directory = app.world().get::<AllPlaylistsMeta>(empty_owner).unwrap();
            assert!(directory.queues.is_empty());
            assert_eq!(directory.target, Some(crate::zone_test_support::target("zone-a")));
            assert!(app.world().get::<PlaylistCurrentSort>(empty_owner).is_none());
        }
    }
    app.world_mut()
        .trigger(bevy::ui_widgets::RequestClose { source: dialog });
    app.world_mut().flush();
    assert_eq!(app.world().get::<Visibility>(dialog), Some(&Visibility::Hidden));
}

#[derive(Resource)]
struct PlaylistMemoryFixture(lianyin_share::structs::player_state::QueuePlaybackState);

#[tokio::test]
async fn queue_open_and_reentry_focus_its_own_memory_without_playback_or_refetch() {
    // T2: typed track response -> real page owner -> layout-ready virtual-list request,
    // then Router retention/reentry. A workspace-only memory fixture cannot satisfy this.
    for route in [R_PLAYLISTS, R_PLAYLIST_DETAIL] {
        let mut app = configure_routed_playlist_app(crate::router_setup::test_support::normal_ui_layout_app());
        app.world_mut()
            .resource_mut::<PlayerStateCache>()
            .apply_player_state_change(
                &PlayerState::new()
                    .with_zone_id("zone-a".into())
                    .with_control_authority_revision(1)
                    .with_music_list_id("queue-b".into()),
            );
        refresh_current_zone_projection_resource(app.world_mut());
        app.finish();
        app.cleanup();
        #[derive(Resource, Default)]
        struct Focused(Vec<f32>);
        app.init_resource::<Focused>().add_observer(
            |event: On<ui_widget::ScrollToOffset>, mut seen: ResMut<Focused>| {
                seen.0.push(event.offset.y);
            },
        );
        let remembered = playlist_track("retained-song-25", 1000).entry_id;
        app.insert_resource(PlaylistMemoryFixture(
            lianyin_share::structs::player_state::QueuePlaybackState {
                queue_id: "queue-a".into(),
                current_entry_id: Some(playlist_track("removed", 1000).entry_id),
                last_entry_id: Some(remembered.clone()),
                ..default()
            },
        ));
        push_page_fixture(app.world_mut(), route, PageArgs::from([("id", "queue-a")]));
        crate::router_setup::test_support::settle_navigation(&mut app);
        let workspace = if route == R_PLAYLIST_DETAIL {
            "queue-b"
        } else {
            "queue-a"
        };
        routed_playlist_task_queue_with_targets(&mut app, workspace, "queue-b", 40, None)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        for _ in 0..5 {
            app.update();
        }
        let owner = routed_playlist_owner(&app);
        assert_eq!(
            app.world().get::<MusicListDataSource>(owner).unwrap().remembered_entry,
            Some(remembered.clone())
        );
        let body = app
            .world_mut()
            .query::<(Entity, &PlaylistListOwner, &ScrollPosition)>()
            .iter(app.world())
            .find(|(_, page, _)| page.0 == owner)
            .map(|(entity, _, _)| entity)
            .unwrap();
        let list = app.world().get::<PooledList>(body).unwrap();
        let expected_top = calculate_item_top(25, list.item_height, list.gap);
        assert_eq!(app.world().resource::<Focused>().0, vec![expected_top]);
        let before_position = app.world().get::<ScrollPosition>(body).unwrap().y;
        let before =
            serde_json::to_value(app.world().resource::<PlayerStateCache>().effective_current_state()).unwrap();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        crate::router_setup::test_support::settle_navigation(&mut app);
        assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        crate::router_setup::test_support::settle_navigation(&mut app);
        for _ in 0..5 {
            app.update();
        }
        assert_eq!(
            app.world().resource::<Focused>().0,
            vec![expected_top],
            "Back restores history without another automatic focus"
        );
        assert_eq!(app.world().get::<ScrollPosition>(body).unwrap().y, before_position);
        assert_eq!(
            app.world().get::<MusicListDataSource>(owner).unwrap().remembered_entry,
            Some(remembered)
        );
        assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
        assert_eq!(
            serde_json::to_value(app.world().resource::<PlayerStateCache>().effective_current_state()).unwrap(),
            before
        );
    }
}

// T2: post-implementation regression through the existing routed page, selector,
// pooled row observer and generated Invokes. Replies replace only backend IO.
#[tokio::test]
async fn zone_shared_queue_page_browses_and_selects_exact_entry_without_host_aliasing() {
    use bevy::ui_widgets::Activate;
    use lianyin_share::structs::{
        invoke::PlaybackReceipt,
        player_state::{PlaybackState, ZoneSyncSnapshot},
        zone_control::{
            ZoneCapabilities, ZoneClientMembership, ZoneCommand, ZoneCommandDomain, ZoneCommandReceipt,
            ZoneInputSession, ZoneOperationId, ZoneSharedSnapshot,
        },
    };
    let mut app = routed_playlist_app();
    app.init_resource::<ResLibraryDetailContext>()
        .add_observer(on_playlist_sort_selected)
        .add_observer(crate::ui::widget::pooled_music_list::on_music_item_click)
        .add_observer(crate::ui::widget::pooled_music_list::on_music_item_remove_requested)
        .add_plugins(crate::ui::widget::music_item_menu::MusicItemMenuPlugin);
    push_page_fixture(app.world_mut(), R_PLAYLISTS, PageArgs::new());
    crate::router_setup::test_support::settle_navigation(&mut app);
    let owner = routed_playlist_owner(&app);
    let mut late_local = routed_playlist_task_queue(&mut app, "queue-a", 2).await;
    let local = crate::zone_test_support::target("zone-a");
    assert_eq!(
        app.world().resource::<PlayerStateCache>().effective_current_target(),
        Some(&local)
    );
    let remote = ZoneTarget {
        zone_id: local.zone_id.clone(),
        host_endpoint_id: "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap(),
    };
    let authority = ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(local.host_endpoint_id),
        control_authority_revision: 2,
        authority: ZoneControlAuthorityState::Active { target: remote.clone() },
        summaries: vec![],
    };
    let epoch = uuid::Uuid::from_u128(73);
    let membership = uuid::Uuid::from_u128(74);
    {
        let mut cache = app.world_mut().resource_mut::<PlayerStateCache>();
        cache.apply_control_authority_publication(&lianyin_share::structs::emit::ControlAuthorityChangedMsg {
            publication_revision: 2,
            snapshot: authority.clone(),
        });
        cache.begin_shared_observation(&remote, 1);
        assert!(cache.apply_shared_snapshot(
            1,
            &ZoneSharedSnapshot {
                workspace: lianyin_share::structs::zone_control::ZoneQueues {
                    target: remote.clone(),
                    revision: 0,
                    queues: vec![
                        ZoneQueueInfo {
                            id: "queue-a".into(),
                            name: "queue-a".into()
                        },
                        ZoneQueueInfo {
                            id: "queue-b".into(),
                            name: "queue-b".into()
                        }
                    ]
                },
                queue_metadata: None,
                target: remote.clone(),
                host_runtime_epoch: epoch,
                output_levels: Default::default(),
                output_device_names: Default::default(),
                snapshot_revision: 1,
                input_id: 1,
                playback_intent: PlaybackState::Paused,
                name: "Remote room".into(),
                player: PlayerState::new().with_zone_id(remote.zone_id.clone()),
                sync: ZoneSyncSnapshot {
                    zone_id: remote.zone_id.clone(),
                    ..Default::default()
                },
                devices: vec![],
                members: vec![ZoneClientMembership {
                    endpoint_id: local.host_endpoint_id,
                    relationship_epoch: 1,
                    membership_id: membership,
                    capabilities: ZoneCapabilities::ALL,
                }],
                overlay: None,
                caller_capabilities: ZoneCapabilities::ALL,
                queues: vec![],
                cleanup: vec![],
            }
        ));
    }
    refresh_current_zone_projection_resource(app.world_mut());
    app.world_mut().trigger(ControlAuthorityChanged {
        publication_revision: 2,
        snapshot: authority,
    });
    app.world_mut().flush();
    app.update();
    routed_playlist_task_queue(&mut app, "queue-b", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    late_local.apply(app.world_mut());
    app.world_mut().flush();
    let source = app.world().get::<PlaylistPageSourceContext>(owner).unwrap();
    assert_eq!(source.source_target, remote);
    assert_eq!(
        source.queue_id, "queue-b",
        "late same-ID local page cannot overwrite remote browsing"
    );
    // Sorting belongs to the browsed Queue, even when the host has no playing Queue.
    let panel = open_more_menu(&mut app, owner);
    let sort_button = app.world().get::<Children>(panel).unwrap()[0];
    assert!(
        app.world().get::<bevy::ui::InteractionDisabled>(sort_button).is_none(),
        "a shared Queue editor can sort the browsed Queue"
    );
    app.world_mut().trigger(ui_widget::TapActivate { entity: sort_button });
    app.world_mut().flush();
    assert!(app.world().contains_resource::<PlaylistSortDialogOwner>());
    app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: PAGE_TAG,
    });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::ReorderPlaylist(reply, request) = request else {
            panic!("shared field sorting uses the existing reorder Invoke")
        };
        assert_eq!(request.playlist_id, "queue-b");
        assert_eq!(request.sort_field, SortField::Title);
        assert_eq!(request.zone_target, remote);
        assert_eq!(
            request.expected_version,
            ZoneQueueReadVersion {
                baseline_revision: 1,
                working_order: None
            }
        );
        assert_eq!(request.remote.unwrap().membership_id, membership);
        assert_eq!(request.remote.unwrap().host_runtime_epoch, epoch);
        let mut outcome = queue_edit_outcome("queue-b", Ok(()));
        outcome.receipt.queue.target = remote.clone();
        reply.send(Ok(outcome)).unwrap();
    })
    .await;
    app.update();
    app.insert_resource(PlaylistSortFixture(SortField::Title, SortOrder::Asc));
    routed_playlist_task_queue(&mut app, "queue-b", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world().get::<PlaylistCurrentSort>(owner).unwrap().sort_field,
        SortField::Title
    );
    app.world_mut().remove_resource::<PlaylistSortFixture>();
    assert!(
        app.world()
            .resource::<PlayerStateCache>()
            .observed_snapshot(&remote)
            .unwrap()
            .player
            .music_list_id
            .is_none(),
        "sorting must not select a playback Queue"
    );
    let selector = app
        .world_mut()
        .query::<(Entity, &PlaylistSelectorBtn)>()
        .iter(app.world())
        .find(|(_, selector)| selector.container_id == owner)
        .map(|(entity, _)| entity)
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: selector });
    app.world_mut().flush();
    let rename = queue_management_control(app.world_mut(), "queue-a", "queue_rename");
    assert!(app.world().get::<Name>(rename).is_some());
    let remove = queue_management_control(app.world_mut(), "queue-a", "queue_remove");
    assert!(app.world().get::<Name>(remove).is_some());
    let _ = queue_management_control(app.world_mut(), "queue-a", "queue_drag_handle");
    let mut publication = app
        .world()
        .resource::<PlayerStateCache>()
        .observed_snapshot(&remote)
        .unwrap()
        .clone();
    publication.snapshot_revision += 1;
    publication.workspace.queues[0].name = "Published queue name".into();
    app.world_mut()
        .resource_mut::<PlayerStateCache>()
        .apply_shared_snapshot(1, &publication);
    app.update();
    assert_eq!(
        queue_management_control(app.world_mut(), "queue-a", "queue_rename"),
        rename
    );
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0 == "Published queue name")
    );
    assert!(
        app.world().resource::<CapturedPlaylistTasks>().0.is_empty(),
        "directory-only names do not reload entries"
    );
    let remove_others = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find_map(|(entity, name)| (name.as_str() == "queue_remove_others").then_some(entity))
        .unwrap();
    app.world_mut()
        .trigger(ui_widget::TapActivate { entity: remove_others });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::DeleteOtherZoneQueues(reply, args) = request else {
            panic!("remote workspace deletion")
        };
        assert_eq!(args.zone_target, remote);
        assert_eq!(args.remote.unwrap().membership_id, membership);
        assert_eq!(args.expected_revision, 0);
        assert_eq!(args.keep_playlist_id, "queue-b");
        let mut outcome = workspace_edit_outcome(vec![]);
        outcome.receipt.target = remote.clone();
        outcome.receipt.result = Err(lianyin_share::structs::zone_control::ZoneEditError::OrderContextChanged);
        reply.send(Ok(outcome)).unwrap();
    })
    .await;
    app.update();
    routed_playlist_task_queue_with_workspace(
        &mut app,
        "queue-b",
        "queue-b",
        2,
        None,
        vec![
            MusicList {
                name: "Published queue name".into(),
                ..playlist("queue-a")
            },
            playlist("queue-b"),
        ],
    )
    .await
    .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    assert_eq!(
        app.world().get::<AllPlaylistsMeta>(owner).unwrap().queues.len(),
        2,
        "semantic rejection must not remove queues optimistically"
    );
    let choice = playlist_selector_option_entities(app.world_mut())
        .into_iter()
        .find(|entity| {
            app.world()
                .get::<selector::SelectionButtonBinding>(*entity)
                .is_some_and(|binding| binding.meta_id == "queue-a")
        })
        .expect("directory exposes both Queues");
    app.world_mut().trigger(ui_widget::TapActivate { entity: choice });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::SetZoneBrowseQueue(reply, params) = request else {
            panic!("personal browse Invoke")
        };
        assert_eq!(params.target, remote);
        assert_eq!(params.queue_id, "queue-a");
        reply.send(Ok(())).unwrap();
    })
    .await;
    app.update();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    let item = app.world().get::<MusicListDataSource>(owner).unwrap().items[1].clone();
    let entry_id = item.playlist_track.as_ref().unwrap().entry_id.clone();
    let row = app
        .world_mut()
        .spawn((
            ChildOf(owner),
            crate::ui::widget::pooled_music_list::PooledMusicData(item),
        ))
        .id();
    app.world_mut().trigger(ui_widget::TapActivate { entity: row });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::Sequenced { request, .. } = request else {
            panic!("entry control retains original input ordering")
        };
        let Ivk::ControlZonePlayback(reply, params) = *request else {
            panic!("existing entry control")
        };
        assert_eq!(params.target, remote);
        let remote_authority = params.remote.unwrap();
        assert_eq!(remote_authority.host_runtime_epoch, epoch);
        assert_eq!(remote_authority.membership_id, membership);
        assert_eq!(
            params.command,
            ZoneCommand::SelectEntry {
                queue_id: "queue-a".into(),
                entry_id
            }
        );
        reply
            .send(Ok(PlaybackReceipt::Accepted {
                source_sharing: None,
                target: remote.clone(),
                receipt: ZoneCommandReceipt {
                    operation_id: ZoneOperationId {
                        session: ZoneInputSession {
                            host_runtime_epoch: epoch,
                            session_id: uuid::Uuid::from_u128(75),
                            membership_id: membership,
                        },
                        domain: ZoneCommandDomain::Transport,
                        sequence: 1,
                    },
                    input_id: 2,
                },
            }))
            .unwrap();
    })
    .await;
    assert_eq!(
        app.world()
            .get::<PlaylistPageSourceContext>(owner)
            .unwrap()
            .source_target,
        remote
    );
    assert_eq!(
        app.world().resource::<PlayerStateCache>().effective_current_target(),
        Some(&remote)
    );
    let guard = capture_playlist_move_authority_guard(app.world().get::<PlaylistCurrentSort>(owner).unwrap())
        .expect("remote window carries real editable authority");
    assert_eq!(guard, move_guard("queue-a"));
    trigger_playlist_drag_drop(&mut app, owner, guard.clone());
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::MovePlaylistEntry(reply, args) = request else {
            panic!("remote stable-entry move")
        };
        assert_eq!(args.zone_target, remote);
        assert_eq!(args.remote.unwrap().host_runtime_epoch, epoch);
        assert_eq!(args.remote.unwrap().membership_id, membership);
        assert_eq!(args.authority_guard, guard);
        let mut outcome = queue_edit_outcome(
            "queue-a",
            Err(lianyin_share::structs::zone_control::ZoneEditError::OrderContextChanged),
        );
        outcome.receipt.queue.target = remote.clone();
        reply.send(Ok(outcome)).unwrap();
    })
    .await;
    assert!(app.world().resource::<PlaylistDragState>().drop_in_flight.is_none());
    app.update();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    use crate::ui::widget::music_item_menu::{
        MusicItemMenuButton, MusicItemMenuTarget, MusicItemRemoveTarget, RemoveMusicItemAction,
        RemoveMusicItemRequested,
    };
    let item = app.world().get::<MusicListDataSource>(owner).unwrap().items[0].clone();
    let entry = item.playlist_track.as_ref().unwrap().entry_id.clone();
    // A menu opened for another host must not follow a same-named current Zone.
    app.world_mut().trigger(RemoveMusicItemRequested(MusicItemMenuTarget {
        music_id: item.music.id.clone(),
        remove: Some(MusicItemRemoveTarget::Queue {
            container: Some(owner),
            queue: lianyin_share::structs::zone_control::ZoneQueueRef {
                target: local,
                queue_id: "queue-a".into(),
            },
            entry_id: entry.clone(),
        }),
        can_add_to_musiclist: false,
    }));
    app.world_mut().flush();
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    let row = app
        .world_mut()
        .spawn((
            ChildOf(owner),
            crate::ui::widget::pooled_music_list::PooledMusicData(item),
        ))
        .id();
    let button = app.world_mut().spawn((MusicItemMenuButton, ChildOf(row))).id();
    app.world_mut().trigger(Activate { entity: button });
    app.world_mut().flush();
    let remove = app
        .world_mut()
        .query_filtered::<Entity, With<RemoveMusicItemAction>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(Activate { entity: remove });
    app.world_mut().flush();
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::RemovePlaylistTrack(reply, args) = request else {
            panic!("remote entry removal")
        };
        assert_eq!(args.zone_target, remote);
        assert_eq!(args.remote.unwrap().host_runtime_epoch, epoch);
        assert_eq!(args.remote.unwrap().membership_id, membership);
        assert_eq!(args.entry_id, entry);
        let mut outcome = queue_edit_outcome(
            "queue-a",
            Err(lianyin_share::structs::zone_control::ZoneEditError::OrderContextChanged),
        );
        outcome.receipt.queue.target = remote.clone();
        reply.send(Ok(outcome)).unwrap();
    })
    .await;
    assert_eq!(
        app.world().get::<MusicListDataSource>(owner).unwrap().items.len(),
        2,
        "a delivered semantic rejection must not remove the row"
    );
}

fn queue_edit_outcome(
    queue_id: &str,
    result: Result<(), lianyin_share::structs::zone_control::ZoneEditError>,
) -> lianyin_share::structs::zone_control::ZoneQueueEditOutcome {
    use lianyin_share::structs::zone_control::*;
    ZoneQueueEditOutcome {
        source_sharing: None,
        receipt: ZoneQueueEditReceipt {
            queue: ZoneQueueRef {
                target: crate::zone_test_support::target("zone-a"),
                queue_id: queue_id.into(),
            },
            operation_id: ZoneEditOperationId {
                session: ZoneInputSession {
                    host_runtime_epoch: uuid::Uuid::from_u128(1),
                    session_id: uuid::Uuid::from_u128(2),
                    membership_id: uuid::Uuid::from_u128(3),
                },
                sequence: 1,
            },
            result: result.map(|()| ZoneQueueEditCommit {
                inserted_entries: Vec::new(),
                version: Some(ZoneQueueReadVersion {
                    baseline_revision: 2,
                    working_order: None,
                }),
                changed: true,
            }),
        },
        issues: Vec::new(),
        superseded_zones: Vec::new(),
    }
}

mod open_playing;
mod refresh_ux;

// T2 fixture: production page ownership, drag observers and captured external IO.
fn playlist_pointer_gesture_app() -> (App, Entity, Vec<Entity>, Vec<Entity>) {
    let guard = move_guard("queue-a");
    let (mut app, owner) = mutation_caller_app(Some(PlaylistEditableAuthoritySnapshot { guard }));
    bind_playlist_page_owner(&mut app, owner, "queue-a");
    app.init_resource::<PlaylistDragState>()
        .init_resource::<UiScale>()
        .add_observer(drag::on_playlist_drag_handle_start)
        .add_observer(drag::on_playlist_drag_over_row)
        .add_observer(drag::on_playlist_drag_drop_row)
        .add_observer(drag::on_playlist_drag_handle_end)
        .add_observer(drag::on_playlist_drag_cancel);
    let items = app.world().get::<MusicListDataSource>(owner).unwrap().items.clone();
    let mut rows = Vec::new();
    let mut handles = Vec::new();
    for (index, item) in items.into_iter().enumerate() {
        let entry = item.playlist_track.as_ref().unwrap().entry_id.clone();
        let row = app
            .world_mut()
            .spawn((
                ChildOf(owner),
                PooledMusicData(item),
                PooledListItem {
                    data_index: Some(index),
                },
            ))
            .id();
        let handle = app
            .world_mut()
            .spawn((
                ChildOf(row),
                PooledPlaylistDragHandle {
                    playlist_id: Some("queue-a".into()),
                    entry_id: Some(entry),
                    data_index: index,
                },
            ))
            .id();
        rows.push(row);
        handles.push(handle);
    }
    (app, owner, rows, handles)
}

// T2: actual gesture observers -> real MovePlaylistEntry Invoke; only IO is captured.
#[tokio::test]
async fn playlist_cancelled_drag_cannot_consume_the_next_entry_gesture() {
    use bevy::picking::events::{PointerCancel, PointerDragEnd, PointerDragOver};
    let (mut app, owner, rows, handles) = playlist_pointer_gesture_app();
    let pointer = || {
        Pointer::new(
            PointerId::Mouse,
            Location {
                target: NormalizedRenderTarget::None { width: 1, height: 1 },
                position: Vec2::ZERO,
            },
        )
    };
    let hit = || HitData::new(owner, 0., None, None);
    let start = |entity| PointerDragStart {
        entity,
        pointer: pointer(),
        hit: hit(),
        button: PointerButton::Primary,
    };
    app.world_mut().trigger(start(handles[0]));
    app.world_mut().flush();
    assert!(app.world().resource::<PlaylistDragState>().is_busy());
    let mut foreign_pointer = pointer();
    foreign_pointer.id = PointerId::Touch(9);
    app.world_mut().trigger(PointerCancel {
        entity: owner,
        pointer: foreign_pointer,
        hit: hit(),
    });
    assert!(app.world().resource::<PlaylistDragState>().session.is_some());
    // Cancel can target whatever is hovered; pointer identity owns cancellation.
    app.world_mut().trigger(PointerCancel {
        entity: owner,
        pointer: pointer(),
        hit: hit(),
    });
    app.world_mut().flush();
    assert!(!app.world().resource::<PlaylistDragState>().is_busy());
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    app.world_mut().trigger(start(handles[1]));
    app.world_mut().flush();
    let mut other_pointer = pointer();
    other_pointer.id = PointerId::Touch(9);
    let mut other_surface = pointer();
    other_surface.target = NormalizedRenderTarget::None { width: 2, height: 2 };
    for (foreign_pointer, button) in [
        (other_pointer, PointerButton::Primary),
        (pointer(), PointerButton::Secondary),
        (other_surface, PointerButton::Primary),
    ] {
        app.world_mut().trigger(PointerDragOver {
            entity: rows[0],
            pointer: foreign_pointer.clone(),
            hit: hit(),
            button,
            dragged: handles[1],
        });
        app.world_mut().trigger(PointerDragDrop {
            entity: rows[0],
            pointer: foreign_pointer.clone(),
            hit: hit(),
            button,
            dropped: handles[1],
        });
        app.world_mut().trigger(PointerDragEnd {
            entity: handles[1],
            pointer: foreign_pointer,
            button,
            distance: Vec2::splat(30.),
        });
        app.world_mut().flush();
        let state = app.world().resource::<PlaylistDragState>();
        assert!(state.session.as_ref().unwrap().move_state.hover_target.is_none());
        assert!(state.drop_in_flight.is_none());
        assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    }
    app.world_mut().trigger(PointerDragOver {
        entity: rows[0],
        pointer: pointer(),
        hit: hit(),
        button: PointerButton::Primary,
        dragged: rows[0],
    });
    assert!(
        app.world()
            .resource::<PlaylistDragState>()
            .session
            .as_ref()
            .unwrap()
            .move_state
            .hover_target
            .is_none(),
        "old source Over cannot change B's insertion target"
    );
    app.world_mut().trigger(PointerDragDrop {
        entity: rows[1],
        pointer: pointer(),
        hit: hit(),
        button: PointerButton::Primary,
        dropped: rows[0],
    });
    app.world_mut().trigger(PointerDragEnd {
        entity: handles[0],
        pointer: pointer(),
        button: PointerButton::Primary,
        distance: Vec2::splat(30.),
    });
    app.world_mut().flush();
    assert!(
        app.world().resource::<PlaylistDragState>().session.is_some(),
        "old source cannot consume B"
    );
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
    app.world_mut().trigger(PointerDragDrop {
        entity: rows[0],
        pointer: pointer(),
        hit: hit(),
        button: PointerButton::Primary,
        dropped: handles[1],
    });
    app.world_mut().flush();
    assert!(app.world().resource::<PlaylistDragState>().session.is_none());
    assert!(app.world().resource::<PlaylistDragState>().drop_in_flight.is_some());
    app.world_mut().trigger(PointerCancel {
        entity: owner,
        pointer: pointer(),
        hit: hit(),
    });
    assert!(
        app.world().resource::<PlaylistDragState>().drop_in_flight.is_some(),
        "submitted move keeps its owner"
    );
    apply_single_captured_playlist_task(&mut app, |request| {
        let Ivk::MovePlaylistEntry(reply, params) = request else {
            panic!("entry move")
        };
        assert_eq!(params.moved_entry_id, explicit_entry("anchor"));
        assert_eq!(params.target, PlaylistMoveTarget::Head);
        reply
            .send(Ok(queue_edit_outcome(
                "queue-a",
                Err(lianyin_share::structs::zone_control::ZoneEditError::OrderContextChanged),
            )))
            .unwrap();
    })
    .await;
}

#[test]
fn playlist_drag_empty_hover_termination_clears_the_unsubmitted_session() {
    // T2: real Start and existing invalidation system, with the state picking
    // leaves after a release/cancel with no hovered entity to receive the event.
    use bevy::ecs::system::RunSystemOnce;
    let (mut app, owner, _, handles) = playlist_pointer_gesture_app();
    let location = Location {
        target: NormalizedRenderTarget::None { width: 1, height: 1 },
        position: Vec2::ZERO,
    };
    let hit = HitData::new(owner, 0., None, None);
    app.world_mut().trigger(PointerDragStart {
        entity: handles[0],
        pointer: Pointer::new(PointerId::Mouse, location.clone()),
        hit: hit.clone(),
        button: PointerButton::Primary,
    });
    app.world_mut().flush();
    assert!(app.world().resource::<PlaylistDragState>().session.is_some());
    app.init_resource::<PointerState>();
    // Pressing stores the original hit, which can be a handle below the bound row.
    app.world_mut()
        .resource_mut::<PointerState>()
        .get_mut(PointerId::Mouse, PointerButton::Primary)
        .pressing
        .insert(
            handles[0],
            (location.clone(), bevy::platform::time::Instant::now(), hit.clone()),
        );
    app.world_mut()
        .run_system_once(drag::cancel_invalid_playlist_drag_session_system)
        .unwrap();
    assert!(app.world().resource::<PlaylistDragState>().session.is_some());
    // Another pointer can remain held when this one terminates without a hover.
    let mut state = app.world_mut().resource_mut::<PointerState>();
    state
        .get_mut(PointerId::Touch(9), PointerButton::Primary)
        .pressing
        .insert(handles[0], (location, bevy::platform::time::Instant::now(), hit));
    state.get_mut(PointerId::Mouse, PointerButton::Primary).clear();
    app.world_mut()
        .run_system_once(drag::cancel_invalid_playlist_drag_session_system)
        .unwrap();
    assert!(!app.world().resource::<PlaylistDragState>().is_busy());
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}
