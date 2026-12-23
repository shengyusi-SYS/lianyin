//! Shared local control protocol. Neither side depends on the other's runtime.
pub mod client;
pub mod contract;
pub mod local_socket;
pub mod platform_paths;
pub mod profile;
pub mod transport;

pub use lianyin_app_version::APP_VERSION;

/// Human-readable command version. IPC continues to use the unadorned product version.
pub const COMMAND_VERSION: &str = if lianyin_share::license::LOCAL_PREVIEW {
    lianyin_app_version::LOCAL_PREVIEW_VERSION
} else {
    APP_VERSION
};

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;

    use tempfile::TempDir;

    pub(crate) fn socket_path() -> (TempDir, PathBuf) {
        // Keep the socket name short: macOS's per-user temporary root is long.
        // The directory owns isolation and cleanup for the entire test.
        let directory = tempfile::tempdir().expect("isolated CLI runtime");
        #[cfg(not(target_os = "windows"))]
        let path = directory.path().join("cli.sock");
        #[cfg(target_os = "windows")]
        let path = PathBuf::from(format!(r"\\.\pipe\lianyin-cli-test-{}", uuid::Uuid::now_v7()));
        (directory, path)
    }
}
