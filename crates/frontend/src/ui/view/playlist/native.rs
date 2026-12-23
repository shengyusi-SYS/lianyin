//! Stable Native presentation over the existing Queue business container.
use super::*;
#[path = "native/menus.rs"]
mod menus;
use crate::ui::widget::pooled_music_list::{MusicListFilter, PooledMusicListContent};
use crate::ui::widget::track_filter::{self, TrackFilter};
use bevy::ui::InteractionDisabled;
use bevy::ui_widgets::{MenuFocusState, MenuFocusSystem};
use bevy_flair::prelude::*;
use menus::MenuScope;
use ui_widget::design_system::{self as ds, ButtonKind};

#[derive(Component, Clone, Copy)]
pub(crate) struct NativeQueue {
    list: Entity,
    toolbar: Entity,
    feedback: Entity,
    feedback_text: Entity,
    retry: Entity,
}
#[derive(Component, FromTemplate, Clone)]
struct Toolbar {
    owner: Entity,
    selector: Entity,
    toggle: Entity,
    back: Entity,
    clear: Entity,
    locate: Entity,
    more: Entity,
    search: Entity,
}
#[derive(Component, Clone, Copy)]
struct Header(Entity);
#[derive(Component, Clone)]
struct ClearSearch(Entity);
#[derive(Component, Clone)]
struct ZoneLabel(Entity);
#[derive(Component)]
pub(super) struct EmptyMessage(pub(super) Entity);

