use super::*;
use crate::{ResourceClientCtx, invoke_sender::InvokeSender};
use std::time::{Duration, Instant};

// T2: actual plugin registration and consumer, with decoded worker replies
// injected only at the existing delivery channel. No runtime or disk access.
#[test]
fn queued_cover_gate_resumes_after_idle_and_drains_budgeted_replies() {
    fn consumer_tick(app: &App) -> bevy::ecs::change_detection::Tick {
        app.get_schedule(PreUpdate)
            .unwrap()
            .systems()
            .unwrap()
            .find(|(_, system)| system.system_type() == apply_cover_loads.system_type_id())
            .unwrap()
            .1
            .get_last_run()
    }

    let mut app = App::new();
    app.init_resource::<Assets<Image>>();
    app.add_plugins(super::super::cover_images::CoverImagesPlugin);
    app.world_mut().run_schedule(PreUpdate);
    let idle = consumer_tick(&app);
    app.world_mut().run_schedule(PreUpdate);
    assert_eq!(
        consumer_tick(&app),
        idle,
        "empty queue must skip the exclusive consumer"
    );

    let sender = app.world().resource::<PlaybackCoverLoads>().sender.clone();
    let mut targets = Vec::new();
    for request_id in 1..=33 {
        let entity = app
            .world_mut()
            .spawn((
                UiZoneId("gate-zone".into()),
                PendingPlaybackCover {
                    request_id,
                    zone_id: "gate-zone".into(),
                    hash: "gate-cover".into(),
                },
            ))
            .id();
        sender
            .send(CoverLoadResult {
                entity,
                request_id,
                cover_hash: "gate-cover".into(),
                image: None,
            })
            .unwrap();
        targets.push(entity);
    }
    app.world_mut().run_schedule(PreUpdate);
    assert_eq!(app.world().resource::<PlaybackCoverLoads>().receiver.len(), 1);
    assert!(
        !app.world()
            .resource::<Messages<bevy::window::RequestRedraw>>()
            .is_empty(),
        "budgeted backlog must request the next consumer update"
    );
    assert_eq!(
        targets
            .iter()
            .filter(|e| app.world().get::<PendingPlaybackCover>(**e).is_some())
            .count(),
        1
    );
    app.world_mut().run_schedule(PreUpdate);
    assert!(app.world().resource::<PlaybackCoverLoads>().receiver.is_empty());
    assert!(
        targets
            .iter()
            .all(|e| app.world().get::<PendingPlaybackCover>(*e).is_none())
    );
    let drained = consumer_tick(&app);
    app.world_mut().run_schedule(PreUpdate);
    assert_eq!(consumer_tick(&app), drained);
}

