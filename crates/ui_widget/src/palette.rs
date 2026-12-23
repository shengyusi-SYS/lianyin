//! 涟音 调色板
//!
//! 定义项目中使用的基础颜色常量。
//! 暗色系与亮色系各有一组，供主题 ThemeProps 引用。
//! 所有颜色使用 `Color::srgba_u8` 以精确对应设计规范中的 hex 值。

use bevy::color::Color;

/// Logo 的固定品牌蓝，与主题中的交互强调色分开
pub const BRAND: Color = Color::srgba_u8(1, 150, 237, 255);

// ─── 暗色系 (Dark) ──────────────────────────────────────────

/// 主背景 #19191b
pub const DARK_BG: Color = Color::srgba_u8(25, 25, 27, 255);
/// 次级背景 #19191b
pub const DARK_BG_SECONDARY: Color = Color::srgba_u8(25, 25, 27, 255);
/// 三级背景 #2c2c2f
pub const DARK_BG_TERTIARY: Color = Color::srgba_u8(44, 44, 47, 255);
/// 卡片背景 #232325
pub const DARK_BG_CARD: Color = Color::srgba_u8(35, 35, 37, 255);
/// 卡片悬停 #2c2c2f
pub const DARK_BG_CARD_HOVER: Color = Color::srgba_u8(44, 44, 47, 255);
/// 侧边栏/播放栏 #19191b
pub const DARK_BG_SIDEBAR: Color = Color::srgba_u8(25, 25, 27, 255);

/// 主文本 #eeeef0
pub const DARK_TEXT_PRIMARY: Color = Color::srgba_u8(238, 238, 240, 255);
/// 次文本 #b2b2ba
pub const DARK_TEXT_SECONDARY: Color = Color::srgba_u8(178, 178, 186, 255);
/// 三级文本 #b2b2ba
pub const DARK_TEXT_TERTIARY: Color = Color::srgba_u8(178, 178, 186, 255);
/// 静默文本 #b2b2ba
pub const DARK_TEXT_MUTED: Color = Color::srgba_u8(178, 178, 186, 255);

/// 强调色 #d3d3db
pub const DARK_ACCENT: Color = Color::srgba_u8(211, 211, 219, 255);
/// 强调色上文本 #202022
pub const DARK_TEXT_ON_ACCENT: Color = Color::srgba_u8(32, 32, 34, 255);

/// 边框 #5f5f66
pub const DARK_BORDER: Color = Color::srgba_u8(95, 95, 102, 255);

/// 白色
pub const WHITE: Color = Color::srgba_u8(255, 255, 255, 255);

// ─── 亮色系 (Light) ─────────────────────────────────────────

/// 主背景 #f7f7f8
pub const LIGHT_BG: Color = Color::srgba_u8(247, 247, 248, 255);
/// 次级背景 #f7f7f8
pub const LIGHT_BG_SECONDARY: Color = Color::srgba_u8(247, 247, 248, 255);
/// 三级背景 #f0f0f2
pub const LIGHT_BG_TERTIARY: Color = Color::srgba_u8(240, 240, 242, 255);
/// 卡片背景 #ffffff
pub const LIGHT_BG_CARD: Color = Color::srgba_u8(255, 255, 255, 255);
/// 卡片悬停 #f0f0f2
pub const LIGHT_BG_CARD_HOVER: Color = Color::srgba_u8(240, 240, 242, 255);
/// 侧边栏/播放栏 #f7f7f8
pub const LIGHT_BG_SIDEBAR: Color = Color::srgba_u8(247, 247, 248, 255);

/// 主文本 #232326
pub const LIGHT_TEXT_PRIMARY: Color = Color::srgba_u8(35, 35, 38, 255);
/// 次文本 #5e5e66
pub const LIGHT_TEXT_SECONDARY: Color = Color::srgba_u8(94, 94, 102, 255);
/// 三级文本 #5e5e66
pub const LIGHT_TEXT_TERTIARY: Color = Color::srgba_u8(94, 94, 102, 255);
/// 静默文本 #5e5e66
pub const LIGHT_TEXT_MUTED: Color = Color::srgba_u8(94, 94, 102, 255);

/// 强调色 #333338
pub const LIGHT_ACCENT: Color = Color::srgba_u8(51, 51, 56, 255);
/// 强调色上文本 #ffffff
pub const LIGHT_TEXT_ON_ACCENT: Color = Color::srgba_u8(255, 255, 255, 255);