#[derive(Component, Default, PartialEq)]
#[require(Text)]
pub(super) struct QueueMessage(Option<&'static str>);

impl QueueMessage {
    fn update(mut shown: Mut<Self>, mut text: Mut<Text>, key: Option<&'static str>, i18n: &crate::i18n::I18n) {
        if shown.set_if_neq(Self(key)) {
            text.0 = key.map(|key| i18n.t(key)).unwrap_or_default();
        }
    }
}

#[derive(Component, Clone)]
struct Search(Entity);
#[derive(Component, Clone)]
struct ToggleSearch(Entity);
#[derive(Component, Clone)]
struct Retry(Entity);
#[derive(Component, Clone, Copy)]
enum Action {
    Sort,
    Delete,
    Save,
    Copy,
}
#[derive(Component, Clone)]
struct ActionBinding {
    owner: Entity,
    scope: MenuScope,
    action: Action,
}

pub(crate) fn install(app: &mut App) {
    menus::install(app);
    app.add_observer(clear_clicked)
        .add_observer(action)
        .add_observer(toggle_search)
        .add_observer(retry)
        .add_systems(
            Update,
            (
                search_changed.before(crate::ui::widget::pooled_music_list::MusicListPresentation),
                feedback
                    .after(loading::reconcile_active_page)
                    .run_if(bevy::ecs::schedule::common_conditions::any_with_component::<NativeQueue>),
                sync_directory,
                layout_toolbar,
                sync_search_overlay.after(PageNavigationSet::Published),
                sync_labels.after(crate::ui::widget::pooled_music_list::MusicListPresentation),
            ),
        )
        .add_systems(PostUpdate, sync_enabled.before(MenuFocusSystem));
}

/// The ordinary page owns its toolbar for the whole route lifetime, including
/// previews. Only the body is replaced when a different queue takes over.
#[derive(Component)]
pub(super) struct PageBody(Entity);

pub(super) fn page_body(world: &mut World, owner: Entity) -> Entity {
    if let Some(body) = world.get::<PageBody>(owner) {
        return body.0;
    }
    let toolbar = mount_toolbar(world, owner, true, ());
    world.entity_mut(toolbar).insert(ChildOf(owner));
    let body = world
        .spawn((
            Name::new("playlist_content"),
            Node {
                flex_direction: FlexDirection::Column,
                width: percent(100),
                min_height: px(0),
                flex_grow: 1.,
                flex_basis: px(0),
                ..default()
            },
            ChildOf(owner),
        ))
        .id();
    world.entity_mut(owner).insert(PageBody(body));
    body
}

fn mount_toolbar(world: &mut World, owner: Entity, ordinary: bool, trailing: impl SceneList) -> Entity {
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let mut search = crate::ui::widget::user_text_input::search();
    search.placeholder = i18n.t("home-search-placeholder");
    let toolbar = world.spawn_scene(bsn! {
        Node::default() ClassList::new("queue-toolbar queue-header") Name::new("playlist_toolbar")
        Toolbar { owner, selector:#Selector, more:#More, search:#Search, toggle:#Toggle, back:#Back, clear:#Clear, locate:#Locate }
        Children [
            #Toggle @ds::icon_button(i18n.t("player-queue-search"),bsn_list!{@ds::svg_icon(icons.search())},ButtonKind::Ghost)
            ~{ToggleSearch(owner)} Name::new("queue-search-toggle")
            -- #Back @ds::icon_button(i18n.t("musiclist-detail-back"),bsn_list!{@ds::svg_icon(icons.arrow_left())},ButtonKind::Ghost)
            ~{ToggleSearch(owner)} Node { display:Display::None }
            -- #Search ClassList::new("queue-filter") Node { display: Display::None }
            Children [
                #Clear @ds::icon_button(i18n.t("playlist-search-clear"),bsn_list!{@ds::svg_icon(icons.x())},ButtonKind::Ghost)
                ~{ClearSearch(owner)} Name::new("queue-search-clear") Node { display:Display::None }
            ]
            -- #Selector @ds::button_with_content(bsn_list!{
                Node::default() ClassList::new("queue-selector-label") Pickable::IGNORE
                Children [Text({i18n.t("player-queue")}) TextLayout::no_wrap() Pickable::IGNORE]
                -- Node::default() ClassList::new("queue-zone-label") Pickable::IGNORE
                Children [Text::default() TextLayout::no_wrap() Pickable::IGNORE ~{ZoneLabel(owner)}]
                -- @ds::svg_icon(icons.chevron_down()) ClassList::new("queue-arrow")
            },ButtonKind::Secondary) ClassList::new("button queue-selector")
            ~{PlaylistSelectorBtn {container_id:owner}} on(selector::on_selector_click) Name::new("player-queue-selector")
            -- #Locate @ds::icon_button(i18n.t("player-queue-locate"),bsn_list!{@ds::svg_icon(icons.navigation())},ButtonKind::Ghost)
            ~{PlaylistLocateButton { container_id:owner }} on(locate::on_click) Name::new("playlist_locate_btn")
            -- #More @ds::popup(bsn_list!{@ds::svg_icon(icons.more())},bsn_list!{}) ClassList::new("select-root queue-action-menu queue-more")
            -- {trailing}
        ]
    }).expect("queue toolbar uses registered assets").id();
    let parts = world.get::<Toolbar>(toolbar).expect("queue toolbar refs").clone();
    let mut accessible = accesskit::Node::new(accesskit::Role::Button);
    accessible.set_label(i18n.t("player-queue"));
    world
        .entity_mut(parts.selector)
        .insert(bevy::a11y::AccessibilityNode(accessible));
    let editor = world
        .spawn((
            track_filter::editor(i18n.t("player-queue-search"), search),
            Search(owner),
        ))
        .insert(Name::new("queue-search"))
        .id();
    let filter = TrackFilter::attach(world, parts.search, editor, parts.toggle);
    menus::mount(world, owner, &parts);
    if ordinary {
        world.entity_mut(toolbar).insert((
            crate::ui::layout::QueueToolbar {
                search: parts.toggle,
                more: parts.more,
            },
            crate::ui::layout::floating_toolbar(),
        ));
        let trigger = world.get::<ds::Popup>(parts.more).unwrap().trigger;
        for entity in [
            parts.toggle,
            parts.back,
            parts.search,
            parts.selector,
            parts.locate,
            trigger,
        ] {
            world
                .entity_mut(entity)
                .insert(crate::ui::layout::ShellGlassPane::Navigation);
        }
    }
    world
        .entity_mut(owner)
        .insert((Header(toolbar), MusicListFilter::default(), filter));
    toolbar
}

