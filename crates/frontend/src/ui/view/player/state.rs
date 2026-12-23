use crate::router_setup::PageArgs;
use crate::router_setup::*;
use bevy::prelude::*;
use tracing::error;
use ui_widget::design_system as ds;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayerPageBackAction {
    History,
    Home,
}

/// Keep retained controls and lyrics dormant off-route. Async results and the
/// shared playback clock remain independent and are projected on return.
pub(super) fn player_page_active(navigation: Option<Res<PageNavigationState>>) -> bool {
    navigation.is_none_or(|navigation| navigation.current().is_some_and(|page| page.route_id == R_PLAYER))
}

/// Route activation is distinct from construction: a retained player resumes
/// its existing scene, while transient overlays still end on departure.
pub(super) fn sync_lifecycle(
    navigation: Option<Res<PageNavigationState>>,
    overlays: Option<Res<ds::OpenOverlays>>,
    mut previous: Local<Option<Entity>>,
    roots: Query<Entity, With<super::PlayerPageRoot>>,
    parents: Query<&ChildOf>,
    mut commands: Commands,
) {
    let Some(navigation) = navigation else {
        return;
    };
    let current = navigation
        .current()
        .filter(|page| page.route_id == R_PLAYER)
        .and_then(|page| page.instance())
        .and_then(|instance| {
            roots
                .iter()
                .find(|root| *root == instance || parents.iter_ancestors(*root).any(|entity| entity == instance))
        });
    if let Some(top) = overlays.as_ref().and_then(|overlays| overlays.top()) {
        let owned = std::iter::once(top)
            .chain(parents.iter_ancestors(top))
            .find(|entity| roots.contains(*entity))
            .is_some_and(|owner| Some(owner) != current);
        if owned {
            // Native overlays admit only their top layer. Close one at a time
            // across schedule flushes; menus use the same registry/protocol.
            commands.trigger(bevy::ui_widgets::RequestClose { source: top });
        }
    }
    if *previous == current {
        return;
    }
    *previous = current;
    if let Some(current) = current {
        commands.queue(move |world: &mut World| super::on_player_enter(world, current, &PageArgs::new()));
    }
}

pub fn player_page_back_action(history_depth: usize) -> PlayerPageBackAction {
    if history_depth > 1 {
        PlayerPageBackAction::History
    } else {
        PlayerPageBackAction::Home
    }
}

