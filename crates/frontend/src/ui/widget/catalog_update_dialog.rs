//! A live review session for current catalog operations; no persistent inbox.

mod controls;
mod inbox;
pub(crate) use inbox::menu_button as metadata_updates_menu_button;
mod library_actions;
mod library_dialog;
mod metadata;
mod presentation;
mod review;
mod target_panel;
pub(crate) use controls::subscription_auto_update_control;
pub(crate) use library_actions::{
    library_details_button, open_folder_library_actions, open_remote_library_actions, remote_library_actions,
};
pub(crate) use library_dialog::local as open_local_library_dialog;
use metadata::metadata_value;
use ui_widget::design_system as ds;

use std::collections::{HashMap, HashSet, VecDeque};

use bevy::{ecs::world::CommandQueue, prelude::*, ui_widgets::observe};
use lianyin_share::structs::{
    catalog_metadata::{
        CatalogGroupChoice, CatalogMetadata, CatalogMetadataDifference, CatalogUpdateCounts, CatalogUpdateDecision,
        CatalogUpdateFailedScope, CatalogUpdateFailedScopeKind, CatalogUpdateFailure, CatalogUpdatePhase,
        CatalogUpdateTarget, CatalogUpdateView, MetadataGroup,
    },
    invoke::{
        CancelCatalogUpdateInvoke, DecideCatalogUpdateInvoke, EnsureCoversInvoke, FetchRemoteCoversInvoke,
        GetCatalogUpdateInvoke, InvokeSenderTrait, RetryCatalogUpdateInvoke, StartCatalogUpdateInvoke,
    },
    music::{ArtistCredit, CatalogIdentifier, CatalogIdentifierKind, MusicId},
};
use ui_widget::{TapActivate, ThemeTextColor, tokens};

use crate::{
    i18n::I18n,
    plugin::{AsyncTask, svg_icon::ResSvgIcons},
    ui::{
        popup::PopupLayer,
        ui_event::{CatalogUpdateChanged, WarningEvent},
    },
};

#[derive(Event)]
pub(crate) struct StartCatalogUpdate(pub CatalogUpdateTarget);

#[derive(Event)]
pub(crate) struct PresentCatalogUpdate(pub CatalogUpdateView);

#[derive(Event)]
pub(crate) struct OpenCatalogUpdate(pub CatalogUpdateTarget);

#[derive(Event)]
struct ShowCatalogUpdate(CatalogUpdateTarget);

/// Every saved catalog scope hands its original initial operation to the same
/// consumer. Emit revisions win over late initial replies.
pub(crate) fn present_initial_update(world: &mut World, update: lianyin_share::structs::invoke::CatalogInitialUpdate) {
    match update {
        lianyin_share::structs::invoke::CatalogInitialUpdate::Started(view) => {
            world.trigger(PresentCatalogUpdate(view))
        }
        lianyin_share::structs::invoke::CatalogInitialUpdate::Existing => {}
        lianyin_share::structs::invoke::CatalogInitialUpdate::StartFailed => {
            world.commands().trigger(WarningEvent {
                i18n_key: "catalog-update-created-not-started".into(),
                args: Default::default(),
            });
        }
    }
}

/// Runtime projections own received operations independently of a visible review.
#[derive(Resource, Default)]
struct CatalogUpdateUi {
    session: Option<String>,
    selected: Option<CatalogUpdateTarget>,
    opening: Option<String>,
    operations: VecDeque<CatalogUpdateView>,
    // Dirty invalidates the eventual summary, not the ongoing comparison.
    superseded: HashSet<String>,
    closed: VecDeque<String>,
    track_index: usize,
    busy: HashSet<String>,
    drafts: HashMap<String, (u64, Vec<CatalogGroupChoice>)>,
    starting: HashSet<CatalogUpdateTarget>,
    stopping: HashSet<String>,
    removed_libraries: HashSet<String>,
    requested_covers: Option<(String, lianyin_share::structs::music::MusicId, [String; 4])>,
}

impl CatalogUpdateUi {
    fn target_removed(&self, target: &CatalogUpdateTarget) -> bool {
        matches!(target, CatalogUpdateTarget::Library(id) if self.removed_libraries.contains(id))
    }

