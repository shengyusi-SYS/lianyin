#[cfg(not(target_os = "android"))]
mod data_directory;
pub mod endpoint;
#[cfg(not(target_os = "android"))]
pub use data_directory::{DataDirectoryError, initialize_data_dir, resolve_data_dir};
pub mod frontend_wake;
pub mod license;
pub mod pairing_target;
pub mod startup_diagnostics;
pub mod structs;
pub mod sync;
pub mod user_text;
pub mod volume;

pub use lianyin_project_paths::workspace_root as development_workspace_root;

/// Development logs follow the active checkout, never the build machine's path.
/// Standalone debug binaries and installed applications use their profile.
pub fn log_dir() -> PathBuf {
    #[cfg(all(debug_assertions, not(any(target_os = "android", target_os = "ios"))))]
    if let Some(root) = development_workspace_root() {
        return root.join("log");
    }
    data_dir().join("log")
}

pub type EndpointId = iroh::PublicKey;

use std::path::Path;
use std::path::PathBuf;
#[cfg(target_os = "android")]
use std::sync::OnceLock;

use path_slash::PathExt;
use structs::identity::DeviceType;

/// Global storage for Android data directory, must be set before use
#[cfg(target_os = "android")]
static ANDROID_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();

/// 获取封面文件存储目录（与数据库同级）
pub fn covers_dir() -> PathBuf {
    data_dir().join("covers")
}

pub fn normalize_path(path: &Path) -> String {
    let simplified = dunce::simplified(path);
    simplified.to_slash_lossy().into_owned()
}

pub fn normalize_path_string(path: &str) -> String {
    if looks_like_windows_path(path) {
        path.replace('\\', "/")
    } else {
        path.to_string()
    }
}

fn looks_like_windows_path(path: &str) -> bool {
    let bytes = path.as_bytes();
    let has_drive_prefix =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && is_windows_separator(bytes[2]);
    let is_unc_path = path.starts_with(r"\\");
    has_drive_prefix || is_unc_path
}

fn is_windows_separator(byte: u8) -> bool {
    byte == b'\\' || byte == b'/'
}

const COVER_HASH_MAX_LEN: usize = 128;

pub fn is_valid_cover_hash(cover_hash: &str) -> bool {
    let len = cover_hash.len();
    if len == 0 || len > COVER_HASH_MAX_LEN {
        return false;
    }

    cover_hash
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub mod cover;
pub use cover::{load_cover_from_disk, load_decoded_cover_from_disk, save_cover_to_disk};

/// Set the Android data directory. Call this early during app startup on Android.
#[cfg(target_os = "android")]
pub fn set_android_data_dir(path: PathBuf) {
    let _ = ANDROID_DATA_DIR.set(path);
}

/// Dummy function for non-Android platforms
#[cfg(not(target_os = "android"))]
pub fn set_android_data_dir(_path: PathBuf) {}

#[cfg(not(target_os = "android"))]
pub fn data_dir() -> PathBuf {
    data_directory::data_dir()
}

/// User media lives outside the protected profile directory on iOS.
/// Canonicalize the sandbox home so library validation sees the real path,
/// rather than Apple's `/var` alias for `/private/var`.
#[cfg(target_os = "ios")]
pub fn ios_media_dir() -> std::io::Result<PathBuf> {
    let home = PathBuf::from(objc2_foundation::NSHomeDirectory().to_string());
    Ok(std::fs::canonicalize(home)?.join("Documents/Music"))
}

#[cfg(target_os = "android")]
pub fn data_dir() -> PathBuf {
    // Try to use the explicitly set path first
    if let Some(path) = ANDROID_DATA_DIR.get() {
        return path.clone();
    }

    // Fallback: use standard Android internal storage path for our package
    // The package name is fun.eztools.lianyin
    let path = PathBuf::from("/data/data/fun.eztools.lianyin/files");
    if path.exists() {
        return path;
    }

    // Alternative path (for some Android versions)
    let path = PathBuf::from("/data/user/0/fun.eztools.lianyin/files");
    if path.exists() {
        return path;
    }

    // Last resort: create in tmp
    PathBuf::from("/data/local/tmp/lianyin")
}

// ━━ 设备名与类型检测 ━━

/// 获取系统设备名，用于 P2P 发现时的默认显示名称。
pub fn system_device_name() -> String {
    lianyin_device_name::system_device_name()
}

/// 初始化流程内使用的保守默认显示名。
///
/// 不读取系统设备名、蓝牙名或 hostname；用户最终确认后会提升为
/// `DisplayNameSource::UserDefined`。
pub fn default_setup_display_name() -> String {
    "我的涟音设备".to_string()
}

/// 根据编译目标自动检测设备类型
pub fn detect_device_type() -> DeviceType {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        DeviceType::Mobile
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        DeviceType::Desktop
    }
}