pub fn execute_player_page_back(router: &mut PageNavigator) {
    match player_page_back_action(router.depth()) {
        PlayerPageBackAction::History => {
            if !router.back()
                && let Err(err) = router.replace(page_location(R_HOME, PageArgs::new()))
            {
                error!(?err, "player page fallback back failed");
            }
        }
        PlayerPageBackAction::Home => {
            if let Err(err) = router.replace(page_location(R_HOME, PageArgs::new())) {
                error!(?err, "player page fallback back failed");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use bevy::prelude::*;
    use lianyin_share::structs::player_state::{PlayerState, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState};

    use super::{PlayerPageBackAction, player_page_back_action};

    #[test]
    fn player_lifecycle_and_layout_frame_systems_declare_nonexclusive_access() {
        use bevy::ecs::system::IntoSystem;
        let mut world = World::new();
        let mut lifecycle = IntoSystem::into_system(super::sync_lifecycle);
        assert!(!lifecycle.initialize(&mut world).is_exclusive());
        let mut layout = IntoSystem::into_system(super::super::sync_player_page_pane_visibility);
        assert!(!layout.initialize(&mut world).is_exclusive());
        let mut controls = IntoSystem::into_system(super::super::sync_player_page);
        assert!(!controls.initialize(&mut world).is_exclusive());
    }

    fn retained_overlay_app() -> App {
        use crate::router_setup::test_support::{TestNavigationPlugin, register_page_fixture};
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            bevy::window::WindowPlugin {
                primary_window: None,
                ..default()
            },
            bevy::asset::AssetPlugin::default(),
            bevy::scene::ScenePlugin,
            bevy::input::InputPlugin,
            bevy::input_focus::InputFocusPlugin,
            bevy::ui_widgets::ButtonPlugin,
            bevy::ui_widgets::MenuPlugin,
            ui_widget::DragGuardPlugin,
            ui_widget::design_system::DesignSystemPlugin,
            TestNavigationPlugin,
        ))
        // Production picking installs this resource; the fixture sends pointer
        // events directly and still exercises cancellation on route departure.
        .init_resource::<bevy::picking::hover::PointerCaptureMap>()
        .init_resource::<Assets<Image>>()
        .init_asset::<Font>()
        .init_asset::<bevy_resvg::vector::asset::SvgAsset>()
        .init_resource::<crate::ui::player_state_cache::PlayerStateCache>()
        .insert_resource(crate::i18n::build_i18n("en"))
        .add_plugins(super::super::PlayerViewPlugin);
        app.insert_resource(crate::plugin::svg_icon::ResSvgIcons {
            icons: crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone()),
        });
        app.world_mut().spawn((Window::default(), bevy::window::PrimaryWindow));
        register_page_fixture(&mut app, crate::router_setup::R_PLAYER, super::super::build);
        app
    }

    #[test]
    fn retained_player_pauses_foreground_projection_and_catches_up_on_return() {
        use crate::{
            router_setup::{
                PageArgs, R_HOME, R_PLAYER,
                test_support::{push_page_fixture, settle_navigation},
            },
            ui::{
                playback_projection::current_zone::refresh_current_zone_projection_resource,
                player_state_cache::PlayerStateCache,
            },
        };
        use lianyin_share::structs::player_state::{
            PlaybackBackgroundIdentity, PlaybackPosition, PlaybackSourceProjection, PlaybackState,
        };
        let mut app = retained_overlay_app();
        let mut cache = PlayerStateCache::default();
        cache.last_applied_current_zone = Some("zone-a".into());
        cache.apply_control_authority_snapshot(&ZoneControlAuthoritySnapshot {
            local_endpoint_id: Some(crate::zone_test_support::target("").host_endpoint_id),
            control_authority_revision: 1,
            authority: ZoneControlAuthorityState::Active {
                target: crate::zone_test_support::target("zone-a"),
            },
            summaries: vec![],
        });
        crate::zone_test_support::edit_facts(&mut cache, |facts| {
            facts.states_by_zone.insert(
                "zone-a".into(),
                PlayerState {
                    zone_id: "zone-a".into(),
                    playback_position: Some(PlaybackPosition {
                        current_ms: 30_000,
                        total_ms: 180_000,
                        buffer_fill: 0.0,
                    }),
                    playback_state: Some(PlaybackState::Playing),
                    ..Default::default()
                },
            );
        });
        app.insert_resource(cache);
        refresh_current_zone_projection_resource(app.world_mut());
        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle_navigation(&mut app);
        let progress = app
            .world_mut()
            .query_filtered::<Entity, With<super::super::PlayerPageProgress>>()
            .single(app.world())
            .unwrap();
        let original = app.world().get::<bevy::ui_widgets::SliderValue>(progress).unwrap().0;
        assert!((original - 100.0 / 6.0).abs() < 0.001);

        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let bar_like = app
            .world_mut()
            .spawn((
                crate::ui::widget::current_music_like::CurrentMusicLikeButton,
                Node::default(),
            ))
            .id();
        crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
            let state = facts.states_by_zone.get_mut("zone-a").unwrap();
            state.playback_position.as_mut().unwrap().current_ms = 90_000;
            state.playback_source = Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Input {
                    id: uuid::Uuid::from_u128(42),
                },
                can_seek: false,
                live_program: None,
            });
        });
        refresh_current_zone_projection_resource(app.world_mut());
        app.update();
        app.update();
        assert_eq!(
            app.world().get::<bevy::ui_widgets::SliderValue>(progress).unwrap().0,
            original,
            "the retained player must stop updating its hidden foreground"
        );
        assert_eq!(app.world().get::<Node>(bar_like).unwrap().display, Display::None);
        crate::zone_test_support::edit_facts(&mut app.world_mut().resource_mut::<PlayerStateCache>(), |facts| {
            let state = facts.states_by_zone.get_mut("zone-a").unwrap();
            state.playback_source = Some(PlaybackSourceProjection {
                background: PlaybackBackgroundIdentity::Queue,
                can_seek: true,
                live_program: None,
            });
            state.music_id = Some(uuid::Uuid::from_u128(43).to_string().try_into().unwrap());
        });
        refresh_current_zone_projection_resource(app.world_mut());
        app.update();
        app.update();
        assert_eq!(app.world().get::<Node>(bar_like).unwrap().display, Display::Flex);

        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle_navigation(&mut app);
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<super::super::PlayerPageProgress>>()
                .single(app.world())
                .unwrap(),
            progress,
            "return must reuse the mounted controls"
        );
        assert_eq!(
            app.world().get::<bevy::ui_widgets::SliderValue>(progress).unwrap().0,
            50.0,
            "return must immediately project the latest playback position"
        );
    }

    // T2/default: retained route -> actual Native menu/modal stack -> departure
    // cleanup. No window, renderer or backend; World-only misses publication.
    fn leave_with_overlays(nested_modals: bool) {
        use crate::router_setup::{
            PageArgs, PageNavigationState, R_HOME, R_PLAYER,
            test_support::{push_page_fixture, settle_navigation},
        };
        use ui_widget::design_system as ds;
        let mut app = retained_overlay_app();
        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle_navigation(&mut app);
        let page = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        let mut modals = Vec::new();
        let menu = if nested_modals {
            let mut parent = page;
            for id in ["outer", "inner"] {
                let modal = app
                    .world_mut()
                    .spawn_scene(ds::modal(
                        id.into(),
                        page,
                        bsn_list! {
                            Text::new(id)
                        },
                    ))
                    .unwrap()
                    .id();
                app.world_mut().entity_mut(modal).insert(ChildOf(parent));
                parent = modal;
                modals.push(modal);
            }
            assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), modals.last().copied());
            None
        } else {
            let trigger = app
                .world_mut()
                .query::<(Entity, &Name)>()
                .iter(app.world())
                .find_map(|(entity, name)| (name.as_str() == "player-more").then_some(entity))
                .unwrap();
            app.world_mut().trigger(bevy::picking::events::PointerPress {
                entity: trigger,
                pointer: bevy::picking::events::Pointer::new(
                    bevy::picking::pointer::PointerId::Mouse,
                    bevy::picking::pointer::Location {
                        target: bevy::camera::NormalizedRenderTarget::None { width: 1, height: 1 },
                        position: Vec2::ZERO,
                    },
                ),
                button: bevy::picking::pointer::PointerButton::Primary,
                hit: bevy::picking::backend::HitData::new(trigger, 0.0, None, None),
                count: 1,
            });
            app.world_mut().flush();
            let owner = app
                .world_mut()
                .query::<(Entity, &ds::Popup)>()
                .iter(app.world())
                .find_map(|(entity, popup)| (popup.trigger == trigger).then_some((entity, popup.panel)))
                .unwrap();
            assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), Some(owner.0));
            assert_eq!(app.world().get::<Visibility>(owner.1), Some(&Visibility::Visible));
            Some(owner.1)
        };
        // Publication, not a pointer blur, must retire the retained page's layers.
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        for _ in 0..4 {
            app.update();
        }
        assert!(app.world().get_entity(page).is_ok(), "page remains cached");
        assert_eq!(app.world().resource::<ds::OpenOverlays>().top(), None);
        for modal in modals {
            assert!(app.world().get_entity(modal).is_err());
        }
        if let Some(panel) = menu {
            assert_eq!(app.world().get::<Visibility>(panel), Some(&Visibility::Hidden));
        }
        push_page_fixture(app.world_mut(), R_PLAYER, PageArgs::new());
        settle_navigation(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .instance(),
            Some(page)
        );
        assert_eq!(
            app.world().resource::<ds::OpenOverlays>().top(),
            None,
            "return must not reopen old layers"
        );
    }

    #[test]
    fn player_zoom_only_changes_composition_and_preserves_overlay_scale() {
        use crate::{
            router_setup::test_support::{push_page_fixture, settle_navigation},
            ui::view::player::{PlayerAppearance, preferences::Preferences},
        };
        use bevy::window::{PrimaryWindow, WindowResolution};
        use lianyin_share::structs::settings::PlayerPreferences;
        let mut app = retained_overlay_app();
        app.insert_resource(UiScale(1.25))
            .insert_resource(Preferences::new(PlayerPreferences {
                portrait_scale_percent: 85,
                landscape_scale_percent: 75,
                ..default()
            }));
        push_page_fixture(app.world_mut(), crate::router_setup::R_PLAYER, super::PageArgs::new());
        settle_navigation(&mut app);
        for (width, height, composition) in [(1200, 800, 0.75), (390, 844, 0.85)] {
            app.world_mut()
                .query_filtered::<&mut Window, With<PrimaryWindow>>()
                .single_mut(app.world_mut())
                .unwrap()
                .resolution = WindowResolution::new(width, height);
            app.update();
            let mut appearances = app.world_mut().query::<&PlayerAppearance>();
            let unit = appearances.single(app.world()).unwrap().unit();
            let scale = app.world().resource::<UiScale>().0;
            assert_eq!(scale, 1.25);
            assert!((unit * scale - composition).abs() < 0.001);
        }
    }

    #[test]
    fn retained_player_closes_more_on_route_departure() {
        leave_with_overlays(false);
    }

    #[test]
    fn retained_player_closes_nested_modals_top_first() {
        leave_with_overlays(true);
    }

    #[test]
    fn route_back_falls_back_to_home_when_no_history() {
        assert_eq!(player_page_back_action(1), PlayerPageBackAction::Home);
        assert_eq!(player_page_back_action(0), PlayerPageBackAction::Home);
    }

    // T2: actual page/PanelRequested -> retained DS owner -> route publication.
    // A single global root fixture cannot detect selection of a stale kept page.
    #[test]
    fn zone_popup_retained_actual_host_and_route_departure_reuse_panel() {
        use super::super::{PlayerPageRoot, chrome, zone_panel};
        use crate::router_setup::test_support::{push_page_fixture, settle_navigation};
        use bevy::input_focus::InputFocus;
        let mut app = retained_overlay_app();
        super::super::zone_panel::install(&mut app);
        super::super::panel_host::install(&mut app);
        push_page_fixture(app.world_mut(), crate::router_setup::R_PLAYER, super::PageArgs::new());
        settle_navigation(&mut app);
        let actual = app
            .world_mut()
            .query_filtered::<Entity, With<PlayerPageRoot>>()
            .single(app.world())
            .unwrap();
        let opener = app
            .world_mut()
            .query::<(Entity, &chrome::Action)>()
            .iter(app.world())
            .find_map(|(entity, action)| (*action == chrome::Action::Zone).then_some(entity))
            .unwrap();
        let decoy = app
            .world_mut()
            .spawn((PlayerPageRoot, Node::default(), Visibility::Hidden))
            .id();
        let stale = app.world_mut().spawn((Node::default(), ChildOf(decoy))).id();
        app.world_mut().trigger(chrome::PanelRequested {
            opener,
            action: chrome::Action::Zone,
        });
        app.world_mut().flush();
        app.update();
        let panel = app.world().get::<zone_panel::PlayerZonePanel>(actual).unwrap().0;
        assert_eq!(
            app.world().resource::<ui_widget::design_system::OpenOverlays>().top(),
            Some(panel)
        );
        app.world_mut().trigger(chrome::PanelRequested {
            opener: stale,
            action: chrome::Action::Zone,
        });
        app.world_mut().flush();
        assert!(app.world().get::<zone_panel::PlayerZonePanel>(decoy).is_none());
        assert_eq!(
            app.world().resource::<ui_widget::design_system::OpenOverlays>().top(),
            Some(panel)
        );
        app.world_mut().trigger(chrome::PanelRequested {
            opener,
            action: chrome::Action::Zone,
        });
        app.world_mut().flush();
        app.update();
        assert_eq!(app.world().get::<Node>(panel).unwrap().display, Display::None);
        let other = app
            .world_mut()
            .spawn_scene(ui_widget::design_system::popover(
                "Other".into(),
                opener,
                default(),
                false,
                (),
            ))
            .unwrap()
            .id();
        app.world_mut().entity_mut(other).insert(ChildOf(actual));
        app.update();
        app.world_mut().trigger(chrome::PanelRequested {
            opener,
            action: chrome::Action::Zone,
        });
        app.world_mut().flush();
        app.update();
        assert!(
            app.world().get_entity(other).is_err() || app.world().get::<Visibility>(other) == Some(&Visibility::Hidden),
            "switching panels must close the previously admitted layer"
        );
        assert_eq!(app.world().get::<zone_panel::PlayerZonePanel>(actual).unwrap().0, panel);
        assert_eq!(app.world().resource::<InputFocus>().get(), Some(panel));
        app.world_mut()
            .query_filtered::<&mut Window, With<bevy::window::PrimaryWindow>>()
            .single_mut(app.world_mut())
            .unwrap()
            .resolution = bevy::window::WindowResolution::new(390, 844);
        app.update();
        assert_eq!(app.world().get::<ChildOf>(panel).unwrap().parent(), actual);
        assert!(
            app.world()
                .get::<bevy::input_focus::tab_navigation::TabGroup>(panel)
                .unwrap()
                .modal
        );
        app.world_mut()
            .query_filtered::<&mut Window, With<bevy::window::PrimaryWindow>>()
            .single_mut(app.world_mut())
            .unwrap()
            .resolution = bevy::window::WindowResolution::new(1200, 800);
        app.update();
        assert_eq!(app.world().get::<ChildOf>(panel).unwrap().parent(), opener);
        push_page_fixture(app.world_mut(), crate::router_setup::R_HOME, super::PageArgs::new());
        settle_navigation(&mut app);
        assert!(app.world().get_entity(panel).is_ok());
        assert_eq!(app.world().get::<Node>(panel).unwrap().display, Display::None);
        assert_eq!(
            app.world().resource::<ui_widget::design_system::OpenOverlays>().top(),
            None
        );
    }
}
