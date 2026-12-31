//! T2: production pages, router, refresh observers and scroll session; only Invoke IO is synthetic.
use super::*;
use crate::{invoke_sender::InvokeSender, plugin::svg_icon::SvgIconPlugin, router_setup::*};
use bevy::{
    input::{
        keyboard::KeyCode,
        mouse::MouseWheel,
        touch::{TouchInput, TouchPhase},
    },
    picking::{backend::HitData, hover::HoverMap, pointer::PointerId},
};
use lianyin_share::structs::{
    emit::RemoteEndpointContent,
    invoke::Ivk,
    library::{Library, LibraryMeta, RootLibraryScrapeStatsSnapshot},
    music_list::MusicList,
    musiclist_display::MusicListDisplayMeta,
};

#[derive(Resource, Default)]
struct Tasks(Vec<AsyncTask>);
#[derive(Resource, Default)]
struct Notices(Vec<String>);

fn page(kind: BrowseKind) -> (App, Entity, Entity, Entity) {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        AssetPlugin::default(),
        SvgIconPlugin,
        TestNavigationPlugin,
        crate::ui::viewport::ViewportPlugin,
        super::super::library::LibraryPlugin,
        super::super::resources::ResourcesPlugin,
        super::super::musiclists::MusiclistsPlugin,
        ui_widget::ScrollPlugin,
        ui_widget::PullToRefreshPlugin,
    ))
    .insert_resource(crate::i18n::build_i18n("en"))
    .insert_resource(crate::ui::viewport::ViewportSize::Medium)
    .init_resource::<Assets<Image>>()
    .init_resource::<crate::plugin::ui_redraw_burst::UiRedrawBurst>()
    .init_resource::<HoverMap>()
    .init_resource::<ButtonInput<KeyCode>>()
    .add_message::<MouseWheel>()
    .add_message::<TouchInput>()
    .init_resource::<Tasks>()
    .init_resource::<Notices>()
    .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
        if let Some(run) = event.0.take() {
            tasks.0.push(AsyncTask(Some(run)));
        }
    })
    .add_observer(|event: On<ShowToast>, mut notices: ResMut<Notices>| notices.0.push(event.message.clone()));
    let icons = app
        .world()
        .resource::<crate::plugin::svg_icon::ResSvgIcons>()
        .icons
        .clone();
    app.insert_resource(crate::ui::widget::lib_item::WidgetLibItem::for_test(icons));
    let route = match kind {
        BrowseKind::Library => {
            register_page_fixture(&mut app, R_LIBRARY, super::super::library::build);
            R_LIBRARY
        }
        BrowseKind::Musiclists => {
            register_page_fixture(&mut app, R_MUSICLISTS, super::super::musiclists::build);
            R_MUSICLISTS
        }
    };
    push_page_fixture(app.world_mut(), route, PageArgs::new());
    test_support::settle_navigation(&mut app);
    let owner = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    let viewport = app
        .world_mut()
        .query_filtered::<Entity, With<bevy_ui_router::prelude::RouteScroll>>()
        .single(app.world())
        .unwrap();
    let pull = app
        .world_mut()
        .query_filtered::<Entity, With<PullToRefresh>>()
        .single(app.world())
        .unwrap();
    publish(&mut app, &["source", "empty-source"]);
    (app, owner, viewport, pull)
}

fn snapshot(endpoints: &[&str]) -> NetworkRelationshipsRefreshed {
    let mut snapshot = crate::ui::ui_event::browse_snapshot(endpoints);
    for client in snapshot.clients_mut() {
        client.browse_availability = RemoteBrowseAvailability::Ready { publication: 1 };
    }
    snapshot
}

fn publish(app: &mut App, endpoints: &[&str]) {
    app.world_mut().trigger(snapshot(endpoints));
    app.world_mut().flush();
}

fn select(app: &mut App, index: usize) {
    let library = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .route_id
        == R_LIBRARY;
    if library {
        let view = match index {
            0 => "local",
            1 => "live",
            2 => "favorites",
            3 => "source",
            _ => "empty-source",
        };
        let location = page_location(R_LIBRARY, PageArgs::from([("view", view)]));
        with_page_navigation(app.world_mut(), |nav| nav.replace(location));
        test_support::settle_navigation(app);
        return;
    }
    let bar = app
        .world_mut()
        .query_filtered::<Entity, With<super::super::musiclists::MusiclistTabBar>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(ui_widget::TabChanged {
        tab_bar_entity: bar,
        index,
    });
    app.world_mut().flush();
}

fn first_remote_tab(kind: BrowseKind) -> usize {
    match kind {
        BrowseKind::Library => super::super::library::SHARED_TAB,
        BrowseKind::Musiclists => 2,
    }
}

