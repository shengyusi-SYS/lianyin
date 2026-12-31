//! Presentation of the current bounded comparison; operation state stays in the parent owner.
use super::{
    CatalogDialogAction, CatalogGroupChoice, CatalogUpdateDecision, CatalogUpdatePhase, MetadataGroup, ReviewAction,
    ReviewPanel, presentation,
};
use crate::{i18n::I18n, plugin::svg_icon::SvgIconsArc};
use bevy::{a11y::AccessibilityNode, ui::Checked};
use bevy::{prelude::*, ui::InteractionDisabled};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::catalog_metadata::{CatalogGroupDifference, CatalogUpdateSource};
use ui_widget::design_system as ds;
use ui_widget::{ThemeBackgroundColor, tokens};

#[derive(Component)]
pub(super) struct SelectionCount;
#[derive(Component)]
pub(super) struct OverviewStatus {
    groups: usize,
}

pub(super) type RefreshTarget = Or<(With<ReviewAction>, With<SelectionCount>, With<OverviewStatus>)>;

/// All controls share the operation and revision that actually rendered them.
pub(super) fn activate(
    event: On<ui_widget::TapActivate>,
    controls: Query<&ReviewAction, Without<InteractionDisabled>>,
    parents: Query<&ChildOf>,
    shells: Query<&ds::DialogShell>,
    reviews: Query<(&super::CatalogUpdateDialogState, &super::ReviewRenderKey)>,
    mut commands: Commands,
) {
    let Ok(action) = controls.get(event.entity) else {
        return;
    };
    let Some((state, key)) = parents
        .iter_ancestors(event.entity)
        .filter_map(|entity| shells.get(entity).ok())
        .find_map(|parts| reviews.get(parts.body).ok())
    else {
        return;
    };
    commands.trigger(CatalogDialogAction {
        session: state.session.clone(),
        operation_id: key.operation.clone(),
        revision: key.revision,
        action: action.clone(),
    });
}

fn action(parent: &mut ChildSpawner, label: String, command: ReviewAction, kind: ds::ButtonKind, disabled: bool) {
    let mut entity = parent.spawn((ds::touch_button(label, kind, None), command));
    if disabled {
        entity.insert(InteractionDisabled);
    }
}

pub(super) fn header(parent: &mut ChildSpawner, panel: &ReviewPanel, i18n: &I18n, icons: SvgIconsArc) {
    if panel.view.phase != CatalogUpdatePhase::Fetching {
        parent.spawn((
            Name::new("catalog_update_back_list"),
            review_navigation(
                i18n.t(if panel.difference.is_some() {
                    "catalog-update-back-list"
                } else {
                    "musiclist-detail-back"
                }),
                icons.arrow_left(),
            ),
            if panel.difference.is_some() {
                ReviewAction::Select(usize::MAX)
            } else {
                ReviewAction::Next
            },
        ));
    }
    let (title, subtitle, cover) = if let Some(difference) = panel.difference {
        let meta = &difference.current.meta;
        (
            if meta.title.is_empty() {
                meta.file_name.clone()
            } else {
                meta.title.clone()
            },
            format!("{} · {}", meta.artist, panel.view.display_name),
            Some(meta.cover_hash.clone()),
        )
    } else {
        (
            i18n.t(if panel.view.phase == CatalogUpdatePhase::Reviewing {
                "catalog-update-review-title"
            } else {
                "catalog-update-result-title"
            }),
            panel.view.display_name.clone(),
            None,
        )
    };
    presentation::header(parent, title, subtitle, cover, icons, i18n.t("close"));
}

fn review_navigation(label: String, icon: bevy_resvg::prelude::UiSvg) -> impl Bundle {
    (
        ds::icon_button_bundle(label, icon, ds::ButtonKind::Ghost),
        Node {
            width: Val::Px(44.0),
            height: Val::Px(44.0),
            flex_shrink: 0.0,
            ..default()
        },
    )
}

