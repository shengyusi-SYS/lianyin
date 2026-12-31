//! OS opens, the cache and file details share the exact-file selection path.
//! The hosting Zone resolves exact bytes. Saving is always local.
use crate::{
    i18n::I18n,
    plugin::AsyncTask,
    ui::{
        playback_projection::selection_feedback::{selection_guard, selection_result, selection_task},
        player_state_cache::PlayerStateCache,
    },
};
use bevy::{ecs::world::CommandQueue, prelude::*};
use lianyin_share::structs::invoke::{
    CatalogEditOutcome, InvokeSenderTrait, PlayResourceFileInvoke, ResourceFileTarget, SaveToLibraryInvoke,
};
use ui_widget::controls::toast::ShowToast;

/// File availability is local to each view. Zone authority can change independently.
#[derive(Component, PartialEq)]
pub(crate) struct FilePlayButton(pub bool);

pub(crate) fn can_play(cache: Option<&PlayerStateCache>) -> bool {
    use lianyin_share::structs::permission::Permissions;
    cache.is_some_and(|cache| cache.current_action_allowed(Permissions::ZONE_TRANSPORT | Permissions::ZONE_QUEUE_EDIT))
}

pub(crate) fn sync_play_buttons(
    cache: Option<Res<PlayerStateCache>>,
    buttons: Query<(Entity, &FilePlayButton, Has<bevy::ui::InteractionDisabled>)>,
    mut commands: Commands,
) {
    if buttons.is_empty() {
        return;
    }
    let allowed = can_play(cache.as_deref());
    for (id, button, disabled) in &buttons {
        let enabled = allowed && button.0;
        if enabled == disabled {
            if enabled {
                commands.entity(id).try_remove::<bevy::ui::InteractionDisabled>();
            } else {
                commands.entity(id).try_insert(bevy::ui::InteractionDisabled);
            }
        }
    }
}

pub(crate) fn play(
    commands: &mut Commands,
    cache: Option<&PlayerStateCache>,
    i18n: &I18n,
    file: ResourceFileTarget,
    meta: Option<&lianyin_share::structs::music::MusicMeta>,
) -> bool {
    let Some(guard) = selection_guard(commands, cache, None) else {
        return false;
    };
    let zone_id = guard.target.zone_id.clone();
    let queue_name = match &file {
        ResourceFileTarget::Cache(_) => i18n.t("settings-data-audio-cache"),
        ResourceFileTarget::Library { .. } => meta.map(|m| m.title.clone()).unwrap_or_default(),
        ResourceFileTarget::Opened(_) => {
            if guard.remote.is_some()
                && let Some(zone) = cache.and_then(|cache| cache.zone_display_name(&guard.target))
                && !zone.trim().is_empty()
            {
                let mut args = fluent_bundle::FluentArgs::new();
                args.set("zone", zone);
                commands.trigger(ShowToast::info(i18n.t_args("opened-files-target", &args)));
            }
            i18n.t("queue-opened-files")
        }
    };
    let selection = meta.and_then(|m| m.selection.clone());
    let task = selection_task(commands, guard.clone(), meta.cloned(), async move |ivk| {
        let result = ivk
            .play_resource_file(PlayResourceFileInvoke {
                guard,
                file,
                selection,
                queue_name,
            })
            .await;
        Ok(selection_result(result, "play_resource_file", Some(zone_id)))
    });
    commands.trigger(task);
    true
}

pub(crate) fn save(
    request: SaveToLibraryInvoke,
    finish: impl FnOnce(&mut World, Option<CatalogEditOutcome>) -> bool + Send + Sync + 'static,
) -> AsyncTask {
    AsyncTask::spawn(async move |ivk| {
        let success = match &request {
            SaveToLibraryInvoke::Cache(_) => "audio-cache-saved",
            SaveToLibraryInvoke::Existing { .. } => "music-detail-linked-existing",
        };
        let result = ivk.save_to_library(request).await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let i18n = world.resource::<I18n>();
            let message = match &result {
                Ok(CatalogEditOutcome::Stale) => ShowToast::warning(i18n.t("catalog-position-stale")),
                Ok(CatalogEditOutcome::Applied) => ShowToast::success(i18n.t(success)),
                Err(error) => {
                    warn!(%error, "Saving the selected audio file failed");
                    ShowToast::warning(i18n.t("audio-cache-save-failed"))
                }
            };
            if finish(world, result.ok()) {
                world.commands().trigger(message);
            }
        });
        Ok(cq)
    })
}
