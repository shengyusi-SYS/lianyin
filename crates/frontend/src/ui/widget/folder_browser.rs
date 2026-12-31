//! 自适应任务弹窗中的路径浏览器。
//!
//! 跨平台路径浏览器，用于选择文件夹或文件路径。
//! 使用后端 `ListDirectory` / `GetStorageRoots` 接口获取文件系统数据。
//! 条目列表使用池化虚拟列表（`pooled_list`）实现高性能滚动。
//!
//! 选择会话负责目录读取、导航和提交，呈现复用普通弹窗及池化条目。

use bevy::{
    ecs::world::CommandQueue,
    input_focus::{FocusCause, InputFocus},
    prelude::*,
    ui::{Checked, InteractionDisabled},
    ui_widgets::observe,
    window::RequestRedraw,
};
use bevy_flair::prelude::ClassList;
use bevy_resvg::prelude::UiSvg;
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    filesystem::{BrowserFilter, BrowserSelectionMode, FsEntry, StorageRoot, StorageRootKind},
    invoke::{InvokeSenderTrait, ListDirectoryInvoke, ListDirectoryReturn},
};

use super::external_library_dialog::{SourceChooserOpener, SourceFocus, resume};
use crate::plugin::{
    AsyncTask, DeferredTask,
    svg_icon::ResSvgIcons,
    ui_redraw_burst::{UiRedrawBurst, request_ui_redraw_burst_now},
};

use ui_widget::{
    NeedRebind, PooledListBundle, PooledListItem, TapActivate,
    design_system::{self as ds, ButtonKind},
};

mod presentation;

// ── Constants ───────────────────────────────────────────────────────────────

/// 每个目录条目的固定高度（px）
const ITEM_HEIGHT: f32 = 48.0;
/// 条目间距
const ITEM_GAP: f32 = 4.0;

// ── Components ──────────────────────────────────────────────────────────────

/// 路径浏览器遮罩层标记
#[derive(Component)]
pub struct FolderBrowserOverlay;

/// 浏览器主面板标记（用于阻止点击穿透）
#[derive(Component)]
struct BrowserPanel;

/// 路径文本标记
#[derive(Component)]
struct PathText;

#[derive(Component)]
struct ParentDirectoryButton(Entity);

#[derive(Component, Clone, Copy)]
struct FolderSource(crate::ui::view::content_actions::RequestAddLibrary);

/// 条目列表外层容器标记
#[derive(Component)]
#[require(Node)]
struct EntryListContainer;

#[derive(Component)]
struct ExternalBrowserReadError;

/// Footer 确认按钮标记
#[derive(Component)]
struct ConfirmSelectionButton;

/// Footer 当前选中文件摘要
#[derive(Component)]
struct SelectedFileSummaryText;

/// 虚拟列表节点标记（与 `PooledList` 组件配合）
#[derive(Component)]
struct FolderBrowserPooledList;

#[derive(Component)]
struct RestoreFolderFocus(usize);

fn restore_folder_focus(
    mut commands: Commands,
    lists: Query<&RestoreFolderFocus>,
    rows: Query<(Entity, &ui_widget::PooledListOwner, &NeedRebind), With<FolderBrowserItem>>,
    mut focus: Option<ResMut<InputFocus>>,
) {
    for (entity, owner, bind) in &rows {
        if lists.get(owner.0).is_ok_and(|target| target.0 == bind.target_index) {
            if let Some(focus) = focus.as_deref_mut() {
                focus.set(entity, FocusCause::Auto);
            }
            commands.entity(owner.0).remove::<RestoreFolderFocus>();
        }
    }
}

/// 虚拟列表项标记
#[derive(Component)]
struct FolderBrowserItem;

#[derive(Component)]
struct FolderEntryParts {
    icon: Entity,
    label: Entity,
    tail: Entity,
    tail_icon: Entity,
}

/// 条目行数据标记（用于点击导航）
#[derive(Component, Clone)]
struct EntryRow {
    path: String,
    is_dir: bool,
}

/// 当前浏览状态
#[derive(Component, Clone)]
struct BrowserState {
    finished: bool,
    purpose: PathBrowserPurpose,
    session_id: u64,
    request_generation: u64,
    /// A requested directory change has not replaced the currently visible location yet.
    pending_navigation: bool,
    /// 当前目录路径，None 表示显示存储根
    current_path: Option<String>,
    current_path_is_library: bool,
    /// 父目录路径
    parent_path: Option<String>,
    /// 浏览模式
    mode: BrowserSelectionMode,
    /// 文件过滤器
    filter: Option<BrowserFilter>,
    /// 文件模式下当前选中的文件
    selected_path: Option<String>,
}

impl BrowserState {
    fn can_go_up(&self) -> bool {
        self.pending_navigation
            || (self.current_path.is_some()
                && (self.parent_path.is_some() || !matches!(self.purpose, PathBrowserPurpose::ExternalLibrary { .. })))
    }

    /// Only a location whose navigation has settled can supply a selection.
    fn selection_path(&self, mode: &BrowserSelectionMode) -> Option<&str> {
        if self.finished || self.pending_navigation || self.current_path_is_library {
            return None;
        }
        match mode {
            BrowserSelectionMode::Directory => self.current_path.as_deref(),
            BrowserSelectionMode::File => self.selected_path.as_deref(),
        }
    }
}

// ── Events ──────────────────────────────────────────────────────────────────

/// 打开路径浏览器
#[derive(Event, Clone)]
pub struct OpenPathBrowser {
    pub purpose: PathBrowserPurpose,
    pub mode: BrowserSelectionMode,
    pub filter: Option<BrowserFilter>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathBrowserPurpose {
    AudioResource {
        owner: Entity,
    },
    AddLibrary,
    ExternalLibrary {
        source_id: String,
        source_name: String,
        opener: Entity,
    },
    ImportCue {
        opener: Entity,
    },
    ImportMusiclist,
    ExportMusiclist {
        musiclist_id: String,
    },
    ExportLogs,
    MusiclistCover {
        preview: Entity,
    },
}

/// 关闭文件夹浏览器
#[derive(Event)]
pub struct CloseFolderBrowser;

/// 路径选择完成（携带选中的路径）
#[derive(Event)]
pub enum BrowserSelected {
    Directory { purpose: PathBrowserPurpose, path: String },
    File { purpose: PathBrowserPurpose, path: String },
}

/// 导航到指定目录（内部事件）
#[derive(Event)]
struct NavigateTo(String);

/// 返回上级目录（内部事件）
#[derive(Event)]
struct NavigateUp;

// ── Resource ────────────────────────────────────────────────────────────────

/// 当前目录条目数据源（供虚拟列表 rebind 读取）
#[derive(Resource, Default)]
struct FolderBrowserEntries {
    entries: Vec<FsEntry>,
}

#[derive(Resource, Default)]
struct BrowserSessionSequence(u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BrowserRequestToken {
    session_id: u64,
    generation: u64,
}

fn begin_browser_request(state: &mut BrowserState) -> BrowserRequestToken {
    state.request_generation = state.request_generation.wrapping_add(1).max(1);
    BrowserRequestToken {
        session_id: state.session_id,
        generation: state.request_generation,
    }
}

fn browser_request_is_current(world: &mut World, token: BrowserRequestToken) -> bool {
    let mut query = world.query_filtered::<&BrowserState, With<BrowserState>>();
    query.single(world).is_ok_and(|state| {
        !state.finished && state.session_id == token.session_id && state.request_generation == token.generation
    })
}

fn storage_roots_task(token: BrowserRequestToken) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        Ok(match ivk.get_storage_roots().await {
            Ok(roots) => build_roots_command(CommandQueue::default(), token, roots),
            Err(error) => browser_read_failure(token, error),
        })
    })
}

fn entry_selectable(mode: &BrowserSelectionMode, filter: Option<&BrowserFilter>, entry: &FsEntry) -> bool {
    if entry.is_dir {
        return true;
    }

    matches!(mode, BrowserSelectionMode::File) && filter.is_none_or(|filter| filter.allows_path(&entry.path))
}

