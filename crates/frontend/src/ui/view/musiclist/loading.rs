//! Initial detail loading belongs to the published page, not the card that opened it.
use super::*;
use lianyin_share::structs::invoke::{MaterializeRemoteMusiclistSnapshotInvoke, RemoteMusiclistUnavailable};

#[derive(Component, Clone)]
struct LoadTarget {
    musiclist_id: String,
    endpoint_id: Option<String>,
}

#[derive(Component)]
struct RetryLoad(Entity);

#[derive(Component)]
struct BackFromLoad;

pub(super) fn install(app: &mut App) {
    app.add_observer(on_retry).add_observer(on_back);
}

pub(super) fn start(world: &mut World, owner: Entity, params: &PageArgs) {
    world.entity_mut(owner).insert(LoadTarget {
        musiclist_id: params.raw("id").unwrap_or_default().to_owned(),
        endpoint_id: params.raw("endpoint_id").map(str::to_owned),
    });
    load(world, owner);
}

pub(super) fn load(world: &mut World, owner: Entity) {
    let Some(target) = world.get::<LoadTarget>(owner).cloned().or_else(|| {
        world.get::<MusiclistCurrentSort>(owner).map(|current| LoadTarget {
            musiclist_id: current.musiclist_id.clone(),
            endpoint_id: None,
        })
    }) else {
        return;
    };
    let Some(mut current) = world.get_mut::<MusiclistCurrentSort>(owner) else {
        return;
    };
    current.render_generation = current.render_generation.wrapping_add(1);
    let generation = current.render_generation;
    let expected_id = current.musiclist_id.clone();
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    if let Some(endpoint_id) = &target.endpoint_id {
        world.entity_mut(owner).insert(RemoteMusiclistDetailAvailability {
            endpoint_id: endpoint_id.clone(),
        });
    }
    clear_status(world, owner);
    if world.get::<MusicListDataSource>(owner).is_none() {
        show_status(world, owner, &i18n, false);
    }
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = if let Some(endpoint_id) = &target.endpoint_id {
            ivk.materialize_remote_musiclist_snapshot(MaterializeRemoteMusiclistSnapshotInvoke {
                endpoint_id: endpoint_id.clone(),
                musiclist_id: target.musiclist_id.clone(),
            })
            .await
            .map(|snapshot| LoadResult::Materialized(snapshot.local_musiclist_id))
        } else {
            build_musiclist(ivk, target.musiclist_id.clone(), owner, i18n.clone(), generation)
                .await
                .map(LoadResult::Content)
        };
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            match musiclist_build_apply_decision(world, owner, &expected_id, generation, target.endpoint_id.as_deref())
            {
                MusiclistBuildApplyDecision::Stale => return,
                MusiclistBuildApplyDecision::RemoteUnavailable => {
                    show_unavailable(world, owner, &i18n);
                    return;
                }
                MusiclistBuildApplyDecision::Apply => {}
            }
            match result {
                Ok(LoadResult::Materialized(id)) => {
                    // Materialization changes the business identity. Replace this visit only;
                    // Back then reads the saved snapshot without fetching the remote again.
                    let current = world.get_resource::<PageNavigationState>().is_some_and(|nav| {
                        !nav.has_pending() && nav.current().and_then(|page| page.instance()) == Some(owner)
                    });
                    if !current {
                        return;
                    }
                    let result = with_page_navigation(world, |nav| {
                        nav.replace(page_location(R_MUSICLIST_DETAIL, PageArgs::from([("id", id)])))
                    });
                    if !matches!(result, Some(Ok(_))) {
                        warn!(?result, "Resolved musiclist navigation failed");
                        show_status(world, owner, &i18n, true);
                    }
                }
                Ok(LoadResult::Content(mut content)) => {
                    clear_status(world, owner);
                    content.apply(world);
                }
                Err(error) if error.is::<RemoteMusiclistUnavailable>() => show_unavailable(world, owner, &i18n),
                Err(error) => {
                    warn!(musiclist_id = %target.musiclist_id, endpoint_id = ?target.endpoint_id,
                        error = ?error, "Failed to load musiclist detail");
                    show_status(world, owner, &i18n, true);
                }
            }
        });
        Ok(cq)
    }));
}

