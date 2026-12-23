//! Presentation of the current bounded comparison; operation state stays in the parent owner.
use super::{
    CatalogDialogAction, CatalogGroupChoice, CatalogUpdateDecision, CatalogUpdatePhase, MetadataGroup, ReviewAction,
    ReviewPanel, presentation,
};
use crate::{i18n::I18n, plugin::svg_icon::SvgIconsArc};
use bevy::{a11y::AccessibilityNode, ui::Checked};
use bevy::{prelude::*, ui::InteractionDisabled, ui_widgets::observe};
use bevy_flair::prelude::ClassList;
use lianyin_share::structs::catalog_metadata::CatalogGroupDifference;
use ui_widget::design_system as ds;
use ui_widget::{ThemeBackgroundColor, tokens};

#[derive(Component, Clone)]
struct ReviewControl(ReviewAction);
#[derive(Component)]
struct SelectionCount;
#[derive(Component)]
struct OverviewStatus {
    groups: usize,
}

fn action(
    parent: &mut ChildSpawner,
    label: String,
    command: CatalogDialogAction,
    primary: bool,
    quiet: bool,
    disabled: bool,
) {
    let kind = if primary {
        ds::ButtonKind::Primary
    } else if quiet {
        ds::ButtonKind::Ghost
    } else {
        ds::ButtonKind::Secondary
    };
    let control = ReviewControl(command.action.clone());
    let mut entity = parent.spawn((
        ds::touch_button(label, kind, None),
        control,
        observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
            commands.trigger(command.clone());
        }),
    ));
    if disabled {
        entity.insert(InteractionDisabled);
    }
}

pub(super) fn header(parent: &mut ChildSpawner, panel: &ReviewPanel, i18n: &I18n, icons: SvgIconsArc) {
    if panel.phase != CatalogUpdatePhase::Fetching {
        let command = CatalogDialogAction {
            action: if panel.difference.is_some() {
                ReviewAction::Select(usize::MAX)
            } else {
                ReviewAction::Next
            },
            ..panel.action.clone()
        };
        parent.spawn((
            Name::new("catalog_update_back_list"),
            review_navigation(
                i18n.t(if panel.difference.is_some() {
                    "catalog-update-back-list"
                } else {
                    "musiclist-detail-back"
                }),
                icons.arrow_left(),
                command,
            ),
        ));
    }
    let (title, subtitle, cover) = if let Some(difference) = &panel.difference {
        let meta = &difference.current.meta;
        (
            if meta.title.is_empty() {
                meta.file_name.clone()
            } else {
                meta.title.clone()
            },
            format!("{} · {}", meta.artist, panel.display_name),
            Some(meta.cover_hash.clone()),
        )
    } else {
        (
            i18n.t(if panel.phase == CatalogUpdatePhase::Reviewing {
                "catalog-update-review-title"
            } else {
                "catalog-update-result-title"
            }),
            panel.display_name.clone(),
            None,
        )
    };
    presentation::header(parent, title, subtitle, cover, icons, i18n.t("close"));
}

