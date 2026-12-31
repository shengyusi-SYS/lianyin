use super::*;
use crate::router_setup::test_support::settle_navigation;
use crate::router_setup::{
    PageArgs, PageNavigationState, TestNavigationPlugin, page_location, push_page_fixture, register_page_fixture,
    with_page_navigation,
};
use crate::{
    plugin::svg_icon::{Icons, ResSvgIcons},
    ui::widget::{
        pooled_card_grid::{
            CardItem, LocalCardItems, PooledCardData, PooledCardGrid,
            tests::{mount_grid_rows, settle_grid},
        },
        pooled_music_list::MusicListDataSource,
        sort_dialog::SortSelected,
    },
};
use bevy::time::TimeUpdateStrategy;
use lianyin_share::structs::{
    invoke::Ivk,
    library::{Library, LibraryMeta, LibraryStats},
    music::{MusicId, MusicMeta},
    music_list::SortOrder,
    query::{AlbumInfo, ArtistDetailPayload, ArtistInfo, PaginatedAlbums, PaginatedArtists, PaginatedMusics},
};
use tokio::sync::mpsc;

#[derive(Resource, Default)]
struct Tasks(Vec<AsyncTask>);

fn capture(mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>) {
    if let Some(run) = event.0.take() {
        tasks.0.push(AsyncTask(Some(run)));
    }
}

fn browser_app(builder: fn(&mut World, Entity, &PageArgs) -> Entity) -> App {
    browser_app_with_params(builder, PageArgs::default())
}

fn browser_app_with_params(builder: fn(&mut World, Entity, &PageArgs) -> Entity, params: PageArgs) -> App {
    browser_app_with_setup(builder, params, |_| {})
}

fn browser_app_with_setup(
    builder: fn(&mut World, Entity, &PageArgs) -> Entity,
    params: PageArgs,
    setup: impl FnOnce(&mut App),
) -> App {
    browser_app_on_route(builder, params, "detail", setup)
}

fn browser_app_on_route(
    builder: fn(&mut World, Entity, &PageArgs) -> Entity,
    params: PageArgs,
    route: &str,
    setup: impl FnOnce(&mut App),
) -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        bevy_resvg::prelude::SvgPlugin,
        TestNavigationPlugin::default(),
    ))
    .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_secs(1)))
    .init_resource::<Tasks>()
    .init_resource::<Assets<Image>>()
    .add_observer(capture)
    .add_plugins(CatalogRefreshPlugin);
    let asset_server = app.world().resource::<AssetServer>().clone();
    app.insert_resource(ResSvgIcons {
        icons: Icons::new(asset_server),
    })
    .insert_resource(crate::i18n::build_i18n("en"))
    .insert_resource(crate::ui::viewport::ViewportSize::Medium);
    setup(&mut app);
    register_page_fixture(&mut app, route, builder);
    push_page_fixture(app.world_mut(), route, params);
    settle_navigation(&mut app);
    app
}

async fn songs_response(app: &mut App, items: Vec<MusicMeta>) {
    let task = take_task(app);
    let mut result = songs_result(task, Ok(items)).await.1;
    result.apply(app.world_mut());
    app.world_mut().flush();
}

fn take_task(app: &mut App) -> AsyncTask {
    app.world_mut().resource_mut::<Tasks>().0.remove(0)
}

async fn songs_result(mut task: AsyncTask, items: anyhow::Result<Vec<MusicMeta>>) -> (SortOrder, CommandQueue) {
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::GetLibraryMusics(reply, params) = rx.recv().await.unwrap() else {
        panic!("expected the current songs query")
    };
    let params = params.query;
    assert!(params.library_id.is_empty() && params.personal && !params.has_file);
    reply
        .send(items.map(|items| PaginatedMusics {
            total: items.len() as u64,
            items,
            ..default()
        }))
        .unwrap();
    (params.sort_order, run.await.unwrap().unwrap())
}

fn named(app: &mut App, expected: &str) -> Entity {
    app.world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find(|(_, name)| name.as_str() == expected)
        .unwrap()
        .0
}

fn music(title: &str) -> MusicMeta {
    MusicMeta {
        id: MusicId::new(),
        title: title.into(),
        ..default()
    }
}

fn invalidate(app: &mut App, meta: &MusicMeta) {
    app.world_mut().trigger(MusicMetadataUpdated(vec![meta.clone()].into()));
    app.world_mut().flush();
    settle_navigation(app);
}

fn assert_empty_state(app: &mut App, empty: bool) {
    for (node, is_empty, is_results) in app
        .world_mut()
        .query::<(&Node, Has<CatalogEmptyState>, Has<CatalogResults>)>()
        .iter(app.world())
    {
        if is_empty || is_results {
            assert_eq!(node.display == Display::Flex, if is_empty { empty } else { !empty });
        }
    }
}

#[tokio::test]
async fn catalog_refresh_slow_read_coalesces_scan_notices_from_completion_and_keeps_explicit_reads_immediate() {
    // T2: real route -> invalidation -> query CQ settlement -> scheduler. Only
    // Invoke delivery is substituted; Bevy time advances without wall-clock waits.
    let mut app = browser_app(crate::ui::view::songs::build);
    app.insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(100)));
    let initial = take_task(&mut app);
    let track = music("Arrived while reading");
    for _ in 0..12 {
        invalidate(&mut app, &track);
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "one read remains in flight"
        );
    }
    let (_, mut result) = songs_result(initial, Ok(vec![track.clone()])).await;
    result.apply(app.world_mut());
    app.world_mut().flush();
    let toolbar = named(&mut app, "songs_toolbar");
    for _ in 0..4 {
        app.update();
        assert!(
            app.world().resource::<ui_widget::UiUpdateDemand>().deadline().is_some(),
            "a throttled pending read wakes at its deadline instead of relying on frequent updates"
        );
        assert!(
            app.world().resource::<Tasks>().0.is_empty(),
            "slow reads still receive the coalescing interval after settlement"
        );
    }
    app.update();
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "pending notices produce one follow-up read"
    );
    songs_response(&mut app, vec![track]).await;
    assert!(app.world().get_entity(toolbar).is_ok());
    let page = active_page(app.world()).unwrap();
    app.world_mut().trigger(RefreshCatalogView { entity: page });
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "explicit reads do not wait for background pacing"
    );
}

#[tokio::test]
async fn catalog_refresh_empty_songs_admits_new_members_without_rebuilding_the_toolbar() {
    // T2: real route, page builder, metadata observer and Invoke must update an existing empty page.
    let mut app = browser_app(crate::ui::view::songs::build);
    songs_response(&mut app, Vec::new()).await;
    let toolbar = named(&mut app, "songs_toolbar");
    let list = app
        .world_mut()
        .query_filtered::<Entity, With<ui_widget::PooledList>>()
        .single(app.world())
        .unwrap();
    assert_empty_state(&mut app, true);
    let items: Vec<_> = (0..20).map(|i| music(&format!("Arrival {i}"))).collect();
    invalidate(&mut app, &items[0]);
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "metadata arrival must repeat the page's current query"
    );
    songs_response(&mut app, items.clone()).await;
    assert!(
        app.world().get_entity(toolbar).is_ok(),
        "background refresh must keep the toolbar entity"
    );
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        items[0].id
    );
    assert_eq!(
        app.world_mut()
            .query::<&ui_widget::PooledList>()
            .iter(app.world())
            .next()
            .unwrap()
            .total_count,
        20
    );
    assert_empty_state(&mut app, false);
    app.world_mut()
        .entity_mut(list)
        .insert(ScrollPosition(Vec2::new(0.0, 200.0)));
    let mut reordered = items.clone();
    reordered.swap(0, 1);
    reordered.pop();
    invalidate(&mut app, &items[0]);
    songs_response(&mut app, reordered).await;
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 19);
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 200.0);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        items[1].id
    );
    invalidate(&mut app, &items[0]);
    songs_response(&mut app, Vec::new()).await;
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 0);
    assert!(app.world().get_entity(toolbar).is_ok());
    assert_empty_state(&mut app, true);
}

#[tokio::test]
async fn catalog_sort_reset_cancels_active_wheel_motion() {
    // T2: production SortSelected -> query -> CQ reset, with a retained viewport
    // and a synthetic native extent large enough not to hide stale motion by clamping.
    let mut app = browser_app_with_setup(crate::ui::view::songs::build, PageArgs::default(), |app| {
        app.add_plugins(ui_widget::ScrollPlugin)
            .init_resource::<bevy::picking::hover::HoverMap>()
            .add_message::<bevy::input::touch::TouchInput>()
            .insert_resource(TimeUpdateStrategy::ManualDuration(Duration::from_millis(16)));
    });
    app.add_observer(crate::ui::view::songs::on_songs_sort_selected);
    let items: Vec<_> = (0..30).map(|i| music(&format!("Track {i}"))).collect();
    songs_response(&mut app, items.clone()).await;
    let list = named(&mut app, "songs_list");
    app.world_mut().entity_mut(list).insert((
        ScrollPosition(Vec2::new(0., 1000.)),
        ComputedNode {
            size: Vec2::splat(100.),
            content_size: Vec2::new(100., 4000.),
            inverse_scale_factor: 1.,
            ..default()
        },
    ));
    app.world_mut().trigger(ui_widget::Scroll {
        entity: list,
        delta: Vec2::new(0., 120.),
        original_delta: Vec2::new(0., 120.),
        source: ui_widget::ScrollSource::Wheel,
        unit: bevy::input::mouse::MouseScrollUnit::Line,
    });
    app.update();
    let moving = app.world().get::<ScrollPosition>(list).unwrap().y;
    assert!(moving > 1000. && moving < 1120.);
    app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: "songs",
    });
    app.world_mut().flush();
    songs_response(&mut app, items.into_iter().rev().collect()).await;
    assert_eq!(named(&mut app, "songs_list"), list);
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 0.);
    for _ in 0..60 {
        app.update();
    }
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 0.);
}

