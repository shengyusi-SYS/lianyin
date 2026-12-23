//! 资源清单：frontend 启动校验与 Bun 封装校验的共同事实来源。
//!
//! 纯 `std::fs` + 常量，不引 bevy，清单是 Rust 运行时与 Bun 封装共同的输入。
//! 任何新增 locale / FTL / 关键图标必须经这里传递到两侧。

use std::borrow::Cow;
use std::path::Path;

/// UI 展示的 fallback locale；也是启动期必需集校验的 locale。
pub const FALLBACK_LOCALE: &str = include_str!("fallback-locale.txt");

/// Bundled CJK face required by the iOS renderer; system fonts vary by device.
pub const IOS_UI_FONT: &str = "fonts/NotoSansCJKsc-Regular.otf";

/// 受支持的 locale code 列表（与 UI 展示名解耦；展示名在 frontend/i18n.rs）。
pub const LOCALES: &[&str] = &["zh-CN", "en"];

/// FTL 文件列表（每个 locale 目录下均应存在）。
pub fn ftl_files() -> impl Iterator<Item = &'static str> {
    include_str!("required-ftl.txt").lines()
}

/// 关键图标：首屏导航 + 播放条 + 全局交互必需。
///
/// 选择标准：
/// - 首屏必渲染：对应 router_setup.rs 前若干条导航路由的 layout 图标
/// - 播放条必渲染：control_bar widget 固定使用
/// - 全局交互：nav bar / popup / dropdown 通用
pub fn critical_icons() -> impl Iterator<Item = &'static str> {
    include_str!("required-icons.txt").lines()
}

/// Critical desktop paths, shared by runtime validation and the packaging stage summary.
pub fn desktop_required_paths() -> impl Iterator<Item = Cow<'static, str>> {
    ftl_files()
        .map(|file| Cow::Owned(format!("locales/{FALLBACK_LOCALE}/{file}")))
        .chain(critical_icons().map(Cow::Borrowed))
}

/// 对 assets 根做必需集静态校验，返回缺失路径列表（相对根）。
///
/// 被 frontend `runtime_assets` 桌面分支与 Bun 封装共用，保证两端清单一致。
pub fn validate(root: &Path) -> Vec<String> {
    let mut missing = Vec::new();
    #[cfg(target_os = "ios")]
    if !root.join(IOS_UI_FONT).is_file() {
        missing.push(IOS_UI_FONT.to_string());
    }
    missing.extend(
        desktop_required_paths()
            .filter(|path| !root.join(path.as_ref()).is_file())
            .map(Cow::into_owned),
    );
    missing
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn workspace_frontend_assets() -> PathBuf {
        lianyin_project_paths::workspace_root()
            .expect("asset tests run in the source workspace")
            .join("crates/frontend/assets")
    }

    #[test]
    fn workspace_assets_are_complete() {
        let missing = validate(&workspace_frontend_assets());
        assert!(missing.is_empty(), "workspace assets missing: {missing:?}");
    }

    #[test]
    fn nonexistent_root_reports_missing() {
        let missing = validate(Path::new("/__lianyin_nonexistent_root__"));
        assert!(!missing.is_empty());
        assert!(missing.iter().any(|m| m == "locales/en/common.ftl"));
    }
}
