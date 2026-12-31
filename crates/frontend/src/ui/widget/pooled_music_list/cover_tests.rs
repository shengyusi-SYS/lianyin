use super::*;
use crate::invoke_sender::InvokeSender;

fn context(runtime: &tokio::runtime::Runtime) -> ResourceClientCtx {
    let (ivk_tx, _) = tokio::sync::mpsc::channel(16);
    let (_, emt_rx) = tokio::sync::mpsc::unbounded_channel();
    ResourceClientCtx {
        invoke_sender: InvokeSender { ivk_tx },
        emt_rx,
        rt: runtime.handle().clone(),
    }
}

// T2: real row construction, image measurement, UI layout and the registered cover
// systems run through App::update. A pre-sized/preloaded row cannot cover bootstrap.
#[test]
fn first_frame_cover_slot_starts_loading_and_keeps_its_size_when_the_image_arrives() {
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut app = crate::router_setup::test_support::normal_ui_layout_app();
    app.insert_resource(context(&runtime))
        .insert_resource(crate::i18n::build_i18n("en"))
        .init_resource::<CurrentPlayingTrack>()
        .add_message::<RequestRedraw>()
        .add_plugins(PooledMusicListPlugin);
    let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(crate::plugin::svg_icon::ResSvgIcons { icons: icons.clone() });
    // The deliberately invalid disk key stops the real worker before any user-cache
    // lookup. Only disk decoding is substituted below; task start/target stay real.
    let source = MusicListDataSource::from_metas(vec![
        MusicMeta {
            cover_hash: "fixture invalid disk key".into(),
            ..default()
        },
        MusicMeta::default(),
    ]);
    let rows: Vec<_> = source
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| create_pooled_music_item(index, item, 12.0, &icons))
        .collect();
    app.world_mut().spawn((
        Node {
            width: Val::Px(800.0),
            height: Val::Px(600.0),
            ..default()
        },
        source,
        Children::spawn(SpawnIter(rows.into_iter())),
    ));
    app.finish();
    app.cleanup();
    app.update();

    let covers: Vec<_> = app
        .world_mut()
        .query::<(Entity, &PooledMusicCover, &ComputedNode)>()
        .iter(app.world())
        .map(|(entity, cover, node)| (entity, cover.cover_hash.clone(), node.size()))
        .collect();
    assert_eq!(covers.len(), 2);
    for (_, _, size) in &covers {
        assert_eq!(
            *size,
            Vec2::splat(44.0),
            "unloaded and missing covers must reserve the row's cover slot"
        );
    }
    let cover = covers.iter().find(|(_, hash, _)| !hash.is_empty()).unwrap().0;
    assert!(app.world().resource::<CoverLoadChannel>().loading.contains(&cover));
    // Run the real shared completion stage without consuming this control's
    // delivery queue yet. The invalid key completes before any user-cache read.
    let deadline = Instant::now() + Duration::from_secs(1);
    let result = loop {
        app.world_mut().run_schedule(First);
        if let Ok(result) = app.world().resource::<CoverLoadChannel>().receiver.try_recv() {
            break result;
        }
        assert!(
            Instant::now() < deadline,
            "first-frame cover request must complete without a rebind"
        );
        std::thread::yield_now();
    };
    assert_eq!(result.entity, cover);
    assert!(result.image.is_none());
    // Substitute only decoded image bytes; keep the actual requested target/hash.
    let image = crate::ui::widget::cover_images::LoadedCover::add(
        Image::default(),
        &mut app.world_mut().resource_mut::<Assets<Image>>(),
    );
    app.world()
        .resource::<CoverLoadChannel>()
        .sender
        .try_send(CoverLoadResult {
            image: Some(image),
            ..result
        })
        .unwrap();
    app.update();

    assert_eq!(
        app.world().get::<PooledMusicCover>(cover).unwrap().load,
        CoverLoad::Settled
    );
    assert_ne!(app.world().get::<ImageNode>(cover).unwrap().image, Handle::default());
    assert_eq!(
        app.world().get::<ComputedNode>(cover).unwrap().size(),
        Vec2::splat(44.0)
    );
}