#[tokio::test]
async fn catalog_refresh_sort_owns_latest_query_and_failed_background_read_can_recover() {
    // T2: overlapping metadata and user-sort reads use the real route and Invoke result application.
    let mut app = browser_app(crate::ui::view::songs::build);
    app.add_observer(crate::ui::view::songs::on_songs_sort_selected);
    let initial = music("Initial");
    songs_response(&mut app, vec![initial.clone()]).await;
    let toolbar = named(&mut app, "songs_toolbar");
    invalidate(&mut app, &initial);
    let older = take_task(&mut app);
    app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: "songs",
    });
    app.world_mut().flush();
    let latest = take_task(&mut app);
    let (order, mut result) = songs_result(older, Ok(vec![music("Obsolete")])).await;
    assert_eq!(order, SortOrder::Asc);
    result.apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        initial.id
    );
    for _ in 0..3 {
        invalidate(&mut app, &initial);
    }
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "notices during a query must coalesce"
    );
    let updated = music("Latest");
    let (order, mut result) = songs_result(latest, Ok(vec![updated.clone()])).await;
    assert_eq!(order, SortOrder::Desc);
    result.apply(app.world_mut());
    app.world_mut().flush();
    settle_navigation(&mut app);
    assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
    let (order, mut failed) = songs_result(take_task(&mut app), Err(anyhow::anyhow!("synthetic query failure"))).await;
    assert_eq!(order, SortOrder::Desc);
    failed.apply(app.world_mut());
    app.world_mut().flush();
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        updated.id
    );
    invalidate(&mut app, &updated);
    let recovered = music("Recovered");
    songs_response(&mut app, vec![recovered.clone()]).await;
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        recovered.id
    );
    assert!(app.world().get_entity(toolbar).is_ok());
}

async fn grid_response(app: &mut App, rows: &[(&str, &str)]) {
    let mut task = take_task(app);
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    match rx.recv().await.unwrap() {
        Ivk::GetAlbums(reply, _) => reply
            .send(Ok(PaginatedAlbums {
                items: rows
                    .iter()
                    .map(|&(object_id, name)| AlbumInfo {
                        object_id: object_id.into(),
                        album: name.into(),
                        track_count: 1,
                        ..default()
                    })
                    .collect(),
                total: rows.len() as u64,
                ..default()
            }))
            .unwrap(),
        Ivk::GetArtists(reply, _) => reply
            .send(Ok(PaginatedArtists {
                items: rows
                    .iter()
                    .map(|&(object_id, name)| ArtistInfo {
                        object_id: object_id.into(),
                        artist: name.into(),
                        track_count: 1,
                        ..default()
                    })
                    .collect(),
                total: rows.len() as u64,
                ..default()
            }))
            .unwrap(),
        _ => panic!("expected the page's album or artist query"),
    }
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
}

#[tokio::test]
async fn catalog_refresh_album_and_artist_grids_rebind_same_count_and_keep_empty_skeleton() {
    use bevy::input_focus::{FocusCause, InputFocus};
    // T2：通过真实查询回执更新已有卡片。改名保留焦点，同名换对象时释放。
    for (builder, toolbar_name, count_label) in [
        (
            crate::ui::view::albums::build as fn(&mut World, Entity, &PageArgs) -> Entity,
            "albums_toolbar",
            "1 album",
        ),
        (crate::ui::view::artists::build, "artists_toolbar", "1 artist"),
    ] {
        let mut app = browser_app(builder);
        app.init_resource::<InputFocus>();
        mount_grid_rows(&mut app);
        grid_response(&mut app, &[("first", "Original")]).await;
        settle_grid(&mut app);
        let toolbar = named(&mut app, toolbar_name);
        let grid = app
            .world_mut()
            .query_filtered::<Entity, With<PooledCardGrid>>()
            .single(app.world())
            .unwrap();
        let card = app
            .world_mut()
            .query_filtered::<Entity, With<PooledCardData>>()
            .single(app.world())
            .unwrap();
        app.world_mut()
            .resource_mut::<InputFocus>()
            .set(card, FocusCause::Navigated);
        invalidate(&mut app, &music("Updated tag"));
        grid_response(&mut app, &[("first", "Renamed")]).await;
        settle_grid(&mut app);
        assert_eq!(app.world().get::<LocalCardItems>(grid).unwrap().len(), 1);
        let item = &app.world().get::<LocalCardItems>(grid).unwrap().0[0];
        let name = match item {
            CardItem::Album(item) => &item.name,
            CardItem::Artist(item) => &item.name,
            _ => unreachable!(),
        };
        assert_eq!(name, "Renamed");
        assert_eq!(app.world().get::<PooledCardData>(card).unwrap().0.name(), "Renamed");
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(card));
        invalidate(&mut app, &music("Replaced"));
        grid_response(&mut app, &[("second", "Renamed")]).await;
        settle_grid(&mut app);
        assert_ne!(app.world().resource::<InputFocus>().get(), Some(card));
        invalidate(&mut app, &music("Removed"));
        grid_response(&mut app, &[]).await;
        assert_eq!(app.world().get::<LocalCardItems>(grid).unwrap().len(), 0);
        assert_empty_state(&mut app, true);
        invalidate(&mut app, &music("Added"));
        grid_response(&mut app, &[("first", "Returned")]).await;
        assert_eq!(app.world().get::<LocalCardItems>(grid).unwrap().len(), 1);
        assert!(app.world().get_entity(toolbar).is_ok());
        assert_empty_state(&mut app, false);
        assert_eq!(
            app.world_mut()
                .query_filtered::<&Text, With<CatalogCountText>>()
                .single(app.world())
                .unwrap()
                .0,
            count_label
        );
    }
}

async fn detail_response(app: &mut App, tracks: Vec<MusicMeta>) {
    let mut task = take_task(app);
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    match rx.recv().await.unwrap() {
        Ivk::GetAlbumTracks(reply, params) => {
            assert_eq!(params.object_id, "catalog-album");
            assert!(params.scope.endpoint_id.is_none() && params.scope.library_id.is_empty());
            assert!(params.scope.personal && !params.scope.has_file);
            assert_eq!(params.album, "The album");
            assert_eq!(params.album_artist, "Band");
            reply
                .send(Ok(lianyin_share::structs::query::AlbumDetailPayload {
                    related_total: tracks.len() as u64,
                    related_has_more: false,
                    total: tracks.len() as u64,
                    album: AlbumInfo {
                        cover_hash: "synthetic-cover-not-yet-loaded".into(),
                        scope: params.scope,
                        ..default()
                    },
                    // Transport fixture supplies the backend's related-object projection.
                    artists: tracks
                        .iter()
                        .map(|track| ArtistInfo {
                            artist: track.artist.clone(),
                            track_count: 1,
                            ..default()
                        })
                        .collect(),
                    tracks,
                    ..default()
                }))
                .unwrap();
        }
        Ivk::GetArtistTracks(reply, params) => {
            assert_eq!(params.object_id, "catalog-artist");
            assert_eq!(params.scope.endpoint_id.as_deref(), Some("remote-peer"));
            assert_eq!(params.scope.library_id, "remote-root");
            assert!(!params.scope.has_file);
            assert_eq!(params.artist, "Performer");
            reply
                .send(Ok(ArtistDetailPayload {
                    avatar_cover_hash: "synthetic-cover-not-yet-loaded".into(),
                    related_total: tracks.len() as u64,
                    related_has_more: false,
                    total: tracks.len() as u64,
                    albums: tracks
                        .iter()
                        .map(|track| AlbumInfo {
                            album: track.album.clone(),
                            album_artist: track.album_artist.clone(),
                            track_count: 1,
                            is_primary_for_artist: Some(true),
                            ..default()
                        })
                        .collect(),
                    tracks,
                    ..default()
                }))
                .unwrap();
        }
        _ => panic!("expected the route's detail query"),
    }
    run.await.unwrap().unwrap().apply(app.world_mut());
    app.world_mut().flush();
}

async fn detail_failure(mut task: AsyncTask) -> CommandQueue {
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    match rx.recv().await.unwrap() {
        Ivk::GetAlbumTracks(reply, _) => reply.send(Err(anyhow::anyhow!("offline or changed catalog"))).unwrap(),
        Ivk::GetArtistTracks(reply, _) => reply.send(Err(anyhow::anyhow!("offline or changed catalog"))).unwrap(),
        _ => panic!("expected detail Invoke"),
    }
    run.await.unwrap().unwrap()
}

