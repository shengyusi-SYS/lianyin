// MusicPlayer 模块
//
// 基于 Actor 模型 (ractor) 的多设备音频播放系统
//
// 功能特性:
// - 多设备分组播放 (Zone)
// - 独立 Zone 控制
// - 音量控制 (VolumeController)
// - 设备选择 (DeviceManager/LocalDevice)

mod actors;
#[cfg(any(test, not(feature = "local-preview")))]
pub(crate) use actors::EndpointClockSessionCapability;
#[cfg(not(feature = "local-preview"))]
pub(crate) use actors::local_device::OutputFile;
pub(crate) mod audio_input;
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use actors::{drive_recovered_clock_probe_for_test, reply_clock_session_missing_for_test};
pub(crate) mod client_members;
pub(crate) mod control_authority;
mod controller;
pub(crate) mod file_range;
pub mod http_range_reader;
pub(crate) mod input_authority;
pub(crate) mod local_resource;
mod operation_grant;
pub(crate) use lianyin_playback_audio::pcm_processing;
pub(crate) mod quality;
pub(crate) mod selection;
pub(crate) mod sendspin_adapter;
pub(crate) mod source_outcome;
pub mod sync;
pub mod types;
pub(crate) mod zone_audio;
pub mod zone_audio_hub;

// 导出主要接口
pub use controller::MusicPlayerController;
pub(crate) use controller::RemoteRelationMutationGuard;

// 导出 Actor 类型（供高级用户使用）
#[cfg(not(feature = "local-preview"))]
pub use actors::EndpointClockRegistry;
#[cfg(not(feature = "local-preview"))]
pub(crate) use actors::EndpointClockRegistryArguments;
pub use actors::VolumeController;
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use actors::hold_output_preparation;
#[cfg(test)]
pub(crate) use actors::hold_source_result;
#[cfg(not(feature = "local-preview"))]
pub(crate) use actors::{AudioSourceClock, RendererClockWait};
pub(crate) use actors::{
    EndpointClockMemberRemovalAck, EndpointClockRegistryMessage, make_remote_device_id, parse_remote_device_id,
};
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use actors::{
    HermeticDeviceManager, ProductionPreciseTeardownFixture, spawn_production_precise_faultable_fixture,
    spawn_production_precise_lifecycle_fixture_with_clock, spawn_production_precise_teardown_fixture,
};
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use actors::{RemoteDeviceProxy, RemoteDeviceProxyArguments, spawn_outbound_clock_session_owner};
#[cfg(test)]
pub(crate) use controller::HermeticPlaybackFixture;
// 预留导出 - 未来供高级用户直接访问
#[allow(unused)]
pub use actors::{DeviceManager, SourceManager};

#[cfg(all(test, feature = "sync-kernel", not(feature = "local-preview")))]
pub(crate) use actors::{
    TestOutputRoute, spawn_logical_default_receiver_for_test, spawn_pcm_receiver_manager_for_test,
    spawn_pcm_receiver_manager_with_routes_for_test,
};