fn directory_task(path: String, token: BrowserRequestToken, state: &BrowserState) -> AsyncTask {
    let purpose = state.purpose.clone();
    let mode = state.mode.clone();
    let filter = state.filter.clone();
    AsyncTask::spawn(async move |ivk| {
        let failed_path = path.clone();
        let result = if let PathBrowserPurpose::ExternalLibrary { source_id, .. } = purpose {
            ivk.browse_external_source(lianyin_share::structs::external_source::BrowseExternalSourceInvoke {
                source_id,
                path: (!path.is_empty()).then_some(path),
            })
            .await
            .map(|result| ListDirectoryReturn {
                library_membership: Some(result.bound_scope_ids.contains(&result.current_path)),
                current_path: result.current_path,
                parent_path: result.parent_path,
                entries: result
                    .entries
                    .into_iter()
                    .map(|entry| FsEntry {
                        name: entry.name,
                        path: entry.id,
                        is_dir: true,
                        size: 0,
                        modified: 0,
                    })
                    .collect(),
            })
        } else {
            ivk.list_directory(ListDirectoryInvoke {
                path,
                check_library_membership: purpose == PathBrowserPurpose::AddLibrary,
            })
            .await
        };
        Ok(match result {
            Ok(mut result) => {
                // Keep navigation and selection in the same order as the virtual list.
                // Filter once off the UI thread, before computing the scroll extent.
                result
                    .entries
                    .retain(|entry| entry_selectable(&mode, filter.as_ref(), entry));
                build_entries_command(CommandQueue::default(), result, token)
            }
            Err(error) => browser_read_failure_for_path(token, error, Some(failed_path)),
        })
    })
}

fn browser_read_failure(token: BrowserRequestToken, error: anyhow::Error) -> CommandQueue {
    browser_read_failure_for_path(token, error, None)
}

fn browser_read_failure_for_path(
    token: BrowserRequestToken,
    error: anyhow::Error,
    failed_path: Option<String>,
) -> CommandQueue {
    let mut commands = CommandQueue::default();
    commands.push(move |world: &mut World| {
        if !browser_request_is_current(world, token) {
            return;
        }
        let external = if let Ok(mut state) = world.query::<&mut BrowserState>().single_mut(world) {
            state.pending_navigation = false;
            matches!(state.purpose, PathBrowserPurpose::ExternalLibrary { .. })
        } else {
            false
        };
        error!(error = ?error, "Path browser request failed");
        if external {
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            let message = super::external_library_dialog::connection_error(
                &i18n,
                lianyin_share::structs::external_source::ExternalSourceKind::WebDav,
                &error,
            );
            let old = world
                .query_filtered::<Entity, With<ExternalBrowserReadError>>()
                .iter(world)
                .collect::<Vec<_>>();
            for entity in old {
                world.despawn(entity);
            }
            let Ok(list) = world.query_filtered::<Entity, With<EntryListContainer>>().single(world) else {
                return;
            };
            let panel = world
                .spawn((
                    ExternalBrowserReadError,
                    Node {
                        flex_direction: FlexDirection::Column,
                        row_gap: Val::Px(8.0),
                        column_gap: Val::Px(8.0),
                        padding: UiRect::all(Val::Px(12.0)),
                        flex_shrink: 0.0,
                        ..default()
                    },
                    children![
                        (
                            Text::new(message),
                            ui_widget::ThemeTextColor(ui_widget::tokens::TEXT_PRIMARY)
                        ),
                        (
                            ds::labelled_button(i18n.t("catalog-detail-retry"), ButtonKind::Ghost, None),
                            observe(move |_: On<TapActivate>, mut commands: Commands| commands
                                .trigger(NavigateTo(failed_path.clone().unwrap_or_default()))),
                        ),
                    ],
                ))
                .id();
            world.entity_mut(list).insert_children(0, &[panel]);
        }
    });
    commands
}

// ── Plugin ──────────────────────────────────────────────────────────────────

pub struct FolderBrowserPlugin;
impl Plugin for FolderBrowserPlugin {
    fn build(&self, app: &mut App) {
        app.init_resource::<FolderBrowserEntries>()
            .init_resource::<BrowserSessionSequence>()
            .add_observer(on_open_path_browser)
            .add_observer(on_close_folder_browser)
            .add_observer(on_navigate_to)
            .add_observer(on_navigate_up)
            .add_systems(
                Update,
                (
                    (
                        build_folder_browser_slots.in_set(ui_widget::PooledListSystems::Build),
                        restore_folder_focus.in_set(ui_widget::PooledListSystems::Bind),
                        rebind_folder_browser_items.in_set(ui_widget::PooledListSystems::Bind),
                    )
                        .chain(),
                    sync_browser_controls,
                ),
            );
        info!("FolderBrowserPlugin initialized");
    }
}

// ── Event Handlers ──────────────────────────────────────────────────────────

fn on_open_path_browser(event: On<OpenPathBrowser>, mut commands: Commands) {
    let request = event.event().clone();
    commands.queue(move |world: &mut World| {
        if world.query::<&BrowserState>().iter(world).next().is_some() {
            return;
        }
        let Ok(parent) = world
            .query_filtered::<Entity, With<crate::ui::popup::PopupLayer>>()
            .single(world)
        else {
            world.trigger(CloseFolderBrowser);
            return;
        };
        let root = world
            .spawn((
                ChildOf(parent),
                FolderBrowserOverlay,
                ui_widget::dialog_overlay_bundle(),
                crate::ui::layout::OrdinarySkinScope,
                ClassList::new("barrier ly-standard-dialog-overlay"),
                ui_widget::ManagedDialogClose,
            ))
            .observe(|_: On<ui_widget::RequestDialogClose>, mut commands: Commands| {
                commands.trigger(CloseFolderBrowser);
            })
            .id();
        // A cover/export picker can sit above the standard task dialog (layer 100).
        world
            .entity_mut(root)
            .insert(GlobalZIndex(110))
            .remove::<ui_widget::ThemeBackgroundColor>();
        mount_browser_content(world, root, request);
    });
}

fn mount_browser_content(world: &mut World, root: Entity, request: OpenPathBrowser) {
    let token = {
        let mut sequence = world.resource_mut::<BrowserSessionSequence>();
        sequence.0 = sequence.0.wrapping_add(1).max(1);
        BrowserRequestToken {
            session_id: sequence.0,
            generation: 1,
        }
    };
    if !presentation::mount(world, root, &request) {
        world.trigger(CloseFolderBrowser);
        return;
    }
    let state = BrowserState {
        finished: false,
        purpose: request.purpose,
        mode: request.mode,
        filter: request.filter,
        session_id: token.session_id,
        request_generation: token.generation,
        pending_navigation: false,
        current_path: None,
        current_path_is_library: false,
        parent_path: None,
        selected_path: None,
    };
    if state.purpose == PathBrowserPurpose::AddLibrary
        && let Some(origin) = crate::ui::view::content_actions::selecting_library_folder(world)
        && world.get::<SourceChooserOpener>(origin.owner).is_some()
    {
        world.entity_mut(root).insert(FolderSource(origin));
    }
    let read = if matches!(state.purpose, PathBrowserPurpose::ExternalLibrary { .. }) {
        directory_task(String::new(), token, &state)
    } else {
        storage_roots_task(token)
    };
    world.entity_mut(root).insert(state);
    world.commands().trigger(read);
}

#[derive(Component)]
struct ImportDirectoryButton;

fn on_import_directory(_ev: On<TapActivate>, mut commands: Commands, mut states: Query<&mut BrowserState>) {
    let Ok(mut state) = states.single_mut() else {
        return;
    };
    if state.purpose != PathBrowserPurpose::ImportMusiclist {
        return;
    }
    if let Some(path) = state
        .selection_path(&BrowserSelectionMode::Directory)
        .map(str::to_owned)
    {
        state.finished = true;
        commands.trigger(BrowserSelected::Directory {
            purpose: state.purpose.clone(),
            path,
        });
        commands.trigger(CloseFolderBrowser);
    }
}

/// End selection immediately, then remove the hidden view after the interaction chain.
fn on_close_folder_browser(_: On<CloseFolderBrowser>, mut commands: Commands) {
    commands.queue(|world: &mut World| {
        let mut states = world.query::<&mut BrowserState>();
        let mut resume = None;
        for mut state in states.iter_mut(world) {
            if !state.finished {
                resume = match &state.purpose {
                    PathBrowserPurpose::ExternalLibrary { opener, source_id, .. } => {
                        Some((*opener, SourceFocus::Saved(source_id.clone())))
                    }
                    PathBrowserPurpose::ImportCue { opener } => Some((*opener, SourceFocus::Cue)),
                    _ => None,
                };
            }
            state.finished = true;
        }
        if let Some((opener, focus)) = resume {
            world
                .commands()
                .queue(move |world: &mut World| super::external_library_dialog::resume(world, opener, focus));
        }
        let overlays: Vec<_> = world
            .query_filtered::<Entity, With<FolderBrowserOverlay>>()
            .iter(world)
            .collect();
        for entity in overlays {
            world.entity_mut(entity).insert(Visibility::Hidden);
            world.commands().trigger(DeferredTask::next(move |commands| {
                commands.entity(entity).despawn();
            }));
        }
        if let Some(mut entries) = world.get_resource_mut::<FolderBrowserEntries>() {
            entries.entries.clear();
        }
    });
}