async fn response(mut task: AsyncTask, fail_local: bool, fail_remote: bool) -> CommandQueue {
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = task.0.take().unwrap()(InvokeSender { ivk_tx });
    let replies = async {
        while let Some(invoke) = rx.recv().await {
            match invoke {
                Ivk::GetLibrary(reply, _) => {
                    if fail_local {
                        drop(reply);
                    } else {
                        reply
                            .send(Ok(vec![Library {
                                meta: LibraryMeta {
                                    id: "local".into(),
                                    name: "Fixture library".into(),
                                    ..default()
                                },
                                ..default()
                            }]))
                            .unwrap();
                    }
                }
                Ivk::GetLocalRootLibraryScanSnapshots(reply) => {
                    reply
                        .send(Ok(vec![RootLibraryScrapeStatsSnapshot {
                            root_library_id: "local".into(),
                            can_manual_scan: true,
                            ..Default::default()
                        }]))
                        .unwrap();
                }
                Ivk::GetMusiclistsMeta(reply) => {
                    if fail_local {
                        drop(reply);
                    } else {
                        reply
                            .send(Ok(vec![MusicListDisplayMeta {
                                music_list: MusicList {
                                    id: "local".into(),
                                    name: "Fixture musiclist".into(),
                                    ..default()
                                },
                                ..default()
                            }]))
                            .unwrap();
                    }
                }
                Ivk::GetFavoritedMusiclists(reply) => {
                    if fail_local {
                        drop(reply);
                    } else {
                        reply.send(Ok(Vec::new())).unwrap();
                    }
                }
                Ivk::GetRemoteSharedLibraries(reply, params) => {
                    let endpoint = params.endpoint_id.expect("GUI always reads one selected endpoint");
                    let items = if fail_remote {
                        Err(RemoteBrowseReadFailure::Failed)
                    } else {
                        Ok(Vec::new())
                    };
                    reply
                        .send(Ok(vec![RemoteEndpointContent {
                            endpoint_id: endpoint,
                            display_name: "Source".into(),
                            items,
                        }]))
                        .unwrap();
                }
                Ivk::GetRemoteSharedMusiclists(reply, params) => {
                    let endpoint = params.endpoint_id.expect("GUI always reads one selected endpoint");
                    let items = if fail_remote {
                        Err(RemoteBrowseReadFailure::Failed)
                    } else {
                        Ok(Vec::new())
                    };
                    reply
                        .send(Ok(vec![RemoteEndpointContent {
                            endpoint_id: endpoint,
                            display_name: "Source".into(),
                            items,
                        }]))
                        .unwrap();
                }
                _ => panic!("unexpected refresh Invoke"),
            }
        }
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(3), async { tokio::join!(run, replies) })
        .await
        .unwrap();
    result.unwrap()
}

async fn complete(app: &mut App, task: AsyncTask, fail_local: bool, fail_remote: bool) {
    response(task, fail_local, fail_remote).await.apply(app.world_mut());
    app.update();
}

async fn complete_initial_read(app: &mut App) {
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(tasks.len(), 1, "first screen reads only local content");
    complete(app, tasks.remove(0), false, false).await;
    let supplementary = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    for task in supplementary {
        complete(app, task, false, false).await;
    }
}

fn local_card(app: &mut App, kind: BrowseKind) -> Entity {
    match kind {
        BrowseKind::Library => app
            .world_mut()
            .query_filtered::<Entity, With<crate::ui::widget::lib_item::UiLibraryItem>>()
            .single(app.world())
            .unwrap(),
        BrowseKind::Musiclists => app
            .world_mut()
            .query_filtered::<Entity, With<super::super::musiclists::card::MusiclistCardTarget>>()
            .single(app.world())
            .unwrap(),
    }
}

