//! Real Native surface + original load task/Invoke completion + DS menu lifecycle.
use super::*;
use ui_widget::design_system as ds;

fn ux_app() -> App {
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::window::WindowPlugin {
            primary_window: None,
            ..default()
        },
        bevy::asset::AssetPlugin::default(),
        bevy::scene::ScenePlugin,
        bevy::camera::visibility::VisibilityPlugin,
        bevy::input::InputPlugin,
        bevy::input_focus::InputFocusPlugin,
        bevy::ui_widgets::ButtonPlugin,
        bevy::ui_widgets::MenuPlugin,
        ui_widget::DragGuardPlugin,
        ds::DesignSystemPlugin,
        TestNavigationPlugin,
    ));
    app.init_asset::<bevy::mesh::Mesh>()
        .init_asset::<bevy::mesh::skinning::SkinnedMeshInverseBindposes>();
    let mut app = configure_routed_playlist_app(app);
    app.add_systems(
        Update,
        crate::ui::widget::pooled_music_list::sync_music_list_projection
            .in_set(crate::ui::widget::pooled_music_list::MusicListPresentation),
    );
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

async fn fail_window(app: &mut App, owner: Entity, requested_queue: &str) {
    let target = app
        .world()
        .resource::<PlayerStateCache>()
        .effective_current_target()
        .unwrap()
        .clone();
    let directory = app.world().get::<AllPlaylistsMeta>(owner).unwrap().clone();
    surface::request(app.world_mut(), owner);
    app.world_mut().flush();
    apply_captured_playlist_calls(app, |request| match request {
        Ivk::GetZoneQueues(reply, args) => {
            assert_eq!(args.target, target);
            reply
                .send(Ok(lianyin_share::structs::invoke::GetZoneQueuesReturn {
                    directory: lianyin_share::structs::zone_control::ZoneQueues {
                        target: target.clone(),
                        revision: directory.revision,
                        queues: directory.queues.to_vec(),
                    },
                    browse_queue_id: Some(requested_queue.into()),
                }))
                .unwrap();
        }
        Ivk::GetZoneQueueWindow(reply, args) => {
            assert_eq!(args.target, target);
            assert_eq!(args.queue_id, requested_queue);
            reply
                .send(Err(anyhow::anyhow!("synthetic window refresh failure")))
                .unwrap();
        }
        other => panic!("unexpected Queue read: {:?}", std::mem::discriminant(&other)),
    })
    .await;
    app.update();
}

#[tokio::test]
async fn queue_refresh_ux_actual_failure_retains_same_queue_content_search_scroll_and_retry() {
    let mut app = ux_app();
    app.insert_resource(PlaylistTitleFixture("Retained track"));
    let owner = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 80)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    app.update();
    let list = native_queue_class_entity(app.world_mut(), "queue-list");
    // Exercise the existing UI search input, not only a Failed enum.
    let search = app
        .world_mut()
        .query::<(Entity, &ui_widget::TextInputValue)>()
        .iter(app.world())
        .next()
        .unwrap()
        .0;
    app.world_mut().get_mut::<ui_widget::TextInputValue>(search).unwrap().0 = "retained".into();
    app.update();
    app.update();
    app.world_mut()
        .entity_mut(list)
        .remove::<PlaylistPendingFocus>()
        .insert(ScrollPosition(Vec2::new(0.0, 520.0)));
    assert_ne!(
        app.world().get::<Node>(list).unwrap().display,
        Display::None,
        "the fixture has readable filtered rows before refreshing"
    );
    fail_window(&mut app, owner, "queue-a").await;
    assert_eq!(
        app.world().get::<loading::PlaylistLoadState>(owner),
        Some(&loading::PlaylistLoadState::Failed)
    );
    assert_ne!(
        app.world().get::<Node>(list).unwrap().display,
        Display::None,
        "a same-Queue refresh failure keeps readable rows"
    );
    assert!(
        !app.world()
            .get::<PlaylistCurrentSort>(owner)
            .unwrap()
            .write_gate
            .is_ready()
    );
    assert_eq!(app.world().get::<MusicListDataSource>(owner).unwrap().items.len(), 80);
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 520.0);
    assert_eq!(
        app.world()
            .get::<crate::ui::widget::pooled_music_list::MusicListFilter>(owner)
            .unwrap()
            .query,
        "retained"
    );
    let retry_label = app.world().resource::<crate::i18n::I18n>().t("catalog-detail-retry");
    let label = app
        .world_mut()
        .query::<(Entity, &Text)>()
        .iter(app.world())
        .find_map(|(entity, text)| (text.0 == retry_label).then_some(entity))
        .unwrap();
    let retry = std::iter::successors(Some(label), |entity| {
        app.world().get::<ChildOf>(*entity).map(ChildOf::parent)
    })
    .find(|entity| app.world().get::<bevy::ui_widgets::Button>(*entity).is_some())
    .unwrap();
    app.world_mut().trigger(ui_widget::TapActivate { entity: retry });
    app.world_mut().flush();
    app.update();
    routed_playlist_task_queue(&mut app, "queue-a", 80)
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
    assert_eq!(native_queue_class_entity(app.world_mut(), "queue-list"), list);
    assert_eq!(app.world().get::<ScrollPosition>(list).unwrap().y, 520.0);
    assert_eq!(
        app.world().get::<loading::PlaylistLoadState>(owner),
        Some(&loading::PlaylistLoadState::Ready)
    );
}

