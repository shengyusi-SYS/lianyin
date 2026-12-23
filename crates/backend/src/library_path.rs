//! 音乐库路径安全验证器
//!
//! 提供统一的路径验证入口，确保：
//! - 路径已规范化（普通文件系统与 Windows 挂载卷共用入口）
//! - 拒绝受保护的系统路径（根目录、/etc、/proc、/sys、/dev、/run、/var、/tmp）
//! - 拒绝应用自身 profile/data 目录
//! - 拒绝规范化后重复的路径
//! - 扫描阶段拒绝根目录外的条目（防止符号链接逃逸）
//!
//! 此模块是本地 invoke 与远端 request 共享的后端不变量，
//! 也是未来任何 setup/settings 路径选择器的统一入口。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};

use crate::db::AppDb;

#[cfg(windows)]
mod windows;

/// Resolve symlinks on native filesystems and mounted Windows drives alike.
pub(crate) fn canonicalize_library_path(path: &Path) -> std::io::Result<PathBuf> {
    match dunce::canonicalize(path) {
        #[cfg(windows)]
        Err(error) if error.raw_os_error() == Some(1005) => windows::canonicalize_unrecognized_volume(path),
        result => result,
    }
}

/// Observe the same canonical directory identity used by library creation.
pub(crate) fn is_registered_library_directory(path: &Path, db: &AppDb) -> Result<bool> {
    let canonical = canonicalize_library_path(path)?;
    Ok(db.find_library_by_path(&canonical)?.is_some())
}

// ━━ ValidLibraryRoot ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// 通过验证的音乐库根路径
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidLibraryRoot {
    /// 用户输入的原始路径
    pub original: PathBuf,
    /// 已解析链接的绝对路径
    pub canonical: PathBuf,
    /// 规范化的字符串表示（用于数据库查找和比较）
    pub normalized: String,
}

// ━━ ProtectedPathKind ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// 受保护路径分类
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProtectedPathKind {
    /// 文件系统根目录（Unix: `/`，Windows: `C:\` 等）
    FilesystemRoot,
    /// 系统目录（Unix: `/etc`, `/proc`, `/sys`, `/dev`, `/run`, `/var`）
    SystemDirectory,
    /// 临时目录（Unix: `/tmp`, `/private/tmp`；Windows: `%TEMP%`）
    TemporaryDirectory,
    /// 设备命名空间（Unix: `/dev`）
    DeviceNamespace,
    /// 回收站
    RecycleBin,
    /// 应用自身 profile/data 目录
    AppProfileRoot,
}

// ━━ 受保护路径列表 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Unix 受保护前缀列表（规范化绝对路径的前缀匹配）
const PROTECTED_UNIX_PREFIXES: &[&str] = &["/etc", "/proc", "/sys", "/dev", "/run", "/var", "/tmp", "/private/tmp"];

// ━━ 分类函数 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// 判断规范化路径是否为受保护路径，返回分类
fn classify_path(canonical: &Path, app_data_dir: &Path) -> Option<ProtectedPathKind> {
    let canonical_str = canonical.to_string_lossy();

    // 1. 文件系统根目录
    if canonical.parent().is_none() {
        return Some(ProtectedPathKind::FilesystemRoot);
    }

    // 2. 系统/临时/设备目录（前缀匹配）
    for prefix in PROTECTED_UNIX_PREFIXES {
        if canonical_str.starts_with(*prefix) {
            // 精确匹配或后跟 `/`（避免 `/etc2` 被误判为 `/etc`）
            let rest = &canonical_str[prefix.len()..];
            if rest.is_empty() || rest.starts_with('/') {
                return Some(match *prefix {
                    "/tmp" | "/private/tmp" => ProtectedPathKind::TemporaryDirectory,
                    "/dev" => ProtectedPathKind::DeviceNamespace,
                    _ => ProtectedPathKind::SystemDirectory,
                });
            }
        }
    }

    // 3. 回收站
    // macOS: ~/.Trash
    if canonical_str.contains("/.Trash") {
        return Some(ProtectedPathKind::RecycleBin);
    }

    // 4. 应用自身的 data 目录
    let app_data_str = app_data_dir.to_string_lossy();
    if canonical_str.starts_with(app_data_str.as_ref()) {
        let rest = &canonical_str[app_data_str.len()..];
        if rest.is_empty() || rest.starts_with('/') {
            return Some(ProtectedPathKind::AppProfileRoot);
        }
    }

    None
}

