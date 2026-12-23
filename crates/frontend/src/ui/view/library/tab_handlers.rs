use crate::{
    plugin::AsyncTask,
    plugin::svg_icon::ResSvgIcons,
    ui::{
        popup::PopupLayer,
        ui_event::{
            ConfirmDeleteLibrary, LibScrapeReadyChanged, LibraryScrapeStatsProgressEvent, OpenDeleteLibraryDialog,
            OpenLocalLibraryActionsDialog, RemoteSharedLibrariesChanged, WarningEvent,
        },
        uses::scan_count::{UiFolderScan, UiRootStats, apply_root_stats},
        widget::lib_item::UiLibraryItem,
    },
};
use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{Activate, observe},
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    invoke::{
        GetLocalRootLibraryScanSnapshotsReturn, InvokeSenderTrait, RemoveLibraryInvoke, RemoveLibraryRejection,
        RemoveLibraryReturn, RescanAllLibrariesReturn,
    },
    library::{Library, RootLibraryScrapeStatsSnapshot},
};
use std::collections::HashMap;
use ui_widget::ThemeTextColor;
use ui_widget::tokens;

use bevy::picking::Pickable;
use bevy_flair::prelude::ClassList;

use super::{
    ActiveLibraryTab, LIVE_TAB, LibraryScanButton, LibraryTabContent, RemoteLibraryTabData, SHARED_TAB, UiLibList,
    libs_command,
};

pub type RootLibraryStatsView = RootLibraryScrapeStatsSnapshot;

#[derive(Resource, Default)]
pub struct RootLibraryStatsCache(pub HashMap<String, RootLibraryStatsView>);

pub(super) fn replace_root_stats_cache(
    cache: &mut RootLibraryStatsCache,
    snapshots: impl IntoIterator<Item = RootLibraryStatsView>,
) {
    cache.0.clear();
    for snapshot in snapshots {
        cache.0.insert(snapshot.root_library_id.clone(), snapshot);
    }
}

pub(super) fn upsert_root_stats(cache: &mut RootLibraryStatsCache, snapshot: RootLibraryStatsView) {
    cache.0.insert(snapshot.root_library_id.clone(), snapshot);
}

pub(super) fn root_stats_for_library(cache: &RootLibraryStatsCache, library_id: &str) -> Option<RootLibraryStatsView> {
    cache.0.get(library_id).cloned()
}

pub(super) fn library_scan_button_disabled(active_tab_index: usize, cache: &RootLibraryStatsCache) -> bool {
    active_tab_index != 0 || !cache.0.values().any(|snapshot| snapshot.can_manual_scan)
}

pub(super) fn should_fetch_initial_root_stats(cache: &RootLibraryStatsCache) -> bool {
    cache.0.is_empty()
}

type RootMarkers = Or<(With<UiRootStats>, With<UiFolderScan>)>;

pub(super) fn replace_root_stats(world: &mut World, snapshots: GetLocalRootLibraryScanSnapshotsReturn) {
    let mut cache = RootLibraryStatsCache::default();
    replace_root_stats_cache(&mut cache, snapshots);
    for entity in world.query_filtered::<EntityMut, RootMarkers>().iter_mut(world) {
        apply_root_stats(entity, |id| cache.0.get(id));
    }
    world.insert_resource(cache);
    refresh_scan_buttons(world);
}

fn project_one<'w>(markers: impl IntoIterator<Item = EntityMut<'w>>, snapshot: &RootLibraryStatsView) {
    for entity in markers {
        apply_root_stats(entity, |id| (id == snapshot.root_library_id).then_some(snapshot));
    }
}

pub(super) fn update_root_stats(world: &mut World, snapshot: RootLibraryStatsView) {
    project_one(
        world.query_filtered::<EntityMut, RootMarkers>().iter_mut(world),
        &snapshot,
    );
    upsert_root_stats(&mut world.resource_mut::<RootLibraryStatsCache>(), snapshot);
    refresh_scan_buttons(world);
}

pub(super) fn refresh_scan_buttons(world: &mut World) {
    let index = world.get_resource::<ActiveLibraryTab>().map_or(0, |tab| tab.index);
    let disabled = world
        .get_resource::<RootLibraryStatsCache>()
        .is_none_or(|cache| library_scan_button_disabled(index, cache));
    let mut buttons = world.query_filtered::<(Entity, Has<InteractionDisabled>), With<LibraryScanButton>>();
    let changed: Vec<_> = buttons
        .iter(world)
        .filter_map(|(id, was_disabled)| (was_disabled != disabled).then_some(id))
        .collect();
    for id in changed {
        if disabled {
            world.entity_mut(id).insert(InteractionDisabled);
        } else {
            world.entity_mut(id).remove::<InteractionDisabled>();
        }
    }
}

pub(super) fn build_scan_summary_warning_event(result: &RescanAllLibrariesReturn) -> Option<WarningEvent> {
    let accepted = result.accepted_root_ids.len();
    let skipped = result.skipped_busy_root_ids.len();

    match (accepted, skipped) {
        (0, 0) => None,
        (accepted, 0) => Some(WarningEvent {
            i18n_key: "library-scan-summary-started".to_string(),
            args: HashMap::from([("count".to_string(), accepted.to_string())]),
        }),
        (0, skipped) => Some(WarningEvent {
            i18n_key: "library-scan-summary-skipped-busy".to_string(),
            args: HashMap::from([("count".to_string(), skipped.to_string())]),
        }),
        (accepted, skipped) => Some(WarningEvent {
            i18n_key: "library-scan-summary-partial".to_string(),
            args: HashMap::from([
                ("accepted".to_string(), accepted.to_string()),
                ("skipped".to_string(), skipped.to_string()),
            ]),
        }),
    }
}