    fn receive(&mut self, view: CatalogUpdateView) -> bool {
        if self.target_removed(&view.target) {
            return false;
        }
        if self.closed.contains(&view.operation_id) {
            return false;
        }
        if ended(view.phase) && self.superseded.contains(&view.operation_id) {
            self.operations
                .retain(|current| current.operation_id != view.operation_id);
            self.retire(view.operation_id);
            return false;
        }
        if let Some(current) = self
            .operations
            .iter_mut()
            .find(|current| current.operation_id == view.operation_id)
        {
            if view.request_id == current.request_id
                && view.target == current.target
                && view.revision > current.revision
            {
                if self.selected.as_ref() == Some(&view.target) {
                    self.track_index = current
                        .differences
                        .get(self.track_index)
                        .and_then(|selected| {
                            view.differences
                                .iter()
                                .position(|next| next.remote_music_id == selected.remote_music_id)
                        })
                        .unwrap_or(usize::MAX);
                }
                if let Some((revision, choices)) = self.drafts.get_mut(&view.operation_id) {
                    if *revision == current.revision {
                        choices.retain(|choice| {
                            let old = current
                                .differences
                                .iter()
                                .find(|difference| difference.remote_music_id == choice.remote_music_id);
                            let next = view
                                .differences
                                .iter()
                                .find(|difference| difference.remote_music_id == choice.remote_music_id);
                            old.zip(next).is_some_and(|(old, next)| {
                                old.current == next.current
                                    && old.incoming == next.incoming
                                    && next.groups.iter().any(|group| group.group == choice.group)
                            })
                        });
                    } else {
                        choices.clear();
                    }
                    *revision = view.revision;
                }
                *current = view;
            }
            return false;
        }
        // Backend operation IDs are UUIDv7: an older operation's initial reply
        // must not replace the newer operation already observed for this target.
        if self
            .operations
            .iter()
            .filter(|current| current.target == view.target)
            .any(|current| {
                uuid::Uuid::parse_str(&current.operation_id)
                    .ok()
                    .zip(uuid::Uuid::parse_str(&view.operation_id).ok())
                    .is_some_and(|(current, incoming)| incoming < current)
            })
        {
            return false;
        }
        let replaced: Vec<_> = self
            .operations
            .iter()
            .filter(|current| current.target == view.target)
            .map(|current| current.operation_id.clone())
            .collect();
        for id in replaced {
            self.retire(id);
        }
        self.operations.retain(|current| current.target != view.target);
        if self.selected.as_ref() == Some(&view.target) {
            self.track_index = usize::MAX;
        }
        self.operations.push_back(view);
        while self.operations.iter().filter(|view| ended(view.phase)).count() > 32 {
            let Some(index) = self
                .operations
                .iter()
                .position(|view| ended(view.phase) && self.selected.as_ref() != Some(&view.target))
            else {
                break;
            };
            if let Some(view) = self.operations.remove(index) {
                self.retire(view.operation_id);
            }
        }
        true
    }

    fn current(&self) -> Option<&CatalogUpdateView> {
        let target = self.selected.as_ref()?;
        self.operations.iter().find(|view| &view.target == target)
    }

    fn retire(&mut self, id: String) {
        self.superseded.remove(&id);
        self.drafts.remove(&id);
        self.closed.push_back(id);
        while self.closed.len() > 32 {
            self.closed.pop_front();
        }
    }

    fn discard_operations(&mut self, mut discard: impl FnMut(&CatalogUpdateView) -> bool) {
        let mut retired = Vec::new();
        self.operations.retain(|view| {
            if discard(view) {
                retired.push(view.operation_id.clone());
                false
            } else {
                true
            }
        });
        for id in retired {
            self.retire(id);
        }
    }

    fn source_changed(&mut self, targets: &[CatalogUpdateTarget]) {
        self.discard_operations(|view| targets.contains(&view.target) && ended(view.phase));
        for view in &self.operations {
            if targets.contains(&view.target) {
                self.superseded.insert(view.operation_id.clone());
            }
        }
    }
}

#[derive(Component)]
struct CatalogUpdateDialogState {
    session: String,
}

#[derive(Component, Clone, PartialEq, Eq)]
struct ReviewRenderKey {
    operation: String,
    revision: u64,
    track: usize,
    busy: bool,
    draft: Vec<CatalogGroupChoice>,
}

#[derive(Event, Clone)]
struct CatalogDialogAction {
    session: String,
    operation_id: String,
    revision: u64,
    action: ReviewAction,
}

#[derive(Clone)]
enum ReviewAction {
    Decide(CatalogUpdateDecision),
    Choose(CatalogGroupChoice),
    SubmitTrack(MusicId),
    Select(usize),
    Stop,
    Next,
    Retry,
}

pub(crate) struct CatalogUpdateDialogPlugin;
impl Plugin for CatalogUpdateDialogPlugin {
    fn build(&self, app: &mut App) {
        inbox::register(app);
        app.init_resource::<CatalogUpdateUi>()
            .add_observer(on_start)
            .add_observer(on_present)
            .add_observer(on_open)
            .add_observer(on_show)
            .add_observer(on_changed)
            .add_observer(on_action)
            .add_observer(on_removed)
            .add_observer(on_stop)
            .add_observer(on_catalog_scope_changed)
            .add_observer(library_dialog::on_scope_changed)
            .add_observer(library_dialog::on_update_settled)
            .add_observer(target_panel::on_source_changed)
            .add_systems(
                Update,
                (
                    render_dialog,
                    library_dialog::initialize,
                    library_dialog::sync_visibility,
                    target_panel::initialize,
                    target_panel::refresh,
                    presentation::adapt_windows,
                    controls::initialize_controls,
                    initialize_target_status,
                    refresh_target_status,
                ),
            );
    }
}