fn compare_group(
    parent: &mut ChildSpawner,
    panel: &ReviewPanel,
    difference: &super::CatalogMetadataDifference,
    group: &CatalogGroupDifference,
    i18n: &I18n,
    icons: &SvgIconsArc,
) {
    let title = i18n.t(&format!("catalog-update-group-{}", group.group.key()));
    parent
        .spawn((Node::default(), ClassList::new("catalog-review-section")))
        .with_children(|section| {
            section
                .spawn((Node::default(), ClassList::new("catalog-review-heading")))
                .with_children(|heading| {
                    heading.spawn((Text::new(title.clone()), ClassList::new("catalog-review-label")));
                    if group.protected {
                        heading.spawn(presentation::text(
                            i18n.t("catalog-update-manually-edited"),
                            12.,
                            tokens::COLOR_WARNING,
                        ));
                    }
                });
            section
                .spawn((Node::default(), ClassList::new("catalog-review-pair")))
                .with_children(|row| {
                    for accept in [false, true] {
                        let (metadata, other) = if accept {
                            (&difference.incoming, &difference.current)
                        } else {
                            (&difference.current, &difference.incoming)
                        };
                        let choice = CatalogGroupChoice {
                            remote_music_id: difference.remote_music_id.clone(),
                            group: group.group,
                            accept,
                        };
                        let selected = panel.key.draft.contains(&(group.group, accept));
                        let mut accessible = accesskit::Node::new(accesskit::Role::Button);
                        let action = i18n.t(if accept {
                            "catalog-update-accept"
                        } else {
                            "catalog-update-keep"
                        });
                        accessible.set_label(format!("{action} · {title}"));
                        let mut button = row.spawn((
                            ds::choice_button(),
                            bevy::ui::Checkable,
                            AccessibilityNode(accessible),
                            ReviewAction::Choose(choice),
                            Name::new(format!(
                                "catalog_compare_{}_{}",
                                group.group.key(),
                                if accept { "remote" } else { "local" }
                            )),
                        ));
                        if panel.key.busy {
                            button.insert(InteractionDisabled);
                        }
                        if selected {
                            button.insert(Checked);
                        }
                        button.with_children(|card| {
                            card.spawn((
                                Text::new(i18n.t(if accept {
                                    "catalog-update-incoming"
                                } else {
                                    "catalog-update-current"
                                })),
                                ClassList::new("catalog-review-origin"),
                                Pickable::IGNORE,
                            ));
                            let value = if group.group == MetadataGroup::Covers {
                                let endpoint = match &panel.view.source {
                                    CatalogUpdateSource::Peer { endpoint_id } if accept => Some(endpoint_id.as_str()),
                                    _ => None,
                                };
                                let mut has_cover = false;
                                for (label, hash) in [
                                    ("catalog-update-track-cover", &metadata.meta.cover_hash),
                                    ("catalog-update-album-cover", &metadata.meta.album_cover_hash),
                                ] {
                                    if !hash.is_empty() {
                                        has_cover = true;
                                        card.spawn(super::super::lib_item::library_cover_bundle(
                                            icons.clone(),
                                            hash.clone(),
                                            endpoint,
                                            76.,
                                        ));
                                        card.spawn(presentation::text(i18n.t(label), 12., tokens::TEXT_MUTED));
                                    }
                                }
                                if has_cover {
                                    return;
                                }
                                String::new()
                            } else {
                                super::metadata_value(metadata, other, group.group, i18n)
                            };
                            card.spawn((
                                Text::new(if value.is_empty() {
                                    i18n.t("catalog-update-empty")
                                } else {
                                    value
                                }),
                                ClassList::new("catalog-review-value"),
                                TextLayout::linebreak(LineBreak::WordOrCharacter),
                                Pickable::IGNORE,
                            ));
                        });
                    }
                });
            if group.protected {
                section.spawn(presentation::text(
                    i18n.t("catalog-update-protected"),
                    12.,
                    tokens::TEXT_MUTED,
                ));
            }
        });
}