pub(super) fn on_remote_libs_changed(ev: On<RemoteSharedLibrariesChanged>, mut data: ResMut<RemoteLibraryTabData>) {
    let tabs =
        ev.0.iter()
            .map(|content| {
                (
                    content.endpoint_id.clone(),
                    content.display_name.clone(),
                    content.items.clone(),
                )
            })
            .collect();
    if data.tabs != tabs {
        data.tabs = tabs;
        let allowed: std::collections::HashSet<_> = data.tabs.iter().map(|(id, _, _)| id.clone()).collect();
        data.confirmed_empty.retain(|id| allowed.contains(id));
        data.offline.retain(|id| allowed.contains(id));
        data.read_failed.retain(|id| allowed.contains(id));
    }
}

/// 音乐库 Tab 切换：本地／收藏使用保存的根库，之后按设备浏览远程来源
#[derive(Component)]
struct RemoteLibraryName;
#[derive(Component)]
struct RemoteLibraryCounts;

fn remote_library_counts(library: &Library, i18n: &crate::i18n::I18n) -> String {
    format!(
        "{} {} · {} {}",
        library.stats.music_count,
        i18n.t("library-stat-songs"),
        library.stats.children_count,
        i18n.t("library-stat-folders")
    )
}

pub(super) fn on_library_tab_changed(
    ev: On<ui_widget::TabChanged>,
    mut commands: Commands,
    bars: Query<(), With<super::LibraryLocations>>,
) {
    if !bars.contains(ev.tab_bar_entity) {
        return;
    }
    let (bar, index) = (ev.tab_bar_entity, ev.index);
    commands.queue(move |world: &mut World| {
        use crate::router_setup::{PageArgs, PageNavigationState, R_LIBRARY, page_location, with_page_navigation};
        if world.contains_resource::<PageNavigationState>() {
            let destination = if index == super::CACHE_TAB {
                page_location(crate::router_setup::R_AUDIO_CACHE, PageArgs::new())
            } else {
                let view = match index {
                    0 => "local",
                    LIVE_TAB => "live",
                    super::FAVORITES_TAB => "favorites",
                    _ => "shared",
                };
                page_location(R_LIBRARY, PageArgs::from([("view", view)]))
            };
            with_page_navigation(world, |router| router.replace(destination));
        } else if let Ok(frame) = world.query_filtered::<Entity, With<LibraryTabContent>>().single(world) {
            display_location(world, frame, bar, index, true);
        }
    });
}

pub(super) fn display_location(world: &mut World, frame: Entity, bar: Entity, index: usize, changed: bool) {
    world.resource_mut::<ActiveLibraryTab>().index = index;
    let viewport = super::ensure_viewport(world, frame);
    let owner = world
        .get::<super::super::browse_refresh::RefreshOwner>(viewport)
        .map(|owner| owner.0);
    if changed {
        crate::ui::catalog_refresh::reset_scroll_viewport(world, viewport);
        if let Some(owner) = owner {
            super::super::browse_refresh::selection_changed(world, owner);
        }
    }
    let focus = crate::ui::widget::section_tabs::indexed_tab_focus(world, bar, index);
    if index == LIVE_TAB {
        world.entity_mut(frame).remove::<UiLibList>();
        let (section, new) =
            crate::ui::widget::section_tabs::show_retained_section(world, viewport, super::LibrarySection::Live, focus);
        if new {
            super::super::resources::mount_live(world, section);
        } else {
            super::super::resources::sync_live_location(world, section, changed);
        }
    } else if index < SHARED_TAB {
        world.entity_mut(frame).insert(UiLibList);
        let key = super::LibrarySection::saved(index == super::FAVORITES_TAB);
        let (section, _) = crate::ui::widget::section_tabs::show_retained_section(world, viewport, key, focus);
        super::library_rows(world, section, index);
        if let Some(owner) = owner {
            super::super::browse_refresh::request_local(world, owner);
        }
    } else {
        world.entity_mut(frame).remove::<UiLibList>();
        let endpoint = super::peer_view(super::active_view(world)).map(str::to_owned);
        // Only the selected device needs a view. Returning to the directory
        // keeps its rows and releases the old device's controls.
        crate::ui::widget::section_tabs::prune_retained_sections(
            world,
            viewport,
            |key| !matches!(key, super::LibrarySection::Remote(id) if Some(id) != endpoint.as_ref()),
            focus,
        );
        if let Some(endpoint) = endpoint {
            let data = world.resource::<RemoteLibraryTabData>();
            let catalog = data
                .tabs
                .iter()
                .find(|(id, _, _)| id == &endpoint && !data.confirmed_empty.contains(id))
                .map(|(_, name, libraries)| (name.clone(), libraries.clone()));
            let notice = if data.offline.contains(&endpoint) {
                Some(RemoteLibraryNotice::Offline)
            } else if data.read_failed.contains(&endpoint) {
                Some(RemoteLibraryNotice::Failed)
            } else {
                None
            };
            render_remote_libraries(world, viewport, focus, &endpoint, catalog, notice);
            if changed && let Some(owner) = owner {
                super::super::browse_refresh::request_remote(world, owner);
            }
        }
    }
    refresh_scan_buttons(world);
}

#[derive(Component, Clone, Copy, PartialEq, Eq)]
enum RemoteLibraryNotice {
    Offline,
    Failed,
}