fn on_start(event: On<StartCatalogUpdate>, mut commands: Commands, mut ui: ResMut<CatalogUpdateUi>) {
    let target = event.0.clone();
    if ui.target_removed(&target)
        || ui.starting.contains(&target)
        || ui
            .operations
            .iter()
            .any(|view| view.target == target && !ended(view.phase))
    {
        return;
    }
    ui.starting.insert(target.clone());
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .start_catalog_update(StartCatalogUpdateInvoke {
                target: target.clone(),
                request_id: uuid::Uuid::now_v7().to_string(),
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if let Some(mut ui) = world.get_resource_mut::<CatalogUpdateUi>() {
                ui.starting.remove(&target);
            }
            match result {
                Ok(view) => world.trigger(PresentCatalogUpdate(view)),
                Err(error) => {
                    tracing::warn!(error = %error, "catalog update could not start");
                    warn_ui(world);
                }
            }
        });
        Ok(cq)
    }));
}

fn on_present(event: On<PresentCatalogUpdate>, mut ui: ResMut<CatalogUpdateUi>) {
    ui.receive(event.0.clone());
}

fn on_changed(event: On<CatalogUpdateChanged>, mut ui: ResMut<CatalogUpdateUi>) {
    ui.receive(event.0.clone());
}

fn on_open(event: On<OpenCatalogUpdate>, mut commands: Commands, mut ui: ResMut<CatalogUpdateUi>) {
    let target = event.0.clone();
    if ui.target_removed(&target) {
        return;
    }
    let request = uuid::Uuid::now_v7().to_string();
    ui.opening = Some(request.clone());
    let before_read = ui
        .operations
        .iter()
        .find(|view| view.target == target)
        .map(|view| (view.operation_id.clone(), view.revision));
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .get_catalog_update(GetCatalogUpdateInvoke { target: target.clone() })
            .await;
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| match result {
            Ok(view) => {
                if let Some(view) = view {
                    world.trigger(PresentCatalogUpdate(view));
                } else if let Some(mut ui) = world.get_resource_mut::<CatalogUpdateUi>() {
                    let current = ui
                        .operations
                        .iter()
                        .find(|view| view.target == target)
                        .map(|view| (view.operation_id.clone(), view.revision));
                    if current == before_read {
                        ui.discard_operations(|view| view.target == target);
                    }
                }
                let show = world
                    .get_resource::<CatalogUpdateUi>()
                    .is_some_and(|ui| ui.opening.as_deref() == Some(&request));
                if show {
                    world.trigger(ShowCatalogUpdate(target));
                }
            }
            Err(error) => {
                tracing::warn!(error = %error, "catalog update snapshot failed");
                warn_ui(world);
            }
        });
        Ok(queue)
    }));
}

fn on_show(
    event: On<ShowCatalogUpdate>,
    mut commands: Commands,
    mut ui: ResMut<CatalogUpdateUi>,
    popup: Query<Entity, With<PopupLayer>>,
    icons: Res<ResSvgIcons>,
    i18n: Res<I18n>,
) {
    let Ok(layer) = popup.single() else {
        return;
    };
    if ui.target_removed(&event.0) {
        return;
    }
    if let Some(session) = ui.session.take() {
        close_review_session(&mut commands, session);
    }
    ui.selected = Some(event.0.clone());
    ui.track_index = usize::MAX;
    ui.requested_covers = None;
    ui.opening = None;
    let session = uuid::Uuid::now_v7().to_string();
    ui.session = Some(session.clone());
    let (_, parts) = presentation::window(&mut commands, layer, 600.0);
    let title = i18n.t("catalog-update-review-title");
    let close = i18n.t("close");
    let header_icons = icons.icons.clone();
    commands
        .entity(parts.header)
        .insert(Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
            presentation::header(parent, title, String::new(), None, header_icons, close);
        })));
    commands
        .entity(parts.body)
        .insert((CatalogUpdateDialogState { session }, parts));
}

fn close_review_session(commands: &mut Commands, session: String) {
    commands.queue(move |world: &mut World| {
        let roots: Vec<_> = world
            .query::<(Entity, &CatalogUpdateDialogState)>()
            .iter(world)
            .filter(|(_, state)| state.session == session)
            .map(|(entity, _)| entity)
            .collect();
        for entity in roots {
            world.trigger(ui_widget::RequestDialogClose { entity });
        }
    });
}

#[derive(Event)]
pub(crate) struct StopCatalogUpdate(String, CatalogUpdateTarget);

