//! 晨光主题 (Light Flat)

use bevy::color::{Alpha, Luminance};
use bevy::platform::collections::HashMap;

use crate::{palette, theme::ThemeProps, tokens};

/// 将 CSS/Web 端 alpha 转换为 Bevy 线性混合等效 alpha（适用于亮色背景）。
///
/// 亮色背景下线性混合使半透明色效果偏弱约 1.4 倍，
/// 需要适当提高 alpha 以匹配 Web 端视觉效果。
fn light_alpha(web_alpha: f32) -> f32 {
    (web_alpha * 1.4).min(1.0)
}

/// 创建晨光主题的 ThemeProps。
pub fn create_light_theme() -> ThemeProps {
    ThemeProps {
        color: HashMap::from([
            // ── Zone 局部配色（原型 CSS） ──
            (tokens::ZONE_BG, bevy::color::Color::srgba_u8(247, 248, 247, 255)),
            (tokens::ZONE_SURFACE, bevy::color::Color::srgba_u8(253, 254, 253, 255)),
            (tokens::ZONE_SOFT, bevy::color::Color::srgba_u8(241, 244, 243, 255)),
            (tokens::ZONE_TEXT, bevy::color::Color::srgba_u8(34, 44, 49, 255)),
            (tokens::ZONE_SECONDARY, bevy::color::Color::srgba_u8(86, 100, 107, 255)),
            (tokens::ZONE_MUTED, bevy::color::Color::srgba_u8(96, 112, 120, 255)),
            (tokens::ZONE_BORDER, bevy::color::Color::srgba_u8(220, 227, 227, 255)),
            (tokens::ZONE_ACCENT, bevy::color::Color::srgba_u8(0, 116, 183, 255)),
            (
                tokens::ZONE_ACCENT_HOVER,
                bevy::color::Color::srgba_u8(0, 100, 158, 255),
            ),
            (
                tokens::ZONE_ACCENT_SOFT,
                bevy::color::Color::srgba_u8(237, 246, 251, 255),
            ),
            (tokens::ZONE_SUCCESS, bevy::color::Color::srgba_u8(59, 120, 93, 255)),
            (tokens::ZONE_WARNING, bevy::color::Color::srgba_u8(150, 99, 27, 255)),
            (
                tokens::ZONE_WARNING_BG,
                bevy::color::Color::srgba_u8(250, 244, 232, 255),
            ),
            (tokens::ZONE_DANGER, bevy::color::Color::srgba_u8(168, 77, 72, 255)),
            (tokens::ZONE_ON_ACCENT, bevy::color::Color::srgba_u8(253, 254, 253, 255)),
            (
                tokens::ZONE_ACCENT_DISABLED,
                bevy::color::Color::srgba_u8(0, 116, 183, 107),
            ),
            (
                tokens::ZONE_DISABLED_TEXT,
                bevy::color::Color::srgba_u8(86, 100, 107, 107),
            ),
            (
                tokens::ZONE_DISABLED_ON_ACCENT,
                bevy::color::Color::srgba_u8(253, 254, 253, 107),
            ),
            (tokens::ZONE_OVERLAY, bevy::color::Color::srgba_u8(24, 38, 45, 71)),
            // ── 通用 ──
            (tokens::TRANSPARENT, bevy::color::Color::NONE),
            // ── 阴影 ──
            (tokens::SHADOW_COLOR, bevy::color::Color::NONE),
            // ── 全屏播放 ──
            (tokens::LISTEN_BG, bevy::color::Color::srgba_u8(24, 41, 32, 255)),
            (tokens::LISTEN_SURFACE, bevy::color::Color::srgba_u8(33, 55, 44, 255)),
            (tokens::LISTEN_TEXT, bevy::color::Color::srgba_u8(241, 245, 233, 255)),
            (
                tokens::LISTEN_SECONDARY,
                bevy::color::Color::srgba_u8(183, 199, 180, 255),
            ),
            (tokens::LISTEN_MUTED, bevy::color::Color::srgba_u8(145, 166, 143, 255)),
            (tokens::LISTEN_SOFT, bevy::color::Color::srgba_u8(145, 145, 145, 255)),
            (tokens::LISTEN_SUBTLE, bevy::color::Color::srgba_u8(115, 115, 115, 255)),
            (tokens::LISTEN_BORDER, bevy::color::Color::srgba_u8(59, 74, 67, 255)),
            (tokens::LISTEN_ACCENT, bevy::color::Color::srgba_u8(130, 207, 255, 255)),
            (tokens::LYRICS_TEXT, bevy::color::Color::srgba_u8(241, 241, 241, 255)),
            (tokens::LYRICS_MUTED, bevy::color::Color::srgba_u8(165, 165, 165, 255)),
            (
                tokens::LYRICS_SECONDARY,
                bevy::color::Color::srgba_u8(190, 190, 190, 255),
            ),
            (tokens::LISTEN_HOVER, bevy::color::Color::srgba_u8(255, 255, 255, 13)),
            (
                tokens::LISTEN_SELECTION,
                bevy::color::Color::srgba_u8(216, 230, 197, 26),
            ),
            // ── 全局 ──
            (tokens::BRAND, palette::BRAND),
            (tokens::SURFACE_HOVER, bevy::color::Color::srgba_u8(232, 232, 235, 255)),
            (tokens::SURFACE_SOFT, bevy::color::Color::srgba_u8(240, 240, 242, 255)),
            (tokens::WINDOW_BG, palette::LIGHT_BG),
            (tokens::BG_SECONDARY, palette::LIGHT_BG_SECONDARY),
            (tokens::SYSTEM_BAR_SAFE_AREA_TOP_BG, palette::LIGHT_BG_SECONDARY),
            (tokens::BG_TERTIARY, palette::LIGHT_BG_TERTIARY),
            (tokens::BG_CARD, palette::LIGHT_BG_CARD),
            (tokens::BG_CARD_HOVER, palette::LIGHT_BG_CARD_HOVER),
            (tokens::SIDEBAR_BG, palette::LIGHT_BG_SIDEBAR),
            (tokens::PLAYER_BG, bevy::color::Color::srgba_u8(255, 255, 255, 255)),
            (tokens::TEXT_PRIMARY, palette::LIGHT_TEXT_PRIMARY),
            (tokens::TEXT_SECONDARY, palette::LIGHT_TEXT_SECONDARY),
            (tokens::TEXT_TERTIARY, palette::LIGHT_TEXT_TERTIARY),
            (tokens::TEXT_MUTED, palette::LIGHT_TEXT_MUTED),
            (
                tokens::TEXT_MUTED_SOFT,
                palette::LIGHT_TEXT_MUTED.with_alpha(light_alpha(0.58)),
            ),
            (
                tokens::TEXT_MUTED_SUBTLE,
                palette::LIGHT_TEXT_MUTED.with_alpha(light_alpha(0.3)),
            ),
            (tokens::ACCENT, palette::LIGHT_ACCENT),
            // web α=0.08
            (tokens::ACCENT_DIM, palette::LIGHT_BG_TERTIARY),
            // web α=0.12
            (tokens::ACCENT_ACTIVE, bevy::color::Color::srgba_u8(224, 224, 228, 255)),
            (tokens::TEXT_ON_ACCENT, palette::LIGHT_TEXT_ON_ACCENT),
            (tokens::BORDER, palette::LIGHT_BORDER),
            // ── 语义色 ──
            (tokens::COLOR_SUCCESS, palette::SUCCESS_LIGHT),
            (
                tokens::COLOR_SUCCESS_DIM,
                bevy::color::Color::srgba_u8(234, 241, 229, 255),
            ),
            (tokens::COLOR_DANGER, palette::DANGER_LIGHT),
            (tokens::ORDINARY_DANGER, bevy::color::Color::srgb_u8(0xa2, 0x21, 0x32)),
            (
                tokens::COLOR_DANGER_DIM,
                bevy::color::Color::srgba_u8(251, 236, 238, 255),
            ),
            (tokens::COLOR_INFO, palette::INFO_LIGHT),
            (tokens::COLOR_INFO_DIM, bevy::color::Color::srgba_u8(232, 244, 251, 255)),
            (tokens::COLOR_WARNING, palette::WARNING_LIGHT),
            (
                tokens::COLOR_WARNING_DIM,
                bevy::color::Color::srgba_u8(248, 240, 223, 255),
            ),
            // ── 音质色 ──
            (tokens::QUALITY_HI, palette::QUALITY_HI_LIGHT),
            (tokens::QUALITY_HQ, palette::QUALITY_HQ_LIGHT),
            (tokens::QUALITY_SQ, palette::QUALITY_SQ_LIGHT),
            (tokens::QUALITY_STD, palette::QUALITY_STD_LIGHT),
            // ── Button ──
            (tokens::BG_TRANSPARENT, bevy::color::Color::NONE),
            (tokens::BUTTON_DEFAULT_BG, bevy::color::Color::NONE),
            (tokens::BUTTON_DEFAULT_TEXT, palette::LIGHT_TEXT_SECONDARY),
            (
                tokens::BUTTON_DISABLED_BG,
                palette::LIGHT_BG_TERTIARY.with_alpha(light_alpha(0.5)),
            ),
            (
                tokens::BUTTON_DISABLED_TEXT,
                palette::LIGHT_TEXT_MUTED.with_alpha(light_alpha(0.7)),
            ),
            (
                tokens::BUTTON_DISABLED_TEXT_ON_COLOR,
                palette::WHITE.with_alpha(light_alpha(0.7)),
            ),
            (tokens::BUTTON_PRIMARY_BG, palette::LIGHT_ACCENT),
            (tokens::BUTTON_PRIMARY_TEXT, palette::WHITE),
            (
                tokens::BUTTON_SUCCESS_TEXT,
                bevy::color::Color::srgba_u8(65, 96, 56, 255),
            ),
            (
                tokens::BUTTON_DANGER_TEXT,
                bevy::color::Color::srgba_u8(160, 54, 56, 255),
            ),
            (
                tokens::BUTTON_WARNING_TEXT,
                bevy::color::Color::srgba_u8(123, 81, 20, 255),
            ),
            (
                tokens::BUTTON_ACCENT_TEXT,
                bevy::color::Color::srgba_u8(0, 102, 159, 255),
            ),
            (tokens::BUTTON_PRIMARY_BG_HOVER, palette::LIGHT_ACCENT.darker(0.05)),
            (tokens::BUTTON_PRIMARY_BG_PRESSED, palette::LIGHT_ACCENT.darker(0.1)),
            (
                tokens::BUTTON_PRIMARY_BG_DISABLED,
                palette::LIGHT_ACCENT.with_alpha(light_alpha(0.4)),
            ),
            (tokens::BUTTON_SUCCESS_BG_HOVER, palette::SUCCESS_LIGHT.darker(0.05)),
            (tokens::BUTTON_SUCCESS_BG_PRESSED, palette::SUCCESS_LIGHT.darker(0.1)),
            (tokens::BUTTON_DANGER_BG_HOVER, palette::DANGER_LIGHT.darker(0.05)),
            (tokens::BUTTON_DANGER_BG_PRESSED, palette::DANGER_LIGHT.darker(0.1)),
            (tokens::BUTTON_INFO_BG_HOVER, palette::INFO_LIGHT.darker(0.05)),
            (tokens::BUTTON_INFO_BG_PRESSED, palette::INFO_LIGHT.darker(0.1)),
            (tokens::BUTTON_WARNING_BG_HOVER, palette::WARNING_LIGHT.darker(0.05)),
            (tokens::BUTTON_WARNING_BG_PRESSED, palette::WARNING_LIGHT.darker(0.1)),
            // ── Slider ──
            (tokens::SLIDER_TRACK, palette::LIGHT_BG_TERTIARY),
            (tokens::SLIDER_FILL, palette::LIGHT_ACCENT),
            (tokens::SLIDER_FILL_DISABLED, palette::LIGHT_BG_TERTIARY.darker(0.05)),
            (tokens::SLIDER_THUMB, palette::LIGHT_ACCENT),
            (tokens::SLIDER_THUMB_HOVER, palette::LIGHT_ACCENT.darker(0.05)),
            (tokens::SLIDER_TEXT, palette::LIGHT_TEXT_PRIMARY),
            (
                tokens::SLIDER_TEXT_DISABLED,
                palette::LIGHT_TEXT_PRIMARY.with_alpha(light_alpha(0.5)),
            ),
            // ── Toggle Switch ──
            (tokens::SWITCH_BG, palette::LIGHT_BG_TERTIARY),
            (tokens::SWITCH_BG_CHECKED, palette::LIGHT_ACCENT),
            (
                tokens::SWITCH_BG_DISABLED,
                palette::LIGHT_BG_TERTIARY.with_alpha(light_alpha(0.5)),
            ),
            (
                tokens::SWITCH_BG_CHECKED_DISABLED,
                palette::LIGHT_ACCENT.with_alpha(light_alpha(0.3)),
            ),
            (tokens::SWITCH_BORDER, palette::LIGHT_BORDER),
            (tokens::SWITCH_BORDER_HOVER, palette::LIGHT_BORDER.darker(0.1)),
            (
                tokens::SWITCH_BORDER_DISABLED,
                palette::LIGHT_BORDER.with_alpha(light_alpha(0.5)),
            ),
            (tokens::SWITCH_SLIDE, palette::WHITE),
            (
                tokens::SWITCH_SLIDE_DISABLED,
                palette::WHITE.with_alpha(light_alpha(0.5)),
            ),
            // ── Tab Bar ──
            (tokens::TAB_BG, bevy::color::Color::NONE),
            (tokens::TAB_BG_ACTIVE, palette::LIGHT_BG_TERTIARY),
            (tokens::TAB_BG_HOVER, bevy::color::Color::srgba_u8(232, 232, 235, 255)),
            (tokens::TAB_TEXT, palette::LIGHT_TEXT_SECONDARY),
            (tokens::TAB_TEXT_ACTIVE, palette::LIGHT_ACCENT),
            // ── Dialog ──
            (tokens::DIALOG_OVERLAY, bevy::color::Color::srgba_u8(0, 0, 0, 77)),
            (tokens::DIALOG_BG, palette::LIGHT_BG_CARD),
            (tokens::DIALOG_BORDER, palette::LIGHT_BORDER),
            // ── Checkbox ──
            (tokens::CHECKBOX_BG, bevy::color::Color::NONE),
            (tokens::CHECKBOX_BG_CHECKED, palette::LIGHT_ACCENT),
            (
                tokens::CHECKBOX_BG_DISABLED,
                palette::LIGHT_BG_TERTIARY.with_alpha(light_alpha(0.5)),
            ),
            (
                tokens::CHECKBOX_BG_CHECKED_DISABLED,
                palette::LIGHT_ACCENT.with_alpha(light_alpha(0.3)),
            ),
            (tokens::CHECKBOX_BORDER, palette::LIGHT_BORDER),
            (tokens::CHECKBOX_BORDER_HOVER, palette::LIGHT_BORDER.darker(0.1)),
            (
                tokens::CHECKBOX_BORDER_DISABLED,
                palette::LIGHT_BORDER.with_alpha(light_alpha(0.5)),
            ),
            (tokens::CHECKBOX_MARK, palette::WHITE),
            (
                tokens::CHECKBOX_MARK_DISABLED,
                palette::WHITE.with_alpha(light_alpha(0.5)),
            ),
            (tokens::CHECKBOX_TEXT, palette::LIGHT_TEXT_PRIMARY),
            (
                tokens::CHECKBOX_TEXT_DISABLED,
                palette::LIGHT_TEXT_PRIMARY.with_alpha(light_alpha(0.5)),
            ),
            // ── Radio ──
            (tokens::RADIO_BORDER, palette::LIGHT_BORDER),
            (tokens::RADIO_BORDER_HOVER, palette::LIGHT_BORDER.darker(0.1)),
            (
                tokens::RADIO_BORDER_DISABLED,
                palette::LIGHT_BORDER.with_alpha(light_alpha(0.5)),
            ),
            (tokens::RADIO_MARK, palette::LIGHT_ACCENT),
            (
                tokens::RADIO_MARK_DISABLED,
                palette::LIGHT_ACCENT.with_alpha(light_alpha(0.3)),
            ),
            (tokens::RADIO_TEXT, palette::LIGHT_TEXT_PRIMARY),
            (
                tokens::RADIO_TEXT_DISABLED,
                palette::LIGHT_TEXT_PRIMARY.with_alpha(light_alpha(0.5)),
            ),
            // ── TextInput ──
            (tokens::INPUT_BG, palette::LIGHT_BG_CARD),
            (tokens::INPUT_BORDER, palette::LIGHT_BORDER),
            (tokens::INPUT_BORDER_FOCUS, palette::LIGHT_ACCENT),
            (tokens::INPUT_TEXT, palette::LIGHT_TEXT_PRIMARY),
            (tokens::INPUT_PLACEHOLDER, palette::LIGHT_TEXT_MUTED),
            (tokens::INPUT_CURSOR, palette::LIGHT_ACCENT),
            // ── Collapsible ──
            (tokens::COLLAPSIBLE_TITLE, palette::LIGHT_TEXT_PRIMARY),
            (tokens::COLLAPSIBLE_ICON, palette::LIGHT_TEXT_MUTED),
            (tokens::COLLAPSIBLE_COUNT, palette::LIGHT_TEXT_TERTIARY),
            // ── Breadcrumbs ──
            (tokens::BREADCRUMB_TEXT, palette::LIGHT_TEXT_SECONDARY),
            (tokens::BREADCRUMB_TEXT_ACTIVE, palette::LIGHT_TEXT_PRIMARY),
            (tokens::BREADCRUMB_SEPARATOR, palette::LIGHT_TEXT_MUTED),
            // ── Scrollbar ──
            (
                tokens::SCROLLBAR_THUMB,
                palette::LIGHT_TEXT_MUTED.with_alpha(light_alpha(0.3)),
            ),
            (
                tokens::SCROLLBAR_THUMB_HOVER,
                palette::LIGHT_TEXT_MUTED.with_alpha(light_alpha(0.5)),
            ),
            // ── Badge ──
            (tokens::BADGE_BG_DEFAULT, palette::LIGHT_BG_TERTIARY),
            (tokens::BADGE_BG_PRIMARY, palette::LIGHT_ACCENT),
            (tokens::BADGE_BG_INFO, palette::INFO_LIGHT),
            (tokens::BADGE_BG_SUCCESS, palette::SUCCESS_LIGHT),
            (tokens::BADGE_BG_WARNING, palette::WARNING_LIGHT),
            (tokens::BADGE_BG_DANGER, palette::DANGER_LIGHT),
            (tokens::BADGE_TEXT_DEFAULT, palette::LIGHT_TEXT_SECONDARY),
            (tokens::BADGE_TEXT_ON_COLOR, palette::WHITE),
            (
                tokens::BADGE_TEXT_WARNING,
                bevy::color::Color::srgba_u8(26, 26, 26, 255),
            ),
            // ── ProgressBar ──
            (tokens::PROGRESS_TRACK, palette::LIGHT_BG_TERTIARY),
            (tokens::PROGRESS_FILL, palette::LIGHT_ACCENT),
            // ── Spinner ──
            (tokens::SPINNER_TRACK, bevy::color::Color::NONE),
            (tokens::SPINNER_COLOR, palette::LIGHT_ACCENT),
            // ── Tooltip ──
            (tokens::TOOLTIP_BG, bevy::color::Color::srgba_u8(51, 51, 64, 255)),
            (tokens::TOOLTIP_TEXT, palette::WHITE),
            // ── Toast ──
            (tokens::TOAST_SURFACE, palette::LIGHT_BG_CARD),
            (tokens::TOAST_ICON_SURFACE, palette::LIGHT_BG_TERTIARY),
            (tokens::TOAST_BORDER, palette::LIGHT_BORDER),
            (tokens::TOAST_FOREGROUND, palette::LIGHT_TEXT_PRIMARY),
            (tokens::TOAST_BG_INFO, palette::INFO_LIGHT),
            (tokens::TOAST_BG_SUCCESS, palette::SUCCESS_LIGHT),
            (tokens::TOAST_BG_WARNING, palette::WARNING_LIGHT),
            (tokens::TOAST_BG_DANGER, palette::DANGER_LIGHT),
            (tokens::TOAST_TEXT, palette::WHITE),
            (
                tokens::TOAST_TEXT_WARNING,
                bevy::color::Color::srgba_u8(26, 26, 26, 255),
            ),
            // ── Select ──
            (tokens::SELECT_BG, palette::LIGHT_BG_SECONDARY),
            (tokens::SELECT_BORDER, palette::LIGHT_BORDER),
            (
                tokens::SELECT_BORDER_HOVER,
                palette::LIGHT_ACCENT.with_alpha(light_alpha(0.5)),
            ),
            (
                tokens::SELECT_BORDER_DISABLED,
                palette::LIGHT_BORDER.with_alpha(light_alpha(0.5)),
            ),
            (tokens::SELECT_TEXT, palette::LIGHT_TEXT_PRIMARY),
            (tokens::SELECT_PLACEHOLDER, palette::LIGHT_TEXT_MUTED),
            (tokens::SELECT_ARROW, palette::LIGHT_TEXT_MUTED),
            (tokens::SELECT_DROPDOWN_BG, palette::LIGHT_BG_CARD),
            (tokens::SELECT_DROPDOWN_BORDER, palette::LIGHT_BORDER),
            (tokens::SELECT_ITEM_TEXT, palette::LIGHT_TEXT_PRIMARY),
            (tokens::SELECT_ITEM_TEXT_ACTIVE, palette::LIGHT_ACCENT),
            // web α=0.08
            (
                tokens::SELECT_ITEM_BG_ACTIVE,
                palette::LIGHT_ACCENT.with_alpha(light_alpha(0.08)),
            ),
        ]),
    }
}