// T2: exercise scheduled result delivery across the real per-frame budget boundary.
#[test]
fn cover_result_budget_defers_the_next_image_instead_of_dropping_it() {
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut app = App::new();
    app.insert_resource(context(&runtime))
        .init_resource::<Assets<Image>>()
        .init_resource::<CoverLoadChannel>()
        .add_message::<RequestRedraw>()
        .add_systems(Update, handle_cover_load_results);
    let covers: Vec<_> = (0..11)
        .map(|_| {
            let entity = app
                .world_mut()
                .spawn((
                    ImageNode::default(),
                    PooledMusicCover {
                        music_id: MusicId::new(),
                        cover_hash: "same-cover".into(),
                        load: CoverLoad::Local,
                        retired: None,
                    },
                ))
                .id();
            let image = crate::ui::widget::cover_images::LoadedCover::add(
                Image::default(),
                &mut app.world_mut().resource_mut::<Assets<Image>>(),
            );
            let mut channel = app.world_mut().resource_mut::<CoverLoadChannel>();
            channel.loading.insert(entity);
            channel
                .sender
                .try_send(CoverLoadResult {
                    entity,
                    request_id: 0,
                    cover_hash: "same-cover".into(),
                    image: Some(image),
                })
                .unwrap();
            entity
        })
        .collect();

    app.update();
    assert_eq!(
        covers
            .iter()
            .filter(|entity| app.world().get::<PooledMusicCover>(**entity).unwrap().load == CoverLoad::Settled)
            .count(),
        10
    );
    app.update();
    for entity in covers {
        assert_eq!(
            app.world().get::<PooledMusicCover>(entity).unwrap().load,
            CoverLoad::Settled
        );
        assert_ne!(app.world().get::<ImageNode>(entity).unwrap().image, Handle::default());
    }
    assert!(app.world().resource::<CoverLoadChannel>().loading.is_empty());
}

// T1: the real result consumer rejects retired row identities and despawned
// targets, then accepts the current hash without changing the per-frame budget.
#[test]
fn stale_cover_result_cannot_replace_a_rebound_row() {
    use bevy::ecs::system::RunSystemOnce;
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut world = World::new();
    world.insert_resource(context(&runtime));
    world.init_resource::<Assets<Image>>();
    world.init_resource::<CoverLoadChannel>();
    world.init_resource::<Messages<RequestRedraw>>();
    let entity = world
        .spawn((
            ImageNode::default(),
            PooledMusicCover {
                music_id: MusicId::new(),
                cover_hash: "new-cover".into(),
                load: CoverLoad::Local,
                retired: None,
            },
        ))
        .id();
    let removed = world.spawn_empty().id();
    world.despawn(removed);
    let initial = world.get::<ImageNode>(entity).unwrap().image.clone();
    let image =
        crate::ui::widget::cover_images::LoadedCover::add(Image::default(), &mut world.resource_mut::<Assets<Image>>());
    for (target, hash) in [(entity, "old-cover"), (removed, "new-cover")] {
        world
            .resource::<CoverLoadChannel>()
            .sender
            .send(CoverLoadResult {
                entity: target,
                request_id: 1,
                cover_hash: hash.into(),
                image: Some(image.clone()),
            })
            .unwrap();
    }
    world.run_system_once(handle_cover_load_results).unwrap();
    assert_eq!(world.get::<ImageNode>(entity).unwrap().image, initial);
    assert_eq!(world.get::<PooledMusicCover>(entity).unwrap().load, CoverLoad::Local);
    world
        .resource::<CoverLoadChannel>()
        .sender
        .send(CoverLoadResult {
            entity,
            request_id: 2,
            cover_hash: "new-cover".into(),
            image: Some(image.clone()),
        })
        .unwrap();
    world.run_system_once(handle_cover_load_results).unwrap();
    assert_eq!(world.get::<ImageNode>(entity).unwrap().image, image.image);
    assert_eq!(world.get::<PooledMusicCover>(entity).unwrap().load, CoverLoad::Settled);
}

