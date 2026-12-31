pub mod activated;
pub mod activation_coordinator;
pub mod bootstrap;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
mod control_socket;
pub mod instance;
pub mod network;
pub use lianyin_local_ipc::platform_paths;
pub mod shutdown;
pub(crate) mod startup_deadline;
pub mod startup_error;
pub mod storage;

/// Desktop instance handshake version, also reported by CLI diagnostics.
pub(crate) const CONTROL_PROTOCOL_VERSION: u32 = 1;

#[cfg(test)]
mod reset_tests;
#[cfg(test)]
mod tests;
