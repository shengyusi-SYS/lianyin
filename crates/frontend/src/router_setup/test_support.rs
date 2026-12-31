//! Synthetic page content using the production router, location codec and state projection.
//! T2: these tests need the real Scene/router scheduling boundary, not a mocked history.
use super::*;
use bevy::ecs::system::SystemState;
use std::{collections::HashMap, sync::Arc};
type ContentFactory = Arc<dyn Fn(&mut World, Entity, &PageArgs) -> Entity + Send + Sync>;
#[derive(Resource, Default)]
struct PageFixtures(HashMap<String, ContentFactory>);
#[derive(Default)]
pub struct TestNavigationPlugin;
impl Plugin for TestNavigationPlugin {
    fn build(&self, app: &mut App) {
        install_fixture_navigation(app, false);
    }
}

pub struct MainShellNavigationPlugin;
impl Plugin for MainShellNavigationPlugin {
    fn build(&self, app: &mut App) {
        install_fixture_navigation(app, true);
    }
}

fn install_fixture_navigation(app: &mut App, main_shell: bool) {
    if !app.is_plugin_added::<bevy::app::TaskPoolPlugin>() {
        app.add_plugins(bevy::app::TaskPoolPlugin::default());
    }
    if !app.is_plugin_added::<bevy::asset::AssetPlugin>() {
        app.add_plugins(bevy::asset::AssetPlugin::default());
    }
    if !app.is_plugin_added::<bevy::scene::ScenePlugin>() {
        app.add_plugins(bevy::scene::ScenePlugin);
    }
    let mut routes = ROUTES.to_vec();
    routes.extend(["detail", "other"]);
    let handle = install_routes_with_shell(app, &routes, move |_| {
        let scene: Box<dyn Scene> = if main_shell {
            Box::new(crate::ui::layout::shell_scene(
                crate::plugin::safe_area::SafeAreaInsets::default(),
            ))
        } else {
            Box::new(bsn! { Node { width: percent(100), height: percent(100) } DefaultOutlet })
        };
        Ok(scene)
    })
    .expect("synthetic test routes are valid");
    let mut state = PageNavigationState::default();
    state.handle = Some(handle);
    app.insert_resource(state)
        .init_resource::<PageFixtures>()
        .init_resource::<UiRedrawBurst>()
        .add_message::<RequestRedraw>()
        .add_observer(on_link_activate)
        .add_observer(navigation::cancel_scroll_restore_on_user_input)
        .configure_sets(
            Update,
            PageNavigationSet::Published.after(RouterScheduleSet::PublishSnapshots),
        )
        .add_systems(
            Update,
            (
                initialize_fixture_pages,
                navigation::sync_page_navigation,
                navigation::normalize_legacy_page_location,
            )
                .chain()
                .in_set(PageNavigationSet::Published),
        );
    app.add_systems(Update, tab_navigation::sync.after(PageNavigationSet::Published));
    app.world_mut().spawn((
        Node {
            width: Val::Px(800.0),
            height: Val::Px(600.0),
            ..default()
        },
        RouterHostRegistration::new(handle),
        PageRouterHost,
        bevy::input_focus::tab_navigation::TabGroup::default(),
    ));
}
pub fn register_page_fixture(
    app: &mut App,
    route: impl Into<String>,
    builder: impl Fn(&mut World, Entity, &PageArgs) -> Entity + Send + Sync + 'static,
) {
    app.world_mut()
        .resource_mut::<PageFixtures>()
        .0
        .insert(route.into(), Arc::new(builder));
    let handle = app.world().resource::<PageNavigationState>().handle.unwrap();
    if app
        .world()
        .resource::<RouterSnapshots>()
        .get(handle)
        .is_none_or(|snapshot| snapshot.host().version().is_none())
    {
        app.update();
    }
}
pub fn push_page_fixture(world: &mut World, route: &str, args: PageArgs) {
    with_page_navigation(world, |nav| nav.push(page_location(route, args)))
        .expect("navigation resources installed")
        .expect("fixture navigation accepted");
}
fn initialize_fixture_pages(world: &mut World, pending: &mut SystemState<PendingPageMounts<'static, 'static>>) {
    let Ok(queries) = pending.get(world) else {
        return;
    };
    let pending = uninitialized_active_pages(&queries);
    for (parent, route, location) in pending {
        let factory = world.resource::<PageFixtures>().0.get(route).cloned();
        let content = match factory {
            Some(factory) => factory(world, parent, &PageArgs::from_location(&location)),
            None => world.spawn(Node::default()).id(),
        };
        world.entity_mut(content).insert(ChildOf(parent));
        tab_navigation::mount(world, content);
        world.entity_mut(parent).insert(PageContent(content));
    }
}

