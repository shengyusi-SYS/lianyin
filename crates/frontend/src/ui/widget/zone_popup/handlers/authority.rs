use super::*;

pub(crate) fn sync_zone_popup_item_interaction_state(world: &mut World, zone_id: &str) {
    let interaction = world
        .get_resource::<PlayerStateCache>()
        .map(|cache| zone_popup_item_interaction_flags(cache, zone_id));

    let selection_disabled = interaction
        .as_ref()
        .map(|interaction| zone_popup_selection_disabled(interaction.can_select_zone))
        .unwrap_or(false);
    let controls_disabled = interaction
        .as_ref()
        .map(|interaction| !interaction.controls_allowed())
        .unwrap_or(true);

    set_zone_popup_component_disabled::<ZoneHeaderSwitchArea>(world, zone_id, selection_disabled);
    set_zone_popup_component_disabled::<ZoneHeaderSecondaryControls>(world, zone_id, false);
    set_zone_popup_component_disabled::<ZonePopupTransportControls>(world, zone_id, controls_disabled);
    sync_zone_navigation(world, zone_id, controls_disabled);
    set_zone_popup_component_disabled::<ZonePopupActionButton>(world, zone_id, controls_disabled);
    set_zone_popup_component_disabled::<ZonePopupVolumeSlider>(world, zone_id, controls_disabled);
    set_zone_popup_component_disabled::<ZonePopupProgressSlider>(world, zone_id, controls_disabled);
}

pub(super) fn sync_zone_navigation(world: &mut World, zone_id: &str, controls_disabled: bool) {
    let can_navigate = world.get_resource::<PlayerStateCache>().is_some_and(|cache| {
        let observed = cache
            .control_authority_snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.local_endpoint_id)
            .and_then(|host_endpoint_id| {
                cache.observed_snapshot(&lianyin_share::structs::zone_control::ZoneTarget {
                    zone_id: zone_id.into(),
                    host_endpoint_id,
                })
            })
            .map(|snapshot| &snapshot.player);
        observed
            .or_else(|| cache.states_by_zone.get(zone_id))
            .is_none_or(|state| state.can_navigate())
    });
    set_zone_popup_component_disabled::<super::super::build::ZonePopupNavigationButton>(
        world,
        zone_id,
        controls_disabled || !can_navigate,
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ZonePopupInteractionState {
    pub(super) can_select_zone: bool,
    pub(super) can_accept_controls: bool,
    pub(super) is_available: bool,
}

impl ZonePopupInteractionState {
    pub(crate) fn controls_allowed(&self) -> bool {
        self.can_accept_controls && self.is_available
    }
}

pub(crate) fn zone_popup_item_interaction_flags(cache: &PlayerStateCache, zone_id: &str) -> ZonePopupInteractionState {
    let liveness = cache.zone_liveness_state(zone_id);
    let can_select_zone = !matches!(
        liveness,
        lianyin_share::structs::player_state::ZoneLivenessState::Tombstoned
    );

    if let Some(viewer) = cache
        .control_authority_snapshot
        .as_ref()
        .and_then(|authority| authority.local_endpoint_id)
    {
        let target = lianyin_share::structs::zone_control::ZoneTarget {
            host_endpoint_id: viewer,
            zone_id: zone_id.to_owned(),
        };
        let read = crate::ui::playback_projection::zone_summary_reader::read_zone_target_summary(cache, &target);
        if read.snapshot.is_some() {
            let summary = cache.zone_authority_summary(zone_id);
            return ZonePopupInteractionState {
                can_select_zone,
                can_accept_controls: read.available && summary.is_some_and(|summary| summary.can_accept_controls),
                is_available: can_select_zone
                    && summary.is_none_or(|summary| summary.is_available)
                    && !matches!(
                        read.state,
                        crate::ui::playback_projection::zone_summary_reader::ZoneTargetReadState::Unavailable(_)
                    ),
            };
        }
    }
    let Some(_snapshot) = cache.control_authority_snapshot.as_ref() else {
        return ZonePopupInteractionState {
            can_select_zone,
            can_accept_controls: false,
            is_available: true,
        };
    };

    if let Some(summary) = cache.zone_authority_summary(zone_id) {
        return ZonePopupInteractionState {
            can_select_zone,
            can_accept_controls: summary.can_accept_controls,
            is_available: summary.is_available,
        };
    }

    ZonePopupInteractionState {
        can_select_zone,
        can_accept_controls: false,
        is_available: can_select_zone,
    }
}

pub(crate) fn sync_zone_popup_authority_highlight(
    commands: &mut Commands,
    target_zone_id: Option<&str>,
    cards: &Query<(Entity, &UiZoneId, &ui_widget::ThemeBackgroundColor), With<super::super::ZonePopupItem>>,
    names: &Query<(Entity, &UiZoneId, &ui_widget::ThemeTextColor), With<ZonePopupZoneName>>,
) {
    for (entity, zone_id, current) in cards.iter() {
        let background = if Some(zone_id.0.as_str()) == target_zone_id {
            ui_widget::tokens::ZONE_ACCENT_SOFT
        } else {
            ui_widget::tokens::TRANSPARENT
        };
        if current.0 != background {
            commands
                .entity(entity)
                .insert(ui_widget::ThemeBackgroundColor(background));
        }
    }

    for (entity, zone_id, current) in names.iter() {
        let name_color = if Some(zone_id.0.as_str()) == target_zone_id {
            ui_widget::tokens::ZONE_ACCENT
        } else {
            ui_widget::tokens::ZONE_TEXT
        };
        if current.0 != name_color {
            commands.entity(entity).insert(ui_widget::ThemeTextColor(name_color));
        }
    }
}