#[tokio::test]
async fn shared_catalog_refresh_current_target_settles_while_another_source_waits() {
    for kind in [BrowseKind::Library, BrowseKind::Musiclists] {
        let (mut app, owner, viewport, pull) = page(kind);
        complete_initial_read(&mut app).await;
        let first = first_remote_tab(kind);
        // The sorted first remote source starts a read. Keep its IO pending.
        select(&mut app, first);
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        assert_eq!(tasks.len(), 1);
        let other_source = tasks.remove(0);
        select(&mut app, first + 1);
        app.world_mut().trigger(RefreshRequested { entity: pull });
        app.world_mut().trigger(RefreshRequested { entity: pull });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        assert_eq!(tasks.len(), 1, "manual pull joins the selected source read");
        complete(&mut app, tasks.remove(0), false, false).await;
        assert!(
            !app.world().get::<PullToRefreshState>(pull).unwrap().refreshing,
            "another source cannot hold the current remote target open"
        );

        select(&mut app, 0);
        let tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        for task in tasks {
            complete(&mut app, task, false, false).await;
        }
        let current_card = local_card(&mut app, kind);
        app.world_mut().trigger(RefreshRequested { entity: pull });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        assert_eq!(tasks.len(), 1);
        complete(&mut app, tasks.remove(0), true, false).await;
        assert!(
            !app.world().get::<PullToRefreshState>(pull).unwrap().refreshing,
            "local failure settles without the other remote result"
        );
        assert_eq!(local_card(&mut app, kind), current_card);
        assert_eq!(app.world().resource::<Notices>().0.len(), 1);
        complete(&mut app, other_source, false, true).await;
        assert_eq!(
            app.world().resource::<Notices>().0.len(),
            1,
            "the unselected source failure cannot report against local content"
        );
        assert!(app.world().get_entity(viewport).is_ok());

        // Reuse the actual touch -> scroll session -> pull observer path.
        let window = app.world_mut().spawn_empty().id();
        app.world_mut()
            .resource_mut::<HoverMap>()
            .entry(PointerId::Touch(7))
            .or_default()
            .insert(viewport, HitData::new(Entity::PLACEHOLDER, 0.0, None, None));
        for (phase, y) in [
            (TouchPhase::Started, 0.0),
            (TouchPhase::Moved, 400.0),
            (TouchPhase::Ended, 400.0),
        ] {
            app.world_mut().write_message(TouchInput {
                phase,
                position: Vec2::new(0.0, y),
                window,
                force: None,
                id: 7,
            });
            app.update();
        }
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        assert_eq!(tasks.len(), 1, "touch reads only the selected local target");
        complete(&mut app, tasks.remove(0), false, false).await;
        assert!(!app.world().get::<PullToRefreshState>(pull).unwrap().refreshing);
        assert_eq!(local_card(&mut app, kind), current_card);
        assert!(app.world().get::<BrowseRefresh>(owner).unwrap().initial_local_ready);
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<bevy_ui_router::prelude::RouteScroll>>()
                .single(app.world())
                .unwrap(),
            viewport
        );
    }
}

#[tokio::test]
async fn shared_catalog_refresh_favorites_empty_viewport_settles_a_failed_read() {
    let (mut app, owner, viewport, pull) = page(BrowseKind::Musiclists);
    complete_initial_read(&mut app).await;
    let bar = app
        .world_mut()
        .query_filtered::<Entity, With<super::super::musiclists::MusiclistTabBar>>()
        .single(app.world())
        .unwrap();
    app.world_mut().trigger(ui_widget::TabChanged {
        tab_bar_entity: bar,
        index: 1,
    });
    app.world_mut().flush();
    let tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(tasks.len(), 1);
    for task in tasks {
        complete(&mut app, task, false, false).await;
    }
    let empty = app.world().get::<Children>(viewport).unwrap()[0];
    app.world_mut().trigger(RefreshRequested { entity: pull });
    app.world_mut().flush();
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(tasks.len(), 1);
    complete(&mut app, tasks.remove(0), true, false).await;
    assert!(app.world().get::<BrowseRefresh>(owner).unwrap().manual_target.is_none());
    assert_eq!(app.world().get::<Children>(viewport).unwrap()[0], empty);
    assert!(app.world().get_entity(viewport).is_ok());
    assert_eq!(app.world().resource::<Notices>().0.len(), 1);
}

#[tokio::test]
async fn shared_catalog_refresh_switching_targets_cancels_wait_and_suppresses_old_failure() {
    for kind in [BrowseKind::Library, BrowseKind::Musiclists] {
        let (mut app, owner, _, pull) = page(kind);
        complete_initial_read(&mut app).await;
        let first = first_remote_tab(kind);
        select(&mut app, first);
        app.world_mut().trigger(RefreshRequested { entity: pull });
        app.world_mut().flush();
        app.update();
        assert!(app.world().get::<PullToRefreshState>(pull).unwrap().refreshing);
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        let old_remote = tasks.remove(0);
        select(&mut app, first + 1);
        app.update();
        assert!(!app.world().get::<PullToRefreshState>(pull).unwrap().refreshing);
        app.world_mut().trigger(RefreshRequested { entity: pull });
        app.world_mut().flush();
        complete(&mut app, old_remote, false, true).await;
        assert!(
            app.world().get::<PullToRefreshState>(pull).unwrap().refreshing,
            "old completion cannot settle the new selected target"
        );
        assert!(app.world().resource::<Notices>().0.is_empty());
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        complete(&mut app, tasks.remove(0), false, false).await;
        assert!(app.world().get::<BrowseRefresh>(owner).unwrap().manual_target.is_none());
        select(&mut app, first);
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        app.world_mut().trigger(RefreshRequested { entity: pull });
        app.world_mut().flush();
        register_page_fixture(&mut app, R_PLAYER, |world, parent, _| {
            world.spawn((ChildOf(parent), Node::default())).id()
        });
        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        test_support::settle_navigation(&mut app);
        assert!(
            app.world().get::<BrowseRefresh>(owner).unwrap().manual_target.is_none(),
            "leaving ends the visual wait"
        );
        complete(&mut app, tasks.remove(0), false, true).await;
        assert!(app.world().resource::<Notices>().0.is_empty());
    }
}