/// Advance the real router to its published terminal state; no fixed one-frame assumption.
pub fn settle_navigation(app: &mut App) {
    for _ in 0..12 {
        app.update();
        if !app.world().resource::<PageNavigationState>().has_pending() {
            // Existing application consumers may run before snapshot projection in Update.
            app.update();
            if !app.world().resource::<PageNavigationState>().has_pending() {
                return;
            }
        }
    }
    panic!("router did not reach a terminal state");
}

/// Normal frontend UI layout with a synthetic render target, no OS window, GPU or gamepad.
/// Callers add real page plugins/content, then finish/cleanup before stepping the app.
pub fn normal_ui_layout_app() -> App {
    ui_layout_app(false, false, false)
}

/// Layout with the production controls, theme and font inheritance installed.
pub fn normal_ui_layout_app_with_widgets() -> App {
    ui_layout_app(true, false, false)
}

/// Native controls with the actual frontend styles, no OS window or GPU.
pub fn normal_ui_layout_app_with_native_widgets() -> App {
    ui_layout_app(true, true, false)
}

/// Real shell/outlet geometry for navigation regressions, without OS or GPU.
pub fn normal_ui_shell_layout_app() -> App {
    ui_layout_app(false, false, true)
}

fn ui_layout_app(widgets: bool, native: bool, shell: bool) -> App {
    let mut app = App::new();
    let mut assets = bevy::asset::AssetPlugin::default();
    if native {
        assets.file_path = format!("{}/assets", env!("CARGO_MANIFEST_DIR"));
    }
    app.add_plugins(
        DefaultPlugins
            .set(assets)
            .set(bevy::window::WindowPlugin {
                primary_window: None,
                exit_condition: bevy::window::ExitCondition::DontExit,
                ..default()
            })
            .disable::<bevy_winit::WinitPlugin>()
            .disable::<bevy::gilrs::GilrsPlugin>()
            .set(bevy::render::RenderPlugin {
                render_creation: bevy::render::settings::RenderCreation::Automatic(Box::new(
                    bevy::render::settings::WgpuSettings {
                        backends: None,
                        ..default()
                    },
                )),
                ..default()
            })
            .disable::<bevy::render::pipelined_rendering::PipelinedRenderingPlugin>(),
    );
    if native {
        app.add_plugins(ui_widget::design_system::DesignSystemPlugin);
    }
    app.add_plugins((bevy_resvg::prelude::SvgPlugin, crate::ui::viewport::ViewportPlugin));
    if shell {
        app.add_plugins(MainShellNavigationPlugin);
    } else {
        app.add_plugins(TestNavigationPlugin);
    }
    if widgets {
        app.add_plugins(ui_widget::UiWidgetPlugin);
    } else {
        app.add_plugins((ui_widget::ScrollPlugin, ui_widget::PooledListPlugin));
    }
    let camera = app
        .world_mut()
        .spawn((
            Camera2d,
            bevy::camera::RenderTarget::None {
                size: UVec2::new(800, 600),
            },
        ))
        .id();
    let host = app
        .world_mut()
        .query_filtered::<Entity, With<bevy_ui_router::prelude::RouterHostRegistration>>()
        .single(app.world())
        .unwrap();
    app.world_mut().entity_mut(host).insert(UiTargetCamera(camera));
    app
}

/// Library integration fixture uses the production route codec and page builder.
pub(crate) fn library_detail_fixture(world: &mut World, parent: Entity, args: &PageArgs) -> Entity {
    if let Some(context) = super::location::library_context(args) {
        world.insert_resource(context);
    }
    crate::ui::view::library_detail::build(world, parent, args)
}