fn render_remote_libraries(
    world: &mut World,
    viewport: Entity,
    focus: Entity,
    endpoint: &str,
    catalog: Option<(String, Vec<Library>)>,
    notice: Option<RemoteLibraryNotice>,
) {
    let (section, new) = crate::ui::widget::section_tabs::show_retained_section(
        world,
        viewport,
        super::LibrarySection::Remote(endpoint.to_owned()),
        focus,
    );
    if new {
        world.get_mut::<Node>(section).expect("device section node").row_gap = px(24);
    }
    super::super::resources::render_shared_radio(world, section, endpoint.parse().ok());
    let Some((name, libraries)) = catalog else {
        if let Some(container) = world.get::<Children>(section).and_then(|children| {
            children
                .iter()
                .find(|&child| world.get::<super::LibraryRows>(child).is_some())
        }) {
            ui_widget::focus::leave_subtree(world, container, focus);
            world.despawn(container);
        }
        return;
    };
    let rows = super::library_rows(world, section, SHARED_TAB);
    // Libraries are read first in the device page's normal reading order.
    if let Some(container) = world.get::<ChildOf>(rows).map(ChildOf::parent)
        && world
            .get::<Children>(section)
            .is_some_and(|children| children[0] != container)
    {
        world.entity_mut(section).insert_children(0, &[container]);
    }
    sync_remote_library_notice(world, rows, viewport, notice.filter(|_| !libraries.is_empty()));
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    if libraries.is_empty() {
        let owner = world
            .get::<super::super::browse_refresh::RefreshOwner>(viewport)
            .map(|owner| owner.0);
        let unread = owner.is_some();
        let mut args = FluentArgs::new();
        args.set("name", name);
        let caption = i18n.t_args("library-remote-empty", &args);
        if world.get::<super::LocalLibraryEmpty>(rows).is_some() {
            let label = world
                .get::<Children>(rows)
                .and_then(|children| children.first())
                .and_then(|empty| world.get::<Children>(*empty))
                .and_then(|children| children.iter().find(|child| world.get::<Text>(*child).is_some()));
            if let Some(label) = label {
                super::super::browse_refresh::patch_remote_empty_caption(world, label, caption);
            }
        } else {
            world
                .entity_mut(rows)
                .despawn_children()
                .insert(super::LocalLibraryEmpty);
            super::shared_status::spawn_panel(
                world,
                rows,
                super::super::browse_refresh::remote_empty_caption(
                    super::super::browse_refresh::BrowseKind::Library,
                    endpoint.to_owned(),
                    caption,
                    &i18n,
                    unread,
                ),
                owner.map(|owner| (owner, i18n.t("catalog-detail-retry"))),
            );
        }
        return;
    }
    let icons = world.resource::<ResSvgIcons>().icons.clone();
    let mut children_query = world.query::<&Children>();
    super::sync_library_cards(world, rows, &libraries, |world, library, existing| {
        if let Some(card) = existing {
            let changed = world
                .get::<UiLibraryItem>(card)
                .is_none_or(|item| item.meta != library.meta)
                || world
                    .get::<crate::ui::widget::lib_item::RemoteLibraryStats>(card)
                    .is_none_or(|stats| stats.0 != library.stats);
            if changed {
                world
                    .entity_mut(card)
                    .insert(crate::ui::widget::lib_item::RemoteLibraryStats(library.stats.clone()));
                world.entity_mut(card).insert(UiLibraryItem {
                    meta: library.meta.clone(),
                    endpoint_id: Some(endpoint.to_owned()),
                });
                let children: Vec<_> = children_query.query(world).iter_descendants(card).collect();
                for child in children {
                    let value = if world.get::<RemoteLibraryName>(child).is_some() {
                        Some(crate::ui::display_name::library_display_name(&i18n, library))
                    } else if world.get::<RemoteLibraryCounts>(child).is_some() {
                        Some(remote_library_counts(library, &i18n))
                    } else {
                        None
                    };
                    if let Some(value) = value
                        && let Some(mut text) = world.get_mut::<Text>(child)
                        && text.0 != value
                    {
                        text.0 = value;
                    }
                }
            }
            card
        } else {
            world
                .spawn((
                    ChildOf(rows),
                    remote_library_card(library, endpoint, icons.clone(), &i18n),
                ))
                .id()
        }
    });
}

fn sync_remote_library_notice(world: &mut World, rows: Entity, viewport: Entity, notice: Option<RemoteLibraryNotice>) {
    let container = world.get::<ChildOf>(rows).expect("library rows container").parent();
    let previous = world.get::<Children>(container).and_then(|children| {
        children.iter().find_map(|child| {
            world
                .get::<RemoteLibraryNotice>(child)
                .copied()
                .map(|value| (child, value))
        })
    });
    if previous.map(|(_, value)| value) == notice {
        return;
    }
    if let Some((previous, _)) = previous {
        ui_widget::focus::leave_subtree(world, previous, rows);
        world.despawn(previous);
    }
    let Some(notice) = notice else { return };
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let (caption, retry, status) = match notice {
        RemoteLibraryNotice::Offline => (
            i18n.t("library-device-offline"),
            None,
            super::shared_status::ReadStatus::Empty,
        ),
        RemoteLibraryNotice::Failed => (
            i18n.t("library-shared-read-failed"),
            world
                .get::<super::super::browse_refresh::RefreshOwner>(viewport)
                .map(|owner| (owner.0, i18n.t("catalog-detail-retry"))),
            super::shared_status::ReadStatus::Failed,
        ),
    };
    let panel = super::shared_status::spawn_panel(world, container, Text::new(caption), retry);
    world.entity_mut(panel).insert(notice);
    world.entity_mut(container).insert_children(1, &[panel]);
    super::shared_status::update_controls(world, panel, status);
}

/// 远程库卡片（点击进入详情页）
pub(crate) fn remote_library_card(
    lib: &Library,
    endpoint_id: &str,
    icons: crate::plugin::svg_icon::SvgIconsArc,
    i18n: &crate::i18n::I18n,
) -> impl Bundle + use<> {
    use crate::ui::widget::lib_item::{catalog_library_copy, catalog_library_details_label, catalog_library_row};
    use ui_widget::design_system::{self as ds, ButtonKind};

    let name = crate::ui::display_name::library_display_name(i18n, lib);
    let action_label = catalog_library_details_label(i18n, &name);
    let title = (
        RemoteLibraryName,
        Text::new(name),
        TextLayout::no_wrap(),
        Node::default(),
        ClassList::new("ordinary-library-name"),
        Pickable::IGNORE,
    );
    let summary = (
        RemoteLibraryCounts,
        ClassList::new("ordinary-library-caption"),
        Node::default(),
        Text::new(remote_library_counts(lib, i18n)),
        TextLayout::no_wrap(),
        Pickable::IGNORE,
    );
    (
        crate::ui::widget::lib_item::RemoteLibraryStats(lib.stats.clone()),
        crate::ui::widget::catalog_update_dialog::remote_library_actions(endpoint_id.into(), lib.meta.id.clone()),
        catalog_library_row(
            "remote_library_card",
            lib.meta.clone(),
            Some(endpoint_id.into()),
            icons.library_big(),
            catalog_library_copy(title, summary),
            (
                Name::new("remote_library_details"),
                Node::default(),
                ds::icon_button_root(action_label, ButtonKind::Ghost),
                children![ds::button_icon(icons.more())],
                observe(crate::ui::widget::catalog_update_dialog::open_remote_library_actions),
            ),
        ),
    )
}