#[tokio::test]
async fn catalog_refresh_detail_pages_update_tracks_and_associations_preserving_browsing_context() {
    // T2: actual detail route -> metadata event -> Invoke -> mounted fragments; no real assets or playback.
    for (builder, name) in [
        (
            crate::ui::view::album_detail::build as fn(&mut World, Entity, &PageArgs) -> Entity,
            "album",
        ),
        (crate::ui::view::artist_detail::build, "artist"),
    ] {
        let reference = lianyin_share::structs::query::CatalogObjectRef {
            object_id: format!("catalog-{name}"),
            scope: if name == "album" {
                lianyin_share::structs::query::CatalogViewScope {
                    personal: true,
                    has_file: false,
                    ..default()
                }
            } else {
                lianyin_share::structs::query::CatalogViewScope {
                    endpoint_id: Some("remote-peer".into()),
                    library_id: "remote-root".into(),
                    has_file: false,
                    ..default()
                }
            },
        };
        let card = if name == "album" {
            CardItem::Album(crate::ui::widget::pooled_card_grid::AlbumCardItem {
                catalog: Some(reference),
                name: "The album".into(),
                artist: "Band".into(),
                album_name: "The album".into(),
                album_artist: "Band".into(),
                song_count: 1,
                cover_hash: String::new(),
            })
        } else {
            CardItem::Artist(crate::ui::widget::pooled_card_grid::ArtistCardItem {
                catalog: Some(reference),
                name: "Performer".into(),
                artist_name: "Performer".into(),
                song_count: 1,
                preview_album: None,
                avatar_cover_hash: String::new(),
            })
        };
        let (_, params) = card.route();
        let mut app = browser_app_with_params(builder, params.clone());
        let task = take_task(&mut app);
        detail_failure(task).await.apply(app.world_mut());
        app.world_mut().flush();
        let retry = app
            .world_mut()
            .query_filtered::<Entity, With<CatalogDetailRetry>>()
            .single(app.world())
            .unwrap();
        let reselect = app
            .world_mut()
            .query_filtered::<Entity, With<CatalogDetailReselect>>()
            .single(app.world())
            .unwrap();
        assert!(app.world().get_entity(reselect).is_ok());
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0.contains("could not be loaded"))
        );
        app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
        let mut initial = music("Original track");
        initial.album = "The album".into();
        initial.album_artist = "Band".into();
        initial.artist = "Performer".into();
        detail_response(&mut app, vec![initial.clone()]).await;
        // The real detail response mounts readable content and a deferred slot;
        // it does not need a cover worker, disk file or Image asset to finish.
        assert!(
            app.world_mut()
                .query::<&crate::ui::widget::catalog_cover::CatalogCover>()
                .iter(app.world())
                .count()
                >= 1
        );
        assert!(app.world().resource::<Assets<Image>>().is_empty());
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|t| t.0 == if name == "album" { "The album" } else { "Performer" })
        );

        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<CatalogDetailError>>()
                .iter(app.world())
                .count(),
            0
        );
        let page = active_page(app.world()).unwrap();
        app.world_mut().trigger(RefreshCatalogView { entity: page });
        app.world_mut().flush();
        let task = take_task(&mut app);
        detail_failure(task).await.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world()
                .get::<MusicListDataSource>(active_page(app.world()).unwrap())
                .unwrap()
                .items[0]
                .music
                .title,
            "Original track"
        );
        let retry = app
            .world_mut()
            .query_filtered::<Entity, With<CatalogDetailRetry>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
        app.world_mut().flush();
        let task = take_task(&mut app);
        let mut stale_error = detail_failure(task).await;
        // New generation succeeds before the old error command can be applied.
        app.world_mut().trigger(RefreshCatalogView { entity: page });
        app.world_mut().flush();
        detail_response(&mut app, vec![initial.clone()]).await;
        stale_error.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<CatalogDetailError>>()
                .iter(app.world())
                .count(),
            0
        );
        let header = named(&mut app, "catalog-hero");
        let scroll = named(&mut app, &format!("{name}_detail_content"));
        let list = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::PooledList>>()
            .single(app.world())
            .unwrap();
        let panel = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::CollapsiblePanel>>()
            .single(app.world())
            .unwrap();
        app.world_mut()
            .get_mut::<ui_widget::CollapsiblePanel>(panel)
            .unwrap()
            .expanded = false;
        app.world_mut().get_mut::<ScrollPosition>(scroll).unwrap().y = 50.0;
        let mut updated = initial.clone();
        updated.title = "Updated track".into();
        if name == "album" {
            updated.artist = "New performer".into();
        } else {
            updated.album = "New album".into();
        }
        let request_update = |app: &mut App, updated: &MusicMeta| {
            invalidate(app, updated);
            if name == "artist" {
                assert!(
                    app.world().resource::<Tasks>().0.is_empty(),
                    "local metadata cannot re-query a remote directory"
                );
                app.world_mut().trigger(RefreshCatalogView { entity: page });
                app.world_mut().flush();
            }
        };
        request_update(&mut app, &updated);
        assert_eq!(
            app.world().resource::<Tasks>().0.len(),
            1,
            "detail membership must be queried again"
        );
        detail_response(&mut app, vec![updated.clone()]).await;
        assert!(app.world().get_entity(header).is_ok());
        assert_eq!(app.world().get::<ScrollPosition>(scroll).unwrap().y, 50.0);
        assert!(!app.world().get::<ui_widget::CollapsiblePanel>(panel).unwrap().expanded);
        assert_eq!(
            app.world()
                .get::<MusicListDataSource>(active_page(app.world()).unwrap())
                .unwrap()
                .items[0]
                .music
                .title,
            "Updated track"
        );
        assert!(
            app.world_mut().query::<&Text>().iter(app.world()).any(|text| {
                if name == "album" {
                    text.0 == "New performer"
                } else {
                    text.0.starts_with("New album")
                }
            }),
            "related cards must follow the new grouping"
        );
        request_update(&mut app, &updated);
        detail_response(&mut app, Vec::new()).await;
        assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 0);
        request_update(&mut app, &updated);
        detail_response(&mut app, vec![updated]).await;
        assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 1);
        assert!(!app.world().get::<ui_widget::CollapsiblePanel>(panel).unwrap().expanded);
        // A direct-open failure has no history and replaces with the directory.
        let fallback = if name == "album" {
            crate::router_setup::R_ALBUMS
        } else {
            crate::router_setup::R_ARTISTS
        };
        register_page_fixture(&mut app, fallback, |world, parent, _| {
            world.spawn((Node::default(), ChildOf(parent))).id()
        });
        register_page_fixture(&mut app, "other", |world, parent, _| {
            world.spawn((Node::default(), ChildOf(parent))).id()
        });
        app.world_mut().trigger(RefreshCatalogView { entity: page });
        app.world_mut().flush();
        let task = take_task(&mut app);
        detail_failure(task).await.apply(app.world_mut());
        app.world_mut().flush();
        let reselect = app
            .world_mut()
            .query_filtered::<Entity, With<CatalogDetailReselect>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(ui_widget::TapActivate { entity: reselect });
        app.world_mut().flush();
        settle_navigation(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id
                .as_str(),
            fallback
        );
        assert_eq!(app.world().resource::<PageNavigationState>().stack_snapshot().depth, 1);
        // A remote search/library arrival returns to the exact original frame.
        let mut origin = PageArgs::new();
        origin.insert("endpoint_id", "remote-peer");
        origin.insert("library_id", "remote-root");
        origin.insert("query", "original search");
        with_page_navigation(app.world_mut(), |nav| nav.replace(page_location("other", origin)))
            .unwrap()
            .unwrap();
        settle_navigation(&mut app);
        push_page_fixture(app.world_mut(), "detail", params);
        settle_navigation(&mut app);
        let task = take_task(&mut app);
        detail_failure(task).await.apply(app.world_mut());
        app.world_mut().flush();
        let reselect = app
            .world_mut()
            .query_filtered::<Entity, With<CatalogDetailReselect>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(ui_widget::TapActivate { entity: reselect });
        app.world_mut().flush();
        settle_navigation(&mut app);
        let current = app.world().resource::<PageNavigationState>().current().unwrap();
        assert_eq!(current.route_id.as_str(), "other");
        assert_eq!(current.params.raw("endpoint_id"), Some("remote-peer"));
        assert_eq!(current.params.raw("library_id"), Some("remote-root"));
        assert_eq!(current.params.raw("query"), Some("original search"));
    }
}

fn library_app(endpoint: Option<&str>) -> App {
    library_app_on_route(endpoint, "detail")
}

fn library_app_on_route(endpoint: Option<&str>, route: &str) -> App {
    browser_app_on_route(
        crate::ui::view::library_detail::build,
        PageArgs::default(),
        route,
        |app| {
            app.insert_resource(crate::router_setup::ResLibraryDetailContext {
                meta: Some(LibraryMeta {
                    id: "root".into(),
                    name: "Root library".into(),
                    path: "/catalog/root/disc".into(),
                    ..default()
                }),
                endpoint_id: endpoint.map(str::to_owned),
            });
            app.add_observer(crate::ui::view::library_detail::on_library_detail_sort_selected)
                .add_observer(crate::ui::view::library_detail::on_catalog_scope_changed);
        },
    )
}

async fn library_result(
    mut task: AsyncTask,
    items: Vec<MusicMeta>,
    child_count: u64,
    order: SortOrder,
) -> CommandQueue {
    let (ivk_tx, mut rx) = mpsc::channel(3);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let library = Library {
        meta: LibraryMeta {
            id: "root".into(),
            name: "Root library".into(),
            ..default()
        },
        ..default()
    };
    let child = Library {
        meta: LibraryMeta {
            id: "child".into(),
            name: "Child folder".into(),
            ..default()
        },
        stats: LibraryStats {
            music_count: child_count,
            ..default()
        },
        parent_id: Some("root".into()),
        ..default()
    };
    while let Some(request) = rx.recv().await {
        match request {
            Ivk::GetLibrary(reply, params) => reply
                .send(Ok(if params.ids.is_some() {
                    vec![library.clone()]
                } else {
                    vec![child.clone()]
                }))
                .unwrap(),
            Ivk::GetRemoteLibrary(reply, params) => {
                assert_eq!(params.endpoint_id.as_deref(), Some("peer"));
                reply
                    .send(Ok(vec![(
                        "peer".into(),
                        if params.ids.is_some() {
                            vec![library.clone()]
                        } else {
                            vec![child.clone()]
                        },
                    )]))
                    .unwrap();
            }
            Ivk::GetLibraryMusics(reply, params) => {
                let params = params.query;
                assert_eq!(params.library_id, "root");
                assert_eq!(params.sort_order, order);
                reply
                    .send(Ok(PaginatedMusics {
                        total: items.len() as u64,
                        items: items.clone(),
                        ..default()
                    }))
                    .unwrap();
            }
            Ivk::GetRemoteLibraryMusics(reply, params) => {
                assert_eq!(params.scope.library_id, "root");
                assert_eq!(params.scope.endpoint_id, "peer");
                assert_eq!(params.scope.sort.order, order);
                reply
                    .send(Ok(lianyin_share::structs::invoke::RemoteLibraryMusicsResult {
                        raw_total_count: items.len() as u64,
                        display_total_count: items.len() as u64,
                        items: items.clone(),
                        fully_loaded: true,
                    }))
                    .unwrap();
            }
            _ => panic!("unexpected library query dependency"),
        }
    }
    run.await.unwrap().unwrap()
}

async fn library_response(app: &mut App, items: Vec<MusicMeta>, child_count: u64, order: SortOrder) {
    let mut result = library_result(take_task(app), items, child_count, order).await;
    result.apply(app.world_mut());
    app.world_mut().flush();
}

#[tokio::test]
async fn catalog_update_local_library_member_notice_refreshes_current_scope_and_rejects_stale_results() {
    // T2: member-only notification, real local Invoke queries, sort generations
    // and result application share the current library page owner.
    let mut app = library_app(None);
    library_response(&mut app, Vec::new(), 2, SortOrder::Asc).await;
    let scroll = named(&mut app, "library_detail_content");
    let grid = named(&mut app, "library_detail_folders_grid");
    let panel = named(&mut app, "library_detail_folders");
    app.world_mut()
        .get_mut::<ui_widget::CollapsiblePanel>(panel)
        .unwrap()
        .expanded = false;
    let arrival = music("Already indexed member");
    // No MusicMetadataUpdated is involved: only membership changed.
    app.world_mut().trigger(crate::ui::ui_event::CatalogScopeChanged(
        lianyin_share::structs::emit::CatalogScopeChangedMsg {
            library_id: Some("other-library".into()),
            ..Default::default()
        },
    ));
    app.world_mut().flush();
    assert!(app.world().resource::<Tasks>().0.is_empty());
    app.world_mut().trigger(crate::ui::ui_event::CatalogScopeChanged(
        lianyin_share::structs::emit::CatalogScopeChangedMsg {
            library_id: Some("root".into()),
            ..Default::default()
        },
    ));
    app.world_mut().flush();
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "local library membership must be read again"
    );
    let obsolete = take_task(&mut app);
    app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: "library_detail",
    });
    app.world_mut().flush();
    library_response(&mut app, vec![arrival.clone()], 8, SortOrder::Desc).await;
    let mut old_result = library_result(obsolete, vec![music("Obsolete")], 3, SortOrder::Asc).await;
    old_result.apply(app.world_mut());
    app.world_mut().flush();
    assert!(app.world().get_entity(scroll).is_ok());
    assert!(!app.world().get::<ui_widget::CollapsiblePanel>(panel).unwrap().expanded);
    let Some(CardItem::LibraryFolder(folder)) = app.world().get::<LocalCardItems>(grid).unwrap().get(0) else {
        panic!("expected child folder")
    };
    assert_eq!(folder.music_count, 8);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        arrival.id
    );
    let list = named(&mut app, "library_detail_list");
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 1);
    invalidate(&mut app, &arrival);
    library_response(&mut app, Vec::new(), 8, SortOrder::Desc).await;
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 0);
    invalidate(&mut app, &arrival);
    library_response(&mut app, vec![arrival], 8, SortOrder::Desc).await;
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 1);
}

