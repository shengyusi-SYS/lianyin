//! A live operation summary shared by all library management entry points.
use super::{CatalogUpdateUi, StartCatalogUpdate, presentation};
use crate::i18n::I18n;
use bevy::{prelude::*, ui::InteractionDisabled, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    catalog_metadata::{CatalogUpdatePhase, CatalogUpdateTarget},
    sharing::{ContentSource, FavoriteSourceState},
};
use ui_widget::design_system::{self as ds, ButtonKind};
use ui_widget::{ThemeBackgroundColor, ThemeBorderColor, tokens};

#[derive(Component)]
pub(super) struct TargetSummary {
    target: CatalogUpdateTarget,
    source: Option<ContentSource>,
}
#[derive(Clone, PartialEq, Eq)]
enum Action {
    None,
    Stop(String),
    Stopping,
}
#[derive(Component)]
pub(super) struct SummaryParts {
    title: Entity,
    detail: Entity,
    action: Entity,
    shown: Option<Action>,
}
#[derive(Component)]
pub(super) struct StartControl {
    target: CatalogUpdateTarget,
    source: Option<ContentSource>,
}

pub(super) fn summary(target: CatalogUpdateTarget, source: Option<ContentSource>, _i18n: I18n) -> impl Bundle {
    (
        TargetSummary { target, source },
        ClassList::new("ordinary-library-target-status"),
        Node {
            display: Display::Flex,
            align_items: AlignItems::Center,
            column_gap: Val::Px(12.0),
            padding: UiRect::all(Val::Px(15.0)),
            margin: UiRect::top(Val::Px(18.0)),
            border: UiRect::all(Val::Px(1.0)),
            border_radius: BorderRadius::all(Val::Px(10.0)),
            flex_shrink: 0.0,
            ..default()
        },
        ThemeBackgroundColor(tokens::SURFACE_SOFT),
        ThemeBorderColor(tokens::BORDER),
    )
}

pub(super) fn start_button(target: CatalogUpdateTarget, source: Option<ContentSource>, i18n: &I18n) -> impl Bundle {
    let action_target = target.clone();
    (
        ds::labelled_button(i18n.t("catalog-update-action"), ButtonKind::Secondary, None),
        StartControl { target, source },
        observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
            commands.trigger(StartCatalogUpdate(action_target.clone()));
        }),
    )
}

pub(super) fn initialize(
    added: Query<(Entity, &TargetSummary), Added<TargetSummary>>,
    ui: Res<CatalogUpdateUi>,
    mut commands: Commands,
) {
    for (root, summary) in &added {
        let target = summary.target.clone();
        let before = ui
            .operations
            .iter()
            .find(|view| view.target == target)
            .map(|view| (view.operation_id.clone(), view.revision));
        commands.trigger(crate::plugin::AsyncTask::spawn(async move |ivk| {
            use lianyin_share::structs::invoke::{GetCatalogUpdateInvoke, InvokeSenderTrait};
            let result = ivk
                .get_catalog_update(GetCatalogUpdateInvoke { target: target.clone() })
                .await;
            let mut queue = bevy::ecs::world::CommandQueue::default();
            queue.push(move |world: &mut World| match result {
                Ok(Some(view)) => world.trigger(super::PresentCatalogUpdate(view)),
                Ok(None) => {
                    if let Some(mut ui) = world.get_resource_mut::<CatalogUpdateUi>() {
                        let current = ui
                            .operations
                            .iter()
                            .find(|view| view.target == target)
                            .map(|view| (view.operation_id.clone(), view.revision));
                        if current == before {
                            ui.discard_operations(|view| view.target == target);
                        }
                    }
                }
                Err(error) => tracing::debug!(%error, "library update summary unavailable"),
            });
            Ok(queue)
        }));
        let copy = commands
            .spawn((
                Node {
                    display: Display::Flex,
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    min_width: Val::Px(0.0),
                    row_gap: Val::Px(4.0),
                    ..default()
                },
                ChildOf(root),
            ))
            .id();
        let title = commands
            .spawn((
                presentation::text(String::new(), 12.0, tokens::TEXT_PRIMARY),
                ClassList::new("ordinary-library-target-status-title"),
                ChildOf(copy),
            ))
            .id();
        let detail = commands
            .spawn((
                presentation::text(String::new(), 11.0, tokens::TEXT_MUTED),
                ChildOf(copy),
            ))
            .id();
        let action = commands
            .spawn((
                Node {
                    display: Display::Flex,
                    flex_shrink: 0.0,
                    ..default()
                },
                ChildOf(root),
            ))
            .id();
        commands.entity(root).insert(SummaryParts {
            title,
            detail,
            action,
            shown: None,
        });
    }
}