#[derive(Component)]
struct RemoveLibrarySubmit {
    library_id: String,
    submitted: bool,
}

fn submit_remove_library_dialog(
    ev: On<Activate>,
    mut submits: Query<&mut RemoveLibrarySubmit>,
    mut commands: Commands,
) {
    let Ok(mut submit) = submits.get_mut(ev.entity) else {
        return;
    };
    if submit.submitted {
        return;
    }
    submit.submitted = true;
    commands.trigger(ConfirmDeleteLibrary {
        library_id: submit.library_id.clone(),
    });
    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
}

pub(super) fn on_open_local_library_actions_dialog(ev: On<OpenLocalLibraryActionsDialog>, mut commands: Commands) {
    crate::ui::widget::catalog_update_dialog::open_local_library_dialog(&mut commands, &ev);
}

pub(super) fn on_open_delete_library_dialog(
    ev: On<OpenDeleteLibraryDialog>,
    mut commands: Commands,
    popup_layers: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    stats: Res<RootLibraryStatsCache>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let title = i18n.t("library-delete-title");
    let cancel_label = i18n.t("cancel");
    let delete_label = i18n.t("library-remove-action");
    let mut args = FluentArgs::new();
    args.set("name", ev.library_name.clone());
    let confirm_key = if stats.0.get(&ev.library_id).is_some_and(|snapshot| snapshot.is_busy) {
        "library-delete-confirm-busy"
    } else {
        "library-delete-confirm"
    };
    let confirm_text = i18n.t_args(confirm_key, &args);
    let library_id = ev.library_id.clone();

    ui_widget::spawn_dialog_with_footer(
        &mut commands,
        popup_layer,
        title.as_str(),
        420.0,
        icons.icons.x(),
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn((
                Text::new(confirm_text.clone()),
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ));
        }),
        Some(SpawnWith(move |footer: &mut ChildSpawner| {
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (cancel_label).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ));

            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (delete_label).into(),
                    ui_widget::design_system::ButtonKind::Destructive,
                    None,
                ),
                (
                    RemoveLibrarySubmit {
                        library_id: library_id.clone(),
                        submitted: false,
                    },
                    observe(submit_remove_library_dialog),
                ),
            ));
        })),
    );
}

pub(super) fn on_confirm_delete_library(_ev: On<ConfirmDeleteLibrary>, mut commands: Commands) {
    let invoke = remove_library_invoke(_ev.library_id.clone());
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let outcome = ivk.remove_library(invoke).await?;
        if let Some(i18n_key) = remove_library_warning_key(outcome) {
            let mut cq = CommandQueue::default();
            cq.push(move |world: &mut World| {
                world.commands().trigger(WarningEvent {
                    i18n_key: i18n_key.to_string(),
                    args: HashMap::new(),
                });
            });
            return Ok(cq);
        }
        let mut cq = CommandQueue::default();
        // The committed removal must not wait for a fallible all-root stats read.
        // Use the same retained-list refresh as the backend scope notification.
        cq.push(refresh_catalog_library_roots);
        Ok(cq)
    }));
}

fn remove_library_invoke(library_id: String) -> RemoveLibraryInvoke {
    RemoveLibraryInvoke { id: library_id }
}

fn remove_library_warning_key(outcome: RemoveLibraryReturn) -> Option<&'static str> {
    match outcome {
        RemoveLibraryReturn::Rejected(RemoveLibraryRejection::RootBusy) => Some("library-remove-root-busy"),
        RemoveLibraryReturn::Removed | RemoveLibraryReturn::Rejected(RemoveLibraryRejection::NotFound) => None,
    }
}

#[cfg(test)]
mod remove_library_outcome_tests {
    use bevy::asset::{AssetApp, AssetPlugin};
    use bevy::ui_widgets::{Button, RadioButton};
    use bevy_resvg::prelude::SvgAsset;
    use lianyin_share::structs::library::{LibraryMeta, LibraryPrivate};
    use ui_widget::{DialogBody, DialogFooter, TapActivate};

    use super::*;
    use crate::plugin::svg_icon::Icons;
    use crate::ui::widget::lib_item::WidgetLibItem;

    #[derive(Resource, Default)]
    struct CapturedRemoveLibraryConfirms(Vec<ConfirmDeleteLibrary>);

    #[derive(Resource, Default)]
    struct CapturedAsyncTasks(Vec<AsyncTask>);

    #[derive(Resource, Default)]
    struct CapturedLocalLibraryActions(Vec<OpenLocalLibraryActionsDialog>);

    #[derive(Resource, Default)]
    struct CapturedDeleteDialogs(Vec<OpenDeleteLibraryDialog>);

    fn capture_remove_library_confirm(
        event: On<ConfirmDeleteLibrary>,
        mut confirms: ResMut<CapturedRemoveLibraryConfirms>,
    ) {
        confirms.0.push(event.event().clone());
    }

    fn capture_async_task(mut event: On<AsyncTask>, mut tasks: ResMut<CapturedAsyncTasks>) {
        tasks.0.push(AsyncTask(event.0.take()));
    }

    fn capture_local_library_actions(
        event: On<OpenLocalLibraryActionsDialog>,
        mut actions: ResMut<CapturedLocalLibraryActions>,
    ) {
        actions.0.push(event.event().clone());
    }

