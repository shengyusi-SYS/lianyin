//! Session-only directory import, sharing the existing dialog/back and content-action owner.
use std::collections::VecDeque;

use bevy::{
    ecs::{spawn::SpawnWith, world::CommandQueue},
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::Activate,
};
use fluent_bundle::FluentArgs;
use lianyin_share::structs::invoke::{
    CancelMusiclistImportDraftInvoke, ConfirmMusiclistImportDraftInvoke, CreateMusiclistImportDraftInvoke,
    CreateMusiclistImportDraftReturn, GetMusiclistInvoke, InvokeSenderTrait, MusiclistImportFile,
    PrepareMusiclistImportFileReturn, ScanMusiclistImportDirectoryInvoke,
};
use ui_widget::{ThemeTextColor, tokens};

use super::{
    MusiclistImportState,
    import_dialog::{DismissMusiclistImportDialog, RequestCloseMusiclistImportDialog},
};
use crate::{
    plugin::AsyncTask,
    ui::{
        popup::PopupLayer,
        view::content_actions::{
            ContentActionOrigin, MusiclistImportDirectorySelected, ReportMusiclistImportActionFailed,
            ReportMusiclistImportActionSucceeded, musiclist_import_origin_is_current,
        },
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Scanning,
    Preparing,
    Preview,
    Confirming,
    Done,
    Closing,
}

#[derive(Clone)]
enum Outcome {
    Prepared(CreateMusiclistImportDraftReturn),
    Failed(String),
    Imported,
    CommitFailed { draft_id: String },
}

#[derive(Clone)]
struct Row {
    path: String,
    outcome: Outcome,
}

pub(super) struct ImportBatch {
    phase: Phase,
    files: VecDeque<MusiclistImportFile>,
    rows: Vec<Row>,
    unreadable: Vec<String>,
    total: usize,
    processed: usize,
    // Failed cleanup remains available to retry; never discard a known hidden draft silently.
    cleanup: Vec<String>,
    cleanup_failed: bool,
}

impl ImportBatch {
    fn new() -> Self {
        Self {
            phase: Phase::Scanning,
            files: VecDeque::new(),
            rows: Vec::new(),
            unreadable: Vec::new(),
            total: 0,
            processed: 0,
            cleanup: Vec::new(),
            cleanup_failed: false,
        }
    }
    fn ready_ids(&self) -> Vec<(usize, String)> {
        self.rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| match &row.outcome {
                Outcome::Prepared(CreateMusiclistImportDraftReturn::Ready { draft_musiclist_id, .. }) => {
                    Some((index, draft_musiclist_id.clone()))
                }
                _ => None,
            })
            .collect()
    }
    fn successful(&self) -> bool {
        self.rows.iter().any(|row| matches!(row.outcome, Outcome::Imported))
    }
    pub(super) fn has_committed_result(&self) -> bool {
        self.successful()
    }
}

#[derive(Component)]
pub(super) struct BatchSummary;
#[derive(Component)]
pub(super) struct BatchRows;
#[derive(Component)]
pub(super) struct BatchConfirm;
#[derive(Component)]
pub(super) struct BatchClose;

pub(super) fn on_directory_selected(
    ev: On<MusiclistImportDirectorySelected>,
    mut commands: Commands,
    mut state: ResMut<MusiclistImportState>,
    layers: Query<Entity, With<PopupLayer>>,
    i18n: Res<crate::i18n::I18n>,
) {
    let origin = ev.origin;
    let Ok(layer) = layers.single() else {
        commands.trigger(ReportMusiclistImportActionFailed(origin));
        return;
    };
    state.action_origin = Some(origin);
    state.batch = Some(ImportBatch::new());
    state.import_dialog_open = true;

    spawn_dialog(&mut commands, layer, &i18n);
    let directory = ev.path.clone();
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .scan_musiclist_import_directory(ScanMusiclistImportDirectoryInvoke { directory })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !current(world, origin)
                || world
                    .resource::<MusiclistImportState>()
                    .batch
                    .as_ref()
                    .is_none_or(|b| b.phase != Phase::Scanning)
            {
                return;
            }
            let mut state = world.resource_mut::<MusiclistImportState>();
            let Some(batch) = state.batch.as_mut() else {
                return;
            };
            match result {
                Ok(scan) => {
                    batch.total = scan.files.len();
                    batch.files = scan.files.into();
                    batch.unreadable = scan.unreadable_paths;
                    batch.phase = Phase::Preparing;
                }
                Err(_) => {
                    batch.rows.push(Row {
                        path: String::new(),
                        outcome: Outcome::Failed("musiclist-import-directory-read-failed".into()),
                    });
                    batch.phase = Phase::Preview;
                }
            }
            advance_prepare(world, origin);
        });
        Ok(cq)
    }));
}

