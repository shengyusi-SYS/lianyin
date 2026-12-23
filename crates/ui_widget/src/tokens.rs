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

// ─── Slider ───────────────────────────────────────────────────

tokens! {
    /// 滑块轨道背景（未填充区域）
    SLIDER_TRACK = "pm.slider.track";
    /// 滑块已填充部分（当前值左侧）
    SLIDER_FILL = "pm.slider.fill";
    /// 滑块已填充（禁用状态）
    SLIDER_FILL_DISABLED = "pm.slider.fill.disabled";
    /// 滑块拇指（拖动手柄）
    SLIDER_THUMB = "pm.slider.thumb";
    /// 滑块拇指（悬停状态）
    SLIDER_THUMB_HOVER = "pm.slider.thumb.hover";
    /// 滑块标签文本
    SLIDER_TEXT = "pm.slider.text";
    /// 滑块标签文本（禁用状态）
    SLIDER_TEXT_DISABLED = "pm.slider.text.disabled";
}

// ─── Toggle Switch ────────────────────────────────────────────

tokens! {
    /// 开关轨道背景（关闭状态）
    SWITCH_BG = "pm.switch.bg";
    /// 开关轨道背景（打开状态）
    SWITCH_BG_CHECKED = "pm.switch.bg.checked";
    /// 开关轨道背景（禁用关闭）
    SWITCH_BG_DISABLED = "pm.switch.bg.disabled";
    /// 开关轨道背景（禁用打开）
    SWITCH_BG_CHECKED_DISABLED = "pm.switch.bg.checked.disabled";
    /// 开关轨道边框（正常）
    SWITCH_BORDER = "pm.switch.border";
    /// 开关轨道边框（悬停）
    SWITCH_BORDER_HOVER = "pm.switch.border.hover";
    /// 开关轨道边框（禁用）
    SWITCH_BORDER_DISABLED = "pm.switch.border.disabled";
    /// 开关滑块（圆形按钮）
    SWITCH_SLIDE = "pm.switch.slide";
    /// 开关滑块（禁用状态）
    SWITCH_SLIDE_DISABLED = "pm.switch.slide.disabled";
}

// ─── Tab Bar ──────────────────────────────────────────────────

