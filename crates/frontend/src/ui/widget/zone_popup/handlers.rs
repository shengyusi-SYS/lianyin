//! Zone 弹窗事件处理

#[cfg(test)]
use super::build::QuickSlider;
#[cfg(test)]
use super::{
    DismissZonePopupFamily, MobileZonePanel, MobileZoneToggle, ZonePopupOverlay, ZonePopupPanel,
    build::mobile_zone_panel_bottom_offset,
};
#[cfg(test)]
use super::{ZoneExpandedSection, ZoneHeaderPlayBtnContainer};
#[cfg(test)]
use crate::plugin::safe_area::SafeAreaInsets;
#[cfg(test)]
use bevy::ui_widgets::{MenuAction, MenuEvent};

use std::collections::{HashMap, HashSet};

use bevy::{
    ecs::world::CommandQueue,
    prelude::*,
    ui::InteractionDisabled,
    ui_widgets::{SliderValue, ValueChange},
};
use lianyin_share::structs::{
    invoke::{GetZoneSyncSnapshotInvoke, InvokeSenderTrait},
    player_state::{PlaybackState, ZoneInfo},
};

use crate::{
    playback_display::{PlaybackFallbackText, display_artist, display_title, should_reset_playback_metadata},
    plugin::{AsyncTask, DeferredTask, svg_icon::ResSvgIcons},
    ui::{
        observer::playback_failure::playback_invoke_command,
        playback_projection::{
            context_reader::CurrentPlaybackContextReader,
            current_zone::CurrentZonePlaybackProjection,
            zone_summary_reader::{
                ZoneSummaryReadModel, ZoneTransportReadState, evaluate_zone_summary_kernel, read_zone_summary,
                read_zone_transport,
            },
        },
        player_state_cache::PlayerStateCache,
        ui_event::{
            ControlAuthorityChanged, DevicesChanged, MusicMetadataUpdated, PlayerStateChange, ZoneListChanged,
            ZoneSyncChanged,
        },
        widget::control_bar::{ControlBarZoneId, UiZoneId, format_time_ms},
    },
};

use super::super::zone_volume::ZoneVolumeRequests;
#[cfg(test)]
use super::super::zone_volume::dispatch_zone_volume;

use super::{
    ToggleExpand, ZoneHeaderPlayBtnPaused, ZoneHeaderPlayBtnPlaying, ZoneHeaderSecondaryControls, ZoneHeaderSwitchArea,
    ZoneItemData, ZoneItemHeader, ZonePopupArtist, ZonePopupConfiguredDeviceIds, ZonePopupCover, ZonePopupCurrentTime,
    ZonePopupDevicesSection, ZonePopupPlayBtnPaused, ZonePopupPlayBtnPlaying, ZonePopupPlayWaiting,
    ZonePopupProgressRow, ZonePopupProgressSlider, ZonePopupProgressTotalMs, ZonePopupSongTitle, ZonePopupTotalTime,
    ZonePopupUiState, ZonePopupVolumeSlider, ZonePopupVolumeText, ZonePopupZoneName,
    build::{
        ZonePopupActionButton, ZonePopupDeviceSummary, ZonePopupTransportControls, zone_device_summary,
        zone_popup_play_control_displays,
    },
    zone_popup_controls_disabled, zone_popup_selection_disabled,
};

// ─── 内联模块 ──────────────────────────────────────────────────────────────

mod cover;

pub(crate) use cover::update_zone_popup_cover;

#[derive(Resource, Default)]
pub(crate) struct ZonePopupCoverState {
    hashes_by_zone: HashMap<String, String>,
}

mod metadata;

pub(crate) use metadata::{
    apply_zone_popup_player_state, sync_zone_popup_metadata_snapshot, sync_zone_popup_transport_from_cache,
};

mod authority;

pub(crate) use authority::{
    ZonePopupInteractionState, sync_zone_popup_authority_highlight, sync_zone_popup_item_interaction_state,
    zone_popup_item_interaction_flags,
};

#[derive(Resource, Default)]
pub(crate) struct ZonePopupRoster {
    pub zones: Vec<ZoneInfo>,
    pub revision: u64,
}

pub(crate) fn replay_surface(world: &mut World, owner: Entity, zones: &[ZoneInfo]) {
    let Some(viewer) = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.control_authority_snapshot.as_ref()?.local_endpoint_id)
    else {
        return;
    };
    let Some(icons) = world.get_resource::<ResSvgIcons>().map(|icons| icons.icons.clone()) else {
        return;
    };
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    let current = world
        .resource::<PlayerStateCache>()
        .authority_zone_id()
        .unwrap_or_default()
        .to_owned();
    let expanded = world.resource::<ZonePopupUiState>().expanded_zone_id.clone();
    let lists = super::native::local_lists(world)
        .into_iter()
        .filter(|list| {
            world
                .get::<super::native::ZoneListOwner>(*list)
                .is_some_and(|binding| binding.0 == owner)
        })
        .collect::<Vec<_>>();
    for list in lists {
        rebuild_zone_list_entity(
            viewer,
            world,
            Some(list),
            zones,
            &current,
            expanded.as_deref(),
            &icons,
            &i18n,
        );
    }
    let cards = world
        .query_filtered::<Entity, With<super::RemoteQuickCard>>()
        .iter(world)
        .filter(|card| {
            std::iter::successors(Some(*card), |entity| world.get::<ChildOf>(*entity).map(ChildOf::parent))
                .any(|entity| entity == owner)
        })
        .collect::<Vec<_>>();
    for card in cards {
        patch_remote_quick_card(world, card);
    }
}

mod lifecycle;

pub(crate) use lifecycle::{
    fail_close_zone_popup_detail_if_summary_not_ready, reset_zone_popup_detail_state, schedule_zone_popup_rebuild,
};

mod replay;

pub(crate) use replay::{
    read_current_zone_item_summary_from_projection, replay_cached_zone_popup_states, replay_expanded_zone_popup_state,
};

mod rebuild;
pub(super) use rebuild::sync_native_authority;

pub(crate) use rebuild::{
    build_zone_configured_device_map, rebuild_zone_list_entity, rebuild_zone_popup_device_sections,
    sanitize_expanded_zone,
};

mod helpers;

pub(crate) use helpers::{set_progress_row_display, set_zone_popup_component_disabled};

#[cfg(test)]
pub(crate) fn sync_mobile_popup_bottom_offset(
    insets: Res<SafeAreaInsets>,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    bars: Query<(&ComputedNode, &UiGlobalTransform), With<crate::ui::widget::control_bar::UiControlBar>>,
    mut mobile_panels: Query<&mut Node, With<MobileZonePanel>>,
) {
    let geometry = windows
        .single()
        .ok()
        .zip(bars.single().ok())
        .and_then(|(window, (bar, transform))| {
            (bar.size().y > 0.0).then(|| {
                let top = (transform.affine().translation.y - bar.size().y / 2.0) * bar.inverse_scale_factor();
                let bottom = (window.height() - top).max(0.0);
                (Val::Px(bottom), Val::Px((top - insets.structural_top - 8.0).max(0.0)))
            })
        });
    let (bottom, max_height) = geometry.unwrap_or((
        mobile_zone_panel_bottom_offset(insets.structural_bottom, insets.navigation_bottom),
        Val::Vh(60.0),
    ));
    let left = Val::Px(insets.structural_left.max(insets.navigation_left));
    let right = Val::Px(insets.structural_right.max(insets.navigation_right));

    for mut node in &mut mobile_panels {
        if node.bottom != bottom {
            node.bottom = bottom;
        }
        if node.max_height != max_height {
            node.max_height = max_height;
        }
        if node.left != left {
            node.left = left;
        }
        if node.right != right {
            node.right = right;
        }
        if node.width != Val::Auto {
            node.width = Val::Auto;
        }
    }
}

/// A panel belongs to its current layout; close it when resizing crosses layouts.
#[cfg(test)]
pub(crate) fn dismiss_inactive_zone_popup(
    breakpoint: Option<Res<crate::ui::viewport::ViewportSize>>,
    desktop: Query<&Node, (With<ZonePopupPanel>, Without<QuickSlider>)>,
    mobile: Query<&Node, (With<MobileZonePanel>, Without<QuickSlider>)>,
    mut sliders: Query<&mut Node, (With<QuickSlider>, Without<ZonePopupPanel>, Without<MobileZonePanel>)>,
    mut commands: Commands,
) {
    let Some(breakpoint) = breakpoint else { return };
    if !breakpoint.is_changed() {
        return;
    }
    let height = quick_slider_height(*breakpoint);
    for mut slider in &mut sliders {
        if slider.height != height {
            slider.height = height;
        }
    }
    let inactive_is_open = if *breakpoint < crate::ui::viewport::ViewportSize::Medium {
        desktop.iter().any(|node| node.display != Display::None)
    } else {
        mobile.iter().any(|node| node.display != Display::None)
    };
    if inactive_is_open {
        commands.trigger(DismissZonePopupFamily);
    }
}

#[cfg(test)]
fn quick_slider_height(breakpoint: crate::ui::viewport::ViewportSize) -> Val {
    if breakpoint < crate::ui::viewport::ViewportSize::Medium {
        Val::Px(44.0)
    } else {
        Val::Px(32.0)
    }
}

#[cfg(test)]
pub(super) fn initialize_quick_slider(
    event: On<Add<QuickSlider>>,
    breakpoint: Option<Res<crate::ui::viewport::ViewportSize>>,
    mut sliders: Query<(&mut Node, Option<&UiZoneId>, Has<ZonePopupVolumeSlider>), With<QuickSlider>>,
    requests: Option<Res<ZoneVolumeRequests>>,
    mut commands: Commands,
) {
    if let Ok((mut slider, zone, is_volume)) = sliders.get_mut(event.entity) {
        if let Some(breakpoint) = breakpoint {
            let height = quick_slider_height(*breakpoint);
            if slider.height != height {
                slider.height = height;
            }
        }
        if is_volume && let Some(preview) = zone.and_then(|zone| requests.as_ref()?.local_preview(&zone.0)) {
            commands.entity(event.entity).insert(SliderValue(preview));
        }
    }
}

