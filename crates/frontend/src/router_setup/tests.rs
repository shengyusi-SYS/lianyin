//! T2: the public router, Scene runtime and application projection must agree.
use super::test_support::TestNavigationPlugin;
use super::*;

#[test]
fn idle_route_initialization_does_not_require_exclusive_world_access() {
    // T1: production discovery systems leave independent work schedulable.
    use bevy::ecs::system::IntoSystem;
    let mut world = World::new();
    let mut pages = IntoSystem::into_system(super::initialize_pages);
    assert!(!pages.initialize(&mut world).is_exclusive());
    let mut settings = IntoSystem::into_system(view::settings::initialize_route_layouts);
    assert!(!settings.initialize(&mut world).is_exclusive());
}

fn app() -> App {
    let mut app = App::new();
    app.add_plugins((MinimalPlugins, TestNavigationPlugin));
    app.update();
    app
}
fn settle(app: &mut App) {
    for _ in 0..32 {
        app.update();
        let state = app.world().resource::<PageNavigationState>();
        if !state.has_pending() && state.current().is_some() {
            return;
        }
    }
    let state = app.world().resource::<PageNavigationState>();
    panic!(
        "page navigation did not publish: pending={} current={:?} request={:?}",
        state.has_pending(),
        state.current(),
        app.world()
            .resource::<RouterSnapshots>()
            .request(state.handle.unwrap(), state.last_request.unwrap())
    );
}
#[test]
fn settings_keeps_the_layout_but_rebuilds_departed_details_on_back() {
    for route in [R_SETTINGS_GENERAL, R_SETTINGS_DATA] {
        let mut app = app();
        push_page_fixture(app.world_mut(), route, PageArgs::new());
        settle(&mut app);
        let source = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        let outlets = app
            .world_mut()
            .query_filtered::<Entity, With<DefaultOutlet>>()
            .iter(app.world())
            .collect::<Vec<_>>();
        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle(&mut app);
        assert!(app.world().get_entity(source).is_err(), "{route} releases its page");
        assert_eq!(outlets.len(), 3, "root, main shell and settings layout");
        assert!(outlets.iter().all(|entity| app.world().get_entity(*entity).is_ok()));
        assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        settle(&mut app);
        let returned = app.world().resource::<PageNavigationState>().current().unwrap();
        assert_eq!(returned.route_id, route);
        assert_ne!(returned.instance(), Some(source), "{route} rebuilds on Back");
        assert!(outlets.iter().all(|entity| app.world().get_entity(*entity).is_ok()));
    }
}

#[test]
fn browse_roots_reuse_their_instances_across_main_navigation_and_back() {
    let mut app = app();
    let mut sources = Vec::new();
    for route in [R_PLAYER, R_HOME, R_LIBRARY, R_MUSICLISTS, R_SONGS, R_ALBUMS, R_ARTISTS] {
        push_page_fixture(app.world_mut(), route, PageArgs::new());
        settle(&mut app);
        sources.push((
            route,
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance()
                .unwrap(),
        ));
    }
    let player = sources[0].1;
    push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
    settle(&mut app);
    for &(route, source) in &sources {
        assert!(
            app.world().get_entity(source).is_ok(),
            "{route} survives global departure"
        );
        push_page_fixture(app.world_mut(), route, PageArgs::new());
        settle(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance(),
            Some(source)
        );
        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance(),
            Some(player),
            "pushing Player after Back must reuse its original instance"
        );
        let player_instances = app
            .world_mut()
            .query::<&PageMount>()
            .iter(app.world())
            .filter(|mount| mount.route == R_PLAYER)
            .count();
        assert_eq!(player_instances, 1, "Player must not accumulate retained copies");
        assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        settle(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance(),
            Some(source)
        );
    }
}