pub(crate) fn cancel_task(operation_id: String, target: CatalogUpdateTarget) -> StopCatalogUpdate {
    StopCatalogUpdate(operation_id, target)
}

fn on_stop(event: On<StopCatalogUpdate>, mut ui: ResMut<CatalogUpdateUi>, mut commands: Commands) {
    let id = event.0.clone();
    if ui
        .operations
        .iter()
        .any(|view| view.operation_id == id && ended(view.phase))
        || ui.busy.contains(&id)
        || ui.stopping.contains(&id)
        || ui.closed.contains(&id)
        || matches!(&event.1, CatalogUpdateTarget::Library(id) if ui.removed_libraries.contains(id))
    {
        return;
    }
    let target = event.1.clone();
    ui.stopping.insert(id.clone());
    ui.busy.insert(id.clone());
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .cancel_catalog_update(CancelCatalogUpdateInvoke {
                operation_id: id.clone(),
            })
            .await;
        // Not found or a transport error is not evidence that this target stopped.
        let current = if !matches!(&result, Ok(Some(_))) {
            Some(
                ivk.get_catalog_update(GetCatalogUpdateInvoke { target: target.clone() })
                    .await,
            )
        } else {
            None
        };
        let mut queue = CommandQueue::default();
        queue.push(move |world: &mut World| {
            if let Some(mut ui) = world.get_resource_mut::<CatalogUpdateUi>() {
                ui.stopping.remove(&id);
                ui.busy.remove(&id);
            }
            match result {
                Ok(Some(view)) => world.trigger(CatalogUpdateChanged(view)),
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(%error, "catalog update could not stop; rechecked current target");
                    warn_ui(world);
                }
            }
            match current {
                Some(Ok(Some(view))) => world.trigger(CatalogUpdateChanged(view)),
                Some(Ok(None)) => {
                    if let Some(mut ui) = world.get_resource_mut::<CatalogUpdateUi>() {
                        ui.discard_operations(|view| view.target == target && view.operation_id == id);
                    }
                }
                Some(Err(error)) => tracing::warn!(%error, "catalog stop status refresh failed"),
                None => {}
            }
        });
        Ok(queue)
    }));
}

/// Local IDs are immutable across removal/re-add. Retiring them also fences late
/// start/read replies which otherwise could resurrect a removed comparison.
fn forget_library_targets(world: &mut World, library_ids: &HashSet<String>) {
    let removed =
        |target: &CatalogUpdateTarget| matches!(target, CatalogUpdateTarget::Library(id) if library_ids.contains(id));
    let session = if let Some(mut ui) = world.get_resource_mut::<CatalogUpdateUi>() {
        ui.removed_libraries.extend(library_ids.iter().cloned());
        ui.discard_operations(|view| removed(&view.target));
        ui.starting.retain(|target| !removed(target));
        if ui.selected.as_ref().is_some_and(removed) {
            ui.session.clone()
        } else {
            None
        }
    } else {
        None
    };
    inbox::forget_library_targets(world, library_ids);
    crate::ui::view::library::root_scan_controls::forget_library_targets(world, library_ids);
    if let Some(session) = session {
        close_review_session(&mut world.commands(), session);
    }
}

fn on_catalog_scope_changed(event: On<crate::ui::ui_event::CatalogScopeChanged>, mut commands: Commands) {
    let ids: HashSet<String> = event.0.removed_library_ids.iter().cloned().collect();
    if ids.is_empty() {
        return;
    }
    commands.queue(move |world: &mut World| forget_library_targets(world, &ids));
}

fn warn_ui(world: &mut World) {
    world.commands().trigger(WarningEvent {
        i18n_key: "catalog-update-error".to_string(),
        args: Default::default(),
    });
}

fn on_removed(
    event: On<Remove<CatalogUpdateDialogState>>,
    states: Query<&CatalogUpdateDialogState>,
    mut ui: ResMut<CatalogUpdateUi>,
) {
    let Ok(state) = states.get(event.entity) else {
        return;
    };
    if ui.session.as_deref() != Some(&state.session) {
        return;
    }
    ui.session = None;
    ui.track_index = 0;
    ui.requested_covers = None;
    ui.selected = None;
    ui.opening = None;
}

