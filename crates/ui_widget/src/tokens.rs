//! 涟音 设计令牌定义
//!
//! 所有令牌使用 `"pm.xxx.yyy"` 前缀，避免与 bevy_feathers 内置令牌冲突。
//! 令牌按 UI 组件和功能分组。
//!
//! # 宏说明
//!
//! [`tokens!`] 宏用于批量声明公开的 [`ThemeToken`] 常量，消除重复的类型注解和
//! `ThemeToken::new_static(...)` 调用，同时保留完整的文档注释供 IDE 悬停展示：
//!
//! ```ignore
//! tokens! {
//!     /// 注释
//!     NAME = "pm.xxx.yyy";
//! }
//! // 等价于：
//! /// 注释
//! pub const NAME: ThemeToken = ThemeToken::new_static("pm.xxx.yyy");
//! ```

use crate::theme::ThemeToken;

/// 批量声明 `pub const NAME: ThemeToken` 常量的简写宏。
///
/// 语法：
/// ```ignore
/// tokens! {
///     /// 可选文档注释
///     CONST_NAME = "pm.key.path";
/// }
/// ```
macro_rules! tokens {
    ( $( $(#[$attr:meta])* $name:ident = $key:literal; )+ ) => {
        $(
            $(#[$attr])*
            pub const $name: ThemeToken = ThemeToken::new_static($key);
        )+
    };
}

// ─── 全局背景 ─────────────────────────────────────────────────

tokens! {
    /// 窗口主背景
    WINDOW_BG = "pm.window.bg";
    /// 次级背景
    BG_SECONDARY = "pm.bg.secondary";
    /// Android 状态栏下方顶部 safe area 的专用承托背景
    SYSTEM_BAR_SAFE_AREA_TOP_BG = "pm.system_bar.safe_area_top.bg";
    /// 三级背景
    BG_TERTIARY = "pm.bg.tertiary";
    /// 页面内轻分组背景，区别于弹窗和菜单的独立底色
    SURFACE_SOFT = "pm.surface.soft";
    /// 页面内轻分组悬停背景
    SURFACE_HOVER = "pm.surface.hover";
    /// 卡片背景
    BG_CARD = "pm.bg.card";
    /// 卡片悬停背景
    BG_CARD_HOVER = "pm.bg.card.hover";
    /// 侧边栏背景
    SIDEBAR_BG = "pm.sidebar.bg";
    /// 播放栏背景
    PLAYER_BG = "pm.player.bg";
    /// 透明背景（用于 Text 模式按钮正常状态）
    BG_TRANSPARENT = "pm.bg.transparent";
}

// ─── 全屏播放：独立于页面主题的聆听表面 ────────────────────────────
tokens! {
    /// 全屏播放深绿背景
    LISTEN_BG = "pm.listen.bg";
    /// 全屏播放轻面板和轨道底色
    LISTEN_SURFACE = "pm.listen.surface";
    /// 全屏播放主文本与播放按钮底色
    LISTEN_TEXT = "pm.listen.text";
    /// 全屏播放次文本
    LISTEN_SECONDARY = "pm.listen.secondary";
    /// 全屏播放弱文本
    LISTEN_MUTED = "pm.listen.muted";
    /// 远离当前行的歌词柔化色
    LISTEN_SOFT = "pm.listen.soft";
    /// 最远歌词的弱化色
    LISTEN_SUBTLE = "pm.listen.subtle";
    /// 歌词中性的当前行与邻近行颜色
    LYRICS_TEXT = "pm.listen.lyrics.text";
    LYRICS_SECONDARY = "pm.listen.lyrics.secondary";
    LYRICS_MUTED = "pm.listen.lyrics.muted";
    /// 原型全屏图标按钮的悬停与选中底色
    LISTEN_HOVER = "pm.listen.hover";
    LISTEN_SELECTION = "pm.listen.selection";
    /// 全屏播放边界线
    LISTEN_BORDER = "pm.listen.border";
    /// 全屏播放强调色
    LISTEN_ACCENT = "pm.listen.accent";
}

// ─── 全局文本 ─────────────────────────────────────────────────

tokens! {
    /// 主文本
    TEXT_PRIMARY = "pm.text.primary";
    /// 次文本
    TEXT_SECONDARY = "pm.text.secondary";
    /// 三级文本
    TEXT_TERTIARY = "pm.text.tertiary";
    /// 静默文本（最低对比度）
    TEXT_MUTED = "pm.text.muted";
    /// 静默文本柔化层级（匹配歌词 soft 态）
    TEXT_MUTED_SOFT = "pm.text.muted.soft";
    /// 静默文本弱化层级（匹配歌词 muted 态）
    TEXT_MUTED_SUBTLE = "pm.text.muted.subtle";
    /// 强调色上的文本（保证在 ACCENT 背景上可读）
    TEXT_ON_ACCENT = "pm.text.on_accent";
}

// ─── 强调色 ───────────────────────────────────────────────────

tokens! {
    /// Logo 固定品牌蓝，不随主题变化
    BRAND = "pm.brand";
    /// 主题交互强调色（主色）
    ACCENT = "pm.accent";
    /// 强调色浅底（用于轻量填充、标签背景等）
    ACCENT_DIM = "pm.accent.dim";
    /// 强调色激活态（按下/选中时更深）
    ACCENT_ACTIVE = "pm.accent.active";
    /// 通用边框颜色
    BORDER = "pm.border";
}

// ─── 通用 ─────────────────────────────────────────────────────

tokens! {
    /// 全透明色（Color::NONE），用于条件分支中代替非主题色
    TRANSPARENT = "pm.transparent";
}

// ─── 语义色 ───────────────────────────────────────────────────

tokens! {
    /// 成功色（绿色系）
    COLOR_SUCCESS = "pm.color.success";
    /// 成功色浅底（用于轻量填充）
    COLOR_SUCCESS_DIM = "pm.color.success.dim";
    /// 危险/错误色（红色系）
    COLOR_DANGER = "pm.color.danger";
    /// 普通皮肤的危险动作与错误文案色
    ORDINARY_DANGER = "pm.ordinary.danger";
    /// 危险色浅底（用于轻量填充）
    COLOR_DANGER_DIM = "pm.color.danger.dim";
    /// 信息色（蓝色系）
    COLOR_INFO = "pm.color.info";
    /// 信息色浅底（用于轻量填充）
    COLOR_INFO_DIM = "pm.color.info.dim";
    /// 警告色（橙/黄色系）
    COLOR_WARNING = "pm.color.warning";
    /// 警告色浅底（用于轻量填充）
    COLOR_WARNING_DIM = "pm.color.warning.dim";
}

// ─── 音质色 ───────────────────────────────────────────────────

tokens! {
    /// Hi-Res 音质（金色）
    QUALITY_HI = "pm.quality.hi";
    /// HQ 高品质（蓝色）
    QUALITY_HQ = "pm.quality.hq";
    /// SQ 标准品质（绿色）
    QUALITY_SQ = "pm.quality.sq";
    /// STD 标准（灰色）
    QUALITY_STD = "pm.quality.std";
}

// ─── Button ───────────────────────────────────────────────────
//
// 按钮样式大部分复用全局语义 token（ACCENT、ACCENT_DIM、COLOR_SUCCESS 等）。
// 以下仅定义无法由语义 token 表达的专用 token。

tokens! {
    /// Default Solid 按钮正常背景（透明）
    BUTTON_DEFAULT_BG = "pm.button.default.bg";
    /// Default Solid 按钮正常文字（次级文字色）
    BUTTON_DEFAULT_TEXT = "pm.button.default.text";
    /// 按钮禁用背景（通用）
    BUTTON_DISABLED_BG = "pm.button.disabled.bg";
    /// 按钮禁用文字（通用，低对比度灰）
    BUTTON_DISABLED_TEXT = "pm.button.disabled.text";
    /// 按钮禁用文字（有色背景上的半透明白字）
    BUTTON_DISABLED_TEXT_ON_COLOR = "pm.button.disabled.text_on_color";
    /// Primary Solid 正常背景（跨主题的实色蓝）
    BUTTON_PRIMARY_BG = "pm.button.primary.bg";
    /// 淡色或透明按钮上的强调文字，亮色主题加深以保持对比度。
    BUTTON_ACCENT_TEXT = "pm.button.accent.text";
    /// 淡色或透明按钮上的成功文字。
    BUTTON_SUCCESS_TEXT = "pm.button.success.text";
    /// 淡色或透明按钮上的危险文字。
    BUTTON_DANGER_TEXT = "pm.button.danger.text";
    /// 淡色或透明按钮上的警告文字。
    BUTTON_WARNING_TEXT = "pm.button.warning.text";
    /// 主动作实色背景上的文字（所有主题为白色）。
    BUTTON_PRIMARY_TEXT = "pm.button.primary.text";
    /// 主动作悬停背景。
    BUTTON_PRIMARY_BG_HOVER = "pm.button.primary.bg.hover";
    /// Primary Solid 按下背景（实色蓝加深）
    BUTTON_PRIMARY_BG_PRESSED = "pm.button.primary.bg.pressed";
    /// Primary Solid 禁用背景
    BUTTON_PRIMARY_BG_DISABLED = "pm.button.primary.bg.disabled";
    /// Success Solid 悬停背景
    BUTTON_SUCCESS_BG_HOVER = "pm.button.success.bg.hover";
    /// Success Solid 按下背景
    BUTTON_SUCCESS_BG_PRESSED = "pm.button.success.bg.pressed";
    /// Danger Solid 悬停背景
    BUTTON_DANGER_BG_HOVER = "pm.button.danger.bg.hover";
    /// Danger Solid 按下背景
    BUTTON_DANGER_BG_PRESSED = "pm.button.danger.bg.pressed";
    /// Info Solid 悬停背景
    BUTTON_INFO_BG_HOVER = "pm.button.info.bg.hover";
    /// Info Solid 按下背景
    BUTTON_INFO_BG_PRESSED = "pm.button.info.bg.pressed";
    /// Warning Solid 悬停背景
    BUTTON_WARNING_BG_HOVER = "pm.button.warning.bg.hover";
    /// Warning Solid 按下背景
    BUTTON_WARNING_BG_PRESSED = "pm.button.warning.bg.pressed";
}

// ─── Dialog ───────────────────────────────────────────────────

tokens! {
    /// 对话框遮罩（半透明蒙层）
    DIALOG_OVERLAY = "pm.dialog.overlay";
    /// 对话框面板背景
    DIALOG_BG = "pm.dialog.bg";
    /// 对话框面板边框
    DIALOG_BORDER = "pm.dialog.border";
}

// ─── Breadcrumbs ──────────────────────────────────────────────

tokens! {
    /// 面包屑普通层级文本
    BREADCRUMB_TEXT = "pm.breadcrumb.text";
    /// 面包屑当前激活层级文本
    BREADCRUMB_TEXT_ACTIVE = "pm.breadcrumb.text.active";
    /// 面包屑层级分隔符
    BREADCRUMB_SEPARATOR = "pm.breadcrumb.separator";
}

// ─── Scrollbar ────────────────────────────────────────────────

tokens! {
    /// 滚动条拇指（正常）
    SCROLLBAR_THUMB = "pm.scrollbar.thumb";
    /// 滚动条拇指（悬停）
    SCROLLBAR_THUMB_HOVER = "pm.scrollbar.thumb.hover";
}

// ─── Badge ────────────────────────────────────────────────────

tokens! {
    /// 徽章背景（Default 变体，中性色）
    BADGE_BG_DEFAULT = "pm.badge.bg.default";
    /// 徽章背景（Primary / 品牌色）
    BADGE_BG_PRIMARY = "pm.badge.bg.primary";
    /// 徽章背景（Info 蓝）
    BADGE_BG_INFO = "pm.badge.bg.info";
    /// 徽章背景（Success 绿）
    BADGE_BG_SUCCESS = "pm.badge.bg.success";
    /// 徽章背景（Warning 黄，浅色以保证文字对比度）
    BADGE_BG_WARNING = "pm.badge.bg.warning";
    /// 徽章背景（Danger 红）
    BADGE_BG_DANGER = "pm.badge.bg.danger";
    /// 徽章文字（Default 变体）
    BADGE_TEXT_DEFAULT = "pm.badge.text.default";
    /// 徽章文字（有色背景上的白字）
    BADGE_TEXT_ON_COLOR = "pm.badge.text.on_color";
    /// 徽章文字（Warning 变体，深色以保证对比度）
    BADGE_TEXT_WARNING = "pm.badge.text.warning";
}

// ─── ProgressBar ──────────────────────────────────────────────

tokens! {
    /// 进度条轨道背景（未填充区域）
    PROGRESS_TRACK = "pm.progress.track";
    /// 进度条已填充部分
    PROGRESS_FILL = "pm.progress.fill";
}

// ─── Spinner ──────────────────────────────────────────────────

tokens! {
    /// 加载动画圆环轨道（背景弧）
    SPINNER_TRACK = "pm.spinner.track";
    /// 加载动画圆环前景色
    SPINNER_COLOR = "pm.spinner.color";
}

// ─── Tooltip ──────────────────────────────────────────────────

tokens! {
    /// 工具提示背景
    TOOLTIP_BG = "pm.tooltip.bg";
    /// 工具提示文字
    TOOLTIP_TEXT = "pm.tooltip.text";
}

// ─── Elevation（阴影层级） ────────────────────────────────────

tokens! {
    /// 阴影颜色（由主题定义，暗色主题用黑色、亮色主题用灰色）
    SHADOW_COLOR = "pm.shadow.color";
}

// ─── 区域与输出的局部配色 ───────────────
tokens! {
    /// 卡片与浮层底色。
    ZONE_SURFACE = "pm.zone.surface";
    /// 轻分组与中性悬停。
    ZONE_SOFT = "pm.zone.soft";
    /// 主文本。
    ZONE_TEXT = "pm.zone.text";
    /// 次文本。
    ZONE_SECONDARY = "pm.zone.secondary";
    /// 弱文本。
    ZONE_MUTED = "pm.zone.muted";
    /// 边框与未填充轨道。
    ZONE_BORDER = "pm.zone.border";
    /// 强调色。
    ZONE_ACCENT = "pm.zone.accent";
    /// 强调浅底。
    ZONE_ACCENT_SOFT = "pm.zone.accent_soft";
    /// 成功状态。
    ZONE_SUCCESS = "pm.zone.success";
    /// 警告状态。
    ZONE_WARNING = "pm.zone.warning";
    /// 危险状态。
    ZONE_DANGER = "pm.zone.danger";
}
