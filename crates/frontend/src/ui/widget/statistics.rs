//! A statistic keeps the icon mounted while the page updates its text.
use bevy::{prelude::*, text::FontSize};
use bevy_resvg::prelude::UiSvg;
use ui_widget::{ThemeTextColor, tokens};

pub(crate) fn statistic(icon: UiSvg, value: impl Component) -> impl Bundle {
    (
        Node {
            align_items: AlignItems::Center,
            column_gap: px(3.),
            ..default()
        },
        children![
            (
                icon,
                Node {
                    width: px(13.),
                    height: px(13.),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_MUTED)
            ),
            (
                value,
                Text::default(),
                TextFont {
                    font_size: FontSize::Px(12.),
                    ..default()
                },
                ThemeTextColor(tokens::TEXT_MUTED)
            )
        ],
    )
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

/// File details, cache lists, and storage preferences use the same decimal units.
pub(crate) fn format_file_size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let unit = units
        .iter()
        .enumerate()
        .rev()
        .find(|(index, _)| bytes >= 1000u64.pow(*index as u32));
    match unit {
        Some((index, unit)) if index > 0 => format!("{:.1} {unit}", bytes as f64 / 1000_f64.powi(index as i32)),
        _ => format!("{bytes} B"),
    }
}

/// Name the one-bit source clock separately from the playback PCM rate.
pub(crate) fn format_dsd(codec: &str, rate_hz: u32, compact: bool) -> Option<String> {
    if !codec.eq_ignore_ascii_case("dsd") {
        return None;
    }
    let name = match rate_hz {
        2_822_400 => "DSD64",
        5_644_800 => "DSD128",
        _ => "DSD",
    };
    Some(if compact || rate_hz == 0 {
        name.into()
    } else {
        format!("{name} · {} MHz", f64::from(rate_hz) / 1_000_000.)
    })
}