#[test]
fn all_application_destinations_publish_and_back_restores_parameters() {
    let mut app = app();
    for route in ROUTES {
        let args = PageArgs::from([
            ("name", ""),
            ("album_artist", "A/B"),
            ("id", "one"),
            ("lib_id", "library"),
        ]);
        push_page_fixture(app.world_mut(), route, args.clone());
        settle(&mut app);
        let state = app.world().resource::<PageNavigationState>();
        let current = state.current().unwrap();
        assert_eq!(current.route_id, route);
        assert_eq!(current.params.raw("name"), Some(""));
        assert_eq!(current.params.raw("album_artist"), Some("A/B"));
        assert_eq!(current.params.raw("id"), Some("one"));
        assert_eq!(current.params.raw("lib_id"), Some("library"));
    }
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), ROUTES.len());
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle(&mut app);
    let state = app.world().resource::<PageNavigationState>();
    assert_eq!(state.current().unwrap().route_id, R_SETTINGS_ABOUT);
    assert_eq!(state.current().unwrap().params.raw("tab"), Some("about"));
    assert_eq!(state.depth(), ROUTES.len() - 1);
}
#[test]
fn replacement_removes_old_page_and_keeps_the_host() {
    let mut app = app();
    let host = app
        .world_mut()
        .query_filtered::<Entity, With<RouterHostRegistration>>()
        .single(app.world())
        .unwrap();
    push_page_fixture(app.world_mut(), R_SETTINGS_GENERAL, PageArgs::new());
    settle(&mut app);
    let old = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    with_page_navigation(app.world_mut(), |nav| {
        nav.replace(page_location(R_PLAYER, PageArgs::new()))
    })
    .unwrap()
    .unwrap();
    settle(&mut app);
    assert!(app.world().get_entity(old).is_err());
    assert!(app.world().get_entity(host).is_ok());
    assert_eq!(app.world().resource::<PageNavigationState>().depth(), 1);
    assert!(!with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
}

#[test]
fn legacy_addresses_replace_their_entry_without_an_extra_back_step() {
    for (source, query, route, path, canonical_query) in [
        ("/resources", "", R_LIBRARY, "/library", "view=live"),
        ("/music/playlists", "", R_PLAYLISTS, "/playlists", ""),
        (
            "/albums",
            "scope=collected",
            R_COLLECTED,
            "/music/collected",
            "view=albums",
        ),
        (
            "/settings",
            "tab=audio&section=devices",
            R_CONNECTION,
            "/connection",
            "section=devices",
        ),
        (
            "/settings/audio",
            "section=devices",
            R_CONNECTION,
            "/connection",
            "section=devices",
        ),
        (
            "/connection/audio",
            "section=outputs",
            R_CONNECTION_OUTPUTS,
            "/connection/outputs",
            "",
        ),
        (
            "/settings",
            "tab=network&section=devices",
            R_SETTINGS_NETWORK,
            "/connection/network",
            "section=devices",
        ),
    ] {
        let mut app = app();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle(&mut app);
        with_page_navigation(app.world_mut(), |nav| {
            nav.push(RouteLocation::new(source).with_search(query))
        })
        .unwrap()
        .unwrap();
        settle(&mut app);
        let state = app.world().resource::<PageNavigationState>();
        let current = state.current().unwrap();
        assert_eq!(current.route_id, route);
        assert_eq!(state.depth(), 2);
        let location = app
            .world()
            .resource::<RouterSnapshots>()
            .get(state.handle.unwrap())
            .unwrap()
            .active()
            .location()
            .unwrap();
        assert_eq!(location.path(), path);
        assert_eq!(location.search().unwrap_or_default(), canonical_query);
        assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
        settle(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_HOME
        );
    }
}

#[test]
fn settings_paths_select_the_declared_business_categories() {
    let mut app = app();
    for (path, route, category) in [
        ("/settings/account", R_SETTINGS_ACCOUNT, "account"),
        ("/settings/general", R_SETTINGS_GENERAL, "general"),
        ("/settings/network", R_SETTINGS_NETWORK, "network"),
        ("/settings/theme", R_SETTINGS_THEME, "theme"),
        ("/settings/data", R_SETTINGS_DATA, "data"),
        ("/settings/about", R_SETTINGS_ABOUT, "about"),
    ] {
        with_page_navigation(app.world_mut(), |nav| nav.push(RouteLocation::new(path)))
            .unwrap()
            .unwrap();
        settle(&mut app);
        let current = app.world().resource::<PageNavigationState>().current().unwrap();
        assert_eq!(current.route_id, route);
        assert_eq!(current.params.raw("tab"), Some(category));
    }
}

#[test]
fn settings_categories_share_layout_and_use_router_back() {
    let mut app = app();
    push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
    settle(&mut app);
    with_page_navigation(app.world_mut(), |nav| nav.push(RouteLocation::new("/settings/general")))
        .unwrap()
        .unwrap();
    settle(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        "settings_general"
    );
    let outlets: Vec<_> = app
        .world_mut()
        .query_filtered::<Entity, With<DefaultOutlet>>()
        .iter(app.world())
        .collect();
    assert_eq!(
        outlets.len(),
        3,
        "settings has an inner outlet below the root and main shell"
    );
    with_page_navigation(app.world_mut(), |nav| nav.push(RouteLocation::new("/settings/theme")))
        .unwrap()
        .unwrap();
    settle(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        "settings_theme"
    );
    assert!(outlets.iter().all(|entity| app.world().get_entity(*entity).is_ok()));
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        "settings_general"
    );
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .route_id,
        R_HOME
    );
}