#[tokio::test]
async fn queue_refresh_ux_failed_different_queue_cannot_display_previous_rows_as_new_queue() {
    let mut app = ux_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    fail_window(&mut app, owner, "queue-b").await;
    assert!(
        app.world().get::<PlaylistPageSourceContext>(owner).is_none(),
        "the failed replacement retires the previous Queue action binding"
    );
    let list = native_queue_class_entity(app.world_mut(), "queue-list");
    assert_eq!(app.world().get::<Node>(list).unwrap().display, Display::None);
}

#[tokio::test]
async fn queue_refresh_ux_equivalent_directory_keeps_open_native_menus_and_focus() {
    let mut app = ux_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    app.update();
    {
        let class = "queue-more";
        let root = native_queue_class_entity(app.world_mut(), class);
        let popup = app.world().get::<ds::Popup>(root).unwrap().clone();
        app.world_mut().trigger(Activate { entity: popup.trigger });
        app.world_mut().flush();
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(popup.panel),
            Some(&Visibility::Visible),
            "fixture opened real {class}"
        );
        let items = app
            .world()
            .get::<Children>(popup.panel)
            .unwrap()
            .iter()
            .collect::<Vec<_>>();
        let focused = items[0];
        app.world_mut()
            .resource_mut::<bevy::input_focus::InputFocus>()
            .set(focused, bevy::input_focus::FocusCause::Navigated);
        surface::request(app.world_mut(), owner);
        app.world_mut().flush();
        routed_playlist_task_queue(&mut app, "queue-a", 2)
            .await
            .apply(app.world_mut());
        app.world_mut().flush();
        app.update();
        app.update();
        assert_eq!(
            app.world().get::<Visibility>(popup.panel),
            Some(&Visibility::Visible),
            "equivalent read keeps {class} open"
        );
        assert_eq!(
            app.world()
                .get::<Children>(popup.panel)
                .unwrap()
                .iter()
                .collect::<Vec<_>>(),
            items
        );
        assert_eq!(
            app.world().resource::<bevy::input_focus::InputFocus>().get(),
            Some(focused)
        );
        app.world_mut().trigger(bevy::ui_widgets::RequestClose { source: root });
        app.world_mut().flush();
    }
}

#[tokio::test]
async fn queue_refresh_ux_new_queue_retires_old_menu_actions_in_the_retained_shell() {
    let mut app = ux_app();
    let owner = surface::active_container(app.world_mut()).unwrap();
    routed_playlist_task_queue(&mut app, "queue-a", 2)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    app.update();
    let root = native_queue_class_entity(app.world_mut(), "queue-more");
    let popup = app.world().get::<ds::Popup>(root).unwrap().clone();
    app.world_mut().trigger(Activate { entity: popup.trigger });
    app.world_mut().flush();
    app.update();
    assert_eq!(app.world().get::<Visibility>(popup.panel), Some(&Visibility::Visible));
    let old = app.world().get::<Children>(popup.panel).unwrap()[0];
    surface::request(app.world_mut(), owner);
    app.world_mut().flush();
    routed_playlist_task_queue_with_targets(&mut app, "queue-b", "queue-a", 2, None)
        .await
        .apply(app.world_mut());
    app.world_mut().flush();
    app.update();
    app.update();
    assert_eq!(native_queue_class_entity(app.world_mut(), "queue-more"), root);
    assert_eq!(
        app.world().get::<PlaylistPageSourceContext>(owner).unwrap().queue_id,
        "queue-b"
    );
    assert_eq!(app.world().get::<Visibility>(popup.panel), Some(&Visibility::Hidden));
    assert!(
        app.world().get_entity(old).is_err(),
        "old queued activation must not resolve the Entity as a new Queue action"
    );
    app.world_mut().trigger(ui_widget::TapActivate { entity: old });
    app.world_mut().flush();
    assert!(app.world().resource::<CapturedPlaylistTasks>().0.is_empty());
}