fn on_action(
    event: On<CatalogDialogAction>,
    mut ui: ResMut<CatalogUpdateUi>,
    mut commands: Commands,
    roots: Query<(Entity, &CatalogUpdateDialogState)>,
) {
    let Some(view) = ui.current() else {
        return;
    };
    if ui.session.as_deref() != Some(&event.session)
        || view.operation_id != event.operation_id
        || view.revision != event.revision
        || (ui.busy.contains(&view.operation_id)
            && !matches!(&event.action, ReviewAction::Next | ReviewAction::Select(usize::MAX)))
    {
        return;
    }
    if matches!(&event.action, ReviewAction::Select(_)) {
        for (root, state) in &roots {
            if state.session == event.session {
                commands.entity(root).insert(ScrollPosition::default());
            }
        }
    }
    match &event.action {
        ReviewAction::Choose(choice) => {
            if view.phase != CatalogUpdatePhase::Reviewing
                || !view.differences.iter().any(|difference| {
                    difference.remote_music_id == choice.remote_music_id
                        && difference.groups.iter().any(|group| group.group == choice.group)
                })
            {
                return;
            }
            let operation = view.operation_id.clone();
            let revision = view.revision;
            let draft = ui.drafts.entry(operation).or_insert_with(|| (revision, Vec::new()));
            if draft.0 != revision {
                *draft = (revision, Vec::new());
            }
            draft
                .1
                .retain(|current| current.remote_music_id != choice.remote_music_id || current.group != choice.group);
            draft.1.push(choice.clone());
        }
        ReviewAction::SubmitTrack(id) => {
            let Some(difference) = view
                .differences
                .iter()
                .find(|difference| difference.remote_music_id == *id)
            else {
                return;
            };
            let Some((revision, draft)) = ui.drafts.get(&view.operation_id) else {
                return;
            };
            if *revision != view.revision || difference.groups.is_empty() {
                return;
            }
            let choices: Vec<_> = difference
                .groups
                .iter()
                .filter_map(|group| {
                    draft
                        .iter()
                        .find(|choice| choice.remote_music_id == *id && choice.group == group.group)
                        .cloned()
                })
                .collect();
            if choices.len() != difference.groups.len() {
                return;
            }
            commands.trigger(CatalogDialogAction {
                action: ReviewAction::Decide(CatalogUpdateDecision::Groups(choices)),
                ..(*event).clone()
            });
        }
        ReviewAction::Select(index) => {
            ui.track_index = *index;
        }
        ReviewAction::Stop => {
            commands.trigger(cancel_task(view.operation_id.clone(), view.target.clone()));
        }
        ReviewAction::Next => {
            if let Some(session) = ui.session.clone() {
                close_review_session(&mut commands, session);
            }
        }
        ReviewAction::Retry => {
            if view.phase != CatalogUpdatePhase::Finished || view.failed_scopes.is_empty() {
                return;
            }
            let old_id = view.operation_id.clone();
            let session = event.session.clone();
            ui.busy.insert(old_id.clone());
            commands.trigger(AsyncTask::spawn(async move |ivk| {
                let result = ivk
                    .retry_catalog_update(RetryCatalogUpdateInvoke {
                        operation_id: old_id.clone(),
                        request_id: uuid::Uuid::now_v7().to_string(),
                    })
                    .await;
                let mut cq = CommandQueue::default();
                cq.push(move |world: &mut World| {
                    if let Some(mut ui) = world.get_resource_mut::<CatalogUpdateUi>() {
                        let visible = ui.session.as_deref() == Some(&session);
                        ui.busy.remove(&old_id);
                        if result.is_ok() {
                            ui.operations.retain(|view| view.operation_id != old_id);
                            ui.retire(old_id);
                            if visible {
                                ui.track_index = usize::MAX;
                                ui.requested_covers = None;
                            }
                        }
                    }
                    match result {
                        Ok(view) => world.trigger(PresentCatalogUpdate(view)),
                        Err(error) => {
                            tracing::debug!(error = %error, "catalog retry unavailable");
                            world.commands().trigger(WarningEvent {
                                i18n_key: "catalog-update-retry-unavailable".to_string(),
                                args: Default::default(),
                            });
                        }
                    }
                });
                Ok(cq)
            }));
        }
        ReviewAction::Decide(decision) => {
            if view.phase != CatalogUpdatePhase::Reviewing {
                return;
            }
            let params = DecideCatalogUpdateInvoke {
                operation_id: view.operation_id.clone(),
                view_revision: view.revision,
                decision: decision.clone(),
            };
            let session = event.session.clone();
            let operation_id = view.operation_id.clone();
            ui.busy.insert(operation_id.clone());
            commands.trigger(AsyncTask::spawn(async move |ivk| {
                let result = ivk.decide_catalog_update(params).await;
                let mut cq = CommandQueue::default();
                cq.push(move |world: &mut World| {
                    let Some(mut ui) = world.get_resource_mut::<CatalogUpdateUi>() else {
                        return;
                    };
                    ui.busy.remove(&operation_id);
                    let visible = ui.session.as_deref() == Some(&session);
                    drop(ui);
                    match result {
                        Ok(view) => {
                            let hide = visible && view.phase != CatalogUpdatePhase::Reviewing;
                            world.trigger(CatalogUpdateChanged(view));
                            if hide {
                                close_review_session(&mut world.commands(), session);
                            }
                        }
                        Err(error) => {
                            tracing::warn!(error = %error, "catalog choice could not be committed");
                            warn_ui(world);
                        }
                    }
                });
                Ok(cq)
            }));
        }
    }
}