fn review_navigation(label: String, icon: bevy_resvg::prelude::UiSvg, command: CatalogDialogAction) -> impl Bundle {
    (
        ds::icon_button_root(label, ds::ButtonKind::Ghost),
        Node {
            width: Val::Px(44.0),
            height: Val::Px(44.0),
            flex_shrink: 0.0,
            ..default()
        },
        children![ds::button_icon(icon)],
        observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| commands.trigger(command.clone())),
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
                        let selected = panel.drafts.contains(&choice);
                        let command = CatalogDialogAction {
                            action: ReviewAction::Choose(choice),
                            ..panel.action.clone()
                        };
                        let mut accessible = accesskit::Node::new(accesskit::Role::Button);
                        let action = i18n.t(if accept {
                            "catalog-update-accept"
                        } else {
                            "catalog-update-keep"
                        });
                        accessible.set_label(format!("{action} · {title}"));
                        accessible.set_toggled(if selected {
                            accesskit::Toggled::True
                        } else {
                            accesskit::Toggled::False
                        });
                        let mut button = row.spawn((
                            ds::choice_button(),
                            AccessibilityNode(accessible),
                            ReviewControl(command.action.clone()),
                            Name::new(format!(
                                "catalog_compare_{}_{}",
                                group.group.key(),
                                if accept { "remote" } else { "local" }
                            )),
                            observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                                commands.trigger(command.clone());
                            }),
                        ));
                        if panel.busy {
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
    let ended = super::ended(panel.phase);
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
                        if panel.phase == CatalogUpdatePhase::Aborted {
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
                        if panel.phase == CatalogUpdatePhase::Aborted
                            && panel
                                .failure
                                .is_some_and(|failure| failure != super::CatalogUpdateFailure::Cancelled)
                        {
                            "catalog-update-error"
                        } else if panel.phase == CatalogUpdatePhase::Aborted {
                            "catalog-update-stopped-short"
                        } else if panel.failed || !panel.complete {
                            "catalog-update-partial"
                        } else {
                            "catalog-update-finished-short"
                        },
                    ),
                    18.0,
                    tokens::TEXT_PRIMARY,
                ));
                if panel.failed_scopes.is_empty() {
                    if let Some(failure) = panel.failure {
                        result.spawn(presentation::text(
                            i18n.t(super::failure_key(failure)),
                            11.0,
                            tokens::TEXT_MUTED,
                        ));
                    }
                }
                for scope in &panel.failed_scopes {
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
    let counts = &panel.counts;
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
    if panel.phase == CatalogUpdatePhase::Fetching {
        parent.spawn((
            presentation::text(i18n.t("catalog-update-background"), 15.0, tokens::TEXT_PRIMARY),
            Node {
                padding: UiRect::vertical(Val::Px(24.0)),
                ..default()
            },
        ));
        return;
    }
    if let Some(difference) = &panel.difference {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("current", panel.track_position + 1);
        args.set("total", panel.track_count);
        parent
            .spawn(Node {
                align_items: AlignItems::Center,
                flex_wrap: FlexWrap::Wrap,
                justify_content: JustifyContent::SpaceBetween,
                padding: UiRect::top(Val::Px(8.0)),
                ..default()
            })
            .with_children(|heading| {
                heading.spawn(presentation::text(
                    i18n.t_args("catalog-update-track-position", &args),
                    13.0,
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
                                panel.track_position.checked_sub(1),
                            ),
                            (
                                "catalog_review_next",
                                "catalog-update-next",
                                icons.chevron_right(),
                                (panel.track_position + 1 < panel.track_count).then_some(panel.track_position + 1),
                            ),
                        ] {
                            let mut button = navigation.spawn((
                                Name::new(name),
                                review_navigation(
                                    i18n.t(label),
                                    icon,
                                    CatalogDialogAction {
                                        action: ReviewAction::Select(index.unwrap_or(panel.track_position)),
                                        ..panel.action.clone()
                                    },
                                ),
                            ));
                            if let Some(index) = index {
                                button.insert(ReviewControl(ReviewAction::Select(index)));
                            }
                            if index.is_none() || panel.busy {
                                button.insert(InteractionDisabled);
                            }
                        }
                    });
            });
        for group in &difference.groups {
            compare_group(parent, panel, difference, group, i18n, &icons);
        }
        parent.spawn(Node {
            height: Val::Px(24.0),
            ..default()
        });
    } else {
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("count", panel.tracks.len() as i64);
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
                args.set(
                    "count",
                    panel.tracks.iter().map(|track| track.groups.len()).sum::<usize>() as i64,
                );
                heading.spawn((
                    OverviewStatus {
                        groups: panel.tracks.iter().map(|track| track.groups.len()).sum(),
                    },
                    presentation::text(
                        if panel.busy {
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
                    CatalogDialogAction {
                        action: ReviewAction::Stop,
                        ..panel.action.clone()
                    },
                    false,
                    true,
                    panel.busy,
                );
            });
        for (index, difference) in panel.tracks.iter().enumerate() {
            let command = CatalogDialogAction {
                action: ReviewAction::Select(index),
                ..panel.action.clone()
            };
            let difference = difference.clone();
            let i18n = i18n.clone();
            let icons = icons.clone();
            let mut row_button = parent.spawn((
                ui_widget::design_system::button_root(ui_widget::design_system::ButtonKind::Ghost),
                ReviewControl(command.action.clone()),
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
                observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                    commands.trigger(command.clone());
                }),
                Children::spawn(SpawnWith(move |row: &mut ChildSpawner| {
                    row.spawn(super::super::lib_item::library_cover_bundle(
                        icons.clone(),
                        difference.current.meta.cover_hash.clone(),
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
                })),
            ));
            if panel.busy {
                row_button.insert(InteractionDisabled);
            }
        }
    }
}