#[tokio::test]
async fn shared_catalog_refresh_rebuilt_library_starts_with_local_content() {
    let (mut app, old_owner, _, _) = page(BrowseKind::Library);
    complete_initial_read(&mut app).await;
    select(&mut app, super::super::library::SHARED_TAB);
    assert_eq!(
        app.world().resource::<super::super::library::ActiveLibraryTab>().index,
        super::super::library::SHARED_TAB
    );
    // Tab selection may refresh remote data. Discard the old page's captured work
    // so the assertions below describe only the new page's initial reads.
    app.world_mut().resource_mut::<Tasks>().0.clear();
    // Remove the old page content, retaining the same real application Resources.
    // Router eviction policy is not under test; the actual builder must handle this input.
    app.world_mut().despawn(old_owner);
    let parent = app.world_mut().spawn(Node::default()).id();
    let owner = super::super::library::build(app.world_mut(), parent, &PageArgs::new());
    app.world_mut().flush();
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(
        tasks.len(),
        1,
        "new instance reads local content while requesting the client snapshot separately"
    );
    assert_eq!(
        app.world().resource::<super::super::library::ActiveLibraryTab>().index,
        0
    );
    response(tasks.remove(0), false, false).await.apply(app.world_mut());
    app.world_mut().flush();
    assert!(app.world().get::<BrowseRefresh>(owner).unwrap().initial_local_ready);
    assert!(
        app.world_mut()
            .query::<&Text>()
            .iter(app.world())
            .any(|text| text.0 == "Fixture library")
    );
    let card = local_card(&mut app, BrowseKind::Library);
    let mut stats = app
        .world_mut()
        .resource_mut::<Tasks>()
        .0
        .pop()
        .expect("statistics load separately");
    let (ivk_tx, mut requests) = tokio::sync::mpsc::channel(1);
    let stats_read = tokio::spawn(stats.0.take().unwrap()(InvokeSender { ivk_tx }));
    let Ivk::GetLocalRootLibraryScanSnapshots(reply) = requests.recv().await.unwrap() else {
        panic!("the card list is visible before requesting root statistics");
    };
    reply.send(Err(anyhow::anyhow!("statistics unavailable"))).unwrap();
    assert!(stats_read.await.unwrap().is_err());
    assert_eq!(local_card(&mut app, BrowseKind::Library), card);
}

// T2: a real catalog notice must supersede an already captured ordinary read.
#[tokio::test]
async fn shared_catalog_refresh_catalog_notice_supersedes_in_flight_local_read() {
    let (mut app, owner, _, _) = page(BrowseKind::Library);
    let tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(tasks.len(), 1);
    app.world_mut().trigger(crate::ui::ui_event::CatalogScopeChanged(
        lianyin_share::structs::emit::CatalogScopeChangedMsg {
            library_id: None,
            ..Default::default()
        },
    ));
    app.world_mut().flush();
    assert!(
        app.world().resource::<Tasks>().0.is_empty(),
        "notification joins in-flight local work"
    );
    for task in tasks {
        complete(&mut app, task, false, false).await;
    }
    assert!(
        app.world_mut()
            .query::<&crate::ui::widget::lib_item::UiLibraryItem>()
            .iter(app.world())
            .next()
            .is_none(),
        "pre-notice content must not install after catalog admission"
    );
    let mut follow_up = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(follow_up.len(), 1);
    complete(&mut app, follow_up.pop().unwrap(), false, false).await;
    assert!(app.world().get::<BrowseRefresh>(owner).unwrap().local.is_none());
    assert_eq!(
        app.world_mut()
            .query::<&crate::ui::widget::lib_item::UiLibraryItem>()
            .iter(app.world())
            .count(),
        1
    );
}