/// Handle Back for the already selected top dialog, without changing explicit Close/Cancel.
pub(crate) fn handle_system_back(world: &mut World, overlay: Entity) -> bool {
    let Some(state) = world.get::<BrowserState>(overlay) else {
        return false;
    };
    if state.finished {
        return false;
    }
    if matches!(state.purpose, PathBrowserPurpose::ExternalLibrary { .. })
        && !state.pending_navigation
        && state.parent_path.is_none()
    {
        world.trigger(CloseFolderBrowser);
    } else if state.pending_navigation || state.current_path.is_some() || world.get::<FolderSource>(overlay).is_some() {
        world.trigger(NavigateUp);
    } else {
        world.trigger(CloseFolderBrowser);
    }
    true
}

/// 导航到子目录
fn on_navigate_to(
    _ev: On<NavigateTo>,
    mut commands: Commands,
    mut browser_states: Query<&mut BrowserState, With<BrowserState>>,
    panels: Query<Entity, With<BrowserPanel>>,
    mut focus: Option<ResMut<InputFocus>>,
) {
    let Ok(mut state) = browser_states.single_mut() else {
        return;
    };
    if state.finished {
        return;
    }
    focus_browser_panel(&panels, focus.as_deref_mut());
    let request_token = begin_browser_request(&mut state);
    state.pending_navigation = true;
    commands.trigger(directory_task(_ev.0.clone(), request_token, &state));
}

/// 返回上级目录
fn on_navigate_up(
    _ev: On<NavigateUp>,
    sources: Query<&FolderSource>,
    mut commands: Commands,
    mut browser_states: Query<&mut BrowserState, With<BrowserState>>,
    panels: Query<Entity, With<BrowserPanel>>,
    mut focus: Option<ResMut<InputFocus>>,
) {
    let Ok(mut state) = browser_states.single_mut() else {
        return;
    };

    if state.finished {
        return;
    }
    if state.pending_navigation {
        // Keep the visible location and invalidate the unfinished directory switch.
        focus_browser_panel(&panels, focus.as_deref_mut());
        begin_browser_request(&mut state);
        state.pending_navigation = false;
        return;
    }
    let target = match (&state.current_path, &state.parent_path) {
        (Some(_), Some(parent)) => Some((Some(parent.clone()), false)),
        (Some(_), None) if !matches!(state.purpose, PathBrowserPurpose::ExternalLibrary { .. }) => Some((None, true)),
        _ => None,
    };
    let Some((path, roots)) = target else {
        if let Ok(&FolderSource(origin)) = sources.single() {
            commands.trigger(CloseFolderBrowser);
            commands
                .queue(move |world: &mut World| resume(world, origin.owner, SourceFocus::Folder(origin.network_mount)));
        }
        return;
    };
    focus_browser_panel(&panels, focus.as_deref_mut());
    let request_token = begin_browser_request(&mut state);
    state.pending_navigation = true;
    if roots {
        commands.trigger(storage_roots_task(request_token));
    } else if let Some(parent) = path {
        commands.trigger(directory_task(parent, request_token, &state));
    }
}

// Rows are rebuilt on navigation and the parent button can disappear at the
// root. Keep keyboard events on the stable modal while its location changes.
fn focus_browser_panel(panels: &Query<Entity, With<BrowserPanel>>, focus: Option<&mut InputFocus>) {
    if let (Ok(panel), Some(focus)) = (panels.single(), focus) {
        focus.set(panel, FocusCause::Auto);
    }
}

/// 确认选择当前路径
fn on_confirm_selection(_ev: On<TapActivate>, mut commands: Commands, mut browser_states: Query<&mut BrowserState>) {
    let Ok(mut state) = browser_states.single_mut() else {
        return;
    };

    if let Some(selection) = confirmed_selection(&state) {
        state.finished = true;
        commands.trigger(selection);
        if !matches!(state.purpose, PathBrowserPurpose::ExternalLibrary { .. }) {
            commands.trigger(CloseFolderBrowser);
        }
    }
}

/// Keep the selected DAV directory available after failed creation. A late result
/// must never close a replacement picker.
pub(super) fn finish_external_add(world: &mut World, owner: Entity, success: bool) {
    if world.get::<Visibility>(owner) == Some(&Visibility::Hidden) {
        return;
    }
    let Some(mut state) = world.get_mut::<BrowserState>(owner) else {
        return;
    };
    let PathBrowserPurpose::ExternalLibrary { opener, .. } = state.purpose else {
        return;
    };
    if !success {
        state.finished = false;
        return;
    }
    world.trigger(CloseFolderBrowser);
    crate::ui::view::library::show_added_library(world, opener);
}

fn confirmed_selection(state: &BrowserState) -> Option<BrowserSelected> {
    let path = state.selection_path(&state.mode)?.to_owned();
    let purpose = state.purpose.clone();
    Some(match state.mode {
        BrowserSelectionMode::Directory => BrowserSelected::Directory { purpose, path },
        BrowserSelectionMode::File => BrowserSelected::File { purpose, path },
    })
}

/// 条目点击处理：目录则导航进入，文件模式下符合过滤条件的文件会被选中
fn on_entry_click(
    ev: On<ui_widget::TapActivate>,
    entry_rows: Query<&EntryRow>,
    mut browser_states: Query<&mut BrowserState, With<BrowserState>>,
    folder_items: Query<(Entity, &PooledListItem), With<FolderBrowserItem>>,
    mut commands: Commands,
) {
    let entity = ev.entity;
    let Ok(entry) = entry_rows.get(entity) else {
        return;
    };
    if entry.is_dir {
        let path = entry.path.clone();
        commands.trigger(NavigateTo(path));
        return;
    }

    if let Ok(mut state) = browser_states.single_mut() {
        state.selected_path = Some(entry.path.clone());

        for (entity, item) in &folder_items {
            let Some(target_index) = item.data_index else {
                continue;
            };
            commands.entity(entity).insert(NeedRebind { target_index });
        }
    }
}

fn sync_browser_controls(
    browser_states: Query<(&BrowserState, Has<FolderSource>), Changed<BrowserState>>,
    confirm_buttons: Query<Entity, With<ConfirmSelectionButton>>,
    directory_buttons: Query<Entity, With<ImportDirectoryButton>>,
    parent_buttons: Query<(Entity, &Node, &ParentDirectoryButton)>,
    mut selected_file_texts: Query<(&mut Text, &mut Visibility), With<SelectedFileSummaryText>>,
    i18n: Res<crate::i18n::I18n>,
    mut commands: Commands,
) {
    let Ok((state, from_chooser)) = browser_states.single() else {
        return;
    };

    for (button, node, parent) in &parent_buttons {
        ui_widget::focus::sync_flex(&mut commands, button, node, state.can_go_up() || from_chooser, parent.0);
    }

    let enabled = state.selection_path(&state.mode).is_some();

    for entity in &confirm_buttons {
        let mut entity_commands = commands.entity(entity);
        if enabled {
            entity_commands.try_remove::<InteractionDisabled>();
        } else {
            entity_commands.try_insert(InteractionDisabled);
        }
    }

    for entity in &directory_buttons {
        if state.selection_path(&BrowserSelectionMode::Directory).is_some() {
            commands.entity(entity).try_remove::<InteractionDisabled>();
        } else {
            commands.entity(entity).try_insert(InteractionDisabled);
        }
    }
    let summary = match (&state.mode, state.selected_path.as_deref()) {
        (BrowserSelectionMode::File, Some(path)) => {
            let mut args = FluentArgs::new();
            args.set("file", path_leaf_name(path));
            Some(i18n.t_args("folder-browser-selected-file", &args))
        }
        _ => None,
    };
    for (mut text, mut visibility) in &mut selected_file_texts {
        if let Some(summary) = &summary {
            **text = summary.clone();
            *visibility = Visibility::Inherited;
        } else {
            **text = String::new();
            *visibility = Visibility::Hidden;
        }
    }
}

fn path_leaf_name(path: &str) -> &str {
    path.rsplit(['/', '\\'])
        .find(|segment| !segment.is_empty())
        .unwrap_or(path)
}

// ── Rebind System ───────────────────────────────────────────────────────────

fn build_folder_browser_slots(
    mut commands: Commands,
    lists: Query<(), With<FolderBrowserPooledList>>,
    slots: Query<(Entity, &ui_widget::PooledListOwner), With<ui_widget::NeedBuild>>,
) {
    for (entity, owner) in &slots {
        if !lists.contains(owner.0) {
            continue;
        }
        let parts = presentation::spawn_entry_parts(&mut commands, entity);
        commands
            .entity(entity)
            .insert((
                presentation::row_root(),
                FolderBrowserItem,
                parts,
                observe(on_entry_click),
            ))
            .remove::<ui_widget::NeedBuild>();
    }
}