pub(super) fn footer(parent: &mut ChildSpawner, panel: &ReviewPanel, i18n: &I18n) {
    if let Some(difference) = &panel.difference {
        let chosen = difference
            .groups
            .iter()
            .filter(|group| {
                panel
                    .drafts
                    .iter()
                    .any(|choice| choice.remote_music_id == difference.remote_music_id && choice.group == group.group)
            })
            .count();
        let mut args = fluent_bundle::FluentArgs::new();
        args.set("selected", chosen as i64);
        args.set("total", difference.groups.len() as i64);
        parent.spawn((
            SelectionCount,
            presentation::text(
                i18n.t_args("catalog-update-selected-count", &args),
                11.0,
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
                    i18n.t(if panel.busy {
                        "catalog-update-saving"
                    } else {
                        "catalog-update-finish-track"
                    }),
                    CatalogDialogAction {
                        action: ReviewAction::SubmitTrack(difference.remote_music_id.clone()),
                        ..panel.action.clone()
                    },
                    true,
                    false,
                    panel.busy || chosen != difference.groups.len(),
                )
            });
    } else if panel.phase == CatalogUpdatePhase::Reviewing {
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
                for (label, decision, primary) in [
                    ("catalog-update-keep-all", CatalogUpdateDecision::KeepRemaining, false),
                    (
                        "catalog-update-accept-all",
                        CatalogUpdateDecision::AcceptRemaining,
                        true,
                    ),
                ] {
                    action(
                        row,
                        i18n.t(label),
                        CatalogDialogAction {
                            action: ReviewAction::Decide(decision),
                            ..panel.action.clone()
                        },
                        primary,
                        false,
                        panel.busy,
                    );
                }
            });
    } else {
        if panel.phase == CatalogUpdatePhase::Fetching {
            action(
                parent,
                i18n.t("catalog-update-stop"),
                CatalogDialogAction {
                    action: ReviewAction::Stop,
                    ..panel.action.clone()
                },
                false,
                true,
                panel.busy,
            );
        }
        let can_retry = panel.phase == CatalogUpdatePhase::Finished && !panel.failed_scopes.is_empty();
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
                    i18n.t(if panel.phase == CatalogUpdatePhase::Fetching {
                        "catalog-update-collapse"
                    } else {
                        "catalog-update-close"
                    }),
                    CatalogDialogAction {
                        action: ReviewAction::Next,
                        ..panel.action.clone()
                    },
                    !can_retry,
                    can_retry,
                    false,
                );
                if can_retry {
                    action(
                        actions,
                        i18n.t("catalog-update-retry"),
                        CatalogDialogAction {
                            action: ReviewAction::Retry,
                            ..panel.action.clone()
                        },
                        true,
                        false,
                        panel.busy,
                    );
                }
            });
    }
}

/// A choice or busy transition changes controls, not the comparison's identity or content.
pub(super) fn refresh_controls(world: &mut World, root: Entity, panel: &ReviewPanel, i18n: &I18n) {
    let mut children_query = world.query::<&Children>();
    let entities: Vec<_> = children_query.query(world).iter_descendants::<Children>(root).collect();
    let chosen = panel.difference.as_ref().map_or(0, |difference| {
        difference
            .groups
            .iter()
            .filter(|group| {
                panel
                    .drafts
                    .iter()
                    .any(|choice| choice.remote_music_id == difference.remote_music_id && choice.group == group.group)
            })
            .count()
    });
    for entity in entities {
        if let Some(status) = world.get::<OverviewStatus>(entity) {
            let mut args = fluent_bundle::FluentArgs::new();
            args.set("count", status.groups as i64);
            let next = if panel.busy {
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
        if let Some(control) = world.get::<ReviewControl>(entity).cloned() {
            if let ReviewAction::Choose(choice) = &control.0 {
                let selected = panel.drafts.contains(choice);
                if selected != world.get::<Checked>(entity).is_some() {
                    if let Some(mut node) = world.get_mut::<AccessibilityNode>(entity) {
                        node.set_toggled(if selected {
                            accesskit::Toggled::True
                        } else {
                            accesskit::Toggled::False
                        });
                    }
                    if selected {
                        world.entity_mut(entity).insert(Checked);
                    } else {
                        world.entity_mut(entity).remove::<Checked>();
                    }
                }
            }
            let disabled = match &control.0 {
                ReviewAction::Next | ReviewAction::Select(usize::MAX) => false,
                ReviewAction::SubmitTrack(_) => {
                    panel.busy || panel.difference.as_ref().is_none_or(|d| chosen != d.groups.len())
                }
                _ => panel.busy,
            };
            if disabled != world.get::<InteractionDisabled>(entity).is_some() {
                if disabled {
                    world.entity_mut(entity).insert(InteractionDisabled);
                } else {
                    world.entity_mut(entity).remove::<InteractionDisabled>();
                }
            }
            if matches!(control.0, ReviewAction::SubmitTrack(_)) {
                let next = i18n.t(if panel.busy {
                    "catalog-update-saving"
                } else {
                    "catalog-update-finish-track"
                });
                let texts: Vec<_> = children_query
                    .query(world)
                    .iter_descendants::<Children>(entity)
                    .collect();
                for text in texts {
                    if let Some(mut value) = world.get_mut::<Text>(text)
                        && value.0 != next
                    {
                        value.0 = next.clone();
                    }
                }
            }
        }
    }
}