#[tokio::test]
async fn catalog_scan_progress_and_completion_refresh_only_affected_library_details() {
    // T2: real scope observers, active route, Invoke and result application.
    // Holding the first query across completion proves it remains eligible to render.
    use crate::ui::ui_event::{CatalogScopeChanged, ScanProgress, ScanProgressType};
    use lianyin_share::structs::{
        emit::CatalogScopeChangedMsg,
        library::{LibraryScanProcess, LibraryScanScope},
    };

    fn progress(app: &mut App, scope: &LibraryScanScope) {
        app.world_mut().trigger(ScanProgress {
            t: ScanProgressType::Library(vec![LibraryScanProcess {
                library_id: "parent".into(),
                is_scanning: true,
                scan_scope: Some(scope.clone()),
                ..default()
            }]),
        });
        settle_navigation(app);
    }

    fn complete(app: &mut App, scope: LibraryScanScope) {
        app.world_mut().trigger(CatalogScopeChanged(CatalogScopeChangedMsg {
            library_id: Some("parent".into()),
            scan_scope: Some(scope),
            ..Default::default()
        }));
        settle_navigation(app);
    }

    let mut app = library_app(None);
    let original: Vec<_> = (0..12).map(|i| music(&format!("Track {i}"))).collect();
    library_response(&mut app, original.clone(), 2, SortOrder::Asc).await;
    let page = active_page(app.world()).unwrap();
    let scroll = named(&mut app, "library_detail_content");
    app.world_mut()
        .entity_mut(scroll)
        .insert(ScrollPosition(Vec2::new(0.0, 96.0)));
    let unrelated = LibraryScanScope {
        root_path: "/catalog/root".into(),
        direct_directories: vec!["/catalog/root/disc-old".into()],
        ..default()
    };
    progress(&mut app, &unrelated);
    complete(&mut app, unrelated);
    assert!(app.world().resource::<Tasks>().0.is_empty());

    let affected = LibraryScanScope {
        root_path: "/catalog/root".into(),
        direct_directories: vec!["/catalog/root/disc/session".into()],
        ..default()
    };
    progress(&mut app, &affected);
    let pending = take_task(&mut app);
    progress(&mut app, &affected);
    complete(&mut app, affected.clone());
    assert!(app.world().resource::<Tasks>().0.is_empty());

    let mut first = original.clone();
    first[0].title = "First committed result".into();
    apply_window(&mut app, library_result(pending, first, 3, SortOrder::Asc).await);
    assert_eq!(
        app.world().get::<MusicListDataSource>(page).unwrap().items[0]
            .music
            .title,
        "First committed result"
    );
    settle_navigation(&mut app);
    assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
    let mut final_items = original;
    final_items[0].title = "Final committed result".into();
    library_response(&mut app, final_items, 4, SortOrder::Asc).await;
    assert_eq!(
        app.world().get::<MusicListDataSource>(page).unwrap().items[0]
            .music
            .title,
        "Final committed result"
    );
    assert_eq!(app.world().get::<ScrollPosition>(scroll).unwrap().y, 96.0);
    settle_navigation(&mut app);
    assert!(app.world().resource::<Tasks>().0.is_empty());

    progress(&mut app, &affected);
    let obsolete = take_task(&mut app);
    let mut removed = affected.clone();
    removed.departed_directories.push("/catalog/root/disc/session".into());
    complete(&mut app, removed);
    library_response(&mut app, Vec::new(), 4, SortOrder::Asc).await;
    apply_window(
        &mut app,
        library_result(obsolete, vec![music("Departed")], 4, SortOrder::Asc).await,
    );
    assert!(app.world().get::<MusicListDataSource>(page).unwrap().items.is_empty());

    let mut remote = library_app(Some("peer"));
    library_response(&mut remote, Vec::new(), 2, SortOrder::Asc).await;
    progress(&mut remote, &affected);
    complete(&mut remote, affected);
    assert!(remote.world().resource::<Tasks>().0.is_empty());
}

#[tokio::test]
async fn catalog_refresh_remote_library_admission_does_not_start_another_remote_directory_read() {
    // T2: remote browsing may itself publish local admission; that notice must not feed back into browsing.
    let mut app = library_app(Some("peer"));
    let item = music("Remote member");
    library_response(&mut app, vec![item.clone()], 2, SortOrder::Asc).await;
    invalidate(&mut app, &item);
    assert!(app.world().resource::<Tasks>().0.is_empty());
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .remote_context
            .as_ref()
            .unwrap()
            .endpoint_id,
        "peer"
    );
}

fn click_named(app: &mut App, name: &str) {
    let entity = named(app, name);
    app.world_mut().trigger(ui_widget::TapActivate { entity });
    app.world_mut().flush();
}

async fn window_music_result(
    mut task: AsyncTask,
    response: anyhow::Result<PaginatedMusics>,
    library: bool,
) -> (lianyin_share::structs::query::GetLibraryMusicsQuery, CommandQueue) {
    let (ivk_tx, mut rx) = mpsc::channel(3);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let mut response = Some(response);
    let mut request = None;
    let mut read_folders = false;
    while let Some(invoke) = rx.recv().await {
        match invoke {
            Ivk::GetLibrary(reply, params) if library => {
                read_folders = true;
                reply
                    .send(Ok(vec![Library {
                        meta: LibraryMeta {
                            id: if params.ids.is_some() { "root" } else { "child" }.into(),
                            name: "Folder".into(),
                            ..default()
                        },
                        ..default()
                    }]))
                    .unwrap();
            }
            Ivk::GetLibraryMusics(reply, params) => {
                let params = params.query;
                assert_eq!(params.limit, 200);
                assert_eq!(params.include_total, params.cursor.is_none());
                assert_eq!(params.library_id, if library { "root" } else { "" });
                assert_eq!(params.personal, !library);
                assert!(!params.has_file);
                request = Some(params);
                reply.send(response.take().expect("one music query")).unwrap();
            }
            _ => panic!("unexpected window dependency"),
        }
    }
    let request = request.expect("window query");
    assert_eq!(
        read_folders,
        library && request.cursor.is_none(),
        "a track continuation only reads tracks"
    );
    (request, run.await.unwrap().unwrap())
}

fn apply_window(app: &mut App, mut result: CommandQueue) {
    result.apply(app.world_mut());
    app.world_mut().flush();
}

