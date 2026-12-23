use std::{
    io,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

/// Returns the profile‑private runtime directory (`<data_dir>/runtime`).
///
/// This directory is used for the owner lock file, control socket, and other
/// per‑instance runtime artefacts.  On all platforms it lives under the
/// application data directory resolved by [`lianyin_share::data_dir`].
pub fn runtime_dir() -> PathBuf {
    lianyin_share::data_dir().join("runtime")
}

/// Creates the profile-private runtime directory and applies platform
/// permissions expected by local IPC and lock files.
pub fn prepare_runtime_dir() -> io::Result<PathBuf> {
    let dir = runtime_dir();
    ensure_private_runtime_dir(&dir)?;
    Ok(dir)
}

#[cfg(unix)]
fn ensure_private_runtime_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;

    std::fs::create_dir_all(path)?;
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_mode(0o700);
    std::fs::set_permissions(path, permissions)
}

#[cfg(not(unix))]
fn ensure_private_runtime_dir(path: &Path) -> io::Result<()> {
    std::fs::create_dir_all(path)
}

/// Returns the path to the instance owner lock file.
///
/// On Windows the lock file is placed under `%LOCALAPPDATA%` (not roaming
/// `%APPDATA%`) so that it is tied to the *machine*, not the user profile
/// that may roam across machines.
#[cfg(target_os = "windows")]
pub fn lock_file_path() -> PathBuf {
    let local_appdata = dirs::data_local_dir().expect("Failed to get LOCALAPPDATA");
    windows_lock_path_for_profile(&local_appdata, &profile_hash())
}

#[cfg(any(test, target_os = "windows"))]
fn windows_lock_path_for_profile(local_appdata: &Path, profile_hash: &str) -> PathBuf {
    let app_dir = local_appdata.join("fun.eztools").join("EZtools").join("lianyin");
    app_dir.join("instances").join(format!("{profile_hash}.lock"))
}

/// Returns the path to the instance owner lock file.
#[cfg(not(target_os = "windows"))]
pub fn lock_file_path() -> PathBuf {
    runtime_dir().join("instance.lock")
}

/// Returns the path for the local control socket / named pipe.
///
/// Unix sockets live in the profile‑private runtime directory with `0700`
/// permissions. Windows uses a named pipe path because `interprocess`
/// requires the `\\.\pipe\` namespace there.
#[cfg(target_os = "windows")]
pub fn control_socket_path() -> io::Result<PathBuf> {
    Ok(windows_socket_path_for_profile(&profile_hash(), "control"))
}

#[cfg(not(target_os = "windows"))]
pub fn control_socket_path() -> io::Result<PathBuf> {
    filesystem_socket_path(&runtime_dir(), "control")
}

/// Returns the path for the local headless CLI socket.
///
/// Unix uses the profile-private runtime directory; Windows uses a named pipe.
pub fn cli_socket_path() -> io::Result<PathBuf> {
    #[cfg(target_os = "windows")]
    {
        Ok(windows_socket_path_for_profile(&profile_hash(), "cli"))
    }
    #[cfg(not(target_os = "windows"))]
    {
        filesystem_socket_path(&runtime_dir(), "cli")
    }
}

#[cfg(not(target_os = "windows"))]
fn filesystem_socket_path(runtime: &Path, channel: &str) -> io::Result<PathBuf> {
    let path = runtime.join(format!("{channel}.sock"));

    #[cfg(unix)]
    std::os::unix::net::SocketAddr::from_pathname(&path).map_err(|error| {
        io::Error::new(
            error.kind(),
            anyhow::Error::new(error).context(
                "The selected data directory cannot host a Unix socket; use a shorter data directory (CLI: --data-dir)",
            ),
        )
    })?;

    Ok(path)
}

#[cfg(any(test, target_os = "windows"))]
fn windows_socket_path_for_profile(profile_hash: &str, channel: &str) -> PathBuf {
    PathBuf::from(format!(r"\\.\pipe\lianyin-{profile_hash}-{channel}"))
}

/// Returns a short hash derived from the application data directory,
/// suitable for embedding in lock‑file metadata so that two profiles
/// on the same machine are distinguishable.
pub fn profile_hash() -> String {
    let data_dir = lianyin_share::data_dir();
    let canonical = data_dir.to_string_lossy();
    let hash = Sha256::digest(canonical.as_bytes());
    // Use first 8 bytes as hex – long enough to avoid collisions, short enough
    // to be human‑readable in diagnostics.
    hash.iter().take(8).map(|b| format!("{b:02x}")).collect::<String>()
}

