use crate::router_setup::*;
use crate::{plugin::AsyncTask, plugin::svg_icon::ResSvgIcons, router_setup::R_MUSICLISTS, ui::popup::PopupLayer};
use bevy::{ecs::world::CommandQueue, prelude::*, ui_widgets::Activate};
use lianyin_share::structs::{
    invoke::{DeleteMusiclistInvoke, InvokeSenderTrait},
    music_list::MusicListId,
};
use ui_widget::{ThemeTextColor, tokens};

#[derive(Event)]
pub(crate) struct OpenDeleteMusiclistDialog {
    pub musiclist_id: MusicListId,
    pub musiclist_name: String,
}

#[derive(Event)]
pub(super) struct ConfirmDeleteMusiclist {
    pub musiclist_id: MusicListId,
}

#[derive(Event)]
pub(super) struct NavigateAfterAction {
    pub route_id: &'static str,
    pub params: PageArgs,
}

pub(super) fn on_open_delete_dialog(
    ev: On<OpenDeleteMusiclistDialog>,
    mut commands: Commands,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    popup_layers: Query<Entity, With<PopupLayer>>,
) {
    let Ok(popup_layer) = popup_layers.single() else {
        warn!("PopupLayer not found");
        return;
    };

    let musiclist_id = ev.musiclist_id.clone();
    let musiclist_name = ev.musiclist_name.clone();
    let musiclist_id_for_footer = musiclist_id.clone();

    let title = i18n.t("musiclist-delete-title");
    let mut confirm_args = fluent_bundle::FluentArgs::new();
    confirm_args.set("name", musiclist_name.clone());
    let confirm_msg = i18n.t_args("musiclist-delete-confirm", &confirm_args);
    let cancel_label = i18n.t("cancel");
    let delete_label = i18n.t("delete");

    ui_widget::spawn_dialog_with_footer(
        &mut commands,
        popup_layer,
        title.as_str(),
        420.0,
        (i18n.t("close"), icons.icons.x()),
        SpawnWith(move |body: &mut ChildSpawner| {
            body.spawn((
                Text::new(confirm_msg),
                (
                    TextFont {
                        font_size: bevy::text::FontSize::Px(14.0),
                        ..default()
                    },
                    bevy::text::LineHeight::RelativeToFont(1.625),
                ),
                ThemeTextColor(tokens::TEXT_SECONDARY),
            ));
        }),
        Some(SpawnWith(move |footer: &mut ChildSpawner| {
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (cancel_label).into(),
                    ui_widget::design_system::ButtonKind::Secondary,
                    None,
                ),
                bevy::ui_widgets::observe(|ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ));

            let musiclist_id = musiclist_id_for_footer.clone();
            footer.spawn((
                ui_widget::design_system::labelled_button(
                    (delete_label).into(),
                    ui_widget::design_system::ButtonKind::Destructive,
                    None,
                ),
                bevy::ui_widgets::observe(move |ev: On<Activate>, mut commands: Commands| {
                    commands.trigger(ConfirmDeleteMusiclist {
                        musiclist_id: musiclist_id.clone(),
                    });
                    commands.trigger(ui_widget::RequestDialogClose { entity: ev.entity });
                }),
            ));
        })),
    );
}

pub(super) fn on_confirm_delete(ev: On<ConfirmDeleteMusiclist>, mut commands: Commands) {
    let musiclist_id = ev.musiclist_id.clone();
    info!("Confirming delete for musiclist: {}", musiclist_id);
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        ivk.delete_musiclist(DeleteMusiclistInvoke { musiclist_id }).await?;

        cq.push(move |world: &mut World| {
            world.trigger(NavigateAfterAction {
                route_id: R_MUSICLISTS,
                params: PageArgs::new(),
            });
        });

        Ok(cq)
    }));
}

pub(super) fn on_navigate_after_action(ev: On<NavigateAfterAction>, mut router: PageNavigator) {
    if let Err(err) = router.push(page_location(ev.route_id, ev.params.clone())) {
        error!(?err, route_id = ev.route_id, "NavigateAfterAction push failed");
    }
}