/// ZonePopup 进度条拖拽标记组件
#[derive(Component)]
pub(crate) struct ZonePopupProgressDragging;

// ─── 菜单事件 ──────────────────────────────────────────────────────────────

#[cfg(test)]
pub(crate) fn sync_zone_popup_trigger_style(
    panels: Query<(&Node, Option<&ChildOf>), With<ZonePopupPanel>>,
    mobile_panels: Query<&Node, With<MobileZonePanel>>,
    triggers: Query<(
        Entity,
        &super::ZonePopupTrigger,
        &ui_widget::ThemeHoverBackgroundColor,
        Option<&ChildOf>,
    )>,
    mut commands: Commands,
) {
    for (entity, trigger, colors, parent) in &triggers {
        let open = if trigger.mobile {
            mobile_panels.iter().any(|node| node.display != Display::None)
        } else {
            panels.iter().any(|(node, panel_parent)| {
                node.display != Display::None
                    && parent.is_none_or(|parent| panel_parent.is_some_and(|owner| owner.parent() == parent.parent()))
            })
        };
        let normal = if open {
            ui_widget::tokens::ACCENT_ACTIVE
        } else {
            ui_widget::tokens::ACCENT_DIM
        };
        if colors.normal != normal {
            commands
                .entity(entity)
                .insert(ui_widget::ThemeHoverBackgroundColor::new(
                    normal,
                    ui_widget::tokens::ACCENT_ACTIVE,
                ));
        }
    }
}

#[cfg(test)]
pub(crate) fn on_menu_event(event: On<MenuEvent>, mut commands: Commands) {
    let anchor = event.event_target();
    let action = event.action.clone();
    commands.queue(move |world: &mut World| {
        let panel = world.get::<Children>(anchor).and_then(|children| {
            children
                .iter()
                .find(|child| world.get::<ZonePopupPanel>(*child).is_some())
        });
        let Some(panel) = panel else { return };
        let open = world
            .get::<Node>(panel)
            .is_some_and(|node| node.display != Display::None);
        let show = match action {
            MenuAction::Open(_) => true,
            MenuAction::Toggle => !open,
            MenuAction::CloseAll => false,
            MenuAction::FocusRoot => {
                if !super::surface::shown(world, anchor) {
                    return;
                }
                if let Some(opener) = world.get::<Children>(anchor).and_then(|children| {
                    children
                        .iter()
                        .find(|child| world.get::<super::ZonePopupTrigger>(*child).is_some())
                }) {
                    if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
                        focus.set(opener, bevy::input_focus::FocusCause::Navigated);
                    }
                }
                return;
            }
        };
        if show == open || (show && !super::surface::shown(world, anchor)) {
            return;
        }
        if !show {
            super::surface::hide_legacy(world, panel);
            return;
        }
        let backdrop = std::iter::successors(Some(anchor), |entity| {
            world.get::<ChildOf>(*entity).map(ChildOf::parent)
        })
        .find_map(|entity| world.get::<super::ZonePopupBackdrop>(entity).map(|backdrop| backdrop.0));
        {
            let opener = world.get::<Children>(anchor).and_then(|children| {
                children
                    .iter()
                    .find(|child| world.get::<super::ZonePopupTrigger>(*child).is_some())
            });
            world.entity_mut(panel).insert((
                bevy::input_focus::tab_navigation::TabNavigationDisabled(false),
                ui_widget::design_system::ForeignOverlay {
                    return_focus: opener,
                    backdrop,
                },
            ));
        }
        if let Some(mut node) = world.get_mut::<Node>(panel) {
            node.display = Display::Flex;
        }
        super::surface::set_backdrop(world, backdrop, true);
        if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
            focus.set(panel, bevy::input_focus::FocusCause::Navigated);
        }
        super::native::refresh(world, panel);
    });
}

#[cfg(test)]
fn set_display(commands: &mut Commands, entities: impl Iterator<Item = Entity>, display: Display) {
    for entity in entities {
        commands.entity(entity).queue(move |mut ec: EntityWorldMut| {
            if let Some(mut node) = ec.get_mut::<Node>() {
                if node.display != display {
                    node.display = display;
                }
            }
        });
    }
}

#[cfg(test)]
fn set_overlay_display(commands: &mut Commands, overlays: impl Iterator<Item = Entity>, overlay_display: Display) {
    let pickable_enabled = overlay_display != Display::None;
    let overlay_entities: Vec<Entity> = overlays.collect();
    for entity in overlay_entities {
        commands.entity(entity).queue(move |mut ec: EntityWorldMut| {
            if let Some(mut node) = ec.get_mut::<Node>() {
                node.display = overlay_display;
            }
        });

        if pickable_enabled {
            commands.entity(entity).remove::<Pickable>();
        } else {
            commands.entity(entity).insert(Pickable::IGNORE);
        }
    }
}

// ─── ControlAuthorityChanged ────────────────────────────────────────────────

pub(crate) fn on_control_authority_changed_popup(
    ev: On<ControlAuthorityChanged>,
    mut commands: Commands,
    cards: Query<(Entity, &UiZoneId, &ui_widget::ThemeBackgroundColor), With<super::ZonePopupItem>>,
    names: Query<(Entity, &UiZoneId, &ui_widget::ThemeTextColor), With<ZonePopupZoneName>>,
    hosts: Query<(Entity, &UiZoneId, &Text), With<super::ZoneQuickHostLabel>>,
    expand_buttons: Query<(Entity, &UiZoneId, &Visibility), With<super::ZoneHeaderExpandButton>>,
    i18n: Res<crate::i18n::I18n>,
) {
    let target_zone_id = ev.snapshot.local_zone_id().map(String::as_str);

    for (entity, zone, current) in &hosts {
        let label = if target_zone_id == Some(zone.0.as_str()) {
            format!(
                "{} · {}",
                i18n.t("connection-current-region"),
                i18n.t("settings-audio-source-local")
            )
        } else {
            i18n.t("settings-audio-source-local")
        };
        if current.0 != label {
            commands.entity(entity).insert(Text::new(label));
        }
    }
    for (entity, zone, current) in &expand_buttons {
        let visibility = if target_zone_id == Some(zone.0.as_str()) {
            Visibility::Hidden
        } else {
            Visibility::Visible
        };
        if *current != visibility {
            commands.entity(entity).insert(visibility);
        }
    }
    sync_zone_popup_authority_highlight(&mut commands, target_zone_id, &cards, &names);

    let target_zone_id = target_zone_id.map(str::to_string);
    commands.queue(move |world: &mut World| {
        let fallback = {
            let i18n = world.resource::<crate::i18n::I18n>().clone();
            PlaybackFallbackText {
                title: i18n.t("app-name"),
                artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
            }
        };

        let mut stale_zone_ids = HashSet::new();
        if let Some(zone_id) = world
            .get_resource::<CurrentZonePlaybackProjection>()
            .and_then(|projection| projection.zone_id().map(str::to_string))
            && target_zone_id.as_deref() != Some(zone_id.as_str())
        {
            stale_zone_ids.insert(zone_id);
        }
        if let Some(zone_id) = world
            .get_resource::<PlayerStateCache>()
            .and_then(|cache| cache.authority_zone_id().map(str::to_string))
            && target_zone_id.as_deref() != Some(zone_id.as_str())
        {
            stale_zone_ids.insert(zone_id);
        }
        if let Some(zone_id) = world.resource::<ZonePopupUiState>().expanded_zone_id.clone()
            && target_zone_id.as_deref() != Some(zone_id.as_str())
        {
            stale_zone_ids.insert(zone_id);
        }
        let zone_ids = {
            let mut query = world.query_filtered::<&UiZoneId, With<ZoneItemHeader>>();
            query.iter(world).map(|zone_id| zone_id.0.clone()).collect::<Vec<_>>()
        };
        for zone_id in &zone_ids {
            sync_zone_popup_item_interaction_state(world, zone_id);
        }
        if let Some(cache) = world.get_resource::<PlayerStateCache>() {
            for zone_id in zone_ids {
                if target_zone_id.as_deref() != Some(zone_id.as_str()) && !cache.zone_summary_projection_ready(&zone_id)
                {
                    stale_zone_ids.insert(zone_id);
                }
            }
        }

        for zone_id in &stale_zone_ids {
            reset_zone_popup_detail_state(world, zone_id, &fallback);
            sync_zone_popup_transport_from_cache(world, zone_id);
        }

        let Some(zone_to_refresh) = target_zone_id.as_deref() else {
            return;
        };

        let cached_state = world
            .get_resource::<CurrentZonePlaybackProjection>()
            .and_then(|projection| {
                (projection.zone_id() == Some(zone_to_refresh))
                    .then(|| projection.snapshot_shared())
                    .flatten()
            });

        if let Some(cached_state) = cached_state {
            apply_zone_popup_player_state(world, &cached_state, &fallback, false);
        } else {
            reset_zone_popup_detail_state(world, zone_to_refresh, &fallback);
        }
    });
    commands.queue(|world: &mut World| {
        if let Some(zones) = world
            .get_resource::<ZonePopupRoster>()
            .filter(|roster| roster.revision > 0)
            .map(|roster| roster.zones.clone())
        {
            let owners = super::native::local_lists(world)
                .into_iter()
                .filter_map(|list| world.get::<super::native::ZoneListOwner>(list).map(|owner| owner.0))
                .collect::<HashSet<_>>();
            for owner in owners {
                replay_surface(world, owner, &zones);
            }
        }
    });
}

// ─── ToggleExpand ───────────────────────────────────────────────────────────