async fn remote_response(mut task: AsyncTask, outcome: Result<bool, RemoteBrowseReadFailure>) -> CommandQueue {
    let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
    let run = task.0.take().unwrap()(InvokeSender { ivk_tx });
    let reply = async {
        match rx.recv().await.unwrap() {
            Ivk::GetRemoteSharedLibraries(reply, params) => {
                assert_eq!(params.endpoint_id.as_deref(), Some("source"));
                reply
                    .send(Ok(vec![RemoteEndpointContent {
                        endpoint_id: "source".into(),
                        display_name: "Stale response name".into(),
                        items: outcome.map(|nonempty| {
                            if nonempty {
                                vec![Library {
                                    meta: LibraryMeta {
                                        id: "remote".into(),
                                        name: "Remote fixture".into(),
                                        ..default()
                                    },
                                    ..default()
                                }]
                            } else {
                                Vec::new()
                            }
                        }),
                    }]))
                    .unwrap();
            }
            Ivk::GetRemoteSharedMusiclists(reply, params) => {
                assert_eq!(params.endpoint_id.as_deref(), Some("source"));
                reply
                    .send(Ok(vec![RemoteEndpointContent {
                        endpoint_id: "source".into(),
                        display_name: "Stale response name".into(),
                        items: outcome.map(|nonempty| {
                            if nonempty {
                                vec![MusicListDisplayMeta {
                                    music_list: MusicList {
                                        id: "remote".into(),
                                        name: "Remote fixture".into(),
                                        ..default()
                                    },
                                    ..default()
                                }]
                            } else {
                                Vec::new()
                            }
                        }),
                    }]))
                    .unwrap();
            }
            _ => panic!("selected remote read"),
        }
    };
    let (result, ()) = tokio::join!(run, reply);
    result.unwrap()
}

fn has_text(app: &mut App, caption: &str) -> bool {
    app.world_mut()
        .query::<&Text>()
        .iter(app.world())
        .any(|text| text.0 == caption)
}

#[tokio::test]
async fn shared_catalog_refresh_library_reads_only_the_catalog_and_offers_retry() {
    use lianyin_share::structs::{identity::PeerRelationViewKind, permission::Permissions};

    let (mut app, _, _, pull) = page(BrowseKind::Library);
    complete_initial_read(&mut app).await;
    let mut update = snapshot(&["source", "audio-only"]);
    for client in update.clients_mut() {
        let facts = &mut client.relationship_view.facts;
        facts.kinds = vec![PeerRelationViewKind::BoundDevice];
        facts.effective_remote_permissions = Some(if client.endpoint_id == "source" {
            Permissions::LIB_READ_META | Permissions::AUDIO_SOURCE_READ
        } else {
            Permissions::AUDIO_SOURCE_READ
        });
    }
    app.world_mut().trigger(update);
    app.world_mut().flush();
    let tabs = &app
        .world()
        .resource::<super::super::library::RemoteLibraryTabData>()
        .tabs;
    assert_eq!(
        tabs.iter().map(|(id, _, _)| id.as_str()).collect::<Vec<_>>(),
        ["source"]
    );

    select(&mut app, first_remote_tab(BrowseKind::Library));
    let mut pending = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(pending.len(), 1);
    remote_response(pending.remove(0), Err(RemoteBrowseReadFailure::Unavailable))
        .await
        .apply(app.world_mut());
    app.update();
    assert!(has_text(&mut app, "Could not load music libraries"));
    assert!(!has_text(&mut app, "Loading..."));

    use bevy::input_focus::{FocusCause, InputFocus, tab_navigation::TabNavigationDisabled};
    let (button, panel) = app
        .world_mut()
        .query_filtered::<(Entity, &Node, &ChildOf), With<super::super::library::shared_status::SharedReadRetry>>()
        .iter(app.world())
        .find(|(_, node, _)| node.display != Display::None)
        .map(|(button, _, parent)| (button, parent.parent()))
        .expect("retry button is visible");
    app.init_resource::<InputFocus>();
    app.world_mut()
        .resource_mut::<InputFocus>()
        .set(button, FocusCause::Navigated);
    app.world_mut().trigger(ui_widget::TapActivate { entity: button });
    app.world_mut().flush();
    assert!(app.world().get::<TabNavigationDisabled>(button).is_some());
    assert_eq!(app.world().resource::<InputFocus>().get(), Some(panel));
    let mut pending = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(pending.len(), 1);
    remote_response(pending.remove(0), Ok(true))
        .await
        .apply(app.world_mut());
    app.update();
    assert!(has_text(&mut app, "Remote fixture"));
    assert!(!app.world().get::<PullToRefreshState>(pull).unwrap().refreshing);

    app.world_mut().trigger(RefreshRequested { entity: pull });
    app.world_mut().flush();
    let mut pending = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(pending.len(), 1);
    remote_response(pending.remove(0), Ok(false))
        .await
        .apply(app.world_mut());
    app.update();
    assert!(!has_text(&mut app, "Remote fixture"));
    assert!(!app.world().get::<PullToRefreshState>(pull).unwrap().refreshing);
}

