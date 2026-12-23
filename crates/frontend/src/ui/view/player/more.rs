//! Persistent native menu. Its local catalog target belongs to one opening,
//! while the current playback projection may continue moving to another song.
use super::*;
use crate::plugin::svg_icon::SvgIconsArc;
use crate::ui::widget::{music_detail_dialog::OpenMusicDetailDialog, music_item_menu::OpenMusiclistTargetPicker};
use bevy::{
    ui::InteractionDisabled,
    ui_widgets::{MenuButton, MenuFocusState, popover::PopoverAlign},
};
use bevy_flair::prelude::*;
use lianyin_share::structs::music::MusicMeta;
use ui_widget::{
    TapActivate,
    design_system::{self as ds, ButtonKind},
};

#[derive(Component, Default, Clone)]
struct FrozenTarget(
    Option<(
        MusicMeta,
        Option<lianyin_share::structs::player_state::HostPlaybackFile>,
    )>,
);
#[derive(Component, Default, Clone)]
struct MenuPanel;
#[derive(Component, Default, Clone)]
pub(super) struct Trigger;
#[derive(Component, Default, Clone, Copy)]
enum MusicAction {
    #[default]
    AddToMusiclist,
    Info,
}

pub(super) fn install(app: &mut App) {
    app.add_observer(opening).add_observer(activate);
}

/// Root owns the frozen target and DS popup refs; native widgets own all input,
/// navigation and closing. The same scene remains mounted across breakpoints.
pub(super) fn menu(icons: &SvgIconsArc, i18n: &I18n) -> impl Scene {
    let more_label = i18n.t("player-more");
    let add_label = i18n.t("music-item-add-to-musiclist");
    let info_label = i18n.t("player-more-info");
    let more_icon = icons.ellipsis();
    let add_icon = icons.list_plus();
    let info_icon = icons.info();
    let placement = ds::AnchoredPlacement {
        align: PopoverAlign::End,
        prefer_above: true,
        gap: 8.0,
        margin: 12.0,
        ..default()
    };
    bsn! {
        Node::default() ClassList::new("player-more-menu") FrozenTarget::default()
        ds::Popup {trigger:#Trigger,panel:#Panel}
        Children [
            #Trigger @ds::icon_button(more_label,bsn_list!{@chrome::icon(more_icon)},ButtonKind::Ghost)
            MenuButton Trigger Name::new("player-more")
            -- #Panel @ds::popup_panel_base() MenuPanel Name::new("player-more-panel")
            ClassList::new("menu ly-action-menu-panel player-more-panel")
            placement
            Children [
                @ds::menu_item(bsn_list! {
                    @ds::svg_icon(add_icon) ClassList::new("button-icon")
                    -- @ds::label(add_label, false) ClassList::new("button-label")
                })
                MusicAction::AddToMusiclist InteractionDisabled Name::new("player-more-add-to-musiclist")
                -- @ds::menu_item(bsn_list! {
                    @ds::svg_icon(info_icon) ClassList::new("button-icon")
                    -- @ds::label(info_label, false) ClassList::new("button-label")
                })
                MusicAction::Info InteractionDisabled Name::new("player-more-info")
            ]
        ]
    }
}

fn opening(event: On<Insert<MenuFocusState>>, panels: Query<&MenuFocusState, With<MenuPanel>>, mut commands: Commands) {
    if panels
        .get(event.event_target())
        .is_ok_and(|state| matches!(state, MenuFocusState::Opening(_)))
    {
        let panel = event.event_target();
        commands.queue(move |world: &mut World| capture(world, panel));
    }
}

fn capture(world: &mut World, panel: Entity) {
    let Some(owner) = world.get::<ChildOf>(panel).map(ChildOf::parent) else {
        return;
    };
    // A displayed host MusicId belongs to that host's catalog. Only a local
    // publication can supply a target for the existing local business dialogs.
    let target = if PlaybackMediaSource::from_world(world) == PlaybackMediaSource::Local {
        world
            .get_resource::<CurrentZonePlaybackProjection>()
            .filter(|projection| {
                world
                    .get_resource::<PlayerStateCache>()
                    .is_some_and(|cache| projection.target() == cache.effective_current_target())
            })
            .and_then(|projection| projection.snapshot())
            .and_then(|state| {
                Some((
                    MusicMeta {
                        id: state.music_id.clone()?,
                        selection: state.track_selection.clone(),
                        title: state.title.clone().unwrap_or_default(),
                        artist: state.artist.clone().unwrap_or_default(),
                        album: state.album.clone().unwrap_or_default(),
                        cover_hash: state.cover_hash.clone().unwrap_or_default(),
                        quality: state.quality.clone().unwrap_or_default(),
                        duration_ms: state
                            .playback_position
                            .as_ref()
                            .map_or(0, |position| position.total_ms.min(u32::MAX as u64) as u32),
                        ..default()
                    },
                    state.host_file.clone(),
                ))
            })
    } else {
        None
    };
    let enabled = target.is_some();
    if let Some(mut frozen) = world.get_mut::<FrozenTarget>(owner) {
        frozen.0 = target;
    } else {
        return;
    }
    let items = world
        .get::<Children>(panel)
        .map(|children| children.iter().collect::<Vec<_>>())
        .unwrap_or_default();
    for item in items {
        if world.get::<MusicAction>(item).is_some() {
            if enabled {
                world.entity_mut(item).remove::<InteractionDisabled>();
            } else {
                world.entity_mut(item).insert(InteractionDisabled);
            }
        }
    }
}

fn activate(
    event: On<TapActivate>,
    actions: Query<(&MusicAction, Has<InteractionDisabled>)>,
    parents: Query<&ChildOf>,
    targets: Query<(&FrozenTarget, &ds::Popup)>,
    mut commands: Commands,
) {
    let Ok((action, false)) = actions.get(event.entity) else {
        return;
    };
    let Some(((meta, file), opener)) = parents
        .iter_ancestors::<ChildOf>(event.entity)
        .find_map(|ancestor| targets.get(ancestor).ok())
        .and_then(|(target, popup)| target.0.as_ref().map(|meta| (meta, popup.trigger)))
    else {
        return;
    };
    match action {
        MusicAction::AddToMusiclist => commands.trigger(OpenMusiclistTargetPicker {
            selection: meta.selection.clone(),
            music_id: meta.id.clone(),
        }),
        MusicAction::Info => {
            commands.trigger(OpenMusicDetailDialog {
                opener,
                music_id: meta.id.clone(),
                fallback_meta: meta.clone(),
                unmaterialized_remote: false,
                origin: crate::ui::widget::music_detail_dialog::DetailOrigin::Playing(file.clone()),
            });
        }
    }
}
