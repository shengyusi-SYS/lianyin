//! 统计信息显示组件
//!
//! 对应原型 `Statistics.tsx`。
//! 支持链式调用构建统计显示：图标 + 数字/文本，多项之间用 · 分隔。
//!
//! 用法:
//! ```ignore
//! Statistics::new(&icons)
//!     .music(30)
//!     .folder(2)
//!     .build()
//! ```

use bevy::{prelude::*, text::FontSize};
use bevy_resvg::prelude::UiSvg;
use ui_widget::{ThemeTextColor, tokens};

use crate::plugin::svg_icon::SvgIconsArc;

/// 单个统计项：图标 + 值
struct StatItem {
    icon: UiSvg,
    value: String,
}

/// 统计信息构建器
pub struct Statistics {
    items: Vec<StatItem>,
    icons: SvgIconsArc,
}

impl Statistics {
    pub fn new(icons: &SvgIconsArc) -> Self {
        Statistics {
            items: Vec::new(),
            icons: icons.clone(),
        }
    }

    /// 歌曲数 (music icon)
    pub fn music(mut self, count: usize) -> Self {
        self.items.push(StatItem {
            icon: self.icons.music(),
            value: count.to_string(),
        });
        self
    }

    /// 专辑数 (disc icon)
    pub fn album(mut self, count: usize) -> Self {
        self.items.push(StatItem {
            icon: self.icons.disc_3(),
            value: count.to_string(),
        });
        self
    }

    /// 艺术家数 (users icon)
    pub fn artist(mut self, count: usize) -> Self {
        self.items.push(StatItem {
            icon: self.icons.users(),
            value: count.to_string(),
        });
        self
    }

    /// 音乐库数 (library icon)
    pub fn library(mut self, count: usize) -> Self {
        self.items.push(StatItem {
            icon: self.icons.library_big(),
            value: count.to_string(),
        });
        self
    }

    /// 设备数 (speaker icon)
    pub fn device(mut self, count: usize) -> Self {
        self.items.push(StatItem {
            icon: self.icons.speaker(),
            value: count.to_string(),
        });
        self
    }

    /// 文件夹数 (folder icon)
    pub fn folder(mut self, count: usize) -> Self {
        self.items.push(StatItem {
            icon: self.icons.folder_open(),
            value: count.to_string(),
        });
        self
    }

    /// 时长 (clock icon)
    pub fn duration_ms(mut self, ms: u64) -> Self {
        if ms == 0 {
            return self;
        }
        self.items.push(StatItem {
            icon: self.icons.clock(),
            value: format_duration(ms),
        });
        self
    }

    /// 歌单数 (heart icon)
    pub fn musiclist(mut self, count: usize) -> Self {
        self.items.push(StatItem {
            icon: self.icons.heart(),
            value: count.to_string(),
        });
        self
    }

    /// 播放列表数 (list-music icon)
    pub fn playlist(mut self, count: usize) -> Self {
        self.items.push(StatItem {
            icon: self.icons.list_music(),
            value: count.to_string(),
        });
        self
    }

    /// 构建统计显示 Bundle
    ///
    /// 生成 inline-flex 行：icon value · icon value · ...
    /// - 数值文字使用 `tokens::TEXT_TERTIARY`
    /// - 分隔圆点使用 `tokens::TEXT_MUTED`
    /// - 图标使用 `tokens::TEXT_MUTED`
    pub fn build(self) -> impl Bundle {
        let items = self.items;

        (
            Name::new("statistics"),
            Node {
                align_items: AlignItems::Center,
                flex_wrap: FlexWrap::Wrap,
                ..default()
            },
            ThemeTextColor(tokens::TEXT_TERTIARY),
            Children::spawn(SpawnWith(move |spawner: &mut ChildSpawner| {
                let icon_node = Node {
                    width: Val::Px(13.0),
                    height: Val::Px(13.0),
                    ..Default::default()
                };
                for (i, item) in items.into_iter().enumerate() {
                    if i > 0 {
                        // 分隔符 · (muted color, 12px 与原型 text-xs 一致)
                        spawner.spawn((
                            Text::new("·"),
                            TextFont {
                                font_size: FontSize::Px(12.0),
                                ..Default::default()
                            },
                            ThemeTextColor(tokens::TEXT_MUTED),
                            Node {
                                margin: UiRect::horizontal(Val::Px(6.0)),
                                ..Default::default()
                            },
                        ));
                    }
                    // icon + value 行
                    spawner.spawn((
                        Node {
                            display: Display::Flex,
                            flex_direction: FlexDirection::Row,
                            align_items: AlignItems::Center,
                            column_gap: Val::Px(3.0),
                            ..Default::default()
                        },
                        children![
                            // icon (13x13)
                            (item.icon, icon_node.clone(), ThemeTextColor(tokens::TEXT_MUTED),),
                            // value text
                            (
                                Text::new(item.value),
                                TextFont {
                                    font_size: FontSize::Px(12.0),
                                    ..Default::default()
                                },
                                ThemeTextColor(tokens::TEXT_TERTIARY),
                            ),
                        ],
                    ));
                }
            })),
        )
    }
}

/// 格式化毫秒为可读时长
pub(crate) fn format_duration(ms: u64) -> String {
    let total_seconds = ms / 1000;
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    if hours > 0 {
        format!("{}h{}m", hours, minutes)
    } else {
        format!("{}m", minutes)
    }
}