#[derive(Component)]
pub(crate) struct CatalogTargetStatus {
    target: CatalogUpdateTarget,
    fallback: String,
    source: Option<lianyin_share::structs::sharing::ContentSource>,
}

pub(crate) fn target_status(
    target: CatalogUpdateTarget,
    source: Option<lianyin_share::structs::sharing::ContentSource>,
    i18n: &I18n,
) -> impl Bundle {
    let fallback = target_fallback(source.as_ref(), i18n);
    (
        CatalogTargetStatus {
            target,
            fallback: fallback.clone(),
            source,
        },
        Text::new(fallback),
        TextFont {
            font_size: bevy::text::FontSize::Px(12.0),
            ..default()
        },
        ThemeTextColor(tokens::TEXT_SECONDARY),
    )
}

fn operation_status_is_current(
    view: &CatalogUpdateView,
    source: Option<&lianyin_share::structs::sharing::ContentSource>,
) -> bool {
    use lianyin_share::structs::sharing::{AvailabilityState, ContentSyncState, FavoriteSourceState};
    if !ended(view.phase) {
        return true;
    }
    let Some(source) = source else { return true };
    if source.source_state == FavoriteSourceState::SourceDeleted {
        return false;
    }
    if view.failure == Some(CatalogUpdateFailure::SourceUnavailable)
        && source.availability_state != AvailabilityState::SourceOffline
    {
        return false;
    }
    !(view.phase == CatalogUpdatePhase::Finished
        && view.counts.failed == 0
        && view.enumeration_complete
        && source.content_sync_state != ContentSyncState::Synced)
}

fn target_fallback(source: Option<&lianyin_share::structs::sharing::ContentSource>, i18n: &I18n) -> String {
    use lianyin_share::structs::sharing::{
        AvailabilityState, ContentSyncState, FavoriteAccessState, FavoriteSourceState, SubscriptionState,
    };
    let key = match source {
        Some(source) if source.source_state == FavoriteSourceState::SourceDeleted => {
            "musiclist-favorite-source-deleted"
        }
        Some(source) if source.source_state == FavoriteSourceState::NotShared => "musiclist-favorite-not-shared",
        Some(source) if source.access_state == FavoriteAccessState::AccessRevoked => {
            "musiclist-favorite-access-revoked"
        }
        Some(source) if source.access_state == FavoriteAccessState::PermissionDenied => {
            "musiclist-favorite-permission-denied"
        }
        Some(source) if source.availability_state == AvailabilityState::SourceOffline => {
            "musiclist-sync-source-offline"
        }
        Some(source) if source.subscription_state == SubscriptionState::PendingSubscribe => {
            "catalog-update-registration-pending"
        }
        Some(source) if source.content_sync_state == ContentSyncState::SyncFailed => "catalog-update-partial",
        Some(source) if source.content_sync_state == ContentSyncState::Dirty => "catalog-update-pending",
        Some(_) => "catalog-update-finished-short",
        _ => "catalog-update-ready",
    };
    i18n.t(key)
}

/// Refresh the retained card's persisted fallback without replacing operation facts.
pub(crate) fn refresh_target_source(
    world: &mut World,
    entity: Entity,
    source: Option<&lianyin_share::structs::sharing::ContentSource>,
    i18n: &I18n,
) {
    let Some(status) = world.get::<CatalogTargetStatus>(entity) else {
        return;
    };
    let fallback = target_fallback(source, i18n);
    if status.fallback != fallback || status.source.as_ref() != source {
        if let Some(mut status) = world.get_mut::<CatalogTargetStatus>(entity) {
            status.fallback = fallback;
            status.source = source.cloned();
        }
    }
}

fn initialize_target_status(
    controls: Query<&CatalogTargetStatus, Added<CatalogTargetStatus>>,
    ui: Res<CatalogUpdateUi>,
    mut commands: Commands,
) {
    let mut targets = Vec::new();
    for control in &controls {
        if !targets.contains(&control.target) {
            targets.push(control.target.clone());
        }
    }
    for target in targets {
        let before_read = ui
            .operations
            .iter()
            .find(|view| view.target == target)
            .map(|view| (view.operation_id.clone(), view.revision));
        commands.trigger(AsyncTask::spawn(async move |ivk| {
            let result = ivk
                .get_catalog_update(GetCatalogUpdateInvoke { target: target.clone() })
                .await;
            let mut queue = CommandQueue::default();
            queue.push(move |world: &mut World| match result {
                Ok(Some(view)) => world.trigger(PresentCatalogUpdate(view)),
                Ok(None) => {
                    let mut ui = world.resource_mut::<CatalogUpdateUi>();
                    let current = ui
                        .operations
                        .iter()
                        .find(|view| view.target == target)
                        .map(|view| (view.operation_id.clone(), view.revision));
                    if current == before_read {
                        ui.discard_operations(|view| view.target == target && ended(view.phase));
                    }
                }
                Err(error) => tracing::debug!(error = %error, "catalog status read unavailable"),
            });
            Ok(queue)
        }));
    }
}