pub(crate) fn on_toggle_expand(
    ev: On<ToggleExpand>,
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
    mut zone_popup_ui_state: ResMut<ZonePopupUiState>,
    roster: Option<Res<ZonePopupRoster>>,
) {
    let zone_id = ev.zone_id.clone();
    let i18n = i18n.clone();

    // Toggle expanded state
    if zone_popup_ui_state.expanded_zone_id.as_deref() == Some(zone_id.as_str()) {
        zone_popup_ui_state.expanded_zone_id = None;
    } else {
        zone_popup_ui_state.expanded_zone_id = Some(zone_id.clone());
    }

    commands.queue(|world: &mut World| {
        // Cached roster remains the owner of structure; pure view changes need no read.
        if let Some(zones) = world
            .get_resource::<ZonePopupRoster>()
            .filter(|roster| roster.revision > 0)
            .map(|roster| roster.zones.clone())
        {
            let owners = super::native::local_lists(world)
                .into_iter()
                .filter_map(|list| world.get::<super::native::ZoneListOwner>(list).map(|owner| owner.0))
                .collect::<HashSet<_>>();
            for owner in owners {
                replay_surface(world, owner, &zones);
            }
        }
    });
    if roster.as_ref().is_some_and(|roster| roster.revision > 0) {
        return;
    }
    commands.trigger(AsyncTask::spawn(async move |ivk| {
        let mut cq = CommandQueue::default();
        let zones = ivk.get_all_zones().await?;
        let viewer = ivk.get_local_identity().await?.public_key.parse()?;
        let configured_device_ids_by_zone = build_zone_configured_device_map(&zones);

        cq.push(move |world: &mut World| {
            let zones = world
                .get_resource::<ZonePopupRoster>()
                .filter(|roster| roster.revision > 0)
                .map(|roster| roster.zones.clone())
                .unwrap_or(zones);
            let current_zone_id = world
                .get_resource::<PlayerStateCache>()
                .and_then(|cache| cache.authority_zone_id())
                .map(str::to_string)
                .unwrap_or_default();
            let expanded = world.resource::<ZonePopupUiState>().expanded_zone_id.clone();
            let lists = super::native::local_lists(world);
            let icons_arc = world.resource::<ResSvgIcons>().icons.clone();
            for list in lists {
                rebuild_zone_list_entity(
                    viewer,
                    world,
                    Some(list),
                    &zones,
                    &current_zone_id,
                    expanded.as_deref(),
                    &icons_arc,
                    &i18n,
                );
            }

            rebuild_zone_popup_device_sections(
                viewer,
                world,
                &i18n,
                Some(zone_id.as_str()),
                Some(&configured_device_ids_by_zone),
            );
            let fallback = PlaybackFallbackText {
                title: i18n.t("app-name"),
                artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
            };
            replay_expanded_zone_popup_state(world, expanded.as_deref(), &fallback);
        });
        Ok(cq)
    }));
}

// ─── Volume Slider ──────────────────────────────────────────────────────────

pub(crate) fn on_popup_vol_slider_changed(
    ev: On<ValueChange<f32>>,
    mut commands: Commands,
    sliders: Query<
        (Option<&UiZoneId>, Option<&super::RemoteQuickPart>),
        Or<(With<ZonePopupVolumeSlider>, With<super::RemoteQuickPart>)>,
    >,
    cards: Query<(&super::RemoteQuickCard, Has<super::RemoteQuickUnavailable>)>,
    parts: Query<&super::RemoteQuickParts>,
    mut requests: ResMut<ZoneVolumeRequests>,
) {
    let Ok((zone_id, remote)) = sliders.get(ev.event_target()) else {
        return;
    };
    if !ev.value.is_finite() {
        return;
    }
    let route = if let Some(part) = remote {
        if !matches!(part.kind, super::RemoteQuickPartKind::Volume) {
            return;
        }
        let Ok((card, false)) = cards.get(part.owner) else {
            return;
        };
        Some(card.clone())
    } else if zone_id.is_some() {
        None
    } else {
        return;
    };
    let value = ev.value.clamp(0.0, 100.0);
    let display = value.round() as u8;
    match route {
        Some(card) => requests.submit_remote(card, value, ev.is_final, ev.event_target()),
        None => {
            let Some(zone) = zone_id else { return };
            requests.submit_local(zone.0.clone(), value, ev.is_final, ev.event_target());
        }
    }
    let zone_id = zone_id.map(|zone| zone.0.clone());
    let remote_text = remote.and_then(|part| parts.get(part.owner).ok()).and_then(|parts| {
        parts
            .0
            .iter()
            .find_map(|(entity, kind)| matches!(kind, super::RemoteQuickPartKind::VolumeText).then_some(*entity))
    });
    commands.queue(move |world: &mut World| {
        if let Some(zone_id) = zone_id {
            let mut q = world.query_filtered::<(&mut Text, &UiZoneId), With<ZonePopupVolumeText>>();
            for (mut text, id) in q.iter_mut(world) {
                if id.0 == zone_id {
                    **text = display.to_string();
                }
            }
        }
        if let Some(entity) = remote_text
            && let Ok(mut entity) = world.get_entity_mut(entity)
        {
            entity.insert((
                Text::new(display.to_string()),
                super::RemoteQuickDisplayedNumber(display as u64),
            ));
        }
    });
}

// ─── Progress Drag Start ────────────────────────────────────────────────────

// ─── Progress Slider Changed ────────────────────────────────────────────────

pub(crate) fn on_popup_progress_changed(
    ev: On<ValueChange<f32>>,
    sliders: Query<(&ZonePopupProgressTotalMs, &UiZoneId), With<ZonePopupProgressSlider>>,
    mut current_times: Query<(&mut Text, &UiZoneId), With<ZonePopupCurrentTime>>,
    native: Query<(), With<super::native::NativeZonePresentation>>,
    mut commands: Commands,
) {
    if !native.contains(ev.source) && sliders.contains(ev.source) {
        let source = ev.source;
        let value = ev.value;
        let final_value = ev.is_final;
        commands.queue(move |world: &mut World| super::native::commit_local_seek(world, source, value, final_value));
    }
    if let Ok((total_ms_comp, zone_id)) = sliders.get(ev.event_target()) {
        let total_ms = total_ms_comp.total_ms;
        if total_ms == 0 {
            return;
        }
        let new_pct = ev.value.clamp(0.0, 100.0);
        let position_ms = ((new_pct as f64 / 100.0) * total_ms as f64) as u64;
        let current_time_str = format_time_ms(position_ms);

        for (mut text, id) in &mut current_times {
            if id.0 == zone_id.0 && text.as_str() != current_time_str {
                **text = current_time_str.clone();
            }
        }
    }
}

// ─── Progress Drag End ──────────────────────────────────────────────────────

// ─── MusicMetadataUpdated ───────────────────────────────────────────────────

pub(crate) fn on_popup_music_metadata_updated(
    ev: On<MusicMetadataUpdated>,
    cache: Res<PlayerStateCache>,
    projection: Option<Res<CurrentZonePlaybackProjection>>,
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
) {
    let fallback = PlaybackFallbackText {
        title: i18n.t("app-name"),
        artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
    };

    let current_zone_id = projection
        .as_ref()
        .and_then(|projection| CurrentPlaybackContextReader::local_zone_id(projection, &cache).map(str::to_string));
    let mut affected_zones: Vec<(String, String, String, String)> = projection
        .as_ref()
        .and_then(|projection| {
            let zone_id = CurrentPlaybackContextReader::local_zone_id(projection, &cache)?;
            let state = projection.snapshot()?;
            let _updated =
                ev.0.metas
                    .iter()
                    .find(|meta| state.music_id.as_deref() == Some(meta.id.as_str()))?;
            Some(vec![(
                zone_id.to_string(),
                display_title(state.title.as_deref(), &fallback),
                display_artist(state.artist.as_deref(), &fallback),
                state.cover_hash.clone().unwrap_or_default(),
            )])
        })
        .unwrap_or_default();

    affected_zones.extend(
        cache
            .states_by_zone
            .iter()
            .filter(|(zone_id, _)| Some(zone_id.as_str()) != current_zone_id.as_deref())
            .filter(|(zone_id, _)| cache.zone_summary_projection_ready(zone_id))
            .filter_map(|(zone_id, state)| {
                let updated =
                    ev.0.metas
                        .iter()
                        .find(|meta| state.music_id.as_deref() == Some(meta.id.as_str()))?;
                Some((
                    zone_id.clone(),
                    display_title(Some(updated.title.as_str()), &fallback),
                    display_artist(Some(updated.artist.as_str()), &fallback),
                    updated.cover_hash.clone(),
                ))
            }),
    );

    if affected_zones.is_empty() {
        return;
    }

    commands.queue(move |world: &mut World| {
        for (zone_id, title, artist, cover_hash) in affected_zones {
            sync_zone_popup_metadata_snapshot(
                world,
                &zone_id,
                Some(title.as_str()),
                Some(artist.as_str()),
                Some(cover_hash.as_str()),
                &fallback,
            );
        }
    });
}

// ─── PlayerStateChange ──────────────────────────────────────────────────────

pub(super) fn initialize_zone_navigation(
    ev: On<Add<super::build::ZonePopupNavigationButton>>,
    ids: Query<&UiZoneId>,
    mut commands: Commands,
) {
    if let Ok(id) = ids.get(ev.entity) {
        let zone = id.0.clone();
        commands.queue(move |world: &mut World| sync_local_navigation(world, &zone));
    }
}

fn sync_local_navigation(world: &mut World, zone_id: &str) {
    let disabled = world
        .get_resource::<PlayerStateCache>()
        .is_none_or(|cache| !zone_popup_item_interaction_flags(cache, zone_id).controls_allowed());
    authority::sync_zone_navigation(world, zone_id, disabled);
}