pub(crate) fn mount(world: &mut World, owner: Entity, trailing: impl SceneList) {
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let toolbar = mount_toolbar(world, owner, false, trailing);
    world.entity_mut(toolbar).insert(ChildOf(owner));
    let feedback = world
        .spawn((Node::default(), ClassList::new("queue-feedback"), ChildOf(owner)))
        .id();
    let feedback_text = world
        .spawn((
            QueueMessage(Some("loading")),
            Text::new(i18n.t("loading")),
            ChildOf(feedback),
        ))
        .id();
    let retry = world
        .spawn_scene(bsn! {
            @ds::button(i18n.t("catalog-detail-retry"), ButtonKind::Secondary)
            Node { display: Display::None } InteractionDisabled ~{Retry(owner)}
        })
        .expect("Native queue Retry uses the registered DS scene")
        .id();
    world.entity_mut(retry).insert(ChildOf(feedback));
    let list = world
        .spawn((
            PooledListBundle::new(0, 48.0, 4.0),
            Node::default(),
            Name::new("player-queue-list"),
            ClassList::new("queue-list"),
            ChildOf(owner),
            PlaylistListOwner(owner),
            UiPlaylistContainer {
                playlist_id: String::new(),
            },
            RouteScroll::new(format!("native-queue:{owner:?}")).with_restore_policy(RouteScrollRestorePolicy::Explicit),
            ui_widget::SmoothScroll,
        ))
        .id();
    world.spawn((
        ChildOf(list),
        Node::default(),
        ClassList::new("queue-list-content"),
        PooledMusicListContent {
            compact: true,
            playlist_drag: Some(PlaylistDragVisualRow {
                container_id: owner,
                playlist_id: String::new(),
            }),
            ..default()
        },
        PlaylistListInnerContent {
            container_id: owner,
            playlist_id: String::new(),
        },
    ));
    world.spawn((
        ChildOf(list),
        Node {
            display: Display::None,
            ..default()
        },
        ClassList::new("queue-drop-indicator"),
        Visibility::Hidden,
        PlaylistDragIndicator {
            container_id: owner,
            playlist_id: String::new(),
        },
        Pickable::IGNORE,
    ));
    world.entity_mut(owner).insert(NativeQueue {
        list,
        toolbar,
        feedback,
        feedback_text,
        retry,
    });
}

pub(crate) fn prepare_rebind_focus(world: &mut World, owner: Entity) {
    let Some(parts) = world.get::<NativeQueue>(owner).copied() else {
        return;
    };
    // A delivered edit replaces pooled row bindings. Its menu has returned
    // focus to a row button which is about to be recycled; hand it to the
    // retained header before invalidating the pool, rather than restoring a
    // now-different entry or treating recycling as an outside-focus dismissal.
    if let Some(focused) = world
        .get_resource::<bevy::input_focus::InputFocus>()
        .and_then(|focus| focus.get())
    {
        let mut parents = world.query::<&ChildOf>();
        let in_list = focused == parts.list
            || parents
                .query(world)
                .iter_ancestors(focused)
                .any(|parent| parent == parts.list);
        if in_list && let Some(trigger) = world.get::<Toolbar>(parts.toolbar).map(|toolbar| toolbar.selector) {
            world
                .resource_mut::<bevy::input_focus::InputFocus>()
                .set(trigger, bevy::input_focus::FocusCause::Navigated);
        }
    }
}

