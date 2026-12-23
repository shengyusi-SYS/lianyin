mod budget;
pub use lianyin_local_ipc::{contract, profile, transport};
pub mod dispatcher;
pub mod gui_host;
pub mod host;
pub mod invoke_client;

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