/// 生成受保护路径的友好错误消息
fn protected_path_error(canonical: &Path, kind: ProtectedPathKind) -> anyhow::Error {
    let label = match kind {
        ProtectedPathKind::FilesystemRoot => "不能将文件系统根目录添加为音乐库",
        ProtectedPathKind::SystemDirectory => "不能将系统目录添加为音乐库",
        ProtectedPathKind::TemporaryDirectory => "不能将临时目录添加为音乐库",
        ProtectedPathKind::DeviceNamespace => "不能将设备目录添加为音乐库",
        ProtectedPathKind::RecycleBin => "不能将回收站添加为音乐库",
        ProtectedPathKind::AppProfileRoot => "不能将应用自身数据目录添加为音乐库",
    };
    anyhow!("{label}: {}", canonical.display())
}

// ━━ 公共 API ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// 验证音乐库根路径
///
/// # 验证步骤
///
/// 1. 使用共同文件系统入口规范化路径（解析符号链接）
/// 2. 验证路径存在且为目录
/// 3. 检查是否为受保护的系统路径
/// 4. 检查是否为应用自身 data 目录
/// 5. 检查规范化路径是否已存在于数据库中
///
/// # 错误
///
/// - 路径不存在或不是目录
/// - 路径是受保护的系统路径
/// - 路径已作为音乐库添加
pub fn validate_library_root(input: impl AsRef<Path>, db: &AppDb) -> Result<ValidLibraryRoot> {
    let input = input.as_ref();

    // 1. 先简化输入路径（不解析符号链接）并检查受保护前缀
    //    此步骤防止 macOS 上 /etc → /private/etc 等符号链接绕过前缀检查
    let simplified = dunce::simplified(input);
    let app_data_dir = lianyin_share::data_dir();
    if let Some(kind) = classify_path(&simplified, &app_data_dir) {
        return Err(protected_path_error(&simplified, kind));
    }

    // 2. 规范化（解析符号链接、相对路径 → 绝对路径）
    let canonical = canonicalize_library_path(input).context("无法访问所选文件夹")?;

    // 3. 必须是目录
    if !canonical.is_dir() {
        return Err(anyhow!("路径不是目录: {}", canonical.display()));
    }

    // 4. 再次检查规范化后的路径（捕获简化阶段未检测到的受保护路径）
    if let Some(kind) = classify_path(&canonical, &app_data_dir) {
        return Err(protected_path_error(&canonical, kind));
    }

    // 5. 规范化字符串（用于 DB 查找）
    let normalized = lianyin_share::normalize_path(&canonical);

    // 6. 检查是否已存在（按规范化路径）
    if let Some(existing) = db.find_library_by_path(std::path::Path::new(&normalized))? {
        return Err(anyhow!(
            "音乐库已存在: {} (ID: {})",
            existing.meta.path,
            existing.meta.id
        ));
    }

    Ok(ValidLibraryRoot {
        original: input.to_path_buf(),
        canonical,
        normalized,
    })
}

/// 验证扫描条目位于音乐库根目录内
///
/// 对扫描过程中遇到的每个文件系统条目进行规范化，
/// 拒绝规范化后不在 canonical root 内的条目（防止符号链接逃逸）。
///
/// # 返回
///
/// 成功时返回规范化后的条目路径。
///
/// # 错误
///
/// - 条目无法规范化
/// - 条目规范化后不在根目录内（符号链接逃逸）
pub fn validate_scan_entry_inside_root(root: &ValidLibraryRoot, entry: impl AsRef<Path>) -> Result<PathBuf> {
    let entry = entry.as_ref();

    // 规范化条目路径
    let canonical_entry = canonicalize_library_path(entry).context("扫描条目无法访问")?;

    // 检查是否在根目录内
    if !canonical_entry.starts_with(&root.canonical) {
        return Err(anyhow!(
            "扫描条目位于音乐库根目录之外: {} (根目录: {})",
            canonical_entry.display(),
            root.canonical.display()
        ));
    }

    Ok(canonical_entry)
}

// ━━ 单元测试 ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

#[cfg(test)]
mod tests {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix;

    use super::*;

