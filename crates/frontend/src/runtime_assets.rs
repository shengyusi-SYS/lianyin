//! 前端运行时资源定位层。
//!
//! 统一回答"资源根在哪"与"怎么读一个相对路径文件"，
//! 隔离 `i18n`、`AssetPlugin`、桌面封装 对具体路径的直接依赖。
//!
//! 设计要点：
//! - 桌面：`desktop_asset_root()` 以 exe 旁 `assets/` 为准；debug 下随包资源缺失时回退到
//!   当前工作树 `crates/frontend/assets/`（`OnceLock` 缓存，首次命中只打一次 warn）。
//! - Android：不暴露 `desktop_asset_root`；`read_*` 走 `AndroidAssetManager`。
//! - Embedded fallback：仅 `en/common.ftl`，通过 `embedded_en_common()` 暴露为 `Option`，
//!   `LIANYIN_FORCE_EMBEDDED_FAIL`（debug-only）可强制返回 `None`，便于验证最终硬编码路径。
//! - 启动校验：`validate_startup_assets()` 对 `asset_manifest` 定义的必需集做检查。

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use bevy::prelude::Resource;
use lianyin_asset_manifest as asset_manifest;
use tracing::warn;

/// 启动期必需集校验失败时由 lib.rs 同步插入；UiPlugin 据此进入最小错误态。
#[derive(Resource, Debug, Clone)]
pub struct FatalAssetError {
    pub reason: String,
    pub missing: Vec<String>,
}

/// UiPlugin 短路标记。与 [`FatalAssetError`] 成对插入，便于 `contains_resource` 判断。
#[derive(Resource, Debug, Clone, Default)]
pub struct FatalAssetShortCircuit;

#[cfg(debug_assertions)]
fn should_force_embedded_fail() -> bool {
    std::env::var("LIANYIN_FORCE_EMBEDDED_FAIL").is_ok()
}

#[cfg(not(debug_assertions))]
fn should_force_embedded_fail() -> bool {
    false
}

/// 嵌入的英文 `common.ftl`。返回 `None` 表示被 `LIANYIN_FORCE_EMBEDDED_FAIL`
/// 旁路（仅 debug 生效；release 恒为 `Some`）。
pub fn embedded_en_common() -> Option<&'static str> {
    const EMBEDDED: &str = include_str!("../assets/locales/en/common.ftl");
    if should_force_embedded_fail() {
        None
    } else {
        Some(EMBEDDED)
    }
}

/// 桌面 AssetPlugin.file_path 的来源；Android 编译期不可见。
#[cfg(not(target_os = "android"))]
pub fn desktop_asset_root() -> &'static Path {
    static CACHE: OnceLock<PathBuf> = OnceLock::new();
    CACHE.get_or_init(resolve_desktop_asset_root).as_path()
}

#[cfg(not(target_os = "android"))]
fn resolve_desktop_asset_root() -> PathBuf {
    #[cfg(all(debug_assertions, not(target_os = "ios")))]
    let debug_source = lianyin_share::development_workspace_root().map(|root| root.join("crates/frontend/assets"));
    #[cfg(not(all(debug_assertions, not(target_os = "ios"))))]
    let debug_source: Option<PathBuf> = None;

    let exe = std::env::current_exe().ok();
    let resolved = resolve_desktop_asset_root_from(exe.as_deref(), debug_source.as_deref())
        .unwrap_or_else(|_| PathBuf::from("assets"));

    #[cfg(debug_assertions)]
    if debug_source.as_deref() == Some(resolved.as_path()) {
        warn!(
            target: "runtime_assets",
            path = %resolved.display(),
            "runtime_assets source-tree fallback hit (debug build only)"
        );
    }

    resolved
}

#[cfg(not(target_os = "android"))]
fn resolve_desktop_asset_root_from(exe: Option<&Path>, debug_source: Option<&Path>) -> Result<PathBuf, &'static str> {
    if let Some(exe) = exe
        && let Some(executable_dir) = exe.parent()
    {
        if executable_dir.file_name().is_some_and(|name| name == "MacOS")
            && let Some(contents) = executable_dir.parent()
            && contents.file_name().is_some_and(|name| name == "Contents")
            && contents
                .parent()
                .and_then(Path::extension)
                .is_some_and(|extension| extension == "app")
        {
            return Ok(contents.join("Resources/assets"));
        }

        let adjacent = executable_dir.join("assets");
        if adjacent.is_dir() || debug_source.is_none() {
            return Ok(adjacent);
        }
    }

    debug_source
        .map(Path::to_path_buf)
        .ok_or("desktop executable and debug asset source are unavailable")
}

/// 跨平台读文本文件。`rel` 形如 `"locales/en/common.ftl"`。
pub fn read_text(rel: &str) -> Option<String> {
    #[cfg(not(target_os = "android"))]
    {
        std::fs::read_to_string(desktop_asset_root().join(rel)).ok()
    }
    #[cfg(target_os = "android")]
    {
        let bytes = read_bytes_android(rel)?;
        String::from_utf8(bytes).ok()
    }
}