#[tokio::test]
async fn shared_catalog_refresh_revalidation_empty_success_and_republication_keep_source_ownership() {
    for kind in [BrowseKind::Library, BrowseKind::Musiclists] {
        let (mut app, owner, _, pull) = page(kind);
        complete_initial_read(&mut app).await;
        let source_tab = first_remote_tab(kind) + usize::from(kind == BrowseKind::Musiclists);
        select(&mut app, source_tab);
        let selected = selected_target(app.world(), kind);
        assert!(
            has_text(&mut app, "Loading..."),
            "{kind:?} on {selected:?}: a first pending read is distinct from confirmed empty"
        );
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        remote_response(tasks.remove(0), Ok(true)).await.apply(app.world_mut());
        app.update();
        assert!(has_text(&mut app, "Remote fixture"));
        app.world_mut().trigger(RefreshRequested { entity: pull });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        remote_response(tasks.remove(0), Err(RemoteBrowseReadFailure::Revalidating))
            .await
            .apply(app.world_mut());
        app.update();
        assert!(
            has_text(&mut app, "Remote fixture"),
            "revalidation retains valid content"
        );
        assert!(!app.world().get::<PullToRefreshState>(pull).unwrap().refreshing);
        assert!(app.world().resource::<Notices>().0.is_empty());

        let mut pending = snapshot(&["source", "empty-source", "unconfirmed-source"]);
        for client in pending.clients_mut() {
            if client.endpoint_id != "empty-source" {
                client.browse_availability = RemoteBrowseAvailability::Unconfirmed;
                client.relationship_view.facts.effective_remote_permissions = None;
            }
        }
        app.world_mut().trigger(pending);
        app.world_mut().flush();
        assert!(has_text(&mut app, "Remote fixture"));
        let count = match kind {
            BrowseKind::Library => app
                .world()
                .resource::<super::super::library::RemoteLibraryTabData>()
                .tabs
                .len(),
            BrowseKind::Musiclists => app
                .world()
                .resource::<super::super::musiclists::RemoteMusiclistTabData>()
                .tabs
                .len(),
        };
        assert_eq!(
            count, 2,
            "unconfirmed new peers do not appear, previously published sources remain"
        );
        let mut recovered = snapshot(&["source", "empty-source"]);
        recovered.clients_mut()[0].browse_availability = RemoteBrowseAvailability::Ready { publication: 2 };
        app.world_mut().trigger(NetworkRelationshipsRefreshed {
            clients: recovered.clients.clone(),
            ..snapshot(&[])
        });
        app.world_mut().flush();
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        assert_eq!(tasks.len(), 1, "only the selected recovered source is read");
        let mut old_completion = remote_response(tasks.remove(0), Ok(true)).await;
        // Explicit withdrawal removes the entry. A subsequent snapshot must not
        // admit the old CQ even if it carries the same publication number.
        let mut withdrawn = NetworkRelationshipsRefreshed {
            clients: recovered.clients.clone(),
            ..snapshot(&[])
        };
        withdrawn.clients_mut()[0]
            .relationship_view
            .facts
            .effective_remote_permissions = Some(lianyin_share::structs::permission::Permissions::empty());
        app.world_mut().trigger(withdrawn);
        app.world_mut().flush();
        if kind == BrowseKind::Library {
            assert_eq!(selected_target(app.world(), kind), None);
        } else {
            assert!(matches!(
                selected_target(app.world(), kind),
                Some(BrowseTarget::Local(_))
            ));
        }
        recovered.clients_mut()[0].browse_availability = RemoteBrowseAvailability::Ready { publication: 2 };
        app.world_mut().trigger(recovered);
        app.world_mut().flush();
        old_completion.apply(app.world_mut());
        app.update();
        assert!(!has_text(&mut app, "Remote fixture"));
        if kind == BrowseKind::Musiclists {
            assert!(app.world().get::<BrowseRefresh>(owner).unwrap().in_flight.is_empty());
            // The existing musiclist tab returns to local when its device leaves.
            let tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
            for task in tasks {
                complete(&mut app, task, false, false).await;
            }
            select(&mut app, source_tab);
        }
        let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
        remote_response(tasks.remove(0), Ok(false)).await.apply(app.world_mut());
        app.update();
        assert!(!has_text(&mut app, "Loading..."));
        let empty = match kind {
            BrowseKind::Library => {
                let data = app.world().resource::<super::super::library::RemoteLibraryTabData>();
                assert!(data.confirmed_empty.contains("source"));
                data.tabs.iter().find(|(id, _, _)| id == "source").unwrap().2.len()
            }
            BrowseKind::Musiclists => app
                .world()
                .resource::<super::super::musiclists::RemoteMusiclistTabData>()
                .tabs[1]
                .2
                .len(),
        };
        assert_eq!(
            empty, 0,
            "confirmed empty replaces only that source content and keeps its tab"
        );
    }
}