#[tokio::test]
async fn catalog_browse_songs_append_revisit_refresh_failure_and_complete_play() {
    // T2: mounted route -> pooled scroll range -> bounded Invoke -> guarded CQ -> real row binding.
    let mut app = browser_app(crate::ui::view::songs::build);
    app.add_observer(crate::ui::view::songs::on_songs_sort_selected);
    crate::ui::widget::pooled_music_list::tests::install_catalog_pool(&mut app);
    let first_page: Vec<_> = (0..200).map(|i| music(&format!("Track {i:03}"))).collect();
    let first_id = first_page[0].id.clone();
    let cursor = lianyin_share::structs::query::MusicCursor {
        member_id: None,
        sort_value: "Track 199".into(),
        id: first_page[199].id.clone(),
    };
    let (request, result) = window_music_result(
        take_task(&mut app),
        Ok(PaginatedMusics {
            items: first_page.clone(),
            total: 201,
            has_more: true,
            next_cursor: Some(cursor.clone()),
            ..default()
        }),
        false,
    )
    .await;
    assert!(request.cursor.is_none());
    apply_window(&mut app, result);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .total_count,
        201
    );
    assert!(
        !app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .fully_loaded
    );
    let list = named(&mut app, "songs_list");
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 200);
    let stride = {
        let config = app.world().get::<ui_widget::PooledList>(list).unwrap();
        config.item_height + config.gap
    };
    app.world_mut().entity_mut(list).insert(ComputedNode {
        size: Vec2::new(900.0, 600.0),
        content_size: Vec2::new(900.0, stride * 200.0),
        inverse_scale_factor: 1.0,
        ..default()
    });
    app.world_mut().get_mut::<ScrollPosition>(list).unwrap().y = stride * 194.0;
    settle_navigation(&mut app);
    assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
    // Failed continuation retains the prefix and does not retry on every frame.
    let (_, failure) = window_music_result(take_task(&mut app), Err(anyhow::anyhow!("batch unavailable")), false).await;
    apply_window(&mut app, failure);
    settle_navigation(&mut app);
    settle_navigation(&mut app);
    assert!(app.world().resource::<Tasks>().0.is_empty());
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .len(),
        200
    );
    let retry = app
        .world_mut()
        .query_filtered::<Entity, With<CatalogDetailRetry>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    let tail = music("Track 200");
    let tail_response = PaginatedMusics {
        items: vec![tail.clone()],
        ..default()
    };
    let (request, result) = window_music_result(take_task(&mut app), Ok(tail_response.clone()), false).await;
    assert_eq!(request.cursor, Some(cursor.clone()));
    apply_window(&mut app, result);
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, stride * 194.0);
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 201);
    let source = app
        .world()
        .get::<MusicListDataSource>(active_page(app.world()).unwrap())
        .unwrap();
    assert_eq!(source.total_count, 201);
    assert_eq!(source.len(), 201);
    assert_eq!(source.items[200].music.id, tail.id);
    assert!(source.fully_loaded);
    settle_navigation(&mut app);
    assert!(
        app.world_mut()
            .query::<&crate::ui::widget::pooled_music_list::PooledMusicData>()
            .iter(app.world())
            .any(|row| row.0.music.id == tail.id),
        "the appended row reaches the real pool consumer"
    );
    app.world_mut().get_mut::<ScrollPosition>(list).unwrap().y = 0.0;
    settle_navigation(&mut app);
    assert!(
        app.world_mut()
            .query::<&crate::ui::widget::pooled_music_list::PooledMusicData>()
            .iter(app.world())
            .any(|row| row.0.music.id == first_id),
        "scrolling back rebinds the retained first row"
    );
    assert!(app.world().resource::<Tasks>().0.is_empty());

    // Playback keeps the complete source contract after appending and revisiting.
    use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};
    let mut cache = crate::ui::player_state_cache::PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active {
            target: crate::zone_test_support::target("zone"),
        },
        summaries: Vec::new(),
    });
    app.insert_resource(cache);
    click_named(&mut app, "songs_play_all");
    let mut task = take_task(&mut app);
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::Sequenced { request, .. } = rx.recv().await.unwrap() else {
        panic!("ordered playback request")
    };
    let Ivk::LianYin(reply, params) = *request else {
        panic!("play music")
    };
    assert_eq!(params.music_id, first_id);
    let Some(lianyin_share::structs::invoke::QueueSourceDescriptor::Complete(
        lianyin_share::structs::invoke::CompleteSourceDescriptor::AllSongs {
            filter,
            personal,
            sort,
            visible_music_ids_hint,
        },
    )) = params.source_descriptor
    else {
        panic!("complete all-songs source")
    };
    assert_eq!(sort.order, SortOrder::Asc);
    assert!(personal && filter.is_empty());
    assert_eq!(visible_music_ids_hint.len(), 201);
    assert_eq!(visible_music_ids_hint[0], first_id);
    assert_eq!(visible_music_ids_hint[200], tail.id);
    reply
        .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
            zone_id: params.guard.target.zone_id,
        }))
        .unwrap();
    apply_window(&mut app, run.await.unwrap().unwrap());

    app.world_mut()
        .entity_mut(list)
        .insert(ScrollPosition(Vec2::new(0.0, 60.0)));
    invalidate(&mut app, &tail);
    // Refresh re-reads the loaded prefix in bounded requests, then applies once.
    let mut task = take_task(&mut app);
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::GetLibraryMusics(reply, params) = rx.recv().await.unwrap() else {
        panic!("refresh prefix")
    };
    let params = params.query;
    assert!(params.cursor.is_none());
    assert_eq!(params.limit, 200);
    reply
        .send(Ok(PaginatedMusics {
            items: first_page,
            total: 201,
            has_more: true,
            next_cursor: Some(cursor.clone()),
            ..default()
        }))
        .unwrap();
    let Ivk::GetLibraryMusics(reply, params) = rx.recv().await.unwrap() else {
        panic!("refresh tail")
    };
    let params = params.query;
    assert_eq!(params.cursor, Some(cursor));
    assert_eq!(params.limit, 1);
    reply.send(Ok(tail_response.clone())).unwrap();
    apply_window(&mut app, run.await.unwrap().unwrap());
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .len(),
        201
    );
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 60.0);
    invalidate(&mut app, &tail);
    let (_, result) = window_music_result(take_task(&mut app), Err(anyhow::anyhow!("synthetic failure")), false).await;
    apply_window(&mut app, result);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        first_id
    );
    let page = active_page(app.world()).unwrap();
    assert!(!app.world().get::<CatalogQueryState>(page).unwrap().running);
    let retry = app
        .world_mut()
        .query_filtered::<Entity, With<CatalogDetailRetry>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    let older = take_task(&mut app);
    app.world_mut().trigger(SortSelected {
        index: 1,
        page_tag: "songs",
    });
    app.world_mut().flush();
    let (request, result) = window_music_result(take_task(&mut app), Err(anyhow::anyhow!("sort failed")), false).await;
    assert!(request.cursor.is_none());
    assert_eq!(request.sort_order, SortOrder::Desc);
    apply_window(&mut app, result);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        first_id
    );
    let retry = app
        .world_mut()
        .query_filtered::<Entity, With<CatalogDetailRetry>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    let (request, result) = window_music_result(
        take_task(&mut app),
        Ok(PaginatedMusics {
            items: vec![music("Sorted first")],
            total: 1,
            ..default()
        }),
        false,
    )
    .await;
    assert!(request.cursor.is_none());
    assert_eq!(request.sort_order, SortOrder::Desc);
    apply_window(&mut app, result);
    let (request, result) = window_music_result(older, Ok(tail_response), false).await;
    assert!(request.cursor.is_none(), "Retry retains the failed refresh target");
    assert_eq!(request.sort_order, SortOrder::Asc);
    apply_window(&mut app, result);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .title,
        "Sorted first"
    );
    assert!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .fully_loaded
    );
}

#[tokio::test]
async fn catalog_browse_local_library_appends_and_keeps_folder_context() {
    let mut app = library_app(None);
    let items: Vec<_> = (0..200).map(|i| music(&format!("Item {i}"))).collect();
    let cursor = lianyin_share::structs::query::MusicCursor {
        member_id: None,
        sort_value: "199".into(),
        id: items[199].id.clone(),
    };
    let (_, result) = window_music_result(
        take_task(&mut app),
        Ok(PaginatedMusics {
            items,
            total: 201,
            next_cursor: Some(cursor.clone()),
            has_more: true,
            ..default()
        }),
        true,
    )
    .await;
    apply_window(&mut app, result);
    let panel = named(&mut app, "library_detail_folders");
    app.world_mut()
        .get_mut::<ui_widget::CollapsiblePanel>(panel)
        .unwrap()
        .expanded = false;
    let grid = named(&mut app, "library_detail_folders_grid");
    let folder_nodes = descendants(app.world_mut(), panel);
    let old_grid_tick = app
        .world()
        .entity(grid)
        .get_ref::<LocalCardItems>()
        .unwrap()
        .last_changed();
    demand_tail(&mut app);
    let (request, result) = window_music_result(
        take_task(&mut app),
        Ok(PaginatedMusics {
            items: vec![music("Last")],
            ..default()
        }),
        true,
    )
    .await;
    assert_eq!(request.cursor, Some(cursor));
    apply_window(&mut app, result);
    assert_eq!(
        descendants(app.world_mut(), panel),
        folder_nodes,
        "song append retains folder header and cards"
    );
    assert_eq!(
        app.world()
            .entity(grid)
            .get_ref::<LocalCardItems>()
            .unwrap()
            .last_changed(),
        old_grid_tick
    );
    demand_tail(&mut app);
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "fully loaded catalog does not request another page"
    );
    assert!(!app.world().get::<ui_widget::CollapsiblePanel>(panel).unwrap().expanded);
    let source = app
        .world()
        .get::<MusicListDataSource>(active_page(app.world()).unwrap())
        .unwrap();
    assert_eq!(source.items.len(), 201);
    assert_eq!(source.total_count, 201);
    assert!(source.fully_loaded);
    let list = named(&mut app, "library_detail_list");
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 201);
    invalidate(&mut app, &music("Deleted tail"));
    let (request, result) = window_music_result(
        take_task(&mut app),
        Ok(PaginatedMusics {
            items: vec![music("Remaining")],
            total: 1,
            ..default()
        }),
        true,
    )
    .await;
    assert!(
        request.cursor.is_none(),
        "refresh starts from the current scope beginning"
    );
    apply_window(&mut app, result);
    assert!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .fully_loaded
    );
    assert!(!app.world().get::<ui_widget::CollapsiblePanel>(panel).unwrap().expanded);
}

async fn window_grid_response(app: &mut App, offset: u32, count: u32, total: u64) {
    let mut task = take_task(app);
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let scope = lianyin_share::structs::query::CatalogViewScope {
        personal: true,
        has_file: false,
        ..default()
    };
    match rx.recv().await.unwrap() {
        Ivk::GetArtists(reply, params) => {
            assert_eq!((params.offset, params.limit), (offset, 200));
            assert!(params.library_id.is_empty() && params.personal && !params.has_file);
            reply
                .send(Ok(PaginatedArtists {
                    items: (offset..offset + count)
                        .map(|i| ArtistInfo {
                            object_id: format!("object-{i}"),
                            scope: scope.clone(),
                            artist: format!("Artist {i}"),
                            ..default()
                        })
                        .collect(),
                    total,
                    has_more: u64::from(offset + count) < total,
                }))
                .unwrap();
        }
        Ivk::GetAlbums(reply, params) => {
            assert_eq!((params.offset, params.limit), (offset, 200));
            assert!(params.library_id.is_empty() && params.personal && !params.has_file);
            reply
                .send(Ok(PaginatedAlbums {
                    items: (offset..offset + count)
                        .map(|i| AlbumInfo {
                            object_id: format!("object-{i}"),
                            scope: scope.clone(),
                            album: format!("Album {i}"),
                            ..default()
                        })
                        .collect(),
                    total,
                    has_more: u64::from(offset + count) < total,
                }))
                .unwrap();
        }
        _ => panic!("catalog card window query"),
    }
    apply_window(app, run.await.unwrap().unwrap());
}

#[tokio::test]
async fn catalog_browse_card_directories_append_and_keep_typed_identity() {
    for (builder, page) in [
        (
            crate::ui::view::artists::build as fn(&mut World, Entity, &PageArgs) -> Entity,
            "artists",
        ),
        (crate::ui::view::albums::build, "albums"),
    ] {
        let mut app = browser_app(builder);
        mount_grid_rows(&mut app);
        window_grid_response(&mut app, 0, 200, 201).await;
        settle_grid(&mut app);
        let toolbar = named(&mut app, &format!("{page}_toolbar"));
        let grid = named(&mut app, &format!("{page}_grid"));
        assert_eq!(app.world().get::<LocalCardItems>(grid).unwrap().len(), 200);
        // 三列、200 项，末页补上第 201 项时行数不变。
        let list = app.world().get::<ui_widget::PooledList>(grid).unwrap();
        assert_eq!(list.total_count, 67);
        let extent = ui_widget::calculate_content_height(list.total_count, list.item_height, list.gap);
        app.world_mut().get_mut::<ComputedNode>(grid).unwrap().content_size.y = extent;
        app.world_mut().get_mut::<ScrollPosition>(grid).unwrap().y = extent - 480.;
        app.update();
        let card = app
            .world_mut()
            .query_filtered::<Entity, With<PooledCardData>>()
            .iter(app.world())
            .next()
            .unwrap();
        let before = app
            .world()
            .entity(card)
            .get_ref::<PooledCardData>()
            .unwrap()
            .last_changed();
        window_grid_response(&mut app, 200, 1, 201).await;
        settle_grid(&mut app);
        assert_eq!(
            app.world()
                .entity(card)
                .get_ref::<PooledCardData>()
                .unwrap()
                .last_changed(),
            before
        );
        let items = &app.world().get::<LocalCardItems>(grid).unwrap().0;
        assert_eq!(items.len(), 201);
        let reference = match &items[200] {
            CardItem::Artist(item) => item.catalog.as_ref().unwrap(),
            CardItem::Album(item) => item.catalog.as_ref().unwrap(),
            _ => panic!("typed catalog card"),
        };
        let reference = reference.clone();
        assert_eq!(reference.object_id, "object-200");
        assert!(reference.scope.personal && !reference.scope.has_file);
        assert!(
            app.world_mut()
                .query::<&PooledCardData>()
                .iter(app.world())
                .any(|data| match &data.0 {
                    CardItem::Album(item) => item.catalog.as_ref() == Some(&reference),
                    CardItem::Artist(item) => item.catalog.as_ref() == Some(&reference),
                    _ => false,
                })
        );
        app.world_mut().get_mut::<ComputedNode>(grid).unwrap().size.x = 340.;
        settle_grid(&mut app);
        assert_eq!(app.world().get::<ui_widget::PooledList>(grid).unwrap().total_count, 201);
        demand_tail(&mut app);
        assert!(app.world().resource::<Tasks>().0.is_empty());
        assert!(app.world().get_entity(toolbar).is_ok());
    }
}