// T2: real plugin, shared worker, notification observers and result consumer.
// Only the disk bytes are replaced; the old miss has already left the worker.
#[test]
fn downloaded_cover_replaces_queued_remote_miss_without_another_snapshot() {
    let mut app = App::new();
    app.init_resource::<Assets<Image>>();
    let runtime = setup(app.world_mut());
    app.add_plugins(super::super::cover_images::CoverImagesPlugin);
    let hash = "synthetic.downloaded-cover";
    let remote = app
        .world_mut()
        .spawn((
            UiZoneId("remote-zone".into()),
            RemotePlaybackCover {
                source: PlaybackMediaSource::Unavailable,
                hash: hash.into(),
                observation_generation: 1,
                active: true,
                available: true,
                attempted: true,
            },
        ))
        .id();
    let placeholder = app
        .world_mut()
        .spawn((ChildOf(remote), PlaybackCoverPlaceholder, Visibility::Visible))
        .id();
    sync_cover_images(app.world_mut(), &[remote], "remote-zone", hash, || None);
    let deadline = Instant::now() + Duration::from_secs(2);
    while app.world().resource::<PlaybackCoverLoads>().receiver.is_empty() {
        app.world_mut()
            .run_system_cached(super::super::cover_images::collect_cover_loads)
            .unwrap();
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    app.world_mut().trigger(crate::ui::ui_event::RemoteCoversDownloaded(
        lianyin_share::structs::emit::RemoteCoversDownloadedMsg {
            cover_hashes: vec![hash.into()],
            ..Default::default()
        },
    ));
    app.world_mut().flush();
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .encode(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    let sender = app.world().resource::<PlaybackCoverLoads>().sender.clone();
    let disk_boundary = app.world_mut().spawn_empty().id();
    app.world_mut().resource_mut::<CoverImages>().refresh_with_load(
        hash,
        disk_boundary,
        &sender,
        runtime.handle(),
        move || image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP).ok(),
    );
    finish(app.world_mut());
    assert!(
        cover_is_bound(app.world(), remote, "remote-zone", hash),
        "queued pre-download miss must not swallow fresh bytes"
    );
    assert_eq!(app.world().get::<Visibility>(placeholder), Some(&Visibility::Hidden));
}

// T2: actual shared worker, completion and playback target. Only disk bytes are synthetic.
#[test]
fn playback_cover_decodes_off_ui_thread_and_keeps_placeholder_until_completion() {
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let (ivk_tx, _) = tokio::sync::mpsc::channel(8);
    let (_, emt_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut app = App::new();
    app.init_resource::<Assets<Image>>()
        .insert_resource(ResourceClientCtx {
            invoke_sender: InvokeSender { ivk_tx },
            emt_rx,
            rt: runtime.handle().clone(),
        })
        .add_plugins(super::super::cover_images::CoverImagesPlugin);
    let entity = app
        .world_mut()
        .spawn(super::super::control_bar::UiZoneId("zone".into()))
        .id();
    let placeholder = app
        .world_mut()
        .spawn((ChildOf(entity), PlaybackCoverPlaceholder, Visibility::Visible))
        .id();
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .encode(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    let ui_thread = std::thread::current().id();
    let (sender, receiver) = std::sync::mpsc::channel();
    sync_cover_images(app.world_mut(), &[entity], "zone", "fixture", move || {
        sender.send(std::thread::current().id()).unwrap();
        image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP).ok()
    });
    let worker = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
    assert_ne!(worker, ui_thread, "disk/decode must not run on the UI thread");
    assert!(app.world().get::<ImageNode>(entity).is_none());
    assert_eq!(app.world().get::<Visibility>(placeholder), Some(&Visibility::Visible));
    let deadline = Instant::now() + Duration::from_secs(2);
    while app.world().get::<ImageNode>(entity).is_none() {
        app.update();
        assert!(Instant::now() < deadline, "playback cover did not complete");
        std::thread::yield_now();
    }
    let node = app.world().get::<ImageNode>(entity).unwrap();
    let image = app.world().resource::<Assets<Image>>().get(&node.image).unwrap();
    assert_eq!(node.rect, Some(Rect::new(0.0, 0.0, 1.0, 1.0)));
    assert_eq!(image.size(), UVec2::splat(1024));
    assert_eq!(&image.data.as_deref().unwrap()[..4], &[255, 0, 0, 255]);
    assert_eq!(app.world().get::<Visibility>(placeholder), Some(&Visibility::Hidden));
}

// Shared test fixture for consumers of the real worker/dispatch path.
pub(crate) fn setup(world: &mut World) -> tokio::runtime::Runtime {
    let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();
    let (ivk_tx, _) = tokio::sync::mpsc::channel(8);
    let (_, emt_rx) = tokio::sync::mpsc::unbounded_channel();
    world.insert_resource(ResourceClientCtx {
        invoke_sender: InvokeSender { ivk_tx },
        emt_rx,
        rt: runtime.handle().clone(),
    });
    world.init_resource::<super::super::cover_images::CoverImages>();
    world.init_resource::<PlaybackCoverLoads>();
    runtime
}
pub(crate) fn finish(world: &mut World) {
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        world
            .run_system_cached(super::super::cover_images::collect_cover_loads)
            .unwrap();
        apply_cover_loads(world);
        world.flush();
        if world.query::<&PendingPlaybackCover>().iter(world).next().is_none() {
            break;
        }
        assert!(Instant::now() < deadline, "playback cover did not complete");
        std::thread::yield_now();
    }
}

#[test]
fn pending_playback_cover_cannot_overwrite_a_cleared_target() {
    // T2: actual shared worker and dispatch. The old disk-read boundary is held
    // until the target has moved; neither result delivery nor its gate is replaced.
    let mut world = World::new();
    world.init_resource::<Assets<Image>>();
    let _runtime = setup(&mut world);
    let target = world.spawn(UiZoneId("zone".into())).id();
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .encode(&[0, 255, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    let (release, wait) = std::sync::mpsc::channel();
    sync_cover_images(&mut world, &[target], "zone", "old", move || {
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP).ok()
    });
    sync_cover_images(&mut world, &[target], "zone", "", || None);
    release.send(()).unwrap();
    // Wait for the actual worker delivery even though the pending target was cleared.
    let deadline = Instant::now() + Duration::from_secs(2);
    while world.resource::<PlaybackCoverLoads>().receiver.is_empty() {
        world
            .run_system_cached(super::super::cover_images::collect_cover_loads)
            .unwrap();
        assert!(Instant::now() < deadline, "old cover worker did not finish");
        std::thread::yield_now();
    }
    apply_cover_loads(&mut world);
    assert!(world.get::<ImageNode>(target).is_none());
    assert!(world.get::<PlaybackCoverBinding>(target).is_none());
}

// T2: the actual First -> PreUpdate dispatch must reject an older queued miss
// after a fresh request, even if the target is cleared and rebound to the same hash.
#[test]
fn queued_miss_cannot_consume_a_refreshed_playback_cover_request() {
    let mut app = App::new();
    app.init_resource::<Assets<Image>>();
    let _runtime = setup(app.world_mut());
    app.add_plugins(super::super::cover_images::CoverImagesPlugin);
    let target = app.world_mut().spawn(UiZoneId("zone".into())).id();
    sync_cover_images(app.world_mut(), &[target], "zone", "fixture", || None);
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        app.world_mut().run_schedule(First);
        if !app.world().resource::<PlaybackCoverLoads>().receiver.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "old miss did not reach the actual delivery queue"
        );
        std::thread::yield_now();
    }
    clear_cover(app.world_mut(), target);
    let mut bytes = Vec::new();
    image::codecs::webp::WebPEncoder::new_lossless(&mut bytes)
        .encode(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8)
        .unwrap();
    refresh_cover_images(app.world_mut(), &[target], "zone", "fixture", move || {
        image::load_from_memory_with_format(&bytes, image::ImageFormat::WebP).ok()
    });
    while app.world().get::<ImageNode>(target).is_none() {
        app.update();
        assert!(Instant::now() < deadline, "an old miss consumed the fresh request");
        std::thread::yield_now();
    }
    assert!(cover_is_bound(app.world(), target, "zone", "fixture"));
    assert_eq!(app.world().resource::<Assets<Image>>().len(), 1);
}