/// 处理虚拟列表项 rebind：滚动复用时更新条目内容
fn rebind_folder_browser_items(
    mut commands: Commands,
    rows: Query<(Entity, &NeedRebind, Option<&FolderEntryParts>, Has<Checked>), With<FolderBrowserItem>>,
    entries: Res<FolderBrowserEntries>,
    icons: Res<ResSvgIcons>,
    browser_states: Query<&BrowserState, With<BrowserState>>,
    mut row_icons: Query<&mut UiSvg>,
    mut labels: Query<&mut Text>,
    mut nodes: Query<&mut Node>,
    mut burst: ResMut<UiRedrawBurst>,
    mut redraw: MessageWriter<RequestRedraw>,
) {
    if rows.is_empty() {
        return;
    }

    let selected_path = browser_states
        .single()
        .ok()
        .and_then(|state| state.selected_path.as_deref());
    let mut needs_redraw = false;
    for (entity, rebind, parts, checked) in &rows {
        let Some(entry) = entries.entries.get(rebind.target_index) else {
            needs_redraw = true;
            commands
                .entity(entity)
                .remove::<NeedRebind>()
                .insert(Visibility::Hidden);
            continue;
        };
        needs_redraw = true;

        let Some(parts) = parts else { continue };
        let icon = if entry.is_dir {
            icons.icons.folder()
        } else {
            icons.icons.list_music()
        };
        let selected = !entry.is_dir && selected_path == Some(entry.path.as_str());
        let tail = if entry.is_dir {
            Some(icons.icons.chevron_right())
        } else {
            selected.then(|| icons.icons.check())
        };

        if let Ok(mut current) = row_icons.get_mut(parts.icon)
            && current.0 != icon.0
        {
            *current = icon;
        }
        if let Ok(mut title) = labels.get_mut(parts.label)
            && title.0 != entry.name
        {
            title.0.clone_from(&entry.name);
        }
        let display = if tail.is_some() { Display::Flex } else { Display::None };
        if let Ok(mut node) = nodes.get_mut(parts.tail)
            && node.display != display
        {
            node.display = display;
        }
        if let Some(tail) = tail
            && let Ok(mut current) = row_icons.get_mut(parts.tail_icon)
            && current.0 != tail.0
        {
            *current = tail;
        }
        let mut row = commands.entity(entity);
        row.remove::<NeedRebind>().insert(EntryRow {
            path: entry.path.clone(),
            is_dir: entry.is_dir,
        });
        if selected != checked {
            if selected {
                row.insert(Checked);
            } else {
                row.remove::<Checked>();
            }
        }
    }

    if needs_redraw {
        request_ui_redraw_burst_now(&mut burst, &mut redraw, "folder-browser-rebind");
    }
}

// ── Command Builders ────────────────────────────────────────────────────────

/// 构建存储根列表 UI（普通列表，非虚拟化）
fn build_roots_command(
    mut cq: CommandQueue,
    request_token: BrowserRequestToken,
    roots: Vec<StorageRoot>,
) -> CommandQueue {
    cq.push(move |world: &mut World| {
        if !browser_request_is_current(world, request_token) {
            return;
        }
        let mut previous = None;
        // 更新 BrowserState
        let mut state_query = world.query_filtered::<&mut BrowserState, With<BrowserState>>();
        if let Ok(mut state) = state_query.single_mut(world) {
            state.pending_navigation = false;
            previous = state.current_path.take();
            state.current_path_is_library = false;
            state.parent_path = None;
            state.selected_path = None;
        }

        // 更新路径文本
        let storage_text = world.resource::<crate::i18n::I18n>().t("folder-browser-storage");
        let mut path_text_query = world.query_filtered::<&mut Text, With<PathText>>();
        if let Ok(mut text) = path_text_query.single_mut(world) {
            **text = storage_text;
        }

        // 获取 EntryListContainer
        let mut list_query = world.query_filtered::<Entity, With<EntryListContainer>>();
        let Ok(list_entity) = list_query.single_mut(world) else {
            return;
        };

        let i18n = world.resource::<crate::i18n::I18n>().clone();
        let icons = world.resource::<ResSvgIcons>().icons.clone();
        let Some(list) = presentation::replace_list(world, list_entity, roots.len(), None) else {
            return;
        };
        let restore = previous
            .as_ref()
            .and_then(|path| roots.iter().position(|root| root.path == *path));
        world.entity_mut(list).with_children(|list| {
            for root in roots {
                let name = match root.kind {
                    Some(StorageRootKind::Home) => i18n.t("folder-browser-root-home"),
                    Some(StorageRootKind::Music) => i18n.t("folder-browser-root-music"),
                    Some(StorageRootKind::Downloads) => i18n.t("folder-browser-root-downloads"),
                    Some(StorageRootKind::FileSystem) => i18n.t("folder-browser-root-filesystem"),
                    Some(StorageRootKind::AppMusic) => i18n.t("folder-browser-root-app-music"),
                    Some(StorageRootKind::InternalStorage) => i18n.t("folder-browser-root-internal"),
                    Some(StorageRootKind::Volume) => path_leaf_name(&root.path).to_owned(),
                    Some(StorageRootKind::Other) | None => root.name,
                };
                list.spawn((
                    presentation::row_root(),
                    Node::default(),
                    EntryRow {
                        path: root.path.clone(),
                        is_dir: true,
                    },
                    observe(on_entry_click),
                    Children::spawn(presentation::row_content(
                        icons.hard_drive(),
                        name,
                        Some(root.path),
                        Some(icons.chevron_right()),
                    )),
                ));
            }
        });
        if let Some(index) = restore {
            let row = world.get::<Children>(list).expect("storage locations")[index];
            world
                .entity_mut(list)
                .insert(ScrollPosition(Vec2::new(0., index as f32 * (ITEM_HEIGHT + ITEM_GAP))));
            if let Some(mut focus) = world.get_resource_mut::<InputFocus>() {
                focus.set(row, FocusCause::Auto);
            }
        }
    });
    cq
}

/// 构建目录条目虚拟列表 UI
fn build_entries_command(
    mut cq: CommandQueue,
    result: ListDirectoryReturn,
    request_token: BrowserRequestToken,
) -> CommandQueue {
    cq.push(move |world: &mut World| {
        if !browser_request_is_current(world, request_token) {
            return;
        }
        let ListDirectoryReturn {
            current_path,
            parent_path,
            entries,
            library_membership,
        } = result;
        let is_library = library_membership == Some(true);
        let count = entries.len();
        world.insert_resource(FolderBrowserEntries { entries });

        let mut state_query = world.query_filtered::<&mut BrowserState, With<BrowserState>>();
        let Ok(mut state) = state_query.single_mut(world) else {
            return;
        };
        // Only the text projection is decoded. The selected path stays usable as a DAV href.
        let display_path = match state.purpose {
            PathBrowserPurpose::ExternalLibrary { .. } => current_path
                .split('/')
                .map(|segment| {
                    percent_encoding::percent_decode_str(segment)
                        .decode_utf8()
                        .unwrap_or(segment.into())
                })
                .collect::<Vec<_>>()
                .join("/"),
            _ => current_path.clone(),
        };
        state.pending_navigation = false;
        let previous = state.current_path.replace(current_path);
        state.current_path_is_library = is_library;
        state.parent_path = parent_path;
        state.selected_path = None;
        let note_key = match (is_library, count, &state.mode, &state.purpose) {
            (true, ..) => Some("folder-browser-already-added"),
            (_, 0, BrowserSelectionMode::Directory, _) => Some("folder-browser-no-subdirectories"),
            (_, 0, _, PathBrowserPurpose::ImportCue { .. }) => Some("folder-browser-no-cue"),
            (_, 0, ..) => Some("folder-browser-empty"),
            _ => None,
        };

        let mut path_text_query = world.query_filtered::<&mut Text, With<PathText>>();
        if let Ok(mut text) = path_text_query.single_mut(world) {
            **text = display_path;
        }

        // 获取 EntryListContainer
        let mut list_query = world.query_filtered::<Entity, With<EntryListContainer>>();
        let Ok(list_entity) = list_query.single_mut(world) else {
            return;
        };

        let note = note_key.map(|key| world.resource::<crate::i18n::I18n>().t(key));

        let Some(list) = presentation::replace_list(world, list_entity, count, note) else {
            return;
        };
        world.entity_mut(list).insert((
            FolderBrowserPooledList,
            PooledListBundle::new(count, ITEM_HEIGHT, ITEM_GAP),
        ));
        if let Some(index) = previous.and_then(|path| {
            world
                .resource::<FolderBrowserEntries>()
                .entries
                .iter()
                .position(|entry| entry.is_dir && entry.path == path)
        }) {
            world.entity_mut(list).insert((
                ScrollPosition(Vec2::new(0., index as f32 * (ITEM_HEIGHT + ITEM_GAP))),
                RestoreFolderFocus(index),
            ));
        }
    });
    cq
}

