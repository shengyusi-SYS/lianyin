//! Zone 弹窗 UI 构建

use std::collections::HashSet;

use bevy::prelude::*;
use fluent_bundle::FluentArgs;
use lianyin_share::structs::{
    invoke::{InvokeSenderTrait, ZonePopupNextMusicInvoke, ZonePopupPlayPauseInvoke, ZonePopupPrevMusicInvoke},
    player_state::{
        ExcludedDeviceInfo, ExclusionReason, PlaybackState, PreciseSyncFailure, ZoneId, ZoneSyncSnapshot,
        ZoneSyncState, ZoneTransportPreference,
    },
};
use ui_widget::{TapActivate, ThemeToken, tokens};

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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ZonePopupDeviceGroups {
    configured_device_ids: Vec<String>,
    participant_device_ids: Vec<String>,
    excluded_devices: Vec<ExcludedDeviceInfo>,
    out_of_sync_device_ids: HashSet<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ZonePopupSyncFlags {
    transport_preference: Option<ZoneTransportPreference>,
    source_preference: Option<lianyin_share::structs::player_state::ZoneSourcePreference>,
    sync_state: Option<ZoneSyncState>,
    max_deviation_ms: Option<u64>,
    has_holder_change: bool,
    has_excluded_devices: bool,
    teardown_unproven: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ZonePopupBadgeSpec {
    label: String,
    text_token: ThemeToken,
    background_token: ThemeToken,
}

#[cfg(test)]
pub(super) fn mobile_zone_panel_bottom_offset(structural_bottom_px: f32, navigation_bottom_px: f32) -> Val {
    Val::Px(crate::ui::layout::mobile_chrome_height() + structural_bottom_px.max(navigation_bottom_px))
}

fn derive_zone_popup_device_groups(
    configured_device_ids: &[String],
    sync_snapshot: Option<&ZoneSyncSnapshot>,
) -> ZonePopupDeviceGroups {
    let Some(sync_snapshot) = sync_snapshot else {
        return ZonePopupDeviceGroups {
            configured_device_ids: configured_device_ids.to_vec(),
            ..Default::default()
        };
    };

    let participant_ids = sync_snapshot.participants.iter().cloned().collect::<HashSet<_>>();
    let excluded_ids = sync_snapshot
        .excluded_devices
        .iter()
        .map(|device| device.device_id.clone())
        .collect::<HashSet<_>>();

    ZonePopupDeviceGroups {
        configured_device_ids: configured_device_ids
            .iter()
            .filter(|device_id| {
                !participant_ids.contains(device_id.as_str()) && !excluded_ids.contains(device_id.as_str())
            })
            .cloned()
            .collect(),
        participant_device_ids: sync_snapshot.participants.clone(),
        excluded_devices: sync_snapshot.excluded_devices.clone(),
        out_of_sync_device_ids: sync_snapshot.out_of_sync_devices.iter().cloned().collect(),
    }
}

fn derive_zone_popup_sync_flags(sync_snapshot: Option<&ZoneSyncSnapshot>) -> ZonePopupSyncFlags {
    let Some(sync_snapshot) = sync_snapshot else {
        return ZonePopupSyncFlags::default();
    };

    ZonePopupSyncFlags {
        transport_preference: Some(sync_snapshot.transport_preference),
        source_preference: Some(sync_snapshot.source_preference),
        sync_state: Some(sync_snapshot.sync_state),
        max_deviation_ms: sync_snapshot
            .max_deviation_ms
            .filter(|_| !sync_snapshot.out_of_sync_devices.is_empty()),
        has_holder_change: sync_snapshot
            .excluded_devices
            .iter()
            .any(|device| matches!(device.reason, ExclusionReason::RuntimeRouteChanged)),
        has_excluded_devices: !sync_snapshot.excluded_devices.is_empty(),
        teardown_unproven: sync_snapshot.sync_failure == Some(PreciseSyncFailure::TeardownUnproven),
    }
}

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

// ─── 展开按钮点击 ───────────────────────────────────────────────────────────

// ─── 展开区域 ───────────────────────────────────────────────────────────────

#[derive(Component, Default, Clone)]
pub(super) struct ZonePopupDeviceSummary;

pub(super) fn zone_device_summary(
    configured_device_ids: &[String],
    sync_snapshot: Option<&ZoneSyncSnapshot>,
    i18n: &crate::i18n::I18n,
) -> String {
    let flags = derive_zone_popup_sync_flags(sync_snapshot);
    if flags.sync_state == Some(ZoneSyncState::Frozen) {
        i18n.t(zone_popup_frozen_label_key(&flags))
    } else if flags.has_excluded_devices {
        i18n.t("zone-sync-partial")
    } else {
        format!("{} · {}", i18n.t("zone-clients-output"), configured_device_ids.len())
    }
}

/// Render-only facts shared by the compact shortcut and the audio details.
/// Versions and unrelated playback ticks are deliberately not retained here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ZoneSyncDetailView {
    groups: ZonePopupDeviceGroups,
    flags: ZonePopupSyncFlags,
}

impl ZoneSyncDetailView {
    pub(crate) fn new(configured: &[String], snapshot: Option<&ZoneSyncSnapshot>) -> Self {
        Self {
            groups: derive_zone_popup_device_groups(configured, snapshot),
            flags: derive_zone_popup_sync_flags(snapshot),
        }
    }

    pub(crate) fn device_ids(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.groups
            .configured_device_ids
            .iter()
            .chain(&self.groups.participant_device_ids)
            .chain(self.groups.excluded_devices.iter().map(|device| &device.device_id))
            .filter(|id| seen.insert((*id).clone()))
            .cloned()
            .collect()
    }

    pub(crate) fn source_preference(&self) -> Option<lianyin_share::structs::player_state::ZoneSourcePreference> {
        self.flags.source_preference
    }
    pub(crate) fn transport_preference(&self) -> Option<ZoneTransportPreference> {
        self.flags.transport_preference
    }

    pub(crate) fn summary_labels(&self, i18n: &crate::i18n::I18n) -> Vec<(String, ThemeToken)> {
        zone_popup_sync_badges(i18n, &self.flags)
            .into_iter()
            .map(|badge| (badge.label, badge.text_token))
            .collect()
    }

    pub(crate) fn device_tags(&self, device: &str, i18n: &crate::i18n::I18n) -> Vec<(String, ThemeToken)> {
        let exclusion = self
            .groups
            .excluded_devices
            .iter()
            .find(|item| item.device_id == device)
            .map(|item| item.reason);
        let mut tags = zone_popup_extra_tags(
            i18n,
            device,
            exclusion,
            self.groups.out_of_sync_device_ids.contains(device),
        );
        if self.groups.participant_device_ids.iter().any(|id| id == device) {
            tags.push((i18n.t("zone-active-participants"), tokens::ZONE_SUCCESS));
        }
        tags
    }
}

fn zone_popup_sync_badges(i18n: &crate::i18n::I18n, flags: &ZonePopupSyncFlags) -> Vec<ZonePopupBadgeSpec> {
    let mut badges = Vec::new();

    if matches!(flags.sync_state, Some(ZoneSyncState::Frozen)) {
        badges.push(ZonePopupBadgeSpec {
            label: i18n.t(zone_popup_frozen_label_key(flags)),
            text_token: tokens::ZONE_DANGER,
            background_token: tokens::BG_TRANSPARENT,
        });
    }

    if matches!(flags.sync_state, Some(ZoneSyncState::Degraded)) {
        badges.push(ZonePopupBadgeSpec {
            label: i18n.t(if flags.has_excluded_devices {
                "zone-sync-partial"
            } else {
                "zone-sync-stabilizing"
            }),
            text_token: tokens::ZONE_SECONDARY,
            background_token: tokens::BG_TRANSPARENT,
        });
    }

    if flags.has_holder_change {
        badges.push(ZonePopupBadgeSpec {
            label: i18n.t("zone-sync-holder-changed"),
            text_token: tokens::ZONE_SECONDARY,
            background_token: tokens::BG_TRANSPARENT,
        });
    }

    if let Some(max_deviation_ms) = flags.max_deviation_ms {
        let mut args = FluentArgs::new();
        args.set("ms", max_deviation_ms);
        badges.push(ZonePopupBadgeSpec {
            label: i18n.t_args("zone-sync-max-deviation", &args),
            text_token: tokens::ZONE_DANGER,
            background_token: tokens::BG_TRANSPARENT,
        });
    }

    badges
}

fn zone_popup_frozen_label_key(flags: &ZonePopupSyncFlags) -> &'static str {
    if flags.teardown_unproven {
        "zone-output-teardown-unproven"
    } else {
        "zone-sync-frozen"
    }
}