tokens! {
    /// Tab 默认背景（未选中）
    TAB_BG = "pm.tab.bg";
    /// Tab 选中背景
    TAB_BG_ACTIVE = "pm.tab.bg.active";
    /// Tab 悬停背景
    TAB_BG_HOVER = "pm.tab.bg.hover";
    /// Tab 默认文本（未选中）
    TAB_TEXT = "pm.tab.text";
    /// Tab 选中文本
    TAB_TEXT_ACTIVE = "pm.tab.text.active";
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

// ─── Checkbox ─────────────────────────────────────────────────

tokens! {
    /// 复选框背景（未选中）
    CHECKBOX_BG = "pm.checkbox.bg";
    /// 复选框背景（选中）
    CHECKBOX_BG_CHECKED = "pm.checkbox.bg.checked";
    /// 复选框背景（禁用未选中）
    CHECKBOX_BG_DISABLED = "pm.checkbox.bg.disabled";
    /// 复选框背景（禁用已选中）
    CHECKBOX_BG_CHECKED_DISABLED = "pm.checkbox.bg.checked.disabled";
    /// 复选框边框（正常）
    CHECKBOX_BORDER = "pm.checkbox.border";
    /// 复选框边框（悬停）
    CHECKBOX_BORDER_HOVER = "pm.checkbox.border.hover";
    /// 复选框边框（禁用）
    CHECKBOX_BORDER_DISABLED = "pm.checkbox.border.disabled";
    /// 复选框勾选标记
    CHECKBOX_MARK = "pm.checkbox.mark";
    /// 复选框勾选标记（禁用）
    CHECKBOX_MARK_DISABLED = "pm.checkbox.mark.disabled";
    /// 复选框标签文本
    CHECKBOX_TEXT = "pm.checkbox.text";
    /// 复选框标签文本（禁用）
    CHECKBOX_TEXT_DISABLED = "pm.checkbox.text.disabled";
}

// ─── Radio ────────────────────────────────────────────────────

tokens! {
    /// 单选框圆圈边框（正常）
    RADIO_BORDER = "pm.radio.border";
    /// 单选框圆圈边框（悬停）
    RADIO_BORDER_HOVER = "pm.radio.border.hover";
    /// 单选框圆圈边框（禁用）
    RADIO_BORDER_DISABLED = "pm.radio.border.disabled";
    /// 单选框选中圆点标记
    RADIO_MARK = "pm.radio.mark";
    /// 单选框选中圆点标记（禁用）
    RADIO_MARK_DISABLED = "pm.radio.mark.disabled";
    /// 单选框标签文本
    RADIO_TEXT = "pm.radio.text";
    /// 单选框标签文本（禁用）
    RADIO_TEXT_DISABLED = "pm.radio.text.disabled";
}

// ─── TextInput ────────────────────────────────────────────────

tokens! {
    /// 输入框背景
    INPUT_BG = "pm.input.bg";
    /// 输入框边框（正常）
    INPUT_BORDER = "pm.input.border";
    /// 输入框边框（聚焦）
    INPUT_BORDER_FOCUS = "pm.input.border.focus";
    /// 输入框文字
    INPUT_TEXT = "pm.input.text";
    /// 输入框占位符文字
    INPUT_PLACEHOLDER = "pm.input.placeholder";
    /// 输入框光标颜色
    INPUT_CURSOR = "pm.input.cursor";
}

// ─── Collapsible ──────────────────────────────────────────────

tokens! {
    /// 折叠面板标题文本
    COLLAPSIBLE_TITLE = "pm.collapsible.title";
    /// 折叠面板展开/收起图标
    COLLAPSIBLE_ICON = "pm.collapsible.icon";
    /// 折叠面板条目数量标签
    COLLAPSIBLE_COUNT = "pm.collapsible.count";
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

// ─── Toast ────────────────────────────────────────────────────

tokens! {
    /// 通知浮层背景
    TOAST_SURFACE = "pm.toast.surface";
    /// 通知状态图标底座
    TOAST_ICON_SURFACE = "pm.toast.icon.surface";
    /// 通知浮层边框
    TOAST_BORDER = "pm.toast.border";
    /// 通知浮层正文
    TOAST_FOREGROUND = "pm.toast.foreground";
    /// 消息提示背景（Info 蓝）
    TOAST_BG_INFO = "pm.toast.bg.info";
    /// 消息提示背景（Success 绿）
    TOAST_BG_SUCCESS = "pm.toast.bg.success";
    /// 消息提示背景（Warning 黄）
    TOAST_BG_WARNING = "pm.toast.bg.warning";
    /// 消息提示背景（Danger 红）
    TOAST_BG_DANGER = "pm.toast.bg.danger";
    /// 消息提示文字（有色背景上的白字）
    TOAST_TEXT = "pm.toast.text";
    /// 消息提示文字（Warning 变体，深色以保证对比度）
    TOAST_TEXT_WARNING = "pm.toast.text.warning";
}

// ─── Select ───────────────────────────────────────────────────

tokens! {
    /// 选择框背景
    SELECT_BG = "pm.select.bg";
    /// 选择框边框（正常）
    SELECT_BORDER = "pm.select.border";
    /// 选择框边框（悬停）
    SELECT_BORDER_HOVER = "pm.select.border.hover";
    /// 选择框边框（禁用）
    SELECT_BORDER_DISABLED = "pm.select.border.disabled";
    /// 选择框已选文字
    SELECT_TEXT = "pm.select.text";
    /// 选择框占位符文字
    SELECT_PLACEHOLDER = "pm.select.placeholder";
    /// 选择框下拉箭头图标
    SELECT_ARROW = "pm.select.arrow";
    /// 下拉列表面板背景
    SELECT_DROPDOWN_BG = "pm.select.dropdown.bg";
    /// 下拉列表面板边框
    SELECT_DROPDOWN_BORDER = "pm.select.dropdown.border";
    /// 下拉列表条目文字（默认）
    SELECT_ITEM_TEXT = "pm.select.item.text";
    /// 下拉列表条目文字（选中/悬停）
    SELECT_ITEM_TEXT_ACTIVE = "pm.select.item.text.active";
    /// 下拉列表条目背景（选中/悬停）
    SELECT_ITEM_BG_ACTIVE = "pm.select.item.bg.active";
}

// ─── Elevation（阴影层级） ────────────────────────────────────

tokens! {
    /// 阴影颜色（由主题定义，暗色主题用黑色、亮色主题用灰色）
    SHADOW_COLOR = "pm.shadow.color";
}

// ─── Zone、输出与元数据待办：显式使用的局部表面 ───────────────
tokens! {
    /// 页面背景。
    ZONE_BG = "pm.zone.bg";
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
    /// 强调色悬停与按下。
    ZONE_ACCENT_HOVER = "pm.zone.accent_hover";
    /// 强调浅底。
    ZONE_ACCENT_SOFT = "pm.zone.accent_soft";
    /// 成功状态。
    ZONE_SUCCESS = "pm.zone.success";
    /// 警告状态。
    ZONE_WARNING = "pm.zone.warning";
    /// 警告浅底。
    ZONE_WARNING_BG = "pm.zone.warning_bg";
    /// 危险状态。
    ZONE_DANGER = "pm.zone.danger";
    /// 强调实色上的文字。
    ZONE_ON_ACCENT = "pm.zone.on_accent";
    /// 浮层遮罩。
    ZONE_OVERLAY = "pm.zone.overlay";
    /// 禁用控件的强调填充。
    ZONE_ACCENT_DISABLED = "pm.zone.accent.disabled";
    /// 禁用控件的文字与边框。
    ZONE_DISABLED_TEXT = "pm.zone.disabled.text";
    /// 禁用实色按钮上的文字。
    ZONE_DISABLED_ON_ACCENT = "pm.zone.disabled.on_accent";
}

/// 控件局部配色；由支持的按钮、滑块、复选框、开关及 Tab 栏读取，不跨控件传播。
///
/// 创建时放在控件根；运行时用 `Default` / `Zone` 替换值切换配色，勿移除组件。
/// 业务状态与交互仍由原控件持有。Zone 用于区域、输出与元数据待办表面。
#[derive(bevy::prelude::Component, Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlPalette {
    #[default]
    Default,
    Zone,
}

impl ControlPalette {
    pub(crate) fn map(self, token: ThemeToken) -> ThemeToken {
        if self == Self::Default {
            return token;
        }
        // Preserve the existing state selection; only substitute palette roles.
        let mappings = [
            (TEXT_PRIMARY, ZONE_TEXT),
            (TEXT_SECONDARY, ZONE_SECONDARY),
            (BUTTON_DEFAULT_TEXT, ZONE_SECONDARY),
            (BUTTON_DEFAULT_BG, ZONE_SURFACE),
            (BG_TERTIARY, ZONE_SOFT),
            (SURFACE_SOFT, ZONE_SOFT),
            (SURFACE_HOVER, ZONE_SOFT),
            (BORDER, ZONE_BORDER),
            (ACCENT, ZONE_ACCENT),
            (ACCENT_DIM, ZONE_ACCENT_SOFT),
            (ACCENT_ACTIVE, ZONE_ACCENT_SOFT),
            (BUTTON_ACCENT_TEXT, ZONE_ACCENT),
            (BUTTON_PRIMARY_BG, ZONE_ACCENT),
            (BUTTON_PRIMARY_BG_HOVER, ZONE_ACCENT_HOVER),
            (BUTTON_PRIMARY_BG_PRESSED, ZONE_ACCENT_HOVER),
            (BUTTON_PRIMARY_TEXT, ZONE_ON_ACCENT),
            (TEXT_ON_ACCENT, ZONE_ON_ACCENT),
            (BUTTON_PRIMARY_BG_DISABLED, ZONE_ACCENT_DISABLED),
            (BUTTON_DISABLED_BG, ZONE_SOFT),
            (BUTTON_DISABLED_TEXT, ZONE_DISABLED_TEXT),
            (BUTTON_DISABLED_TEXT_ON_COLOR, ZONE_DISABLED_ON_ACCENT),
            (BUTTON_DANGER_TEXT, ZONE_DANGER),
            (COLOR_DANGER, ZONE_DANGER),
            (COLOR_DANGER_DIM, ZONE_SOFT),
            (BUTTON_DANGER_BG_HOVER, ZONE_DANGER),
            (BUTTON_DANGER_BG_PRESSED, ZONE_DANGER),
            (BUTTON_SUCCESS_TEXT, ZONE_SUCCESS),
            (COLOR_SUCCESS, ZONE_SUCCESS),
            (COLOR_SUCCESS_DIM, ZONE_SOFT),
            (BUTTON_SUCCESS_BG_HOVER, ZONE_SUCCESS),
            (BUTTON_SUCCESS_BG_PRESSED, ZONE_SUCCESS),
            (COLOR_INFO, ZONE_ACCENT),
            (COLOR_INFO_DIM, ZONE_ACCENT_SOFT),
            (BUTTON_INFO_BG_HOVER, ZONE_ACCENT_HOVER),
            (BUTTON_INFO_BG_PRESSED, ZONE_ACCENT_HOVER),
            (BUTTON_WARNING_TEXT, ZONE_WARNING),
            (COLOR_WARNING, ZONE_WARNING),
            (COLOR_WARNING_DIM, ZONE_WARNING_BG),
            (BUTTON_WARNING_BG_HOVER, ZONE_WARNING),
            (BUTTON_WARNING_BG_PRESSED, ZONE_WARNING),
            (TAB_BG, BG_TRANSPARENT),
            (TAB_BG_ACTIVE, ZONE_SOFT),
            (TAB_BG_HOVER, ZONE_SOFT),
            (TAB_TEXT, ZONE_SECONDARY),
            (TAB_TEXT_ACTIVE, ZONE_TEXT),
            (SLIDER_TRACK, ZONE_BORDER),
            (SLIDER_FILL, ZONE_ACCENT),
            (SLIDER_FILL_DISABLED, ZONE_ACCENT_DISABLED),
            (SLIDER_THUMB, ZONE_ACCENT),
            (SLIDER_THUMB_HOVER, ZONE_ACCENT),
            (CHECKBOX_BG, ZONE_SURFACE),
            (CHECKBOX_BG_CHECKED, ZONE_ACCENT),
            (CHECKBOX_BG_DISABLED, ZONE_SOFT),
            (CHECKBOX_BG_CHECKED_DISABLED, ZONE_ACCENT_DISABLED),
            (CHECKBOX_BORDER, ZONE_BORDER),
            (CHECKBOX_BORDER_HOVER, ZONE_ACCENT),
            (CHECKBOX_BORDER_DISABLED, ZONE_DISABLED_TEXT),
            (CHECKBOX_MARK, ZONE_ON_ACCENT),
            (CHECKBOX_MARK_DISABLED, ZONE_DISABLED_ON_ACCENT),
            (CHECKBOX_TEXT, ZONE_TEXT),
            (CHECKBOX_TEXT_DISABLED, ZONE_DISABLED_TEXT),
        ];
        mappings
            .into_iter()
            .find_map(|(from, to)| (token == from).then_some(to))
            .unwrap_or(token)
    }
}