pub(super) fn apply_window(world: &mut World, owner: Entity, queue: &str, focus: Option<usize>) {
    let Some(parts) = world.get::<NativeQueue>(owner).copied() else {
        return;
    };
    prepare_rebind_focus(world, owner);
    world.entity_mut(parts.list).insert((
        UiPlaylistContainer {
            playlist_id: queue.into(),
        },
        ui_widget::PooledListInvalidated,
    ));
    // A replacement window also retires any unapplied position from the old
    // window. In particular, a rejected Locate must not retain that request.
    world.entity_mut(parts.list).remove::<PlaylistPendingFocus>();
    if let Some(index) = focus {
        world.entity_mut(parts.list).insert(PlaylistPendingFocus(index));
    }
    let children: Vec<_> = world
        .get::<Children>(parts.list)
        .into_iter()
        .flatten()
        .copied()
        .collect();
    for child in children {
        if let Some(mut content) = world.get_mut::<PooledMusicListContent>(child) {
            content.playlist_drag = Some(PlaylistDragVisualRow {
                container_id: owner,
                playlist_id: queue.into(),
            });
        }
        if let Some(mut inner) = world.get_mut::<PlaylistListInnerContent>(child) {
            inner.playlist_id = queue.into();
        }
        if let Some(mut indicator) = world.get_mut::<PlaylistDragIndicator>(child) {
            indicator.playlist_id = queue.into();
        }
    }
}

fn sync_labels(
    pages: Query<(&Header, Option<&PlaylistPageSourceContext>, &MusicListFilter)>,
    bars: Query<&Toolbar>,
    sizes: Query<&ComputedNode>,
    mut labels: Query<(&ZoneLabel, &mut Text, &ChildOf)>,
    mut cells: Query<&mut Node, Without<QueueMessage>>,
    mut messages: Query<(&mut QueueMessage, &mut Node, &mut Text), Without<ZoneLabel>>,
    i18n: Option<Res<crate::i18n::I18n>>,
    lists: Query<(&PlaylistListOwner, &PooledList, &EmptyMessage)>,
    cache: Res<PlayerStateCache>,
) {
    for (label, mut text, cell) in &mut labels {
        let Ok((header, source, _)) = pages.get(label.0) else {
            continue;
        };
        let wide = bars
            .get(header.0)
            .ok()
            .and_then(|bar| sizes.get(bar.selector).ok())
            .is_some_and(|size| content_width(size) >= 200.);
        let value = source
            .and_then(|source| cache.zone_display_name(&source.source_target))
            .unwrap_or_default();
        let display = if wide && !value.is_empty() {
            Display::Flex
        } else {
            Display::None
        };
        if let Ok(mut node) = cells.get_mut(cell.parent())
            && node.display != display
        {
            node.display = display;
        }
        if text.0 != value {
            text.0 = value.to_owned();
        }
    }
    for (owner, list, message) in &lists {
        let Ok((shown, mut node, text)) = messages.get_mut(message.0) else {
            continue;
        };
        let empty = list.total_count == 0;
        if empty && let Some(i18n) = i18n.as_deref() {
            let filtered = pages
                .get(owner.0)
                .is_ok_and(|(_, _, filter)| !filter.query.trim().is_empty());
            let key = if filtered {
                "search-no-results"
            } else {
                "player-queue-empty"
            };
            QueueMessage::update(shown, text, Some(key), i18n);
        }
        let display = if empty { Display::Flex } else { Display::None };
        if node.display != display {
            node.display = display;
        }
    }
}

// Match container queries against usable space, excluding page and button padding.
fn content_width(node: &ComputedNode) -> f32 {
    node.content_box().width() * node.inverse_scale_factor()
}