pub(crate) fn on_popup_player_state_change(
    ev: On<PlayerStateChange>,
    mut commands: Commands,
    cache: Res<PlayerStateCache>,
    i18n: Res<crate::i18n::I18n>,
    cards: Query<&UiZoneId, With<super::ZonePopupItem>>,
) {
    if !cards.iter().any(|id| id.0 == ev.state.zone_id)
        || (!ev.cache_already_applied && !cache.accepts_player_state_change(&ev.state))
    {
        return;
    }
    let zone_id = ev.state.zone_id.clone();
    let i18n_clone = i18n.clone();

    commands.queue(move |world: &mut World| {
        sync_local_navigation(world, &zone_id);
        let fallback = PlaybackFallbackText {
            title: i18n_clone.t("app-name"),
            artist: i18n_clone.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
        };
        if let Some(state) = replay::current_zone_projection_snapshot(world, &zone_id).or_else(|| {
            world
                .get_resource::<PlayerStateCache>()
                .and_then(|cache| cache.states_by_zone.get(&zone_id).cloned())
                .map(std::sync::Arc::new)
        }) {
            apply_zone_popup_player_state(world, &state, &fallback, false);
        } else {
            sync_zone_popup_transport_from_cache(world, &zone_id);
        }
    });
}

// ─── MobileZoneToggle ───────────────────────────────────────────────────────

#[cfg(test)]
pub(crate) fn on_mobile_zone_toggle(event: On<MobileZoneToggle>, mut commands: Commands) {
    let source = event.source;
    commands.queue(move |world: &mut World| {
        if !world
            .get::<super::ZonePopupTrigger>(source)
            .is_some_and(|trigger| trigger.mobile)
            || !super::surface::shown(world, source)
        {
            return;
        }
        let Some(surface) = std::iter::successors(Some(source), |entity| {
            world.get::<ChildOf>(*entity).map(ChildOf::parent)
        })
        .find_map(|entity| world.get::<super::MobileZoneSurface>(entity).copied()) else {
            return;
        };
        let Some(open) = world
            .get::<Node>(surface.panel)
            .filter(|_| world.get::<MobileZonePanel>(surface.panel).is_some())
            .map(|node| node.display != Display::None)
        else {
            return;
        };
        if open {
            super::surface::hide_legacy(world, surface.panel);
            return;
        } else {
            world.entity_mut(surface.panel).insert((
                bevy::input_focus::tab_navigation::TabNavigationDisabled(false),
                Visibility::Inherited,
                ui_widget::design_system::ForeignOverlay {
                    return_focus: Some(source),
                    backdrop: Some(surface.overlay),
                },
            ));
            world.get_mut::<Node>(surface.panel).unwrap().display = Display::Flex;
            if let Some(mut focus) = world.get_resource_mut::<bevy::input_focus::InputFocus>() {
                focus.set(surface.panel, bevy::input_focus::FocusCause::Navigated);
            }
            super::native::refresh(world, surface.panel);
        }
        super::surface::set_backdrop(world, Some(surface.overlay), true);
    });
}

#[cfg(test)]
pub(crate) fn dismiss_zone_popup_family(
    _ev: On<DismissZonePopupFamily>,
    mut commands: Commands,
    popups: Query<(Entity, &Node), With<ZonePopupPanel>>,
    mobile_panels: Query<(Entity, &Node), With<MobileZonePanel>>,
    overlays: Query<Entity, With<ZonePopupOverlay>>,
    play_btn_containers: Query<Entity, With<ZoneHeaderPlayBtnContainer>>,
) {
    for (panel, _) in popups.iter().chain(mobile_panels.iter()) {
        commands.queue(move |world: &mut World| super::surface::hide_legacy(world, panel));
    }
    set_display(&mut commands, popups.iter().map(|(e, _)| e), Display::None);
    set_display(&mut commands, mobile_panels.iter().map(|(e, _)| e), Display::None);
    set_overlay_display(&mut commands, overlays.iter(), Display::None);

    set_display(&mut commands, play_btn_containers.iter(), Display::Flex);
}

// ─── ZoneListChanged: 动态创建/销毁 Zone 项 ────────────────────────────────

pub(crate) fn on_zone_list_changed(
    ev: On<ZoneListChanged>,
    mut commands: Commands,
    zone_lists: Query<(Entity, Option<&super::native::ZoneListOwner>), With<super::native::NativeLocalList>>,
    owners: Query<(&Node, Option<&Visibility>)>,
    cache: Res<PlayerStateCache>,
    zone_res: Res<ControlBarZoneId>,
    icons: Res<ResSvgIcons>,
    i18n: Res<crate::i18n::I18n>,
    mut popup_ui_state: ResMut<ZonePopupUiState>,
    mut roster: Option<ResMut<ZonePopupRoster>>,
) {
    if let Some(roster) = roster.as_mut() {
        roster.revision += 1;
        roster.zones = ev.zones.clone();
    } else {
        commands.insert_resource(ZonePopupRoster {
            revision: 1,
            zones: ev.zones.clone(),
        });
    }
    let lists = zone_lists
        .iter()
        .filter(|(_, owner)| {
            owner.is_none_or(|owner| {
                owners.get(owner.0).map_or(true, |(node, visibility)| {
                    node.display != Display::None && visibility != Some(&Visibility::Hidden)
                })
            })
        })
        .map(|(entity, _)| entity)
        .collect::<Vec<_>>();
    if lists.is_empty() {
        return;
    }

    let zones = ev.zones.clone();
    let current_zone_id = if cache.control_authority_snapshot.is_some() {
        cache.authority_zone_id().map(str::to_string).unwrap_or_default()
    } else {
        (!zone_res.0.is_empty()).then(|| zone_res.0.clone()).unwrap_or_default()
    };
    sanitize_expanded_zone(&zones, &mut popup_ui_state);
    let icons_arc = icons.icons.clone();
    let i18n = i18n.clone();

    schedule_zone_popup_rebuild(&mut commands, lists, zones, current_zone_id, icons_arc, i18n);
}

#[derive(Resource, Default)]
struct ZonePopupDeviceRefresh {
    in_flight: bool,
    dirty: bool,
}

pub(crate) fn on_devices_changed(_ev: On<DevicesChanged>, mut commands: Commands) {
    commands.queue(refresh_zone_popup_devices);
}

fn refresh_zone_popup_devices(world: &mut World) {
    if world
        .query_filtered::<Entity, With<ZonePopupDevicesSection>>()
        .iter(world)
        .next()
        .is_none()
    {
        return;
    }
    world.init_resource::<ZonePopupDeviceRefresh>();
    let mut state = world.resource_mut::<ZonePopupDeviceRefresh>();
    if state.in_flight {
        state.dirty = true;
        return;
    }
    state.in_flight = true;
    drop(state);
    let read = crate::display_invalidation::DisplayRead::devices(world);
    let i18n = world.resource::<crate::i18n::I18n>().clone();
    world.commands().trigger(AsyncTask::spawn(async move |ivk| {
        let loaded: anyhow::Result<_> = async {
            let zones = ivk.get_all_zones().await?;
            let viewer = ivk.get_local_identity().await?.public_key.parse()?;
            Ok((viewer, build_zone_configured_device_map(&zones)))
        }
        .await;
        let mut cq = CommandQueue::default();
        cq.push(move |world: &mut World| {
            let Some(mut state) = world.get_resource_mut::<ZonePopupDeviceRefresh>() else {
                return;
            };
            state.in_flight = false;
            let follow_up = std::mem::take(&mut state.dirty);
            drop(state);
            if follow_up {
                refresh_zone_popup_devices(world);
                return;
            }
            if !read.is_current() {
                return;
            }
            match loaded {
                Ok((viewer, configured)) => {
                    rebuild_zone_popup_device_sections(viewer, world, &i18n, None, Some(&configured))
                }
                Err(error) => warn!(%error, "zone popup devices refresh failed; retaining content"),
            }
        });
        Ok(cq)
    }));
}

pub(crate) fn on_zone_sync_changed_popup(
    ev: On<ZoneSyncChanged>,
    mut commands: Commands,
    i18n: Res<crate::i18n::I18n>,
) {
    let zone_id = ev.snapshot.zone_id.clone();
    let fallback = PlaybackFallbackText {
        title: i18n.t("app-name"),
        artist: i18n.t(crate::playback_display::PLAYBACK_FALLBACK_ARTIST_KEY),
    };
    let i18n = i18n.clone();
    commands.queue(move |world: &mut World| {
        let viewer = world
            .get_resource::<PlayerStateCache>()
            .and_then(|cache| cache.control_authority_snapshot.as_ref())
            .and_then(|snapshot| snapshot.local_endpoint_id);
        sync_zone_popup_item_interaction_state(world, &zone_id);
        fail_close_zone_popup_detail_if_summary_not_ready(world, &zone_id, &fallback);
        if let Some(viewer) = viewer {
            rebuild_zone_popup_device_sections(viewer, world, &i18n, Some(&zone_id), None);
        }
    });
}

#[cfg(test)]
mod retained_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod authority_lifecycle_tests;

