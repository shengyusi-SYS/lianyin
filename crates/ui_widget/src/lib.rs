//! 涟音的原生 UI 组件库。
//!
//! - [`design_system`] 提供 BSN 结构与 Flair 样式接线，包括按钮、开关、滑块、浮层和选项组。
//! - [`controls`] 提供编辑、选择、滚动、虚拟列表与对话框等行为。
//! - [`theme`] 和 [`tokens`] 管理亮暗主题。容器用 [`ThemeFontColor`] 向后代传播颜色，
//!   叶子用 [`ThemeTextColor`] 指定独立的颜色。字体通过 [`InheritableFont`] 继承。
//!
//! 应用安装 [`UiWidgetPlugin`] 和 [`design_system::DesignSystemPlugin`] 各一次。
//! 单独使用设计组件的场景工具可以只安装后者。

use bevy::app::{App, Plugin};
use bevy::text::{TextColor, TextFont};

pub mod constants;
pub mod controls;
pub mod cursor;
pub mod dark_theme;
pub mod design_system;
pub mod focus;
pub mod font_styles;
pub mod handle_or_path;
pub mod icon;
pub mod light_theme;
pub mod palette;
pub mod retained;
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
