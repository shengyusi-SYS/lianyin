//! 控件模块，包含所有交互控件。
//!
//! 每个控件遵循相同的模式：
//! - **构建函数**（如 `slider()`, `switch()`）返回 `impl Bundle`，通过 `overrides` 参数接受额外组件
//! - **主题集成**：通过 `ThemeBackgroundColor`/`ThemeBorderColor`/`ThemeFontColor` 绑定设计令牌
//! - **事件驱动**：状态变化通过 `bevy::ui_widgets::ValueChange<T>` 或自定义 `Event` 通知
//! - **可访问性**：带 `accesskit::Role` 标注和 `TabIndex` 键盘导航支持
//!
//! 所有控件通过 [`ControlsPlugin`] 一次性注册。

use bevy::app::Plugin;

pub mod badge;
pub mod breadcrumbs;
pub mod button;
pub mod card_grid;
pub mod checkbox;
pub mod collapsible;
pub mod dialog;
pub mod drag_guard;
pub(crate) mod pointer_policy;
pub mod pooled_list;
pub mod progress_bar;
pub mod pull_to_refresh;
pub mod radio;
pub mod scroll;
pub mod select;
pub mod selectable_tag;
pub mod slider;
pub(crate) mod slider_input;
pub mod spinner;
pub mod switch;
pub mod tab_bar;
pub mod text_input;
pub mod toast;
pub mod tooltip;

// ── 便捷 re-export ──

pub use badge::*;
pub use breadcrumbs::*;
pub use button::*;
pub use card_grid::*;
pub use checkbox::*;
pub use collapsible::*;
pub use dialog::*;
pub use drag_guard::*;
pub use pointer_policy::PointerPolicy;
pub use pooled_list::*;
pub use progress_bar::*;
pub use pull_to_refresh::*;
pub use radio::*;
pub use scroll::*;
pub use select::*;
pub use selectable_tag::*;
pub use slider::*;
pub use spinner::*;
pub use switch::*;
pub use tab_bar::*;
pub use text_input::*;
pub use toast::*;
pub use tooltip::*;

/// 单行文字的父容器。Bevy 的 overflow 只裁剪后代，把它放在 Text 上
/// 仍会让字形画到相邻按钮上。宽度由所在布局分配，纵向保留字体的自然高度。
pub fn text_clip_node() -> bevy::ui::Node {
    bevy::ui::Node {
        min_width: bevy::ui::Val::ZERO,
        overflow: bevy::ui::Overflow::clip_x(),
        ..Default::default()
    }
}

/// 横排中的文字占用剩余空间，让两端图标、统计和操作保留自然宽度。
pub fn flex_text_clip_node() -> bevy::ui::Node {
    bevy::ui::Node {
        flex_grow: 1.,
        flex_basis: bevy::ui::Val::ZERO,
        align_items: bevy::ui::AlignItems::Center,
        ..text_clip_node()
    }
}

/// 注册所有控件插件。
pub struct ControlsPlugin;

impl Plugin for ControlsPlugin {
    fn build(&self, app: &mut bevy::app::App) {
        crate::update_demand::install(app);
        //分批注册控件插件，避免超出参数限制
        app.add_plugins((
            ButtonPlugin,
            SliderPlugin,
            SwitchPlugin,
            CheckboxPlugin,
            RadioPlugin,
            TabBarPlugin,
            ThemeTextInputPlugin,
            DialogPlugin,
            CollapsiblePlugin,
            BreadcrumbsPlugin,
            ScrollPlugin,
            PooledListPlugin,
        ));
        app.add_plugins((
            ProgressBarPlugin,
            PullToRefreshPlugin,
            SpinnerPlugin,
            TooltipPlugin,
            ToastPlugin,
            SelectPlugin,
            DragGuardPlugin,
        ));
    }
}