#[cfg(test)]
mod tests {
    use crate::router_setup::PageArgs;
    use bevy::{
        MinimalPlugins,
        app::{App, Update},
        asset::{AssetApp, AssetPlugin},
        prelude::{AssetServer, Messages},
        window::RequestRedraw,
    };
    use lianyin_share::structs::{filesystem::BrowserFilter, invoke::ListDirectoryReturn};
    use ui_widget::NeedRebind;

    use crate::plugin::{
        svg_icon::{Icons, ResSvgIcons},
        ui_redraw_burst::UiRedrawBurst,
    };

    use super::entry_selectable;
    use super::{
        BrowserRequestToken, BrowserSelected, BrowserSelectionMode, BrowserState, FolderBrowserEntries,
        FolderBrowserItem, FolderBrowserOverlay, FsEntry, PathBrowserPurpose, confirmed_selection,
        on_close_folder_browser, rebind_folder_browser_items,
    };

    fn routed_browser_app() -> App {
        use super::*;
        use crate::router_setup::test_support::TestNavigationPlugin;
        let mut app = App::new();
        app.add_plugins((
            MinimalPlugins,
            TestNavigationPlugin,
            crate::plugin::back_navigation::BackNavigationPlugin,
        ))
        .init_asset::<bevy_resvg::prelude::SvgAsset>()
        .add_message::<RequestRedraw>()
        .init_resource::<UiRedrawBurst>()
        .insert_resource(crate::i18n::build_i18n("en"));
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons })
            .add_plugins((FolderBrowserPlugin, ui_widget::PooledListPlugin))
            .init_resource::<BrowserTasks>()
            .init_resource::<BrowserSelectedCount>()
            .add_observer(|mut event: On<AsyncTask>, mut tasks: ResMut<BrowserTasks>| {
                tasks.0.push(AsyncTask(event.0.take()));
            })
            .add_observer(|_: On<BrowserSelected>, mut selections: ResMut<BrowserSelectedCount>| {
                selections.0 += 1;
            });
        crate::plugin::async_task::install_deferred_tasks(&mut app);
        app.add_plugins(ui_widget::DialogPlugin);
        app.update();
        app
    }

    #[test]
    fn ordinary_browser_opens_a_modal_without_changing_source_history() {
        // T2: public navigation and actual browser entry must agree on the displayed surface.
        use super::*;
        use crate::router_setup::{
            PageArgs, PageNavigationState, R_LIBRARY, push_page_fixture, test_support::settle_navigation,
        };
        use crate::ui::view::content_actions::{ContentActionsPlugin, RequestAddLibrary};
        let mut app = routed_browser_app();
        app.add_plugins(ContentActionsPlugin);
        push_page_fixture(app.world_mut(), R_LIBRARY, PageArgs::new());
        settle_navigation(&mut app);
        let source = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        app.world_mut().trigger(RequestAddLibrary {
            owner: source,
            network_mount: false,
        });
        settle_navigation(&mut app);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_LIBRARY
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<FolderBrowserOverlay>>()
                .iter(app.world())
                .count(),
            1
        );
        assert!(app.world().get_entity(source).is_ok());
        assert!(app.world_mut().query::<&BrowserState>().single(app.world()).is_ok());

        app.world_mut().trigger(CloseFolderBrowser);
        settle_navigation(&mut app);
        let returned = app.world().resource::<PageNavigationState>().current().unwrap();
        assert_eq!(returned.route_id, R_LIBRARY);
        assert_eq!(returned.instance(), Some(source));
    }

    #[derive(bevy::prelude::Resource, Default)]
    struct BrowserTasks(Vec<crate::plugin::AsyncTask>);

    fn finish_browser_read(app: &mut App) {
        finish_browser_read_at(app, "/fixture", None, false);
    }

    fn finish_browser_read_at(app: &mut App, directory: &str, parent: Option<&str>, fail: bool) {
        use crate::invoke_sender::InvokeSender;
        use lianyin_share::structs::invoke::Ivk;
        let mut task = app.world_mut().resource_mut::<BrowserTasks>().0.remove(0);
        let run = task.0.take().unwrap();
        let directory = directory.to_owned();
        let parent_path = parent.map(str::to_owned);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let mut result = runtime.block_on(async move {
            let (ivk_tx, mut ivk_rx) = tokio::sync::mpsc::channel(1);
            let responder = tokio::spawn(async move {
                match ivk_rx.recv().await.expect("browser Invoke") {
                    Ivk::GetStorageRoots(reply) => reply
                        .send(Ok(vec![super::StorageRoot {
                            name: "Fixture".into(),
                            path: "/fixture".into(),
                            kind: None,
                        }]))
                        .unwrap(),
                    Ivk::ListDirectory(reply, params) => {
                        assert_eq!(params.path, directory);
                        reply
                            .send(if fail {
                                Err(anyhow::anyhow!("synthetic directory read failure"))
                            } else {
                                Ok(ListDirectoryReturn {
                                    entries: vec![
                                        file_entry("album.flac", &format!("{directory}/album.flac")),
                                        file_entry("demo.m3u", &format!("{directory}/demo.m3u")),
                                    ],
                                    current_path: directory,
                                    parent_path,
                                    library_membership: params.check_library_membership.then_some(false),
                                })
                            })
                            .ok()
                            .expect("directory reply receiver");
                    }
                    other => panic!("unexpected Invoke: {:?}", std::mem::discriminant(&other)),
                }
            });
            let queue = run(InvokeSender { ivk_tx }).await.unwrap();
            responder.await.unwrap();
            queue
        });
        result.apply(app.world_mut());
        observe_browser_viewport(app);
        app.update();
    }

    // These control/IO tests have no renderer. Supply the layout observation at
    // the pool boundary; row allocation/build/bind still use production systems.
    fn observe_browser_viewport(app: &mut App) {
        use bevy::prelude::{ComputedNode, Vec2, With};
        let world = app.world_mut();
        let mut lists =
            world.query_filtered::<(&ui_widget::PooledList, &mut ComputedNode), With<super::FolderBrowserPooledList>>();
        for (config, mut computed) in lists.iter_mut(world) {
            computed.size = Vec2::new(320.0, 200.0);
            computed.content_size = Vec2::new(320.0, config.total_count as f32 * super::ITEM_HEIGHT);
            computed.inverse_scale_factor = 1.0;
        }
    }

    fn open_page_browser(app: &mut App, mode: BrowserSelectionMode) {
        use super::*;
        use crate::router_setup::{PageArgs, R_HOME, push_page_fixture, test_support::settle_navigation};
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(app);
        app.world_mut().trigger(OpenPathBrowser {
            purpose: PathBrowserPurpose::ImportMusiclist,
            mode,
            filter: None,
        });
        settle_navigation(app);
    }

    fn press_system_back(app: &mut App) {
        use bevy::{
            input::{
                ButtonState,
                keyboard::{Key, KeyCode, KeyboardInput, NativeKeyCode},
            },
            prelude::{Entity, Window, With, default},
            window::PrimaryWindow,
        };
        let window = {
            let mut windows = app.world_mut().query_filtered::<Entity, With<PrimaryWindow>>();
            windows.iter(app.world()).next()
        }
        .unwrap_or_else(|| {
            app.world_mut()
                .spawn((
                    Window {
                        focused: true,
                        ..default()
                    },
                    PrimaryWindow,
                ))
                .id()
        });
        app.world_mut().write_message(KeyboardInput {
            window,
            logical_key: Key::BrowserBack,
            key_code: KeyCode::Unidentified(NativeKeyCode::Unidentified),
            state: ButtonState::Pressed,
            repeat: false,
            text: None,
        });
        app.update();
    }

    #[test]
    fn system_back_navigates_directories_then_closes_only_at_storage_locations() {
        // T2: real router keyboard input, shared Back policy, browser observers and typed IO replies.
        use super::*;
        use crate::{plugin::platform_back::PlatformBackPlugin, router_setup::PageNavigationState};
        let mut app = routed_browser_app();
        app.add_plugins(PlatformBackPlugin);
        let parent = app.world_mut().spawn(ui_widget::dialog_overlay_bundle()).id();
        open_page_browser(&mut app, BrowserSelectionMode::File);
        finish_browser_read(&mut app);
        let source = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance();
        let browser = app
            .world_mut()
            .query_filtered::<Entity, With<FolderBrowserOverlay>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(NavigateTo("/fixture".into()));
        app.update();
        finish_browser_read(&mut app);
        app.world_mut().trigger(NavigateTo("/fixture/sub".into()));
        app.update();
        finish_browser_read_at(&mut app, "/fixture/sub", Some("/fixture"), false);

        press_system_back(&mut app);
        assert!(
            !app.world().get::<BrowserState>(browser).unwrap().finished,
            "system Back in a directory must not close the picker"
        );
        finish_browser_read(&mut app);
        assert_eq!(
            app.world()
                .get::<BrowserState>(browser)
                .unwrap()
                .current_path
                .as_deref(),
            Some("/fixture")
        );
        press_system_back(&mut app);
        finish_browser_read(&mut app);
        assert!(app.world().get::<BrowserState>(browser).unwrap().current_path.is_none());
        press_system_back(&mut app);
        for _ in 0..3 {
            app.update();
        }
        assert!(app.world().get_entity(browser).is_err());
        assert!(app.world().get_entity(parent).is_ok());
        assert_eq!(app.world().resource::<BrowserSelectedCount>().0, 0);
        let navigation = app.world().resource::<PageNavigationState>();
        assert_eq!(navigation.current().unwrap().instance(), source);
        assert_eq!(navigation.depth(), 1);
    }

    #[test]
    fn system_back_cancels_pending_directory_entry_without_leaving_picker_or_applying_late_result() {
        use super::*;
        use crate::plugin::platform_back::PlatformBackPlugin;
        for from_directory in [false, true] {
            let mut app = routed_browser_app();
            app.add_plugins(PlatformBackPlugin);
            open_page_browser(&mut app, BrowserSelectionMode::Directory);
            finish_browser_read(&mut app);
            if from_directory {
                app.world_mut().trigger(NavigateTo("/fixture".into()));
                app.update();
                finish_browser_read(&mut app);
            }
            let browser = app
                .world_mut()
                .query_filtered::<Entity, With<FolderBrowserOverlay>>()
                .single(app.world())
                .unwrap();
            let target = if from_directory { "/fixture/sub" } else { "/fixture" };
            app.world_mut().trigger(NavigateTo(target.into()));
            app.update();
            press_system_back(&mut app);
            assert!(
                !app.world().get::<BrowserState>(browser).unwrap().finished,
                "Back while entering a directory must keep the previous visible location"
            );
            finish_browser_read_at(&mut app, target, from_directory.then_some("/fixture"), false);
            assert_eq!(
                app.world()
                    .get::<BrowserState>(browser)
                    .unwrap()
                    .current_path
                    .as_deref(),
                from_directory.then_some("/fixture")
            );
            assert_eq!(app.world().resource::<BrowserSelectedCount>().0, 0);
            app.world_mut()
                .trigger(ui_widget::RequestDialogClose { entity: browser });
            for _ in 0..3 {
                app.update();
            }
            assert!(
                app.world().get_entity(browser).is_err(),
                "explicit close still ends the task at any depth"
            );
        }
    }

    #[test]
    fn system_back_after_directory_failure_can_return_to_storage_locations() {
        use super::*;
        use crate::plugin::platform_back::PlatformBackPlugin;
        let mut app = routed_browser_app();
        app.add_plugins(PlatformBackPlugin);
        open_page_browser(&mut app, BrowserSelectionMode::Directory);
        finish_browser_read(&mut app);
        app.world_mut().trigger(NavigateTo("/fixture".into()));
        app.update();
        finish_browser_read(&mut app);
        let browser = app
            .world_mut()
            .query_filtered::<Entity, With<FolderBrowserOverlay>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(NavigateTo("/fixture/unavailable".into()));
        app.update();
        finish_browser_read_at(&mut app, "/fixture/unavailable", None, true);
        assert_eq!(
            app.world()
                .get::<BrowserState>(browser)
                .unwrap()
                .current_path
                .as_deref(),
            Some("/fixture")
        );
        press_system_back(&mut app);
        assert_eq!(
            app.world().resource::<BrowserTasks>().0.len(),
            1,
            "a failed read must settle pending navigation so Back can immediately go up"
        );
        finish_browser_read(&mut app);
        assert!(app.world().get::<BrowserState>(browser).unwrap().current_path.is_none());
        assert!(!app.world().get::<BrowserState>(browser).unwrap().finished);
    }

    #[test]
    fn browser_confirm_delivers_once_and_retains_its_source() {
        // T2: real content, controls, typed storage replies, navigation and result handoff.
        use super::*;
        use crate::router_setup::{PageNavigationState, R_HOME, push_page_fixture, test_support::settle_navigation};
        use crate::ui::view::content_actions::{
            ContentActionsPlugin, MusiclistImportPathSelected, RequestMusiclistImport,
        };
        #[derive(Resource, Default)]
        struct ImportSelections(usize);
        let mut app = routed_browser_app();
        app.add_plugins(ContentActionsPlugin)
            .init_resource::<ImportSelections>()
            .add_observer(
                |_: On<MusiclistImportPathSelected>, mut selections: ResMut<ImportSelections>| {
                    selections.0 += 1;
                },
            );
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        let source = app
            .world()
            .resource::<PageNavigationState>()
            .current()
            .unwrap()
            .instance()
            .unwrap();
        app.world_mut().trigger(RequestMusiclistImport { owner: source });
        settle_navigation(&mut app);
        assert!(app.world().get_entity(source).is_ok());
        finish_browser_read(&mut app);
        let root_row = app
            .world_mut()
            .query_filtered::<Entity, With<EntryRow>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(ui_widget::TapActivate { entity: root_row });
        app.update();
        finish_browser_read(&mut app);
        let file_row = app
            .world_mut()
            .query_filtered::<Entity, With<EntryRow>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(ui_widget::TapActivate { entity: file_row });
        let confirm = app
            .world_mut()
            .query_filtered::<Entity, With<ConfirmSelectionButton>>()
            .single(app.world())
            .unwrap();
        app.world_mut().trigger(TapActivate { entity: confirm });
        app.world_mut().trigger(TapActivate { entity: confirm });
        settle_navigation(&mut app);
        assert_eq!(app.world().resource::<BrowserSelectedCount>().0, 1);
        assert_eq!(app.world().resource::<ImportSelections>().0, 1);
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_HOME
        );
        assert!(
            app.world_mut()
                .query::<&BrowserState>()
                .iter(app.world())
                .next()
                .is_none()
        );
    }

    #[test]
    fn closing_and_reopening_browser_rejects_old_directory_results() {
        use super::*;
        let mut app = routed_browser_app();
        open_page_browser(&mut app, BrowserSelectionMode::Directory);
        let token = {
            let state = app.world_mut().query::<&BrowserState>().single(app.world()).unwrap();
            BrowserRequestToken {
                session_id: state.session_id,
                generation: state.request_generation,
            }
        };
        app.world_mut().trigger(CloseFolderBrowser);
        for _ in 0..3 {
            app.update();
        }
        open_page_browser(&mut app, BrowserSelectionMode::File);
        assert!(!browser_request_is_current(app.world_mut(), token));
        assert_eq!(app.world().resource::<BrowserSelectedCount>().0, 0);
        assert_eq!(app.world_mut().query::<&BrowserState>().iter(app.world()).count(), 1);
    }

    #[test]
    fn complex_browser_overlay_uses_shared_content_without_navigating() {
        use super::*;
        use crate::router_setup::{PageNavigationState, R_HOME, push_page_fixture, test_support::settle_navigation};
        let mut app = routed_browser_app();
        push_page_fixture(app.world_mut(), R_HOME, PageArgs::new());
        settle_navigation(&mut app);
        app.world_mut().trigger(OpenPathBrowser {
            purpose: PathBrowserPurpose::MusiclistCover {
                preview: Entity::PLACEHOLDER,
            },
            mode: BrowserSelectionMode::File,
            filter: None,
        });
        app.update();
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<FolderBrowserOverlay>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ConfirmSelectionButton>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world()
                .resource::<PageNavigationState>()
                .current()
                .unwrap()
                .route_id,
            R_HOME
        );
        assert_eq!(app.world().resource::<PageNavigationState>().depth(), 1);
    }

    #[derive(bevy::prelude::Resource, Default)]
    struct BrowserSelectedCount(usize);

    fn file_entry(name: &str, path: &str) -> FsEntry {
        FsEntry {
            name: name.to_string(),
            path: path.to_string(),
            is_dir: false,
            size: 0,
            modified: 0,
        }
    }

    #[test]
    fn folder_pool_expansion_binds_selection_and_click_data() {
        // T2: expansion plus the real rebind system must initialize usable browser rows.
        use bevy::prelude::*;
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .init_asset::<bevy_resvg::prelude::SvgAsset>()
            .add_message::<RequestRedraw>();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons })
            .init_resource::<UiRedrawBurst>();
        app.insert_resource(FolderBrowserEntries {
            entries: vec![file_entry("demo.m3u", "/fixture/demo.m3u")],
        });
        app.world_mut().spawn((
            FolderBrowserOverlay,
            BrowserState {
                finished: false,
                purpose: PathBrowserPurpose::ImportMusiclist,
                session_id: 1,
                request_generation: 1,
                pending_navigation: false,
                current_path: None,
                current_path_is_library: false,
                parent_path: None,
                mode: BrowserSelectionMode::File,
                filter: None,
                selected_path: Some("/fixture/demo.m3u".into()),
            },
        ));
        let list = app.world_mut().spawn(super::FolderBrowserPooledList).id();
        let row = app
            .world_mut()
            .spawn((
                ui_widget::pooled_item_container(0, super::ITEM_HEIGHT, super::ITEM_GAP),
                ui_widget::PooledListOwner(list),
                ui_widget::NeedBuild,
                NeedRebind { target_index: 0 },
                ChildOf(list),
            ))
            .id();
        app.add_systems(
            Update,
            (super::build_folder_browser_slots, rebind_folder_browser_items).chain(),
        );
        app.update();
        let mut query = app
            .world_mut()
            .query::<(&super::EntryRow, &ChildOf, &bevy::ui::Checked)>();
        let rows: Vec<_> = query.iter(app.world()).collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.path, "/fixture/demo.m3u");
        assert_eq!(rows[0].1.parent(), list);
        assert!(app.world().get::<ui_widget::NeedBuild>(row).is_none());
        assert!(
            app.world_mut()
                .query::<&ui_widget::NeedRebind>()
                .iter(app.world())
                .next()
                .is_none()
        );

        let children = app.world().get::<Children>(row).unwrap().to_vec();
        let label = app.world().get::<Children>(children[1]).unwrap()[0];
        app.world_mut()
            .resource_mut::<FolderBrowserEntries>()
            .entries
            .push(FsEntry {
                is_dir: true,
                ..file_entry("Other folder", "/fixture/other")
            });
        app.world_mut().entity_mut(row).insert(NeedRebind { target_index: 1 });
        app.update();
        assert_eq!(app.world().get::<Children>(row).unwrap().to_vec(), children);
        assert_eq!(app.world().get::<Text>(label).unwrap().0, "Other folder");
        let entry = app.world().get::<super::EntryRow>(row).unwrap();
        assert!(entry.is_dir);
        assert_eq!(entry.path, "/fixture/other");
        assert!(app.world().get::<bevy::ui::Checked>(row).is_none());
    }

    #[test]
    fn directory_mode_never_selects_files() {
        let entry = file_entry("demo.m3u", "/tmp/demo.m3u");
        assert!(!entry_selectable(&BrowserSelectionMode::Directory, None, &entry));
    }

    #[test]
    fn file_mode_only_selects_allowed_extensions() {
        let filter = BrowserFilter {
            allowed_extensions: vec!["m3u".to_string(), "m3u8".to_string()],
        };
        let allowed = file_entry("demo.m3u", "/tmp/demo.m3u");
        let rejected = file_entry("demo.txt", "/tmp/demo.txt");

        assert!(entry_selectable(&BrowserSelectionMode::File, Some(&filter), &allowed));
        assert!(!entry_selectable(&BrowserSelectionMode::File, Some(&filter), &rejected));
    }

    #[test]
    fn folder_browser_rebind_requests_redraw_after_binding() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()))
            .add_message::<RequestRedraw>();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons })
            .init_resource::<UiRedrawBurst>()
            .init_resource::<FolderBrowserEntries>()
            .add_systems(Update, rebind_folder_browser_items);

        app.world_mut()
            .spawn((FolderBrowserItem, NeedRebind { target_index: 0 }));
        app.update();

        let mut reader = app.world_mut().resource_mut::<Messages<RequestRedraw>>().get_cursor();
        let redraw_count = reader.read(app.world().resource::<Messages<RequestRedraw>>()).count();

        assert_eq!(redraw_count, 1);
    }

    #[test]
    fn path_browser_purpose_export_directory_round_trips_musiclist_id() {
        let state = BrowserState {
            finished: false,
            purpose: PathBrowserPurpose::ExportMusiclist {
                musiclist_id: "musiclist-a".to_string(),
            },
            session_id: 1,
            request_generation: 1,
            pending_navigation: false,
            current_path: Some("C:/export".to_string()),
            current_path_is_library: false,
            parent_path: None,
            mode: BrowserSelectionMode::Directory,
            filter: None,
            selected_path: None,
        };

        assert!(matches!(
            confirmed_selection(&state),
            Some(BrowserSelected::Directory {
                purpose: PathBrowserPurpose::ExportMusiclist { musiclist_id },
                path,
            }) if musiclist_id == "musiclist-a" && path == "C:/export"
        ));
    }

    #[test]
    fn path_browser_purpose_cancel_without_selection_emits_nothing() {
        let state = BrowserState {
            finished: false,
            purpose: PathBrowserPurpose::ImportMusiclist,
            session_id: 1,
            request_generation: 1,
            pending_navigation: false,
            current_path: None,
            current_path_is_library: false,
            parent_path: None,
            mode: BrowserSelectionMode::File,
            filter: None,
            selected_path: None,
        };

        assert!(confirmed_selection(&state).is_none());

        let mut app = App::new();
        app.init_resource::<FolderBrowserEntries>()
            .init_resource::<BrowserSelectedCount>()
            .add_observer(on_close_folder_browser)
            .add_observer(
                |_event: bevy::prelude::On<BrowserSelected>, mut count: bevy::prelude::ResMut<BrowserSelectedCount>| {
                    count.0 += 1;
                },
            );
        app.world_mut().spawn((FolderBrowserOverlay, state));
        app.world_mut().trigger(super::CloseFolderBrowser);
        app.update();
        assert_eq!(app.world().resource::<BrowserSelectedCount>().0, 0);
    }

    fn stale_result_world() -> bevy::prelude::World {
        let mut world = bevy::prelude::World::default();
        world.insert_resource(crate::i18n::build_i18n("en"));
        world.insert_resource(FolderBrowserEntries {
            entries: vec![file_entry("new.m3u8", "C:/new/new.m3u8")],
        });
        world.spawn((
            FolderBrowserOverlay,
            BrowserState {
                finished: false,
                purpose: PathBrowserPurpose::ExportMusiclist {
                    musiclist_id: "new-musiclist".to_string(),
                },
                session_id: 2,
                request_generation: 2,
                pending_navigation: false,
                current_path: Some("C:/new".to_string()),
                current_path_is_library: false,
                parent_path: None,
                mode: BrowserSelectionMode::Directory,
                filter: None,
                selected_path: None,
            },
        ));
        world.spawn((super::PathText, bevy::prelude::Text::new("C:/new")));
        world.spawn(super::EntryListContainer);
        world
    }

    #[test]
    fn webdav_path_bar_displays_names_without_changing_the_selected_href() {
        use super::*;
        let mut world = stale_result_world();
        world
            .query::<&mut BrowserState>()
            .single_mut(&mut world)
            .unwrap()
            .purpose = PathBrowserPurpose::ExternalLibrary {
            source_id: "dav".into(),
            source_name: "Test DAV".into(),
            opener: Entity::PLACEHOLDER,
        };
        let href = "/%E6%AF%8F%E6%97%A5%E6%8E%A8%E8%8D%90/100%2520%C2%A0%E9%9B%B7%E8%BE%BE/";
        build_entries_command(
            CommandQueue::default(),
            ListDirectoryReturn {
                current_path: href.into(),
                parent_path: Some("/".into()),
                entries: Vec::new(),
                library_membership: None,
            },
            BrowserRequestToken {
                session_id: 2,
                generation: 2,
            },
        )
        .apply(&mut world);

        let text = world.query_filtered::<&Text, With<PathText>>().single(&world).unwrap();
        assert_eq!(text.0, "/每日推荐/100%20\u{a0}雷达/");
        let state = world.query::<&BrowserState>().single(&world).unwrap();
        assert!(matches!(confirmed_selection(state), Some(BrowserSelected::Directory { path, .. }) if path == href));
    }

    #[test]
    fn browser_confirmation_waits_for_the_requested_directory() {
        use super::*;
        #[derive(Resource, Default)]
        struct Selections(Vec<String>);

        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"))
            .add_systems(Update, sync_browser_controls)
            .add_observer(on_navigate_to)
            .init_resource::<Selections>()
            .add_observer(|event: On<BrowserSelected>, mut selections: ResMut<Selections>| {
                if let BrowserSelected::Directory { path, .. } = event.event() {
                    selections.0.push(path.clone());
                }
            });
        let mut fixture = stale_result_world();
        let state = fixture.query::<&BrowserState>().single(&fixture).unwrap().clone();
        let browser = app.world_mut().spawn(state).id();
        let confirm = app
            .world_mut()
            .spawn((ConfirmSelectionButton, observe(on_confirm_selection)))
            .id();
        app.update();
        app.world_mut().trigger(NavigateTo("C:/new/child".into()));
        app.world_mut().trigger(TapActivate { entity: confirm });
        app.world_mut().flush();
        assert!(
            app.world().resource::<Selections>().0.is_empty(),
            "same-frame activation must not confirm the old directory"
        );
        app.update();
        assert!(app.world().get::<InteractionDisabled>(confirm).is_some());

        let state = app.world().get::<BrowserState>(browser).unwrap();
        let token = BrowserRequestToken {
            session_id: state.session_id,
            generation: state.request_generation,
        };
        app.world_mut().spawn(EntryListContainer);
        build_entries_command(
            CommandQueue::default(),
            ListDirectoryReturn {
                current_path: "C:/new/child".into(),
                parent_path: Some("C:/new".into()),
                entries: Vec::new(),
                library_membership: None,
            },
            token,
        )
        .apply(app.world_mut());
        app.update();
        assert!(app.world().get::<InteractionDisabled>(confirm).is_none());
        app.world_mut().trigger(TapActivate { entity: confirm });
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Selections>().0, ["C:/new/child"]);
    }

    #[test]
    fn path_browser_purpose_stale_session_roots_result_does_not_override_reopened_browser() {
        let mut world = stale_result_world();
        let mut cq = super::build_roots_command(
            bevy::ecs::world::CommandQueue::default(),
            BrowserRequestToken {
                session_id: 1,
                generation: 1,
            },
            Vec::new(),
        );
        cq.apply(&mut world);
        let mut state_query = world.query_filtered::<&BrowserState, bevy::prelude::With<FolderBrowserOverlay>>();
        let state = state_query.single(&world).expect("browser state");
        assert_eq!(
            state.purpose,
            PathBrowserPurpose::ExportMusiclist {
                musiclist_id: "new-musiclist".to_string()
            }
        );
        assert_eq!(state.current_path.as_deref(), Some("C:/new"));
        assert_eq!(world.resource::<FolderBrowserEntries>().entries[0].name, "new.m3u8");
        let mut text_query = world.query_filtered::<&bevy::prelude::Text, bevy::prelude::With<super::PathText>>();
        assert_eq!(text_query.single(&world).expect("path text").0, "C:/new");
        let mut list_query =
            world.query_filtered::<&bevy::prelude::Children, bevy::prelude::With<super::EntryListContainer>>();
        assert!(list_query.single(&world).is_err());
    }

    #[test]
    fn path_browser_purpose_stale_generation_entries_result_does_not_override_newer_navigation() {
        let mut world = stale_result_world();
        let mut cq = super::build_entries_command(
            bevy::ecs::world::CommandQueue::default(),
            ListDirectoryReturn {
                current_path: "C:/older-navigation".to_string(),
                parent_path: None,
                entries: Vec::new(),
                library_membership: None,
            },
            BrowserRequestToken {
                session_id: 2,
                generation: 1,
            },
        );
        cq.apply(&mut world);
        let mut state_query = world.query_filtered::<&BrowserState, bevy::prelude::With<FolderBrowserOverlay>>();
        let state = state_query.single(&world).expect("browser state");
        assert_eq!(
            state.purpose,
            PathBrowserPurpose::ExportMusiclist {
                musiclist_id: "new-musiclist".to_string()
            }
        );
        assert_eq!(state.current_path.as_deref(), Some("C:/new"));
        assert_eq!(world.resource::<FolderBrowserEntries>().entries[0].name, "new.m3u8");
        let mut text_query = world.query_filtered::<&bevy::prelude::Text, bevy::prelude::With<super::PathText>>();
        assert_eq!(text_query.single(&world).expect("path text").0, "C:/new");
        let mut list_query =
            world.query_filtered::<&bevy::prelude::Children, bevy::prelude::With<super::EntryListContainer>>();
        assert!(list_query.single(&world).is_err());
    }

    #[test]
    fn folder_browser_file_rows_are_connected_to_button_visual_state() {
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default()));
        app.add_plugins((super::FolderBrowserPlugin, ui_widget::PooledListPlugin))
            .add_message::<bevy::window::RequestRedraw>()
            .init_resource::<crate::plugin::ui_redraw_burst::UiRedrawBurst>();
        app.init_asset::<bevy_resvg::prelude::SvgAsset>();
        let icons = Icons::new(app.world().resource::<AssetServer>().clone());
        app.insert_resource(ResSvgIcons { icons })
            .insert_resource(crate::i18n::build_i18n("en"))
            .insert_resource(FolderBrowserEntries::default());
        app.world_mut().spawn((
            FolderBrowserOverlay,
            BrowserState {
                finished: false,
                purpose: PathBrowserPurpose::ImportMusiclist,
                session_id: 2,
                request_generation: 2,
                pending_navigation: false,
                current_path: Some("C:/new".to_string()),
                current_path_is_library: false,
                parent_path: None,
                mode: BrowserSelectionMode::File,
                filter: None,
                selected_path: None,
            },
        ));
        app.world_mut()
            .spawn((super::PathText, bevy::prelude::Text::new("C:/new")));
        app.world_mut().spawn(super::EntryListContainer);
        let mut cq = super::build_entries_command(
            bevy::ecs::world::CommandQueue::default(),
            ListDirectoryReturn {
                current_path: "C:/new".to_string(),
                parent_path: None,
                entries: vec![file_entry("new.m3u8", "C:/new/new.m3u8")],
                library_membership: None,
            },
            BrowserRequestToken {
                session_id: 2,
                generation: 2,
            },
        );

        cq.apply(app.world_mut());
        observe_browser_viewport(&mut app);
        app.update();

        let mut rows = app.world_mut().query_filtered::<
            (
                &bevy::picking::hover::Hovered,
                &bevy::ui_widgets::Button,
            ),
            bevy::prelude::With<FolderBrowserItem>,
        >();
        assert_eq!(rows.iter(app.world()).count(), 1);
    }

    #[test]
    fn path_leaf_name_uses_platform_independent_leaf() {
        assert_eq!(super::path_leaf_name("C:\\Music\\demo.m3u8"), "demo.m3u8");
        assert_eq!(super::path_leaf_name("/music/demo.m3u"), "demo.m3u");
        assert_eq!(super::path_leaf_name(r"C:\"), "C:");
        assert_eq!(super::path_leaf_name("/storage/12AB-34CD"), "12AB-34CD");
    }

    #[test]
    fn folder_browser_selected_file_updates_footer_summary() {
        let mut app = App::new();
        app.insert_resource(crate::i18n::build_i18n("en"))
            .add_systems(Update, super::sync_browser_controls);
        app.world_mut().spawn((
            FolderBrowserOverlay,
            BrowserState {
                finished: false,
                purpose: PathBrowserPurpose::ImportMusiclist,
                session_id: 1,
                request_generation: 1,
                pending_navigation: false,
                current_path: Some("C:/Music".to_string()),
                current_path_is_library: false,
                parent_path: None,
                mode: BrowserSelectionMode::File,
                filter: None,
                selected_path: Some("C:/Music/demo.m3u8".to_string()),
            },
        ));
        let confirm = app
            .world_mut()
            .spawn((super::ConfirmSelectionButton, bevy::ui::InteractionDisabled))
            .id();
        let summary = app
            .world_mut()
            .spawn((
                super::SelectedFileSummaryText,
                bevy::prelude::Text::new(""),
                bevy::prelude::Visibility::Hidden,
            ))
            .id();

        app.update();

        assert!(!app.world().entity(confirm).contains::<bevy::ui::InteractionDisabled>());
        assert_eq!(
            app.world().entity(summary).get::<bevy::prelude::Text>().unwrap().0,
            "Selected: demo.m3u8"
        );
        assert_eq!(
            app.world().entity(summary).get::<bevy::prelude::Visibility>().unwrap(),
            &bevy::prelude::Visibility::Inherited
        );
    }
}
