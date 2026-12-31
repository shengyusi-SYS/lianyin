//! The visible dialog owns reads and retries. Submitted edits retain their existing owner.
use super::*;
use ui_widget::{ThemeTextColor, tokens};

#[derive(Component, Clone)]
struct PendingDetail {
    target: MusiclistDetailDialogTarget,
    generation: u64,
}

pub(super) fn open(world: &mut World, target: MusiclistDetailDialogTarget, generation: u64) {
    if !is_current_generation(world, generation) {
        return;
    }
    // An explicit new open may supersede this dialog's pending read, never another modal.
    let pending: Vec<_> = world
        .query_filtered::<Entity, With<PendingDetail>>()
        .iter(world)
        .collect();
    for root in pending {
        world.despawn(root);
    }
    if world
        .query_filtered::<(), With<ui_widget::DialogOverlay>>()
        .iter(world)
        .next()
        .is_some()
    {
        return;
    }
    if let MusiclistDetailDialogTarget::Remote {
        endpoint_id,
        display_name,
        musiclist_id,
        loaded_detail: Some(detail),
        ..
    } = &target
    {
        spawn_detail_dialog(
            world,
            DetailDialogData::Remote {
                endpoint_id: endpoint_id.clone(),
                display_name: display_name.clone(),
                remote_musiclist_id: musiclist_id.clone(),
                musiclist: detail.musiclist.clone(),
                revision_id: detail.revision_id.clone(),
                resolved_cover_hash: detail.resolved_cover_hash.clone(),
            },
        );
        return;
    }
    let Some(popup) = world.query_filtered::<Entity, With<PopupLayer>>().iter(world).next() else {
        return;
    };
    let i18n = world.resource::<crate::i18n::I18n>();
    let title = i18n.t("musiclist-detail");
    let close_button = (i18n.t("close"), world.resource::<ResSvgIcons>().icons.x());
    let root = ui_widget::spawn_task_dialog_with_footer(
        &mut world.commands(),
        popup,
        &title,
        680.0,
        720.0,
        close_button,
        Spawn(Node::default()),
        Spawn(Node::default()),
    );
    world.flush();
    world.entity_mut(root).insert(PendingDetail { target, generation });
    request(world, root);
}

fn status(world: &mut World, root: Entity, failed: bool) {
    let Some(body) = crate::ui::catalog_refresh::descendants(world, root)
        .into_iter()
        .find(|&entity| world.get::<ui_widget::controls::dialog::DialogBody>(entity).is_some())
    else {
        return;
    };
    let i18n = world.resource::<crate::i18n::I18n>();
    let label = i18n.t(if failed {
        "musiclist-detail-load-failed"
    } else {
        "loading"
    });
    let indicator = (!failed).then(|| ui_widget::controls::spinner::spinner(()));
    let retry = failed.then(|| {
        (
            ui_widget::design_system::labelled_button(
                (i18n.t("musiclist-detail-retry")).into(),
                ui_widget::design_system::ButtonKind::Ghost,
                None,
            ),
            bevy::ui_widgets::observe(move |_: On<ui_widget::TapActivate>, mut commands: Commands| {
                commands.queue(move |world: &mut World| request(world, root));
            }),
        )
    });
    world.entity_mut(body).despawn_children().insert(Children::spawn(Spawn((
        bevy::ui::Node {
            flex_direction: bevy::ui::FlexDirection::Column,
            align_items: bevy::ui::AlignItems::Center,
            justify_content: bevy::ui::JustifyContent::Center,
            row_gap: bevy::ui::Val::Px(16.0),
            column_gap: bevy::ui::Val::Px(16.0),
            padding: bevy::ui::UiRect::vertical(bevy::ui::Val::Px(32.0)),
            ..Default::default()
        },
        children![
            (Node::default(), Children::spawn(SpawnIter(indicator.into_iter()))),
            (Text::new(label), ThemeTextColor(tokens::TEXT_SECONDARY)),
            (Node::default(), Children::spawn(SpawnIter(retry.into_iter()))),
        ],
    ))));
}

fn request(world: &mut World, root: Entity) {
    let Some(mut pending) = world.get_mut::<PendingDetail>(root) else {
        return;
    };
    pending.generation = pending.generation.saturating_add(1);
    let pending = pending.clone();
    // Keep the existing generation used by the detail's edit/sync notifications.
    world.resource_mut::<MusiclistDetailDialogState>().generation = pending.generation;
    status(world, root, false);
    let name_characters = match &pending.target {
        MusiclistDetailDialogTarget::Local { musiclist_name, .. }
        | MusiclistDetailDialogTarget::Favorited { musiclist_name, .. }
        | MusiclistDetailDialogTarget::Remote { musiclist_name, .. } => musiclist_name.chars().count(),
    };
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let result = async {
            match pending.target {
                MusiclistDetailDialogTarget::Local { musiclist_id, .. } => {
                    let result = ivk.get_musiclist(GetMusiclistInvoke { id: musiclist_id }).await?;
                    let name_owner = if crate::ui::display_name::needs_local_name_identity(&result.music_list) {
                        ivk.get_local_identity().await.ok().map(|id| id.public_key)
                    } else {
                        None
                    };
                    Ok::<_, anyhow::Error>(DetailDialogData::Local {
                        musiclist: result.music_list,
                        can_rename: result.can_rename,
                        can_delete: result.can_delete,
                        name_owner,
                    })
                }
                MusiclistDetailDialogTarget::Favorited { musiclist_id, .. } => {
                    let result = ivk.get_musiclist(GetMusiclistInvoke { id: musiclist_id }).await?;
                    Ok(DetailDialogData::Favorited {
                        musiclist: result.music_list,
                    })
                }
                MusiclistDetailDialogTarget::Remote {
                    endpoint_id,
                    display_name,
                    musiclist_id,
                    ..
                } => {
                    let result = ivk
                        .get_remote_musiclist_detail(GetRemoteMusiclistDetailInvoke {
                            endpoint_id: endpoint_id.clone(),
                            musiclist_id: musiclist_id.clone(),
                        })
                        .await?;
                    Ok(DetailDialogData::Remote {
                        endpoint_id,
                        display_name,
                        remote_musiclist_id: musiclist_id,
                        musiclist: result.music_list,
                        revision_id: result.revision_id,
                        resolved_cover_hash: result.resolved_cover_hash,
                    })
                }
            }
        }
        .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if !is_current_generation(world, pending.generation)
                || world.get::<PendingDetail>(root).map(|state| state.generation) != Some(pending.generation)
            {
                return;
            }
            match result {
                Ok(data) => {
                    world.entity_mut(root).remove::<PendingDetail>();
                    show_detail_dialog(world, data, Some(root));
                }
                Err(error) => {
                    warn!(name_characters, error = ?error, "Failed to load musiclist dialog");
                    status(world, root, true);
                }
            }
        });
        Ok(cq)
    }));
}