#[tokio::test]
async fn catalog_browse_detail_append_retry_keeps_identity_and_rejects_late_batch() {
    // T2: typed detail route -> pooled demand -> Invoke -> revision-guarded list update.
    let reference = lianyin_share::structs::query::CatalogObjectRef {
        object_id: "catalog-artist".into(),
        scope: lianyin_share::structs::query::CatalogViewScope {
            personal: false,
            endpoint_id: Some("remote-peer".into()),
            library_id: "remote-root".into(),
            has_file: false,
        },
    };
    let card = CardItem::Artist(crate::ui::widget::pooled_card_grid::ArtistCardItem {
        catalog: Some(reference),
        name: "Performer".into(),
        artist_name: "Performer".into(),
        song_count: 201,
        preview_album: None,
        avatar_cover_hash: String::new(),
    });
    let (_, params) = card.route();
    let mut app = browser_app_with_params(crate::ui::view::artist_detail::build, params);
    let first = music("First");
    let mut tracks = vec![first.clone()];
    tracks.extend((1..200).map(|i| music(&format!("Track {i}"))));
    let result = artist_batch(
        take_task(&mut app),
        0,
        Ok(ArtistDetailPayload {
            tracks,
            total: 201,
            has_more: true,
            revision: "members-1".into(),
            ..default()
        }),
    )
    .await;
    apply_window(&mut app, result);
    let list = named(&mut app, "artist_tracks_list");
    demand_tail(&mut app);
    let failure = artist_batch(take_task(&mut app), 200, Err(anyhow::anyhow!("offline"))).await;
    apply_window(&mut app, failure);
    demand_tail(&mut app);
    assert!(app.world().resource::<Tasks>().0.is_empty());
    let retry = app
        .world_mut()
        .query_filtered::<Entity, With<CatalogDetailRetry>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    let result = artist_batch(
        take_task(&mut app),
        200,
        Ok(ArtistDetailPayload {
            tracks: vec![music("Tail")],
            total: 400,
            has_more: true,
            revision: "members-1".into(),
            ..default()
        }),
    )
    .await;
    apply_window(&mut app, result);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .len(),
        201
    );
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        first.id
    );
    assert_eq!(app.world().get::<ui_widget::PooledList>(list).unwrap().total_count, 201);
    demand_tail(&mut app);
    let changed = artist_batch(
        take_task(&mut app),
        201,
        Ok(ArtistDetailPayload {
            tracks: vec![music("Changed members")],
            total: 400,
            has_more: true,
            revision: "members-2".into(),
            ..default()
        }),
    )
    .await;
    apply_window(&mut app, changed);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .len(),
        201,
        "different member revisions never append"
    );
    // The automatic prefix reload also rejects a revision change between its bounded batches.
    let inconsistent = artist_batches(
        take_task(&mut app),
        vec![
            (
                0,
                200,
                Ok(ArtistDetailPayload {
                    tracks: (0..200).map(|i| music(&format!("New {i}"))).collect(),
                    total: 400,
                    has_more: true,
                    revision: "members-2".into(),
                    ..default()
                }),
            ),
            (
                200,
                1,
                Ok(ArtistDetailPayload {
                    tracks: vec![music("Another revision")],
                    total: 400,
                    has_more: true,
                    revision: "members-3".into(),
                    ..default()
                }),
            ),
        ],
    )
    .await;
    apply_window(&mut app, inconsistent);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .id,
        first.id
    );
    demand_tail(&mut app);
    assert!(app.world().resource::<Tasks>().0.is_empty());
    let retry = app
        .world_mut()
        .query_filtered::<Entity, With<CatalogDetailRetry>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    let refreshed = artist_batches(
        take_task(&mut app),
        vec![
            (
                0,
                200,
                Ok(ArtistDetailPayload {
                    tracks: (0..200).map(|i| music(&format!("Stable {i}"))).collect(),
                    total: 400,
                    has_more: true,
                    revision: "members-4".into(),
                    ..default()
                }),
            ),
            (
                200,
                1,
                Ok(ArtistDetailPayload {
                    tracks: vec![music("Stable tail")],
                    total: 400,
                    has_more: true,
                    revision: "members-4".into(),
                    ..default()
                }),
            ),
        ],
    )
    .await;
    apply_window(&mut app, refreshed);
    demand_tail(&mut app);
    let older = take_task(&mut app);
    let page = active_page(app.world()).unwrap();
    app.world_mut().trigger(RefreshCatalogView { entity: page });
    app.world_mut().flush();
    let result = artist_batch(
        take_task(&mut app),
        0,
        Ok(ArtistDetailPayload {
            tracks: vec![music("Refreshed")],
            total: 1,
            revision: "members-5".into(),
            ..default()
        }),
    )
    .await;
    apply_window(&mut app, result);
    let result = artist_batch(
        older,
        201,
        Ok(ArtistDetailPayload {
            tracks: vec![music("Obsolete")],
            total: 202,
            revision: "members-4".into(),
            ..default()
        }),
    )
    .await;
    apply_window(&mut app, result);
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        app.world()
            .get::<MusicListDataSource>(active_page(app.world()).unwrap())
            .unwrap()
            .items[0]
            .music
            .title,
        "Refreshed"
    );
    assert!(app.world().get_entity(list).is_ok());
}

async fn artist_batch(task: AsyncTask, offset: u32, response: anyhow::Result<ArtistDetailPayload>) -> CommandQueue {
    artist_batches(task, vec![(offset, 200, response)]).await
}

async fn artist_batches(
    mut task: AsyncTask,
    batches: Vec<(u32, u32, anyhow::Result<ArtistDetailPayload>)>,
) -> CommandQueue {
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    for (offset, limit, response) in batches {
        let Ivk::GetArtistTracks(reply, params) = rx.recv().await.unwrap() else {
            panic!("artist batch")
        };
        assert_eq!((params.offset, params.limit), (offset, limit));
        assert_eq!(params.object_id, "catalog-artist");
        assert_eq!(params.scope.endpoint_id.as_deref(), Some("remote-peer"));
        assert_eq!(params.scope.library_id, "remote-root");
        assert!(!params.scope.has_file);
        reply.send(response).unwrap();
    }
    run.await.unwrap().unwrap()
}

// Use the pool's visible-range output to exercise the shared demand dispatcher.
fn demand_tail(app: &mut App) {
    let page = active_page(app.world()).unwrap();
    for child in layout_nodes(app.world_mut(), page) {
        if let Some(rows) = app
            .world()
            .get::<ui_widget::PooledList>(child)
            .map(|list| list.total_count)
            && let Some(mut state) = app.world_mut().get_mut::<ui_widget::PooledListState>(child)
        {
            state.visible_range = rows.saturating_sub(10)..rows;
        }
    }
    bevy::ecs::system::RunSystemOnce::run_system_once(app.world_mut(), dispatch_catalog_append).unwrap();
    app.world_mut().flush();
}

#[tokio::test]
async fn catalog_cleanup_scope_notices_refresh_local_song_query_without_metadata_payload() {
    // T2: scope notification reaches the mounted local query owner and the
    // existing Invoke/result path, preserving its toolbar and coalescing.
    let mut app = browser_app(crate::ui::view::songs::build);
    songs_response(&mut app, vec![music("Removed")]).await;
    let toolbar = named(&mut app, "songs_toolbar");
    for library_id in [Some("local-library".into()), None] {
        app.world_mut().trigger(crate::ui::ui_event::CatalogScopeChanged(
            lianyin_share::structs::emit::CatalogScopeChangedMsg {
                library_id,
                ..Default::default()
            },
        ));
    }
    app.world_mut().flush();
    settle_navigation(&mut app);
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "coalesce local invalidations"
    );
    songs_response(&mut app, Vec::new()).await;
    assert_empty_state(&mut app, true);
    assert!(app.world().get_entity(toolbar).is_ok());
}