pub(super) fn body(parent: &mut ChildSpawner, panel: &ReviewPanel, i18n: &I18n, icons: SvgIconsArc) {
    let ended = super::ended(panel.view.phase);
    if ended {
        parent
            .spawn(Node {
                flex_direction: FlexDirection::Column,
                align_items: AlignItems::Center,
                row_gap: Val::Px(14.0),
                column_gap: Val::Px(14.0),
                padding: UiRect::new(Val::ZERO, Val::ZERO, Val::Px(28.0), Val::Px(24.0)),
                ..default()
            })
            .with_children(|result| {
                result.spawn((
                    Node {
                        width: Val::Px(46.0),
                        height: Val::Px(46.0),
                        border_radius: BorderRadius::MAX,
                        align_items: AlignItems::Center,
                        justify_content: JustifyContent::Center,
                        ..default()
                    },
                    ThemeBackgroundColor(tokens::COLOR_SUCCESS_DIM),
                    children![(
                        if panel.view.phase == CatalogUpdatePhase::Aborted {
                            icons.pause()
                        } else {
                            icons.check()
                        },
                        Node {
                            width: Val::Px(22.0),
                            height: Val::Px(22.0),
                            ..default()
                        },
                        ui_widget::ThemeTextColor(tokens::COLOR_SUCCESS)
                    )],
                ));
                result.spawn(presentation::text(
                    i18n.t(
                        if panel.view.phase == CatalogUpdatePhase::Aborted
                            && panel
                                .view
                                .failure
                                .is_some_and(|failure| failure != super::CatalogUpdateFailure::Cancelled)
                        {
                            "catalog-update-error"
                        } else if panel.view.phase == CatalogUpdatePhase::Aborted {
                            "catalog-update-stopped-short"
                        } else if panel.view.counts.failed > 0 || !panel.view.enumeration_complete {
                            "catalog-update-partial"
                        } else {
                            "catalog-update-finished-short"
                        },
                    ),
                    18.0,
                    tokens::TEXT_PRIMARY,
                ));
                if panel.view.failed_scopes.is_empty() {
                    if let Some(failure) = panel.view.failure {
                        result.spawn(presentation::text(
                            i18n.t(super::failure_key(failure)),
                            11.0,
                            tokens::TEXT_MUTED,
                        ));
                    }
                }
                for scope in &panel.view.failed_scopes {
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("name", scope.display_name.clone());
                    args.set("count", scope.count as i64);
                    let key = match scope.kind {
                        super::CatalogUpdateFailedScopeKind::Children => "catalog-update-failed-children",
                        super::CatalogUpdateFailedScopeKind::Pages => "catalog-update-failed-pages",
                        super::CatalogUpdateFailedScopeKind::Details => "catalog-update-failed-details",
                        super::CatalogUpdateFailedScopeKind::WholeTarget => "catalog-update-failed-whole",
                    };
                    result.spawn(presentation::text(i18n.t_args(key, &args), 11.0, tokens::TEXT_MUTED));
                }
            });
    }
    let counts = &panel.view.counts;
    let values = [
        counts.obtained,
        counts.accepted_groups,
        counts.kept_groups,
        counts.protected_groups,
    ];
    let labels = [
        "catalog-update-stat-obtained",
        "catalog-update-stat-accepted",
        "catalog-update-stat-kept",
        "catalog-update-stat-protected",
    ];
    if panel.difference.is_none() {
        presentation::stat_row(
            parent,
            std::array::from_fn(|index| (values[index].to_string(), i18n.t(labels[index]))),
            ended,
        );
    }
    if ended {
        return;
    }
    if panel.view.phase == CatalogUpdatePhase::Fetching {
        parent.spawn((
            presentation::text(i18n.t("catalog-update-background"), 15.0, tokens::TEXT_PRIMARY),
            Node {
                padding: UiRect::vertical(Val::Px(24.0)),
                ..default()
            },
        ));
        return;
    }
    if let Some(difference) = panel.difference {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("current", panel.key.track + 1);
        args.set("total", panel.view.differences.len());
        parent
            .spawn(Node {
                align_items: AlignItems::Center,
                flex_wrap: FlexWrap::Wrap,
                justify_content: JustifyContent::SpaceBetween,
                ..default()
            })
            .with_children(|heading| {
                heading.spawn(presentation::text(
                    i18n.t_args("catalog-update-track-position", &args),
                    12.0,
                    tokens::TEXT_MUTED,
                ));
                heading
                    .spawn(Node {
                        column_gap: Val::Px(4.0),
                        ..default()
                    })
                    .with_children(|navigation| {
                        for (name, label, icon, index) in [
                            (
                                "catalog_review_previous",
                                "catalog-update-previous",
                                icons.chevron_left(),
                                panel.key.track.checked_sub(1),
                            ),
                            (
                                "catalog_review_next",
                                "catalog-update-next",
                                icons.chevron_right(),
                                (panel.key.track + 1 < panel.view.differences.len()).then_some(panel.key.track + 1),
                            ),
                        ] {
                            let mut button =
                                navigation.spawn((Name::new(name), review_navigation(i18n.t(label), icon)));
                            if let Some(index) = index {
                                button.insert(ReviewAction::Select(index));
                            }
                            if index.is_none() || panel.key.busy {
                                button.insert(InteractionDisabled);
                            }
                        }
                    });
            });
        for group in &difference.groups {
            compare_group(parent, panel, difference, group, i18n, &icons);
        }
    } else {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", panel.view.differences.len() as i64);
        parent
            .spawn(Node {
                align_items: AlignItems::Baseline,
                justify_content: JustifyContent::SpaceBetween,
                flex_wrap: FlexWrap::Wrap,
                row_gap: Val::Px(12.0),
                column_gap: Val::Px(12.0),
                padding: UiRect::new(Val::ZERO, Val::ZERO, Val::Px(20.0), Val::Px(12.0)),
                ..default()
            })
            .with_children(|heading| {
                heading.spawn(presentation::text(
                    i18n.t_args("catalog-update-pending-tracks", &args),
                    13.0,
                    tokens::TEXT_PRIMARY,
                ));
                let groups = panel
                    .view
                    .differences
                    .iter()
                    .map(|track| track.groups.len())
                    .sum::<usize>();
                args.set("count", groups as i64);
                heading.spawn((
                    OverviewStatus { groups },
                    presentation::text(
                        if panel.key.busy {
                            i18n.t("catalog-update-saving")
                        } else {
                            i18n.t_args("catalog-update-pending-groups", &args)
                        },
                        11.0,
                        tokens::TEXT_MUTED,
                    ),
                ));
                action(
                    heading,
                    i18n.t("catalog-update-stop"),
                    ReviewAction::Stop,
                    ds::ButtonKind::Ghost,
                    panel.key.busy,
                );
            });
        for (index, difference) in panel.view.differences.iter().enumerate() {
            let mut row_button = parent.spawn((
                ds::button_root(ds::ButtonKind::Ghost),
                ReviewAction::Select(index),
                Name::new(format!("catalog_review_track_{index}")),
                Node {
                    align_items: AlignItems::Center,
                    row_gap: Val::Px(12.0),
                    column_gap: Val::Px(12.0),
                    padding: UiRect::vertical(Val::Px(16.0)),
                    width: Val::Percent(100.0),
                    border: UiRect::top(Val::Px(1.0)),
                    ..default()
                },
            ));
            row_button.with_children(|row| {
                row.spawn(super::super::lib_item::library_cover_bundle(
                    icons.clone(),
                    difference.current.meta.cover_hash.clone(),
                    None,
                    42.0,
                ));
                row.spawn(Node {
                    flex_direction: FlexDirection::Column,
                    flex_grow: 1.0,
                    flex_shrink: 1.0,
                    flex_basis: Val::Percent(0.0),
                    min_width: Val::Px(0.0),
                    row_gap: Val::Px(4.0),
                    column_gap: Val::Px(4.0),
                    ..default()
                })
                .with_children(|copy| {
                    let meta = &difference.current.meta;
                    copy.spawn(presentation::text(
                        if meta.title.is_empty() {
                            meta.file_name.clone()
                        } else {
                            meta.title.clone()
                        },
                        13.0,
                        tokens::TEXT_PRIMARY,
                    ));
                    let fields = difference
                        .groups
                        .iter()
                        .map(|group| i18n.t(&format!("catalog-update-group-{}", group.group.key())))
                        .collect::<Vec<_>>()
                        .join(" · ");
                    copy.spawn(presentation::text(
                        format!("{} · {}", meta.artist, fields),
                        11.0,
                        tokens::TEXT_MUTED,
                    ));
                });
                row.spawn(Node {
                    flex_direction: FlexDirection::Column,
                    align_items: AlignItems::FlexEnd,
                    row_gap: Val::Px(4.0),
                    column_gap: Val::Px(4.0),
                    ..default()
                })
                .with_children(|badges| {
                    if difference.groups.iter().any(|group| group.protected) {
                        badges.spawn(presentation::text(
                            i18n.t("catalog-update-manually-edited"),
                            10.0,
                            tokens::COLOR_WARNING,
                        ));
                    }
                    let mut args = fluent_bundle::FluentArgs::new();
                    args.set("count", difference.groups.len() as i64);
                    badges.spawn(presentation::text(
                        i18n.t_args("catalog-update-pending-groups", &args),
                        10.0,
                        tokens::TEXT_MUTED,
                    ));
                });
                row.spawn((
                    icons.chevron_right(),
                    Node {
                        width: Val::Px(15.0),
                        height: Val::Px(15.0),
                        ..default()
                    },
                    ui_widget::ThemeTextColor(tokens::TEXT_MUTED),
                ));
            });
            if panel.key.busy {
                row_button.insert(InteractionDisabled);
            }
        }
    }
}