/// 跨平台读二进制文件。
pub fn read_bytes(rel: &str) -> Option<Vec<u8>> {
    #[cfg(not(target_os = "android"))]
    {
        std::fs::read(desktop_asset_root().join(rel)).ok()
    }
    #[cfg(target_os = "android")]
    {
        read_bytes_android(rel)
    }
}

/// 跨平台存在性判断。
pub fn exists(rel: &str) -> bool {
    #[cfg(not(target_os = "android"))]
    {
        desktop_asset_root().join(rel).is_file()
    }
    #[cfg(target_os = "android")]
    {
        read_bytes_android(rel).is_some()
    }
}

#[cfg(target_os = "android")]
fn read_bytes_android(rel: &str) -> Option<Vec<u8>> {
    use std::ffi::CString;
    use std::io::Read;
    let app = bevy::android::ANDROID_APP.get()?;
    let asset_manager = app.asset_manager();
    let c = CString::new(rel).ok()?;
    let mut asset = asset_manager.open(&c)?;
    let mut buf = Vec::new();
    asset.read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// 启动期必需集校验。失败时产生 `FatalAssetError`，由 lib.rs 同步插入 Resource。
pub fn validate_startup_assets() -> Result<(), FatalAssetError> {
    #[cfg(not(target_os = "android"))]
    let missing = asset_manifest::validate(desktop_asset_root());

    #[cfg(target_os = "android")]
    let missing = {
        let mut m = Vec::new();
        for file in asset_manifest::ftl_files() {
            let rel = format!("locales/{}/{}", asset_manifest::FALLBACK_LOCALE, file);
            if !exists(&rel) {
                m.push(rel);
            }
        }
        for icon in asset_manifest::critical_icons() {
            if !exists(icon) {
                m.push(icon.to_owned());
            }
        }
        m
    };

    if missing.is_empty() {
        Ok(())
    } else {
        Err(FatalAssetError {
            reason: "critical assets missing".into(),
            missing,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn runtime_assets_macos_bundle_uses_contents_resources() {
        let bundled_exe = Path::new("/Applications/涟音LianYin.app/Contents/MacOS/lianyin");
        let bundled = resolve_desktop_asset_root_from(Some(bundled_exe), None)
            .expect("macOS bundle executable must resolve assets");
        assert_eq!(
            bundled,
            PathBuf::from("/Applications/涟音LianYin.app/Contents/Resources/assets")
        );
        assert_ne!(
            bundled,
            PathBuf::from("/Applications/涟音LianYin.app/Contents/MacOS/assets")
        );

        let ordinary_exe = Path::new("/opt/lianyin/lianyin");
        assert_eq!(
            resolve_desktop_asset_root_from(Some(ordinary_exe), None).unwrap(),
            PathBuf::from("/opt/lianyin/assets")
        );

        let debug_source = Path::new("/workspace/crates/frontend/assets");
        assert_eq!(
            resolve_desktop_asset_root_from(None, Some(debug_source)).unwrap(),
            debug_source
        );

        let tmp = tempfile::tempdir().expect("create runtime asset resolver fixture");
        let executable_dir = tmp.path().join("bin");
        std::fs::create_dir_all(&executable_dir).expect("create executable directory");
        let executable = executable_dir.join("lianyin");
        std::fs::write(&executable, b"fake executable").expect("write executable fixture");
        let existing_debug_source = tmp.path().join("debug-assets");
        std::fs::create_dir(&existing_debug_source).expect("create debug source fixture");
        assert!(executable.is_file());
        assert!(!executable_dir.join("assets").exists());
        assert!(existing_debug_source.is_dir());
        assert_eq!(
            resolve_desktop_asset_root_from(Some(&executable), Some(&existing_debug_source)).unwrap(),
            existing_debug_source.clone()
        );

        let adjacent_assets = executable_dir.join("assets");
        std::fs::create_dir(&adjacent_assets).expect("create executable-adjacent assets fixture");
        assert!(adjacent_assets.is_dir());
        assert!(existing_debug_source.is_dir());
        assert_eq!(
            resolve_desktop_asset_root_from(Some(&executable), Some(&existing_debug_source)).unwrap(),
            adjacent_assets
        );
    }

    #[test]
    fn read_text_reads_en_common() {
        let s = read_text("locales/en/common.ftl").expect("workspace assets must be present");
        assert!(!s.is_empty());
    }

    #[test]
    fn exists_negative() {
        assert!(!exists("__no_such_file__.ftl"));
    }

    #[test]
    fn embedded_en_common_is_some_by_default() {
        assert!(embedded_en_common().is_some());
    }

    #[test]
    fn validate_ok_in_workspace() {
        validate_startup_assets().expect("workspace assets must be complete");
    }
}