// T1: the production metadata observer must leave equal/unrelated owners clean,
// while a real change still reaches the matching source and visible row.
#[test]
fn metadata_notifications_only_dirty_changed_sources_and_rows() {
    let mut world = World::new();
    world.add_observer(on_music_metadata_updated);
    let meta = MusicMeta {
        id: MusicId::new(),
        title: "Original".into(),
        ..default()
    };
    let owner = world.spawn(MusicListDataSource::from_metas(vec![meta.clone()])).id();
    let unrelated = world
        .spawn(MusicListDataSource::from_metas(vec![MusicMeta {
            id: MusicId::new(),
            ..default()
        }]))
        .id();
    let row = world
        .spawn((
            ChildOf(owner),
            PooledMusicData(MusicListItem {
                music: meta.clone(),
                ..default()
            }),
            PooledListItem { data_index: Some(0) },
        ))
        .id();
    world.clear_trackers();

    world.trigger(MusicMetadataUpdated(vec![meta.clone()].into()));
    world.flush();
    assert!(
        !world
            .entity(owner)
            .get_ref::<MusicListDataSource>()
            .unwrap()
            .is_changed()
    );
    assert!(
        !world
            .entity(unrelated)
            .get_ref::<MusicListDataSource>()
            .unwrap()
            .is_changed()
    );
    assert!(world.get::<NeedRebind>(row).is_none());

    let updated = MusicMeta {
        title: "Updated".into(),
        ..meta
    };
    world.trigger(MusicMetadataUpdated(vec![updated.clone()].into()));
    world.flush();
    assert_eq!(world.get::<MusicListDataSource>(owner).unwrap().items[0].music, updated);
    assert!(
        !world
            .entity(unrelated)
            .get_ref::<MusicListDataSource>()
            .unwrap()
            .is_changed()
    );
    assert_eq!(world.get::<NeedRebind>(row).unwrap().target_index, 0);
}

// T1: carry the actual metadata observer through the next projection update.
// Content changes must not release every visible slot's interaction; changes
// to order or filter membership still invalidate the pooled index mapping.
#[test]
fn metadata_projection_preserves_other_slots_but_invalidates_changed_order_and_filter() {
    let mut world = World::new();
    world.add_observer(on_music_metadata_updated);
    let first = MusicMeta {
        id: MusicId::new(),
        title: "First".into(),
        ..default()
    };
    let second = MusicMeta {
        id: MusicId::new(),
        title: "Second".into(),
        ..default()
    };
    let owner = world
        .spawn((
            MusicListDataSource::from_metas(vec![first.clone(), second.clone()]),
            MusicListFilter::default(),
            ui_widget::PooledList {
                total_count: 2,
                item_height: 64.0,
                gap: 12.0,
                buffer_count: 2,
            },
            ScrollPosition::default(),
        ))
        .id();
    let rows: Vec<_> = [first.clone(), second]
        .into_iter()
        .enumerate()
        .map(|(index, music)| {
            world
                .spawn((
                    ChildOf(owner),
                    PooledMusicData(MusicListItem { music, ..default() }),
                    PooledListItem {
                        data_index: Some(index),
                    },
                ))
                .id()
        })
        .collect();
    let mut schedule = Schedule::default();
    schedule.add_systems(sync_music_list_projection);
    schedule.run(&mut world);
    world.entity_mut(owner).remove::<ui_widget::PooledListInvalidated>();

    let same_source = world.get::<MusicListDataSource>(owner).unwrap().clone();
    world.clear_trackers();
    replace_music_list_source(&mut world, owner, same_source);
    assert!(
        !world
            .entity(owner)
            .get_ref::<MusicListDataSource>()
            .unwrap()
            .is_changed()
    );
    assert!(
        !world
            .entity(owner)
            .get_ref::<ui_widget::PooledList>()
            .unwrap()
            .is_changed()
    );
    assert!(world.get::<ui_widget::PooledListInvalidated>(owner).is_none());

    world.trigger(MusicMetadataUpdated(
        vec![MusicMeta {
            title: "Updated".into(),
            ..first
        }]
        .into(),
    ));
    world.flush();
    schedule.run(&mut world);
    assert!(world.get::<NeedRebind>(rows[0]).is_some());
    assert!(world.get::<NeedRebind>(rows[1]).is_none());
    assert!(
        world.get::<ui_widget::PooledListInvalidated>(owner).is_none(),
        "one metadata change must not invalidate every pooled row"
    );

    world.get_mut::<MusicListDataSource>(owner).unwrap().items.swap(0, 1);
    schedule.run(&mut world);
    assert!(
        world.get::<ui_widget::PooledListInvalidated>(owner).is_some(),
        "same-length reordering must rebind the index mapping"
    );
    world.entity_mut(owner).remove::<ui_widget::PooledListInvalidated>();
    world.get_mut::<MusicListFilter>(owner).unwrap().query = "E".into();
    schedule.run(&mut world);
    assert!(
        world.get::<ui_widget::PooledListInvalidated>(owner).is_none(),
        "a filter matching every song keeps the same display order"
    );
    world.get_mut::<MusicListFilter>(owner).unwrap().query = "Updated".into();
    schedule.run(&mut world);
    assert!(world.get::<ui_widget::PooledListInvalidated>(owner).is_some());
    assert_eq!(
        world.get::<MusicListProjection>(owner).unwrap().visible_index(1),
        Some(0)
    );
}