fn current(world: &World, origin: ContentActionOrigin) -> bool {
    musiclist_import_origin_is_current(world, origin)
        && world.resource::<MusiclistImportState>().action_origin == Some(origin)
        && world.resource::<MusiclistImportState>().batch.is_some()
}

fn advance_prepare(world: &mut World, origin: ContentActionOrigin) {
    let mut state = world.resource_mut::<MusiclistImportState>();
    let Some(batch) = state.batch.as_mut() else {
        return;
    };
    if batch.phase != Phase::Preparing {
        return;
    }
    let Some(file) = batch.files.pop_front() else {
        batch.phase = Phase::Preview;
        return;
    };
    world.commands().trigger(prepare_task(file, origin));
}

fn prepare_task(file: MusiclistImportFile, origin: ContentActionOrigin) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .prepare_musiclist_import_file(CreateMusiclistImportDraftInvoke {
                file_path: file.file_path,
            })
            .await;
        let outcome = match result {
            Ok(PrepareMusiclistImportFileReturn::Prepared(result)) => Outcome::Prepared(result),
            Ok(PrepareMusiclistImportFileReturn::Failed { warning_key }) => Outcome::Failed(warning_key),
            Err(_) => Outcome::Failed("musiclist-import-failed".into()),
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !current(world, origin)
                || world
                    .resource::<MusiclistImportState>()
                    .batch
                    .as_ref()
                    .is_none_or(|b| b.phase != Phase::Preparing)
            {
                if let Outcome::Prepared(CreateMusiclistImportDraftReturn::Ready { draft_musiclist_id, .. }) = outcome {
                    world.commands().trigger(cleanup_task(vec![draft_musiclist_id], None));
                }
                return;
            }
            let mut state = world.resource_mut::<MusiclistImportState>();
            if let Some(batch) = state.batch.as_mut() {
                batch.processed += 1;
                batch.rows.push(Row {
                    path: file.relative_path,
                    outcome,
                });
            }
            advance_prepare(world, origin);
        });
        Ok(cq)
    })
}

fn on_confirm(_ev: On<Activate>, mut commands: Commands, mut state: ResMut<MusiclistImportState>) {
    let Some(origin) = state.action_origin else {
        return;
    };
    let Some(batch) = state.batch.as_mut() else {
        return;
    };
    if batch.phase != Phase::Preview || batch.ready_ids().is_empty() {
        return;
    }
    batch.phase = Phase::Confirming;
    batch.processed = 0;
    let ids = batch.ready_ids();
    batch.total = ids.len();
    state.import_confirm_in_flight = true;

    commands.trigger(confirm_task(ids.into(), origin));
}

fn confirm_task(mut ids: VecDeque<(usize, String)>, origin: ContentActionOrigin) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        let Some((index, id)) = ids.pop_front() else {
            return Ok(cq);
        };
        let imported = match ivk
            .confirm_musiclist_import_draft(ConfirmMusiclistImportDraftInvoke {
                musiclist_id: id.clone(),
                override_name: None,
            })
            .await
        {
            Ok(_) => true,
            // The visibility write precedes the return read. Reconcile by the same ID,
            // never by creating another draft or by assuming an error means no commit.
            Err(_) => ivk
                .get_musiclist(GetMusiclistInvoke { id: id.clone() })
                .await
                .is_ok_and(|result| result.music_list.is_visible),
        };
        let cleanup_failed = !imported
            && ivk
                .cancel_musiclist_import_draft(CancelMusiclistImportDraftInvoke {
                    musiclist_id: id.clone(),
                })
                .await
                .is_err();
        cq.push(move |world: &mut World| {
            if !current(world, origin) {
                let mut remaining: Vec<_> = ids.into_iter().map(|(_, id)| id).collect();
                if cleanup_failed {
                    remaining.push(id);
                }
                world.commands().trigger(cleanup_task(remaining, None));
                return;
            }
            let mut state = world.resource_mut::<MusiclistImportState>();
            let Some(batch) = state.batch.as_mut() else {
                return;
            };
            batch.rows[index].outcome = if imported {
                Outcome::Imported
            } else {
                Outcome::CommitFailed { draft_id: id.clone() }
            };
            if cleanup_failed {
                batch.cleanup.push(id);
            }
            batch.processed += 1;
            if ids.is_empty() {
                batch.phase = Phase::Done;
                state.import_confirm_in_flight = false;

                super::observers::refresh_local_musiclists(world);
            } else {
                world.commands().trigger(confirm_task(ids, origin));
            }
        });
        Ok(cq)
    })
}

