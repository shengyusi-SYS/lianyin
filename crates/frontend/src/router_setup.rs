//! Application integration for bevy-ui-router. Navigation/history remain owned by the library.
use crate::{
    lifecycle::GuiLifecycleState,
    plugin::ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst_now},
    ui::view,
};
use bevy::{
    ecs::system::SystemParam,
    prelude::*,
    scene::{Scene, bsn},
    window::RequestRedraw,
};
use bevy_ui_router::{ecs::RouterScheduleSet, prelude::*};
use lianyin_share::structs::library::LibraryMeta;
use ui_widget::TapActivate;
mod location;
mod navigation;
mod tab_navigation;
pub use location::{PageArgs, library_detail_args, page_location};
pub use navigation::{PageLink, PageNavigationState, PageNavigator, handle_page_link, with_page_navigation};
pub(crate) use navigation::{page_parent, page_section};
pub const R_HOME: &str = "home";
pub const R_COLLECTED: &str = "collected";
pub const R_MUSIC: &str = "music";
pub const R_CONNECTION: &str = "connection";
pub const R_AUDIO_CACHE: &str = "audio_cache";
pub const R_SONGS: &str = "songs";
pub const R_SONG_DETAIL: &str = "song_detail";
pub const R_ALBUMS: &str = "albums";
pub const R_ALBUM_DETAIL: &str = "album_detail";
pub const R_ARTISTS: &str = "artists";
pub const R_ARTIST_DETAIL: &str = "artist_detail";
pub const R_LIBRARY: &str = "library";
pub const R_LIBRARY_DETAIL: &str = "library_detail";
pub const R_PLAYLISTS: &str = "playlists";
pub const R_PLAYLIST_DETAIL: &str = "playlist_detail";
pub const R_MUSICLISTS: &str = "musiclists";
pub const R_MUSICLIST_DETAIL: &str = "musiclist_detail";
pub const R_SETTINGS: &str = "settings";
pub const R_SETTINGS_ACCOUNT: &str = "settings_account";
pub const R_SETTINGS_GENERAL: &str = "settings_general";
pub const R_SETTINGS_NETWORK: &str = "settings_network";
pub const R_CONNECTION_OUTPUTS: &str = "connection_outputs";
pub const R_SETTINGS_THEME: &str = "settings_theme";
pub const R_SETTINGS_DATA: &str = "settings_data";
pub const R_SETTINGS_ABOUT: &str = "settings_about";
pub const R_PLAYER: &str = "player";

const SETTINGS_CATEGORIES: [(&str, &str); 5] = [
    (R_SETTINGS_ACCOUNT, "account"),
    (R_SETTINGS_GENERAL, "general"),
    (R_SETTINGS_THEME, "theme"),
    (R_SETTINGS_DATA, "data"),
    (R_SETTINGS_ABOUT, "about"),
];

const CONNECTION_CATEGORIES: [(&str, &str); 2] = [
    (R_SETTINGS_NETWORK, "/connection/network"),
    (R_CONNECTION_OUTPUTS, "/connection/outputs"),
];

#[derive(Resource, Debug, Clone, Default)]
pub struct ResLibraryDetailContext {
    pub meta: Option<LibraryMeta>,
    /// 远端设备 endpoint_id；本地库为 `None`。
    pub endpoint_id: Option<String>,
}

#[derive(Resource, Default)]
struct PendingActivatedHomeRoute(bool);

#[derive(Component, Clone)]
pub(crate) struct PageMount {
    pub(crate) route: &'static str,
}
impl Default for PageMount {
    fn default() -> Self {
        Self { route: R_HOME }
    }
}
#[derive(Component)]
struct PageContent(Entity);
#[derive(Component, Default, Clone)]
struct PageError;
#[derive(Component)]
struct ErrorContentReady;

/// Layout owns this host. Router owns its routed descendants.
#[derive(Component, Default, Clone)]
pub struct PageHost;

/// The single full-window host. Main-area and player outlets belong to its route layouts.
#[derive(Component)]
pub(crate) struct PageRouterHost;

#[derive(Component, Default, Clone)]
pub(crate) struct RootPageOutlet;

/// All controls in a routed scope leave Tab navigation while that scope is retained.
#[derive(Component, Default, Clone)]
#[require(bevy::input_focus::tab_navigation::TabNavigationDisabled)]
pub(crate) struct PageTabScope;
#[derive(SystemSet, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PageNavigationSet {
    Published,
}