fn layout_toolbar(
    bars: Query<(&Toolbar, Ref<ComputedNode>, &Children)>,
    pages: Query<Ref<MusicListFilter>>,
    mut nodes: Query<&mut Node>,
    mut classes: Query<&mut ClassList>,
    viewport: Option<Res<crate::ui::viewport::ViewportSize>>,
    touch: Option<Res<crate::ui::viewport::TouchControls>>,
) {
    for (bar, computed, children) in &bars {
        let Ok(filter) = pages.get(bar.owner) else {
            continue;
        };
        let Ok(search) = nodes.get_mut(bar.search) else {
            continue;
        };
        // Opening or closing an empty editor changes neither the filter nor the toolbar width.
        if !search.is_changed()
            && !computed.is_changed()
            && !filter.is_changed()
            && !viewport.as_ref().is_some_and(|v| v.is_changed())
        {
            continue;
        }
        let open = search.display != Display::None;
        let narrow = viewport
            .as_deref()
            .is_some_and(|v| *v < crate::ui::viewport::ViewportSize::Medium)
            || touch.is_some();
        let width = content_width(&computed);
        let search_alone = narrow || width < 608.;
        if open && let Ok(mut style) = classes.get_mut(bar.search) {
            if search_alone && !style.contains("is-alone") {
                style.add("is-alone");
            }
            if !search_alone && style.contains("is-alone") {
                style.remove("is-alone");
            }
        }
        // The player panel stays narrow even on desktop. Collapse the whole
        // action group, including the panel's close button, while editing.
        for entity in children.iter().chain([bar.clear]) {
            let visible = if entity == bar.search {
                continue;
            } else if entity == bar.toggle {
                !open
            } else if entity == bar.back {
                open
            } else if entity == bar.clear {
                open && !filter.query.is_empty()
            } else {
                !open || !search_alone
            };
            if let Ok(mut node) = nodes.get_mut(entity) {
                let display = if visible { Display::Flex } else { Display::None };
                if node.display != display {
                    node.display = display;
                }
            }
        }
    }
}

fn clear_clicked(ev: On<ui_widget::TapActivate>, buttons: Query<&ClearSearch>, mut commands: Commands) {
    let Ok(&ClearSearch(owner)) = buttons.get(ev.entity) else {
        return;
    };
    commands.queue(move |world: &mut World| {
        if let Some(field) = world.get::<TrackFilter>(owner).copied() {
            field.clear(world);
        }
    });
}

fn retry(ev: On<ui_widget::TapActivate>, buttons: Query<&Retry>, mut pages: Query<&mut loading::PlaylistLoadState>) {
    let Ok(button) = buttons.get(ev.entity) else { return };
    if let Ok(mut state) = pages.get_mut(button.0)
        && *state == loading::PlaylistLoadState::Failed
    {
        *state = loading::PlaylistLoadState::Stale;
    }
}