fn zone_popup_extra_tags(
    i18n: &crate::i18n::I18n,
    device_id: &str,
    exclusion_reason: Option<ExclusionReason>,
    out_of_sync: bool,
) -> Vec<(String, ThemeToken)> {
    let mut tags = Vec::new();
    if out_of_sync {
        tags.push((i18n.t("zone-sync-out-of-sync"), tokens::ZONE_DANGER));
    }
    if let Some(reason) = exclusion_reason {
        tags.push((
            popup_exclusion_reason_label(i18n, reason),
            popup_exclusion_reason_color(reason),
        ));
    }
    if device_id.is_empty() {
        return Vec::new();
    }
    tags
}

fn popup_exclusion_reason_label(i18n: &crate::i18n::I18n, reason: ExclusionReason) -> String {
    match reason {
        ExclusionReason::OccupiedOther => i18n.t("device-occupied-other"),
        ExclusionReason::CapabilityMismatch => i18n.t("device-capability-mismatch"),
        ExclusionReason::PermissionRevoked => i18n.t("zone-sync-permission-revoked"),
        ExclusionReason::LeaseExpired => i18n.t("zone-sync-lease-expired"),
        ExclusionReason::Disabled => i18n.t("zone-sync-device-disabled"),
        ExclusionReason::RuntimeRouteChanged => i18n.t("zone-sync-holder-changed"),
        ExclusionReason::Unavailable | ExclusionReason::RemoteDefaultOutputUnavailable => {
            i18n.t("zone-sync-unavailable")
        }
    }
}