const ROUTES: [&str; 26] = [
    R_HOME,
    R_MUSIC,
    R_COLLECTED,
    R_CONNECTION,
    R_AUDIO_CACHE,
    R_SONGS,
    R_SONG_DETAIL,
    R_ALBUMS,
    R_ALBUM_DETAIL,
    R_ARTISTS,
    R_ARTIST_DETAIL,
    R_LIBRARY,
    R_LIBRARY_DETAIL,
    R_PLAYLISTS,
    R_PLAYLIST_DETAIL,
    R_MUSICLISTS,
    R_MUSICLIST_DETAIL,
    R_SETTINGS,
    R_SETTINGS_ACCOUNT,
    R_SETTINGS_GENERAL,
    R_SETTINGS_NETWORK,
    R_CONNECTION_OUTPUTS,
    R_SETTINGS_THEME,
    R_SETTINGS_DATA,
    R_SETTINGS_ABOUT,
    R_PLAYER,
];

fn install_routes(app: &mut App, routes: &[&'static str]) -> anyhow::Result<RouterHandle> {
    install_routes_with_shell(app, routes, |_| {
        Ok(crate::ui::layout::shell_scene(
            crate::plugin::safe_area::SafeAreaInsets::default(),
        ))
    })
}

fn install_routes_with_shell<F, S>(
    app: &mut App,
    routes: &[&'static str],
    shell_factory: F,
) -> anyhow::Result<RouterHandle>
where
    F: FnMut(&RouteViewInput) -> Result<S, BsnBuildError> + Send + Sync + 'static,
    S: Scene,
{
    let mut pages = Vec::new();
    let mut player_pages = Vec::new();
    let mut settings_pages = Vec::new();
    for &route in routes {
        let factory = move |_: &RouteViewInput| {
            let mount = PageMount { route };
            Ok(bsn! {
                Node { width: percent(100), height: percent(100), overflow: Overflow::clip() }
                mount
            })
        };
        let declaration = if route == R_HOME || route == R_SETTINGS {
            index(factory)
        } else if let Some((_, category)) = SETTINGS_CATEGORIES.iter().find(|(id, _)| *id == route) {
            page(*category, factory)
        } else {
            page(page_location(route, PageArgs::new()).path(), factory)
        };
        let declaration = if matches!(
            route,
            R_PLAYER
                | R_HOME
                | R_MUSIC
                | R_CONNECTION
                | R_COLLECTED
                | R_LIBRARY
                | R_MUSICLISTS
                | R_PLAYLISTS
                | R_PLAYLIST_DETAIL
                | R_SONGS
                | R_ALBUMS
                | R_ARTISTS
        ) {
            declaration.keep_alive()
        } else {
            declaration
        };
        let declaration = if route == R_LIBRARY {
            declaration.preserve_on_search()
        } else {
            declaration
        };
        if route == R_PLAYER {
            player_pages.push(declaration);
        } else if route == R_SETTINGS || SETTINGS_CATEGORIES.iter().any(|(id, _)| *id == route) {
            settings_pages.push(declaration);
        } else {
            pages.push(declaration);
        }
    }
    if routes.contains(&R_LIBRARY) {
        pages.push(page("/resources", |_| Ok(bsn! { Node::default() })));
    }
    if routes.contains(&R_PLAYLISTS) {
        pages.push(page("/music/playlists", |_| Ok(bsn! { Node::default() })));
    }
    if routes.contains(&R_SETTINGS_NETWORK) {
        settings_pages.push(page("network", |_| Ok(bsn! { Node::default() })));
    }
    if routes.contains(&R_CONNECTION) {
        pages.push(page("/connection/audio", |_| Ok(bsn! { Node::default() })));
        settings_pages.push(page("audio", |_| Ok(bsn! { Node::default() })));
    }
    pages.push(
        // Keep the small category rail across visits. Each detail page still
        // owns its data subscriptions and is dropped on exit.
        page("settings", |_| Ok(view::settings::route_layout_scene()))
            .keep_alive()
            .preserve_on_search()
            .children(settings_pages),
    );
    // GuiLifecycleState::Activated owns first navigation, not router installation.
    Ok(app.add_bsn_router(
        BsnRouter::new(
            layout(|_| {
                Ok(bsn! {
                    Node { width: percent(100), height: percent(100) }
                    DefaultOutlet RootPageOutlet
                    Children [
                        Node { position_type: PositionType::Absolute, width: percent(100), height: percent(100) }
                        Name::new("popup_layer")
                        crate::ui::popup::PopupLayer
                        GlobalZIndex(50)
                        bevy::picking::Pickable::IGNORE
                    ]
                })
            })
            .preserve_on_search()
            .children(
                [layout(shell_factory).preserve_on_search().keep_alive().children(pages)]
                    .into_iter()
                    .chain(player_pages),
            ),
        )
        .fallback(|input| {
            warn!(failure = ?input.failure(), "page navigation failed");
            Ok(bsn! { Node { width: percent(100), height: percent(100), overflow: Overflow::clip() } PageError })
        })
        .transition_driver(crate::ui::layout::ShellTransitionDriver)
        .keep_alive_capacity(13),
    )?)
}

fn bind_page_host(event: On<Add<PageRouterHost>>, mut commands: Commands, state: Res<PageNavigationState>) {
    if let Some(handle) = state.handle {
        commands
            .entity(event.entity)
            .insert(RouterHostRegistration::new(handle));
    }
}

/// Keep existing page builders as business-content construction, below the Scene root.
/// They run only on a published mount, never on staging/fallback.
#[derive(SystemParam)]
struct PendingPageMounts<'w, 's> {
    inputs: RouteQueries<'w, 's>,
    pages: Query<'w, 's, (Entity, &'static PageMount), Without<PageContent>>,
}

fn uninitialized_active_pages(pending: &PendingPageMounts) -> Vec<(Entity, &'static str, RouteLocation)> {
    let inputs = pending.inputs.read();
    pending
        .pages
        .iter()
        .filter_map(|(entity, mount)| {
            inputs
                .current(entity)
                .filter(|input| location::canonical_legacy_location(input.location()).is_none())
                .map(|input| (entity, mount.route, input.location().clone()))
        })
        .collect()
}
fn initialize_pages(
    pending: PendingPageMounts,
    errors: Query<Entity, (With<PageError>, Without<ErrorContentReady>)>,
    gate: Res<RouterInputGate>,
    mut commands: Commands,
) {
    let pending = uninitialized_active_pages(&pending);
    let errors: Vec<_> = errors.iter().filter(|entity| gate.allows_keyboard(*entity)).collect();
    if pending.is_empty() && errors.is_empty() {
        return;
    }
    // Keep content construction atomic at the existing chained flush boundary.
    commands.queue(move |world: &mut World| mount_pages(world, pending, errors));
}

fn mount_pages(world: &mut World, pending: Vec<(Entity, &'static str, RouteLocation)>, errors: Vec<Entity>) {
    for (parent, route, location) in pending {
        let args = PageArgs::from_location(&location);
        if let Some(PreviewPageContent(content)) = world.get::<PreviewPageContent>(parent).copied() {
            match route {
                R_HOME => view::home::activate_view(world, content),
                R_PLAYLISTS => view::playlist::activate_queue_view(world, content),
                _ => {}
            }
            tab_navigation::mount(world, content);
            world
                .entity_mut(parent)
                .remove::<PreviewPageContent>()
                .insert(PageContent(content));
            continue;
        }
        let builder: fn(&mut World, Entity, &PageArgs) -> Entity = match route {
            R_HOME => view::home::build,
            R_MUSIC => view::music::build,
            R_COLLECTED => view::music::build_collected,
            R_CONNECTION => view::connection::build,
            R_SETTINGS_NETWORK | R_CONNECTION_OUTPUTS => view::connection::build_category,
            R_AUDIO_CACHE => view::music::cache::build,
            R_SONGS => view::songs::build,
            R_SONG_DETAIL => view::music::song_detail::build,
            R_ALBUMS => view::albums::build,
            R_ALBUM_DETAIL => view::album_detail::build,
            R_ARTISTS => view::artists::build,
            R_ARTIST_DETAIL => view::artist_detail::build,
            R_LIBRARY => view::library::build,
            R_LIBRARY_DETAIL => view::library_detail::build,
            R_PLAYLISTS => view::playlist::build_playlists,
            R_PLAYLIST_DETAIL => view::playlist::build_playlist_detail,
            R_MUSICLISTS => view::musiclists::build,
            R_MUSICLIST_DETAIL => view::musiclist::build,
            R_SETTINGS | R_SETTINGS_ACCOUNT | R_SETTINGS_GENERAL | R_SETTINGS_THEME | R_SETTINGS_DATA
            | R_SETTINGS_ABOUT => view::settings::build,
            R_PLAYER => view::player::build,
            _ => continue,
        };
        if route == R_LIBRARY_DETAIL {
            if let Some(context) = location::library_context(&args) {
                world.insert_resource(context);
            }
        }
        let content = builder(world, parent, &args);
        tab_navigation::mount(world, content);
        world.entity_mut(parent).insert(PageContent(content));
    }
    for entity in errors {
        let Some(i18n) = world.get_resource::<crate::i18n::I18n>() else {
            continue;
        };
        let message = i18n.t("navigation-load-failed");
        world.entity_mut(entity).insert((
            ErrorContentReady,
            children![(
                Text::new(message),
                ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_MUTED)
            )],
        ));
    }
}

#[derive(Component, Clone, Copy)]
struct PreviewPageContent(Entity);

pub(crate) fn prepare_preview_pages(world: &mut World, context: &bevy_ui_router::prelude::RouteTransitionContext) {
    if !world.contains_resource::<crate::i18n::I18n>()
        || !world.contains_resource::<crate::plugin::svg_icon::ResSvgIcons>()
    {
        return;
    }
    let args = PageArgs::from_location(context.to());
    for target in context.entering() {
        let parent = target.content();
        if world.get::<PageContent>(parent).is_some() || world.get::<PreviewPageContent>(parent).is_some() {
            continue;
        }
        let Some(mount) = world.get::<PageMount>(parent) else {
            continue;
        };
        let content = match mount.route {
            R_HOME => view::home::build_view(world, parent),
            R_MUSIC => view::music::build(world, parent, &args),
            R_PLAYLISTS => {
                let content = view::playlist::build_queue_view(world, parent);
                view::playlist::show_queue_loading(world, content);
                content
            }
            R_CONNECTION => view::connection::build(world, parent, &args),
            _ => continue,
        };
        world.entity_mut(parent).insert(PreviewPageContent(content));
    }
}

pub fn on_link_activate(
    event: On<TapActivate>,
    links: Query<&PageLink>,
    mut navigation: PageNavigator,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    handle_page_link(event.event_target(), &links, &mut navigation);
    if navigation.has_pending() {
        request_ui_redraw_burst_now(&mut burst, &mut redraw, "router-link");
    }
}

pub struct FrontendRouterPlugin;
impl Plugin for FrontendRouterPlugin {
    fn build(&self, app: &mut App) {
        if !app.is_plugin_added::<bevy::scene::ScenePlugin>() {
            app.add_plugins(bevy::scene::ScenePlugin);
        }
        app.init_resource::<PageNavigationState>();
        match install_routes(app, &ROUTES) {
            Ok(handle) => app.world_mut().resource_mut::<PageNavigationState>().handle = Some(handle),
            Err(error) => {
                error!(?error, "cannot install page router");
                return;
            }
        }
        app.init_resource::<ResLibraryDetailContext>()
            .init_resource::<PendingActivatedHomeRoute>()
            .add_observer(bind_page_host)
            .add_observer(on_link_activate)
            .add_observer(navigation::cancel_scroll_restore_on_user_input)
            .configure_sets(
                Update,
                PageNavigationSet::Published.after(RouterScheduleSet::PublishSnapshots),
            )
            .add_systems(
                Update,
                (
                    view::settings::initialize_route_layouts,
                    initialize_pages,
                    navigation::sync_page_navigation,
                    navigation::normalize_legacy_page_location,
                    request_redraw_on_navigation,
                )
                    .chain()
                    .in_set(PageNavigationSet::Published),
            )
            .add_systems(Update, tab_navigation::sync.after(PageNavigationSet::Published))
            .add_systems(OnEnter(GuiLifecycleState::Activated), mark_home_on_activated)
            .add_systems(
                Update,
                push_pending_home_route.run_if(in_state(GuiLifecycleState::Activated)),
            )
            .add_plugins(view::resources::ResourcesPlugin)
            .add_plugins(view::LibraryPlugin)
            .add_plugins(view::music::MusicIndexPlugin)
            .add_plugins(view::content_actions::ContentActionsPlugin)
            .add_plugins(view::MusiclistsPlugin)
            .add_plugins(view::MusiclistViewPlugin)
            .add_plugins(view::PlaylistViewPlugin)
            .add_plugins(view::player::PlayerViewPlugin)
            .add_plugins(view::SettingsPlugin)
            .add_plugins(view::home::HomeSearchPlugin);
    }
}
fn mark_home_on_activated(mut pending: ResMut<PendingActivatedHomeRoute>) {
    pending.0 = true;
}
fn push_pending_home_route(
    mut pending: ResMut<PendingActivatedHomeRoute>,
    mut navigation: PageNavigator,
    hosts: Query<Entity, With<RouterHostRegistration>>,
) {
    if !pending.0 || hosts.is_empty() || navigation.has_pending() {
        return;
    }
    match navigation.replace(page_location(R_HOME, PageArgs::new())) {
        Ok(_) => {
            pending.0 = false;
            use lianyin_share::startup_diagnostics::{StartupOutcomeClass, StartupPhase, trace_startup_milestone};
            trace_startup_milestone(StartupPhase::FrontendHomeRouteQueued, StartupOutcomeClass::Ok);
        }
        Err(error) => warn!(?error, "home navigation not ready"),
    }
}

fn request_redraw_on_navigation(
    state: Res<PageNavigationState>,
    mut last: Local<Option<navigation::PageStackSnapshot>>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    let snapshot = state.stack_snapshot();
    if state.has_pending() || last.as_ref() != Some(&snapshot) {
        *last = Some(snapshot);
        request_ui_redraw_burst_now(&mut burst, &mut redraw, "router-navigation");
    }
}

#[cfg(test)]
pub(crate) mod test_support;
#[cfg(test)]
pub use test_support::{TestNavigationPlugin, push_page_fixture, register_page_fixture};

#[cfg(test)]
mod tests;