fn action(ev: On<ui_widget::TapActivate>, bindings: Query<&ActionBinding>, mut commands: Commands) {
    let Ok(binding) = bindings.get(ev.entity) else { return };
    let binding = binding.clone();
    commands.queue(move |world: &mut World| {
        if !surface::is_active(world, binding.owner) {
            return;
        }
        let Some(current) = world.get::<PlaylistCurrentSort>(binding.owner) else {
            return;
        };
        let Some(source) = world.get::<PlaylistPageSourceContext>(binding.owner).cloned() else {
            return;
        };
        // Re-read the authority and directory when committing an action.
        if MenuScope::current(world, binding.owner).as_ref() != Some(&binding.scope)
            || !binding
                .scope
                .action_allowed(binding.action, current, &source, world.resource::<PlayerStateCache>())
            || world
                .get_resource::<PlaylistDragState>()
                .is_some_and(PlaylistDragState::is_busy)
        {
            return;
        }
        let name = world
            .get::<AllPlaylistsMeta>(binding.owner)
            .and_then(|all| all.queues.iter().find(|q| q.id == binding.scope.queue))
            .map(|q| q.name.clone())
            .unwrap_or_default();
        match binding.action {
            Action::Delete => {
                let cache = world.resource::<PlayerStateCache>();
                if management_dialog::playing_queue(cache, &source.source_target) != Some(&source.queue_id) {
                    let Some(directory) = world.get::<AllPlaylistsMeta>(binding.owner) else {
                        return;
                    };
                    let expected_revision = directory.revision;
                    let remote = cache.current_playback_guard().and_then(|guard| guard.remote);
                    let Some(generation) = world
                        .get_mut::<PlaylistCurrentSort>(binding.owner)
                        .and_then(|mut current| current.write_gate.begin_mutation())
                    else {
                        return;
                    };
                    sync_playlist_toolbar_buttons(world);
                    world.trigger(DeletePlaylistEvent {
                        zone_target: source.source_target,
                        remote,
                        expected_revision,
                        playlist_id: source.queue_id,
                        container_id: binding.owner,
                        generation,
                    });
                    return;
                }
                let Some(selector) = world
                    .get::<Header>(binding.owner)
                    .and_then(|h| world.get::<Toolbar>(h.0))
                    .map(|bar| bar.selector)
                else {
                    return;
                };
                world.entity_mut(selector).insert(selector::ConfirmDeletion);
                world.trigger(ui_widget::TapActivate { entity: selector });
                world.entity_mut(selector).remove::<selector::ConfirmDeletion>();
            }
            Action::Sort => {
                use crate::ui::widget::sort_dialog::{OpenSortDialog, SortDialogOption, SortDialogPresentation};
                let Some(window) = world.get::<QueueWindowState>(binding.owner) else {
                    return;
                };
                let Some(opener) = world
                    .get::<Header>(binding.owner)
                    .and_then(|h| world.get::<Toolbar>(h.0))
                    .and_then(|bar| world.get::<ds::Popup>(bar.more))
                    .map(|p| p.trigger)
                else {
                    return;
                };
                let i18n = world.resource::<crate::i18n::I18n>();
                let options = PLAYLIST_SORT_OPTIONS
                    .iter()
                    .map(|(field, order, key)| SortDialogOption {
                        label: i18n.t(key),
                        is_current: current.sort_field == *field && current.sort_order == *order,
                    })
                    .collect();
                world.insert_resource(PlaylistSortDialogOwner {
                    container_id: binding.owner,
                    queue: lianyin_share::structs::zone_control::ZoneQueueRef {
                        target: source.source_target,
                        queue_id: binding.scope.queue,
                    },
                    expected_version: window.version.clone(),
                });
                world.trigger(OpenSortDialog {
                    opener,
                    presentation: SortDialogPresentation::Queue,
                    options,
                    page_tag: PAGE_TAG,
                });
            }
            Action::Save => world.trigger(OpenSavePlaylistAsMusiclistDialog {
                container_id: binding.owner,
                playlist_name: name,
                queue: lianyin_share::structs::zone_control::ZoneQueueRef {
                    target: source.source_target,
                    queue_id: binding.scope.queue,
                },
            }),
            Action::Copy => copy_to_zone_dialog::open(world, binding.owner, &binding.scope.queue, name),
        }
    });
}
fn sync_search_overlay(
    rows: Query<(&Node, Has<ds::ForeignOverlay>)>,
    fields: Query<(Entity, &TrackFilter), With<Header>>,
    surfaces: surface::QueueSurfaces,
    mut commands: Commands,
) {
    for (owner, field) in &fields {
        field.sync_back(&mut commands, &rows, surfaces.active_owner(owner).is_some());
    }
}

fn toggle_search(ev: On<ui_widget::TapActivate>, toggles: Query<&ToggleSearch>, mut commands: Commands) {
    let Ok(&ToggleSearch(owner)) = toggles.get(ev.entity) else {
        return;
    };
    commands.queue(move |world: &mut World| {
        if let Some(field) = world.get::<TrackFilter>(owner).copied() {
            field.toggle(world);
            if let Some(mut filter) = world.get_mut::<MusicListFilter>(owner)
                && !filter.query.is_empty()
            {
                filter.query.clear();
            }
        }
    });
}