#[test]
fn stable_root_survives_query_changes_while_leaf_input_updates() {
    let mut app = app();
    push_page_fixture(app.world_mut(), R_ARTIST_DETAIL, PageArgs::from([("name", "first")]));
    settle(&mut app);
    let root = app
        .world_mut()
        .query_filtered::<Entity, With<RootPageOutlet>>()
        .single(app.world())
        .unwrap();
    let old_page = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();

    push_page_fixture(app.world_mut(), R_ARTIST_DETAIL, PageArgs::from([("name", "second")]));
    settle(&mut app);
    assert!(
        app.world().get_entity(root).is_ok(),
        "query must not dispose the stable root"
    );
    assert!(
        app.world().get_entity(old_page).is_err(),
        "business leaf keeps exact search identity"
    );
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .params
            .raw("name"),
        Some("second")
    );

    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle(&mut app);
    assert!(app.world().get_entity(root).is_ok());
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .params
            .raw("name"),
        Some("first")
    );
}
#[test]
fn equivalent_location_preserves_page_but_changed_arguments_rebuild() {
    let mut app = app();
    push_page_fixture(app.world_mut(), R_ARTIST_DETAIL, PageArgs::from([("name", "")]));
    settle(&mut app);
    let first = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance();
    push_page_fixture(app.world_mut(), R_ARTIST_DETAIL, PageArgs::from([("name", "")]));
    settle(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance(),
        first
    );
    push_page_fixture(app.world_mut(), R_ARTIST_DETAIL, PageArgs::from([("name", "Artist/B")]));
    settle(&mut app);
    assert_ne!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance(),
        first
    );
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .params
            .raw("name"),
        Some("Artist/B")
    );
}

#[derive(Resource, Default)]
struct CapturedPageTasks(usize);

#[test]
fn real_page_builders_initialize_after_publication_and_follow_retention_policy() {
    use crate::{
        i18n::build_i18n,
        plugin::svg_icon::{Icons, ResSvgIcons},
        ui::player_state_cache::PlayerStateCache,
    };
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        bevy::asset::AssetPlugin::default(),
        bevy::scene::ScenePlugin,
    ));
    app.init_asset::<bevy_resvg::prelude::SvgAsset>();
    app.insert_resource(build_i18n("en"))
        .init_resource::<PlayerStateCache>()
        .init_resource::<ResLibraryDetailContext>()
        .init_resource::<PageNavigationState>()
        .init_resource::<CapturedPageTasks>()
        .add_observer(|_: On<crate::plugin::AsyncTask>, mut tasks: ResMut<CapturedPageTasks>| tasks.0 += 1);
    let icons = Icons::new(app.world().resource::<AssetServer>().clone());
    app.insert_resource(ResSvgIcons { icons });
    let handle = install_routes(&mut app, &ROUTES).unwrap();
    app.world_mut().resource_mut::<PageNavigationState>().handle = Some(handle);
    app.add_systems(
        Update,
        (initialize_pages, navigation::sync_page_navigation)
            .chain()
            .after(RouterScheduleSet::PublishSnapshots),
    );
    let host = app
        .world_mut()
        .spawn((
            Node {
                width: Val::Px(800.0),
                height: Val::Px(600.0),
                ..default()
            },
            RouterHostRegistration::new(handle),
        ))
        .id();
    app.update();
    let meta = LibraryMeta {
        id: "synthetic-library".into(),
        path: "/synthetic/".into(),
        name: "Test / Library".into(),
        ..default()
    };
    let mut old = None;
    for (route, args, name) in [
        (R_SONGS, PageArgs::new(), "songs_page"),
        (
            R_LIBRARY_DETAIL,
            library_detail_args(&meta, Some("synthetic-device")),
            "library_detail_page",
        ),
        (R_PLAYER, PageArgs::new(), "player_page"),
    ] {
        push_page_fixture(app.world_mut(), route, args);
        settle(&mut app);
        let entity = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        assert_eq!(app.world().get::<Name>(entity).unwrap().as_str(), name);
        if let Some((old, retained)) = old {
            assert_eq!(app.world().get_entity(old).is_ok(), retained);
        }
        old = Some((entity, route == R_SONGS));
    }
    assert!(app.world().get_entity(host).is_ok());
    assert!(
        app.world().resource::<CapturedPageTasks>().0 >= 2,
        "real asynchronous page loading is requested"
    );
    app.world_mut().insert_resource(ResLibraryDetailContext::default());
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle(&mut app);
    assert_eq!(
        app.world()
            .resource::<ResLibraryDetailContext>()
            .meta
            .as_ref()
            .unwrap()
            .id,
        meta.id
    );
}

