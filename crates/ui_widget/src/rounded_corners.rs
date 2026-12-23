//! 圆角工具，用于指定哪些角是圆角。
//! 适用于分段按钮、控制组等场景。

use bevy::ui::{BorderRadius, Val};

/// 指定哪些角是圆角。所有圆角使用相同的半径。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub enum RoundedCorners {
    /// 无圆角
    None,
    /// 全部圆角
    #[default]
    All,
    /// 顶部两角
    Top,
    /// 右侧两角
    Right,
    /// 底部两角
    Bottom,
    /// 左侧两角
    Left,
}

impl RoundedCorners {
    /// 转换为 Bevy `BorderRadius`。
    pub fn to_border_radius(&self, radius: f32) -> BorderRadius {
        let r = Val::Px(radius);
        let z = Val::ZERO;
        match self {
            RoundedCorners::None => BorderRadius::all(z),
            RoundedCorners::All => BorderRadius::all(r),
            RoundedCorners::Top => BorderRadius {
                top_left: (r).into(),
                top_right: (r).into(),
                bottom_right: (z).into(),
                bottom_left: (z).into(),
            },
            RoundedCorners::Right => BorderRadius {
                top_left: (z).into(),
                top_right: (r).into(),
                bottom_right: (r).into(),
                bottom_left: (z).into(),
            },
            RoundedCorners::Bottom => BorderRadius {
                top_left: (z).into(),
                top_right: (z).into(),
                bottom_right: (r).into(),
                bottom_left: (r).into(),
            },
            RoundedCorners::Left => BorderRadius {
                top_left: (r).into(),
                top_right: (z).into(),
                bottom_right: (z).into(),
                bottom_left: (r).into(),
            },
        }
    }
}