#[derive(Resource, Default)]
struct Tasks(Vec<AsyncTask>);

fn capture_cover_tasks(world: &mut World) {
    world.init_resource::<Tasks>();
    world.add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
        tasks.0.push(AsyncTask(event.0.take()));
    });
}

// T2: no disk completion comes back for unknown hashes. Drive the real producer
// through the batch boundary and inspect the typed requests and redraw demand.
#[tokio::test]
async fn local_cover_demand_batches_visible_tracks_and_stops_after_the_tail() {
    use bevy::ecs::system::RunSystemOnce;
    use lianyin_share::structs::invoke::Ivk;

    let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(8);
    let (_, emt_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut world = World::new();
    world.insert_resource(ResourceClientCtx {
        invoke_sender: InvokeSender { ivk_tx },
        emt_rx,
        rt: tokio::runtime::Handle::current(),
    });
    world.init_resource::<Messages<RequestRedraw>>();
    world.init_resource::<CoverLoadChannel>();
    world.init_resource::<super::super::cover_images::CoverImages>();
    let mut pending = HashSet::new();
    for _ in 0..6 {
        let music_id = MusicId::new();
        pending.insert(music_id.clone());
        world.spawn((
            InheritedVisibility::VISIBLE,
            PooledMusicCover {
                music_id,
                cover_hash: String::new(),
                load: CoverLoad::Local,
                retired: None,
            },
        ));
    }
    for count in [5, 1] {
        world.run_system_once(spawn_cover_load_tasks).unwrap();
        let Ivk::EnsureCovers(reply, request) = tokio::time::timeout(Duration::from_secs(1), ivk_rx.recv())
            .await
            .unwrap()
            .unwrap()
        else {
            panic!("local tracks should use one cover request per batch")
        };
        assert_eq!(request.music_ids.len(), count);
        assert!(request.music_ids.iter().all(|id| pending.remove(id)));
        reply.send(Ok(())).unwrap();
        assert_eq!(
            world.resource_mut::<Messages<RequestRedraw>>().drain().count(),
            usize::from(!pending.is_empty())
        );
    }
    assert!(pending.is_empty());
}

// T2: drive the visible-slot demand and apply an actual failed Invoke's
// completion. Advance the slot timestamps instead of waiting in real time.
#[test]
fn queue_cover_demand_skips_passing_slots_and_refills_after_failure() {
    use bevy::ecs::system::RunSystemOnce;
    use lianyin_share::structs::invoke::{CoverTemporarilyUnavailable, Ivk};
    use lianyin_share::structs::zone_control::ZoneQueueRef;
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let mut world = World::new();
    let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(4);
    world.insert_resource(ResourceClientCtx {
        invoke_sender: InvokeSender { ivk_tx },
        ..context(&runtime)
    });
    capture_cover_tasks(&mut world);
    world.init_resource::<Messages<RequestRedraw>>();
    world.init_resource::<UiUpdateDemand>();
    world.init_resource::<CoverLoadChannel>();
    world.init_resource::<super::super::cover_images::CoverImages>();
    let entries = (0..6)
        .map(|sort_order| {
            let music = MusicMeta {
                id: MusicId::new(),
                ..default()
            };
            PlaylistTrackEntry {
                entry_id: MusicListEntryId::new(),
                music_id: music.id.clone(),
                music,
                sort_order,
                live_source: None,
            }
        })
        .collect();
    let mut source = MusicListDataSource::from_playlist_tracks("queue".into(), entries, 6);
    source.zone_queue = Some(ZoneQueueRef {
        target: crate::zone_test_support::target("zone"),
        queue_id: "queue".into(),
    });
    let owner = world.spawn_empty().id();
    let mut slots = Vec::new();
    for (i, item) in source.items.iter().enumerate() {
        let row = world
            .spawn((
                ChildOf(owner),
                PooledListItem { data_index: Some(i) },
                PooledMusicData(item.clone()),
            ))
            .id();
        slots.push(
            world
                .spawn((
                    ChildOf(row),
                    InheritedVisibility::VISIBLE,
                    UiGlobalTransform::default(),
                    PooledMusicCover {
                        music_id: item.music.id.clone(),
                        cover_hash: String::new(),
                        load: CoverLoad::Local,
                        retired: None,
                    },
                ))
                .id(),
        );
    }
    world.entity_mut(owner).insert(source);
    world.run_system_once(spawn_cover_load_tasks).unwrap();
    assert!(world.resource::<Tasks>().0.is_empty());
    assert!(world.resource::<UiUpdateDemand>().deadline().is_some());

    let before = Instant::now() - Duration::from_secs(1);
    for &slot in &slots {
        world.get_mut::<PooledMusicCover>(slot).unwrap().load = CoverLoad::ZoneMiss(Some(before));
    }
    world
        .entity_mut(slots[0])
        .insert(bevy::ui::CalculatedClip::FullyClipped);
    world.run_system_once(spawn_cover_load_tasks).unwrap();
    assert_eq!(
        world.get::<PooledMusicCover>(slots[0]).unwrap().load,
        CoverLoad::ZoneMiss(None)
    );
    assert_eq!(world.resource::<Tasks>().0.len(), 4);
    let task = world.resource_mut::<Tasks>().0.pop().unwrap().0.unwrap();
    let sender = world.resource::<ResourceClientCtx>().invoke_sender.clone();
    let (mut commands, entry) = runtime.block_on(async {
        let invocation = tokio::spawn(task(sender));
        let Ivk::EnsureZoneEntryCover(reply, request) = ivk_rx.recv().await.unwrap() else {
            panic!("queue artwork must use the bound entry");
        };
        reply.send(Err(CoverTemporarilyUnavailable.into())).unwrap();
        (invocation.await.unwrap().unwrap(), request.entry)
    });
    commands.apply(&mut world);
    world.run_system_once(spawn_cover_load_tasks).unwrap();
    assert_eq!(world.resource::<Tasks>().0.len(), 4);
    let failed = slots
        .iter()
        .copied()
        .find(|&slot| world.get::<CoverRetry>(slot).unwrap().pending())
        .unwrap();
    let row = world.get::<ChildOf>(failed).unwrap().parent();
    assert_eq!(
        world
            .get::<PooledMusicData>(row)
            .unwrap()
            .0
            .playlist_track
            .as_ref()
            .unwrap()
            .entry_id,
        entry.entry_id
    );
    world.entity_mut(failed).insert(bevy::ui::CalculatedClip::FullyClipped);
    world.insert_resource(UiUpdateDemand::default());
    world.run_system_once(spawn_cover_load_tasks).unwrap();
    assert!(
        world.resource::<UiUpdateDemand>().deadline().is_none(),
        "a clipped retry must not wake the app"
    );
    world.entity_mut(failed).remove::<bevy::ui::CalculatedClip>();
    world.get_mut::<CoverRetry>(failed).unwrap().elapse();
    world.run_system_once(spawn_cover_load_tasks).unwrap();
    assert!(matches!(
        world.get::<PooledMusicCover>(failed).unwrap().load,
        CoverLoad::ZoneMiss(Some(_))
    ));
}

// T2/default: cross the real visible-row demand -> typed Invoke -> returned CQ
// -> cover decoder/result consumer boundary. A state-only test would miss the
// original fallback to local ensure_covers. Only transport and decoded pixels
// are substituted; no user cache or real peer is accessed.
#[tokio::test]
async fn remote_cover_demand_installs_on_current_binding() {
    use bevy::ecs::system::RunSystemOnce;
    use lianyin_share::structs::invoke::{Ivk, RemoteSongCoverResult};
    for search_result in [false, true] {
        let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(4);
        let (_, emt_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut world = World::new();
        world.insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: tokio::runtime::Handle::current(),
        });
        capture_cover_tasks(&mut world);
        world.init_resource::<CoverLoadChannel>();
        world.init_resource::<super::super::cover_images::CoverImages>();
        world.init_resource::<Assets<Image>>();
        world.init_resource::<Messages<RequestRedraw>>();
        world.init_resource::<PendingScrapeRequest>();
        world.init_resource::<UiUpdateDemand>();

        world.add_observer(remote_cover::request_remote_song_cover);
        world.add_observer(remote_cover::install_remote_song_cover);
        let music_id = MusicId::new();
        let meta = MusicMeta {
            id: music_id.clone(),
            ..default()
        };
        let source = if search_result {
            MusicListDataSource::from_search_metas(vec![meta.clone()], Some("peer-search".into()))
        } else {
            let mut source = MusicListDataSource::from_metas(vec![meta.clone()]);
            source.remote_context = Some(RemoteContext {
                endpoint_id: "peer-library".into(),
                library_id: "shared-library".into(),
            });
            source
        };
        let row_data = source.items[0].clone();
        let owner = world
            .spawn((
                source,
                ui_widget::PooledList {
                    total_count: 1,
                    item_height: 64.0,
                    gap: 0.0,
                    buffer_count: 1,
                },
            ))
            .id();
        let row = world
            .spawn((
                ChildOf(owner),
                PooledMusicData(row_data),
                PooledListItem { data_index: Some(0) },
            ))
            .id();
        let cover = world
            .spawn((
                ChildOf(row),
                InheritedVisibility::VISIBLE,
                ImageNode::default(),
                PooledMusicCover {
                    music_id: music_id.clone(),
                    cover_hash: String::new(),
                    load: CoverLoad::Local,
                    retired: None,
                },
            ))
            .id();
        world.run_system_once(spawn_cover_load_tasks).unwrap();
        world.flush();
        let mut tasks = std::mem::take(&mut world.resource_mut::<Tasks>().0);
        assert_eq!(
            tasks.len(),
            1,
            "an unknown remote cover must have one exact-peer demand"
        );
        let mut task = tasks.pop().unwrap();
        let sender = world.resource::<ResourceClientCtx>().invoke_sender.clone();
        let invocation = tokio::spawn(task.0.take().unwrap()(sender));
        let Ivk::GetRemoteSongCover(reply, request) = ivk_rx.recv().await.unwrap() else {
            panic!("remote unknown cover must not fall back to a local music-id lookup");
        };
        assert_eq!(
            request.endpoint_id,
            if search_result { "peer-search" } else { "peer-library" }
        );
        assert_eq!(request.music_id, music_id);
        assert!(request.cover_hash.is_empty());
        assert!(!request.manual);
        if search_result {
            reply
                .send(Err(lianyin_share::structs::invoke::CoverTemporarilyUnavailable.into()))
                .unwrap();
            invocation.await.unwrap().unwrap().apply(&mut world);
            world.run_system_once(spawn_cover_load_tasks).unwrap();
            assert!(world.resource::<Tasks>().0.is_empty(), "do not poll a slow peer");
            assert!(
                world.resource::<UiUpdateDemand>().deadline().is_some(),
                "an unchanged visible search result must recover without scrolling"
            );
            world.get_mut::<CoverRetry>(cover).unwrap().elapse();
        } else {
            reply.send(Ok(RemoteSongCoverResult::NoImage)).unwrap();
            invocation.await.unwrap().unwrap().apply(&mut world);
            world.run_system_once(spawn_cover_load_tasks).unwrap();
            assert!(world.resource::<UiUpdateDemand>().deadline().is_none());
            let mut refreshed = world.get::<MusicListDataSource>(owner).unwrap().clone();
            refreshed.items[0].music.title = "Updated tags".into();
            replace_music_list_source(&mut world, owner, refreshed);
            world.entity_mut(row).insert(NeedRebind { target_index: 0 });
            world.run_system_once(pooled_music_rebind_system).unwrap();
        }
        world.run_system_once(spawn_cover_load_tasks).unwrap();
        let mut tasks = std::mem::take(&mut world.resource_mut::<Tasks>().0);
        assert_eq!(tasks.len(), 1, "the row must request exactly one recovery");
        let sender = world.resource::<ResourceClientCtx>().invoke_sender.clone();
        let invocation = tokio::spawn(tasks.pop().unwrap().0.take().unwrap()(sender));
        let Ivk::GetRemoteSongCover(reply, request) = ivk_rx.recv().await.unwrap() else {
            panic!("a refreshed shared row must request its original song cover");
        };
        assert_eq!(request.music_id, music_id);
        assert!(request.cover_hash.is_empty());
        // The search case delivers after the slot was reused for another song.
        // It must retain the logical result without repainting that new song.
        let replacement = MusicId::new();
        if search_result {
            world.get_mut::<PooledMusicCover>(cover).unwrap().music_id = replacement.clone();
            world.get_mut::<PooledMusicData>(row).unwrap().0.music.id = replacement.clone();
        }
        let hash = "fixture invalid remote disk key";
        reply.send(Ok(RemoteSongCoverResult::Available(hash.into()))).unwrap();
        let mut completion = invocation.await.unwrap().unwrap();
        world.clear_trackers();
        completion.apply(&mut world);
        world.flush();
        assert!(
            !world
                .entity(owner)
                .get_ref::<MusicListDataSource>()
                .unwrap()
                .is_changed(),
            "cover completion must not dirty the entire source/projection"
        );
        if search_result {
            assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().music_id, replacement);
            assert!(world.get::<PooledMusicCover>(cover).unwrap().cover_hash.is_empty());
            world.entity_mut(row).insert(NeedRebind { target_index: 0 });
            world.run_system_once(pooled_music_rebind_system).unwrap();
            world.flush();
        }
        assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().cover_hash, hash);
        assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().load, CoverLoad::Local);
        world.run_system_once(spawn_cover_load_tasks).unwrap();
        assert!(world.resource::<CoverLoadChannel>().loading.contains(&cover));
        // The key is intentionally invalid, so the worker cannot read user
        // data. Inject only decoder output into the normal completion boundary.
        let image =
            super::super::cover_images::LoadedCover::add(Image::default(), &mut world.resource_mut::<Assets<Image>>());
        world
            .resource::<CoverLoadChannel>()
            .sender
            .send(CoverLoadResult {
                entity: cover,
                request_id: 1,
                cover_hash: hash.into(),
                image: Some(image.clone()),
            })
            .unwrap();
        world.run_system_once(handle_cover_load_results).unwrap();
        assert_eq!(world.get::<ImageNode>(cover).unwrap().image, image.image);
        assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().load, CoverLoad::Settled);
        assert!(
            world.resource::<Tasks>().0.is_empty(),
            "the cached key must decode without another peer request"
        );

        // Recycle away and back after image installation. The logical view
        // remembers the discovered key, so no metadata Emit is necessary.
        world.get_mut::<PooledMusicCover>(cover).unwrap().music_id = replacement;
        world.get_mut::<PooledMusicCover>(cover).unwrap().cover_hash.clear();
        world.entity_mut(row).insert(NeedRebind { target_index: 0 });
        world.run_system_once(pooled_music_rebind_system).unwrap();
        world.flush();
        assert_eq!(world.get::<PooledMusicCover>(cover).unwrap().cover_hash, hash);
    }
}