#[tokio::test]
async fn catalog_related_horizontal_append_retry_and_last_card_route() {
    // T2: existing minimal route/Invoke harness; real horizontal demand and card activation.
    let params = PageArgs::from([
        ("object_id", "performer"),
        ("name", "performer"),
        ("endpoint_id", "peer"),
        ("library_id", "shared"),
        ("has_file", "false"),
    ]);
    let mut app = browser_app_with_params(crate::ui::view::artist_detail::build, params);
    register_page_fixture(
        &mut app,
        crate::router_setup::R_ALBUM_DETAIL,
        crate::ui::view::album_detail::build,
    );
    let page = active_page(app.world()).unwrap();
    let payload = |offset: usize, end: usize| ArtistDetailPayload {
        tracks: vec![music("Track")],
        total: 1,
        revision: "tracks".into(),
        related_revision: "relations".into(),
        related_total: 501,
        related_has_more: end < 501,
        albums: (offset..end)
            .map(|index| AlbumInfo {
                object_id: format!("release-{index}"),
                album: format!("Release {index}"),
                scope: lianyin_share::structs::query::CatalogViewScope {
                    personal: false,
                    endpoint_id: Some("peer".into()),
                    library_id: "shared".into(),
                    has_file: false,
                },
                ..default()
            })
            .collect(),
        ..default()
    };
    let result = related_artist_batch(take_task(&mut app), 0, 200, Ok(payload(0, 200))).await;
    apply_window(&mut app, result);
    let strip = descendants(app.world_mut(), page)
        .into_iter()
        .find(|&entity| app.world().get::<RelatedCatalogResults>(entity).is_some())
        .unwrap();
    let scroll_to_tail = |app: &mut App, loaded: usize| {
        let content = loaded as f32 * 150.0;
        app.world_mut().entity_mut(strip).insert((
            ComputedNode {
                size: Vec2::new(600.0, 180.0),
                content_size: Vec2::new(content, 180.0),
                inverse_scale_factor: 1.0,
                ..default()
            },
            ScrollPosition(Vec2::new(content - 600.0, 0.0)),
        ));
        settle_navigation(app);
    };
    scroll_to_tail(&mut app, 200);
    let failure = related_artist_batch(take_task(&mut app), 200, 1, Err(anyhow::anyhow!("offline"))).await;
    apply_window(&mut app, failure);
    settle_navigation(&mut app);
    assert!(app.world().resource::<Tasks>().0.is_empty());
    assert_eq!(app.world().get::<Children>(strip).unwrap().len(), 200);
    let retry = app
        .world_mut()
        .query_filtered::<Entity, With<CatalogDetailRetry>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    let result = related_artist_batch(take_task(&mut app), 200, 1, Ok(payload(200, 400))).await;
    apply_window(&mut app, result);
    assert_eq!(app.world().get::<Children>(strip).unwrap().len(), 400);
    scroll_to_tail(&mut app, 400);
    let result = related_artist_batch(take_task(&mut app), 400, 1, Ok(payload(400, 501))).await;
    apply_window(&mut app, result);
    assert_eq!(app.world().get::<Children>(strip).unwrap().len(), 501);
    let previous_cards: Vec<_> = app.world().get::<Children>(strip).unwrap().iter().collect();
    // A notice-style refresh atomically rereads the entire already-loaded related prefix.
    app.world_mut().trigger(RefreshCatalogView { entity: page });
    app.world_mut().flush();
    let mut task = take_task(&mut app);
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    for (offset, end, limit) in [(0, 200, 200), (200, 400, 200), (400, 501, 101)] {
        let Ivk::GetArtistTracks(reply, query) = rx.recv().await.unwrap() else {
            panic!("related refresh")
        };
        assert_eq!((query.related_offset, query.related_limit), (offset as u32, limit));
        reply.send(Ok(payload(offset, end))).unwrap();
    }
    apply_window(&mut app, run.await.unwrap().unwrap());
    assert!(app.world().get::<Children>(strip).unwrap().iter().eq(previous_cards));
    let last = *app.world().get::<Children>(strip).unwrap().last().unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: last });
    settle_navigation(&mut app);
    let mut task = take_task(&mut app);
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::GetAlbumTracks(reply, query) = rx.recv().await.unwrap() else {
        panic!("last card must reach album detail")
    };
    assert_eq!(query.object_id, "release-500");
    assert_eq!(query.scope.endpoint_id.as_deref(), Some("peer"));
    assert_eq!(query.scope.library_id, "shared");
    assert!(!query.scope.has_file);
    reply.send(Err(anyhow::anyhow!("end of route journey"))).unwrap();
    let _ = run.await.unwrap();
}

async fn related_artist_batch(
    mut task: AsyncTask,
    related_offset: u32,
    track_limit: u32,
    response: anyhow::Result<ArtistDetailPayload>,
) -> CommandQueue {
    let (ivk_tx, mut rx) = mpsc::channel(1);
    let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::GetArtistTracks(reply, query) = rx.recv().await.unwrap() else {
        panic!("expected detail query")
    };
    assert_eq!(query.related_offset, related_offset);
    assert_eq!(query.related_limit, 200);
    assert_eq!(query.limit, track_limit);
    reply.send(response).unwrap();
    run.await.unwrap().unwrap()
}

fn install_catalog_layout(app: &mut App) {
    use bevy::{
        app::HierarchyPropagatePlugin,
        camera::{ComputedCameraValues, RenderTargetInfo},
        text::{FontCx, ScaleCx, TextPipeline},
        ui::{UiRoots, UiSystems, update::propagate_ui_target_cameras},
    };
    app.add_plugins((
        HierarchyPropagatePlugin::<ComputedUiTargetCamera>::new(PostUpdate),
        HierarchyPropagatePlugin::<ComputedUiRenderTargetInfo>::new(PostUpdate),
    ))
    .init_resource::<UiScale>()
    .init_resource::<UiRoots>()
    .init_resource::<bevy::transform::StaticTransformOptimizations>()
    .init_resource::<bevy::text::RemSize>()
    .init_resource::<TextPipeline>()
    .init_resource::<FontCx>()
    .init_resource::<ScaleCx>()
    .add_systems(PostUpdate, propagate_ui_target_cameras.before(UiSystems::Layout))
    .add_systems(
        PostUpdate,
        (
            bevy::ui::clear_transient_dirty_flags,
            bevy::ui::update_ui_roots,
            bevy::ui::sync_taffy_styles_with_nodes,
            bevy::ui::mark_dirty_ui_trees,
            bevy::ui::ui_layout_system,
            bevy::ui::update_computed_nodes,
            bevy::ui::update_border_radius,
        )
            .chain()
            .in_set(bevy::ui::UiSystems::Layout),
    )
    .configure_sets(
        PostUpdate,
        (
            bevy::app::PropagateSet::<ComputedUiTargetCamera>::default(),
            bevy::app::PropagateSet::<ComputedUiRenderTargetInfo>::default(),
        )
            .after(propagate_ui_target_cameras)
            .before(UiSystems::Layout),
    );
    app.world_mut().spawn((
        Camera2d,
        Camera {
            computed: ComputedCameraValues {
                target_info: Some(RenderTargetInfo {
                    physical_size: UVec2::new(800, 600),
                    scale_factor: 1.0,
                }),
                ..default()
            },
            ..default()
        },
    ));
}

#[tokio::test]
async fn catalog_history_back_restores_each_directory_with_its_own_data() {
    // T2: production route policies, builders, Invoke/CQ and UI layout. Transport
    // replies are synthetic; history and per-page sources are real.
    use crate::router_setup::{R_ALBUMS, R_ARTISTS, R_SONGS};
    let mut app = browser_app_on_route(crate::ui::view::albums::build, PageArgs::default(), R_ALBUMS, |app| {
        install_catalog_layout(app);
        mount_grid_rows(app);
    });
    window_grid_response(&mut app, 0, 200, 500).await;
    settle_navigation(&mut app);
    let albums_page = active_page(app.world()).unwrap();
    let albums_grid = named(&mut app, "albums_grid");
    app.world_mut().get_mut::<ScrollPosition>(albums_grid).unwrap().y = 1200.0;
    settle_navigation(&mut app);
    register_page_fixture(&mut app, R_ARTISTS, crate::ui::view::artists::build);
    push_page_fixture(app.world_mut(), R_ARTISTS, PageArgs::default());
    settle_navigation(&mut app);
    window_grid_response(&mut app, 0, 200, 500).await;
    settle_navigation(&mut app);
    let artists_page = active_page(app.world()).unwrap();
    let artists_grid = named(&mut app, "artists_grid");
    app.world_mut().get_mut::<ScrollPosition>(artists_grid).unwrap().y = 1600.0;
    settle_navigation(&mut app);
    assert!(app.world().get_entity(albums_page).is_ok());
    assert!(matches!(
        app.world().get::<LocalCardItems>(artists_grid).unwrap().0[0],
        CardItem::Artist(_)
    ));
    register_page_fixture(&mut app, R_SONGS, crate::ui::view::songs::build);
    push_page_fixture(app.world_mut(), R_SONGS, PageArgs::default());
    settle_navigation(&mut app);
    songs_response(&mut app, vec![music("song")]).await;
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle_navigation(&mut app);
    assert_eq!(active_page(app.world()), Some(artists_page));
    settle_navigation(&mut app);
    let artists_grid = named(&mut app, "artists_grid");
    assert_eq!(app.world().get::<ScrollPosition>(artists_grid).unwrap().y, 1600.0);
    assert!(matches!(
        app.world().get::<LocalCardItems>(artists_grid).unwrap().0[0],
        CardItem::Artist(_)
    ));
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle_navigation(&mut app);
    settle_navigation(&mut app);
    let albums_grid = named(&mut app, "albums_grid");
    assert_eq!(app.world().get::<ScrollPosition>(albums_grid).unwrap().y, 1200.0);
    assert_eq!(app.world().get::<LocalCardItems>(albums_grid).unwrap().len(), 200);
    assert!(matches!(
        app.world().get::<LocalCardItems>(albums_grid).unwrap().0[0],
        CardItem::Album(_)
    ));
    // The main navigation creates a fresh visit; the retained root still owns its position.
    push_page_fixture(app.world_mut(), R_ARTISTS, PageArgs::default());
    settle_navigation(&mut app);
    assert_eq!(active_page(app.world()), Some(artists_page));
    assert_eq!(app.world().get::<ScrollPosition>(artists_grid).unwrap().y, 1600.0);
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "main navigation reuses loaded data"
    );
}

#[tokio::test]
async fn catalog_history_rebuilt_directory_loads_enough_rows_before_restoring_and_user_input_cancels() {
    // T2: a rebuilt directory loads enough rows before consuming history.
    // Actual UI geometry decides when the router may restore.
    let mut app = browser_app_with_setup(crate::ui::view::albums::build, PageArgs::default(), |app| {
        install_catalog_layout(app);
        mount_grid_rows(app);
    });
    window_grid_response(&mut app, 0, 200, 500).await;
    settle_navigation(&mut app);
    demand_tail(&mut app);
    window_grid_response(&mut app, 200, 200, 500).await;
    settle_navigation(&mut app);
    let original = named(&mut app, "albums_grid");
    let requested = ScrollPosition(Vec2::new(0.0, 18_000.0));
    let available_position =
        ui_widget::effective_scroll_position(&requested, app.world().get::<ComputedNode>(original).unwrap());
    app.world_mut().get_mut::<ScrollPosition>(original).unwrap().0 = available_position;
    settle_navigation(&mut app);
    push_page_fixture(app.world_mut(), "other", PageArgs::default());
    settle_navigation(&mut app);
    assert!(app.world().get_entity(original).is_err());
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle_navigation(&mut app);
    window_grid_response(&mut app, 0, 200, 500).await;
    settle_navigation(&mut app);
    let rebuilt = named(&mut app, "albums_grid");
    assert_eq!(
        app.world().get::<ScrollPosition>(rebuilt).unwrap().y,
        0.0,
        "do not clamp and consume a deep restoration against the first page"
    );
    assert_eq!(
        app.world().resource::<Tasks>().0.len(),
        1,
        "restore demand reuses the normal append path"
    );
    window_grid_response(&mut app, 200, 200, 500).await;
    settle_navigation(&mut app);
    assert_eq!(
        app.world().get::<ScrollPosition>(rebuilt).unwrap().y,
        available_position.y
    );
    // A second Back has a fresh intent. User scrolling owns the new position.
    push_page_fixture(app.world_mut(), "other", PageArgs::default());
    settle_navigation(&mut app);
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle_navigation(&mut app);
    window_grid_response(&mut app, 0, 200, 500).await;
    let interrupted = named(&mut app, "albums_grid");
    app.world_mut().trigger(ui_widget::ScrollInput {
        entity: interrupted,
        kind: ui_widget::ScrollInputKind::Wheel,
    });
    settle_navigation(&mut app);
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "cancelled restore must not demand more rows"
    );
}

