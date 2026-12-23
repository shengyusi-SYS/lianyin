//! 常量定义：尺寸常量。

/// 尺寸常量
pub mod size {
    use bevy::ui::Val;

    /// 按钮/滑块等通用行高
    pub const ROW_HEIGHT: Val = Val::Px(32.0);

    /// 复选框尺寸
    pub const CHECKBOX_SIZE: Val = Val::Px(18.0);

    /// 单选框尺寸
    pub const RADIO_SIZE: Val = Val::Px(18.0);

    /// 开关宽度
    pub const TOGGLE_WIDTH: Val = Val::Px(32.0);

    /// 开关高度
    pub const TOGGLE_HEIGHT: Val = Val::Px(18.5);
}
