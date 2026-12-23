//! LianYin UI Widget Library
//!
//! 基于 bevy_feathers 的 ThemeToken 模式构建的主题化 UI 组件库。
//! 提供 28+ 交互控件和完整的设计令牌系统，支持暗色/亮色/浮动三套主题方案。
//!
//! # 架构
//!
//! ## 主题系统
//!
//! - [`theme`] — ThemeToken + UiTheme + 6 种主题组件（Background/Border/Font/Text/Hover/Elevation）
//! - [`tokens`] — LianYin 专用设计令牌常量（`"pm.xxx.yyy"` 前缀），按功能分组
//! - [`palette`] — 基础调色板（暗色系、亮色系、语义色、音质色）
//! - [`dark_theme`] / [`light_theme`] — 两套预设主题
//!
//! ## 基础设施
//!
//! - [`constants`] — 尺寸常量（行高、复选框、开关等）
//! - [`font_styles`] — 可继承字体系统（`InheritableFont` → `Propagate<TextFont>`）
//! - [`rounded_corners`] — 圆角工具（`RoundedCorners` → `BorderRadius`）
//! - [`cursor`] — 鼠标光标自动切换（根据悬停实体设置 `CursorIcon`）
//!
//! ## 控件库
//!
//! - [`controls`] — 28+ 交互控件，包括：
//!   - **表单控件**：Button、Slider、Switch、Checkbox、Radio、TextInput、Select、SelectableTag
//!   - **导航控件**：TabBar、Breadcrumbs、原生菜单
//!   - **容器控件**：Dialog、Collapsible、CardGrid
//!   - **列表控件**：PooledList（虚拟滚动）、Scroll（Chrome 风格惯性/弹性/吸附）
//!   - **反馈控件**：Badge、Spinner、ProgressBar、Tooltip、Toast
//!   - **手势控件**：DragGuard（拖拽/点击区分）
//!
//! # 颜色应用约定
//!
//! | 组件                         | 作用                            |
//! |-----------------------------|---------------------------------|
//! | `ThemeBackgroundColor(token)` | 背景色                          |
//! | `ThemeBorderColor(token)`    | 边框色                          |
//! | `ThemeFontColor(token)`      | **父传子**文字色（需子节点加 `ThemedText`）|
//! | `ThemeTextColor(token)`      | 直接设置自身文字色                  |
//! | `ThemeHoverBackgroundColor`  | 悬停变色（需 `Hovered` 组件）         |
//! | `Elevation`                  | 阴影层级                         |
//!
//! # 使用
//!
//! ```rust,ignore
//! use ui_widget::UiWidgetPlugin;
//! app.add_plugins(UiWidgetPlugin);
//! ```

use bevy::app::{App, Plugin};
use bevy::text::{TextColor, TextFont};

pub mod constants;
pub mod controls;
pub mod cursor;
pub mod dark_theme;
#[cfg(feature = "design-system")]
pub mod design_system;
pub mod focus;
pub mod font_styles;
pub mod handle_or_path;
pub mod icon;
pub mod light_theme;
pub mod palette;
pub mod rounded_corners;
pub mod theme;
pub mod tokens;
pub mod update_demand;

// Re-exports
pub use controls::*;
pub use font_styles::{InheritableFont, UiFontSource, ui_text_font};
pub use theme::*;
pub use update_demand::{UiUpdateDemand, UiUpdateDemandPlugin, UiWake};

/// UI Widget 主插件。
///
/// 注册主题系统、光标系统、所有控件插件。
/// 默认初始化晨光主题（Light），可通过替换 `UiTheme` Resource 切换。
pub struct UiWidgetPlugin;

impl Plugin for UiWidgetPlugin {
    fn build(&self, app: &mut App) {
        // 初始化默认主题（晨光）
        let theme = UiTheme::from_id(ThemeId::default());
        app.insert_resource(theme);

        // 主题系统
        app.add_plugins(theme::ThemePlugin);

        // 光标系统
        app.add_plugins(cursor::CursorPlugin);

        // 字体继承 observer
        app.add_observer(font_styles::on_changed_font);

        // TextColor / TextFont 层级传播
        app.add_plugins(bevy::app::HierarchyPropagatePlugin::<TextColor>::new(
            bevy::app::PostUpdate,
        ));
        app.add_plugins(bevy::app::HierarchyPropagatePlugin::<TextFont>::new(
            bevy::app::PostUpdate,
        ));

        // 所有控件
        app.add_plugins(controls::ControlsPlugin);
    }
}