/// Returns the product version shared with the native distribution metadata.
pub fn app_version() -> String {
    crate::APP_VERSION.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_dir_is_absolute() {
        let dir = runtime_dir();
        assert!(dir.is_absolute(), "runtime_dir must be absolute: {dir:?}");
    }

    #[test]
    fn lock_file_path_is_absolute() {
        let path = lock_file_path();
        assert!(path.is_absolute(), "lock_file_path must be absolute: {path:?}");
    }

    #[test]
    fn control_socket_path_is_absolute() {
        let path = control_socket_path().expect("valid default control address");
        assert!(path.is_absolute(), "control_socket_path must be absolute: {path:?}");
    }

    #[test]
    fn cli_socket_path_is_absolute() {
        let path = cli_socket_path().expect("valid default CLI address");
        assert!(path.is_absolute(), "cli_socket_path must be absolute: {path:?}");
    }

    #[test]
    fn windows_control_socket_path_uses_named_pipe_namespace() {
        let path = windows_socket_path_for_profile("abc123", "control");
        assert_eq!(path.to_string_lossy(), r"\\.\pipe\lianyin-abc123-control");
    }

    #[test]
    fn cli_release_windows_endpoints_separate_profiles_and_protocols() {
        assert_eq!(
            windows_socket_path_for_profile("profile-a", "cli").to_string_lossy(),
            r"\\.\pipe\lianyin-profile-a-cli"
        );
        assert_eq!(
            windows_socket_path_for_profile("profile-b", "cli").to_string_lossy(),
            r"\\.\pipe\lianyin-profile-b-cli"
        );
        assert_eq!(
            windows_socket_path_for_profile("profile-a", "control").to_string_lossy(),
            r"\\.\pipe\lianyin-profile-a-control"
        );
    }

    #[test]
    fn cli_release_windows_locks_are_profile_scoped_and_machine_local() {
        let local_appdata = Path::new("machine-local-appdata");
        let first = windows_lock_path_for_profile(local_appdata, "profile-a");
        let second = windows_lock_path_for_profile(local_appdata, "profile-b");
        assert_ne!(first, second, "different profiles must not share an instance lock");
        assert!(first.starts_with(local_appdata));
        assert!(second.starts_with(local_appdata));
    }

    // Unix-only default test: validates SocketAddr construction without binding
    // a socket or accessing the supplied filesystem paths.
    #[cfg(unix)]
    #[test]
    fn cli_release_unix_socket_addresses_reject_long_profile_paths_with_recovery() {
        let runtime = Path::new("/tmp/cli-profile/runtime");
        let long_runtime = PathBuf::from(format!("/tmp/{}/runtime", "a".repeat(160)));
        for channel in ["control", "cli"] {
            assert_eq!(
                filesystem_socket_path(runtime, channel).unwrap(),
                runtime.join(format!("{channel}.sock"))
            );
            let error = filesystem_socket_path(&long_runtime, channel).expect_err("unusable socket address");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
            assert!(error.to_string().contains("--data-dir"));
        }
    }

    #[test]
    fn profile_hash_is_non_empty() {
        let hash = profile_hash();
        assert!(!hash.is_empty(), "profile_hash must not be empty");
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_runtime_dir_sets_owner_only_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let runtime_dir = temp_dir.path().join("runtime");

        ensure_private_runtime_dir(&runtime_dir).expect("prepare runtime dir");

        let mode = runtime_dir
            .metadata()
            .expect("runtime dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "runtime dir must be profile-private");
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_runtime_dir_tightens_existing_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let temp_dir = tempfile::tempdir().expect("create temp dir");
        let runtime_dir = temp_dir.path().join("runtime");
        std::fs::create_dir_all(&runtime_dir).expect("create runtime dir");
        std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o755))
            .expect("set permissive runtime dir mode");

        ensure_private_runtime_dir(&runtime_dir).expect("prepare runtime dir");

        let mode = runtime_dir
            .metadata()
            .expect("runtime dir metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o700, "runtime dir permissions must be tightened");
    }
}