pub(crate) fn remote_quick_command(
    card: &super::RemoteQuickCard,
    snapshot: &lianyin_share::structs::zone_control::ZoneSharedSnapshot,
    action: super::RemoteQuickAction,
) -> anyhow::Result<lianyin_share::structs::invoke::ControlZonePlaybackInvoke> {
    use lianyin_share::structs::{
        invoke::{ControlZonePlaybackInvoke, RemoteZonePlaybackAuthority},
        permission::Permissions,
        zone_control::{ZoneAccessError, ZoneCommand},
    };
    anyhow::ensure!(
        snapshot.target == card.target && card.viewer != card.target.host_endpoint_id,
        ZoneAccessError::InvalidRequest
    );
    anyhow::ensure!(
        snapshot
            .members
            .iter()
            .any(|member| member.endpoint_id == card.viewer && member.membership_id == card.membership_id),
        ZoneAccessError::NotMember
    );
    if matches!(
        action,
        super::RemoteQuickAction::Previous | super::RemoteQuickAction::Next
    ) {
        anyhow::ensure!(snapshot.player.can_navigate(), ZoneAccessError::InvalidRequest);
    }
    let (permission, command) = match action {
        super::RemoteQuickAction::Toggle => {
            let control = crate::ui::playback_projection::playback_control_for_display(
                snapshot.player.playback_control,
                Some(snapshot.playback_intent),
            );
            let command = match control.next_action {
                lianyin_share::structs::player_state::PlaybackControlAction::Play => ZoneCommand::Play,
                lianyin_share::structs::player_state::PlaybackControlAction::Pause => ZoneCommand::Pause,
            };
            (Permissions::ZONE_TRANSPORT, command)
        }
        super::RemoteQuickAction::Previous => (Permissions::ZONE_TRANSPORT, ZoneCommand::Previous),
        super::RemoteQuickAction::Next => (Permissions::ZONE_TRANSPORT, ZoneCommand::Next),
        super::RemoteQuickAction::Seek { entry, position_ms } => {
            anyhow::ensure!(
                remote_quick_entry(snapshot).as_ref() == Some(&entry),
                ZoneAccessError::StaleRevision
            );
            anyhow::ensure!(
                snapshot
                    .player
                    .playback_position
                    .as_ref()
                    .is_some_and(|position| position.total_ms > 0 && position_ms <= position.total_ms),
                ZoneAccessError::InvalidRequest
            );
            (Permissions::ZONE_SEEK, ZoneCommand::Seek { entry, position_ms })
        }
        super::RemoteQuickAction::Volume(volume) => {
            anyhow::ensure!(
                volume.is_finite() && (0.0..=1.0).contains(&volume),
                ZoneAccessError::InvalidRequest
            );
            (
                Permissions::ZONE_VOLUME,
                ZoneCommand::SetVolume { volume, output: None },
            )
        }
    };
    anyhow::ensure!(
        snapshot.caller_capabilities.allows(permission),
        ZoneAccessError::CapabilityDenied
    );
    Ok(ControlZonePlaybackInvoke {
        target: card.target.clone(),
        remote: Some(RemoteZonePlaybackAuthority {
            host_runtime_epoch: snapshot.host_runtime_epoch,
            membership_id: card.membership_id,
        }),
        command,
    })
}

pub(super) fn on_remote_quick_input(
    event: On<super::RemoteQuickInput>,
    cards: Query<(&super::RemoteQuickCard, Has<super::RemoteQuickUnavailable>)>,
    mut commands: Commands,
) {
    let Ok((card, unavailable)) = cards.get(event.owner) else {
        return;
    };
    if unavailable {
        return;
    }
    let card = card.clone();
    let owner = event.owner;
    let action = event.action.clone();
    commands.trigger(AsyncTask::playback(async move |ivk| {
        use lianyin_share::structs::invoke::GetZonePlaybackSnapshotInvoke;
        let input = card
            .snapshot
            .as_ref()
            .ok_or_else(|| anyhow::Error::from(lianyin_share::structs::zone_control::ZoneAccessError::HostUnavailable))
            .and_then(|snapshot| remote_quick_command(&card, snapshot, action));
        // Capture identity at activation; the backend owns admission ordering and
        // freshness. A preflight read here would reorder transport input.
        let result = match input {
            Ok(input) => ivk.control_zone_playback(input).await,
            Err(error) => Err(error),
        };
        if result.is_err() {
            return Ok(playback_invoke_command(
                result,
                "remote_zone_shortcut",
                Some(card.target.zone_id),
            ));
        }
        let mut queue = playback_invoke_command(result, "remote_zone_shortcut", Some(card.target.zone_id.clone()));
        let refreshed = ivk
            .get_zone_playback_snapshot(GetZonePlaybackSnapshotInvoke {
                target: card.target.clone(),
            })
            .await
            .ok();
        queue.push(move |world: &mut World| {
            if world
                .get::<super::RemoteQuickCard>(owner)
                .is_none_or(|current| current.target != card.target || current.membership_id != card.membership_id)
            {
                return;
            }
            let observation_generation = world
                .get_resource::<PlayerStateCache>()
                .map_or(0, |cache| cache.view_observation_generation(&card.target));
            if let Some(mut current) = world.get_mut::<super::RemoteQuickCard>(owner) {
                let preserve_newer = current.snapshot.as_ref().is_some_and(|current_snapshot| {
                    refreshed.as_ref().is_none_or(|next| {
                        current_snapshot.host_runtime_epoch == next.host_runtime_epoch
                            && current_snapshot.snapshot_revision > next.snapshot_revision
                            || current_snapshot.host_runtime_epoch != next.host_runtime_epoch
                                && card
                                    .snapshot
                                    .as_ref()
                                    .is_none_or(|start| start.host_runtime_epoch != current_snapshot.host_runtime_epoch)
                    })
                });
                if !preserve_newer {
                    current.observation_generation = observation_generation;
                    current.snapshot = refreshed.map(std::sync::Arc::new);
                }
            }
            patch_remote_quick_card(world, owner);
        });
        Ok(queue)
    }));
}

pub(super) fn register_remote_quick_part(
    event: On<Add<super::RemoteQuickPart>>,
    parts: Query<&super::RemoteQuickPart>,
    mut owners: Query<&mut super::RemoteQuickParts>,
) {
    let Ok(part) = parts.get(event.entity) else { return };
    if let Ok(mut owner) = owners.get_mut(part.owner) {
        owner.0.push((event.entity, part.kind));
    }
}

pub(super) fn initialize_remote_quick_card(event: On<Add<super::RemoteQuickCard>>, mut commands: Commands) {
    let owner = event.entity;
    // SpawnWith installs the controls after the owner's Add observer. Patch once
    // after that subtree exists, using the same deferred mount path as other popups.
    commands.trigger(DeferredTask::next(move |commands| {
        commands.queue(move |world: &mut World| patch_remote_quick_card(world, owner));
    }));
}

pub(super) fn on_remote_quick_shared_state(
    event: On<crate::ui::ui_event::ZoneSharedStateChanged>,
    mut commands: Commands,
) {
    let target = event.target.clone();
    commands.queue(move |world: &mut World| {
        rebuild::patch_observed_local_cards(world, &target);
        let cards = world
            .query::<(Entity, &super::RemoteQuickCard)>()
            .iter(world)
            .filter_map(|(entity, card)| {
                (card.target == target && super::surface::shown(world, entity)).then_some(entity)
            })
            .collect::<Vec<_>>();
        for card in cards {
            patch_remote_quick_card(world, card);
        }
    });
}

pub(super) fn remote_quick_entry(
    snapshot: &lianyin_share::structs::zone_control::ZoneSharedSnapshot,
) -> Option<lianyin_share::structs::zone_control::ZoneEntryIntent> {
    lianyin_share::structs::zone_control::ZoneEntryIntent::from_player_state(&snapshot.player, Some(snapshot.input_id))
}

pub(super) fn on_remote_quick_expand(
    event: On<super::ToggleRemoteQuick>,
    mut expanded: Query<&mut super::RemoteQuickExpanded>,
    native: Query<&super::RemoteQuickCard, With<super::native::NativeZonePresentation>>,
    mut commands: Commands,
) {
    if let Ok(card) = native.get(event.0) {
        let target = card.target.clone();
        let owner = event.0;
        commands.queue(move |world: &mut World| super::native::toggle_extra(world, owner, target));
        return;
    }
    let Ok(mut state) = expanded.get_mut(event.0) else {
        return;
    };
    state.0 = !state.0;
    let owner = event.0;
    commands.queue(move |world: &mut World| patch_remote_quick_card(world, owner));
}

pub(super) fn on_remote_quick_authority(
    _: On<ControlAuthorityChanged>,
    cards: Query<Entity, With<super::RemoteQuickCard>>,
    mut commands: Commands,
) {
    for owner in &cards {
        commands.queue(move |world: &mut World| patch_remote_quick_card(world, owner));
    }
}

pub(crate) fn refresh_remote_quick_card(
    world: &mut World,
    owner: Entity,
    snapshot: &lianyin_share::structs::zone_control::ZoneSharedSnapshot,
) {
    let observation_generation = world
        .get_resource::<PlayerStateCache>()
        .map_or(0, |cache| cache.view_observation_generation(&snapshot.target));
    if let Some(mut card) = world.get_mut::<super::RemoteQuickCard>(owner) {
        let newer = card.snapshot.as_ref().is_none_or(|current| {
            current.host_runtime_epoch == snapshot.host_runtime_epoch
                && current.snapshot_revision <= snapshot.snapshot_revision
        });
        if newer {
            card.observation_generation = observation_generation;
            card.snapshot = Some(std::sync::Arc::new(snapshot.clone()));
        }
    }
    world.entity_mut(owner).remove::<super::RemoteQuickUnavailable>();
    patch_remote_quick_card(world, owner);
}