    fn capture_delete_dialog(event: On<OpenDeleteLibraryDialog>, mut dialogs: ResMut<CapturedDeleteDialogs>) {
        dialogs.0.push(event.event().clone());
    }

    fn remove_library_dialog_test_app(locale: &str) -> App {
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            AssetPlugin::default(),
            ui_widget::DialogPlugin,
            crate::ui::widget::catalog_update_dialog::CatalogUpdateDialogPlugin,
        ))
        .init_asset::<SvgAsset>()
        .insert_resource(crate::i18n::build_i18n(locale))
        .init_resource::<CapturedRemoveLibraryConfirms>()
        .init_resource::<CapturedAsyncTasks>()
        .init_resource::<CapturedLocalLibraryActions>()
        .init_resource::<CapturedDeleteDialogs>()
        .init_resource::<RootLibraryStatsCache>()
        .add_observer(capture_remove_library_confirm)
        .add_observer(capture_async_task)
        .add_observer(capture_local_library_actions)
        .add_observer(capture_delete_dialog)
        .add_observer(on_confirm_delete_library)
        .add_observer(on_open_local_library_actions_dialog)
        .add_observer(on_open_delete_library_dialog);
        let asset_server = app.world().resource::<AssetServer>().clone();
        app.insert_resource(ResSvgIcons {
            icons: Icons::new(asset_server),
        });
        app.world_mut().spawn(PopupLayer);
        app
    }

    fn open_remove_library_dialog(app: &mut App) {
        app.world_mut().trigger(OpenDeleteLibraryDialog {
            library_id: "root-library".to_string(),
            library_name: "Test Library".to_string(),
        });
        app.update();
    }

    fn is_descendant_of(world: &World, mut entity: Entity, ancestor: Entity) -> bool {
        while let Some(parent) = world.get::<ChildOf>(entity).map(ChildOf::parent) {
            if parent == ancestor {
                return true;
            }
            entity = parent;
        }
        false
    }

    #[tokio::test]
    async fn remove_library_dialog_submits_only_id_once_and_reopens() {
        let mut app = remove_library_dialog_test_app("en");
        open_remove_library_dialog(&mut app);
        let submit = app
            .world_mut()
            .query_filtered::<Entity, With<RemoveLibrarySubmit>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(Activate { entity: submit });
        app.world_mut().trigger(Activate { entity: submit });
        app.update();
        assert_eq!(app.world().resource::<CapturedRemoveLibraryConfirms>().0.len(), 1);
        let mut tasks = app.world_mut().resource_mut::<CapturedAsyncTasks>();
        assert_eq!(tasks.0.len(), 1);
        let mut task = tasks.0.pop().unwrap();
        drop(tasks);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let backend = tokio::spawn(async move {
            use lianyin_share::structs::invoke::Ivk;
            let Some(Ivk::RemoveLibrary(reply, params)) = rx.recv().await else {
                panic!("remove Invoke")
            };
            assert_eq!(
                params,
                RemoveLibraryInvoke {
                    id: "root-library".into()
                }
            );
            reply.send(Ok(RemoveLibraryReturn::Removed)).unwrap();
            assert!(
                rx.recv().await.is_none(),
                "remove receipt must not depend on secondary reads"
            );
        });
        let mut cq = task.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap();
        backend.await.unwrap();
        cq.apply(app.world_mut());
        app.world_mut().flush();
        open_remove_library_dialog(&mut app);
        let submit = app
            .world_mut()
            .query_filtered::<Entity, With<RemoveLibrarySubmit>>()
            .single(app.world())
            .unwrap();
        assert!(!app.world().get::<RemoveLibrarySubmit>(submit).unwrap().submitted);
    }

    #[test]
    fn remove_library_dialog_cancel_activation_emits_no_confirm_or_invoke() {
        let mut app = remove_library_dialog_test_app("en");
        open_remove_library_dialog(&mut app);

        let footer = app
            .world_mut()
            .query_filtered::<Entity, With<DialogFooter>>()
            .single(app.world())
            .expect("production dialog must contain one footer");
        let footer_children = app.world().get::<Children>(footer).expect("footer children");
        assert_eq!(footer_children.len(), 2);
        let cancel = footer_children[0];
        assert!(app.world().get::<Button>(cancel).is_some());

        app.world_mut().trigger(Activate { entity: cancel });
        app.update();

        assert!(app.world().resource::<CapturedRemoveLibraryConfirms>().0.is_empty());
        assert!(app.world().resource::<CapturedAsyncTasks>().0.is_empty());
    }

    #[tokio::test]
    async fn root_library_settings_projection_is_the_only_delete_dialog_entry() {
        let mut app = remove_library_dialog_test_app("en");
        app.add_plugins((
            bevy::scene::ScenePlugin,
            bevy::input_focus::InputFocusPlugin,
            ui_widget::design_system::OverlayPlugin,
        ));
        let widget = WidgetLibItem::for_test(app.world().resource::<ResSvgIcons>().icons.clone());
        let root = Library {
            meta: LibraryMeta {
                id: "root-entry".to_string(),
                name: "Root Entry".to_string(),
                ..Default::default()
            },
            private: LibraryPrivate {
                scrape_ready: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let root_entity = app
            .world_mut()
            .spawn(widget.new_local(root.clone(), "Internal", &crate::i18n::build_i18n("en"), None))
            .id();
        let buttons: Vec<Entity> = app
            .world_mut()
            .query_filtered::<Entity, With<Button>>()
            .iter(app.world())
            .collect();
        let root_settings: Vec<Entity> = buttons
            .iter()
            .copied()
            .filter(|entity| {
                is_descendant_of(app.world(), *entity, root_entity)
                    && app
                        .world()
                        .get::<Name>(*entity)
                        .is_some_and(|name| name.as_str() == "local_library_details")
            })
            .collect();
        assert_eq!(root_settings.len(), 1);
        assert!(
            app.world_mut()
                .query_filtered::<Entity, With<UiRootStats>>()
                .iter(app.world())
                .all(|entity| is_descendant_of(app.world(), entity, root_entity))
        );

        app.world_mut().trigger(TapActivate {
            entity: root_settings[0],
        });
        app.update();

        let actions = app.world().resource::<CapturedLocalLibraryActions>();
        assert_eq!(actions.0.len(), 1);
        assert_eq!(actions.0[0].library_id, "root-entry");

        let mut read = app.world_mut().resource_mut::<CapturedAsyncTasks>().0.pop().unwrap();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let Some(lianyin_share::structs::invoke::Ivk::GetLibrary(reply, _)) = rx.recv().await else {
                panic!("dialog reads current root")
            };
            reply.send(Ok(vec![root])).unwrap();
            assert!(rx.recv().await.is_none(), "opening one root must not query all roots");
        });
        let mut queue = read.0.take().unwrap()(crate::invoke_sender::InvokeSender { ivk_tx })
            .await
            .unwrap();
        responder.await.unwrap();
        queue.apply(app.world_mut());
        app.update();
        let actions_body = app
            .world_mut()
            .query::<(Entity, &Name)>()
            .iter(app.world())
            .find_map(|(entity, name)| (name.as_str() == "catalog_library_footer").then_some(entity))
            .expect("root settings activation must open one actions dialog");
        let delete_entry = app
            .world_mut()
            .query_filtered::<Entity, With<Button>>()
            .iter(app.world())
            .find(|entity| {
                is_descendant_of(app.world(), *entity, actions_body)
                    && app.world().get::<Children>(*entity).is_some_and(|children| {
                        children.iter().any(|child| {
                            app.world()
                                .get::<Text>(child)
                                .is_some_and(|text| text.as_str() == "Remove library…")
                        })
                    })
            })
            .expect("root settings must retain a reachable remove action");
        app.world_mut().trigger(TapActivate { entity: delete_entry });
        app.update();

        let delete_dialogs = app.world().resource::<CapturedDeleteDialogs>();
        assert_eq!(delete_dialogs.0.len(), 1);
        assert_eq!(delete_dialogs.0[0].library_id, "root-entry");
    }

    #[test]
    fn remove_library_dialog_contains_no_statistics_or_child_entry() {
        let mut app = remove_library_dialog_test_app("en");
        app.world_mut().resource_mut::<RootLibraryStatsCache>().0.insert(
            "another-root".into(),
            RootLibraryStatsView {
                root_library_id: "another-root".into(),
                is_busy: true,
                ..default()
            },
        );
        open_remove_library_dialog(&mut app);

        let body = app
            .world_mut()
            .query_filtered::<Entity, With<DialogBody>>()
            .single(app.world())
            .expect("production dialog must contain one body");
        let footer = app
            .world_mut()
            .query_filtered::<Entity, With<DialogFooter>>()
            .single(app.world())
            .expect("production dialog must contain one footer");
        let body_children = app.world().get::<Children>(body).expect("dialog body children");
        let footer_children = app.world().get::<Children>(footer).expect("dialog footer children");
        assert_eq!(body_children.len(), 1, "one concise confirmation only");
        assert_eq!(footer_children.len(), 2, "cancel and destructive submit only");
        assert_eq!(
            app.world().get::<Text>(body_children[0]).unwrap().as_str(),
            "Remove the library \"Test Library\"? Original files, favorites, collections and queues will be kept."
        );
        assert!(
            footer_children
                .iter()
                .all(|entity| app.world().get::<Button>(entity).is_some())
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<RadioButton>>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<RemoveLibrarySubmit>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<UiRootStats>>()
                .iter(app.world())
                .count(),
            0
        );
        assert_eq!(
            app.world_mut()
                .query::<&Name>()
                .iter(app.world())
                .filter(|name| name.as_str() == "catalog_library_options")
                .count(),
            0
        );
        let dialog = app
            .world_mut()
            .query_filtered::<Entity, With<ui_widget::DialogOverlay>>()
            .single(app.world())
            .expect("the library owns one open dialog");
        app.world_mut()
            .trigger(ui_widget::RequestDialogClose { entity: dialog });
        app.update();
        app.world_mut().resource_mut::<RootLibraryStatsCache>().0.insert(
            "root-library".into(),
            RootLibraryStatsView {
                root_library_id: "root-library".into(),
                is_busy: true,
                ..default()
            },
        );
        open_remove_library_dialog(&mut app);
        let body = app
            .world_mut()
            .query_filtered::<Entity, With<DialogBody>>()
            .single(app.world())
            .unwrap();
        let child = app.world().get::<Children>(body).unwrap()[0];
        assert_eq!(
            app.world().get::<Text>(child).unwrap().as_str(),
            "Remove the library \"Test Library\"? Its scan or update will end. Original files, favorites, collections and queues will be kept."
        );
        assert!(
            app.world().resource::<CapturedAsyncTasks>().0.is_empty(),
            "confirmation copy must use the cached target without querying"
        );
    }

    #[test]
    fn remove_library_outcome_maps_root_busy_without_error_text() {
        assert_eq!(
            remove_library_warning_key(RemoveLibraryReturn::Rejected(RemoveLibraryRejection::RootBusy)),
            Some("library-remove-root-busy")
        );
        assert_eq!(remove_library_warning_key(RemoveLibraryReturn::Removed), None);
        assert_eq!(
            remove_library_warning_key(RemoveLibraryReturn::Rejected(RemoveLibraryRejection::NotFound)),
            None
        );
    }

    #[test]
    fn remove_library_outcome_locales_explain_root_busy_completion_condition() {
        let zh = crate::i18n::build_i18n("zh-CN");
        let en = crate::i18n::build_i18n("en");

        assert_eq!(
            zh.t("library-remove-root-busy"),
            "音乐库正在扫描或刮削，请在扫描或刮削完成后重试"
        );
        assert_eq!(
            en.t("library-remove-root-busy"),
            "The library is being scanned or scraped. Try again after it finishes."
        );
    }
}