fn search_changed(
    inputs: Query<(&Search, &ui_widget::TextInputValue), Changed<ui_widget::TextInputValue>>,
    mut filters: Query<&mut MusicListFilter>,
) {
    for (owner, input) in &inputs {
        if let Ok(mut filter) = filters.get_mut(owner.0)
            && filter.query != input.0
        {
            filter.query.clone_from(&input.0);
        }
    }
}
fn feedback(
    pages: Query<(
        Entity,
        &NativeQueue,
        &loading::PlaylistLoadState,
        Option<&MusicListDataSource>,
        Option<&PlaylistPageSourceContext>,
        Option<&surface::DisplayedPlayingQueue>,
        Has<loading::RetainedRefresh>,
    )>,
    lists: Query<&ui_widget::PooledList>,
    mut texts: Query<(&mut QueueMessage, &mut Text)>,
    mut nodes: Query<(&mut Node, Has<InteractionDisabled>)>,
    toolbars: Query<&Toolbar>,
    parents: Query<&ChildOf>,
    mut focus: Option<ResMut<bevy::input_focus::InputFocus>>,
    i18n: Res<crate::i18n::I18n>,
    cache: Res<PlayerStateCache>,
    surfaces: surface::QueueSurfaces,
    mut classes: Query<&mut ClassList>,
    mut commands: Commands,
) {
    for (owner, parts, state, source, context, playing, retained) in &pages {
        let current = context.is_some_and(|context| {
            route_guard::playlist_page_owner_is_current(&cache, context)
                && surfaces
                    .active_owner(owner)
                    .is_some_and(|host| host.accepts_queue(&context.queue_id))
        });
        let retained = retained
            && current
            && source.is_some_and(|data| !data.items.is_empty())
            && *state == loading::PlaylistLoadState::Failed;
        let next = match state {
            loading::PlaylistLoadState::Failed => Some("playlist-refresh-failed"),
            loading::PlaylistLoadState::WaitingForPlayback => Some("loading"),
            loading::PlaylistLoadState::Loading
                if source.is_none()
                    || playing.is_some_and(|playing| {
                        source.and_then(|data| data.zone_queue.as_ref()) != Some(&playing.0)
                    }) =>
            {
                Some("loading")
            }
            _ if source.is_some_and(|source| source.items.is_empty()) => Some("player-queue-empty"),
            _ if source.is_some() && lists.get(parts.list).is_ok_and(|list| list.total_count == 0) => {
                Some("search-no-results")
            }
            _ => None,
        };
        if let Ok((mut node, _)) = nodes.get_mut(parts.feedback) {
            let display = if next.is_none() { Display::None } else { Display::Flex };
            if node.display != display {
                node.display = display;
            }
        }
        if let Ok(mut classes) = classes.get_mut(parts.feedback)
            && classes.contains("is-retained") != retained
        {
            if retained {
                classes.add("is-retained");
            } else {
                classes.remove("is-retained");
            }
        }
        if let Ok((mut node, _)) = nodes.get_mut(parts.list) {
            let display = if current && (next.is_none() || retained) {
                Display::Flex
            } else {
                Display::None
            };
            if node.display != display {
                node.display = display;
            }
        }
        if let Ok((shown, text)) = texts.get_mut(parts.feedback_text) {
            QueueMessage::update(shown, text, next, &i18n);
        }
        if let Ok((mut node, disabled)) = nodes.get_mut(parts.retry) {
            let failed = *state == loading::PlaylistLoadState::Failed;
            let display = if failed { Display::Flex } else { Display::None };
            // The router revokes focus from hidden Native controls. Retain
            // focus inside the queue before hiding its activated Retry.
            if !failed
                && node.display != display
                && let Some(focus) = focus.as_deref_mut()
                && focus.get().is_some_and(|focused| {
                    focused == parts.retry || parents.iter_ancestors(focused).any(|ancestor| ancestor == parts.retry)
                })
                && let Ok(toolbar) = toolbars.get(parts.toolbar)
            {
                focus.set(toolbar.selector, bevy::input_focus::FocusCause::Navigated);
            }
            if node.display != display {
                node.display = display;
            }
            if failed && disabled {
                commands.entity(parts.retry).remove::<InteractionDisabled>();
            } else if !failed && !disabled {
                commands.entity(parts.retry).insert(InteractionDisabled);
            }
        }
    }
}