#[tokio::test]
async fn remote_sharing_lists_radio_only_and_mixed_devices_at_both_viewports() {
    use lianyin_share::structs::{
        audio_input::{AudioSourceKind, PublishedAudioSource},
        identity::PeerRelationViewKind,
        permission::Permissions,
    };
    let (mut app, _, _, _) = page(BrowseKind::Library);
    app.init_resource::<bevy::input_focus::InputFocus>();
    complete_initial_read(&mut app).await;
    let radio = crate::zone_test_support::target("fixture").host_endpoint_id.to_string();
    let mixed = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a";
    let mut update = snapshot(&[mixed, &radio]);
    update.clients_mut()[0].display_name = "Mixed desktop".into();
    update.clients_mut()[1].display_name = "Radio receiver".into();
    for client in update.clients_mut() {
        client.relationship_view.facts.kinds = vec![PeerRelationViewKind::BoundDevice];
        client.relationship_view.facts.effective_remote_permissions = Some(Permissions::AUDIO_SOURCE_READ);
    }
    update.clients_mut()[0]
        .relationship_view
        .facts
        .effective_remote_permissions = Some(Permissions::AUDIO_SOURCE_READ | Permissions::LIB_READ_META);
    let mut renamed = NetworkRelationshipsRefreshed {
        clients: update.clients.clone(),
        ..snapshot(&[])
    };
    renamed.clients_mut()[0].nickname = "Renamed desktop".into();
    app.world_mut().trigger(update);
    let shared = page_location(R_LIBRARY, PageArgs::from([("view", "shared")]));
    with_page_navigation(app.world_mut(), |nav| nav.replace(shared));
    test_support::settle_navigation(&mut app);
    let tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(tasks.len(), 2);
    let mut requested = std::collections::HashSet::new();
    for mut task in tasks {
        let (ivk_tx, mut requests) = tokio::sync::mpsc::channel(1);
        let task = task.0.take().unwrap()(InvokeSender { ivk_tx });
        let provide_radio = async {
            let Ivk::ListPeerAudioSources(reply, args) = requests.recv().await.unwrap() else {
                panic!("directory should request only radio-permitted peers");
            };
            let result = if args.endpoint_id == radio {
                Err(anyhow::anyhow!("first read unavailable"))
            } else {
                Ok(vec![PublishedAudioSource {
                    id: uuid::Uuid::nil(),
                    name: "Mixed signal".into(),
                    kind: AudioSourceKind::Network,
                }])
            };
            requested.insert(args.endpoint_id);
            reply.send(result).unwrap();
        };
        let (result, ()) = tokio::join!(task, provide_radio);
        result.unwrap().apply(app.world_mut());
    }
    app.update();
    assert_eq!(requested, [radio.clone(), mixed.to_owned()].into());
    assert!(!has_text(&mut app, "Radio receiver"));
    assert!(has_text(&mut app, "Could not load sources"));
    let retry = app
        .world_mut()
        .query::<(Entity, &Name)>()
        .iter(app.world())
        .find(|(_, name)| name.as_str() == "audio-source-read-retry")
        .map(|(entity, _)| entity)
        .expect("directory offers radio retry");
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    let mut retry_tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(retry_tasks.len(), 1, "only the failed peer is retried");
    let (ivk_tx, mut requests) = tokio::sync::mpsc::channel(1);
    let task = retry_tasks.remove(0).0.take().unwrap()(InvokeSender { ivk_tx });
    let reply = async {
        let Ivk::ListPeerAudioSources(reply, request) = requests.recv().await.unwrap() else {
            panic!("the directory retry must read published radio");
        };
        assert_eq!(request.endpoint_id, radio);
        reply
            .send(Ok(vec![PublishedAudioSource {
                id: uuid::Uuid::nil(),
                name: "Radio signal".into(),
                kind: AudioSourceKind::Network,
            }]))
            .unwrap();
    };
    let (result, ()) = tokio::join!(task, reply);
    result.unwrap().apply(app.world_mut());
    app.update();
    assert!(!has_text(&mut app, "Could not load sources"));
    assert!(has_text(&mut app, "Radio receiver"));
    assert!(has_text(&mut app, "Mixed desktop"));

    let radio_location = page_location(R_LIBRARY, PageArgs::from([("view", radio.as_str())]));
    let window = app
        .world_mut()
        .spawn((bevy::window::PrimaryWindow, Window::default()))
        .id();
    for (width, show_sidebar) in [(390.0, false), (1120.0, true)] {
        app.world_mut()
            .get_mut::<Window>(window)
            .unwrap()
            .resolution
            .set(width, 760.0);
        app.update();
        let (sidebar, navigation) = app
            .world_mut()
            .query_filtered::<(&Node, &bevy::input_focus::tab_navigation::TabNavigationDisabled), With<super::super::library::LibraryTabBar>>()
            .single(app.world())
            .unwrap();
        assert_eq!(sidebar.display != Display::None, show_sidebar);
        assert_eq!(!navigation.0, show_sidebar);
        with_page_navigation(app.world_mut(), |nav| nav.push(radio_location.clone()));
        test_support::settle_navigation(&mut app);
        assert!(has_text(&mut app, "Radio signal"));
        assert!(!has_text(&mut app, "Shared libraries"));
        assert!(app.world().resource::<Tasks>().0.is_empty());
        with_page_navigation(app.world_mut(), |nav| nav.back());
        test_support::settle_navigation(&mut app);
        let focused = app.world().resource::<bevy::input_focus::InputFocus>().get().unwrap();
        assert_eq!(
            app.world().get::<PageLink>(focused).and_then(PageLink::location),
            Some(&radio_location)
        );
        // Returning to the directory may refresh publications. Requests are coalesced.
        app.world_mut().resource_mut::<Tasks>().0.clear();
    }
    let mixed_location = page_location(R_LIBRARY, PageArgs::from([("view", mixed)]));
    with_page_navigation(app.world_mut(), |nav| nav.push(mixed_location));
    test_support::settle_navigation(&mut app);
    assert!(has_text(&mut app, "Mixed signal"));
    let mut tasks = std::mem::take(&mut app.world_mut().resource_mut::<Tasks>().0);
    assert_eq!(tasks.len(), 1, "only a selected device requests its libraries");
    let (ivk_tx, mut requests) = tokio::sync::mpsc::channel(1);
    let task = tasks.remove(0).0.take().unwrap()(InvokeSender { ivk_tx });
    let provide_library = async {
        let Ivk::GetRemoteSharedLibraries(reply, request) = requests.recv().await.unwrap() else {
            panic!("selected mixed device requests its libraries");
        };
        assert_eq!(request.endpoint_id.as_deref(), Some(mixed));
        reply
            .send(Ok(vec![RemoteEndpointContent {
                endpoint_id: mixed.into(),
                display_name: "Mixed desktop".into(),
                items: Ok(vec![Library {
                    meta: LibraryMeta {
                        id: "mixed-library".into(),
                        name: "Mixed library".into(),
                        ..default()
                    },
                    ..default()
                }]),
            }]))
            .unwrap();
    };
    let (result, ()) = tokio::join!(task, provide_library);
    result.unwrap().apply(app.world_mut());
    app.update();
    assert!(has_text(&mut app, "Mixed library"));
    assert!(has_text(&mut app, "Mixed signal"));

    // Keep the mounted radio button across rename and inspect the actual playback request.
    use crate::ui::player_state_cache::PlayerStateCache;
    use lianyin_share::structs::player_state::{ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};
    let target = crate::zone_test_support::target("radio-zone");
    let mut cache = PlayerStateCache::default();
    cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
        local_endpoint_id: Some(target.host_endpoint_id),
        control_authority_revision: 1,
        authority: ZoneControlAuthorityState::Active { target },
        summaries: Vec::new(),
    });
    app.insert_resource(cache);
    let button = app
        .world_mut()
        .query::<(&Name, &ChildOf)>()
        .iter(app.world())
        .find(|(name, _)| name.as_str() == "library-source-copy")
        .unwrap()
        .1
        .parent();
    app.world_mut().trigger(renamed);
    app.update();
    app.world_mut().trigger(ui_widget::TapActivate { entity: button });
    app.world_mut().flush();
    let mut task = app.world_mut().resource_mut::<Tasks>().0.pop().unwrap();
    let (ivk_tx, mut requests) = tokio::sync::mpsc::channel(1);
    let play = task.0.take().unwrap()(InvokeSender { ivk_tx });
    let check = async {
        let Ivk::Sequenced { request, .. } = requests.recv().await.unwrap() else {
            panic!("expected ordered playback")
        };
        let Ivk::PlayAudioSourceQueue(reply, request) = *request else {
            panic!("expected radio playback")
        };
        assert_eq!(request.queue_name, "Renamed desktop");
        assert!(
            matches!(request.source,lianyin_share::structs::invoke::AudioSourceSelection::Saved{endpoint_id:Some(id),..} if id.to_string()==mixed)
        );
        reply
            .send(Ok(lianyin_share::structs::invoke::PlaybackReceipt::Prepared {
                zone_id: "radio-zone".into(),
            }))
            .unwrap();
    };
    let (result, ()) = tokio::join!(play, check);
    result.unwrap();
}