pub(super) fn footer(parent: &mut ChildSpawner, panel: &ReviewPanel, i18n: &I18n) {
    if let Some(difference) = panel.difference {
        let chosen = panel.key.draft.len();
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("selected", chosen as i64);
        args.set("total", difference.groups.len() as i64);
        parent.spawn((
            SelectionCount,
            presentation::text(
                i18n.t_args("catalog-update-selected-count", &args),
                13.0,
                tokens::TEXT_MUTED,
            ),
        ));
        parent
            .spawn(Node {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::Percent(0.0),
                justify_content: JustifyContent::FlexEnd,
                ..default()
            })
            .with_children(|actions| {
                action(
                    actions,
                    i18n.t(if panel.key.busy {
                        "catalog-update-saving"
                    } else {
                        "catalog-update-finish-track"
                    }),
                    ReviewAction::SubmitTrack(difference.remote_music_id.clone()),
                    ds::ButtonKind::Primary,
                    panel.key.busy || chosen != difference.groups.len(),
                )
            });
    } else if panel.view.phase == CatalogUpdatePhase::Reviewing {
        parent
            .spawn(Node {
                justify_content: JustifyContent::FlexEnd,
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::Percent(0.0),
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                flex_wrap: FlexWrap::Wrap,
                ..default()
            })
            .with_children(|row| {
                for (label, decision, kind) in [
                    (
                        "catalog-update-keep-all",
                        CatalogUpdateDecision::KeepRemaining,
                        ds::ButtonKind::Secondary,
                    ),
                    (
                        "catalog-update-accept-all",
                        CatalogUpdateDecision::AcceptRemaining,
                        ds::ButtonKind::Primary,
                    ),
                ] {
                    action(row, i18n.t(label), ReviewAction::Decide(decision), kind, panel.key.busy);
                }
            });
    } else {
        if panel.view.phase == CatalogUpdatePhase::Fetching {
            action(
                parent,
                i18n.t("catalog-update-stop"),
                ReviewAction::Stop,
                ds::ButtonKind::Ghost,
                panel.key.busy,
            );
        }
        let can_retry = panel.view.phase == CatalogUpdatePhase::Finished && !panel.view.failed_scopes.is_empty();
        parent
            .spawn(Node {
                flex_grow: 1.0,
                flex_shrink: 1.0,
                flex_basis: Val::Percent(0.0),
                justify_content: JustifyContent::FlexEnd,
                flex_wrap: FlexWrap::Wrap,
                row_gap: Val::Px(8.0),
                column_gap: Val::Px(8.0),
                ..default()
            })
            .with_children(|actions| {
                action(
                    actions,
                    i18n.t(if panel.view.phase == CatalogUpdatePhase::Fetching {
                        "catalog-update-collapse"
                    } else {
                        "catalog-update-close"
                    }),
                    ReviewAction::Next,
                    if can_retry {
                        ds::ButtonKind::Ghost
                    } else {
                        ds::ButtonKind::Primary
                    },
                    false,
                );
                if can_retry {
                    action(
                        actions,
                        i18n.t("catalog-update-retry"),
                        ReviewAction::Retry,
                        ds::ButtonKind::Primary,
                        panel.key.busy,
                    );
                }
            });
    }
}

