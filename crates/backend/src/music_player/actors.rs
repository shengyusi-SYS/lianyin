//! Actor 实现模块
//!
//! 本模块包含音乐播放器的所有 Actor 实现。

mod device_manager;
mod endpoint_clock_registry;
pub(crate) mod local_device;
#[cfg(not(feature = "local-preview"))]
mod remote_device_proxy;
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use remote_device_proxy::{RemoteDeviceProxy, RemoteDeviceProxyArguments};
mod source_manager;
mod supervisor;
mod volume_controller;
mod zone;
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use zone::hold_output_preparation;
#[cfg(test)]
pub(crate) use zone::hold_source_result;
mod zone_manager;

// 预留的 Actors（未来功能）
mod audio_router;
mod sample_rate_converter;
mod spatial_audio_processor;

// 导出当前使用的 Actors
pub use device_manager::DeviceManager;
#[cfg(test)]
pub(crate) use device_manager::HermeticDeviceManager;
pub(crate) use device_manager::OutputSlotReservationIssuer;
// Reuse the actual owner fixture across test modules; this is not a production API.
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use device_manager::tests::spawn_outbound_clock_session_owner;
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use device_manager::tests::spawn_relation_owner_for_test;
#[cfg(all(test, feature = "sync-kernel", not(feature = "local-preview")))]
pub(crate) use device_manager::tests::{
    spawn_logical_default_receiver_for_test, spawn_pcm_receiver_manager_for_test,
    spawn_pcm_receiver_manager_with_devices_for_test, spawn_pcm_receiver_manager_with_routes_for_test,
};
pub(crate) use device_manager::{make_remote_device_id, parse_remote_device_id};
pub(crate) use endpoint_clock_registry::EndpointClockMemberRemovalAck;
#[cfg(not(feature = "local-preview"))]
pub use endpoint_clock_registry::EndpointClockRegistry;
#[cfg(not(feature = "local-preview"))]
pub(crate) use endpoint_clock_registry::EndpointClockRegistryArguments;
pub(crate) use endpoint_clock_registry::EndpointClockRegistryMessage;
#[allow(unused_imports)]
pub(crate) use endpoint_clock_registry::{AudioSourceClock, EndpointClockSessionCapability, RendererClockWait};
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use endpoint_clock_registry::{drive_recovered_clock_probe_for_test, reply_clock_session_missing_for_test};
#[cfg(all(test, feature = "sync-kernel", not(feature = "local-preview")))]
pub(crate) use local_device::output_slot::SharedOutputRoute as TestOutputRoute;
#[cfg(all(test, not(feature = "local-preview")))]
pub(crate) use local_device::tests::{
    ProductionPreciseTeardownFixture, spawn_production_precise_faultable_fixture,
    spawn_production_precise_lifecycle_fixture_with_clock, spawn_production_precise_teardown_fixture,
};
// LocalDevice 和 LocalDeviceArguments 仅在 device_manager 内部使用，不重导出
pub use source_manager::SourceManager;
pub use supervisor::MusicPlayerSupervisor;
pub use volume_controller::VolumeController;
pub(crate) use zone::{Zone, ZoneArguments};
pub(crate) use zone_manager::ZoneManager;

// 预留导出（未来功能）
#[allow(unused_imports)]
pub use audio_router::AudioRouter;
#[allow(unused_imports)]
pub use sample_rate_converter::SampleRateConverter;
#[allow(unused_imports)]
pub use spatial_audio_processor::SpatialAudioProcessor;
