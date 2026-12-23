use lianyin_share::structs::player_state::AudioDeviceInfoSerializable;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneControlVariant {
    PrimaryBar,
    SummaryCard,
    DetailPanel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneControlAction {
    SwitchCurrent,
    ToggleExpand,
    TogglePlayPause,
    Prev,
    Next,
    Seek,
    SetZoneVolume,
}

pub fn action_updates_current_marker(action: ZoneControlAction) -> bool {
    matches!(action, ZoneControlAction::SwitchCurrent)
}

/// Toggle the expanded state for a zone popup card.
///
/// `current` is the currently expanded zone (local viewing context), `clicked` is the
/// zone the user clicked the expand button for. This implements simple toggle semantics:
/// clicking the already-expanded zone collapses it, clicking a different zone expands it.
///
/// Note: This is purely for local UI expand/collapse. It does NOT switch authority.
/// Authority switching is handled separately by `SwitchCurrent` action.
pub fn next_expanded_zone(current: Option<&str>, clicked: &str) -> Option<String> {
    match current {
        Some(current_zone_id) if current_zone_id == clicked => None,
        _ => Some(clicked.to_string()),
    }
}

pub fn collect_zone_devices(
    zone_device_ids: &[String],
    devices: &[AudioDeviceInfoSerializable],
) -> Vec<AudioDeviceInfoSerializable> {
    devices
        .iter()
        .filter(|device| zone_device_ids.iter().any(|device_id| device_id == &device.id))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use lianyin_share::structs::player_state::{
        AudioDeviceInfoSerializable, DeviceOccupancy, DeviceStatus, VolumeMode,
    };

    use super::{ZoneControlAction, action_updates_current_marker, collect_zone_devices, next_expanded_zone};

    #[test]
    fn only_explicit_switch_action_updates_current_marker() {
        assert!(action_updates_current_marker(ZoneControlAction::SwitchCurrent));
        assert!(!action_updates_current_marker(ZoneControlAction::ToggleExpand));
        assert!(!action_updates_current_marker(ZoneControlAction::TogglePlayPause));
        assert!(!action_updates_current_marker(ZoneControlAction::Prev));
        assert!(!action_updates_current_marker(ZoneControlAction::Next));
        assert!(!action_updates_current_marker(ZoneControlAction::Seek));
        assert!(!action_updates_current_marker(ZoneControlAction::SetZoneVolume));
    }

    #[test]
    fn header_switch_area_updates_current_marker_but_secondary_controls_do_not() {
        assert!(action_updates_current_marker(ZoneControlAction::SwitchCurrent));
        assert!(!action_updates_current_marker(ZoneControlAction::TogglePlayPause));
        assert!(!action_updates_current_marker(ZoneControlAction::ToggleExpand));
        assert!(!action_updates_current_marker(ZoneControlAction::SetZoneVolume));
    }

    #[test]
    fn next_expanded_zone_toggles_and_replaces_previous() {
        assert_eq!(next_expanded_zone(None, "zone-a"), Some("zone-a".to_string()));
        assert_eq!(next_expanded_zone(Some("zone-a"), "zone-a"), None);
        assert_eq!(next_expanded_zone(Some("zone-a"), "zone-b"), Some("zone-b".to_string()));
    }

    #[test]
    fn collect_zone_devices_preserves_device_order() {
        let devices = vec![
            sample_device("device-a"),
            sample_device("device-b"),
            sample_device("device-c"),
        ];

        let collected = collect_zone_devices(&["device-c".to_string(), "device-a".to_string()], &devices);

        let ids = collected.into_iter().map(|device| device.id).collect::<Vec<_>>();
        assert_eq!(ids, vec!["device-a".to_string(), "device-c".to_string()]);
    }

    #[test]
    fn collect_zone_devices_returns_empty_when_zone_has_no_matching_devices() {
        let devices = vec![sample_device("device-a"), sample_device("device-b")];

        let collected = collect_zone_devices(&["device-c".to_string()], &devices);

        assert!(collected.is_empty());
    }

    fn sample_device(id: &str) -> AudioDeviceInfoSerializable {
        AudioDeviceInfoSerializable {
            candidate_online: None,
            output_route_policy: None,
            id: id.to_string(),
            name: format!("Device {id}"),
            nickname: None,
            device_type: "speaker".to_string(),
            sample_rate: Some(48_000),
            channels: Some(2),
            is_default: false,
            enabled: true,
            status: DeviceStatus::Ready,
            occupancy: DeviceOccupancy::Free,
            direct_capable: false,
            delay_ms: 0.0,
            volume_mode: VolumeMode::Level,
            current_zone_id: "default".to_string(),
            supported_qualities: Vec::new(),
            selected_quality: None,
            direct: false,
            device_instance_id: None,
            endpoint_id: None,
            client_name: None,
            owner_epoch: None,
            remote_owner: None,
            claim_allowed: true,
            share_intent: Default::default(),
            allow_auto_restore: false,
            auto_restore_disable_pending: false,
            share_revision: 0,
            revocation_state: Default::default(),
            restore_state: None,
        }
    }
}