enum LoadResult {
    Materialized(String),
    Content(CommandQueue),
}

#[derive(Component)]
struct LoadStatus;

fn clear_status(world: &mut World, owner: Entity) {
    let children: Vec<_> = world.get::<Children>(owner).into_iter().flatten().copied().collect();
    for child in children {
        if world.get::<LoadStatus>(child).is_some() {
            world.entity_mut(child).despawn();
        }
    }
}

fn show_status(world: &mut World, owner: Entity, i18n: &crate::i18n::I18n, failed: bool) {
    clear_status(world, owner);
    let has_content = world.get::<MusicListDataSource>(owner).is_some();
    let indicator = (!failed).then(|| ui_widget::controls::spinner::spinner(()));
    let retry = failed.then(|| {
        (
            ui_widget::design_system::labelled_button(
                (i18n.t("musiclist-detail-retry")).into(),
                ui_widget::design_system::ButtonKind::Ghost,
                None,
            ),
            RetryLoad(owner),
        )
    });
    let content = (
        Name::new("musiclist_load_status"),
        LoadStatus,
        Node {
            width: Val::Percent(100.0),
            height: if has_content { Val::Auto } else { Val::Percent(100.0) },
            flex_direction: FlexDirection::Column,
            align_items: AlignItems::Center,
            justify_content: JustifyContent::Center,
            flex_shrink: 0.0,
            row_gap: Val::Px(16.0),
            padding: UiRect::all(Val::Px(16.0)),
            ..default()
        },
        children![
            (
                bevy::ui::Node {
                    align_items: bevy::ui::AlignItems::Center,
                    justify_content: bevy::ui::JustifyContent::Center,
                    ..Default::default()
                },
                Children::spawn(SpawnIter(indicator.into_iter()))
            ),
            (
                Text::new(i18n.t(if failed {
                    "musiclist-detail-load-failed"
                } else {
                    "loading"
                })),
                bevy::text::TextFont {
                    font_size: bevy::text::FontSize::Px(14.0),
                    ..Default::default()
                },
                ThemeTextColor(tokens::TEXT_SECONDARY)
            ),
            (
                bevy::ui::Node {
                    align_items: bevy::ui::AlignItems::Center,
                    row_gap: bevy::ui::Val::Px(12.0),
                    column_gap: bevy::ui::Val::Px(12.0),
                    ..Default::default()
                },
                children![
                    (
                        ui_widget::design_system::labelled_button(
                            (i18n.t("musiclist-detail-back")).into(),
                            ui_widget::design_system::ButtonKind::Ghost,
                            None
                        ),
                        BackFromLoad
                    ),
                    (Children::spawn(SpawnIter(retry.into_iter())), Node::default()),
                ]
            ),
        ],
    );
    let status = world.spawn(content).id();
    world.entity_mut(owner).insert_children(0, &[status]);
}

pub(super) fn show_unavailable(world: &mut World, owner: Entity, i18n: &crate::i18n::I18n) {
    world
        .entity_mut(owner)
        .despawn_children()
        .remove::<MusicListDataSource>();
    show_status(world, owner, i18n, true);
}

fn on_retry(event: On<TapActivate>, buttons: Query<&RetryLoad>, mut commands: Commands) {
    let Ok(button) = buttons.get(event.entity) else { return };
    let owner = button.0;
    commands.queue(move |world: &mut World| load(world, owner));
}

fn on_back(event: On<TapActivate>, buttons: Query<(), With<BackFromLoad>>, mut navigator: PageNavigator) {
    if buttons.contains(event.entity) {
        navigator.back_or_parent();
    }
}