/// 刮削就绪状态变化 → 刷新本地库列表与扫描进度
pub(super) fn on_lib_scrape_ready_changed(
    ev: On<LibScrapeReadyChanged>,
    mut commands: Commands,
    cache: Res<RootLibraryStatsCache>,
    mut version: ResMut<super::LocalLibraryWriteVersion>,
) {
    let libs = ev.0.clone();
    debug!(count = libs.len(), "Refreshing library list after scrape_ready change");
    version.0 = version.0.saturating_add(1);
    let mut cq = if cache.0.is_empty() {
        return commands.trigger(super::init_library_ui_task(None, version.0));
    } else {
        libs_command(CommandQueue::default(), libs)
    };
    cq.push(refresh_scan_buttons);
    commands.append(&mut cq);
}

pub(crate) fn on_library_scrape_stats_progress(
    ev: On<LibraryScrapeStatsProgressEvent>,
    mut commands: Commands,
    mut stats: ParamSet<(Query<EntityMut, RootMarkers>, ResMut<RootLibraryStatsCache>)>,
) {
    let snapshot = &ev.0.snapshot;
    project_one(&mut stats.p0(), snapshot);
    upsert_root_stats(&mut stats.p1(), snapshot.clone());
    commands.queue(refresh_scan_buttons);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn remote_update(ids: &[&str]) -> RemoteSharedLibrariesChanged {
        RemoteSharedLibrariesChanged(
            ids.iter()
                .map(|id| lianyin_share::structs::emit::RemoteEndpointContent {
                    endpoint_id: (*id).to_string(),
                    display_name: format!("Source {id}"),
                    items: vec![Library {
                        meta: lianyin_share::structs::library::LibraryMeta {
                            id: format!("library-{id}"),
                            name: format!("Library {id}"),
                            ..default()
                        },
                        ..default()
                    }],
                })
                .collect(),
        )
    }

    fn library_tabs_app() -> (App, Entity) {
        use crate::router_setup::*;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, TestNavigationPlugin, super::super::LibraryPlugin))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .init_resource::<Assets<Image>>()
            .init_resource::<crate::plugin::ui_redraw_burst::UiRedrawBurst>()
            .insert_resource(crate::ui::viewport::ViewportSize::Medium)
            .insert_resource(crate::i18n::build_i18n("en"))
            .insert_resource(ui_widget::UiTheme::from_id(ui_widget::ThemeId::LightFlat))
            .add_plugins(ui_widget::TabBarPlugin);
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(crate::ui::widget::lib_item::WidgetLibItem::for_test(icons.clone()));
        app.insert_resource(ResSvgIcons { icons });
        register_page_fixture(&mut app, R_LIBRARY, super::super::build);
        push_page_fixture(app.world_mut(), R_LIBRARY, PageArgs::new());
        test_support::settle_navigation(&mut app);
        let owner = app
            .world_mut()
            .query_filtered::<Entity, With<super::super::LibraryTabBar>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(remote_update(&["a", "b"]));
        app.update();
        (app, owner)
    }

    fn select_library_view(app: &mut App, view: &str) {
        use crate::router_setup::*;
        let location = page_location(R_LIBRARY, PageArgs::from([("view", view)]));
        with_page_navigation(app.world_mut(), |nav| nav.replace(location));
        test_support::settle_navigation(app);
    }

    fn tab_bar_child(app: &App, owner: Entity) -> Entity {
        app.world()
            .get::<Children>(owner)
            .expect("tab owner children")
            .iter()
            .find(|child| app.world().get::<ui_widget::TabBar>(*child).is_some())
            .expect("library tab bar")
    }

    fn tab_buttons(app: &App, bar: Entity) -> Vec<Entity> {
        app.world()
            .get::<Children>(bar)
            .unwrap()
            .iter()
            .filter(|child| app.world().get::<ui_widget::TabButton>(*child).is_some())
            .collect()
    }

    #[test]
    fn source_switch_cancels_active_wheel_motion() {
        // T2: real TabBar activation and source renderer retain the viewport.
        // Native geometry is supplied here so a short-content clamp cannot mask a stale target.
        let (mut app, _) = library_tabs_app();
        app.add_plugins(ui_widget::ScrollPlugin)
            .init_resource::<bevy::picking::hover::HoverMap>()
            .add_message::<bevy::input::touch::TouchInput>()
            .insert_resource(bevy::time::TimeUpdateStrategy::ManualDuration(
                std::time::Duration::from_millis(16),
            ));
        for (_, _, libraries) in &mut app.world_mut().resource_mut::<RemoteLibraryTabData>().tabs {
            let template = libraries[0].clone();
            *libraries = (0..30)
                .map(|i| {
                    let mut library = template.clone();
                    library.meta.id = format!("{}-{i}", template.meta.id);
                    library
                })
                .collect();
        }
        select_library_view(&mut app, "a");
        let frame = app
            .world_mut()
            .query_filtered::<Entity, With<LibraryTabContent>>()
            .single(app.world())
            .unwrap();
        let viewport = super::super::ensure_viewport(app.world_mut(), frame);
        app.world_mut().entity_mut(viewport).insert((
            ScrollPosition(Vec2::new(0., 1000.)),
            ComputedNode {
                size: Vec2::splat(100.),
                content_size: Vec2::new(100., 4000.),
                inverse_scale_factor: 1.,
                ..default()
            },
        ));
        app.world_mut().trigger(ui_widget::Scroll {
            entity: viewport,
            delta: Vec2::new(0., 120.),
            original_delta: Vec2::new(0., 120.),
            source: ui_widget::ScrollSource::Wheel,
            unit: bevy::input::mouse::MouseScrollUnit::Line,
        });
        app.update();
        let moving = app.world().get::<ScrollPosition>(viewport).unwrap().y;
        assert!(moving > 1000. && moving < 1120.);
        select_library_view(&mut app, "b");
        assert_eq!(super::super::ensure_viewport(app.world_mut(), frame), viewport);
        let b = crate::ui::widget::section_tabs::find_retained_section(
            app.world(),
            viewport,
            &super::super::LibrarySection::Remote("b".into()),
        )
        .unwrap();
        assert_eq!(app.world().get::<Node>(b).unwrap().display, Display::Flex);
        for _ in 0..60 {
            app.update();
        }
        assert_eq!(app.world().get::<ScrollPosition>(viewport).unwrap().y, 0.);
    }

    #[test]
    fn saved_library_tabs_separate_favorites_and_keep_selection_during_source_refresh() {
        use lianyin_share::structs::sharing::{ContentSource, SharedContentMode};

        fn ids(app: &mut App) -> Vec<String> {
            let mut ids: Vec<_> = app
                .world_mut()
                .query::<(Entity, &UiLibraryItem)>()
                .iter(app.world())
                .filter(|(entity, _)| ui_widget::focus::is_displayed(app.world(), *entity))
                .map(|(_, item)| item.meta.id.clone())
                .collect();
            ids.sort();
            ids
        }

        // T2: actual tab activation and production root-reply rendering; the
        // query reply is synthetic, no backend or stored user libraries are read.
        let (mut app, owner) = library_tabs_app();
        let native = Library {
            meta: lianyin_share::structs::library::LibraryMeta {
                id: "native".into(),
                name: "Native".into(),
                ..default()
            },
            ..default()
        };
        let mut copy = native.clone();
        copy.meta.id = "independent-copy".into();
        copy.private.source = Some(ContentSource {
            origin_endpoint_id: "peer".into(),
            origin_id: "original".into(),
            mode: SharedContentMode::Cloned,
            ..default()
        });
        let mut favorite = copy.clone();
        favorite.meta.id = "favorite".into();
        favorite.private.source.as_mut().unwrap().mode = SharedContentMode::Favorited;
        let roots = vec![native.clone(), copy.clone(), favorite.clone()];
        libs_command(CommandQueue::default(), roots.clone()).apply(app.world_mut());
        assert_eq!(ids(&mut app), ["independent-copy", "native"]);

        let bar = tab_bar_child(&app, owner);
        let favorites = tab_buttons(&app, bar)[super::super::FAVORITES_TAB];
        app.world_mut().trigger(ui_widget::TapActivate { entity: favorites });
        crate::router_setup::test_support::settle_navigation(&mut app);
        libs_command(CommandQueue::default(), roots).apply(app.world_mut());
        assert_eq!(ids(&mut app), ["favorite"]);
        app.world_mut().trigger(remote_update(&["b", "a"]));
        app.update();
        assert_eq!(
            app.world().resource::<ActiveLibraryTab>().index,
            super::super::FAVORITES_TAB
        );
        assert_eq!(ids(&mut app), ["favorite"]);

        libs_command(CommandQueue::default(), vec![native.clone(), copy.clone()]).apply(app.world_mut());
        assert!(ids(&mut app).is_empty());
        assert!(
            app.world_mut()
                .query::<&Text>()
                .iter(app.world())
                .any(|text| text.0 == "No subscriptions yet")
        );
        let bar = tab_bar_child(&app, owner);
        let local = tab_buttons(&app, bar)[0];
        app.world_mut().trigger(ui_widget::TapActivate { entity: local });
        crate::router_setup::test_support::settle_navigation(&mut app);
        libs_command(CommandQueue::default(), vec![native, copy]).apply(app.world_mut());
        assert_eq!(ids(&mut app), ["independent-copy", "native"]);
    }

    #[test]
    fn remote_library_refresh_preserves_fixed_entry_and_selected_device() {
        use crate::router_setup::*;
        let (mut app, owner) = library_tabs_app();
        let bar = tab_bar_child(&app, owner);
        let shared = tab_buttons(&app, bar)[SHARED_TAB];
        app.world_mut().trigger(ui_widget::TapActivate { entity: shared });
        test_support::settle_navigation(&mut app);
        assert_eq!(super::super::active_view(app.world()), Some("shared"));
        select_library_view(&mut app, "a");
        let mut items = app.world_mut().query::<(Entity, &UiLibraryItem)>();
        let original = items.single(app.world()).unwrap().0;
        let mut changed = remote_update(&["b", "a"]);
        changed.0[1].display_name = "Renamed A".into();
        changed.0[1].items[0].meta.name = "Updated library".into();
        app.world_mut().trigger(changed);
        app.update();
        assert_eq!(tab_buttons(&app, bar)[SHARED_TAB], shared);
        assert_eq!(super::super::active_view(app.world()), Some("a"));
        let (entity, card) = items.single(app.world()).unwrap();
        assert_eq!(entity, original);
        assert_eq!(card.endpoint_id.as_deref(), Some("a"));
        assert_eq!(card.meta.name, "Updated library");

        app.world_mut().trigger(remote_update(&["b"]));
        app.update();
        assert_eq!(super::super::active_view(app.world()), Some("a"));
        assert!(items.iter(app.world()).next().is_none());
    }
}

/// Catalog admission joins the retained page's ordinary-read sequence.
pub(super) fn on_catalog_library_changed(
    event: On<crate::ui::ui_event::FavoritedContentChanged>,
    mut commands: Commands,
) {
    if event.0.content_type == lianyin_share::structs::sharing::SharedContentType::Library {
        commands.queue(refresh_catalog_library_roots);
    }
}

pub(super) fn on_catalog_scope_changed(_event: On<crate::ui::ui_event::CatalogScopeChanged>, mut commands: Commands) {
    commands.queue(refresh_catalog_library_roots);
}

fn refresh_catalog_library_roots(world: &mut World) {
    super::invalidate_local_library_reads(world);
    let owners: Vec<_> = world
        .query::<(Entity, &super::super::browse_refresh::BrowseRefresh)>()
        .iter(world)
        .filter_map(|(owner, state)| (state.kind == super::super::browse_refresh::BrowseKind::Library).then_some(owner))
        .collect();
    for owner in owners {
        super::super::browse_refresh::request_local(world, owner);
    }
}