pub(crate) fn patch_remote_quick_card(world: &mut World, owner: Entity) {
    use super::{RemoteQuickAction, RemoteQuickCard, RemoteQuickPartKind};
    if !super::surface::shown(world, owner) {
        return;
    }
    let Some(card) = world.get::<RemoteQuickCard>(owner) else {
        return;
    };
    let (available, failed) = if let Some(cache) = world.get_resource::<PlayerStateCache>() {
        use crate::ui::playback_projection::zone_summary_reader::{ZoneTargetReadState, read_zone_target_summary};
        let read = read_zone_target_summary(cache, &card.target);
        let failed = matches!(read.state, ZoneTargetReadState::Unavailable(_));
        let available = read.available;
        let applied = card
            .snapshot
            .as_ref()
            .map(|snapshot| crate::ui::player_state_cache::SharedViewPublication {
                epoch: snapshot.host_runtime_epoch,
                revision: snapshot.snapshot_revision,
                observation_generation: card.observation_generation,
            });
        if cache.shared_observation_closed(&card.target) {
            if let Some(mut card) = world.get_mut::<RemoteQuickCard>(owner) {
                card.snapshot = None;
            }
        } else if let Some(snapshot) = cache.observed_snapshot_after(&card.target, applied) {
            let generation = cache.view_observation_generation(&card.target);
            let snapshot = std::sync::Arc::new(snapshot.clone());
            if let Some(mut card) = world.get_mut::<RemoteQuickCard>(owner) {
                card.observation_generation = generation;
                card.snapshot = Some(snapshot);
            }
        }
        if failed {
            world.entity_mut(owner).insert(super::RemoteQuickUnavailable);
        } else {
            world.entity_mut(owner).remove::<super::RemoteQuickUnavailable>();
        }
        (available, failed)
    } else {
        (true, world.get::<super::RemoteQuickUnavailable>(owner).is_some())
    };
    let Some(card) = world.get::<RemoteQuickCard>(owner).cloned() else {
        return;
    };
    let Some(i18n) = world.get_resource::<crate::i18n::I18n>().cloned() else {
        return;
    };
    super::native::cancel_invalid_remote_seek(world, owner, &card);
    let snapshot = card.snapshot.as_ref();
    let available = snapshot.is_some() && !failed && available;
    let allowed =
        |action| available && snapshot.is_some_and(|snapshot| remote_quick_command(&card, snapshot, action).is_ok());
    let transport_enabled = allowed(RemoteQuickAction::Toggle);
    let volume_enabled =
        snapshot.is_some_and(|snapshot| snapshot.player.volume.is_some()) && allowed(RemoteQuickAction::Volume(0.5));
    let seek_enabled = available
        && snapshot.is_some_and(|snapshot| {
            remote_quick_entry(snapshot).is_some()
                && snapshot
                    .caller_capabilities
                    .allows(lianyin_share::structs::permission::Permissions::ZONE_SEEK)
                && snapshot
                    .player
                    .playback_position
                    .as_ref()
                    .is_some_and(|position| position.total_ms > 0)
        });
    let (pause_display, play_display) = snapshot
        .map(|snapshot| {
            super::build::zone_popup_play_control_displays(snapshot.playback_intent, snapshot.player.playback_control)
        })
        .unwrap_or((Display::None, Display::Flex));
    let preview = world
        .get_resource::<ZoneVolumeRequests>()
        .and_then(|requests| requests.remote_preview(&card.target));
    let volume = preview.unwrap_or_else(|| {
        crate::ui::volume::gain_to_percent(snapshot.and_then(|snapshot| snapshot.player.volume).unwrap_or(0.0))
    });
    let selected = world
        .get_resource::<PlayerStateCache>()
        .and_then(|cache| cache.effective_current_target())
        == Some(&card.target);
    let background = if selected {
        ui_widget::tokens::ZONE_ACCENT_SOFT
    } else {
        ui_widget::tokens::TRANSPARENT
    };
    if world.get::<super::native::NativeZonePresentation>(owner).is_some() {
        if let Some(mut classes) = world.get_mut::<bevy_flair::prelude::ClassList>(owner)
            && classes.contains("is-selected") != selected
        {
            if selected {
                classes.add("is-selected");
            } else {
                classes.remove("is-selected");
            }
        }
    } else if world
        .get::<ui_widget::ThemeBackgroundColor>(owner)
        .is_none_or(|color| color.0 != background)
    {
        world
            .entity_mut(owner)
            .insert(ui_widget::ThemeBackgroundColor(background));
    }
    let expanded = selected
        || world
            .get::<super::RemoteQuickExpanded>(owner)
            .is_some_and(|state| state.0);
    if world.get::<super::native::NativeZonePresentation>(owner).is_some() {
        super::native::sync_remote_expanded(world, owner, expanded);
    }
    let position = snapshot.and_then(|snapshot| snapshot.player.playback_position.as_ref());
    let current_ms = position.map_or(0, |position| position.current_ms);
    let total_ms = position.map_or(0, |position| position.total_ms);
    let parts = world
        .get::<super::RemoteQuickParts>(owner)
        .map(|parts| parts.0.clone())
        .unwrap_or_default();
    let visible_transport = parts.iter().find_map(|(entity, kind)| {
        (matches!(kind, RemoteQuickPartKind::Play) && play_display != Display::None
            || matches!(kind, RemoteQuickPartKind::Pause) && pause_display != Display::None)
            .then_some(*entity)
    });
    // Reveal the counterpart before hiding the focused transport button.
    if let Some(entity) = visible_transport {
        ui_widget::focus::set_display(world, entity, Display::Flex, owner);
    }
    for (entity, kind) in parts {
        let enabled = match kind {
            RemoteQuickPartKind::Select => !selected,
            RemoteQuickPartKind::Volume => volume_enabled,
            RemoteQuickPartKind::Play | RemoteQuickPartKind::Pause => transport_enabled,
            RemoteQuickPartKind::Previous | RemoteQuickPartKind::Next => {
                transport_enabled && snapshot.is_none_or(|snapshot| snapshot.player.can_navigate())
            }
            RemoteQuickPartKind::Progress => seek_enabled,
            _ => true,
        };
        if world.get::<InteractionDisabled>(entity).is_some() == enabled {
            if enabled {
                world.entity_mut(entity).remove::<InteractionDisabled>();
            } else {
                world.entity_mut(entity).insert(InteractionDisabled);
            }
        }
        let mut text_value = None;
        match kind {
            RemoteQuickPartKind::Expand => {
                let visibility = if selected {
                    Visibility::Hidden
                } else {
                    Visibility::Visible
                };
                if world.get::<Visibility>(entity) != Some(&visibility) {
                    world.entity_mut(entity).insert(visibility);
                }
            }
            RemoteQuickPartKind::Play
            | RemoteQuickPartKind::Pause
            | RemoteQuickPartKind::Expanded
            | RemoteQuickPartKind::Track
            | RemoteQuickPartKind::ProgressRow => {
                let display = match kind {
                    RemoteQuickPartKind::Play => play_display,
                    RemoteQuickPartKind::Pause => pause_display,
                    RemoteQuickPartKind::Track | RemoteQuickPartKind::ProgressRow => {
                        if snapshot.is_some() {
                            Display::Flex
                        } else {
                            Display::None
                        }
                    }
                    _ => {
                        if expanded {
                            Display::Flex
                        } else {
                            Display::None
                        }
                    }
                };
                ui_widget::focus::set_display(world, entity, display, visible_transport.unwrap_or(owner));
            }
            RemoteQuickPartKind::Volume | RemoteQuickPartKind::Progress => {
                if matches!(kind, RemoteQuickPartKind::Volume) {
                    let display = if volume_enabled { Display::Flex } else { Display::None };
                    ui_widget::focus::set_display(world, entity, display, owner);
                }
                let value = if matches!(kind, RemoteQuickPartKind::Volume) {
                    volume
                } else if total_ms > 0 {
                    (current_ms as f64 / total_ms as f64 * 100.0).clamp(0.0, 100.0) as f32
                } else {
                    0.0
                };
                if world.get::<super::RemoteQuickSeekDrag>(entity).is_none()
                    && world
                        .get::<SliderValue>(entity)
                        .is_some_and(|current| current.0 != value)
                {
                    world.entity_mut(entity).insert(SliderValue(value));
                }
            }
            RemoteQuickPartKind::VolumeText => {
                if let Some(mut node) = world.get_mut::<Node>(entity) {
                    let display = if volume_enabled { Display::Flex } else { Display::None };
                    if node.display != display {
                        node.display = display;
                    }
                }
                let value = volume.round() as u64;
                if remote_quick_number_changed(world, entity, value) {
                    text_value = Some(value.to_string());
                }
            }
            RemoteQuickPartKind::CurrentTime => {
                if remote_quick_number_changed(world, entity, current_ms / 1000) {
                    text_value = Some(format_time_ms(current_ms));
                }
            }
            RemoteQuickPartKind::TotalTime => {
                if remote_quick_number_changed(world, entity, total_ms / 1000) {
                    text_value = Some(format_time_ms(total_ms));
                }
            }
            RemoteQuickPartKind::Title | RemoteQuickPartKind::Artist => {
                let value = if matches!(kind, RemoteQuickPartKind::Title) {
                    snapshot
                        .and_then(|snapshot| snapshot.player.title.as_deref())
                        .unwrap_or("")
                } else {
                    snapshot
                        .and_then(|snapshot| snapshot.player.artist.as_deref())
                        .unwrap_or("")
                };
                if world.get::<Text>(entity).is_some_and(|text| text.0 != value) {
                    text_value = Some(value.to_owned());
                }
            }
            RemoteQuickPartKind::Status => {
                let status = if failed {
                    1
                } else if snapshot.is_some_and(|snapshot| {
                    crate::ui::playback_projection::playback_control_for_display(
                        snapshot.player.playback_control,
                        Some(snapshot.playback_intent),
                    )
                    .waiting_for_playback
                }) {
                    2
                } else if snapshot.is_some_and(|snapshot| snapshot.caller_capabilities == Default::default()) {
                    3
                } else {
                    0
                };
                if remote_quick_number_changed(world, entity, status) {
                    text_value = Some(match status {
                        1 => i18n.t("zone-clients-unavailable"),
                        2 => i18n.t("zone-quick-preparing"),
                        3 => i18n.t("zone-clients-view-only"),
                        _ => String::new(),
                    });
                }
            }
            RemoteQuickPartKind::Outputs => {
                let count = snapshot.map(|snapshot| snapshot.devices.len() as u64);
                if remote_quick_number_changed(world, entity, count.unwrap_or(u64::MAX)) {
                    text_value = Some(count.map_or_else(
                        || String::new(),
                        |count| format!("{} · {}", i18n.t("zone-clients-output"), count),
                    ));
                }
            }
            RemoteQuickPartKind::Host => {
                if !remote_quick_number_changed(world, entity, u64::from(selected) + 2 * u64::from(failed)) {
                    continue;
                }
                let label = world
                    .get::<crate::ui::source_label::SourceLabel>(entity)
                    .cloned()
                    .unwrap_or_else(|| {
                        crate::ui::source_label::SourceLabel::new(&card.target.host_endpoint_id.to_string(), "")
                    })
                    .prefix(if selected {
                        format!("{} · ", i18n.t("connection-current-region"))
                    } else {
                        String::new()
                    })
                    .suffix(if failed {
                        format!(" · {}", i18n.t("zone-clients-unavailable"))
                    } else {
                        String::new()
                    });
                if world.get::<crate::ui::source_label::SourceLabel>(entity) != Some(&label) {
                    world.entity_mut(entity).insert(label);
                }
            }
            RemoteQuickPartKind::Cover => cover::sync_remote_cover(world, entity, &card, expanded, available),
            RemoteQuickPartKind::Select | RemoteQuickPartKind::Previous | RemoteQuickPartKind::Next => {}
        }
        if let Some(value) = text_value
            && let Some(mut text) = world.get_mut::<Text>(entity)
        {
            if text.0 != value {
                text.0 = value;
            }
        }
    }
}