pub(super) fn close(commands: &mut Commands, state: &mut MusiclistImportState) {
    let Some(batch) = state.batch.as_mut() else {
        return;
    };
    if matches!(batch.phase, Phase::Confirming | Phase::Closing) {
        return;
    }
    let Some(origin) = state.action_origin else {
        return;
    };
    // Stop accepting scan/prepare results while closing: late drafts are
    // cleaned by their task. Completed drafts are owned by the cleanup task below.
    let ids: Vec<_> = batch
        .ready_ids()
        .into_iter()
        .map(|(_, id)| id)
        .chain(batch.cleanup.drain(..))
        .collect();
    batch.phase = Phase::Closing;
    state.import_request_close_in_flight = true;

    commands.trigger(cleanup_task(ids, Some(origin)));
}

pub(super) fn owner_destroyed(commands: &mut Commands, state: &mut MusiclistImportState) {
    if let Some(batch) = state.batch.take() {
        // During confirmation its task owns all remaining IDs, including failures.
        if batch.phase == Phase::Confirming {
            commands.trigger(cleanup_task(batch.cleanup, None));
        } else if batch.phase != Phase::Closing {
            let ids = batch
                .ready_ids()
                .into_iter()
                .map(|(_, id)| id)
                .chain(batch.cleanup)
                .collect();
            commands.trigger(cleanup_task(ids, None));
        }
    }
}

fn cleanup_task(ids: Vec<String>, origin: Option<ContentActionOrigin>) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let mut failed = Vec::new();
        let mut visible = Vec::new();
        for id in ids {
            if ivk
                .cancel_musiclist_import_draft(CancelMusiclistImportDraftInvoke {
                    musiclist_id: id.clone(),
                })
                .await
                .is_err()
            {
                if ivk
                    .get_musiclist(GetMusiclistInvoke { id: id.clone() })
                    .await
                    .is_ok_and(|r| r.music_list.is_visible)
                {
                    visible.push(id);
                } else {
                    failed.push(id);
                }
            }
        }
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(origin) = origin.filter(|origin| current(world, *origin)) else {
                if !failed.is_empty() {
                    tracing::warn!(
                        count = failed.len(),
                        "Import draft cleanup failed; startup cleanup remains available"
                    );
                }
                return;
            };
            let mut state = world.resource_mut::<MusiclistImportState>();
            let Some(batch) = state.batch.as_mut() else {
                return;
            };
            for row in &mut batch.rows {
                if let Outcome::CommitFailed { draft_id } = &row.outcome
                    && visible.contains(draft_id)
                {
                    row.outcome = Outcome::Imported;
                }
            }
            if !failed.is_empty() {
                // Cleaned drafts must not be submitted or cancelled again.
                for row in &mut batch.rows {
                    if matches!(
                        row.outcome,
                        Outcome::Prepared(CreateMusiclistImportDraftReturn::Ready { .. })
                    ) {
                        row.outcome = Outcome::Failed("musiclist-import-batch-cancelled".into());
                    }
                }
                batch.cleanup = failed;
                batch.cleanup_failed = true;
                batch.phase = Phase::Done;
                state.import_request_close_in_flight = false;

                return;
            }
            let success = batch.successful();
            state.batch = None;
            state.action_origin = None;
            state.import_request_close_in_flight = false;
            world.commands().trigger(DismissMusiclistImportDialog);
            if success {
                world.commands().trigger(ReportMusiclistImportActionSucceeded(origin));
            } else {
                world.commands().trigger(ReportMusiclistImportActionFailed(origin));
            }
        });
        Ok(cq)
    })
}