fn source_available(source: Option<&ContentSource>) -> bool {
    // Historical reachability/access errors are retryable; the backend checks
    // current permissions. A confirmed Deleted source has no update action.
    source.is_none_or(|source| source.source_state != FavoriteSourceState::SourceDeleted)
}

pub(super) fn refresh(
    ui: Res<CatalogUpdateUi>,
    i18n: Res<I18n>,
    mut summaries: Query<(Entity, &TargetSummary, &mut SummaryParts)>,
    starts: Query<(Entity, &StartControl, Has<InteractionDisabled>)>,
    mut texts: Query<&mut Text>,
    mut nodes: Query<&mut Node>,
    mut commands: Commands,
) {
    for (entity, control, mut parts) in &mut summaries {
        let view = ui.operations.iter().find(|view| {
            view.target == control.target && super::operation_status_is_current(view, control.source.as_ref())
        });
        let starting = ui.starting.contains(&control.target);
        // External libraries already have a scan row; show this panel only for a real update.
        let display = if control.source.is_some() || view.is_some() || starting {
            Display::Flex
        } else {
            Display::None
        };
        if let Ok(mut node) = nodes.get_mut(entity) {
            if node.display != display {
                node.display = display;
            }
        }
        if display == Display::None {
            continue;
        }
        let (title, detail, action) = if view.is_some_and(|view| ui.stopping.contains(&view.operation_id)) {
            (i18n.t("catalog-update-stopping"), String::new(), Action::Stopping)
        } else if starting {
            (i18n.t("catalog-update-starting"), String::new(), Action::None)
        } else if !source_available(control.source.as_ref()) && view.is_none_or(|view| super::ended(view.phase)) {
            (
                super::target_fallback(control.source.as_ref(), &i18n),
                String::new(),
                Action::None,
            )
        } else if let Some(view) = view {
            match view.phase {
                CatalogUpdatePhase::Fetching => {
                    let mut args = FluentArgs::new();
                    args.set("count", view.counts.obtained as i64);
                    (
                        i18n.t("catalog-update-background"),
                        i18n.t_args("catalog-update-obtained", &args),
                        Action::Stop(view.operation_id.clone()),
                    )
                }
                CatalogUpdatePhase::Reviewing if !view.differences.is_empty() => {
                    let mut args = FluentArgs::new();
                    args.set("count", view.differences.len() as i64);
                    let title = i18n.t_args("catalog-update-pending-tracks", &args);
                    args.set(
                        "count",
                        view.differences
                            .iter()
                            .map(|difference| difference.groups.len())
                            .sum::<usize>() as i64,
                    );
                    (
                        title,
                        i18n.t_args("catalog-update-pending-groups", &args),
                        Action::Stop(view.operation_id.clone()),
                    )
                }
                CatalogUpdatePhase::Reviewing => (
                    i18n.t("catalog-update-background"),
                    String::new(),
                    Action::Stop(view.operation_id.clone()),
                ),
                CatalogUpdatePhase::Finished if view.counts.failed > 0 || !view.enumeration_complete => {
                    (i18n.t("catalog-update-partial"), String::new(), Action::None)
                }
                CatalogUpdatePhase::Finished => (i18n.t("catalog-update-finished-short"), String::new(), Action::None),
                CatalogUpdatePhase::Aborted => (
                    i18n.t(
                        if view
                            .failure
                            .is_some_and(|failure| failure != super::CatalogUpdateFailure::Cancelled)
                        {
                            "catalog-update-error"
                        } else {
                            "catalog-update-stopped-short"
                        },
                    ),
                    String::new(),
                    Action::None,
                ),
            }
        } else {
            (
                super::target_fallback(control.source.as_ref(), &i18n),
                String::new(),
                Action::None,
            )
        };
        let detail = if detail.is_empty() {
            view.and_then(|view| view.failure)
                .map(|failure| i18n.t(super::failure_key(failure)))
                .unwrap_or(detail)
        } else {
            detail
        };
        if let Ok(mut text) = texts.get_mut(parts.title) {
            if text.0 != title {
                text.0 = title;
            }
        }
        if let Ok(mut text) = texts.get_mut(parts.detail) {
            if text.0 != detail {
                text.0 = detail.clone();
            }
        }
        if let Ok(mut node) = nodes.get_mut(parts.detail) {
            let display = if detail.is_empty() {
                Display::None
            } else {
                Display::Flex
            };
            if node.display != display {
                node.display = display;
            }
        }
        if parts.shown.as_ref() == Some(&action) {
            continue;
        }
        parts.shown = Some(action.clone());
        let i18n = i18n.clone();
        let target = control.target.clone();
        // The enclosing modal can close before the deferred projection is applied.
        commands
            .entity(parts.action)
            .queue_silenced(move |mut slot: EntityWorldMut| {
                slot.despawn_children().with_children(|parent| {
                    let Action::Stop(id) = action else { return };
                    parent.spawn((
                        ui_widget::design_system::labelled_button(
                            (i18n.t("catalog-update-stop-short")).into(),
                            ui_widget::design_system::ButtonKind::Secondary,
                            None,
                        ),
                        (
                            Name::new("catalog-update-stop-short"),
                            observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                                commands.trigger(super::cancel_task(id.clone(), target.clone()));
                            }),
                        ),
                    ));
                });
            });
    }
    for (entity, control, disabled) in &starts {
        let active = ui.starting.contains(&control.target)
            || ui
                .operations
                .iter()
                .any(|view| view.target == control.target && !super::ended(view.phase));
        let display = if active || !source_available(control.source.as_ref()) {
            Display::None
        } else {
            Display::Flex
        };
        if let Ok(mut node) = nodes.get_mut(entity) {
            if node.display != display {
                node.display = display;
            }
        }
        // Admission is tracked by CatalogUpdateUi until Invoke returns, even if this window closes.
        if active != disabled {
            if active {
                commands.entity(entity).try_insert(InteractionDisabled);
            } else {
                commands.entity(entity).try_remove::<InteractionDisabled>();
            }
        }
    }
}

