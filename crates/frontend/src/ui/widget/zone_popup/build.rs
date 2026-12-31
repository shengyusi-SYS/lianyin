//! Zone 弹窗 UI 构建

use bevy::prelude::*;
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, ZonePopupNextMusicInvoke, ZonePopupPlayPauseInvoke, ZonePopupPrevMusicInvoke},
    player_state::{PlaybackState, ZoneId},
};
use ui_widget::TapActivate;

use crate::{plugin::AsyncTask, ui::observer::playback_failure::playback_invoke_command};

#[cfg(test)]
use super::*;

pub(crate) fn zone_popup_play_control_displays(
    playback_state: PlaybackState,
    control: Option<lianyin_share::structs::player_state::PlaybackControlProjection>,
) -> (Display, Display) {
    let control = crate::ui::playback_projection::playback_control_for_display(control, Some(playback_state));
    match control.next_action {
        lianyin_share::structs::player_state::PlaybackControlAction::Pause => (Display::Flex, Display::None),
        lianyin_share::structs::player_state::PlaybackControlAction::Play => (Display::None, Display::Flex),
    }
}

#[derive(Component)]
pub(super) struct ZonePopupTransportControls;

#[derive(Component, Default, Clone)]
pub(super) struct ZonePopupActionButton;

#[derive(Component, Default, Clone)]
pub(super) struct ZonePopupNavigationButton;

/// Existing slider control with a larger touch target in the compact layout.
#[cfg(test)]
#[derive(Component)]
pub(super) struct QuickSlider;

pub(super) fn make_play_pause_observer(zone_id: ZoneId) -> impl Fn(On<TapActivate>, Commands) + Clone {
    move |_ev: On<TapActivate>, mut commands: Commands| {
        let zone_id = zone_id.clone();
        commands.trigger(AsyncTask::playback(async move |ivk| {
            let result = ivk
                .zone_popup_play_pause(ZonePopupPlayPauseInvoke {
                    zone_id: zone_id.clone(),
                })
                .await;
            Ok(playback_invoke_command(result, "zone_popup_play_pause", Some(zone_id)))
        }));
    }
}

pub(super) fn make_zone_popup_prev_observer(zone_id: ZoneId) -> impl Fn(On<TapActivate>, Commands) + Clone {
    move |_ev: On<TapActivate>, mut commands: Commands| {
        let zone_id = zone_id.clone();
        commands.trigger(AsyncTask::playback(async move |ivk| {
            let result = ivk
                .zone_popup_prev_music(ZonePopupPrevMusicInvoke {
                    zone_id: zone_id.clone(),
                })
                .await;
            Ok(playback_invoke_command(result, "zone_popup_previous", Some(zone_id)))
        }));
    }
}

pub(super) fn make_zone_popup_next_observer(zone_id: ZoneId) -> impl Fn(On<TapActivate>, Commands) + Clone {
    move |_ev: On<TapActivate>, mut commands: Commands| {
        let zone_id = zone_id.clone();
        commands.trigger(AsyncTask::playback(async move |ivk| {
            let result = ivk
                .zone_popup_next_music(ZonePopupNextMusicInvoke {
                    zone_id: zone_id.clone(),
                })
                .await;
            Ok(playback_invoke_command(result, "zone_popup_next", Some(zone_id)))
        }));
    }
}

#[derive(Component, Default, Clone)]
pub(super) struct ZonePopupDeviceSummary;

#[cfg(test)]
mod tests {
    fn test_viewer() -> lianyin_share::EndpointId {
        "f2d1b507a87f1c15b561652df30d35ef6624dcfd0854bab9f2c2977aadf108d0"
            .parse()
            .unwrap()
    }