fn spawn_dialog(commands: &mut Commands, layer: Entity, i18n: &crate::i18n::I18n) {
    let slots = super::import_dialog::import_shell(commands, layer);
    commands.entity(slots.header).with_child((
        Node {
            flex_direction: FlexDirection::Column,
            row_gap: px(6),
            ..default()
        },
        children![
            (
                Text::new(i18n.t("musiclist-import-batch-title")),
                bevy_flair::prelude::ClassList::new("ly-dialog-title")
            ),
            (
                BatchSummary,
                Text::new(i18n.t("musiclist-import-batch-scanning")),
                ThemeTextColor(tokens::TEXT_MUTED)
            ),
        ],
    ));
    commands
        .entity(slots.body)
        .insert((BatchRows, Name::new("musiclist_batch_rows")));
    commands.entity(slots.footer).insert(children![
        (
            ui_widget::design_system::labelled_button(
                (i18n.t("close")).into(),
                ui_widget::design_system::ButtonKind::Secondary,
                None
            ),
            (
                BatchClose,
                bevy::ui_widgets::observe(|_: On<Activate>, mut commands: Commands| {
                    commands.trigger(RequestCloseMusiclistImportDialog);
                })
            )
        ),
        (
            ui_widget::design_system::labelled_button(
                (i18n.t("musiclist-import-batch-confirm")).into(),
                ui_widget::design_system::ButtonKind::Primary,
                None
            ),
            (BatchConfirm, InteractionDisabled, bevy::ui_widgets::observe(on_confirm))
        ),
    ]);
}

fn batch_summary(batch: &ImportBatch, i18n: &crate::i18n::I18n) -> String {
    let mut args = FluentArgs::new();
    args.set("done", batch.processed as i64);
    args.set("total", batch.total as i64);
    args.set("ready", batch.ready_ids().len() as i64);
    let imported = batch
        .rows
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Imported))
        .count();
    let skipped = batch
        .rows
        .iter()
        .filter(|r| {
            matches!(
                r.outcome,
                Outcome::Prepared(CreateMusiclistImportDraftReturn::NoMatches { .. })
            )
        })
        .count();
    let failed = batch
        .rows
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Failed(_) | Outcome::CommitFailed { .. }))
        .count();
    args.set("imported", imported as i64);
    args.set("skipped", skipped as i64);
    args.set("failed", failed as i64);
    let key = match batch.phase {
        Phase::Scanning => "musiclist-import-batch-scanning",
        Phase::Preparing => "musiclist-import-batch-preparing",
        Phase::Confirming => "musiclist-import-batch-importing",
        Phase::Closing => "musiclist-import-batch-closing",
        Phase::Preview if batch.total == 0 && batch.unreadable.is_empty() && batch.rows.is_empty() => {
            "musiclist-import-batch-empty"
        }
        Phase::Preview => "musiclist-import-batch-preview",
        Phase::Done => "musiclist-import-batch-result",
    };
    let mut summary = i18n.t_args(key, &args);
    if batch.cleanup_failed {
        summary.push_str(&format!("\n{}", i18n.t("musiclist-import-cancel-failed")));
    }
    summary
}

fn batch_result_text(value: String, size: f32, color: ui_widget::ThemeToken) -> impl Bundle {
    (
        Text::new(value),
        TextLayout::linebreak(bevy::text::LineBreak::WordOrCharacter),
        ui_widget::ui_text_font(size),
        ThemeTextColor(color),
    )
}

