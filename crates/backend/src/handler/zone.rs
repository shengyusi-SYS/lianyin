//! # Zone 模块
//!
//! 提供播放区域和音频设备相关的处理方法。
//!
//! ## 概念说明
//!
//! - **Zone（播放区域）**: 一个独立的播放单元，可关联到特定的音频输出设备
//! - 支持多区域播放，每个区域可以独立控制播放内容和状态
//!
//! ## 方法列表
//!
//! - [`Handler::get_all_zones`] - 获取所有播放区域信息
//! - [`Handler::get_control_authority_snapshot`] - 获取全局 authority snapshot
//! - [`Handler::get_zone_control_plane_snapshot`] - 获取全局 control-plane 只读聚合快照
//! - [`Handler::enum_output_devices`] - 枚举所有可用的音频输出设备
//!
//! ## AI 开发者注意事项
//!
//! - 播放操作需要指定 zone_id
//! - authority-routing 入口只应显式解析 authority zone；zone-scoped direct control 仍必须命中传入的 `zone_id`
//! - 音频设备枚举可用于用户选择输出设备

use anyhow::Result;
use lianyin_share::EndpointId;
use lianyin_share::structs::{
    emit::EmitSenderTrait,
    invoke::{
        AddDeviceToZoneInvoke, ClaimDeviceInvoke, CreateZoneInvoke, DeleteZoneInvoke, DeviceOwnerMutationOutcome,
        DeviceOwnerRetryableReason, ForceReleaseDeviceInvoke, ForceRevokeDeviceSharingInvoke,
        GetControlAuthoritySnapshotReturn, GetRemoteRelationRestoreAuthorityInvoke,
        GetRemoteRelationRestoreAuthorityReturn, GetZoneControlPlaneSnapshotInvoke, GetZoneControlPlaneSnapshotReturn,
        GetZoneSyncSnapshotInvoke, GetZoneSyncSnapshotReturn, ListPendingHwOccupyClaimsReturn, ReleaseDeviceInvoke,
        RemoteRelationRestoreAuthority, RemoveDeviceFromZoneInvoke, RenameDeviceInvoke, RenameZoneInvoke,
        RespondHwOccupyClaimInvoke, SetCurrentZoneInvoke, SetDeviceAutoRestoreInvoke, SetDeviceDelayInvoke,
        SetDeviceEnabledInvoke, SetDeviceQualityInvoke, SetDeviceVolumeModeInvoke, SetZonePreferenceInvoke,
        SetZonePreferenceOutcome, SetZonePreferenceRejectReason,
    },
    permission::Permissions,
    player_state::{
        AudioDeviceInfoSerializable, AuthorityLifecyclePhase, DEFAULT_DEVICE_ID, DEFAULT_ZONE_ID, DeviceConfigPersist,
        DeviceId, DeviceOccupancy, DeviceRevocationState, LocalShareIntent, PlayerState, VolumeMode,
        ZoneAuthoritySummary, ZoneConfig, ZoneControlAuthoritySnapshot, ZoneControlAuthorityState,
        ZoneControlPlaneSnapshot, ZoneId, ZoneInfo, ZoneLivenessState, ZoneRosterEntry, ZoneSyncSnapshot,
        ZoneSyncState, ZoneTransportPreference,
    },
    request::{ClaimRequestResolutionKind, ClaimRequestResolutionNotification},
};
use std::collections::HashMap;
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::Handler;
use crate::device_access::ResolvedControlTarget;
use crate::device_access::{AcquirePendingClaimResult, PendingDeviceClaim};
use crate::handler::PreciseGrantEntryPoint;
use crate::music_player::types::CommittedZoneSyncSnapshot;
#[cfg(test)]
use crate::music_player::types::{CommittedAuthorityBundle, LiveZoneInfoResult};

mod authority;
#[cfg(not(feature = "local-preview"))]
pub(crate) mod collaboration;
mod content;
mod media;
mod zone_views;

mod device_binding;
mod output_config;
#[cfg(not(feature = "local-preview"))]
mod output_membership;

mod zone_lifecycle;

mod sync_snapshot;

mod remote_claim;

mod helpers;

#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) mod tests;