#[test]
fn official_tab_navigation_targets_current_page_after_route_replacement() {
    use bevy::{
        input::{
            ButtonState,
            keyboard::{Key, KeyboardInput},
        },
        input_focus::{
            InputFocus, InputFocusPlugin, dispatch_focused_input,
            tab_navigation::{TabGroup, TabIndex, TabNavigationPlugin},
        },
        window::PrimaryWindow,
    };
    let mut app = App::new();
    app.add_plugins((
        MinimalPlugins,
        TestNavigationPlugin,
        InputFocusPlugin,
        TabNavigationPlugin,
    ))
    .init_resource::<ButtonInput<KeyCode>>()
    .add_message::<KeyboardInput>()
    .add_systems(PreUpdate, dispatch_focused_input::<KeyboardInput>);
    let window = app.world_mut().spawn((Window::default(), PrimaryWindow)).id();
    for route in [R_SONGS, R_SETTINGS] {
        register_page_fixture(&mut app, route, |world, parent, _| {
            let root = world
                .spawn((Node::default(), TabGroup::default(), ChildOf(parent)))
                .id();
            // Rendering is outside this navigation contract; Bevy 0.20 consumes
            // the renderer's inherited visibility when gathering tab candidates.
            world.spawn((
                Node::default(),
                TabIndex(0),
                InheritedVisibility::VISIBLE,
                ChildOf(root),
            ));
            root
        });
    }
    let mut previous = None;
    for route in [R_SONGS, R_SETTINGS] {
        push_page_fixture(app.world_mut(), route, PageArgs::new());
        settle(&mut app);
        app.world_mut().write_message(KeyboardInput {
            key_code: KeyCode::Tab,
            logical_key: Key::Tab,
            state: ButtonState::Pressed,
            text: None,
            repeat: false,
            window,
        });
        app.update();
        let focused = app
            .world()
            .resource::<InputFocus>()
            .get()
            .expect("Tab finds the published page control");
        assert!(app.world().get::<TabIndex>(focused).is_some());
        if let Some(old) = previous {
            assert_ne!(old, focused);
            assert!(
                app.world().get_entity(old).is_ok(),
                "the old page is retained but must not receive Tab focus"
            );
        }
        previous = Some(focused);
    }
    // Reactivation uses the same public activity projection, not a second focus history.
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle(&mut app);
    app.world_mut().write_message(KeyboardInput {
        key_code: KeyCode::Tab,
        logical_key: Key::Tab,
        state: ButtonState::Pressed,
        text: None,
        repeat: false,
        window,
    });
    app.update();
    let focused = app
        .world()
        .resource::<InputFocus>()
        .get()
        .expect("reactivated page receives Tab");
    let page = app
        .world()
        .resource::<PageNavigationState>()
        .current()
        .unwrap()
        .instance()
        .unwrap();
    let mut parents = app.world_mut().query::<&ChildOf>();
    assert!(
        parents
            .query(app.world())
            .iter_ancestors(focused)
            .any(|entity| entity == page)
    );
}

#[test]
fn back_restores_a_location_with_a_different_query() {
    let mut app = app();
    push_page_fixture(
        app.world_mut(),
        R_LIBRARY_DETAIL,
        PageArgs::from([("lib_id", "synthetic")]),
    );
    settle(&mut app);
    push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
    settle(&mut app);
    assert!(with_page_navigation(app.world_mut(), |nav| nav.back()).unwrap());
    settle(&mut app);
    assert_eq!(
        app.world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .params
            .raw("lib_id"),
        Some("synthetic")
    );
}