/// A choice or busy transition changes controls, not the comparison's identity or content.
pub(super) fn refresh_controls(world: &mut World, entities: Vec<Entity>, panel: &ReviewPanel, i18n: &I18n) {
    let chosen = panel.key.draft.len();
    for entity in entities {
        if let Some(status) = world.get::<OverviewStatus>(entity) {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("count", status.groups as i64);
            let next = if panel.key.busy {
                i18n.t("catalog-update-saving")
            } else {
                i18n.t_args("catalog-update-pending-groups", &args)
            };
            if let Some(mut text) = world.get_mut::<Text>(entity)
                && text.0 != next
            {
                text.0 = next;
            }
        }
        if world.get::<SelectionCount>(entity).is_some() {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("selected", chosen as i64);
            args.set("total", panel.difference.as_ref().map_or(0, |d| d.groups.len()) as i64);
            let next = i18n.t_args("catalog-update-selected-count", &args);
            if let Some(mut text) = world.get_mut::<Text>(entity)
                && text.0 != next
            {
                text.0 = next;
            }
        }
        if let Some(action) = world.get::<ReviewAction>(entity) {
            let (disabled, selected) = match action {
                ReviewAction::Next | ReviewAction::Select(usize::MAX) => (false, None),
                ReviewAction::Choose(choice) => (
                    panel.key.busy,
                    Some(panel.key.draft.contains(&(choice.group, choice.accept))),
                ),
                ReviewAction::SubmitTrack(_) => (
                    panel.key.busy || panel.difference.is_none_or(|d| chosen != d.groups.len()),
                    None,
                ),
                _ => (panel.key.busy, None),
            };
            let submit = matches!(action, ReviewAction::SubmitTrack(_));
            if let Some(selected) = selected {
                ds::set_checked(world, entity, selected);
            }
            ds::set_disabled(world, entity, disabled);
            if submit {
                let next = i18n.t(if panel.key.busy {
                    "catalog-update-saving"
                } else {
                    "catalog-update-finish-track"
                });
                ds::set_button_caption(world, entity, next);
            }
        }
    }
}