#[cfg(test)]
#[test]
fn library_meta_cover_hash_json_roundtrip() {
    use chrono::Utc;

    use crate::structs::library::{Library, LibraryMeta, LibraryPrivate};
    use crate::structs::sharing::{ContentSource, SharedContentMode};

    let library = Library {
        meta: LibraryMeta {
            id: "library-1".to_string(),
            path: "/Users/demo/Music".to_string(),
            name: "Demo Library".to_string(),
            cover_hash: "ABC123".to_string(),
        },
        private: LibraryPrivate {
            source: Some(ContentSource {
                auto_update: true,
                origin_endpoint_id: "endpoint-1".to_string(),
                origin_id: "remote-library-1".to_string(),
                origin_display_name: "Remote Host".to_string(),
                mode: SharedContentMode::Favorited,
                resolved_cover_hash_snapshot: None,
                last_synced: None,
                updated_at: Utc::now(),
                subscription_state: Default::default(),
                content_sync_state: Default::default(),
                availability_state: Default::default(),
                source_state: Default::default(),
                access_state: Default::default(),
                last_seen_revision_id: None,
                last_sync_error: None,
                last_sync_attempt_at: None,
                last_successful_sync_at: None,
                next_auto_sync_after: None,
                last_track_resolution: None,
            }),
            ..Default::default()
        },
        ..Default::default()
    };

    let json = serde_json::to_string(&library).unwrap();
    let roundtrip: Library = serde_json::from_str(&json).unwrap();
    assert_eq!(roundtrip.meta.cover_hash, "ABC123");
    assert_eq!(roundtrip.meta.path, "/Users/demo/Music");

    let mut remote_view = roundtrip.clone();
    remote_view.meta.path.clear();

    let remote_json = serde_json::to_string(&remote_view).unwrap();
    let remote_roundtrip: Library = serde_json::from_str(&remote_json).unwrap();
    assert_eq!(remote_roundtrip.meta.cover_hash, "ABC123");
    assert!(remote_roundtrip.meta.path.is_empty());
}

#[cfg(all(test, unix))]
#[test]
fn normalize_path_preserves_unix_backslash_characters() {
    let path = std::path::Path::new("/tmp/music\\library/song.mp3");

    assert_eq!(normalize_path(path), "/tmp/music\\library/song.mp3");
}

#[cfg(test)]
#[test]
fn normalize_path_string_normalizes_windows_drive_path() {
    assert_eq!(
        normalize_path_string(r"N:\musics\1\song-a.mp3"),
        "N:/musics/1/song-a.mp3"
    );
}

#[cfg(test)]
#[test]
fn cover_hash_validation_accepts_existing_hash_shapes() {
    assert!(is_valid_cover_hash("ABC123DEF456"));
    assert!(is_valid_cover_hash("directory-cover_hash-01"));
}

#[cfg(test)]
#[test]
fn cover_hash_validation_rejects_empty_encoded_traversal_slash_and_dot_inputs() {
    for invalid in [
        "",
        "..%2Fescape",
        "nested/path",
        r"nested\path",
        ".",
        "..",
        "cover.hash",
    ] {
        assert!(!is_valid_cover_hash(invalid), "{invalid} should be rejected");
        assert!(
            load_cover_from_disk(invalid).is_none(),
            "{invalid} should not read from disk"
        );
        let error = save_cover_to_disk(invalid, b"cover-bytes").expect_err("invalid hash should be rejected");
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
    }
}
