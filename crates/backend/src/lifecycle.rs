pub mod activated;
pub mod activation_coordinator;
pub mod bootstrap;
pub mod control_socket;
pub mod instance;
pub mod network;
pub use lianyin_local_ipc::platform_paths;
pub mod shutdown;
pub(crate) mod startup_deadline;
pub mod startup_error;
pub mod storage;

#[cfg(test)]
mod reset_tests;
#[cfg(test)]
mod tests;
