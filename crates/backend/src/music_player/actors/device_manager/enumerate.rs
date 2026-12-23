//! 设备枚举：使用 cpal 枚举所有可用的音频输出设备

use std::collections::HashMap;

use cpal::traits::{DeviceTrait, HostTrait};
use lianyin_media::probe_direct_capable;
use lianyin_media::system_volume::create_volume_controller;
use lianyin_share::structs::audio_format::VolumeSettings;
use lianyin_share::structs::player_state::DeviceOccupancy;

use crate::music_player::types::DeviceId;

#[cfg(feature = "sync-kernel")]
use super::super::local_device::renderer_binding::CanonicalOutputIdentity;
use super::{EnumeratedLocalDeviceInfo, EnumeratedLocalRuntimeInfo};

#[derive(Debug, thiserror::Error)]
pub(super) enum EnumerateDevicesError {
    #[error("failed to enumerate output devices: {0}")]
    OutputDevices(#[source] cpal::Error),
    #[error("failed to read default output device id: {0}")]
    DefaultDeviceId(#[source] cpal::Error),
    #[error("failed to read output device id: {0}")]
    DeviceId(#[source] cpal::Error),
    #[error("failed to read output device description: {0}")]
    DeviceDescription(#[source] cpal::Error),
}

type DeviceMetadataCandidate<T> = (
    T,
    Result<DeviceId, cpal::Error>,
    Result<cpal::DeviceDescription, cpal::Error>,
);
type AuthoritativeDeviceMetadata<T> = (T, DeviceId, cpal::DeviceDescription);

pub(super) struct EnumeratedDefaultOutput<D> {
    pub(super) id: DeviceId,
    pub(super) cpal_device: D,
    #[cfg(feature = "sync-kernel")]
    pub(super) canonical_identity: CanonicalOutputIdentity,
}

impl<D> EnumeratedDefaultOutput<D> {
    pub(super) fn map_device<T>(self, map: impl FnOnce(D) -> T) -> EnumeratedDefaultOutput<T> {
        EnumeratedDefaultOutput {
            id: self.id,
            cpal_device: map(self.cpal_device),
            #[cfg(feature = "sync-kernel")]
            canonical_identity: self.canonical_identity,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DefaultRoutePolicy {
    SystemLogical,
    MatchingPhysical,
    Unavailable,
}

pub(super) fn default_route_policy(
    is_logical_default: bool,
    has_matching_physical_runtime: bool,
) -> DefaultRoutePolicy {
    if is_logical_default {
        DefaultRoutePolicy::SystemLogical
    } else if has_matching_physical_runtime {
        DefaultRoutePolicy::MatchingPhysical
    } else {
        DefaultRoutePolicy::Unavailable
    }
}

fn collect_authoritative_device_metadata<T>(
    default_device_id: Result<Option<DeviceId>, cpal::Error>,
    candidates: impl IntoIterator<Item = DeviceMetadataCandidate<T>>,
) -> Result<(Vec<AuthoritativeDeviceMetadata<T>>, Option<DeviceId>), EnumerateDevicesError> {
    let default_device_id = default_device_id.map_err(EnumerateDevicesError::DefaultDeviceId)?;
    let candidates = candidates
        .into_iter()
        .map(|(device, device_id, device_description)| {
            let device_id = device_id.map_err(EnumerateDevicesError::DeviceId)?;
            let device_description = device_description.map_err(EnumerateDevicesError::DeviceDescription)?;
            Ok((device, device_id, device_description))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok((candidates, default_device_id))
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AndroidProjectionCandidate {
    pub id: DeviceId,
    pub name: String,
    pub device_type: cpal::DeviceType,
}

fn initial_local_device_occupancy() -> DeviceOccupancy {
    DeviceOccupancy::OccupiedSelf
}

fn default_volume_settings() -> VolumeSettings {
    VolumeSettings {
        level_volume: 1.0,
        system_volume: 1.0,
        muted: false,
    }
}

#[cfg(target_os = "linux")]
fn should_skip_linux_system_volume_probe(device_id: &str) -> bool {
    matches!(device_id, "alsa:null")
}

#[cfg(target_os = "linux")]
fn volume_settings_for_device(device_id: &str) -> VolumeSettings {
    // `alsa:null` 是 ALSA 的丢弃型虚拟 PCM，可开流但不适合作为系统音量探测目标。
    if should_skip_linux_system_volume_probe(device_id) {
        tracing::debug!(device_id, "skipping linux system-volume probe for known virtual output");
        return default_volume_settings();
    }

    match create_volume_controller(Some(device_id)) {
        Ok(controller) => VolumeSettings {
            level_volume: 1.0,
            system_volume: controller.get_master_volume().unwrap_or(1.0),
            muted: controller.is_muted().unwrap_or(false),
        },
        Err(error) => {
            tracing::debug!(device_id, error = %error, "system-volume probe unavailable, using defaults");
            default_volume_settings()
        }
    }
}

#[cfg(not(target_os = "linux"))]
fn volume_settings_for_device(device_id: &str) -> VolumeSettings {
    match create_volume_controller(Some(device_id)) {
        Ok(controller) => VolumeSettings {
            level_volume: 1.0,
            system_volume: controller.get_master_volume().unwrap_or(1.0),
            muted: controller.is_muted().unwrap_or(false),
        },
        Err(error) => {
            tracing::debug!(device_id, error = %error, "system-volume probe unavailable, using defaults");
            default_volume_settings()
        }
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
fn android_projection_candidate_priority(device_type: cpal::DeviceType) -> u8 {
    match device_type {
        cpal::DeviceType::Headphones => 6,
        cpal::DeviceType::Headset => 5,
        cpal::DeviceType::HearingAid => 4,
        cpal::DeviceType::Dock => 3,
        cpal::DeviceType::Speaker => 2,
        cpal::DeviceType::Unknown => 1,
        _ => 0,
    }
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn choose_android_projection_fallback_device_id(
    candidates: &[AndroidProjectionCandidate],
) -> Option<DeviceId> {
    candidates
        .iter()
        .max_by(|left, right| {
            android_projection_candidate_priority(left.device_type)
                .cmp(&android_projection_candidate_priority(right.device_type))
                .then_with(|| left.name.cmp(&right.name))
                .then_with(|| left.id.cmp(&right.id))
        })
        .map(|candidate| candidate.id.clone())
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn android_duplicate_name_groups(candidates: &[AndroidProjectionCandidate]) -> Vec<(String, Vec<DeviceId>)> {
    let mut name_groups: HashMap<String, Vec<DeviceId>> = HashMap::new();
    for candidate in candidates {
        name_groups
            .entry(candidate.name.clone())
            .or_default()
            .push(candidate.id.clone());
    }

    let mut groups: Vec<(String, Vec<DeviceId>)> = name_groups.into_iter().filter(|(_, ids)| ids.len() > 1).collect();
    groups.sort_by(|left, right| left.0.cmp(&right.0));
    groups
}

pub(super) fn enumerate_default_output(
    host: &cpal::Host,
) -> Result<Option<EnumeratedDefaultOutput<cpal::Device>>, EnumerateDevicesError> {
    let Some(device) = host.default_output_device() else {
        return Ok(None);
    };
    let id = device.id().map_err(EnumerateDevicesError::DefaultDeviceId)?.to_string();
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    if crate::music_player::audio_input::capture::is_capture_output(
        &id,
        &device.description().map_err(EnumerateDevicesError::DeviceDescription)?,
    ) {
        return Ok(None);
    }
    Ok(Some(EnumeratedDefaultOutput {
        #[cfg(feature = "sync-kernel")]
        canonical_identity: CanonicalOutputIdentity::from_authoritative_ids(host.id().to_string(), id.clone()),
        id,
        cpal_device: device,
    }))
}

/// 枚举所有物理输出设备。系统默认输出通过 `enumerate_default_output` 独立取得。
#[cfg(not(target_os = "ios"))]
pub(super) fn enumerate_physical_devices(
    host: &cpal::Host,
) -> Result<HashMap<DeviceId, EnumeratedLocalRuntimeInfo>, EnumerateDevicesError> {
    let mut devices = HashMap::new();

    // 枚举所有输出设备
    let output_devices = host.output_devices().map_err(EnumerateDevicesError::OutputDevices)?;
    let candidates = output_devices
        .map(|device| {
            let device_id = device.id().map(|id| id.to_string());
            let device_description = device.description();
            (device, device_id, device_description)
        })
        .collect::<Vec<_>>();
    let (candidates, _) = collect_authoritative_device_metadata(Ok(None), candidates)?;

    tracing::debug!("enumerate_physical_devices");

    for (device, device_id, device_description) in candidates {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        if crate::music_player::audio_input::capture::is_capture_output(&device_id, &device_description) {
            continue;
        }
        // 过滤非输出设备（Android 上 cpal 可能返回 Microphone/Tuner 等纯输入设备）
        if !device_description.supports_output() {
            tracing::debug!(device_id, name = %device_description.name(), device_type = ?device_description.device_type(), "skipping non-output device");
            continue;
        }

        // 按 DeviceType 白名单过滤，只保留对音乐播放有意义的输出设备
        let device_type = device_description.device_type();
        if !matches!(
            device_type,
            cpal::DeviceType::Speaker
                | cpal::DeviceType::Headphones
                | cpal::DeviceType::Headset
                | cpal::DeviceType::Dock
                | cpal::DeviceType::HearingAid
                | cpal::DeviceType::Unknown
        ) {
            tracing::debug!(device_id, name = %device_description.name(), ?device_type, "skipping non-music device");
            continue;
        }

        let supported_output_configs = device.supported_output_configs().ok().map(Iterator::collect::<Vec<_>>);
        let default_output_config = device.default_output_config().ok();

        let config_count = supported_output_configs.as_ref().map_or(0, Vec::len);
        let direct_capable = probe_direct_capable(&device_description, default_output_config.as_ref());

        let extended = device_description.extended().collect::<Vec<_>>();
        tracing::debug!(device_id, name = %device_description.name(), device_type = ?device_description.device_type(), ?extended, config_count, "enumerate_devices");

        let volume_settings = volume_settings_for_device(&device_id);

        let device_name = {
            extended
                .first()
                .map_or_else(|| device_description.name().to_string(), |name| (*name).to_string())
        };

        let device_info = EnumeratedLocalDeviceInfo {
            id: device_id.clone(),
            name: device_name,
            device_type: device_description.device_type(),
            description: device_description,
            supported_output_configs,
            default_output_config,
            direct_capable,
            supports_exclusive: false,
            volume_settings,
        };

        devices.insert(
            device_id.clone(),
            EnumeratedLocalRuntimeInfo {
                info: device_info,
                occupancy: initial_local_device_occupancy(),
                cpal_device: device.into(),
                #[cfg(feature = "sync-kernel")]
                canonical_identity:
                    super::super::local_device::renderer_binding::CanonicalOutputIdentity::from_authoritative_ids(
                        host.id().to_string(),
                        device_id,
                    ),
            },
        );
    }

    #[cfg(target_os = "android")]
    {
        let candidates: Vec<AndroidProjectionCandidate> = devices
            .values()
            .map(|runtime| AndroidProjectionCandidate {
                id: runtime.info.id.clone(),
                name: runtime.info.name.clone(),
                device_type: runtime.info.device_type,
            })
            .collect();
        for (name, device_ids) in android_duplicate_name_groups(&candidates) {
            tracing::trace!(
                name = %name,
                ?device_ids,
                "Android 枚举：检测到同名输出端点，保留全部物理端点，仅用于诊断"
            );
        }
    }

    // Android 内置设备友好名映射（合并之后执行）
    // 仅对 InterfaceType::BuiltIn 的设备替换名称，避免误命名 BLE/USB 外接设备
    // TODO: i18n — 当需要多语言时抽取到资源文件
    #[cfg(target_os = "android")]
    {
        for (id, runtime) in devices.iter_mut() {
            if runtime.info.description.interface_type() != cpal::InterfaceType::BuiltIn {
                continue;
            }
            let raw_name = runtime.info.name.clone();
            runtime.info.name = match runtime.info.device_type {
                cpal::DeviceType::Speaker => "内置扬声器".to_string(),
                // 防御性分支：当前 cpal AAudio 映射中 WiredHeadphones/WiredHeadset
                // 的 InterfaceType 为 Unknown（非 BuiltIn），实际不会到达此处
                cpal::DeviceType::Headphones => "耳机".to_string(),
                cpal::DeviceType::Headset => "耳麦".to_string(),
                _ => continue,
            };
            tracing::debug!(
                device_id = %id,
                raw_name = %raw_name,
                display_name = %runtime.info.name,
                "Android 枚举：内建设备名称已映射为友好名称"
            );
        }
    }

    Ok(devices)
}

#[cfg(test)]
mod tests {
    use cpal::{DeviceDescription, DeviceDescriptionBuilder, DeviceDirection, DeviceType, Error, ErrorKind};
    use lianyin_share::structs::player_state::DeviceOccupancy;

    use super::{
        AndroidProjectionCandidate, DefaultRoutePolicy, EnumeratedDefaultOutput, android_duplicate_name_groups,
        choose_android_projection_fallback_device_id, collect_authoritative_device_metadata, default_route_policy,
        default_volume_settings, initial_local_device_occupancy,
    };

    fn output_description(name: &str) -> DeviceDescription {
        DeviceDescriptionBuilder::new(name)
            .device_type(DeviceType::Speaker)
            .direction(DeviceDirection::Output)
            .build()
    }

    fn device_error(description: &'static str) -> Error {
        Error::with_message(ErrorKind::Other, description)
    }

    #[test]
    fn local_devices_start_as_locally_occupied() {
        assert_eq!(initial_local_device_occupancy(), DeviceOccupancy::OccupiedSelf);
    }

    #[test]
    fn default_volume_settings_use_safe_defaults() {
        let settings = default_volume_settings();
        assert_eq!(settings.level_volume, 1.0);
        assert_eq!(settings.system_volume, 1.0);
        assert!(!settings.muted);
    }

    #[test]
    fn authoritative_metadata_batch_accepts_complete_candidates() {
        let (candidates, default_device_id) = collect_authoritative_device_metadata(
            Ok(Some("default-output".to_string())),
            vec![(
                "candidate-payload",
                Ok("candidate-output".to_string()),
                Ok(output_description("Candidate Output")),
            )],
        )
        .expect("complete metadata must remain authoritative");

        assert_eq!(default_device_id.as_deref(), Some("default-output"));
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0, "candidate-payload");
        assert_eq!(candidates[0].1, "candidate-output");
        assert_eq!(candidates[0].2.name(), "Candidate Output");
    }

    #[test]
    fn authoritative_metadata_batch_rejects_default_device_id_error() {
        let result = collect_authoritative_device_metadata(
            Err(device_error("default device id unavailable")),
            vec![(
                "valid-candidate",
                Ok("valid-output".to_string()),
                Ok(output_description("Valid Output")),
            )],
        );

        assert!(
            result.is_err(),
            "a default-device identity failure must make the non-empty enumeration unavailable"
        );
    }

    #[test]
    fn authoritative_metadata_batch_rejects_candidate_device_id_error_without_partial_result() {
        let result = collect_authoritative_device_metadata(
            Ok(None),
            vec![
                (
                    "valid-candidate",
                    Ok("valid-output".to_string()),
                    Ok(output_description("Valid Output")),
                ),
                (
                    "broken-candidate",
                    Err(device_error("candidate device id unavailable")),
                    Ok(output_description("Broken Output")),
                ),
            ],
        );

        assert!(
            result.is_err(),
            "one candidate identity failure must reject the batch instead of returning the valid prefix"
        );
    }

    #[test]
    fn authoritative_metadata_batch_rejects_candidate_description_error_without_partial_result() {
        let result = collect_authoritative_device_metadata(
            Ok(None),
            vec![
                (
                    "valid-candidate",
                    Ok("valid-output".to_string()),
                    Ok(output_description("Valid Output")),
                ),
                (
                    "broken-candidate",
                    Ok("broken-output".to_string()),
                    Err(device_error("description unavailable")),
                ),
            ],
        );

        assert!(
            result.is_err(),
            "one candidate description failure must reject the batch instead of returning the valid prefix"
        );
    }

    #[test]
    fn android_virtual_default_device_is_not_assumed_in_physical_map() {
        let candidates = vec![
            AndroidProjectionCandidate {
                id: "aaudio:1".to_string(),
                name: "Phone".to_string(),
                device_type: DeviceType::Speaker,
            },
            AndroidProjectionCandidate {
                id: "aaudio:2".to_string(),
                name: "Headphones".to_string(),
                device_type: DeviceType::Headphones,
            },
        ];

        let fallback = choose_android_projection_fallback_device_id(&candidates)
            .expect("fallback device should be selected from physical map");

        assert_ne!(fallback, "aaudio:-1");
        assert!(candidates.iter().any(|candidate| candidate.id == fallback));
    }

    #[test]
    fn android_default_descriptor_retains_explicit_handle_outside_physical_map() {
        let descriptor = EnumeratedDefaultOutput {
            id: "aaudio:-1".to_string(),
            cpal_device: "explicit-default-handle",
            #[cfg(feature = "sync-kernel")]
            canonical_identity:
                super::super::super::local_device::renderer_binding::CanonicalOutputIdentity::from_authoritative_ids(
                    "AAudio",
                    "aaudio:-1",
                ),
        };

        assert_eq!(descriptor.id, "aaudio:-1");
        assert_eq!(descriptor.cpal_device, "explicit-default-handle");
        #[cfg(feature = "sync-kernel")]
        {
            assert_eq!(descriptor.canonical_identity.host_backend(), "AAudio");
            assert_eq!(descriptor.canonical_identity.device_id(), "aaudio:-1");
        }
    }

    #[test]
    fn android_default_route_policy_never_uses_physical_runtime() {
        assert_eq!(default_route_policy(true, false), DefaultRoutePolicy::SystemLogical);
        assert_eq!(default_route_policy(true, true), DefaultRoutePolicy::SystemLogical);
    }

    #[test]
    fn desktop_default_route_policy_reuses_matching_physical_runtime() {
        assert_eq!(default_route_policy(false, true), DefaultRoutePolicy::MatchingPhysical);
        assert_eq!(default_route_policy(false, false), DefaultRoutePolicy::Unavailable);
    }

    #[test]
    fn android_diagnostic_name_dedup_does_not_mutate_source_device_map() {
        let candidates = vec![
            AndroidProjectionCandidate {
                id: "aaudio:1".to_string(),
                name: "Phone".to_string(),
                device_type: DeviceType::Speaker,
            },
            AndroidProjectionCandidate {
                id: "aaudio:2".to_string(),
                name: "Phone".to_string(),
                device_type: DeviceType::Headset,
            },
        ];

        let groups = android_duplicate_name_groups(&candidates);

        assert_eq!(candidates.len(), 2);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, "Phone");
        assert_eq!(groups[0].1.len(), 2);
    }
}

// CPAL exposes only the system route on iOS; it is not a physical-device catalog.
#[cfg(target_os = "ios")]
pub(super) fn enumerate_physical_devices(
    _host: &cpal::Host,
) -> Result<HashMap<DeviceId, EnumeratedLocalRuntimeInfo>, EnumerateDevicesError> {
    Ok(HashMap::new())
}
