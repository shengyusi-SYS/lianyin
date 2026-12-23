//! Sharing is committed independently of the draft's unsaved text fields.
use super::{DetailDialogData, MusiclistDetailDialogContent};
use crate::{i18n::I18n, plugin::AsyncTask, ui::view::musiclists::MlShareSwitch};
use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::{Checked, InteractionDisabled},
};
use lianyin_share::structs::invoke::{InvokeSenderTrait, UpdateMusiclistSharedInvoke};
use ui_widget::controls::toast::ShowToast;

/// 歌单共享开关切换 → 调用后端更新歌单共享状态
pub(crate) fn on_ml_share_toggle(
    ev: On<bevy::ui_widgets::ValueChange<bool>>,
    mut commands: Commands,
    i18n: Res<I18n>,
    q_switch: Query<&MlShareSwitch>,
) {
    let Ok(switch) = q_switch.get(ev.source) else {
        return;
    };
    let musiclist_id = switch.0.clone();
    let shared = ev.value;
    let switch_entity = ev.source;
    let i18n = i18n.clone();
    info!(musiclist_id = %musiclist_id, shared = shared, "Musiclist share toggled");
    commands.entity(switch_entity).insert(InteractionDisabled);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let result = ivk
            .update_musiclist_shared(UpdateMusiclistSharedInvoke {
                musiclist_id: musiclist_id.clone(),
                shared,
            })
            .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            if result.is_ok() {
                apply_committed_sharing(world, &musiclist_id, shared);
            }
            if let Ok(mut entity) = world.get_entity_mut(switch_entity) {
                entity.remove::<InteractionDisabled>();
                if result.is_err() {
                    if shared {
                        entity.remove::<Checked>();
                    } else {
                        entity.insert(Checked);
                    }
                }
            }
            if let Err(error) = result {
                tracing::warn!(error = %error, "Failed to update musiclist sharing state");
                world
                    .commands()
                    .trigger(ShowToast::warning(i18n.t("musiclist-share-update-failed")).duration_ms(5000));
            }
        });
        Ok(cq)
    }));
}

fn apply_committed_sharing(world: &mut World, musiclist_id: &str, shared: bool) {
    let mut contents = world.query::<&mut MusiclistDetailDialogContent>();
    for mut content in contents.iter_mut(world) {
        match &mut content.data {
            DetailDialogData::Local { musiclist, .. } | DetailDialogData::Favorited { musiclist }
                if musiclist.id == musiclist_id =>
            {
                musiclist.shared = shared;
            }
            _ => {}
        }
    }
    // A tab can be rebuilt while the write is in flight. Apply to its current
    // control too; the destroyed control is not the owner of the committed data.
    let switches: Vec<_> = world
        .query::<(Entity, &MlShareSwitch)>()
        .iter(world)
        .filter_map(|(entity, switch)| (switch.0 == musiclist_id).then_some(entity))
        .collect();
    for entity in switches {
        if shared {
            world.entity_mut(entity).insert(Checked);
        } else {
            world.entity_mut(entity).remove::<Checked>();
        }
    }
}