/// 边框 #ccccd1
pub const LIGHT_BORDER: Color = Color::srgba_u8(204, 204, 209, 255);

// ─── 语义色（通用） ─────────────────────────────────────────

/// 成功色 #b4d29d
pub const SUCCESS: Color = Color::srgba_u8(180, 210, 157, 255);
/// 成功色（亮色主题）#527647
pub const SUCCESS_LIGHT: Color = Color::srgba_u8(82, 118, 71, 255);

/// 危险色 #f59c9d
pub const DANGER: Color = Color::srgba_u8(245, 156, 157, 255);
/// 危险色（亮色主题）#b54446
pub const DANGER_LIGHT: Color = Color::srgba_u8(181, 68, 70, 255);

/// 信息色 #65c6ff
pub const INFO: Color = Color::srgba_u8(101, 198, 255, 255);
/// 信息色（亮色主题）#0074b7
pub const INFO_LIGHT: Color = Color::srgba_u8(0, 116, 183, 255);

/// 警告色 #e1c38a
pub const WARNING: Color = Color::srgba_u8(225, 195, 138, 255);
/// 警告色（亮色主题）#9b671c
pub const WARNING_LIGHT: Color = Color::srgba_u8(155, 103, 28, 255);

// ─── 音质色 ─────────────────────────────────────────────────

/// Hi-Res 音质 #e1c38a
pub const QUALITY_HI: Color = Color::srgba_u8(225, 195, 138, 255);
/// Hi-Res 音质（亮色主题）#906522
pub const QUALITY_HI_LIGHT: Color = Color::srgba_u8(144, 101, 34, 255);
/// HQ 高品质 #65c6ff
pub const QUALITY_HQ: Color = Color::srgba_u8(101, 198, 255, 255);
/// HQ 高品质（亮色主题）#0074b7
pub const QUALITY_HQ_LIGHT: Color = Color::srgba_u8(0, 116, 183, 255);
/// SQ 标准品质 #b4d29d
pub const QUALITY_SQ: Color = Color::srgba_u8(180, 210, 157, 255);
/// SQ 标准品质（亮色主题）#527647
pub const QUALITY_SQ_LIGHT: Color = Color::srgba_u8(82, 118, 71, 255);
/// STD 标准 #a5b1a0
pub const QUALITY_STD: Color = Color::srgba_u8(165, 177, 160, 255);
/// STD 标准（亮色主题）#6d786f
pub const QUALITY_STD_LIGHT: Color = Color::srgba_u8(109, 120, 111, 255);

#[cfg(test)]
mod tests {
    use bevy::color::Color;

    use super::*;

    fn assert_color_eq(actual: Color, expected: Color) {
        assert_eq!(actual, expected);
    }

    fn relative_luminance(color: Color) -> f32 {
        let srgb = color.to_srgba();
        0.2126 * linear_channel(srgb.red) + 0.7152 * linear_channel(srgb.green) + 0.0722 * linear_channel(srgb.blue)
    }

    fn linear_channel(value: f32) -> f32 {
        if value <= 0.04045 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    }

    fn contrast_ratio(foreground: Color, background: Color) -> f32 {
        let foreground_luminance = relative_luminance(foreground);
        let background_luminance = relative_luminance(background);
        let lighter = foreground_luminance.max(background_luminance);
        let darker = foreground_luminance.min(background_luminance);
        (lighter + 0.05) / (darker + 0.05)
    }

    fn assert_contrast_at_least(foreground: Color, background: Color, minimum: f32) {
        let ratio = contrast_ratio(foreground, background);
        assert!(
            ratio >= minimum,
            "contrast ratio {ratio:.2} is below required {minimum:.2}"
        );
    }