/// Subscription notifications update the existing controls without remounting the window.
pub(super) fn on_source_changed(
    event: On<crate::ui::ui_event::FavoritedContentChanged>,
    mut summaries: Query<&mut TargetSummary>,
    mut starts: Query<&mut StartControl>,
    mut statuses: Query<&mut super::CatalogTargetStatus>,
    mut ui: ResMut<CatalogUpdateUi>,
    i18n: Res<I18n>,
) {
    let Some(meta) = event.0.sync_meta.as_ref() else { return };
    let matches_type = |target: &CatalogUpdateTarget| {
        matches!(
            (target, &event.0.content_type),
            (
                CatalogUpdateTarget::Library(_),
                lianyin_share::structs::sharing::SharedContentType::Library
            ) | (
                CatalogUpdateTarget::Musiclist(_),
                lianyin_share::structs::sharing::SharedContentType::Musiclist
            )
        )
    };
    let matches_source = |source: &ContentSource| {
        source.mode == lianyin_share::structs::sharing::SharedContentMode::Favorited
            && source.origin_endpoint_id == event.0.origin_endpoint_id
            && source.origin_id == event.0.origin_id
    };
    let update = |source: Option<&ContentSource>| -> Option<ContentSource> {
        let source = source?;
        if !matches_source(source) {
            return None;
        }
        let mut next = source.clone();
        next.subscription_state = meta.subscription_state.clone();
        next.content_sync_state = meta.content_sync_state.clone();
        next.availability_state = meta.availability_state.clone();
        next.source_state = meta.source_state.clone();
        next.access_state = meta.access_state.clone();
        next.last_seen_revision_id = meta.last_seen_revision_id.clone();
        next.last_sync_error = meta.last_sync_error.clone();
        next.last_sync_attempt_at = meta.last_sync_attempt_at;
        next.last_successful_sync_at = meta.last_successful_sync_at;
        next.next_auto_sync_after = meta.next_auto_sync_after;
        next.last_track_resolution = meta.last_track_resolution.clone();
        (next != *source).then_some(next)
    };
    let mut changed_targets = Vec::new();
    for mut status in &mut statuses {
        if !matches_type(&status.target) {
            continue;
        }
        if let Some(source) = update(status.source.as_ref()) {
            status.fallback = super::target_fallback(Some(&source), &i18n);
            status.source = Some(source);
        }
        if status.source.as_ref().is_some_and(matches_source) {
            changed_targets.push(status.target.clone());
        }
    }
    for mut summary in &mut summaries {
        if !matches_type(&summary.target) {
            continue;
        }
        if summary.source.as_ref().is_some_and(matches_source) {
            changed_targets.push(summary.target.clone());
        }
        if let Some(source) = update(summary.source.as_ref()) {
            summary.source = Some(source);
        }
    }
    for mut control in &mut starts {
        if !matches_type(&control.target) {
            continue;
        }
        if control.source.as_ref().is_some_and(matches_source) {
            changed_targets.push(control.target.clone());
        }
        if let Some(source) = update(control.source.as_ref()) {
            control.source = Some(source);
        }
    }
    if event.0.update_kind == lianyin_share::structs::emit::FavoriteContentUpdateKind::DirtyMarked {
        ui.source_changed(&changed_targets);
    }
}