    // Default T1: use the ignored workspace target directory outside the
    // build script's watched source tree, never the user's HOME.
    fn test_db() -> (tempfile::TempDir, AppDb) {
        let parent = lianyin_share::development_workspace_root()
            .expect("library path tests run in the source workspace")
            .join("target")
            .join("library-path-test-fixtures");
        fs::create_dir_all(&parent).unwrap();
        let base = tempfile::Builder::new()
            .prefix("library-path-")
            .tempdir_in(parent)
            .unwrap();
        let db = AppDb::new_for_test(base.path()).expect("Failed to create test DB");
        (base, db)
    }

    // ━━━ 根目录拒绝 ━━━

    #[test]
    fn reject_filesystem_root() {
        let (_base, db) = test_db();
        let result = validate_library_root("/", &db);
        assert!(result.is_err(), "应该拒绝文件系统根目录");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("文件系统根目录"), "错误消息应提及文件系统根目录: {err}");
    }

    // ━━━ 系统目录拒绝 ━━━

    #[cfg(unix)]
    #[test]
    fn reject_system_directory_etc() {
        let (_base, db) = test_db();
        let result = validate_library_root("/etc", &db);
        assert!(result.is_err(), "应该拒绝 /etc");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("系统"), "错误消息应提及系统目录: {err}");
    }

    #[cfg(unix)]
    #[test]
    fn reject_system_directory_proc() {
        let (_base, db) = test_db();
        let result = validate_library_root("/proc", &db);
        assert!(result.is_err(), "应该拒绝 /proc");
    }

    #[cfg(unix)]
    #[test]
    fn reject_system_directory_sys() {
        let (_base, db) = test_db();
        let result = validate_library_root("/sys", &db);
        assert!(result.is_err(), "应该拒绝 /sys");
    }

    // ━━━ 临时目录拒绝 ━━━

    #[cfg(unix)]
    #[test]
    fn reject_temporary_directory_tmp() {
        let (_base, db) = test_db();
        let result = validate_library_root("/tmp", &db);
        assert!(result.is_err(), "应该拒绝 /tmp");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("临时"), "错误消息应提及临时目录: {err}");
    }

    // ━━━ App profile 目录拒绝 ━━━

    #[test]
    fn reject_app_profile_root() {
        let (_base, db) = test_db();
        let app_data = lianyin_share::data_dir();
        let result = validate_library_root(&app_data, &db);
        assert!(result.is_err(), "应该拒绝应用自身数据目录");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("应用自身"), "错误消息应提及应用自身数据目录: {err}");
    }

    // ━━━ 有效的音乐库路径 ━━━

    #[test]
    fn accept_valid_library_path() {
        let (base, db) = test_db();
        let music_dir = base.path().join("my-music");
        fs::create_dir_all(&music_dir).unwrap();

        let result = validate_library_root(&music_dir, &db);
        assert!(result.is_ok(), "应该接受有效路径");
        let valid = result.unwrap();
        assert_eq!(valid.canonical, dunce::canonicalize(&music_dir).unwrap());
        assert_eq!(valid.normalized, lianyin_share::normalize_path(&valid.canonical));
    }

    // ━━━ 重复规范化路径拒绝 ━━━

    #[test]
    fn reject_duplicate_canonical_path() {
        let (base, db) = test_db();
        let music_dir = base.path().join("my-music");
        fs::create_dir_all(&music_dir).unwrap();

        assert!(!is_registered_library_directory(&music_dir, &db).unwrap());
        // 第一次添加应该成功
        let result = validate_library_root(&music_dir, &db);
        assert!(result.is_ok(), "第一次应该成功");
        let valid = result.unwrap();

        // 通过 DB 插入来模拟已存在的库
        use lianyin_share::structs::library::Library;
        let lib = Library::new("test-lib-id".to_string(), &valid.canonical).unwrap();
        db.create_library(&lib).unwrap();

        assert!(is_registered_library_directory(&music_dir, &db).unwrap());
        // 第二次应该拒绝
        let result2 = validate_library_root(&music_dir, &db);
        assert!(result2.is_err(), "重复路径应该被拒绝");
        let err = result2.unwrap_err().to_string();
        assert!(err.contains("已存在"), "错误消息应提及已存在: {err}");
    }

    // ━━━ 符号链接根目录 ━━━

    #[cfg(unix)]
    #[test]
    #[cfg(unix)]
    fn accept_symlink_root_inside_valid_area() {
        let (base, db) = test_db();
        let real_dir = base.path().join("real-music");
        let link_dir = base.path().join("link-music");
        fs::create_dir_all(&real_dir).unwrap();
        unix::fs::symlink(&real_dir, &link_dir).unwrap();

        let result = validate_library_root(&link_dir, &db);
        assert!(result.is_ok(), "应该接受指向有效位置的符号链接");
        let valid = result.unwrap();
        // canonical 应该指向真实路径
        assert_eq!(valid.canonical, dunce::canonicalize(&real_dir).unwrap());
    }

    // ━━━ 符号链接条目逃逸检测 ━━━

    #[cfg(unix)]
    #[test]
    #[cfg(unix)]
    fn reject_symlink_entry_escape() {
        let (base, db) = test_db();
        let music_dir = base.path().join("music");
        let outside_dir = base.path().join("outside");
        fs::create_dir_all(&music_dir).unwrap();
        fs::create_dir_all(&outside_dir).unwrap();

        // 在 music_dir 中创建指向外部目录的符号链接
        let escape_link = music_dir.join("escape-to-outside");
        unix::fs::symlink(&outside_dir, &escape_link).unwrap();

        let valid = validate_library_root(&music_dir, &db).unwrap();

        // 扫描到逃逸条目时应该被拒绝
        let result = validate_scan_entry_inside_root(&valid, &escape_link);
        assert!(result.is_err(), "符号链接逃逸应该被拒绝");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("之外"), "错误消息应提及根目录之外: {err}");
    }

    // ━━━ 正常扫描条目 ━━━

    #[test]
    fn accept_normal_entry_inside_root() {
        let (base, db) = test_db();
        let music_dir = base.path().join("music");
        let song = music_dir.join("song.mp3");
        fs::create_dir_all(&music_dir).unwrap();
        fs::write(&song, b"fake mp3").unwrap();

        let valid = validate_library_root(&music_dir, &db).unwrap();

        let result = validate_scan_entry_inside_root(&valid, &song);
        assert!(result.is_ok(), "正常条目应该被接受");
        let entry_path = result.unwrap();
        assert!(entry_path.starts_with(&valid.canonical));
    }

    // ━━━ 路径不存在 ━━━

    #[test]
    fn reject_non_existent_path() {
        let (base, db) = test_db();
        let nonexistent = base.path().join("does-not-exist");
        let result = validate_library_root(&nonexistent, &db);
        assert!(result.is_err(), "不存在的路径应该被拒绝");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("无法访问"), "错误消息应提及无法访问: {err}");
    }

    // ━━━ 路径不是目录 ━━━

    #[test]
    fn reject_file_as_library_root() {
        let (base, db) = test_db();
        let file_path = base.path().join("not-a-dir.txt");
        fs::write(&file_path, b"hello").unwrap();

        let result = validate_library_root(&file_path, &db);
        assert!(result.is_err(), "文件应该被拒绝");
        let err = result.unwrap_err().to_string();
        assert!(err.contains("不是目录"), "错误消息应提及不是目录: {err}");
    }

    // ━━━ classify_path 单元测试 ━━━

    #[test]
    fn classify_filesystem_root() {
        let app_data = lianyin_share::data_dir();
        let root = Path::new("/");
        let kind = classify_path(root, &app_data);
        assert_eq!(kind, Some(ProtectedPathKind::FilesystemRoot));
    }

    #[test]
    fn classify_system_directory() {
        let app_data = lianyin_share::data_dir();
        let kind = classify_path(Path::new("/etc/ssl"), &app_data);
        assert_eq!(kind, Some(ProtectedPathKind::SystemDirectory));
    }

    #[test]
    fn classify_temporary_directory() {
        let app_data = lianyin_share::data_dir();
        let kind = classify_path(Path::new("/tmp/foo"), &app_data);
        assert_eq!(kind, Some(ProtectedPathKind::TemporaryDirectory));
    }

    #[test]
    fn classify_normal_path_as_none() {
        let app_data = lianyin_share::data_dir();
        let kind = classify_path(Path::new("/Users/music"), &app_data);
        assert_eq!(kind, None);
    }

    #[test]
    fn etc2_not_misclassified_as_etc() {
        let app_data = lianyin_share::data_dir();
        // /etc2 不应被误判为 /etc
        let kind = classify_path(Path::new("/etc2/config"), &app_data);
        assert_eq!(kind, None, "/etc2 不应被误判为受保护的系统目录");
    }
}