fn refresh_target_status(
    ui: Res<CatalogUpdateUi>,
    i18n: Res<I18n>,
    mut controls: Query<(&CatalogTargetStatus, &mut Text)>,
) {
    for (control, mut text) in &mut controls {
        let value = ui
            .operations
            .iter()
            .find(|view| view.target == control.target && operation_status_is_current(view, control.source.as_ref()))
            .map(|view| {
                i18n.t(match view.phase {
                    CatalogUpdatePhase::Fetching => "catalog-update-fetching",
                    CatalogUpdatePhase::Reviewing => "catalog-update-reviewing",
                    CatalogUpdatePhase::Finished if view.counts.failed > 0 || !view.enumeration_complete => {
                        "catalog-update-partial"
                    }
                    CatalogUpdatePhase::Finished => "catalog-update-finished",
                    CatalogUpdatePhase::Aborted => "catalog-update-aborted",
                })
            })
            .unwrap_or_else(|| control.fallback.clone());
        if text.0 != value {
            text.0 = value;
        }
    }
}

fn failure_key(failure: CatalogUpdateFailure) -> &'static str {
    match failure {
        CatalogUpdateFailure::SourceUnavailable => "catalog-update-source-unavailable",
        CatalogUpdateFailure::SourceChanged => "catalog-update-source-changed",
        CatalogUpdateFailure::FetchFailed => "catalog-update-fetch-failed",
        CatalogUpdateFailure::PublishFailed => "catalog-update-publish-failed",
        CatalogUpdateFailure::Cancelled => "catalog-update-cancelled",
    }
}

fn ended(phase: CatalogUpdatePhase) -> bool {
    matches!(phase, CatalogUpdatePhase::Finished | CatalogUpdatePhase::Aborted)
}

struct ReviewPanel {
    action: CatalogDialogAction,
    display_name: String,
    phase: CatalogUpdatePhase,
    counts: CatalogUpdateCounts,
    complete: bool,
    failed: bool,
    failure: Option<CatalogUpdateFailure>,
    failed_scopes: Vec<CatalogUpdateFailedScope>,
    difference: Option<CatalogMetadataDifference>,
    track_position: usize,
    track_count: usize,
    tracks: Vec<CatalogMetadataDifference>,
    drafts: Vec<CatalogGroupChoice>,
    busy: bool,
}