fn render_batch_rows(
    parent: &mut ChildSpawner,
    rows: Vec<Row>,
    unreadable: Vec<String>,
    done: bool,
    i18n: &crate::i18n::I18n,
) {
    if !unreadable.is_empty() {
        parent.spawn((
            Node {
                flex_direction: FlexDirection::Column,
                flex_shrink: 0.0,
                row_gap: Val::Px(4.0),
                ..default()
            },
            children![
                batch_result_text(i18n.t("musiclist-import-batch-incomplete"), 13.0, tokens::COLOR_WARNING),
                batch_result_text(unreadable.join("\n"), 12.0, tokens::TEXT_MUTED),
            ],
        ));
    }
    let mut no_match_guidance = None;
    for row in rows {
        let (status, color, preview) = match &row.outcome {
            Outcome::Prepared(CreateMusiclistImportDraftReturn::Ready { preview, .. }) => {
                let mut args = FluentArgs::new();
                args.set("matched", preview.matched_entries);
                args.set("skipped", preview.skipped_entries);
                (
                    i18n.t_args("musiclist-import-batch-counts", &args),
                    tokens::TEXT_MUTED,
                    Some(preview),
                )
            }
            Outcome::Prepared(CreateMusiclistImportDraftReturn::NoMatches { preview, library_empty }) => {
                no_match_guidance = Some(if *library_empty {
                    "musiclist-import-no-matches-library-empty"
                } else {
                    "musiclist-import-no-matches-library-nonempty"
                });
                let key = if done {
                    "musiclist-import-batch-skipped"
                } else {
                    "musiclist-import-no-match"
                };
                (i18n.t(key), tokens::TEXT_MUTED, Some(preview))
            }
            Outcome::Failed(key) => (i18n.t(key), tokens::COLOR_DANGER, None),
            Outcome::Imported => (i18n.t("musiclist-import-batch-imported"), tokens::COLOR_SUCCESS, None),
            Outcome::CommitFailed { .. } => (i18n.t("musiclist-import-confirm-failed"), tokens::COLOR_DANGER, None),
        };
        let title = std::path::Path::new(&row.path)
            .file_stem()
            .and_then(|title| title.to_str())
            .unwrap_or(&row.path);
        parent
            .spawn((
                Name::new("musiclist_batch_result"),
                Node {
                    flex_direction: FlexDirection::Column,
                    flex_shrink: 0.0,
                    row_gap: Val::Px(4.0),
                    padding: UiRect::all(Val::Px(12.0)),
                    border_radius: BorderRadius::all(Val::Px(8.0)),
                    ..default()
                },
                ui_widget::ThemeBackgroundColor(tokens::SURFACE_SOFT),
            ))
            .with_children(|card| {
                card.spawn((
                    Node {
                        flex_wrap: FlexWrap::Wrap,
                        justify_content: JustifyContent::SpaceBetween,
                        column_gap: Val::Px(8.0),
                        row_gap: Val::Px(4.0),
                        ..default()
                    },
                    children![
                        batch_result_text(title.to_owned(), 14.0, tokens::TEXT_PRIMARY),
                        batch_result_text(status, 13.0, color)
                    ],
                ));
                card.spawn(batch_result_text(row.path.clone(), 12.0, tokens::TEXT_MUTED));
                if let Some(preview) = preview {
                    let reasons = preview
                        .skip_breakdown
                        .iter()
                        .filter(|count| count.count > 0)
                        .map(|count| {
                            format!(
                                "{}: {}",
                                super::import_dialog::skip_reason_label(i18n, &count.reason),
                                count.count
                            )
                        })
                        .collect::<Vec<_>>();
                    if !reasons.is_empty() {
                        card.spawn(batch_result_text(reasons.join(" · "), 12.0, tokens::TEXT_MUTED));
                    }
                    if preview.title_matched_entries > 0 {
                        let mut args = FluentArgs::new();
                        args.set("count", preview.title_matched_entries);
                        card.spawn(batch_result_text(
                            i18n.t_args("musiclist-import-title-match-warning", &args),
                            12.0,
                            tokens::COLOR_WARNING,
                        ));
                    }
                }
            });
    }
    if let Some(key) = no_match_guidance {
        parent.spawn(batch_result_text(i18n.t(key), 13.0, tokens::TEXT_MUTED));
    }
}