fn popup_exclusion_reason_color(reason: ExclusionReason) -> ThemeToken {
    match reason {
        ExclusionReason::OccupiedOther => tokens::ZONE_DANGER,
        ExclusionReason::CapabilityMismatch => tokens::ZONE_SECONDARY,
        ExclusionReason::PermissionRevoked => tokens::ZONE_DANGER,
        ExclusionReason::LeaseExpired => tokens::ZONE_MUTED,
        ExclusionReason::Disabled => tokens::ZONE_MUTED,
        ExclusionReason::RuntimeRouteChanged => tokens::ZONE_ACCENT,
        ExclusionReason::Unavailable | ExclusionReason::RemoteDefaultOutputUnavailable => tokens::ZONE_MUTED,
    }
}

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

    use super::{
        ZonePopupSyncFlags, derive_zone_popup_device_groups, derive_zone_popup_sync_flags, zone_popup_frozen_label_key,
        zone_popup_play_control_displays,
    };
    use crate::ui::widget::zone_popup::{zone_popup_controls_disabled, zone_popup_selection_disabled};
    use bevy::ui::Display;
    use lianyin_share::structs::player_state::{
        ExcludedDeviceInfo, ExclusionReason, PlaybackState, PreciseSyncFailure, ZoneSyncSnapshot, ZoneSyncState,
        ZoneTransportPreference,
    };

    fn sync_snapshot() -> ZoneSyncSnapshot {
        ZoneSyncSnapshot {
            audio_path: None,
            zone_id: "zone-a".to_string(),
            snapshot_version: 3,
            transport_preference: ZoneTransportPreference::Pcm,
            source_preference: Default::default(),
            execution_active: true,
            sync_failure: None,
            sync_state: ZoneSyncState::Frozen,
            participants: vec!["device-a".to_string()],
            excluded_devices: vec![
                ExcludedDeviceInfo {
                    device_id: "device-b".to_string(),
                    reason: ExclusionReason::CapabilityMismatch,
                },
                ExcludedDeviceInfo {
                    device_id: "device-c".to_string(),
                    reason: ExclusionReason::RuntimeRouteChanged,
                },
            ],
            capability: Default::default(),
            out_of_sync_devices: vec!["device-a".to_string()],
            max_deviation_ms: Some(33),
        }
    }

    #[test]
    fn detail_sync_view_keeps_each_device_once_and_ignores_publication_only_changes() {
        let mut snapshot = sync_snapshot();
        snapshot.participants.push("device-a".into());
        let configured = vec!["device-a".into(), "device-b".into(), "device-d".into()];
        let view = super::ZoneSyncDetailView::new(&configured, Some(&snapshot));
        assert_eq!(view.device_ids(), vec!["device-d", "device-a", "device-b", "device-c"]);
        snapshot.snapshot_version += 1;
        assert_eq!(view, super::ZoneSyncDetailView::new(&configured, Some(&snapshot)));
    }

    #[test]
    fn derive_zone_popup_device_groups_splits_sync_participants_excluded_and_leftovers() {
        let groups = derive_zone_popup_device_groups(
            &[
                "device-a".to_string(),
                "device-b".to_string(),
                "device-c".to_string(),
                "device-d".to_string(),
            ],
            Some(&sync_snapshot()),
        );

        assert_eq!(groups.participant_device_ids, vec!["device-a".to_string()]);
        assert_eq!(groups.configured_device_ids, vec!["device-d".to_string()]);
        assert_eq!(groups.excluded_devices.len(), 2);
        assert!(groups.out_of_sync_device_ids.contains("device-a"));
    }

    #[test]
    fn derive_zone_popup_device_groups_keeps_legacy_configured_list_without_snapshot() {
        let groups = derive_zone_popup_device_groups(&["device-a".to_string(), "device-b".to_string()], None);

        assert_eq!(
            groups.configured_device_ids,
            vec!["device-a".to_string(), "device-b".to_string()]
        );
        assert!(groups.participant_device_ids.is_empty());
        assert!(groups.excluded_devices.is_empty());
    }

    #[test]
    fn derive_zone_popup_sync_flags_tracks_frozen_holder_change_and_deviation() {
        let flags = derive_zone_popup_sync_flags(Some(&sync_snapshot()));

        assert_eq!(
            flags,
            ZonePopupSyncFlags {
                transport_preference: Some(ZoneTransportPreference::Pcm),
                source_preference: Some(Default::default()),
                sync_state: Some(ZoneSyncState::Frozen),
                max_deviation_ms: Some(33),
                has_holder_change: true,
                has_excluded_devices: true,
                teardown_unproven: false,
            }
        );
    }

    #[test]
    fn zone_popup_degraded_exclusion_is_not_presented_as_stabilizing() {
        for (locale, partial, stabilizing) in [
            ("zh-CN", "部分设备未参与同步", "正在稳定"),
            ("en", "Some devices are not participating in sync", "Stabilizing"),
        ] {
            let i18n = crate::i18n::build_i18n(locale);
            let mut snapshot = sync_snapshot();
            snapshot.sync_state = ZoneSyncState::Degraded;
            snapshot.out_of_sync_devices.clear();
            let flags = derive_zone_popup_sync_flags(Some(&snapshot));
            let badges = super::zone_popup_sync_badges(&i18n, &flags);
            assert!(badges.iter().any(|badge| badge.label == partial));
            assert!(badges.iter().all(|badge| badge.label != stabilizing));
            snapshot.excluded_devices.clear();
            let flags = derive_zone_popup_sync_flags(Some(&snapshot));
            let badges = super::zone_popup_sync_badges(&i18n, &flags);
            assert!(badges.iter().any(|badge| badge.label == stabilizing));
        }
    }

    #[test]
    fn zone_popup_idle_sync_does_not_show_a_disabled_badge() {
        let i18n = crate::i18n::build_i18n("en");
        for mode in [ZoneTransportPreference::Raw, ZoneTransportPreference::Pcm] {
            let snapshot = ZoneSyncSnapshot {
                transport_preference: mode,
                source_preference: Default::default(),
                execution_active: false,
                sync_state: ZoneSyncState::Disabled,
                ..Default::default()
            };
            let view = super::ZoneSyncDetailView::new(&[], Some(&snapshot));
            assert!(view.summary_labels(&i18n).is_empty(), "idle {mode:?}");
        }
    }

    #[test]
    fn zone_popup_route_teardown_unproven_is_read_only_and_actionable() {
        let mut snapshot = sync_snapshot();
        snapshot.transport_preference = ZoneTransportPreference::Raw;
        snapshot.sync_failure = Some(PreciseSyncFailure::TeardownUnproven);
        let flags = derive_zone_popup_sync_flags(Some(&snapshot));

        assert_eq!(flags.sync_state, Some(ZoneSyncState::Frozen));
        assert!(flags.teardown_unproven);
        assert_eq!(zone_popup_frozen_label_key(&flags), "zone-output-teardown-unproven");
        let i18n = crate::i18n::build_i18n("en");
        let badges = super::zone_popup_sync_badges(&i18n, &flags);
        assert!(
            badges
                .iter()
                .any(|badge| badge.label == i18n.t("zone-output-teardown-unproven"))
        );
    }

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