pub(super) fn refresh_header(world: &mut World, owner: Entity) {
    menus::refresh(world, owner);
}

pub(super) fn clear_binding(world: &mut World, owner: Entity) {
    menus::clear(world, owner);
    clear_search(world, owner);
}

pub(super) fn clear_search(world: &mut World, owner: Entity) {
    if let Some(field) = world.get::<TrackFilter>(owner).copied() {
        field.reset(world);
    }
}

fn sync_directory(
    owners: Query<
        (
            Entity,
            Option<Ref<AllPlaylistsMeta>>,
            Option<Ref<PlaylistPageSourceContext>>,
            Option<&MenuScope>,
        ),
        With<Header>,
    >,
    cache: Res<PlayerStateCache>,
    mut commands: Commands,
) {
    for (owner, directory, source, previous) in &owners {
        let changed = directory.as_ref().is_some_and(|value| value.is_changed())
            || source.as_ref().is_some_and(|value| value.is_changed());
        if !changed {
            if !cache.is_changed() {
                continue;
            }
            // A progress tick can change the cache, but only the directory
            // and source can change which queue IDs it contains.
            let owned = source
                .as_deref()
                .zip(directory.as_deref())
                .is_some_and(|(source, directory)| MenuScope::owns_directory(&cache, source, directory));
            if owned == previous.is_some() && previous.is_none_or(|scope| scope.matches_authority(&cache)) {
                continue;
            }
        }
        commands.queue(move |world: &mut World| menus::refresh(world, owner));
    }
}

fn sync_enabled(
    toolbars: Query<&Toolbar>,
    actions: Query<(Entity, &ActionBinding, &ChildOf)>,
    menu_focus: Query<&MenuFocusState>,
    sources: Query<(&PlaylistCurrentSort, &PlaylistPageSourceContext, &MenuScope)>,
    surfaces: surface::QueueSurfaces,
    cache: Res<PlayerStateCache>,
    drag: Res<PlaylistDragState>,
    popups: Query<(Entity, &ds::Popup)>,
    disabled: Query<Has<InteractionDisabled>>,
    mut commands: Commands,
) {
    let mut set_disabled = |entity: Entity, next: bool| {
        if disabled.get(entity).ok() == Some(next) {
            return;
        }
        if next {
            if let Some((root, _)) = popups.iter().find(|(_, popup)| popup.trigger == entity) {
                commands.trigger(bevy::ui_widgets::RequestClose { source: root });
            }
            commands.entity(entity).try_insert(InteractionDisabled);
        } else {
            commands.entity(entity).try_remove::<InteractionDisabled>();
        }
    };
    for toolbar in &toolbars {
        let current = sources.get(toolbar.owner).ok().filter(|(_, source, _)| {
            surfaces.active_owner(toolbar.owner).is_some()
                && route_guard::playlist_page_owner_is_current(&cache, source)
        });
        // The header already tracks membership of the displayed queue.
        let selection_ready = current.is_some_and(|(sort, source, scope)| {
            sort.write_gate.is_ready() && scope.target == source.source_target && scope.queue == source.queue_id
        }) && !drag.is_busy();
        let ready = selection_ready && current.is_some_and(|(_, _, scope)| scope.exists);
        set_disabled(toolbar.selector, !selection_ready);
        if let Ok((_, popup)) = popups.get(toolbar.more) {
            set_disabled(popup.trigger, !ready);
        }
    }
    for (entity, action, parent) in &actions {
        if menu_focus.get(parent.parent()) == Ok(&MenuFocusState::Closed) {
            continue;
        }
        let enabled = sources.get(action.owner).ok().is_some_and(|(sort, source, scope)| {
            surfaces.active_owner(action.owner).is_some()
                && !drag.is_busy()
                && scope == &action.scope
                && scope.action_allowed(action.action, sort, source, &cache)
        });
        set_disabled(entity, !enabled);
    }
}