fn remote_quick_number_changed(world: &mut World, entity: Entity, next: u64) -> bool {
    if world
        .get::<super::RemoteQuickDisplayedNumber>(entity)
        .is_some_and(|current| current.0 == next)
    {
        return false;
    }
    world.entity_mut(entity).insert(super::RemoteQuickDisplayedNumber(next));
    true
}

#[cfg(test)]
mod remote_quick_tests {
    use super::*;
    use crate::invoke_sender::InvokeSender;
    use lianyin_share::structs::{
        invoke::{Ivk, PlaybackReceipt},
        player_state::PlayerState,
        zone_control::{ZoneCapabilities, ZoneClientMembership, ZoneCommand, ZoneQueues, ZoneSharedSnapshot},
    };

    #[derive(Resource, Default)]
    struct Inputs(Vec<AsyncTask>);

    #[test]
    fn remote_cover_demand_follows_expansion_recovery_and_unknown_reference() {
        use super::super::{
            RemoteQuickCard, RemoteQuickExpanded, RemoteQuickPartKind, RemoteQuickParts, RemoteQuickUnavailable,
        };
        use lianyin_share::structs::query::PlayCursor;
        let target = crate::zone_test_support::target("remote-cover");
        let snapshot = ZoneSharedSnapshot {
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: vec![],
            },
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(91),
            snapshot_revision: 1,
            input_id: 0,
            playback_intent: PlaybackState::Paused,
            name: "Room".into(),
            player: PlayerState {
                music_list_id: Some("queue".into()),
                play_cursor: Some(PlayCursor::ExplicitEntry {
                    entry_id: uuid::Uuid::from_u128(92).into(),
                }),
                cover_hash: Some("synthetic.missing-cover".into()),
                ..default()
            },
            output_levels: Default::default(),
            output_device_names: default(),
            sync: default(),
            devices: vec![],
            members: vec![],
            overlay: None,
            caller_capabilities: default(),
            queues: vec![],
            cleanup: vec![],
            queue_metadata: None,
        };
        let mut app = App::new();
        let _runtime = crate::ui::widget::playback_cover::tests::setup(app.world_mut());
        app.init_resource::<Assets<Image>>().init_resource::<Inputs>();
        app.insert_resource(crate::i18n::build_i18n("en"));
        app.add_observer(|mut event: On<AsyncTask>, mut inputs: ResMut<Inputs>| {
            inputs.0.push(AsyncTask(event.0.take()))
        });
        let owner = app
            .world_mut()
            .spawn((
                RemoteQuickCard {
                    observation_generation: 1,
                    viewer: target.host_endpoint_id,
                    target: target.clone(),
                    membership_id: uuid::Uuid::from_u128(93),
                    snapshot: Some(std::sync::Arc::new(snapshot.clone())),
                },
                RemoteQuickExpanded(false),
            ))
            .id();
        let cover = app
            .world_mut()
            .spawn(UiZoneId(format!(
                "remote:{}:{}",
                target.host_endpoint_id, target.zone_id
            )))
            .id();
        app.world_mut()
            .entity_mut(owner)
            .insert(RemoteQuickParts(vec![(cover, RemoteQuickPartKind::Cover)]));
        patch_remote_quick_card(app.world_mut(), owner);
        crate::ui::widget::playback_cover::tests::finish(app.world_mut());
        assert!(
            app.world().resource::<Inputs>().0.is_empty(),
            "collapsed card must not acquire artwork"
        );
        app.world_mut().entity_mut(owner).insert(RemoteQuickExpanded(true));
        patch_remote_quick_card(app.world_mut(), owner);
        crate::ui::widget::playback_cover::tests::finish(app.world_mut());
        assert_eq!(app.world_mut().resource_mut::<Inputs>().0.drain(..).count(), 1);
        patch_remote_quick_card(app.world_mut(), owner);
        crate::ui::widget::playback_cover::tests::finish(app.world_mut());
        assert!(
            app.world().resource::<Inputs>().0.is_empty(),
            "unchanged demand must not spin"
        );
        app.world_mut().entity_mut(owner).insert(RemoteQuickUnavailable);
        patch_remote_quick_card(app.world_mut(), owner);
        crate::ui::widget::playback_cover::tests::finish(app.world_mut());
        app.world_mut().entity_mut(owner).remove::<RemoteQuickUnavailable>();
        patch_remote_quick_card(app.world_mut(), owner);
        crate::ui::widget::playback_cover::tests::finish(app.world_mut());
        assert_eq!(
            app.world_mut().resource_mut::<Inputs>().0.drain(..).count(),
            1,
            "same snapshot can recover"
        );
        let mut unknown = snapshot;
        unknown.player.cover_hash = Some(String::new());
        app.world_mut().get_mut::<RemoteQuickCard>(owner).unwrap().snapshot = Some(std::sync::Arc::new(unknown));
        patch_remote_quick_card(app.world_mut(), owner);
        app.world_mut().flush();
        assert_eq!(
            app.world().resource::<Inputs>().0.len(),
            1,
            "unknown reference must reach the existing entry acquisition"
        );
    }

    // T2: actual shortcut observer and Invoke channel. A non-selected remote
    // card must submit its captured identity before any refresh read.
    #[tokio::test]
    async fn remote_zone_shortcut_preserves_target_membership_and_input_order() {
        let target = crate::zone_test_support::target("same-id");
        let viewer = "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a"
            .parse()
            .unwrap();
        let membership_id = uuid::Uuid::from_u128(71);
        let snapshot = ZoneSharedSnapshot {
            target: target.clone(),
            host_runtime_epoch: uuid::Uuid::from_u128(72),
            output_levels: Default::default(),
            output_device_names: Default::default(),
            snapshot_revision: 3,
            input_id: 0,
            playback_intent: PlaybackState::Paused,
            name: "Remote room".into(),
            player: PlayerState {
                volume: Some(0.4),
                ..Default::default()
            },
            sync: Default::default(),
            devices: Vec::new(),
            members: vec![ZoneClientMembership {
                endpoint_id: viewer,
                relationship_epoch: 1,
                membership_id,
                capabilities: ZoneCapabilities::ALL,
            }],
            overlay: None,
            caller_capabilities: ZoneCapabilities::ALL,
            queues: Vec::new(),
            cleanup: Vec::new(),
            workspace: ZoneQueues {
                target: target.clone(),
                revision: 0,
                queues: Vec::new(),
            },
            queue_metadata: None,
        };
        let card = super::super::RemoteQuickCard {
            observation_generation: 0,
            viewer,
            target: target.clone(),
            membership_id,
            snapshot: Some(std::sync::Arc::new(snapshot.clone())),
        };
        let mut app = App::new();
        app.init_resource::<Inputs>();
        app.add_observer(on_remote_quick_input);
        app.add_observer(|mut event: On<AsyncTask>, mut inputs: ResMut<Inputs>| {
            inputs.0.push(AsyncTask(event.0.take()))
        });
        let owner = app.world_mut().spawn(card.clone()).id();
        app.insert_resource(crate::i18n::build_i18n("en"));
        let select = app.world_mut().spawn(InteractionDisabled).id();
        let track = app.world_mut().spawn(Node::default()).id();
        let progress = app.world_mut().spawn(Node::default()).id();
        let outputs = app.world_mut().spawn(Text::new("")).id();
        let volume = app.world_mut().spawn(Node::default()).id();
        let volume_text = app.world_mut().spawn((Node::default(), Text::new(""))).id();
        app.world_mut()
            .entity_mut(owner)
            .insert(super::super::RemoteQuickParts(vec![
                (select, super::super::RemoteQuickPartKind::Select),
                (track, super::super::RemoteQuickPartKind::Track),
                (progress, super::super::RemoteQuickPartKind::ProgressRow),
                (outputs, super::super::RemoteQuickPartKind::Outputs),
                (volume, super::super::RemoteQuickPartKind::Volume),
                (volume_text, super::super::RemoteQuickPartKind::VolumeText),
            ]));
        let mut no_snapshot = card.clone();
        no_snapshot.snapshot = None;
        app.world_mut().entity_mut(owner).insert(no_snapshot);
        patch_remote_quick_card(app.world_mut(), owner);
        assert!(
            app.world().get::<InteractionDisabled>(select).is_none(),
            "a joined zone can be selected without a playback snapshot"
        );
        assert_eq!(app.world().get::<Node>(track).unwrap().display, Display::None);
        assert_eq!(app.world().get::<Node>(progress).unwrap().display, Display::None);
        assert_eq!(app.world().get::<Node>(volume).unwrap().display, Display::None);
        assert_eq!(app.world().get::<Node>(volume_text).unwrap().display, Display::None);
        assert_eq!(
            app.world().get::<Text>(outputs).unwrap().0,
            "",
            "Pending content is not last-known or unavailable"
        );
        let mut no_volume = snapshot.clone();
        no_volume.player.volume = None;
        let mut no_volume_card = card.clone();
        no_volume_card.snapshot = Some(std::sync::Arc::new(no_volume));
        app.world_mut().entity_mut(owner).insert(no_volume_card);
        patch_remote_quick_card(app.world_mut(), owner);
        assert_eq!(app.world().get::<Node>(volume).unwrap().display, Display::None);
        assert_eq!(app.world().get::<Node>(volume_text).unwrap().display, Display::None);
        app.world_mut().entity_mut(owner).insert(card.clone());
        patch_remote_quick_card(app.world_mut(), owner);
        assert_eq!(app.world().get::<Node>(track).unwrap().display, Display::Flex);
        assert_eq!(app.world().get::<Node>(progress).unwrap().display, Display::Flex);
        assert_eq!(app.world().get::<Node>(volume).unwrap().display, Display::Flex);
        assert_eq!(app.world().get::<Node>(volume_text).unwrap().display, Display::Flex);
        assert!(app.world().get::<Text>(outputs).unwrap().0.ends_with('0'));
        app.world_mut().trigger(super::super::RemoteQuickInput {
            owner,
            action: super::super::RemoteQuickAction::Toggle,
        });
        app.world_mut().flush();
        let mut task = app.world_mut().resource_mut::<Inputs>().0.pop().unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: sender.clone() }));
        let Ivk::Sequenced { request, .. } = receiver.recv().await.unwrap() else {
            panic!("shortcut must retain ordered playback intake")
        };
        let Ivk::ControlZonePlayback(reply, input) = *request else {
            panic!("control must precede refresh; no selection or preflight query")
        };
        assert_eq!(input.target, target);
        assert!(matches!(input.command, ZoneCommand::Play));
        let remote = input.remote.unwrap();
        assert_eq!(remote.membership_id, membership_id);
        assert_eq!(remote.host_runtime_epoch, snapshot.host_runtime_epoch);
        reply
            .send(Ok(PlaybackReceipt::Handled {
                zone_id: target.zone_id.clone(),
            }))
            .unwrap();
        let Ivk::Sequenced { request, .. } = receiver.recv().await.unwrap() else {
            panic!("refresh remains inside the existing request context")
        };
        let Ivk::GetZonePlaybackSnapshot(reply, input) = *request else {
            panic!("post-control refresh")
        };
        assert_eq!(input.target, target);
        reply.send(Ok(snapshot.clone())).unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        assert_eq!(
            app.world().get::<super::super::RemoteQuickCard>(owner).unwrap().target,
            target
        );

        app.add_observer(on_popup_vol_slider_changed)
            .init_resource::<ZoneVolumeRequests>()
            .add_systems(Update, dispatch_zone_volume);
        app.world_mut().entity_mut(volume).insert((
            SliderValue(64.0),
            super::super::RemoteQuickPart {
                owner,
                kind: super::super::RemoteQuickPartKind::Volume,
            },
        ));
        app.update();
        app.world_mut().trigger(ValueChange {
            source: volume,
            value: 64.0_f32,
            is_final: false,
        });
        app.world_mut().flush();
        patch_remote_quick_card(app.world_mut(), owner);
        assert_eq!(
            app.world().get::<SliderValue>(volume).unwrap().0,
            64.0,
            "old shared snapshots must not pull a dragged slider back"
        );
        app.update();
        let mut task = app.world_mut().resource_mut::<Inputs>().0.pop().unwrap();
        let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: sender.clone() }));
        let Ivk::Sequenced { request, .. } = receiver.recv().await.unwrap() else {
            panic!("ordered remote volume")
        };
        let Ivk::ControlZonePlayback(reply, input) = *request else {
            panic!("remote volume command")
        };
        assert!(matches!(input.command, ZoneCommand::SetVolume { .. }));
        reply
            .send(Ok(PlaybackReceipt::Handled {
                zone_id: target.zone_id.clone(),
            }))
            .unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        assert!(
            receiver.try_recv().is_err(),
            "intermediate volume must not read a snapshot"
        );
        app.world_mut().trigger(ValueChange {
            source: volume,
            value: 80.0_f32,
            is_final: true,
        });
        app.world_mut().entity_mut(volume).insert(SliderValue(80.0));
        app.world_mut().flush();
        app.update();
        let mut task = app.world_mut().resource_mut::<Inputs>().0.pop().unwrap();
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: sender.clone() }));
        let Ivk::Sequenced { request, .. } = receiver.recv().await.unwrap() else {
            panic!("ordered final volume")
        };
        let Ivk::ControlZonePlayback(reply, input) = *request else {
            panic!("final volume command")
        };
        assert!(
            matches!(input.command, ZoneCommand::SetVolume { volume, output: None } if (volume - 0.512).abs() < 1e-6)
        );
        reply
            .send(Ok(PlaybackReceipt::Handled {
                zone_id: target.zone_id.clone(),
            }))
            .unwrap();
        let Ivk::GetZonePlaybackSnapshot(reply, _) = receiver.recv().await.unwrap() else {
            panic!("final volume refresh")
        };
        let mut updated = snapshot.clone();
        updated.snapshot_revision += 1;
        updated.player.volume = Some(0.343);
        reply.send(Ok(updated.clone())).unwrap();
        run.await.unwrap().unwrap().apply(app.world_mut());
        assert!(
            app.world()
                .resource::<ZoneVolumeRequests>()
                .remote_preview(&target)
                .is_none()
        );
        assert!((app.world().get::<SliderValue>(volume).unwrap().0 - 70.0).abs() < 0.001);
        refresh_remote_quick_card(app.world_mut(), owner, &updated);
        assert!((app.world().get::<SliderValue>(volume).unwrap().0 - 70.0).abs() < 0.001);
        app.world_mut().trigger(ValueChange {
            source: volume,
            value: 20.0_f32,
            is_final: true,
        });
        app.world_mut().entity_mut(volume).insert(SliderValue(20.0));
        app.world_mut().flush();
        app.update();
        let mut task = app.world_mut().resource_mut::<Inputs>().0.pop().unwrap();
        let run = tokio::spawn(task.0.take().unwrap()(InvokeSender { ivk_tx: sender }));
        let Ivk::Sequenced { request, .. } = receiver.recv().await.unwrap() else {
            panic!("ordered volume failure")
        };
        let Ivk::ControlZonePlayback(reply, _) = *request else {
            panic!("volume failure command")
        };
        reply.send(Err(anyhow::anyhow!("volume rejected"))).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), run)
            .await
            .expect("a rejected volume must settle without a second read")
            .unwrap()
            .unwrap()
            .apply(app.world_mut());
        assert!(receiver.try_recv().is_err());
        assert!(
            (app.world().get::<SliderValue>(volume).unwrap().0 - 70.0).abs() < 0.001,
            "rejected volume must restore the actual value"
        );
        let mut cache = PlayerStateCache::default();
        assert!(cache.begin_shared_observation(&target, 1));
        assert!(cache.apply_shared_snapshot(1, &snapshot));
        assert!(
            cache.apply_shared_observation(&lianyin_share::structs::emit::ZoneSharedObservationMsg {
                target: target.clone(),
                generation: 1,
                update: lianyin_share::structs::emit::ZoneSharedObservationUpdate::Stopped,
            })
        );
        app.insert_resource(cache);
        app.add_observer(on_remote_quick_shared_state);
        app.world_mut()
            .trigger(crate::ui::ui_event::ZoneSharedStateChanged { target: target.clone() });
        app.world_mut().flush();
        assert!(app.world().get::<super::super::RemoteQuickUnavailable>(owner).is_none());
        assert_eq!(
            app.world()
                .get::<super::super::RemoteQuickCard>(owner)
                .unwrap()
                .snapshot
                .as_ref()
                .unwrap()
                .snapshot_revision,
            updated.snapshot_revision
        );

        let mut wrong_host = snapshot.clone();
        wrong_host.target.host_endpoint_id = viewer;
        assert!(remote_quick_command(&card, &wrong_host, super::super::RemoteQuickAction::Toggle).is_err());
        let mut preparing = snapshot.clone();
        preparing.playback_intent = PlaybackState::Buffering;
        assert!(matches!(
            remote_quick_command(&card, &preparing, super::super::RemoteQuickAction::Toggle)
                .unwrap()
                .command,
            ZoneCommand::Pause
        ));
        assert!(matches!(
            remote_quick_command(&card, &preparing, super::super::RemoteQuickAction::Next)
                .unwrap()
                .command,
            ZoneCommand::Next
        ));
        preparing.player.selection = Some(lianyin_share::structs::player_state::PlaybackSelectionProjection {
            request_id: 3,
            can_navigate: false,
            phase: lianyin_share::structs::player_state::PlaybackSelectionPhase::Preparing,
        });
        assert!(remote_quick_command(&card, &preparing, super::super::RemoteQuickAction::Next).is_err());
        preparing.player.music_list_id = Some("queue".into());
        preparing.player.play_cursor = Some(lianyin_share::structs::query::PlayCursor::ExplicitEntry {
            entry_id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
        });
        preparing.player.playback_position = Some(lianyin_share::structs::player_state::PlaybackPosition {
            current_ms: 0,
            total_ms: 60_000,
            buffer_fill: 0.0,
        });
        let entry = lianyin_share::structs::zone_control::ZoneEntryIntent::Queue {
            queue_id: "queue".into(),
            cursor: lianyin_share::structs::query::PlayCursor::ExplicitEntry {
                entry_id: "00000000-0000-0000-0000-000000000001".parse().unwrap(),
            },
            input_id: 0,
        };
        let seek = super::super::RemoteQuickAction::Seek {
            entry: entry.clone(),
            position_ms: 15_000,
        };
        assert_eq!(
            remote_quick_command(&card, &preparing, seek.clone()).unwrap().command,
            ZoneCommand::Seek {
                entry,
                position_ms: 15_000
            }
        );
        preparing.input_id += 1;
        assert!(
            remote_quick_command(&card, &preparing, seek).is_err(),
            "a drag cannot seek the next playback intent"
        );
        let mut revoked = snapshot;
        revoked.members[0].membership_id = uuid::Uuid::from_u128(73);
        assert!(remote_quick_command(&card, &revoked, super::super::RemoteQuickAction::Volume(0.4)).is_err());
        revoked.members[0].membership_id = membership_id;
        revoked.caller_capabilities =
            ZoneCapabilities::try_from(lianyin_share::structs::permission::Permissions::ZONE_VOLUME).unwrap();
        assert!(remote_quick_command(&card, &revoked, super::super::RemoteQuickAction::Toggle).is_err());
        assert!(
            remote_quick_command(&card, &revoked, super::super::RemoteQuickAction::Volume(0.4)).is_ok(),
            "volume permission is independent of transport"
        );
    }
}
