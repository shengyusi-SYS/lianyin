//! 暗夜主题 (Dark Flat)

use bevy::color::{Alpha, Luminance};
use bevy::platform::collections::HashMap;

use crate::{palette, theme::ThemeProps, tokens};

/// 将 CSS/Web 端 alpha 转换为 Bevy 线性混合等效 alpha（适用于暗色背景）。
/// 等待上游修复：https://github.com/bevyengine/bevy/pull/23049
/// Web 浏览器在 sRGB（gamma）空间进行 alpha 合成，而 Bevy/GPU 在线性空间合成。
/// 对于暗色背景，同样的 alpha 在 Bevy 中会呈现约 2× 的亮度。
/// 校正公式：α_bevy = α_web^γ（γ ≈ 2.2）。
fn dark_alpha(web_alpha: f32) -> f32 {
    web_alpha.powf(1.5)
}

/// 创建暗夜主题的 ThemeProps。
pub fn create_dark_theme() -> ThemeProps {
    ThemeProps {
        color: HashMap::from([
            // ── Zone 局部配色（原型 CSS） ──
            (tokens::ZONE_BG, bevy::color::Color::srgba_u8(23, 29, 33, 255)),
            (tokens::ZONE_SURFACE, bevy::color::Color::srgba_u8(32, 40, 45, 255)),
            (tokens::ZONE_SOFT, bevy::color::Color::srgba_u8(41, 50, 55, 255)),
            (tokens::ZONE_TEXT, bevy::color::Color::srgba_u8(226, 233, 236, 255)),
            (tokens::ZONE_SECONDARY, bevy::color::Color::srgba_u8(176, 189, 196, 255)),
            (tokens::ZONE_MUTED, bevy::color::Color::srgba_u8(156, 171, 179, 255)),
            (tokens::ZONE_BORDER, bevy::color::Color::srgba_u8(57, 70, 77, 255)),
            (tokens::ZONE_ACCENT, bevy::color::Color::srgba_u8(121, 200, 243, 255)),
            (
                tokens::ZONE_ACCENT_HOVER,
                bevy::color::Color::srgba_u8(167, 220, 250, 255),
            ),
            (tokens::ZONE_ACCENT_SOFT, bevy::color::Color::srgba_u8(38, 63, 76, 255)),
            (tokens::ZONE_SUCCESS, bevy::color::Color::srgba_u8(148, 201, 172, 255)),
            (tokens::ZONE_WARNING, bevy::color::Color::srgba_u8(224, 188, 127, 255)),
            (tokens::ZONE_WARNING_BG, bevy::color::Color::srgba_u8(60, 51, 38, 255)),
            (tokens::ZONE_DANGER, bevy::color::Color::srgba_u8(229, 163, 158, 255)),
            (tokens::ZONE_ON_ACCENT, bevy::color::Color::srgba_u8(22, 36, 45, 255)),
            (
                tokens::ZONE_ACCENT_DISABLED,
                bevy::color::Color::srgba_u8(121, 200, 243, 107),
            ),
            (
                tokens::ZONE_DISABLED_TEXT,
                bevy::color::Color::srgba_u8(176, 189, 196, 107),
            ),
            (
                tokens::ZONE_DISABLED_ON_ACCENT,
                bevy::color::Color::srgba_u8(22, 36, 45, 107),
            ),
            (tokens::ZONE_OVERLAY, bevy::color::Color::srgba_u8(8, 15, 20, 148)),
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
            (tokens::SURFACE_HOVER, bevy::color::Color::srgba_u8(53, 53, 56, 255)),
            (tokens::SURFACE_SOFT, bevy::color::Color::srgba_u8(44, 44, 47, 255)),
            (tokens::WINDOW_BG, palette::DARK_BG),
            (tokens::BG_SECONDARY, palette::DARK_BG_SECONDARY),
            (tokens::SYSTEM_BAR_SAFE_AREA_TOP_BG, palette::DARK_BG_SECONDARY),
            (tokens::BG_TERTIARY, palette::DARK_BG_TERTIARY),
            (tokens::BG_CARD, palette::DARK_BG_CARD),
            (tokens::BG_CARD_HOVER, palette::DARK_BG_CARD_HOVER),
            (tokens::SIDEBAR_BG, palette::DARK_BG_SIDEBAR),
            (tokens::PLAYER_BG, palette::DARK_BG_CARD),
            (tokens::TEXT_PRIMARY, palette::DARK_TEXT_PRIMARY),
            (tokens::TEXT_SECONDARY, palette::DARK_TEXT_SECONDARY),
            (tokens::TEXT_TERTIARY, palette::DARK_TEXT_TERTIARY),
            (tokens::TEXT_MUTED, palette::DARK_TEXT_MUTED),
            (
                tokens::TEXT_MUTED_SOFT,
                palette::DARK_TEXT_MUTED.with_alpha(dark_alpha(0.58)),
            ),
            (
                tokens::TEXT_MUTED_SUBTLE,
                palette::DARK_TEXT_MUTED.with_alpha(dark_alpha(0.3)),
            ),
            (tokens::ACCENT, palette::DARK_ACCENT),
            // web α=0.15
            (tokens::ACCENT_DIM, palette::DARK_BG_TERTIARY),
            // web α=0.2
            (tokens::ACCENT_ACTIVE, bevy::color::Color::srgba_u8(61, 61, 65, 255)),
            (tokens::TEXT_ON_ACCENT, palette::DARK_TEXT_ON_ACCENT),
            (tokens::BORDER, palette::DARK_BORDER),
            // ── 语义色 ──
            (tokens::COLOR_SUCCESS, palette::SUCCESS),
            (tokens::COLOR_SUCCESS_DIM, bevy::color::Color::srgba_u8(44, 61, 39, 255)),
            (tokens::COLOR_DANGER, palette::DANGER),
            (tokens::ORDINARY_DANGER, bevy::color::Color::srgb_u8(0xff, 0xb0, 0xb3)),
            (tokens::COLOR_DANGER_DIM, bevy::color::Color::srgba_u8(70, 44, 44, 255)),
            (tokens::COLOR_INFO, palette::INFO),
            (tokens::COLOR_INFO_DIM, bevy::color::Color::srgba_u8(25, 58, 70, 255)),
            (tokens::COLOR_WARNING, palette::WARNING),
            (tokens::COLOR_WARNING_DIM, bevy::color::Color::srgba_u8(60, 52, 35, 255)),
            // ── 音质色 ──
            (tokens::QUALITY_HI, palette::QUALITY_HI),
            (tokens::QUALITY_HQ, palette::QUALITY_HQ),
            (tokens::QUALITY_SQ, palette::QUALITY_SQ),
            (tokens::QUALITY_STD, palette::QUALITY_STD),
            // ── Button ──
            (tokens::BG_TRANSPARENT, bevy::color::Color::NONE),
            (tokens::BUTTON_DEFAULT_BG, bevy::color::Color::NONE),
            (tokens::BUTTON_DEFAULT_TEXT, palette::DARK_TEXT_SECONDARY),
            (tokens::BUTTON_DISABLED_BG, palette::DARK_BG_SECONDARY),
            (
                tokens::BUTTON_DISABLED_TEXT,
                palette::DARK_TEXT_MUTED.with_alpha(dark_alpha(0.7)),
            ),
            (
                tokens::BUTTON_DISABLED_TEXT_ON_COLOR,
                palette::WHITE.with_alpha(dark_alpha(0.5)),
            ),
            (tokens::BUTTON_PRIMARY_BG, palette::DARK_ACCENT),
            (tokens::BUTTON_PRIMARY_TEXT, palette::DARK_TEXT_ON_ACCENT),
            (tokens::BUTTON_SUCCESS_TEXT, palette::SUCCESS),
            (tokens::BUTTON_DANGER_TEXT, palette::DANGER),
            (tokens::BUTTON_WARNING_TEXT, palette::WARNING),
            (tokens::BUTTON_ACCENT_TEXT, palette::DARK_ACCENT),
            (tokens::BUTTON_PRIMARY_BG_HOVER, palette::DARK_ACCENT.darker(0.05)),
            (tokens::BUTTON_PRIMARY_BG_PRESSED, palette::DARK_ACCENT.darker(0.1)),
            (tokens::BUTTON_PRIMARY_BG_DISABLED, palette::DARK_BG_SECONDARY),
            (tokens::BUTTON_SUCCESS_BG_HOVER, palette::SUCCESS.lighter(0.05)),
            (tokens::BUTTON_SUCCESS_BG_PRESSED, palette::SUCCESS.lighter(0.1)),
            (tokens::BUTTON_DANGER_BG_HOVER, palette::DANGER.lighter(0.05)),
            (tokens::BUTTON_DANGER_BG_PRESSED, palette::DANGER.lighter(0.1)),
            (tokens::BUTTON_INFO_BG_HOVER, palette::INFO.lighter(0.05)),
            (tokens::BUTTON_INFO_BG_PRESSED, palette::INFO.lighter(0.1)),
            (tokens::BUTTON_WARNING_BG_HOVER, palette::WARNING.lighter(0.05)),
            (tokens::BUTTON_WARNING_BG_PRESSED, palette::WARNING.lighter(0.1)),
            // ── Slider ──
            (tokens::SLIDER_TRACK, palette::DARK_BG_SECONDARY),
            (tokens::SLIDER_FILL, palette::DARK_ACCENT),
            (tokens::SLIDER_FILL_DISABLED, palette::DARK_BG_TERTIARY),
            (tokens::SLIDER_THUMB, palette::DARK_ACCENT),
            (
                tokens::SLIDER_THUMB_HOVER,
                palette::DARK_ACCENT.with_alpha(dark_alpha(0.9)),
            ),
            (tokens::SLIDER_TEXT, palette::DARK_TEXT_PRIMARY),
            (
                tokens::SLIDER_TEXT_DISABLED,
                palette::DARK_TEXT_PRIMARY.with_alpha(dark_alpha(0.5)),
            ),
            // ── Toggle Switch ──
            (tokens::SWITCH_BG, palette::DARK_BG_TERTIARY),
            (tokens::SWITCH_BG_CHECKED, palette::DARK_ACCENT),
            (
                tokens::SWITCH_BG_DISABLED,
                palette::DARK_BG_SECONDARY.with_alpha(dark_alpha(0.5)),
            ),
            (
                tokens::SWITCH_BG_CHECKED_DISABLED,
                palette::DARK_ACCENT.with_alpha(dark_alpha(0.3)),
            ),
            (tokens::SWITCH_BORDER, palette::DARK_BORDER),
            (tokens::SWITCH_BORDER_HOVER, palette::DARK_BORDER.lighter(0.1)),
            (
                tokens::SWITCH_BORDER_DISABLED,
                palette::DARK_BORDER.with_alpha(dark_alpha(0.5)),
            ),
            (tokens::SWITCH_SLIDE, palette::WHITE),
            (
                tokens::SWITCH_SLIDE_DISABLED,
                palette::WHITE.with_alpha(dark_alpha(0.3)),
            ),
            // ── Tab Bar ──
            (tokens::TAB_BG, bevy::color::Color::NONE),
            (tokens::TAB_BG_ACTIVE, palette::DARK_BG_TERTIARY),
            (tokens::TAB_BG_HOVER, bevy::color::Color::srgba_u8(53, 53, 56, 255)),
            (tokens::TAB_TEXT, palette::DARK_TEXT_SECONDARY),
            (tokens::TAB_TEXT_ACTIVE, palette::DARK_ACCENT),
            // ── Dialog ──
            (tokens::DIALOG_OVERLAY, bevy::color::Color::srgba_u8(0, 0, 0, 128)),
            (tokens::DIALOG_BG, palette::DARK_BG_CARD),
            (tokens::DIALOG_BORDER, palette::DARK_BORDER),
            // ── Checkbox ──
            (tokens::CHECKBOX_BG, bevy::color::Color::NONE),
            (tokens::CHECKBOX_BG_CHECKED, palette::DARK_ACCENT),
            (tokens::CHECKBOX_BG_DISABLED, palette::DARK_BG_SECONDARY),
            (
                tokens::CHECKBOX_BG_CHECKED_DISABLED,
                palette::DARK_ACCENT.with_alpha(dark_alpha(0.3)),
            ),
            (tokens::CHECKBOX_BORDER, palette::DARK_BORDER),
            (tokens::CHECKBOX_BORDER_HOVER, palette::DARK_BORDER.lighter(0.1)),
            (
                tokens::CHECKBOX_BORDER_DISABLED,
                palette::DARK_BORDER.with_alpha(dark_alpha(0.5)),
            ),
            (tokens::CHECKBOX_MARK, palette::WHITE),
            (
                tokens::CHECKBOX_MARK_DISABLED,
                palette::WHITE.with_alpha(dark_alpha(0.3)),
            ),
            (tokens::CHECKBOX_TEXT, palette::DARK_TEXT_PRIMARY),
            (
                tokens::CHECKBOX_TEXT_DISABLED,
                palette::DARK_TEXT_PRIMARY.with_alpha(dark_alpha(0.5)),
            ),
            // ── Radio ──
            (tokens::RADIO_BORDER, palette::DARK_BORDER),
            (tokens::RADIO_BORDER_HOVER, palette::DARK_BORDER.lighter(0.1)),
            (
                tokens::RADIO_BORDER_DISABLED,
                palette::DARK_BORDER.with_alpha(dark_alpha(0.5)),
            ),
            (tokens::RADIO_MARK, palette::DARK_ACCENT),
            (
                tokens::RADIO_MARK_DISABLED,
                palette::DARK_ACCENT.with_alpha(dark_alpha(0.3)),
            ),
            (tokens::RADIO_TEXT, palette::DARK_TEXT_PRIMARY),
            (
                tokens::RADIO_TEXT_DISABLED,
                palette::DARK_TEXT_PRIMARY.with_alpha(dark_alpha(0.5)),
            ),
            // ── TextInput ──
            (tokens::INPUT_BG, palette::DARK_BG_TERTIARY),
            (tokens::INPUT_BORDER, palette::DARK_BORDER),
            (tokens::INPUT_BORDER_FOCUS, palette::DARK_ACCENT),
            (tokens::INPUT_TEXT, palette::DARK_TEXT_PRIMARY),
            (tokens::INPUT_PLACEHOLDER, palette::DARK_TEXT_MUTED),
            (tokens::INPUT_CURSOR, palette::DARK_ACCENT),
            // ── Collapsible ──
            (tokens::COLLAPSIBLE_TITLE, palette::DARK_TEXT_PRIMARY),
            (tokens::COLLAPSIBLE_ICON, palette::DARK_TEXT_MUTED),
            (tokens::COLLAPSIBLE_COUNT, palette::DARK_TEXT_TERTIARY),
            // ── Breadcrumbs ──
            (tokens::BREADCRUMB_TEXT, palette::DARK_TEXT_SECONDARY),
            (tokens::BREADCRUMB_TEXT_ACTIVE, palette::DARK_TEXT_PRIMARY),
            (tokens::BREADCRUMB_SEPARATOR, palette::DARK_TEXT_MUTED),
            // ── Scrollbar ──
            (
                tokens::SCROLLBAR_THUMB,
                palette::DARK_TEXT_MUTED.with_alpha(dark_alpha(0.3)),
            ),
            (
                tokens::SCROLLBAR_THUMB_HOVER,
                palette::DARK_TEXT_MUTED.with_alpha(dark_alpha(0.5)),
            ),
            // ── Badge ──
            (tokens::BADGE_BG_DEFAULT, palette::DARK_BG_TERTIARY),
            (tokens::BADGE_BG_PRIMARY, palette::DARK_ACCENT),
            (tokens::BADGE_BG_INFO, palette::INFO),
            (tokens::BADGE_BG_SUCCESS, palette::SUCCESS),
            (tokens::BADGE_BG_WARNING, palette::WARNING),
            (tokens::BADGE_BG_DANGER, palette::DANGER),
            (tokens::BADGE_TEXT_DEFAULT, palette::DARK_TEXT_SECONDARY),
            (tokens::BADGE_TEXT_ON_COLOR, palette::DARK_TEXT_ON_ACCENT),
            (
                tokens::BADGE_TEXT_WARNING,
                bevy::color::Color::srgba_u8(26, 26, 26, 255),
            ),
            // ── ProgressBar ──
            (tokens::PROGRESS_TRACK, palette::DARK_BG_SECONDARY),
            (tokens::PROGRESS_FILL, palette::DARK_ACCENT),
            // ── Spinner ──
            (tokens::SPINNER_TRACK, bevy::color::Color::NONE),
            (tokens::SPINNER_COLOR, palette::DARK_ACCENT),
            // ── Tooltip ──
            (tokens::TOOLTIP_BG, bevy::color::Color::srgba_u8(38, 38, 51, 255)),
            (tokens::TOOLTIP_TEXT, palette::DARK_TEXT_PRIMARY),
            // ── Toast ──
            (tokens::TOAST_SURFACE, bevy::color::Color::srgba_u8(24, 41, 32, 255)),
            (
                tokens::TOAST_ICON_SURFACE,
                bevy::color::Color::srgba_u8(33, 55, 44, 255),
            ),
            (tokens::TOAST_BORDER, bevy::color::Color::srgba_u8(95, 95, 102, 255)),
            (
                tokens::TOAST_FOREGROUND,
                bevy::color::Color::srgba_u8(241, 245, 233, 255),
            ),
            (tokens::TOAST_BG_INFO, palette::INFO),
            (tokens::TOAST_BG_SUCCESS, palette::SUCCESS),
            (tokens::TOAST_BG_WARNING, palette::WARNING),
            (tokens::TOAST_BG_DANGER, palette::DANGER),
            (tokens::TOAST_TEXT, palette::DARK_TEXT_ON_ACCENT),
            (
                tokens::TOAST_TEXT_WARNING,
                bevy::color::Color::srgba_u8(26, 26, 26, 255),
            ),
            // ── Select ──
            (tokens::SELECT_BG, palette::DARK_BG_SECONDARY),
            (tokens::SELECT_BORDER, palette::DARK_BORDER),
            (
                tokens::SELECT_BORDER_HOVER,
                palette::DARK_ACCENT.with_alpha(dark_alpha(0.5)),
            ),
            (
                tokens::SELECT_BORDER_DISABLED,
                palette::DARK_BORDER.with_alpha(dark_alpha(0.5)),
            ),
            (tokens::SELECT_TEXT, palette::DARK_TEXT_PRIMARY),
            (tokens::SELECT_PLACEHOLDER, palette::DARK_TEXT_MUTED),
            (tokens::SELECT_ARROW, palette::DARK_TEXT_MUTED),
            (tokens::SELECT_DROPDOWN_BG, palette::DARK_BG_CARD),
            (tokens::SELECT_DROPDOWN_BORDER, palette::DARK_BORDER),
            (tokens::SELECT_ITEM_TEXT, palette::DARK_TEXT_PRIMARY),
            (tokens::SELECT_ITEM_TEXT_ACTIVE, palette::DARK_ACCENT),
            // web α=0.15
            (
                tokens::SELECT_ITEM_BG_ACTIVE,
                palette::DARK_ACCENT.with_alpha(dark_alpha(0.15)),
            ),
        ]),
    }
}