fn render_dialog(
    mut ui: ResMut<CatalogUpdateUi>,
    roots: Query<(
        Entity,
        Ref<CatalogUpdateDialogState>,
        &presentation::WindowParts,
        Option<&ReviewRenderKey>,
    )>,
    i18n: Res<I18n>,
    icons: Res<ResSvgIcons>,
    mut commands: Commands,
) {
    let changed = ui.is_changed();
    if !roots
        .iter()
        .any(|(_, state, ..)| ui.session.as_deref() == Some(&state.session) && (changed || state.is_added()))
    {
        return;
    }
    let Some(view) = ui.current() else {
        for (root, state, _parts, _rendered) in &roots {
            if ui.session.as_deref() != Some(&state.session) || (!changed && !state.is_added()) {
                continue;
            }
            let Some(target) = ui.selected.clone() else {
                continue;
            };
            let label = i18n.t("catalog-update-action");
            let message = i18n.t("catalog-update-no-current");
            commands.entity(root).despawn_children().with_children(move |parent| {
                parent.spawn((
                    Text::new(message),
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    ThemeTextColor(tokens::TEXT_PRIMARY),
                ));
                parent.spawn((
                    ds::labelled_button(label, ds::ButtonKind::Secondary, None),
                    observe(move |_: On<TapActivate>, mut commands: Commands| {
                        commands.trigger(StartCatalogUpdate(target.clone()));
                    }),
                ));
            });
        }
        return;
    };
    if ui.session.is_none() {
        return;
    }
    let index = ui.track_index;
    let cover_request = view
        .differences
        .get(index)
        .filter(|difference| {
            difference
                .groups
                .iter()
                .any(|group| group.group == MetadataGroup::Covers)
        })
        .map(|difference| {
            (
                &view.operation_id,
                &difference.music_id,
                [
                    difference.current.meta.cover_hash.as_str(),
                    difference.current.meta.album_cover_hash.as_str(),
                    difference.incoming.meta.cover_hash.as_str(),
                    difference.incoming.meta.album_cover_hash.as_str(),
                ],
            )
        });
    let requested = ui
        .requested_covers
        .as_ref()
        .map(|(operation, music, hashes)| (operation, music, hashes.each_ref().map(String::as_str)));
    if cover_request != requested {
        if let Some((_, _, hashes)) = &cover_request {
            let endpoint_id = ui.current().and_then(|view| match &view.source {
                lianyin_share::structs::catalog_metadata::CatalogUpdateSource::Peer { endpoint_id } => {
                    Some(endpoint_id.clone())
                }
                _ => None,
            });
            let current: Vec<_> = hashes[..2]
                .iter()
                .filter(|hash| !hash.is_empty())
                .map(|hash| (*hash).to_owned())
                .collect();
            let incoming: Vec<_> = hashes[2..]
                .iter()
                .filter(|hash| !hash.is_empty())
                .map(|hash| (*hash).to_owned())
                .collect();
            commands.trigger(AsyncTask::spawn(async move |ivk| {
                let _ = ivk
                    .ensure_covers(EnsureCoversInvoke {
                        cover_hashes: current,
                        ..Default::default()
                    })
                    .await;
                if let Some(endpoint_id) = endpoint_id {
                    let _ = ivk
                        .fetch_remote_covers(FetchRemoteCoversInvoke {
                            endpoint_id,
                            cover_hashes: incoming,
                        })
                        .await;
                }
                Ok(CommandQueue::default())
            }));
        }
        ui.requested_covers = cover_request
            .map(|(operation, music, hashes)| (operation.clone(), music.clone(), hashes.map(str::to_owned)));
    }
    let Some(view) = ui.current() else {
        return;
    };
    for (root, state, parts, rendered) in &roots {
        if ui.session.as_deref() != Some(&state.session) || (!changed && !state.is_added()) {
            continue;
        }
        let key = ReviewRenderKey {
            operation: view.operation_id.clone(),
            revision: view.revision,
            track: ui.track_index,
            busy: ui.busy.contains(&view.operation_id),
            draft: ui
                .drafts
                .get(&view.operation_id)
                .filter(|(revision, _)| *revision == view.revision)
                .map(|(_, choices)| choices.clone())
                .unwrap_or_default(),
        };
        if rendered.is_some_and(|rendered| *rendered == key) {
            continue;
        }
        let controls_only = rendered.is_some_and(|rendered| {
            rendered.operation == key.operation && rendered.revision == key.revision && rendered.track == key.track
        });
        let panel = ReviewPanel {
            action: CatalogDialogAction {
                session: state.session.clone(),
                operation_id: view.operation_id.clone(),
                revision: view.revision,
                action: ReviewAction::Next,
            },
            display_name: view.display_name.clone(),
            phase: view.phase,
            counts: view.counts.clone(),
            complete: view.enumeration_complete,
            failed: view.counts.failed > 0,
            failure: view.failure,
            failed_scopes: view.failed_scopes.clone(),
            difference: view.differences.get(ui.track_index).cloned(),
            track_position: ui.track_index,
            track_count: view.differences.len(),
            tracks: if controls_only || view.differences.get(ui.track_index).is_some() {
                Vec::new()
            } else {
                view.differences.clone()
            },
            drafts: ui
                .drafts
                .get(&view.operation_id)
                .filter(|(revision, _)| *revision == view.revision)
                .map(|(_, choices)| choices.clone())
                .unwrap_or_default(),
            busy: ui.busy.contains(&view.operation_id),
        };
        let i18n = i18n.clone();
        let icons = icons.icons.clone();
        let parts = *parts;
        commands.queue(move |world: &mut World| {
            let valid = world
                .get::<CatalogUpdateDialogState>(root)
                .is_some_and(|state| state.session == panel.action.session);
            let current = world.get_resource::<CatalogUpdateUi>().is_some_and(|ui| {
                ui.current().is_some_and(|view| {
                    view.operation_id == panel.action.operation_id && view.revision == panel.action.revision
                })
            });
            if !valid || !current {
                return;
            }
            if controls_only {
                review::refresh_controls(world, parts.root, &panel, &i18n);
                world.entity_mut(root).insert(key);
                return;
            }
            if let Some(container) = world.get::<ChildOf>(parts.header).map(|parent| parent.parent()) {
                if let Some(mut node) = world.get_mut::<Node>(container) {
                    node.width = Val::Px(if ended(panel.phase) { 480.0 } else { 600.0 });
                }
            }
            world.entity_mut(root).insert(key);
            for entity in [parts.header, parts.body, parts.footer] {
                world.entity_mut(entity).despawn_children();
            }
            world
                .entity_mut(parts.header)
                .with_children(|parent| review::header(parent, &panel, &i18n, icons.clone()));
            world
                .entity_mut(parts.body)
                .with_children(|parent| review::body(parent, &panel, &i18n, icons));
            world
                .entity_mut(parts.footer)
                .with_children(|parent| review::footer(parent, &panel, &i18n));
        });
    }
}

#[cfg(test)]
mod tests;