#[tokio::test]
async fn catalog_history_materialized_musiclist_waits_for_the_managed_extent() {
    // T2: actual route/build Invoke/CQ -> managed list + native layout -> history
    // restore. Only transport replies and the initial user offset are supplied.
    use lianyin_share::structs::{
        identity::{DeviceType, LocalIdentityInfo},
        invoke::{GetMusiclistEntriesReturn, GetMusiclistReturn, PlaylistTrackEntry},
        music::MusicListEntryId,
        music_list::{ListKind, MusicList},
    };
    #[derive(Resource, Default)]
    struct Delivered(Option<CommandQueue>);
    fn deliver_after_list_update(world: &mut World) {
        if let Some(mut commands) = world.resource_mut::<Delivered>().0.take() {
            commands.apply(world);
        }
    }
    async fn respond(app: &mut App) {
        let mut task = take_task(app);
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        while let Some(invoke) = rx.recv().await {
            match invoke {
                Ivk::GetMusiclist(reply, args) => {
                    assert_eq!(args.id, "owner:materialized");
                    reply
                        .send(Ok(GetMusiclistReturn {
                            music_list: MusicList {
                                id: args.id,
                                name: "Materialized".into(),
                                kind: ListKind::Collection,
                                music_count: 80,
                                ..default()
                            },
                            music_ids: Vec::new(),
                            resolved_cover_hash: String::new(),
                            can_delete: true,
                            can_rename: true,
                        }))
                        .unwrap();
                }
                Ivk::GetLocalIdentity(reply) => {
                    reply
                        .send(Ok(LocalIdentityInfo {
                            public_key: "owner".into(),
                            display_name: "Fixture".into(),
                            device_type: DeviceType::Desktop,
                        }))
                        .unwrap();
                }
                Ivk::GetMusiclistEntries(reply, args) => {
                    assert_eq!(args.musiclist_id, "owner:materialized");
                    let items = (0..80)
                        .map(|index| {
                            let music = music(&format!("Track {index}"));
                            PlaylistTrackEntry {
                                live_source: None,
                                entry_id: MusicListEntryId::new(),
                                music_id: music.id.clone(),
                                music,
                                sort_order: index,
                            }
                        })
                        .collect();
                    reply
                        .send(Ok(GetMusiclistEntriesReturn {
                            items,
                            total: 80,
                            has_more: false,
                        }))
                        .unwrap();
                }
                _ => panic!("unexpected materialized-list read"),
            }
        }
        // Production replies can mount the list after its Update pass. The next
        // native layout then sees a viewport before the managed extent exists.
        app.world_mut().resource_mut::<Delivered>().0 = Some(run.await.unwrap().unwrap());
        for _ in 0..6 {
            app.update();
        }
    }
    let mut app = browser_app_on_route(
        crate::ui::view::musiclist::build,
        PageArgs::from([("id", "owner:materialized")]),
        crate::router_setup::R_MUSICLIST_DETAIL,
        |app| {
            install_catalog_layout(app);
            crate::ui::widget::pooled_music_list::tests::install_catalog_pool(app);
            app.init_resource::<Delivered>().add_systems(
                Update,
                deliver_after_list_update.after(ui_widget::PooledListSystems::Bind),
            );
            app.add_systems(
                PostUpdate,
                crate::ui::view::musiclist::scroll_restore::ready.after(bevy::ui::UiSystems::Layout),
            );
        },
    );
    respond(&mut app).await;
    let original = named(&mut app, "musiclist_list");
    app.world_mut().get_mut::<ScrollPosition>(original).unwrap().y = 720.0;
    for _ in 0..3 {
        app.update();
    }
    assert_eq!(app.world().get::<ScrollPosition>(original).unwrap().y, 720.0);
    push_page_fixture(app.world_mut(), "other", PageArgs::new());
    settle_navigation(&mut app);
    assert!(app.world().get_entity(original).is_err());
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle_navigation(&mut app);
    respond(&mut app).await;
    let restored = named(&mut app, "musiclist_list");
    assert_ne!(restored, original);
    assert_eq!(app.world().get::<ScrollPosition>(restored).unwrap().y, 720.0);
}

#[tokio::test]
async fn webdav_library_tree_missing_open_page_clears_playback_and_rejects_late_results() {
    // T2: the production notice observer, Invoke loader, CQ generation and route
    // back action must agree. A database test cannot detect stale UI playback.
    async fn missing_result(mut task: AsyncTask) -> CommandQueue {
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx }));
        let Ivk::GetLibrary(reply, args) = rx.recv().await.unwrap() else {
            panic!("library identity lookup required");
        };
        assert_eq!(args.ids, Some(vec!["root".into()]));
        reply.send(Ok(Vec::new())).unwrap();
        assert!(
            rx.recv().await.is_none(),
            "a hidden directory must not load old songs or children"
        );
        run.await.unwrap().unwrap()
    }
    fn notice(app: &mut App) {
        app.world_mut().trigger(crate::ui::ui_event::CatalogScopeChanged(
            lianyin_share::structs::emit::CatalogScopeChangedMsg {
                library_id: Some("root".into()),
                ..Default::default()
            },
        ));
        app.world_mut().flush();
    }
    let mut app = library_app_on_route(None, crate::router_setup::R_LIBRARY_DETAIL);
    register_page_fixture(&mut app, crate::router_setup::R_LIBRARY, |world, parent, _| {
        world.spawn((Node::default(), ChildOf(parent))).id()
    });
    library_response(&mut app, vec![music("Previously playable")], 1, SortOrder::Asc).await;
    let page = active_page(app.world()).unwrap();
    let old_list = named(&mut app, "library_detail_list");
    let old_header = named(&mut app, "library_detail_header");
    notice(&mut app);
    let mut stale = library_result(take_task(&mut app), vec![music("Late old member")], 1, SortOrder::Asc).await;
    notice(&mut app);
    missing_result(take_task(&mut app)).await.apply(app.world_mut());
    app.world_mut().flush();
    assert!(app.world().get::<MusicListDataSource>(page).is_none());
    assert!(app.world().get_entity(old_list).is_err());
    assert!(
        app.world().get_entity(old_header).is_err(),
        "old play actions must leave with the header"
    );
    let fallback = named(&mut app, "library_detail_missing_context");
    stale.apply(app.world_mut());
    app.world_mut().flush();
    assert!(app.world().get_entity(fallback).is_ok());
    assert!(app.world().get::<MusicListDataSource>(page).is_none());
    let back = named(&mut app, "library_detail_missing_back");
    app.world_mut().trigger(ui_widget::TapActivate { entity: back });
    app.world_mut().flush();
    settle_navigation(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id
            .as_str(),
        crate::router_setup::R_LIBRARY
    );
    assert!(app.world().get_entity(page).is_err());
    // Re-entering a hidden identity performs a fresh lookup rather than reusing
    // the removed page's rows or toolbar.
    app.world_mut()
        .resource_mut::<crate::router_setup::ResLibraryDetailContext>()
        .meta = Some(LibraryMeta {
        id: "root".into(),
        name: "Root library".into(),
        ..default()
    });
    push_page_fixture(
        app.world_mut(),
        crate::router_setup::R_LIBRARY_DETAIL,
        PageArgs::default(),
    );
    settle_navigation(&mut app);
    missing_result(take_task(&mut app)).await.apply(app.world_mut());
    app.world_mut().flush();
    let returned = active_page(app.world()).unwrap();
    assert_ne!(returned, page);
    assert!(app.world().get::<MusicListDataSource>(returned).is_none());
    let back = named(&mut app, "library_detail_missing_back");
    assert!(app.world().get_entity(back).is_ok());
}

#[tokio::test]
async fn cache_management_save_uses_row_observation_then_refreshes_to_empty() {
    // T2: mount the real catalog page and drive both generated invokes through
    // the shared dispatcher. The file list is distinct from disk byte totals.
    use lianyin_share::structs::{
        invoke::{CachedAudio, CachedAudioRef, GetAudioCachePageReturn, SaveToLibraryInvoke},
        resource::{FileContentKey, ResourceFileVersion, ResourceInstanceId, ResourceObservation},
    };
    let mut app = browser_app(crate::ui::view::music::cache::build);
    let meta = music("Private copy");
    let file = CachedAudioRef {
        original_id: meta.id.clone(),
        content_key: FileContentKey::from_blake3_hex(&"42".repeat(32)).unwrap(),
        observation: ResourceObservation {
            instance_id: ResourceInstanceId::new(),
            revision: 3,
            file_version: ResourceFileVersion {
                size: 8192,
                modified_ns: Some(500),
            },
        },
    };
    let mut items = vec![CachedAudio {
        path: "cache/music.flac".into(),
        meta,
        file: file.clone(),
    }];
    for step in 0..3 {
        let (ivk_tx, mut rx) = mpsc::channel(1);
        let run = tokio::spawn(take_task(&mut app).0.take().unwrap()(InvokeSender { ivk_tx }));
        match (step, rx.recv().await.unwrap()) {
            (0 | 2, Ivk::GetAudioCachePage(reply, query)) => {
                assert_eq!(query.offset, 0);
                reply
                    .send(Ok(GetAudioCachePageReturn {
                        total: items.len() as u32,
                        total_bytes: items.iter().map(|item| item.file.observation.file_version.size).sum(),
                        items: std::mem::take(&mut items),
                    }))
                    .unwrap();
            }
            (1, Ivk::SaveToLibrary(reply, SaveToLibraryInvoke::Cache(selected))) => {
                assert_eq!(selected, file);
                reply
                    .send(Ok(lianyin_share::structs::invoke::CatalogEditOutcome::Applied))
                    .unwrap();
            }
            _ => panic!("expected cache page, save and refresh"),
        }
        run.await.unwrap().unwrap().apply(app.world_mut());
        app.world_mut().flush();
        if step == 0 {
            let entity = named(&mut app, "audio_cache_save");
            app.world_mut().trigger(ui_widget::TapActivate { entity });
            app.world_mut().flush();
        }
    }
    assert!(
        !app.world_mut()
            .query::<&Name>()
            .iter(app.world())
            .any(|n| n.as_str() == "audio_cache_file")
    );
}