    #[test]
    fn ordinary_theme_palette_constants_match_target_hex() {
        assert_color_eq(DARK_BG, Color::srgba_u8(0x19, 0x19, 0x1b, 255));
        assert_color_eq(DARK_BG_SECONDARY, Color::srgba_u8(0x19, 0x19, 0x1b, 255));
        assert_color_eq(DARK_BG_TERTIARY, Color::srgba_u8(0x2c, 0x2c, 0x2f, 255));
        assert_color_eq(DARK_BG_CARD, Color::srgba_u8(0x23, 0x23, 0x25, 255));
        assert_color_eq(DARK_BG_CARD_HOVER, Color::srgba_u8(0x2c, 0x2c, 0x2f, 255));
        assert_color_eq(DARK_BG_SIDEBAR, Color::srgba_u8(0x19, 0x19, 0x1b, 255));
        assert_color_eq(DARK_TEXT_PRIMARY, Color::srgba_u8(0xee, 0xee, 0xf0, 255));
        assert_color_eq(DARK_TEXT_SECONDARY, Color::srgba_u8(0xb2, 0xb2, 0xba, 255));
        assert_color_eq(DARK_TEXT_TERTIARY, Color::srgba_u8(0xb2, 0xb2, 0xba, 255));
        assert_color_eq(DARK_TEXT_MUTED, Color::srgba_u8(0xb2, 0xb2, 0xba, 255));
        assert_color_eq(DARK_ACCENT, Color::srgba_u8(0xd3, 0xd3, 0xdb, 255));
        assert_color_eq(DARK_TEXT_ON_ACCENT, Color::srgba_u8(0x20, 0x20, 0x22, 255));
        assert_color_eq(DARK_BORDER, Color::srgba_u8(0x5f, 0x5f, 0x66, 255));

        assert_color_eq(LIGHT_BG, Color::srgba_u8(0xf7, 0xf7, 0xf8, 255));
        assert_color_eq(LIGHT_BG_SECONDARY, Color::srgba_u8(0xf7, 0xf7, 0xf8, 255));
        assert_color_eq(LIGHT_BG_TERTIARY, Color::srgba_u8(0xf0, 0xf0, 0xf2, 255));
        assert_color_eq(LIGHT_BG_CARD, Color::srgba_u8(0xff, 0xff, 0xff, 255));
        assert_color_eq(LIGHT_BG_CARD_HOVER, Color::srgba_u8(0xf0, 0xf0, 0xf2, 255));
        assert_color_eq(LIGHT_BG_SIDEBAR, Color::srgba_u8(0xf7, 0xf7, 0xf8, 255));
        assert_color_eq(LIGHT_TEXT_PRIMARY, Color::srgba_u8(0x23, 0x23, 0x26, 255));
        assert_color_eq(LIGHT_TEXT_SECONDARY, Color::srgba_u8(0x5e, 0x5e, 0x66, 255));
        assert_color_eq(LIGHT_TEXT_TERTIARY, Color::srgba_u8(0x5e, 0x5e, 0x66, 255));
        assert_color_eq(LIGHT_TEXT_MUTED, Color::srgba_u8(0x5e, 0x5e, 0x66, 255));
        assert_color_eq(LIGHT_ACCENT, Color::srgba_u8(0x33, 0x33, 0x38, 255));
        assert_color_eq(LIGHT_TEXT_ON_ACCENT, Color::srgba_u8(0xff, 0xff, 0xff, 255));
        assert_color_eq(LIGHT_BORDER, Color::srgba_u8(0xcc, 0xcc, 0xd1, 255));
        assert_color_eq(QUALITY_HI_LIGHT, Color::srgba_u8(0x90, 0x65, 0x22, 255));
    }

    #[test]
    fn ordinary_theme_keeps_primary_text_accessible() {
        assert_contrast_at_least(DARK_TEXT_PRIMARY, DARK_BG, 7.0);
        assert_contrast_at_least(DARK_TEXT_SECONDARY, DARK_BG, 4.5);
        assert_contrast_at_least(LIGHT_TEXT_PRIMARY, LIGHT_BG, 7.0);
        assert_contrast_at_least(LIGHT_TEXT_SECONDARY, LIGHT_BG, 4.5);
    }

    #[test]
    fn ordinary_theme_keeps_accent_buttons_accessible() {
        assert_contrast_at_least(LIGHT_TEXT_ON_ACCENT, LIGHT_ACCENT, 4.5);
        assert_contrast_at_least(DARK_TEXT_ON_ACCENT, DARK_ACCENT, 4.5);
    }

    #[test]
    fn ordinary_theme_keeps_dark_text_on_colored_surfaces_accessible() {
        assert_contrast_at_least(DARK_TEXT_ON_ACCENT, DARK_ACCENT, 4.5);
        assert_contrast_at_least(DARK_TEXT_ON_ACCENT, SUCCESS, 4.5);
        assert_contrast_at_least(DARK_TEXT_ON_ACCENT, DANGER, 4.5);
        assert_contrast_at_least(DARK_TEXT_ON_ACCENT, INFO, 4.5);
        assert_contrast_at_least(DARK_TEXT_ON_ACCENT, WARNING, 4.5);
    }
}