    #[test]
    fn collapsed_zone_summary_mounts_details_only_when_expanded() {
        use super::{ZoneExpandedSection, ZoneHeaderExpandButton, ZoneItemData, ZoneItemHeader, ZonePopupSongTitle};
        use bevy::{
            asset::{AssetApp, AssetPlugin},
            prelude::*,
        };
        let mut app = App::new();
        app.add_plugins((MinimalPlugins, AssetPlugin::default(), bevy::scene::ScenePlugin));
        app.init_resource::<Assets<Image>>()
            .init_asset::<bevy_resvg::vector::asset::SvgAsset>();
        let icons = crate::plugin::svg_icon::Icons::new(app.world().resource::<AssetServer>().clone());
        let i18n = crate::i18n::build_i18n("en");
        let data = |expanded| ZoneItemData {
            zone_id: "zone-a".into(),
            name: "Room".into(),
            playback_state: PlaybackState::Stopped,
            playback_control: None,
            volume: 1.0,
            can_select_zone: true,
            can_accept_controls: false,
            is_available: true,
            is_authority_current: false,
            is_expanded: expanded,
            current_track_title: Some("Current song".into()),
            current_track_artist: None,
            device_ids: Vec::new(),
            sync_snapshot: None,
        };
        let collapsed = app
            .world_mut()
            .spawn_scene(super::super::native::local(
                test_viewer(),
                data(false),
                icons.clone(),
                i18n.clone(),
            ))
            .unwrap()
            .id();
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ZoneItemHeader>>()
                .iter(app.world())
                .count(),
            1
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ZoneExpandedSection>>()
                .iter(app.world())
                .count(),
            0,
            "a collapsed summary must not create unused playback controls"
        );
        app.world_mut().despawn(collapsed);
        let mut selected = data(true);
        selected.is_authority_current = true;
        let card = app
            .world_mut()
            .spawn_scene(super::super::native::local(
                test_viewer(),
                selected.clone(),
                icons.clone(),
                i18n.clone(),
            ))
            .unwrap()
            .id();
        super::super::native::sync_local_expanded(app.world_mut(), card, test_viewer(), &selected, &icons, &i18n);
        assert_eq!(
            *app.world_mut()
                .query_filtered::<&Visibility, With<ZoneHeaderExpandButton>>()
                .single(app.world())
                .unwrap(),
            Visibility::Hidden,
            "the current Zone is already expanded"
        );
        assert_eq!(
            app.world_mut()
                .query_filtered::<Entity, With<ZoneExpandedSection>>()
                .iter(app.world())
                .count(),
            1
        );
        let title = app
            .world_mut()
            .query_filtered::<&Text, With<ZonePopupSongTitle>>()
            .single(app.world())
            .unwrap();
        assert_eq!(
            title.0, "Current song",
            "the expanded detail must use current projection data"
        );
    }

    use super::zone_popup_play_control_displays;
    use crate::ui::widget::zone_popup::{zone_popup_controls_disabled, zone_popup_selection_disabled};
    use bevy::ui::Display;
    use lianyin_share::structs::player_state::PlaybackState;

    #[test]
    fn zone_popup_non_current_item_remains_selectable_when_summary_not_ready() {
        assert!(!zone_popup_selection_disabled(true));
        assert!(zone_popup_controls_disabled(false, true));
    }

    #[test]
    fn zone_popup_play_control_mapping_matches_backend_action_contract() {
        assert_eq!(
            zone_popup_play_control_displays(PlaybackState::Playing, None),
            (Display::Flex, Display::None)
        );
        assert_eq!(
            zone_popup_play_control_displays(PlaybackState::Buffering, None),
            (Display::Flex, Display::None)
        );
        assert_eq!(
            zone_popup_play_control_displays(PlaybackState::Paused, None),
            (Display::None, Display::Flex)
        );
        assert_eq!(
            zone_popup_play_control_displays(PlaybackState::Stopped, None),
            (Display::None, Display::Flex)
        );
        assert_eq!(
            zone_popup_play_control_displays(PlaybackState::Pausing, None),
            (Display::None, Display::Flex)
        );
        assert_eq!(
            zone_popup_play_control_displays(PlaybackState::Error, None),
            (Display::None, Display::Flex)
        );
    }
}