pub(super) fn sync_dialog(
    state: Res<MusiclistImportState>,
    i18n: Res<crate::i18n::I18n>,
    mut summaries: Query<&mut Text, With<BatchSummary>>,
    rows: Query<(Entity, Has<Children>), With<BatchRows>>,
    mut confirms: Query<(Entity, &mut Node, Has<InteractionDisabled>), With<BatchConfirm>>,
    closes: Query<(Entity, Has<InteractionDisabled>), With<BatchClose>>,
    mut commands: Commands,
) {
    if !state.is_changed() {
        return;
    }
    let Some(batch) = &state.batch else {
        return;
    };
    let summary = batch_summary(batch, &i18n);
    for mut text in &mut summaries {
        if text.0 != summary {
            text.0 = summary.clone();
        }
    }
    for (entity, has_children) in &rows {
        if matches!(batch.phase, Phase::Preview | Phase::Done) {
            let batch_rows = batch.rows.clone();
            let unreadable = batch.unreadable.clone();
            let done = batch.phase == Phase::Done;
            let i18n = i18n.clone();
            commands
                .entity(entity)
                .despawn_children()
                .insert(Children::spawn(SpawnWith(move |parent: &mut ChildSpawner| {
                    render_batch_rows(parent, batch_rows, unreadable, done, &i18n)
                })));
        } else if has_children {
            commands.entity(entity).despawn_children();
        }
    }
    for (entity, mut node, disabled) in &mut confirms {
        let enabled = batch.phase == Phase::Preview && !batch.ready_ids().is_empty();
        let display = if enabled { Display::Flex } else { Display::None };
        if node.display != display {
            node.display = display;
        }
        if enabled && disabled {
            commands.entity(entity).remove::<InteractionDisabled>();
        } else if !enabled && !disabled {
            commands.entity(entity).insert(InteractionDisabled);
        }
    }
    for (entity, disabled) in &closes {
        let busy = matches!(batch.phase, Phase::Confirming | Phase::Closing);
        if busy && !disabled {
            commands.entity(entity).insert(InteractionDisabled);
        } else if !busy && disabled {
            commands.entity(entity).remove::<InteractionDisabled>();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        invoke_sender::InvokeSender,
        ui::{
            view::content_actions::{ContentActionsPlugin, RequestMusiclistImport},
            widget::folder_browser::{BrowserSelected, PathBrowserPurpose},
        },
    };
    use lianyin_share::structs::invoke::{
        ConfirmMusiclistImportDraftReturn, Ivk, PlaylistImportFormat, PlaylistImportPreview,
    };
    use lianyin_share::structs::music_list::MusicList;

    #[derive(Resource, Default)]
    struct Tasks(Vec<AsyncTask>);
    #[derive(Resource, Default)]
    struct Origin(Option<ContentActionOrigin>);
    #[derive(Resource, Default)]
    struct Successes(usize);

    fn app() -> (App, ContentActionOrigin) {
        let mut app = App::new();
        app.add_plugins(ContentActionsPlugin)
            .init_resource::<MusiclistImportState>()
            .init_resource::<Tasks>()
            .init_resource::<Origin>()
            .init_resource::<Successes>()
            .add_observer(|mut ev: On<AsyncTask>, mut tasks: ResMut<Tasks>| {
                tasks.0.push(AsyncTask(ev.0.take()));
            })
            .add_observer(|ev: On<MusiclistImportDirectorySelected>, mut origin: ResMut<Origin>| {
                origin.0 = Some(ev.origin);
            })
            .add_observer(
                |_: On<crate::ui::view::content_actions::MusiclistImportActionSucceeded>,
                 mut count: ResMut<Successes>| {
                    count.0 += 1;
                },
            );
        app.update();
        let owner = app.world_mut().spawn_empty().id();
        app.world_mut().trigger(RequestMusiclistImport { owner });
        app.world_mut().trigger(BrowserSelected::Directory {
            purpose: PathBrowserPurpose::ImportMusiclist,
            path: "synthetic".into(),
        });
        app.update();
        let origin = app.world().resource::<Origin>().0.unwrap();
        let mut state = app.world_mut().resource_mut::<MusiclistImportState>();
        state.action_origin = Some(origin);
        state.batch = Some(ImportBatch::new());
        (app, origin)
    }

    fn ready(id: &str) -> Outcome {
        Outcome::Prepared(CreateMusiclistImportDraftReturn::Ready {
            draft_musiclist_id: id.into(),
            preview: PlaylistImportPreview {
                detected_format: PlaylistImportFormat::M3u8,
                suggested_name: "Example".into(),
                total_entries: 1,
                matched_entries: 1,
                title_matched_entries: 0,
                duplicate_entries: 0,
                remote_url_entries: 0,
                invalid_entries: 0,
                skipped_entries: 0,
                skip_breakdown: vec![],
                skipped_samples: vec![],
                warnings: vec![],
            },
        })
    }

    // T2: actual task/Invoke/CQ and coordinator; only the backend replies are substituted.
    #[tokio::test]
    async fn musiclist_import_batch_partial_confirmation_preserves_success_and_continues() {
        let (mut app, origin) = app();
        app.add_observer(super::super::import_dialog::close_import_dialog_for_destroyed_owner);
        {
            let mut state = app.world_mut().resource_mut::<MusiclistImportState>();
            let batch = state.batch.as_mut().unwrap();
            batch.phase = Phase::Confirming;
            batch.rows = ["a", "b", "c"]
                .into_iter()
                .map(|id| Row {
                    path: id.into(),
                    outcome: ready(id),
                })
                .collect();
            state.import_confirm_in_flight = true;
        }
        app.add_observer(super::super::observers::on_musiclist_changed);
        app.world_mut().spawn(super::super::MusiclistTabContent);
        // The actual confirmation has begun; losing its opener must not stop the batch.
        app.world_mut().despawn(origin.owner);
        app.update();
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            let mut confirmed = Vec::new();
            while let Some(message) = rx.recv().await {
                match message {
                    Ivk::ConfirmMusiclistImportDraft(reply, params) => {
                        confirmed.push(params.musiclist_id.clone());
                        if params.musiclist_id == "b" {
                            reply.send(Err(anyhow::anyhow!("synthetic"))).unwrap();
                        } else {
                            reply
                                .send(Ok(ConfirmMusiclistImportDraftReturn {
                                    musiclist: MusicList::default(),
                                }))
                                .unwrap();
                        }
                    }
                    Ivk::GetMusiclist(reply, params) => {
                        assert_eq!(params.id, "b");
                        reply.send(Err(anyhow::anyhow!("not visible"))).unwrap();
                    }
                    Ivk::CancelMusiclistImportDraft(reply, params) => {
                        assert_eq!(params.musiclist_id, "b");
                        reply.send(Ok(())).unwrap();
                    }
                    _ => panic!("unexpected invoke"),
                }
            }
            confirmed
        });
        let sender = InvokeSender { ivk_tx };
        let mut task = confirm_task([(0, "a".into()), (1, "b".into()), (2, "c".into())].into(), origin);
        for (step, id) in ["a", "b", "c"].into_iter().enumerate() {
            let mut cq = task.0.take().unwrap()(sender.clone()).await.unwrap();
            if id != "b" {
                use lianyin_share::structs::emit::{MusiclistChangeKind, MusiclistChangedMsg};
                app.world_mut()
                    .trigger(crate::ui::ui_event::MusiclistChangedEvent(MusiclistChangedMsg {
                        kind: MusiclistChangeKind::Imported,
                        musiclist_id: id.into(),
                        musiclist: None,
                    }));
            }
            cq.apply(app.world_mut());
            app.world_mut().flush();
            if step < 2 {
                task = app.world_mut().resource_mut::<Tasks>().0.remove(0);
            }
        }
        drop(sender);
        assert_eq!(responder.await.unwrap(), ["a", "b", "c"]);
        assert_eq!(
            app.world().resource::<Tasks>().0.len(),
            1,
            "one list read for the batch"
        );
        let state = app.world().resource::<MusiclistImportState>();
        let batch = state.batch.as_ref().unwrap();
        assert!(batch.phase == Phase::Done && !state.import_confirm_in_flight);
        assert!(matches!(batch.rows[0].outcome, Outcome::Imported));
        assert!(matches!(batch.rows[1].outcome, Outcome::CommitFailed { .. }));
        assert!(matches!(batch.rows[2].outcome, Outcome::Imported));
        assert!(batch.cleanup.is_empty());
        assert_eq!(
            app.world().resource::<Successes>().0,
            0,
            "result stays owned until closed"
        );
        let mut finish = cleanup_task(vec![], Some(origin));
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let mut cq = finish.0.take().unwrap()(InvokeSender { ivk_tx: tx }).await.unwrap();
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Successes>().0, 1);
    }

    #[tokio::test]
    async fn musiclist_import_batch_late_preparation_during_close_cleans_draft_without_applying() {
        let (mut app, origin) = app();
        app.world_mut()
            .resource_mut::<MusiclistImportState>()
            .batch
            .as_mut()
            .unwrap()
            .phase = Phase::Closing;
        let mut task = prepare_task(
            MusiclistImportFile {
                file_path: "synthetic.m3u".into(),
                relative_path: "synthetic.m3u".into(),
            },
            origin,
        );
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match rx.recv().await.unwrap() {
                Ivk::PrepareMusiclistImportFile(reply, _) => {
                    let Outcome::Prepared(result) = ready("late") else {
                        unreachable!()
                    };
                    reply
                        .send(Ok(PrepareMusiclistImportFileReturn::Prepared(result)))
                        .unwrap();
                }
                _ => panic!("expected preparation"),
            }
            match rx.recv().await.unwrap() {
                Ivk::CancelMusiclistImportDraft(reply, params) => {
                    assert_eq!(params.musiclist_id, "late");
                    reply.send(Ok(())).unwrap();
                }
                _ => panic!("expected cleanup"),
            }
        });
        let sender = InvokeSender { ivk_tx };
        let mut cq = task.0.take().unwrap()(sender.clone()).await.unwrap();
        cq.apply(app.world_mut());
        app.world_mut().flush();
        assert!(
            app.world()
                .resource::<MusiclistImportState>()
                .batch
                .as_ref()
                .unwrap()
                .rows
                .is_empty()
        );
        let mut cleanup = app.world_mut().resource_mut::<Tasks>().0.remove(0);
        let mut cq = cleanup.0.take().unwrap()(sender).await.unwrap();
        cq.apply(app.world_mut());
        responder.await.unwrap();
    }
    #[tokio::test]
    async fn musiclist_import_batch_owner_destroy_cleans_prepared_drafts() {
        let (mut app, origin) = app();
        app.add_observer(super::super::import_dialog::close_import_dialog_for_destroyed_owner);
        {
            let mut state = app.world_mut().resource_mut::<MusiclistImportState>();
            let batch = state.batch.as_mut().unwrap();
            batch.phase = Phase::Preview;
            batch.rows.push(Row {
                path: "a.m3u".into(),
                outcome: ready("owned"),
            });
        }
        app.world_mut().despawn(origin.owner);
        app.update();
        assert!(app.world().resource::<MusiclistImportState>().batch.is_none());
        let mut task = app.world_mut().resource_mut::<Tasks>().0.remove(0);
        let (ivk_tx, mut rx) = tokio::sync::mpsc::channel(1);
        let responder = tokio::spawn(async move {
            match rx.recv().await.unwrap() {
                Ivk::CancelMusiclistImportDraft(reply, params) => {
                    assert_eq!(params.musiclist_id, "owned");
                    reply.send(Ok(())).unwrap();
                }
                _ => panic!("expected draft cleanup"),
            }
        });
        let mut cq = task.0.take().unwrap()(InvokeSender { ivk_tx }).await.unwrap();
        cq.apply(app.world_mut());
        responder.await.unwrap();
        assert_eq!(app.world().resource::<Successes>().0, 0);
    }
    #[test]
    fn musiclist_import_batch_double_confirm_and_close_while_submitting_are_ignored() {
        let (mut app, _) = app();
        app.add_observer(super::super::import_dialog::request_close_import_dialog);
        let button = app.world_mut().spawn_empty().observe(on_confirm).id();
        {
            let mut state = app.world_mut().resource_mut::<MusiclistImportState>();
            let batch = state.batch.as_mut().unwrap();
            batch.phase = Phase::Preview;
            batch.rows.push(Row {
                path: "one.m3u".into(),
                outcome: ready("one"),
            });
        }
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().trigger(Activate { entity: button });
        app.world_mut().trigger(RequestCloseMusiclistImportDialog);
        app.world_mut().flush();
        assert_eq!(app.world().resource::<Tasks>().0.len(), 1);
        let state = app.world().resource::<MusiclistImportState>();
        assert!(state.import_confirm_in_flight);
        assert!(state.batch.as_ref().unwrap().phase == Phase::Confirming);
    }
}
